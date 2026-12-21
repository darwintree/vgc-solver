//! Fixed slots, no reserves. Direct damage, boosts, Protect and two known
//! timers. The lower proof may choose any subset of *our* available actions.
//! Even the coarsest cut has to account for all adversarial responses.
mod admission;
#[cfg(test)]
mod audit;
mod continuation;
mod duel;
#[cfg(test)]
mod duelcompare;
mod duo;
mod exchange;
mod finish;
mod grid;
mod guide;
mod mixture;
mod model;
mod race;
mod replies;
mod root;
mod solo;
mod target;
mod trial;
pub(super) use exchange::Exchange;
pub(super) use target::Target;
mod turn;

use super::{Certificate, Stats};
use crate::solver::prior::{CompletePolicy, CompleteSamplingConfig, CompleteSamplingSummary};
use crate::solver::sided::approx;
use crate::{
    context::{MoveCategory, MoveSpecialKind, StaticContext},
    engine::legal_side_actions,
    solver::matrix::{solve_zero_sum_matrix, MatrixScratch},
    state::PersistentState as State,
};
use mixture::safe;
use model::{Board, Game};
use rustc_hash::FxHashMap;
use std::{
    env,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

// High-bulk attrition positions need the full finite-PP horizon before their
// first faint. Keep the historical default for ordinary runs, with an
// environment override for wide-budget development searches.
const DEFAULT_MAX_STATES: usize = 1 << 20;
fn max_states() -> usize {
    env::var("VGC_DIRECT_MAX_STATES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| value >= 1 << 16)
        .unwrap_or(DEFAULT_MAX_STATES)
}
const MIN_MASS: f64 = 1. / 64.;
const MIN_GAIN: f64 = 0.1 / 32.;

fn direct_pool_size(parallel: bool) -> usize {
    if !parallel {
        return 0;
    }
    env::var("VGC_DIRECT_POOL")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| (1..=16).contains(&value))
        .unwrap_or(1)
}

fn approximate_pool_size(parallel: bool) -> usize {
    if !parallel {
        return 2;
    }
    let default = std::thread::available_parallelism()
        .map(|count| (count.get() / 2).clamp(4, 16))
        .unwrap_or(4);
    env::var("VGC_APPROX_POOL")
        .or_else(|_| env::var("VGC_DIRECT_POOL"))
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| (1..=16).contains(&value))
        .unwrap_or(default)
}

// A member with an ordinary attack initially at h PP can always act
// without Struggle for h turns. On our side only propose moves that must
// still have PP, even under repeated use. All initially available opponent
// moves are granted at every turn, apart from first-turn-only Fake Out.
fn horizon(ctx: &StaticContext, s: &State, depth: u8) -> Option<u8> {
    let mut limit = depth.min(16);
    for (team, side) in ctx.sides.iter().zip(&s.sides) {
        for (p, member) in team.team.iter().zip(&side.pokemon) {
            let mut attack = 0;
            for (m, &pp) in p.moves.iter().zip(&member.pp) {
                if pp == 0
                    || matches!(
                        m.special_kind,
                        MoveSpecialKind::Protect | MoveSpecialKind::FakeOut
                    )
                {
                    continue;
                }
                if m.category == MoveCategory::Physical
                    && m.special_kind != MoveSpecialKind::SuckerPunch
                {
                    attack = attack.max(pp);
                }
            }
            limit = limit.min(attack);
        }
    }
    (limit >= 3 && super::admission::can_factor(ctx, s, limit) && admission::supported(ctx, s))
        .then_some(limit)
}

struct Solver<'a> {
    g: &'a Game,
    side: usize,
    guide: guide::Guide,
    replies: replies::Tables,
    hints: bool,
    finisher: finish::Finish,
    race: &'a race::Race,
    solo: solo::Solo,
    duo: duo::Duo,
    lp: MatrixScratch,
    stats: Stats,
    deadline: Instant,
    probe: std::sync::Arc<trial::Probe>,
    root_cache: Arc<Mutex<FxHashMap<RootKey, Arc<RootTransition>>>>,
    target: Option<std::sync::Arc<Target>>,
    last_check: Instant,
    ended: bool,
    // Full keys include every HP endpoint. The stored effort is only a hint
    // about whether it would be worthwhile to revisit a certified lower bound.
    memo: FxHashMap<(Board, usize), (f64, f64)>,
    learned: FxHashMap<u64, continuation::Hint>,
    depth: usize,
    pp: [u8; 17],
    duel: duel::Duel,
    broad: bool,
    deep_three: bool,
    full_limit: usize,
    reduced_limit: usize,
    reply_group: u16,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) struct RootKey {
    pub side: usize,
    pub row: usize,
    pub col: usize,
    pub group: u16,
}

#[derive(Clone, Debug)]
pub(super) struct RootTransition {
    terminal: f64,
    children: Vec<(Board, f64)>,
}

impl Solver<'_> {
    // A deeper sweep can revisit an existing board as soon as more
    // effort is available. This ratio is never used to scale a score.
    fn reusable(&self, stored: f64, requested: f64) -> bool {
        stored >= requested * if self.broad { 1.0 } else { 0.4 }
    }

    fn stopped(&mut self) -> bool {
        if !self.ended && self.memo.len() >= max_states() {
            self.stats.stop = Some("capacity");
            self.ended = true;
        }
        self.ended |=
            Instant::now() >= self.deadline || self.target.as_ref().is_some_and(|t| t.reached());
        self.ended
    }

    #[inline]
    fn finish_score(&mut self, b: Board, ply: usize, s: usize) -> f64 {
        self.stats.finishing_calls += 1;
        self.finisher.score(self.g, b, ply, s)
    }

    fn value(&mut self, b: Board, ply: usize, reach: f64) -> f64 {
        let mask = b.mask();
        let count = mask.count_ones();
        if ply >= self.depth || self.ended || (count == 4 && ply >= self.full_limit) {
            return 0.;
        }
        if let Some(&(v, r)) = self.memo.get(&(b, ply)) {
            if self.reusable(r, reach) || v >= 0.9999 {
                self.stats.hits += 1;
                return v;
            }
        }
        if count == 2 {
            let floor = self.race.score(b, ply);
            if floor >= 0.9999 {
                return floor;
            }
            let v = if let Some(resource_game) =
                self.g.without_exhausted_critical(&b, ply, self.side)
            {
                let pages = duel::Pages::new(self.depth);
                let mut resource_duel =
                    duel::Duel::shared(&resource_game, self.side, &self.pp, 4, self.depth, pages);
                resource_duel.score(b, ply, &mut self.lp, self.deadline, &mut self.ended)
            } else {
                self.duel
                    .score(b, ply, &mut self.lp, self.deadline, &mut self.ended)
            }
            .max(floor);
            // A completed two-survivor duel is deterministic for its full
            // Board key. Cache it alongside the ordinary continuation values
            // so equivalent fixed-action successors share the leaf solve.
            // Interrupted work is deliberately not published.
            if !self.ended {
                let entry = self.memo.entry((b, ply)).or_default();
                entry.1 = entry.1.max(reach);
                entry.0 = entry.0.max(v);
            }
            return v;
        }
        let both = 3 << (self.side * 2);
        let mut low = 0.;
        if count == 3 {
            let duo = mask & both == both;
            if duo {
                low = self
                    .finish_score(b, ply, self.side)
                    .max(self.race.score(b, ply));
                if low < 0.95 && reach >= MIN_MASS {
                    low = low.max(
                        self.duo
                            .score(b, ply, self.race, &mut self.lp, self.deadline),
                    );
                }
                if low >= 0.95 {
                    return low;
                }
            } else if reach >= MIN_MASS {
                low = self.solo.score(self.g, b, ply, &mut self.lp, self.deadline);
                if low >= 0.95 {
                    return low;
                }
            }
            if reach < MIN_MASS
                || (!self.deep_three && ply >= self.reduced_limit)
                || ply + 1 >= self.depth
            {
                return low;
            }
            if !duo && self.finish_score(b, ply, self.side ^ 1) >= 0.99 {
                return low;
            }
        } else if reach < MIN_MASS {
            return 0.;
        }
        if self.stats.policy_calls % 128 == 0 && self.stopped() {
            return low;
        }
        let val = self.node(b, ply, reach).max(low);
        let entry = self.memo.entry((b, ply)).or_default();
        entry.1 = entry.1.max(reach);
        entry.0 = entry.0.max(val);
        entry.0
    }

    fn node(&mut self, b: Board, ply: usize, reach: f64) -> f64 {
        let t = Instant::now();
        let s = self.side;
        let own = &self.g.reduced[b.mask() as usize][s];
        let [mut rows, mut cols] = self.guide.order(self.g, b, ply, s);
        rows.retain(|&i| self.g.action_available(&b, own[i], ply));
        // Reply actions remain the original relaxed set. Removing an
        // exhausted reply without adding Struggle would make the opponent
        // weaker and could raise a lower bound unsafely.
        // A partner must still submit an action when none of its hits
        // are effective. In particular the command can affect priority,
        // redirection and Sucker Punch. Do not replace a live slot by PASS.
        let useful = |a: model::Cmd| {
            !self.g.moves[a.index()].attack()
                || (a.target() / 2 != s && self.g.damage(&self.g.turns[ply], &b, a).normal[0] > 0)
        };
        let mut forced = [true; 2];
        for pair in own {
            for (slot, &a) in pair.iter().enumerate() {
                if forced[slot] && usize::from(self.pp[a.index()]) > ply && useful(a) {
                    forced[slot] = false;
                }
            }
            if forced == [false; 2] {
                break;
            }
        }
        rows.retain(|&i| {
            own[i].iter().all(|&a| {
                if usize::from(self.pp[a.index()]) <= ply {
                    return false;
                }
                !self.hints || useful(a) || (forced[a.user() % 2] && a.target() / 2 != s)
            })
        });
        if self.hints {
            rows.truncate(if b.mask().count_ones() == 3 || ply == 1 {
                24
            } else {
                12
            });
        }
        let key = guide::cluster(self.g.max, b, ply);
        if let Some(h) = self.learned.get(&key) {
            h.reorder(&mut rows, &mut cols, !self.broad && ply >= self.full_limit);
        }
        self.stats.policy_calls += 1;
        self.stats.policy_time += t.elapsed();
        if rows.is_empty() || cols.is_empty() {
            return 0.;
        }
        self.certify_node(b, ply, reach, &rows, &cols, key)
    }
}

/// Estimate root-only pure-response envelopes from independent pilot cells.
/// This diagnostic treats the continuation scheduler as part of a frozen
/// rollout policy. It is intentionally separate from the full-game contract.
fn empirical_root_response_interval(
    values: &[Vec<f64>],
    rows: usize,
    cols: usize,
    opponent: &[f64],
    maximize: bool,
    delta_each: f64,
) -> Option<(f64, f64)> {
    if values.len() != rows.checked_mul(cols)?
        || opponent.len() != if maximize { cols } else { rows }
        || !delta_each.is_finite()
        || !(0.0..1.0).contains(&delta_each)
    {
        return None;
    }
    let mut lower: f64 = if maximize { 0.0 } else { 1.0 };
    let mut upper: f64 = if maximize { 0.0 } else { 1.0 };
    for fixed in 0..if maximize { rows } else { cols } {
        let mut mean = 0.0;
        let mut weight_square_sum = 0.0;
        for varying in 0..if maximize { cols } else { rows } {
            let index = if maximize {
                fixed * cols + varying
            } else {
                varying * cols + fixed
            };
            let samples = &values[index];
            if samples.is_empty() {
                return None;
            }
            let weight = opponent[varying] / samples.len() as f64;
            let sample_mean = samples
                .iter()
                .map(|&value| (value + 1.0) * 0.5)
                .sum::<f64>()
                / samples.len() as f64;
            mean += opponent[varying] * sample_mean;
            weight_square_sum += samples.len() as f64 * weight * weight;
        }
        let radius = ((2.0 / delta_each).ln() * weight_square_sum * 0.5).sqrt();
        if !radius.is_finite() {
            return None;
        }
        let interval = ((mean - radius).max(0.0), (mean + radius).min(1.0));
        if maximize {
            lower = lower.max(interval.0);
            upper = upper.max(interval.1);
        } else {
            lower = lower.min(interval.0);
            upper = upper.min(interval.1);
        }
    }
    Some((lower, upper))
}

fn required_validation_samples(epsilon: f64, delta: f64, components: usize) -> usize {
    let component_delta = delta / components.max(1) as f64;
    let estimate = ((2.0 / component_delta).ln() / (2.0 * epsilon * epsilon))
        .ceil()
        .max(1.0) as usize;
    let mut samples = estimate;
    while approx::hoeffding_radius(samples, component_delta).is_ok_and(|radius| radius > epsilon) {
        samples = samples.saturating_add(1);
    }
    samples
}

fn sampled_root_response_interval(
    summary: &CompleteSamplingSummary,
    fixed_actions: usize,
    opponent: &[f64],
    maximize: bool,
    delta_each: f64,
) -> Option<(f64, f64)> {
    if opponent.is_empty() || !delta_each.is_finite() || !(0.0..1.0).contains(&delta_each) {
        return None;
    }
    let mut intervals = Vec::with_capacity(fixed_actions);
    for fixed in 0..fixed_actions {
        let mut completed_sum = 0.0;
        let mut completed = 0usize;
        let mut censored = 0usize;
        for record in &summary.completed {
            if (maximize && record.row == fixed) || (!maximize && record.col == fixed) {
                completed += 1;
                completed_sum += (record.payoff + 1.0) * 0.5;
            }
        }
        for record in &summary.censored {
            if (maximize && record.row == fixed) || (!maximize && record.col == fixed) {
                censored += 1;
            }
        }
        let attempted = completed + censored;
        if attempted == 0 {
            intervals.push((0.0, 1.0));
            continue;
        }
        let base_lower = completed_sum / attempted as f64;
        let base_upper = (completed_sum + censored as f64) / attempted as f64;
        let radius = if completed == 0 {
            1.0
        } else {
            approx::hoeffding_radius(completed, delta_each).ok()?
        };
        intervals.push((
            (base_lower - radius).max(0.0),
            (base_upper + radius).min(1.0),
        ));
    }
    if maximize {
        Some((
            intervals.iter().map(|x| x.0).fold(0.0, f64::max),
            intervals.iter().map(|x| x.1).fold(0.0, f64::max),
        ))
    } else {
        Some((
            intervals.iter().map(|x| x.0).fold(1.0, f64::min),
            intervals.iter().map(|x| x.1).fold(1.0, f64::min),
        ))
    }
}

/// Build fail-closed response evidence for the root action set.
///
/// The root actions are enumerated, while every continuation remains
/// unresolved. The graph therefore returns `[0, 1]`. This evidence is kept
/// separate from the empirical restricted-response diagnostic below.
fn fail_closed_root_response(
    legal_actions: usize,
    player: approx::Player,
) -> approx::ResponseIntervalEvidence {
    let unknown_action = approx::ResponseAction::new(Vec::new()).expect("empty action is valid");
    let actions = vec![unknown_action; legal_actions];
    let root = approx::ResponseNode::with_actions(legal_actions, actions)
        .expect("legal root actions are non-empty");
    let graph = approx::ResponseIntervalGraph::new(0, vec![root]).expect("root graph is valid");
    let unexpanded = (0..legal_actions).collect();
    approx::ResponseIntervalEvidence::from_graph(
        &graph,
        player,
        legal_actions,
        legal_actions,
        unexpanded,
    )
    .expect("fail-closed root graph is valid")
}

/// Produce an explicitly marked empirical result from complete root rollouts.
/// A pilot matrix selects mixed root actions, then an independent validation
/// stream estimates that fixed rollout-policy pair. Exact direct search remains
/// the default path, and this sidecar does not claim the full-game contract.
fn run_approximate(
    ctx: &StaticContext,
    state: &State,
    side: usize,
    depth: u8,
    budget: Duration,
    started: Instant,
    parallel: bool,
    seed: u32,
) -> Option<Certificate> {
    let rows = legal_side_actions(ctx, state, 0);
    let cols = legal_side_actions(ctx, state, 1);
    if rows.is_empty() || cols.is_empty() {
        return None;
    }
    let threads = approximate_pool_size(parallel);
    let deadline = started.checked_add(budget)?;
    let position = crate::solver::prior::Position {
        ctx,
        state,
        rows: &rows,
        cols: &cols,
    };
    // One complete root-cell pass is enough to provide LP coverage. Repeating
    // the 100x100 pilot matrix consumed the 1s budget before validation could
    // run, while the independent validation stream already carries the
    // statistical interval for the fixed profile.
    // The state-conditioned continuation selector spends real transition
    // work at every sampled state. One full root pass preserves coverage of
    // all 10,000 actions while leaving the remaining budget for validation.
    let pilot_batches = 1usize;
    let mut cells = vec![0.; rows.len() * cols.len()];
    let mut cell_counts = vec![0usize; cells.len()];
    let mut pilot_values = vec![Vec::<f64>::with_capacity(pilot_batches); cells.len()];
    let mut pilot_sample_count = 0usize;
    for batch in 0..pilot_batches {
        if Instant::now() >= deadline {
            break;
        }
        let offset = 0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(batch as u64 + 1)
            ^ u64::from(seed).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let Some((sampled, count)) =
            position.estimate_complete_with_seed(threads, deadline, offset)
        else {
            break;
        };
        if sampled.len() != cells.len() {
            return None;
        }
        for (idx, value) in sampled.into_iter().enumerate() {
            if value.is_finite() {
                cells[idx] += value;
                cell_counts[idx] += 1;
                pilot_values[idx].push(value);
            }
        }
        pilot_sample_count += count;
    }
    if pilot_sample_count == 0 || cell_counts.iter().any(|&count| count == 0) {
        return None;
    }
    for (value, count) in cells.iter_mut().zip(&cell_counts) {
        *value /= *count as f64;
    }

    // The pilot matrix is used only to choose a pair of root mixed strategies.
    // Fresh trajectories below evaluate that fixed pair. The statistical
    // interval covers only this rollout-policy value and deliberately does
    // not claim to cover continuation-policy bias or omitted game-tree search.
    let validation_components = 2usize;
    let validation_requested = required_validation_samples(0.02, 0.001, validation_components);
    let config = approx::ApproxConfig::new(0.02, 0.001, validation_requested, threads);
    let mut scores = Vec::with_capacity(rows.len() * cols.len());
    for value in cells {
        let midpoint = ((value + 1.) * 0.5).clamp(0., 1.);
        scores.push(midpoint);
    }
    let mut lp = MatrixScratch::default();
    let solution = solve_zero_sum_matrix(&scores, rows.len(), cols.len(), &mut lp).ok()?;
    let response_delta = 0.001 / (rows.len() + cols.len()) as f64;
    let p1_restricted_response = empirical_root_response_interval(
        &pilot_values,
        rows.len(),
        cols.len(),
        &solution.p2,
        true,
        response_delta,
    );
    let p2_restricted_response = empirical_root_response_interval(
        &pilot_values,
        rows.len(),
        cols.len(),
        &solution.p1,
        false,
        response_delta,
    );
    let validation_seed =
        0xa54f_1c2d_93e7_b801_u64 ^ u64::from(seed).wrapping_mul(0x94d0_49bb_1331_11eb);
    let (validation_values, raw_sum, validation_attempted) = position
        .estimate_complete_mixed_with_seed(
            &solution.p1,
            &solution.p2,
            validation_requested,
            threads,
            deadline,
            validation_seed,
        )?;
    let validation_samples = validation_values.len();
    let completed_value_sum = (raw_sum + validation_samples as f64) * 0.5;
    let censored = validation_attempted.saturating_sub(validation_samples);
    let base_lower = (completed_value_sum / validation_attempted.max(1) as f64).clamp(0., 1.);
    let base_upper = ((completed_value_sum + censored as f64) / validation_attempted.max(1) as f64)
        .clamp(0., 1.);
    let estimate = ((base_lower + base_upper) * 0.5).clamp(0., 1.);
    let sample_count = validation_samples;
    let (censored_lower, censored_upper, _) = approx::empirical_interval_with_censoring(
        config,
        base_lower,
        base_upper,
        sample_count,
        validation_components,
    )
    .ok()?;
    let observations = validation_values
        .iter()
        .map(|raw| approx::TrajectoryObservation::complete_real((raw + 1.) * 0.5))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let contract_probe =
        approx::ApproximateResult::evaluate(config, &observations, None, validation_components)
            .ok()?;
    let statistical = contract_probe.confidence_radius.unwrap_or(1.);
    let approx_lower = if validation_samples == 0 {
        censored_lower
    } else {
        (base_lower - statistical).max(0.)
    };
    let approx_upper = if validation_samples == 0 {
        censored_upper
    } else {
        (base_upper + statistical).min(1.)
    };
    let approx_width = (approx_upper - approx_lower).next_up();
    // Use a short, independent response stream when the main validation
    // stream leaves time. If the budget is already consumed, retain the
    // pilot-only diagnostic and keep the value sidecar unchanged.
    let uniform_rows = vec![1.0 / rows.len() as f64; rows.len()];
    let uniform_cols = vec![1.0 / cols.len() as f64; cols.len()];
    let diagnostic_samples = 1_024usize;
    let diagnostic_delta = 0.001 / (rows.len() + cols.len()) as f64;
    let sampled_p1 = if Instant::now() < deadline {
        let config = CompleteSamplingConfig::new(
            CompletePolicy::Mixed(&uniform_rows),
            CompletePolicy::Mixed(&solution.p2),
            diagnostic_samples,
            threads,
            0x517c_c1b7_2722_0a95 ^ u64::from(seed),
        )
        .with_deadline(deadline);
        position.sample_complete(config).ok().and_then(|summary| {
            sampled_root_response_interval(
                &summary,
                rows.len(),
                &solution.p2,
                true,
                diagnostic_delta,
            )
        })
    } else {
        None
    };
    let sampled_p2 = if Instant::now() < deadline {
        let config = CompleteSamplingConfig::new(
            CompletePolicy::Mixed(&solution.p1),
            CompletePolicy::Mixed(&uniform_cols),
            diagnostic_samples,
            threads,
            0x6a09_e667_f3bc_c909 ^ u64::from(seed),
        )
        .with_deadline(deadline);
        position.sample_complete(config).ok().and_then(|summary| {
            sampled_root_response_interval(
                &summary,
                cols.len(),
                &solution.p1,
                false,
                diagnostic_delta,
            )
        })
    } else {
        None
    };
    let p1_restricted_response = sampled_p1.or(p1_restricted_response);
    let p2_restricted_response = sampled_p2.or(p2_restricted_response);
    let p1_response = fail_closed_root_response(rows.len(), approx::Player::P1);
    let p2_response = fail_closed_root_response(cols.len(), approx::Player::P2);
    let mut response_search_p1 = None;
    let mut response_search_p2 = None;
    if env::var_os("VGC_APPROX_RESPONSE").is_some() && Instant::now() < deadline {
        let response_depth = env::var("VGC_APPROX_RESPONSE_DEPTH")
            .ok()
            .and_then(|value| value.parse::<u8>().ok())
            .unwrap_or(depth.max(64));
        let result = crate::solver::sided::fixed_response::search_best_response(
            ctx,
            state,
            &solution.p1,
            &solution.p2,
            if side == 0 {
                approx::Player::P1
            } else {
                approx::Player::P2
            },
            deadline,
            response_depth,
        );
        if side == 0 {
            response_search_p1 = Some(result);
        } else {
            response_search_p2 = Some(result);
        }
        if env::var_os("VGC_APPROX_RESPONSE_TRACE").is_some() {
            eprintln!(
                "fixed-response side={} player={} interval=[{:.6},{:.6}] complete={} root={}/{} unresolved={} nodes={} transitions={} policy={} stop={:?}",
                side,
                if side == 0 { "P1" } else { "P2" },
                result.lower,
                result.upper,
                result.complete,
                result.evaluated_root_actions,
                result.legal_root_actions,
                result.unresolved,
                result.nodes,
                result.transitions,
                result.policy_calls,
                result.stop,
            );
        }
    }
    let (out_rows, out_scores) = if side == 0 {
        (vec![0], vec![vec![0.; cols.len()]])
    } else {
        (vec![0], vec![vec![0.; rows.len()]])
    };
    Some(Certificate {
        rows: out_rows,
        scores: out_scores,
        stats: Stats {
            direct: true,
            approximate: true,
            approximate_contract: false,
            approx_estimate: Some(estimate),
            approx_lower: Some(approx_lower),
            approx_upper: Some(approx_upper),
            approx_width: Some(approx_width),
            approx_epsilon: Some(config.epsilon),
            approx_delta: Some(config.delta),
            approx_samples: sample_count,
            approx_attempted_samples: validation_attempted,
            approx_statistical_radius: Some(statistical),
            approx_base_lower: Some(base_lower),
            approx_base_upper: Some(base_upper),
            approx_observed_cells: scores.len(),
            approx_censored: censored,
            approx_model_residual: None,
            approx_p1_response_lower: response_search_p1.map_or_else(
                || Some(p1_response.interval().lower()),
                |result| Some(result.lower),
            ),
            approx_p1_response_upper: response_search_p1.map_or_else(
                || Some(p1_response.interval().upper()),
                |result| Some(result.upper),
            ),
            approx_p2_response_lower: response_search_p2.map_or_else(
                || Some(p2_response.interval().lower()),
                |result| Some(result.lower),
            ),
            approx_p2_response_upper: response_search_p2.map_or_else(
                || Some(p2_response.interval().upper()),
                |result| Some(result.upper),
            ),
            approx_p1_restricted_response_lower: p1_restricted_response.map(|x| x.0),
            approx_p1_restricted_response_upper: p1_restricted_response.map(|x| x.1),
            approx_p2_restricted_response_lower: p2_restricted_response.map(|x| x.0),
            approx_p2_restricted_response_upper: p2_restricted_response.map(|x| x.1),
            approx_p1_response_complete: response_search_p1.is_some_and(|result| result.complete),
            approx_p2_response_complete: response_search_p2.is_some_and(|result| result.complete),
            approx_p1_response_unexpanded_continuations: response_search_p1.map_or_else(
                || p1_response.unexpanded_continuation_nodes().len(),
                |result| result.unresolved,
            ),
            approx_p2_response_unexpanded_continuations: response_search_p2.map_or_else(
                || p2_response.unexpanded_continuation_nodes().len(),
                |result| result.unresolved,
            ),
            approx_continuation_search: false,
            approx_continuation_phase_stride: 0,
            approx_continuation_min_width: 1,
            approx_continuation_max_width: 1,
            approx_p1_exploitability_upper: response_search_p1.map_or_else(
                || Some((p1_response.interval().upper() - censored_lower).max(0.)),
                |result| Some((result.upper - censored_lower).max(0.)),
            ),
            approx_p2_exploitability_upper: response_search_p2.map_or_else(
                || Some((censored_upper - p2_response.interval().lower()).max(0.)),
                |result| Some((censored_upper - result.lower).max(0.)),
            ),
            direct_pool: threads,
            policy_samples: pilot_sample_count + validation_attempted,
            adaptive: true,
            compact: true,
            factored: true,
            relaxed_reply_pp: true,
            horizon: depth,
            stop: Some("approximate-rollout"),
            search_time: started.elapsed(),
            ..Default::default()
        },
    })
}

#[cfg(test)]
pub(super) fn run(
    ctx: &StaticContext,
    s: &State,
    side: usize,
    depth: u8,
    budget: Duration,
    started: Instant,
    rollouts: u32,
    seed: u32,
) -> Option<Certificate> {
    run_with_workers(
        ctx, s, side, depth, budget, started, rollouts, seed, false, false, None,
    )
}

pub(super) fn run_with_workers(
    ctx: &StaticContext,
    s: &State,
    side: usize,
    depth: u8,
    budget: Duration,
    started: Instant,
    rollouts: u32,
    seed: u32,
    parallel: bool,
    approximate: bool,
    exchange: Option<Exchange>,
) -> Option<Certificate> {
    if approximate {
        return run_approximate(ctx, s, side, depth, budget, started, parallel, seed);
    }
    let depth = horizon(ctx, s, depth)?;
    let deadline = started.checked_add(budget)?;
    let pp = std::array::from_fn(|i| {
        if i == 16 {
            u8::MAX
        } else {
            s.sides[i / 8].pokemon[i / 4 % 2].pp[i % 4]
        }
    });
    let g = Game::compile_with_resources(ctx, s, depth);
    let grid = env::var("VGC_DIRECT_GRID")
        .ok()
        .and_then(|v| v.parse::<u8>().ok())
        .and_then(|level| {
            grid::run(
                &g,
                side,
                direct_pool_size(parallel) + 1,
                level,
                deadline,
                started,
            )
        });
    // When the coarse game finishes very early, the remaining budget
    // often suffices for ordinary direct search with a broader root.
    if grid
        .as_ref()
        .is_some_and(|c| c.stats.search_time >= budget / 8)
    {
        return grid;
    }
    let deadline = if grid.is_some() {
        grid::search_end(started, deadline)
    } else {
        deadline
    };
    let seed = 0x243f_6a88_85a3_08d3 + 2 * u64::from(seed);
    let g = &g;
    let pages = duel::Pages::new(depth as usize);
    let t = Instant::now();
    let guide_deadline = Instant::now() + deadline.saturating_duration_since(Instant::now()) / 8;
    let guide = guide::Guide::train(g, seed, rollouts as usize, guide_deadline);
    let training_time = t.elapsed();
    let target = exchange.as_ref().and_then(|e| e.target.clone());
    let probe = std::sync::Arc::new(trial::Probe::new());
    let root_cache = Arc::new(Mutex::new(FxHashMap::default()));
    let helper_count = direct_pool_size(parallel);
    let race = &race::Race::new(g, side);
    let create = |guide: guide::Guide| Solver {
        stats: Stats {
            direct: true,
            approximate: false,
            direct_pool: helper_count,
            adaptive: true,
            compact: true,
            factored: true,
            relaxed_reply_pp: true,
            critical_resources: g
                .root
                .critical_move
                .iter()
                .filter(|&&move_index| move_index != 0)
                .count(),
            horizon: depth,
            ..Default::default()
        },
        g,
        side,
        deadline,
        probe: probe.clone(),
        root_cache: root_cache.clone(),
        target: target.clone(),
        last_check: started,
        guide,
        hints: rollouts != 0,
        pp,
        depth: depth as usize,
        ended: false,
        broad: false,
        deep_three: env::var_os("VGC_DIRECT_DEEP_3").is_some(),
        full_limit: if env::var_os("VGC_DIRECT_DEEP_3").is_some() {
            depth as usize
        } else {
            3
        },
        reduced_limit: if env::var_os("VGC_DIRECT_DEEP_3").is_some() {
            depth as usize
        } else {
            5
        },
        reply_group: u16::MAX,
        lp: Default::default(),
        replies: Default::default(),
        memo: Default::default(),
        learned: Default::default(),
        finisher: finish::Finish::new(g),
        race,
        solo: solo::Solo::new(g, side),
        duo: duo::Duo::new(g, side),
        duel: duel::Duel::shared(g, side, &pp, 4, depth as usize, pages.clone()),
    };
    let (stats, rows, mut scores) = std::thread::scope(|scope| {
        // Each worker owns its rollout tables and multiplayer proofs.
        // Both use the same orientation, PP and horizon for the shared duels.
        let mut handles = Vec::new();
        let helpers = if parallel {
            let mut pool = Vec::with_capacity(helper_count);
            for _ in 0..helper_count {
                let mut copy = guide.clone();
                copy.samples = 0;
                let (helper, handle) = root::Partner::attach(scope, move || create(copy));
                pool.push(helper);
                handles.push(handle);
            }
            Some(pool)
        } else {
            None
        };
        let mut solver = create(guide);
        solver.stats.policy_time = training_time;
        solver.stats.rollouts = solver.guide.rollouts;
        let (rows, scores) = solver.search(helpers, exchange);
        let mut stats = solver.finish_stats();
        for h in handles {
            let peer = h.join().expect("direct proof worker failed");
            stats.policy_calls += peer.policy_calls;
            stats.policy_time += peer.policy_time;
            stats.policy_samples += peer.policy_samples;
            stats.duels += peer.duels;
            stats.states += peer.states;
            stats.values += peer.values;
            stats.transitions += peer.transitions;
            stats.hits += peer.hits;
            stats.solves += peer.solves;
            stats.finishing_calls += peer.finishing_calls;
            stats.stop = stats.stop.or(peer.stop);
        }
        (stats, rows, scores)
    });
    probe.report(side, &rows, &mut scores);
    let mut result = Certificate {
        rows,
        scores,
        stats,
    };
    if let Some(coarse) = grid {
        let grid_stats = coarse.stats;
        result.stats.grid = true;
        result.stats.states += grid_stats.states;
        result.stats.values += grid_stats.values;
        result.stats.solves += grid_stats.solves;
        result.stats.transitions += grid_stats.transitions;
        result.stats.projections += grid_stats.projections;
        result.stats.hits += grid_stats.hits;
        result.stats.refinements += grid_stats.refinements;
        result.stats.finished_depth = result.stats.finished_depth.max(grid_stats.finished_depth);
        if result.rows.is_empty() {
            result.rows = coarse.rows;
            result.scores = coarse.scores;
        } else {
            grid::merge(&mut result, coarse.rows, coarse.scores);
        }
    }
    result.stats.search_time = started.elapsed();
    if result.stats.stop.is_none() && result.stats.search_time >= budget {
        result.stats.stop = Some("time");
    }
    Some(result)
}

impl Solver<'_> {
    fn finish_stats(self) -> Stats {
        let mut stats = self.stats;
        stats.states = self.memo.len() + self.duel.evals;
        stats.values = stats.states;
        stats.duels = self.duel.evals;
        stats.hits += self.duel.hits;
        stats.transitions += self.duel.moves;
        stats.policy_samples = self.guide.samples;
        if self.ended && stats.stop.is_none() {
            stats.stop = Some("time");
        }
        stats
    }
}

#[cfg(test)]
mod finish_tests;
#[cfg(test)]
mod regression;
#[cfg(test)]
mod reply_tests;
#[cfg(test)]
mod tests;
