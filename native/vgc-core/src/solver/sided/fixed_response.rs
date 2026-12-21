//! Exact fixed-policy profile and best-response search.
//!
//! The continuation policy is supplied by `prior::rollout` as a deterministic
//! state-conditioned pair. This module never samples battle outcomes. Every
//! transition is expanded with `engine::step_battle`, and discarded chance
//! mass, omitted response actions, cycles, depth cutoffs and deadlines widen
//! the returned interval to the normalized payoff envelope `[0, 1]`.

use super::approx::Player;
use crate::{
    context::StaticContext,
    engine::{
        compute_equivalent_actions, legal_side_actions, step_battle, terminal_utility,
        ActionObservation, StepResult,
    },
    solver::prior::frozen_continuation_actions,
    state::{PersistentState, SideAction, TurnScratch},
};
use rustc_hash::{FxHashMap, FxHashSet};
use std::{
    env,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    time::Instant,
};

const VALUE_MIN: f64 = 0.0;
const VALUE_MAX: f64 = 1.0;
const DEFAULT_MAX_NODES: usize = 1_000_000;

fn response_pool_size(action_count: usize) -> usize {
    let default = std::thread::available_parallelism()
        .map(|count| (count.get() / 2).clamp(2, 16))
        .unwrap_or(2);
    env::var("VGC_RESPONSE_POOL")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| (1..=32).contains(&value))
        .unwrap_or(default)
        .min(action_count.max(1))
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Value {
    lower: f64,
    upper: f64,
    complete: bool,
}

impl Value {
    const UNKNOWN: Self = Self {
        lower: VALUE_MIN,
        upper: VALUE_MAX,
        complete: false,
    };

    fn point(value: f64) -> Self {
        let value = value.clamp(VALUE_MIN, VALUE_MAX);
        Self {
            lower: value,
            upper: value,
            complete: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct SearchStats {
    nodes: usize,
    transitions: usize,
    policy_calls: usize,
    unresolved: usize,
    stopped: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FixedPolicySearchResult {
    pub lower: f64,
    pub upper: f64,
    pub complete: bool,
    pub legal_root_actions: usize,
    pub evaluated_root_actions: usize,
    pub unresolved: usize,
    pub nodes: usize,
    pub transitions: usize,
    pub policy_calls: usize,
    pub stop: Option<&'static str>,
}

impl FixedPolicySearchResult {
    fn from_value(
        value: Value,
        legal_root_actions: usize,
        evaluated_root_actions: usize,
        stats: SearchStats,
    ) -> Self {
        Self {
            lower: value.lower,
            upper: value.upper,
            complete: value.complete,
            legal_root_actions,
            evaluated_root_actions,
            unresolved: stats.unresolved,
            nodes: stats.nodes,
            transitions: stats.transitions,
            policy_calls: stats.policy_calls,
            stop: stats.stopped,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SearchMode {
    Profile,
    Response(Player),
}

struct Search<'a> {
    ctx: &'a StaticContext,
    row_probabilities: &'a [f64],
    col_probabilities: &'a [f64],
    mode: SearchMode,
    deadline: Instant,
    remaining_depth: u8,
    max_nodes: usize,
    memo: FxHashMap<(PersistentState, u8), Value>,
    policy: FxHashMap<PersistentState, Option<(SideAction, SideAction)>>,
    path: FxHashSet<PersistentState>,
    scratch: TurnScratch,
    stats: SearchStats,
}

impl<'a> Search<'a> {
    fn new(
        ctx: &'a StaticContext,
        row_probabilities: &'a [f64],
        col_probabilities: &'a [f64],
        mode: SearchMode,
        deadline: Instant,
        remaining_depth: u8,
    ) -> Self {
        Self {
            ctx,
            row_probabilities,
            col_probabilities,
            mode,
            deadline,
            remaining_depth,
            max_nodes: DEFAULT_MAX_NODES,
            memo: FxHashMap::default(),
            policy: FxHashMap::default(),
            path: FxHashSet::default(),
            scratch: TurnScratch::new(),
            stats: SearchStats::default(),
        }
    }

    fn stopped(&mut self) -> bool {
        if self.stats.stopped.is_none() {
            self.stats.stopped = if Instant::now() >= self.deadline {
                Some("time")
            } else if self.stats.nodes >= self.max_nodes {
                Some("capacity")
            } else {
                None
            };
        }
        self.stats.stopped.is_some()
    }

    fn unknown(&mut self) -> Value {
        self.stats.unresolved += 1;
        Value::UNKNOWN
    }

    fn terminal_or_unknown(&mut self, state: &PersistentState) -> Option<Value> {
        terminal_utility(state).map(|utility| Value::point((utility + 1.0) * 0.5))
    }

    fn fixed_policy(&mut self, state: &PersistentState) -> Option<(SideAction, SideAction)> {
        if let Some(pair) = self.policy.get(state) {
            return pair.clone();
        }
        self.stats.policy_calls += 1;
        let pair = frozen_continuation_actions(self.ctx, state);
        self.policy.insert(state.clone(), pair.clone());
        pair
    }

    fn leave(&mut self, state: &PersistentState) {
        self.path.remove(state);
    }

    fn cached(&self, state: &PersistentState, remaining: u8) -> Option<Value> {
        self.memo.get(&(state.clone(), remaining)).copied()
    }

    fn store(&mut self, state: &PersistentState, remaining: u8, value: Value) {
        self.memo.insert((state.clone(), remaining), value);
    }

    fn aggregate<F>(&mut self, result: StepResult, remaining: u8, mut child: F) -> Value
    where
        F: FnMut(&mut Self, &PersistentState, u8) -> Value,
    {
        let mut lower = 0.0;
        let mut upper = 0.0;
        let mut probability = 0.0;
        let mut complete = result.remaining_mass <= 1e-12;
        for outcome in result.outcomes {
            if !outcome.prob.is_finite() || outcome.prob < 0.0 {
                return self.unknown();
            }
            probability += outcome.prob;
            let mut state = outcome.state;
            // `finalize_outcomes` preserves the live state on its fast path,
            // even when fields omitted by the feature mask are irrelevant to
            // future play. Canonicalize at the response boundary so the
            // memo/cache key represents the actual game state rather than
            // the history that happened to produce it.
            state.canonicalize_in_place(self.ctx);
            let value = outcome
                .terminal
                .or_else(|| terminal_utility(&state))
                .map(|utility| Value::point((utility + 1.0) * 0.5))
                .unwrap_or_else(|| child(self, &state, remaining));
            complete &= value.complete;
            lower += outcome.prob * value.lower;
            upper += outcome.prob * value.upper;
        }
        let residual = result
            .remaining_mass
            .max((1.0 - probability).max(0.0))
            .min(1.0);
        if residual > 1e-12 {
            complete = false;
            upper += residual;
        }
        if !probability.is_finite() || probability > 1.0 + 1e-9 {
            return self.unknown();
        }
        Value {
            lower: lower.next_down().clamp(VALUE_MIN, VALUE_MAX),
            upper: upper.next_up().clamp(VALUE_MIN, VALUE_MAX),
            complete,
        }
    }

    fn transition_profile(
        &mut self,
        state: &PersistentState,
        row: &SideAction,
        col: &SideAction,
        remaining: u8,
    ) -> Value {
        self.stats.transitions += 1;
        let result = step_battle(self.ctx, state, row, col, &mut self.scratch);
        self.aggregate(
            result,
            remaining.saturating_sub(1),
            |search, child, next| search.profile_value(child, next),
        )
    }

    fn transition_response(
        &mut self,
        state: &PersistentState,
        response: &SideAction,
        opponent: &SideAction,
        player: Player,
        remaining: u8,
    ) -> Value {
        self.stats.transitions += 1;
        let (row, col) = match player {
            Player::P1 => (response, opponent),
            Player::P2 => (opponent, response),
        };
        let result = step_battle(self.ctx, state, row, col, &mut self.scratch);
        self.aggregate(
            result,
            remaining.saturating_sub(1),
            |search, child, next| search.response_value(child, next, player),
        )
    }

    fn transition_response_observed(
        &mut self,
        state: &PersistentState,
        response: &SideAction,
        opponent: &SideAction,
        player: Player,
        remaining: u8,
    ) -> (Value, ActionObservation) {
        self.stats.transitions += 1;
        let (row, col) = match player {
            Player::P1 => (response, opponent),
            Player::P2 => (opponent, response),
        };
        let result = step_battle(self.ctx, state, row, col, &mut self.scratch);
        let observation = result.obs;
        let value = self.aggregate(
            result,
            remaining.saturating_sub(1),
            |search, child, next| search.response_value(child, next, player),
        );
        (value, observation)
    }

    fn profile_value(&mut self, state: &PersistentState, remaining: u8) -> Value {
        if let Some(value) = self.terminal_or_unknown(state) {
            return value;
        }
        if self.stopped() || remaining == 0 || self.path.contains(state) {
            return self.unknown();
        }
        if let Some(value) = self.cached(state, remaining) {
            return value;
        }
        self.stats.nodes += 1;
        self.path.insert(state.clone());
        let value = match self.fixed_policy(state) {
            Some((row, col)) => self.transition_profile(state, &row, &col, remaining),
            None => self.unknown(),
        };
        self.leave(state);
        if value.complete {
            self.store(state, remaining, value);
        }
        value
    }

    fn response_value(&mut self, state: &PersistentState, remaining: u8, player: Player) -> Value {
        if let Some(value) = self.terminal_or_unknown(state) {
            return value;
        }
        if self.stopped() || remaining == 0 || self.path.contains(state) {
            return self.unknown();
        }
        if let Some(value) = self.cached(state, remaining) {
            return value;
        }
        self.stats.nodes += 1;
        let Some((fixed_row, fixed_col)) = self.fixed_policy(state) else {
            return self.unknown();
        };
        let side = match player {
            Player::P1 => 0,
            Player::P2 => 1,
        };
        let actions = legal_side_actions(self.ctx, state, side);
        if actions.is_empty() {
            return self.unknown();
        }
        self.path.insert(state.clone());
        let mut action_values = Vec::with_capacity(actions.len());
        let mut covered = vec![false; actions.len()];
        let mut covered_count = 0usize;
        for (response_index, response) in actions.iter().enumerate() {
            if covered[response_index] {
                continue;
            }
            if self.stopped() {
                break;
            }
            let opponent = if player == Player::P1 {
                &fixed_col
            } else {
                &fixed_row
            };
            let (value, observation) =
                self.transition_response_observed(state, response, opponent, player, remaining);
            action_values.push(value);
            covered[response_index] = true;
            covered_count += 1;
            // With a deterministic opponent continuation, engine
            // observations allow equivalent response actions to share one
            // transition proof. The representative may still have an
            // incomplete continuation value. Sharing it remains safe because
            // the equivalent actions have the same chance-state distribution.
            for equivalent in
                compute_equivalent_actions(self.ctx, state, side, response, &actions, &observation)
            {
                if !covered[equivalent] {
                    covered[equivalent] = true;
                    covered_count += 1;
                }
            }
        }
        self.leave(state);
        let omitted = covered_count != actions.len();
        if action_values.is_empty() {
            return self.unknown();
        }
        let (lower, upper) = if player == Player::P1 {
            (
                if omitted {
                    VALUE_MIN
                } else {
                    action_values
                        .iter()
                        .map(|value| value.lower)
                        .fold(VALUE_MIN, f64::max)
                },
                if omitted {
                    VALUE_MAX
                } else {
                    action_values
                        .iter()
                        .map(|value| value.upper)
                        .fold(VALUE_MIN, f64::max)
                },
            )
        } else {
            (
                if omitted {
                    VALUE_MIN
                } else {
                    action_values
                        .iter()
                        .map(|value| value.lower)
                        .fold(VALUE_MAX, f64::min)
                },
                if omitted {
                    VALUE_MAX
                } else {
                    action_values
                        .iter()
                        .map(|value| value.upper)
                        .fold(VALUE_MAX, f64::min)
                },
            )
        };
        let value = Value {
            lower,
            upper,
            complete: !omitted && action_values.iter().all(|value| value.complete),
        };
        if value.complete {
            self.store(state, remaining, value);
        }
        value
    }

    fn normalized_weights(weights: &[f64], expected: usize) -> Option<Vec<(usize, f64)>> {
        if weights.len() != expected || weights.is_empty() {
            return None;
        }
        let total = weights.iter().copied().sum::<f64>();
        if !total.is_finite() || total <= 0.0 || weights.iter().any(|w| !w.is_finite() || *w < 0.) {
            return None;
        }
        Some(
            weights
                .iter()
                .enumerate()
                .filter_map(|(index, weight)| (*weight > 0.0).then_some((index, *weight / total)))
                .collect(),
        )
    }

    fn root_profile(&mut self, state: &PersistentState) -> FixedPolicySearchResult {
        let rows = legal_side_actions(self.ctx, state, 0);
        let cols = legal_side_actions(self.ctx, state, 1);
        let Some(row_weights) = Self::normalized_weights(self.row_probabilities, rows.len()) else {
            return FixedPolicySearchResult::from_value(Value::UNKNOWN, rows.len(), 0, self.stats);
        };
        let Some(col_weights) = Self::normalized_weights(self.col_probabilities, cols.len()) else {
            return FixedPolicySearchResult::from_value(Value::UNKNOWN, rows.len(), 0, self.stats);
        };
        if rows.is_empty() || cols.is_empty() {
            return FixedPolicySearchResult::from_value(Value::UNKNOWN, 0, 0, self.stats);
        }
        let mut lower = 0.;
        let mut upper = 0.;
        let mut weight = 0.;
        let mut complete = true;
        'outer: for &(i, row_weight) in &row_weights {
            for &(j, col_weight) in &col_weights {
                if self.stopped() {
                    complete = false;
                    break 'outer;
                }
                let value =
                    self.transition_profile(state, &rows[i], &cols[j], self.remaining_depth);
                let pair_weight = row_weight * col_weight;
                weight += pair_weight;
                lower += pair_weight * value.lower;
                upper += pair_weight * value.upper;
                complete &= value.complete;
            }
        }
        if weight < 1.0 - 1e-12 {
            complete = false;
            upper += 1.0 - weight;
        }
        FixedPolicySearchResult::from_value(
            Value {
                lower: lower.next_down().clamp(VALUE_MIN, VALUE_MAX),
                upper: upper.next_up().clamp(VALUE_MIN, VALUE_MAX),
                complete,
            },
            rows.len(),
            rows.len(),
            self.stats,
        )
    }

    fn root_response(
        &mut self,
        state: &PersistentState,
        player: Player,
    ) -> FixedPolicySearchResult {
        let response_side = usize::from(player == Player::P2);
        let actions = legal_side_actions(self.ctx, state, response_side);
        let opponent_actions = legal_side_actions(self.ctx, state, 1 - response_side);
        let opponent_weights = if player == Player::P1 {
            Self::normalized_weights(self.col_probabilities, opponent_actions.len())
        } else {
            Self::normalized_weights(self.row_probabilities, opponent_actions.len())
        };
        let Some(opponent_weights) = opponent_weights else {
            return FixedPolicySearchResult::from_value(
                Value::UNKNOWN,
                actions.len(),
                0,
                self.stats,
            );
        };
        if actions.is_empty() || opponent_actions.is_empty() {
            return FixedPolicySearchResult::from_value(
                Value::UNKNOWN,
                actions.len(),
                0,
                self.stats,
            );
        }
        let mut values = Vec::with_capacity(actions.len());
        for response in &actions {
            if self.stopped() {
                break;
            }
            values.push(self.root_response_action(
                state,
                player,
                response,
                &opponent_actions,
                &opponent_weights,
            ));
        }
        let evaluated = values.len();
        let omitted = evaluated != actions.len();
        if evaluated == 0 {
            return FixedPolicySearchResult::from_value(
                Value::UNKNOWN,
                actions.len(),
                0,
                self.stats,
            );
        }
        let value = if player == Player::P1 {
            Value {
                lower: if omitted {
                    VALUE_MIN
                } else {
                    values.iter().map(|v| v.lower).fold(VALUE_MIN, f64::max)
                },
                upper: if omitted {
                    VALUE_MAX
                } else {
                    values.iter().map(|v| v.upper).fold(VALUE_MIN, f64::max)
                },
                complete: !omitted && values.iter().all(|v| v.complete),
            }
        } else {
            Value {
                lower: if omitted {
                    VALUE_MIN
                } else {
                    values.iter().map(|v| v.lower).fold(VALUE_MAX, f64::min)
                },
                upper: if omitted {
                    VALUE_MAX
                } else {
                    values.iter().map(|v| v.upper).fold(VALUE_MAX, f64::min)
                },
                complete: !omitted && values.iter().all(|v| v.complete),
            }
        };
        FixedPolicySearchResult::from_value(value, actions.len(), evaluated, self.stats)
    }

    fn root_response_action(
        &mut self,
        state: &PersistentState,
        player: Player,
        response: &SideAction,
        opponent_actions: &[SideAction],
        opponent_weights: &[(usize, f64)],
    ) -> Value {
        let mut lower = 0.;
        let mut upper = 0.;
        let mut weight = 0.;
        let mut complete = true;
        for &(index, opponent_weight) in opponent_weights {
            if self.stopped() {
                complete = false;
                break;
            }
            let value = self.transition_response(
                state,
                response,
                &opponent_actions[index],
                player,
                self.remaining_depth,
            );
            lower += opponent_weight * value.lower;
            upper += opponent_weight * value.upper;
            weight += opponent_weight;
            complete &= value.complete;
        }
        if weight < 1.0 - 1e-12 {
            complete = false;
            upper += 1.0 - weight;
        }
        Value {
            lower: lower.next_down().clamp(VALUE_MIN, VALUE_MAX),
            upper: upper.next_up().clamp(VALUE_MIN, VALUE_MAX),
            complete,
        }
    }
}

pub(crate) fn search_profile(
    ctx: &StaticContext,
    state: &PersistentState,
    row_probabilities: &[f64],
    col_probabilities: &[f64],
    deadline: Instant,
    max_depth: u8,
) -> FixedPolicySearchResult {
    let mut search = Search::new(
        ctx,
        row_probabilities,
        col_probabilities,
        SearchMode::Profile,
        deadline,
        max_depth,
    );
    debug_assert!(matches!(search.mode, SearchMode::Profile));
    search.root_profile(state)
}

pub(crate) fn search_best_response(
    ctx: &StaticContext,
    state: &PersistentState,
    row_probabilities: &[f64],
    col_probabilities: &[f64],
    player: Player,
    deadline: Instant,
    max_depth: u8,
) -> FixedPolicySearchResult {
    let rows = legal_side_actions(ctx, state, 0);
    let cols = legal_side_actions(ctx, state, 1);
    let response_actions = if player == Player::P1 { &rows } else { &cols };
    let opponent_actions = if player == Player::P1 { &cols } else { &rows };
    let opponent_probabilities = if player == Player::P1 {
        col_probabilities
    } else {
        row_probabilities
    };
    let Some(opponent_weights) =
        Search::normalized_weights(opponent_probabilities, opponent_actions.len())
    else {
        return FixedPolicySearchResult::from_value(
            Value::UNKNOWN,
            response_actions.len(),
            0,
            SearchStats::default(),
        );
    };
    if response_actions.is_empty() || opponent_actions.is_empty() {
        return FixedPolicySearchResult::from_value(
            Value::UNKNOWN,
            response_actions.len(),
            0,
            SearchStats::default(),
        );
    }
    if response_pool_size(response_actions.len()) > 1 {
        return parallel_best_response(
            ctx,
            state,
            row_probabilities,
            col_probabilities,
            player,
            deadline,
            max_depth,
            response_actions,
            opponent_actions,
            &opponent_weights,
        );
    }
    let mut search = Search::new(
        ctx,
        row_probabilities,
        col_probabilities,
        SearchMode::Response(player),
        deadline,
        max_depth,
    );
    debug_assert!(matches!(search.mode, SearchMode::Response(_)));
    search.root_response(state, player)
}

fn parallel_best_response(
    ctx: &StaticContext,
    state: &PersistentState,
    row_probabilities: &[f64],
    col_probabilities: &[f64],
    player: Player,
    deadline: Instant,
    max_depth: u8,
    response_actions: &[SideAction],
    opponent_actions: &[SideAction],
    opponent_weights: &[(usize, f64)],
) -> FixedPolicySearchResult {
    let next = AtomicUsize::new(0);
    let output = Mutex::new(Vec::<(usize, Value, SearchStats)>::new());
    let workers = response_pool_size(response_actions.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                if index >= response_actions.len() {
                    break;
                }
                let mut search = Search::new(
                    ctx,
                    row_probabilities,
                    col_probabilities,
                    SearchMode::Response(player),
                    deadline,
                    max_depth,
                );
                let value = search.root_response_action(
                    state,
                    player,
                    &response_actions[index],
                    opponent_actions,
                    opponent_weights,
                );
                output
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push((index, value, search.stats));
            });
        }
    });
    let mut values = vec![None; response_actions.len()];
    let mut stats = SearchStats::default();
    for (index, value, worker_stats) in output
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
    {
        values[index] = Some(value);
        stats.nodes += worker_stats.nodes;
        stats.transitions += worker_stats.transitions;
        stats.policy_calls += worker_stats.policy_calls;
        stats.unresolved += worker_stats.unresolved;
        stats.stopped = stats.stopped.or(worker_stats.stopped);
    }
    let evaluated = values.iter().filter(|value| value.is_some()).count();
    let omitted = evaluated != values.len();
    let present = values.into_iter().flatten().collect::<Vec<_>>();
    if present.is_empty() {
        return FixedPolicySearchResult::from_value(
            Value::UNKNOWN,
            response_actions.len(),
            0,
            stats,
        );
    }
    let value = if player == Player::P1 {
        Value {
            lower: if omitted {
                VALUE_MIN
            } else {
                present.iter().map(|v| v.lower).fold(VALUE_MIN, f64::max)
            },
            upper: if omitted {
                VALUE_MAX
            } else {
                present.iter().map(|v| v.upper).fold(VALUE_MIN, f64::max)
            },
            complete: !omitted && present.iter().all(|v| v.complete),
        }
    } else {
        Value {
            lower: if omitted {
                VALUE_MIN
            } else {
                present.iter().map(|v| v.lower).fold(VALUE_MAX, f64::min)
            },
            upper: if omitted {
                VALUE_MAX
            } else {
                present.iter().map(|v| v.upper).fold(VALUE_MAX, f64::min)
            },
            complete: !omitted && present.iter().all(|v| v.complete),
        }
    };
    FixedPolicySearchResult::from_value(value, response_actions.len(), evaluated, stats)
}
