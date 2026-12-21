//! Adaptive root cross + tactical submatrix sampling.
//!
//! Phase 1 runs iterated best-response crosses with common random numbers (CRN)
//! so non-greedy replies (Protect, Fake Out, Helping Hand, Switch, alternate
//! targets) are discovered and cross-tested against the full action space.
//! Phase 2 evaluates the exact non-additive `K x K` submatrix over the top
//! candidates with two independent CRN streams so PCFR+ sees real interactions.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, RwLock};
use std::time::Instant;

use crate::context::StaticContext;
use crate::engine::{
    action_order::{greedy_action, sort_legal_actions},
    terminal_utility,
    turn::sample_phase,
};
use crate::state::{BattlePhase, PersistentState, SideAction, TurnScratch};

const PRIMARY_SEED: u64 = 42;
const SECOND_SEED: u64 = 997;
const MAX_CROSSES: usize = 4;
const SUBMATRIX_K: usize = 12;
const DOUBLE_SEED_K: usize = 8;
const COMPLETE_PHASE_LIMIT: usize = 128;

pub(crate) struct Position<'a> {
    pub ctx: &'a StaticContext,
    pub state: &'a PersistentState,
    pub rows: &'a [SideAction],
    pub cols: &'a [SideAction],
}

/// A fixed distribution over one side's root actions.
///
/// `Mixed` accepts non-negative finite weights and normalizes them for each
/// draw. `Pure` identifies one action by its index in `Position::rows` or
/// `Position::cols`. The policy is fixed for the whole sampling batch, so the
/// resulting records can be used to validate a frozen mixed strategy against
/// a pure response.
#[derive(Clone, Copy, Debug)]
pub(crate) enum CompletePolicy<'a> {
    Mixed(&'a [f64]),
    Pure(usize),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CompleteSamplingConfig<'a> {
    pub row: CompletePolicy<'a>,
    pub col: CompletePolicy<'a>,
    pub samples: usize,
    pub threads: usize,
    pub seed: u64,
    pub deadline: Option<Instant>,
    /// Number of continuation phases sampled after the fixed root actions.
    /// A trajectory that has not reached a terminal state by this limit is
    /// returned as censored instead of receiving a heuristic payoff.
    pub continuation_limit: usize,
}

impl<'a> CompleteSamplingConfig<'a> {
    pub(crate) fn new(
        row: CompletePolicy<'a>,
        col: CompletePolicy<'a>,
        samples: usize,
        threads: usize,
        seed: u64,
    ) -> Self {
        Self {
            row,
            col,
            samples,
            threads,
            seed,
            deadline: None,
            continuation_limit: COMPLETE_PHASE_LIMIT,
        }
    }

    pub(crate) fn with_deadline(mut self, deadline: Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    pub(crate) fn with_continuation_limit(mut self, limit: usize) -> Self {
        self.continuation_limit = limit;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompleteSamplingError {
    EmptyActionSpace,
    ZeroSamples,
    InvalidPolicyLength,
    InvalidProbability,
    ZeroPolicyMass,
    PureActionOutOfRange,
}

impl CompletePolicy<'_> {
    fn validate(self, action_count: usize) -> Result<(), CompleteSamplingError> {
        match self {
            Self::Pure(index) => {
                if index < action_count {
                    Ok(())
                } else {
                    Err(CompleteSamplingError::PureActionOutOfRange)
                }
            }
            Self::Mixed(weights) => {
                if weights.len() != action_count {
                    return Err(CompleteSamplingError::InvalidPolicyLength);
                }
                if weights.is_empty() {
                    return Err(CompleteSamplingError::EmptyActionSpace);
                }
                let mut total = 0.;
                for &weight in weights {
                    if !weight.is_finite() || weight < 0. {
                        return Err(CompleteSamplingError::InvalidProbability);
                    }
                    total += weight;
                }
                if !total.is_finite() {
                    return Err(CompleteSamplingError::InvalidProbability);
                }
                if total <= 0. {
                    return Err(CompleteSamplingError::ZeroPolicyMass);
                }
                Ok(())
            }
        }
    }

    fn choose(self, random: u64) -> usize {
        match self {
            Self::Pure(index) => index,
            Self::Mixed(weights) => weighted_index(weights, random),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompleteCensorReason {
    Deadline,
    ContinuationLimit,
    NoContinuationAction,
    TransitionUnavailable,
}

/// Audit metadata for the continuation selector used by complete rollouts.
///
/// This metadata is deliberately separate from the terminal payoff. A rollout
/// remains a complete observation only when the engine reaches a terminal
/// state. Selector fallbacks are recorded so callers cannot mistake a policy
/// failure for a proof or silently discard the affected trajectory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ContinuationPolicyMetadata {
    pub expanded_pairs: usize,
    pub max_width: usize,
    pub greedy_fallbacks: usize,
    pub unavailable_transitions: usize,
    pub deadline_stops: usize,
    pub fail_closed: bool,
}

impl ContinuationPolicyMetadata {
    fn merge(&mut self, other: Self) {
        self.expanded_pairs += other.expanded_pairs;
        self.max_width = self.max_width.max(other.max_width);
        self.greedy_fallbacks += other.greedy_fallbacks;
        self.unavailable_transitions += other.unavailable_transitions;
        self.deadline_stops += other.deadline_stops;
        self.fail_closed |= other.fail_closed;
    }
}

/// A raw completed trajectory. `payoff` is the terminal utility returned by
/// the engine in the native `[-1, 1]` convention.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CompletedTrajectory {
    pub sample_index: usize,
    pub row: usize,
    pub col: usize,
    pub seed: u64,
    pub steps: usize,
    pub payoff: f64,
    pub policy: ContinuationPolicyMetadata,
}

/// A raw trajectory for which no terminal utility was observed. Censored
/// records remain available to callers and are never converted to draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CensoredTrajectory {
    pub sample_index: usize,
    pub row: usize,
    pub col: usize,
    pub seed: u64,
    pub steps: usize,
    pub reason: CompleteCensorReason,
    pub policy: ContinuationPolicyMetadata,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CompleteCellSummary {
    pub completed: usize,
    pub censored: usize,
    pub completed_sum: f64,
}

impl CompleteCellSummary {
    pub(crate) fn attempted(self) -> usize {
        self.completed + self.censored
    }

    pub(crate) fn completed_mean(self) -> Option<f64> {
        (self.completed > 0).then_some(self.completed_sum / self.completed as f64)
    }

    /// Safe interval for the cell mean when every censored payoff is only
    /// known to lie in `[-1, 1]`.
    pub(crate) fn censor_interval(self) -> Option<(f64, f64)> {
        let attempted = self.attempted();
        if attempted == 0 {
            return None;
        }
        let mass = self.censored as f64;
        Some((
            ((self.completed_sum - mass) / attempted as f64).max(-1.),
            ((self.completed_sum + mass) / attempted as f64).min(1.),
        ))
    }
}

/// Aggregate and raw output from independent complete trajectory sampling.
///
/// `completed` and `censored` are intentionally separate. `completed_mean`
/// describes only observed terminal utilities. `censor_interval` is the
/// deterministic interval obtained by assigning the native utility bounds to
/// censored observations. It carries no statistical confidence claim.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CompleteSamplingSummary {
    pub requested: usize,
    pub attempted: usize,
    pub skipped: usize,
    pub completed: Vec<CompletedTrajectory>,
    pub censored: Vec<CensoredTrajectory>,
    pub completed_sum: f64,
    pub completed_mean: Option<f64>,
    pub completed_variance: Option<f64>,
    pub censor_interval: Option<(f64, f64)>,
    pub row_counts: Vec<usize>,
    pub col_counts: Vec<usize>,
    /// Row-major `(row, col)` aggregates with one entry per root cell.
    pub cells: Vec<CompleteCellSummary>,
    pub policy: ContinuationPolicyMetadata,
}

enum RawCompleteOutcome {
    Completed {
        steps: usize,
        payoff: f64,
    },
    Censored {
        steps: usize,
        reason: CompleteCensorReason,
    },
}

struct RawCompleteTrajectory {
    sample_index: usize,
    row: usize,
    col: usize,
    seed: u64,
    outcome: RawCompleteOutcome,
    policy: ContinuationPolicyMetadata,
}

impl CompleteSamplingSummary {
    fn from_raw(
        row_count: usize,
        col_count: usize,
        requested: usize,
        mut raw: Vec<RawCompleteTrajectory>,
    ) -> Self {
        raw.sort_by_key(|record| record.sample_index);
        let mut completed = Vec::new();
        let mut censored = Vec::new();
        let mut completed_sum = 0.;
        let mut completed_square_sum = 0.;
        let mut policy = ContinuationPolicyMetadata::default();
        let mut row_counts = vec![0; row_count];
        let mut col_counts = vec![0; col_count];
        let mut cells = vec![CompleteCellSummary::default(); row_count * col_count];

        for record in raw {
            let cell_index = (record.row < row_count && record.col < col_count)
                .then_some(record.row * col_count + record.col);
            if record.row < row_count {
                row_counts[record.row] += 1;
            }
            if record.col < col_count {
                col_counts[record.col] += 1;
            }
            match record.outcome {
                RawCompleteOutcome::Completed { steps, payoff } => {
                    completed_sum += payoff;
                    completed_square_sum += payoff * payoff;
                    if let Some(cell_index) = cell_index {
                        cells[cell_index].completed += 1;
                        cells[cell_index].completed_sum += payoff;
                    }
                    completed.push(CompletedTrajectory {
                        sample_index: record.sample_index,
                        row: record.row,
                        col: record.col,
                        seed: record.seed,
                        steps,
                        payoff,
                        policy: record.policy,
                    });
                }
                RawCompleteOutcome::Censored { steps, reason } => {
                    if let Some(cell_index) = cell_index {
                        cells[cell_index].censored += 1;
                    }
                    censored.push(CensoredTrajectory {
                        sample_index: record.sample_index,
                        row: record.row,
                        col: record.col,
                        seed: record.seed,
                        steps,
                        reason,
                        policy: record.policy,
                    });
                }
            }
            policy.merge(record.policy);
        }

        let attempted = completed.len() + censored.len();
        let completed_mean =
            (completed.len() > 0).then_some(completed_sum / completed.len() as f64);
        let completed_variance = if completed.len() > 1 {
            let n = completed.len() as f64;
            Some((completed_square_sum - completed_sum * completed_sum / n).max(0.) / (n - 1.))
        } else {
            None
        };
        let censor_interval = if attempted > 0 {
            let censored_mass = censored.len() as f64;
            Some((
                ((completed_sum - censored_mass) / attempted as f64).max(-1.),
                ((completed_sum + censored_mass) / attempted as f64).min(1.),
            ))
        } else {
            None
        };

        Self {
            requested,
            attempted,
            skipped: requested.saturating_sub(attempted),
            completed,
            censored,
            completed_sum,
            completed_mean,
            completed_variance,
            censor_interval,
            row_counts,
            col_counts,
            cells,
            policy,
        }
    }
}

fn material(ctx: &StaticContext, state: &PersistentState, side: usize) -> f64 {
    state.sides[side]
        .pokemon
        .iter()
        .zip(&ctx.sides[side].team)
        .filter(|(p, _)| !p.fainted && p.hp > 0)
        .map(|(p, sp)| 0.45 + 0.55 * p.hp as f64 / sp.max_hp.max(1) as f64)
        .sum()
}

fn attrition_state(state: &PersistentState) -> bool {
    if !matches!(state.phase, BattlePhase::Turn)
        || state.field.weather != crate::context::WeatherId::None
        || state.field.terrain != crate::context::TerrainId::None
        || state.field.trick_room_turns != 0
        || state.field.gravity_turns != 0
    {
        return false;
    }
    state.sides.iter().all(|side| {
        side.pokemon.iter().all(|p| {
            p.hp == 0
                || (p.status == crate::context::StatusId::None
                    && p.boosts == [0; 7]
                    && p.substitute_hp == 0)
        })
    })
}

fn material_utility(ctx: &StaticContext, state: &PersistentState) -> f64 {
    let own = material(ctx, state, 0);
    let foe = material(ctx, state, 1);
    ((own - foe) / (own + foe).max(0.01)).clamp(-1.0, 1.0)
}

/// A shallow action search used only inside complete rollout trajectories.
/// It keeps the deterministic scorer as the fallback, then samples a bounded
/// set of its highest-ranked actions against the current opponent action. The
/// result is a state-conditioned rollout policy, rather than a value proof.
fn lookahead_action(
    ctx: &StaticContext,
    state: &PersistentState,
    side: usize,
    opponent: Option<&SideAction>,
    seed: u64,
) -> Option<SideAction> {
    let mut actions = crate::engine::legal_side_actions(ctx, state, side);
    if actions.len() <= 1 {
        return actions.into_iter().next();
    }
    sort_legal_actions(ctx, state, side, &mut actions);
    let opponent = opponent
        .cloned()
        .or_else(|| greedy_action(ctx, state, side ^ 1))?;
    let mut scratch = TurnScratch::new();
    let mut best = None;
    let mut best_score = if side == 0 {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    };
    for (index, action) in actions.into_iter().take(6).enumerate() {
        let pair = if side == 0 {
            [&action, &opponent]
        } else {
            [&opponent, &action]
        };
        let Some(next) = sample_phase(
            ctx,
            state,
            pair,
            &mut scratch,
            seed ^ (index as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15),
        ) else {
            continue;
        };
        let score = terminal_utility(&next).unwrap_or_else(|| material_utility(ctx, &next));
        let better = if side == 0 {
            score > best_score
        } else {
            score < best_score
        };
        if better {
            best_score = score;
            best = Some(action);
        }
    }
    best.or_else(|| greedy_action(ctx, state, side))
}

/// Return the deterministic continuation pair used by the approximate
/// profile and by the independent response search.
///
/// The selector is keyed by the complete canonical persistent state. It does
/// not consume a trajectory seed, so a state reached through two different
/// chance histories receives the same continuation command. The local matrix
/// remains a scheduling heuristic. The response search treats the resulting
/// pair as a frozen policy and expands all deviations against it.
pub(crate) fn frozen_continuation_actions(
    ctx: &StaticContext,
    state: &PersistentState,
) -> Option<(SideAction, SideAction)> {
    // The fixed policy must be cheap enough to be queried at every node of a
    // response graph. `greedy_action` is a deterministic, state-conditioned
    // legal-action ordering. The richer progressive matrix remains available
    // to exploratory rollout scheduling, while this frozen policy has no
    // trajectory seed and therefore has a stable meaning for best responses.
    let row = greedy_action(ctx, state, 0)?;
    let col = greedy_action(ctx, state, 1)?;
    Some((row, col))
}

pub(super) fn pick_best_unused(scores: &[f64], used: &[bool], maximize: bool) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for (idx, (&score, &is_used)) in scores.iter().zip(used.iter()).enumerate() {
        if is_used {
            continue;
        }
        let better = match best {
            None => true,
            Some((_, prev)) => {
                if maximize {
                    score > prev + 1e-6
                } else {
                    score < prev - 1e-6
                }
            }
        };
        if better {
            best = Some((idx, score));
        }
    }
    best.map(|(idx, _)| idx)
}

pub(super) fn top_candidates(
    anchors: &[usize],
    sums: &[f64],
    limit: usize,
    maximize: bool,
) -> Vec<usize> {
    let cap = limit.min(sums.len());
    let mut out = Vec::with_capacity(cap);
    let mut in_set = vec![false; sums.len()];
    for &idx in anchors {
        if out.len() < cap && !in_set[idx] {
            in_set[idx] = true;
            out.push(idx);
        }
    }
    if out.len() < cap {
        let mut rest: Vec<usize> = (0..sums.len()).filter(|&i| !in_set[i]).collect();
        rest.sort_by(|&a, &b| {
            let ord = if maximize {
                sums[b].total_cmp(&sums[a])
            } else {
                sums[a].total_cmp(&sums[b])
            };
            ord.then_with(|| a.cmp(&b))
        });
        for idx in rest.into_iter().take(cap - out.len()) {
            out.push(idx);
        }
    }
    out
}

struct WaveState {
    generation: u64,
    remaining_helpers: usize,
    shutdown: bool,
}

struct SharedPool {
    complete: bool,
    lookahead: bool,
    wave: Mutex<WaveState>,
    wake_helpers: Condvar,
    wake_main: Condvar,
    tasks: RwLock<Vec<(usize, usize, u64)>>,
    out: Vec<AtomicU64>,
    next_task: AtomicUsize,
    aborted: AtomicBool,
}

struct HelperWaveGuard<'a>(&'a SharedPool);

impl Drop for HelperWaveGuard<'_> {
    fn drop(&mut self) {
        let mut w = self.0.wave.lock().unwrap_or_else(|e| e.into_inner());
        w.remaining_helpers = w.remaining_helpers.saturating_sub(1);
        if w.remaining_helpers == 0 {
            self.0.wake_main.notify_one();
        }
    }
}

impl SharedPool {
    fn new(max_tasks: usize, complete: bool, lookahead: bool) -> Self {
        Self {
            complete,
            lookahead,
            wave: Mutex::new(WaveState {
                generation: 0,
                remaining_helpers: 0,
                shutdown: false,
            }),
            wake_helpers: Condvar::new(),
            wake_main: Condvar::new(),
            tasks: RwLock::new(Vec::with_capacity(max_tasks)),
            out: (0..max_tasks).map(|_| AtomicU64::new(0)).collect(),
            next_task: AtomicUsize::new(0),
            aborted: AtomicBool::new(false),
        }
    }

    fn work_wave(&self, pos: &Position<'_>, deadline: Instant, scratch: &mut TurnScratch) {
        let tasks = self.tasks.read().unwrap_or_else(|e| e.into_inner());
        let len = tasks.len();
        loop {
            if self.aborted.load(Ordering::Relaxed) {
                return;
            }
            let idx = self.next_task.fetch_add(1, Ordering::Relaxed);
            if idx >= len {
                return;
            }
            if Instant::now() >= deadline {
                self.aborted.store(true, Ordering::Relaxed);
                return;
            }
            let (i, j, seed) = tasks[idx];
            match pos.play(i, j, seed, scratch, deadline, self.complete, self.lookahead) {
                Some(v) => self.out[idx].store(v.to_bits(), Ordering::Relaxed),
                None => {
                    self.aborted.store(true, Ordering::Relaxed);
                    return;
                }
            }
        }
    }

    fn helper_loop(&self, pos: &Position<'_>, deadline: Instant) {
        let mut scratch = TurnScratch::new();
        let mut seen_gen = 0u64;
        loop {
            {
                let mut w = self.wave.lock().unwrap_or_else(|e| e.into_inner());
                while !w.shutdown && w.generation == seen_gen {
                    w = self.wake_helpers.wait(w).unwrap_or_else(|e| e.into_inner());
                }
                if w.shutdown {
                    return;
                }
                seen_gen = w.generation;
            }
            let _done = HelperWaveGuard(self);
            self.work_wave(pos, deadline, &mut scratch);
        }
    }

    fn dispatch(
        &self,
        pos: &Position<'_>,
        batch: &[(usize, usize, u64)],
        dst: &mut [f64],
        helpers: usize,
        deadline: Instant,
        main_scratch: &mut TurnScratch,
    ) -> Option<()> {
        if batch.is_empty() {
            return Some(());
        }
        if helpers == 0 {
            for (&(i, j, seed), slot) in batch.iter().zip(dst.iter_mut()) {
                if Instant::now() >= deadline {
                    return None;
                }
                *slot = pos.play(
                    i,
                    j,
                    seed,
                    main_scratch,
                    deadline,
                    self.complete,
                    self.lookahead,
                )?;
            }
            return Some(());
        }
        {
            let mut tasks = self.tasks.write().unwrap_or_else(|e| e.into_inner());
            tasks.clear();
            tasks.extend_from_slice(batch);
        }
        self.next_task.store(0, Ordering::Release);
        self.aborted.store(false, Ordering::Release);
        {
            let mut w = self.wave.lock().unwrap_or_else(|e| e.into_inner());
            w.generation += 1;
            w.remaining_helpers = helpers;
            self.wake_helpers.notify_all();
        }
        self.work_wave(pos, deadline, main_scratch);
        {
            let mut w = self.wave.lock().unwrap_or_else(|e| e.into_inner());
            while w.remaining_helpers > 0 {
                w = self.wake_main.wait(w).unwrap_or_else(|e| e.into_inner());
            }
        }
        if self.aborted.load(Ordering::Acquire) {
            return None;
        }
        for (idx, slot) in dst.iter_mut().enumerate() {
            *slot = f64::from_bits(self.out[idx].load(Ordering::Relaxed));
        }
        Some(())
    }

    fn shutdown(&self) {
        let mut w = self.wave.lock().unwrap_or_else(|e| e.into_inner());
        w.shutdown = true;
        self.wake_helpers.notify_all();
    }
}

impl Position<'_> {
    /// Sample independent complete trajectories under two fixed root
    /// policies. The continuation after the selected root actions follows the
    /// existing deterministic greedy scheduler. Every trajectory is retained
    /// as either a terminal observation or an explicit censoring record.
    pub(crate) fn sample_complete(
        &self,
        config: CompleteSamplingConfig<'_>,
    ) -> Result<CompleteSamplingSummary, CompleteSamplingError> {
        let (row_count, col_count) = (self.rows.len(), self.cols.len());
        if row_count == 0 || col_count == 0 {
            return Err(CompleteSamplingError::EmptyActionSpace);
        }
        if config.samples == 0 {
            return Err(CompleteSamplingError::ZeroSamples);
        }
        config.row.validate(row_count)?;
        config.col.validate(col_count)?;

        let workers = config.threads.clamp(1, 64);
        let next_sample = AtomicUsize::new(0);
        let raw = Mutex::new(Vec::with_capacity(config.samples));

        std::thread::scope(|scope| {
            for _ in 1..workers {
                let _ = std::thread::Builder::new().spawn_scoped(scope, || {
                    self.sample_complete_worker(&config, &next_sample, &raw)
                });
            }
            self.sample_complete_worker(&config, &next_sample, &raw);
        });

        let raw = raw
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(CompleteSamplingSummary::from_raw(
            row_count,
            col_count,
            config.samples,
            raw,
        ))
    }

    fn sample_complete_worker(
        &self,
        config: &CompleteSamplingConfig<'_>,
        next_sample: &AtomicUsize,
        raw: &Mutex<Vec<RawCompleteTrajectory>>,
    ) {
        let mut scratch = TurnScratch::new();
        loop {
            let sample_index = next_sample.fetch_add(1, Ordering::Relaxed);
            if sample_index >= config.samples {
                return;
            }
            if config
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return;
            }

            // The policy draws and the battle RNG use disjoint deterministic
            // streams. No cell shares a random stream with another sample.
            let row_random = trajectory_seed(config.seed ^ 0x243f_6a88_85a3_08d3, sample_index, 0);
            let col_random = trajectory_seed(config.seed ^ 0x1319_8a2e_0370_7344, sample_index, 0);
            let row = config.row.choose(row_random);
            let col = config.col.choose(col_random);
            let seed = trajectory_seed(
                config.seed ^ 0xa409_3822_299f_31d0,
                sample_index,
                row ^ col.rotate_left(16),
            );
            let (outcome, policy) = self.play_complete(
                row,
                col,
                seed,
                &mut scratch,
                config.deadline,
                config.continuation_limit,
            );
            raw.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(RawCompleteTrajectory {
                    sample_index,
                    row,
                    col,
                    seed,
                    outcome,
                    policy,
                });
        }
    }

    fn play_complete(
        &self,
        row: usize,
        col: usize,
        seed: u64,
        scratch: &mut TurnScratch,
        deadline: Option<Instant>,
        continuation_limit: usize,
    ) -> (RawCompleteOutcome, ContinuationPolicyMetadata) {
        let mut policy = ContinuationPolicyMetadata::default();
        let mut state = match sample_phase(
            self.ctx,
            self.state,
            [&self.rows[row], &self.cols[col]],
            scratch,
            seed,
        ) {
            Some(state) => state,
            None => {
                return (
                    RawCompleteOutcome::Censored {
                        steps: 0,
                        reason: CompleteCensorReason::TransitionUnavailable,
                    },
                    policy,
                )
            }
        };
        let mut steps = 1;

        for phase in 0..continuation_limit {
            if let Some(payoff) = terminal_utility(&state) {
                return (RawCompleteOutcome::Completed { steps, payoff }, policy);
            }
            if deadline.is_some_and(|limit| Instant::now() >= limit) {
                policy.deadline_stops += 1;
                policy.fail_closed = true;
                return (
                    RawCompleteOutcome::Censored {
                        steps,
                        reason: CompleteCensorReason::Deadline,
                    },
                    policy,
                );
            }
            let (row_action, col_action) = match frozen_continuation_actions(self.ctx, &state) {
                Some(pair) => pair,
                None => {
                    policy.fail_closed = true;
                    return (
                        RawCompleteOutcome::Censored {
                            steps,
                            reason: CompleteCensorReason::NoContinuationAction,
                        },
                        policy,
                    );
                }
            };
            let stream = seed ^ (phase as u64 + 1).wrapping_mul(0xd134_2543_3de8_2ef9);
            state = match sample_phase(
                self.ctx,
                &state,
                [&row_action, &col_action],
                scratch,
                stream,
            ) {
                Some(state) => state,
                None => {
                    policy.fail_closed = true;
                    return (
                        RawCompleteOutcome::Censored {
                            steps,
                            reason: CompleteCensorReason::TransitionUnavailable,
                        },
                        policy,
                    );
                }
            };
            steps += 1;
        }

        if let Some(payoff) = terminal_utility(&state) {
            (RawCompleteOutcome::Completed { steps, payoff }, policy)
        } else {
            (
                RawCompleteOutcome::Censored {
                    steps,
                    reason: CompleteCensorReason::ContinuationLimit,
                },
                policy,
            )
        }
    }

    fn play(
        &self,
        i: usize,
        j: usize,
        seed: u64,
        scratch: &mut TurnScratch,
        deadline: Instant,
        complete: bool,
        lookahead: bool,
    ) -> Option<f64> {
        let mut state = sample_phase(
            self.ctx,
            self.state,
            [&self.rows[i], &self.cols[j]],
            scratch,
            seed,
        )?;
        let mut turns = 1;
        // A pivot/replacement isn't a turn. The complete path keeps sampling
        // until the simulator reports a terminal game. A trajectory which
        // still has no terminal outcome at the safety limit is censored and
        // returned as NaN, so it can never be mistaken for a draw.
        let limit = if complete { COMPLETE_PHASE_LIMIT } else { 4 };
        for phase in 1..=limit {
            if let Some(value) = terminal_utility(&state) {
                return Some(if complete {
                    value
                } else {
                    value * (1. - 0.04 * turns as f64)
                });
            }
            if Instant::now() >= deadline {
                return None;
            }
            let use_lookahead = lookahead && phase < 2 && attrition_state(&state);
            let (a, b) = if complete {
                let Some(pair) = frozen_continuation_actions(self.ctx, &state) else {
                    return Some(f64::NAN);
                };
                pair
            } else {
                let Some(a) = (if use_lookahead {
                    lookahead_action(self.ctx, &state, 0, None, seed ^ phase as u64)
                } else {
                    greedy_action(self.ctx, &state, 0)
                }) else {
                    return Some(f64::NAN);
                };
                let Some(b) = (if use_lookahead {
                    lookahead_action(self.ctx, &state, 1, Some(&a), seed ^ (phase as u64 + 1))
                } else {
                    greedy_action(self.ctx, &state, 1)
                }) else {
                    return Some(f64::NAN);
                };
                (a, b)
            };
            turns += usize::from(matches!(state.phase, BattlePhase::Turn));
            let stream = seed ^ (phase as u64).wrapping_mul(0xd1342543de82ef95);
            state = sample_phase(self.ctx, &state, [&a, &b], scratch, stream)?;
        }
        if complete {
            Some(f64::NAN)
        } else {
            let a = material(self.ctx, &state, 0);
            let b = material(self.ctx, &state, 1);
            Some(((a - b) / (a + b).max(0.01)) * (1. - 0.04 * turns as f64))
        }
    }

    pub(crate) fn estimate(&self, threads: usize, deadline: Instant) -> Option<Vec<f64>> {
        self.estimate_with_seed(threads, deadline, 0)
            .map(|(cells, _)| cells)
    }

    pub(crate) fn estimate_with_seed(
        &self,
        threads: usize,
        deadline: Instant,
        seed_offset: u64,
    ) -> Option<(Vec<f64>, usize)> {
        let (m, n) = (self.rows.len(), self.cols.len());
        let max_batch = (m + n).max(SUBMATRIX_K * SUBMATRIX_K + DOUBLE_SEED_K * DOUBLE_SEED_K);
        let workers = threads.clamp(1, 64);
        let helpers = workers - 1;
        let pool = SharedPool::new(max_batch, false, false);
        let mut main_scratch = TurnScratch::new();

        std::thread::scope(|scope| {
            let mut spawned = 0usize;
            for _ in 0..helpers {
                if std::thread::Builder::new()
                    .spawn_scoped(scope, || pool.helper_loop(self, deadline))
                    .is_ok()
                {
                    spawned += 1;
                }
            }
            let result =
                self.run_estimate_waves(&pool, spawned, deadline, &mut main_scratch, seed_offset);
            pool.shutdown();
            result
        })
    }

    pub(crate) fn estimate_complete_with_seed(
        &self,
        threads: usize,
        deadline: Instant,
        seed_offset: u64,
    ) -> Option<(Vec<f64>, usize)> {
        let (m, n) = (self.rows.len(), self.cols.len());
        let max_batch = m.saturating_mul(n).max(1);
        let workers = threads.clamp(1, 64);
        let helpers = workers - 1;
        // Keep the pilot matrix cheap. It supplies the action coverage used by
        // the LP, while the fresh validation stream may use the richer policy.
        let pool = SharedPool::new(max_batch, true, false);
        let mut main_scratch = TurnScratch::new();

        std::thread::scope(|scope| {
            let mut spawned = 0usize;
            for _ in 0..helpers {
                if std::thread::Builder::new()
                    .spawn_scoped(scope, || pool.helper_loop(self, deadline))
                    .is_ok()
                {
                    spawned += 1;
                }
            }
            let result =
                self.run_complete_matrix(&pool, spawned, deadline, &mut main_scratch, seed_offset);
            pool.shutdown();
            result
        })
    }

    /// Evaluate a fixed pair of root mixed strategies with fresh complete
    /// trajectories. This is the validation phase of the approximate path.
    /// It estimates the value of the sampled rollout policy pair and never
    /// treats an unobserved root cell as a value estimate.
    pub(crate) fn estimate_complete_mixed_with_seed(
        &self,
        row_probs: &[f64],
        col_probs: &[f64],
        samples: usize,
        threads: usize,
        deadline: Instant,
        seed_offset: u64,
    ) -> Option<(Vec<f64>, f64, usize)> {
        if row_probs.len() != self.rows.len() || col_probs.len() != self.cols.len() || samples == 0
        {
            return None;
        }
        let workers = threads.clamp(1, 64);
        let helpers = workers - 1;
        // Validate the same frozen continuation policy used by the pilot
        // matrix. A different selector here would turn the LP profile and the
        // validation stream into two unrelated policies.
        let pool = SharedPool::new(samples, true, false);
        let mut main_scratch = TurnScratch::new();
        std::thread::scope(|scope| {
            let mut spawned = 0usize;
            for _ in 0..helpers {
                if std::thread::Builder::new()
                    .spawn_scoped(scope, || pool.helper_loop(self, deadline))
                    .is_ok()
                {
                    spawned += 1;
                }
            }
            let mut tasks = Vec::with_capacity(samples);
            for sample in 0..samples {
                if Instant::now() >= deadline {
                    pool.shutdown();
                    return None;
                }
                let random = trajectory_seed(seed_offset, sample, sample ^ 0x5a5a);
                let row = weighted_index(row_probs, random);
                let col = weighted_index(col_probs, random.rotate_left(23));
                let seed = trajectory_seed(
                    seed_offset ^ (sample as u64).wrapping_mul(0x94d0_49bb_1331_11eb),
                    row,
                    col,
                );
                tasks.push((row, col, seed));
            }
            let mut output = vec![0.; samples];
            let result = pool
                .dispatch(
                    self,
                    &tasks,
                    &mut output,
                    spawned,
                    deadline,
                    &mut main_scratch,
                )
                .and_then(|_| {
                    let values = output
                        .into_iter()
                        .filter(|v| v.is_finite())
                        .collect::<Vec<_>>();
                    let sum = values.iter().sum::<f64>();
                    Some((values, sum, samples))
                });
            pool.shutdown();
            result
        })
    }

    fn run_complete_matrix(
        &self,
        pool: &SharedPool,
        helpers: usize,
        deadline: Instant,
        main_scratch: &mut TurnScratch,
        seed_offset: u64,
    ) -> Option<(Vec<f64>, usize)> {
        let (m, n) = (self.rows.len(), self.cols.len());
        let mut tasks = Vec::with_capacity(m.saturating_mul(n));
        for i in 0..m {
            for j in 0..n {
                if Instant::now() >= deadline {
                    return None;
                }
                tasks.push((i, j, trajectory_seed(seed_offset, i, j)));
            }
        }
        let mut samples = vec![0.; tasks.len()];
        pool.dispatch(self, &tasks, &mut samples, helpers, deadline, main_scratch)?;
        let mut sums = vec![0.; m * n];
        let mut counts = vec![0usize; m * n];
        for (idx, value) in samples.into_iter().enumerate() {
            if value.is_finite() {
                sums[idx] = value;
                counts[idx] = 1;
            }
        }
        let sample_count = counts.iter().sum();
        for (value, count) in sums.iter_mut().zip(counts) {
            if count == 0 {
                *value = f64::NAN;
            }
        }
        Some((sums, sample_count))
    }

    fn run_estimate_waves(
        &self,
        pool: &SharedPool,
        helpers: usize,
        deadline: Instant,
        main_scratch: &mut TurnScratch,
        seed_offset: u64,
    ) -> Option<(Vec<f64>, usize)> {
        let (m, n) = (self.rows.len(), self.cols.len());
        let mut sums = vec![0f64; m * n];
        let mut counts = vec![0u8; m * n];
        let mut row_sums = vec![0f64; m];
        let mut col_sums = vec![0f64; n];
        let mut used_row = vec![false; m];
        let mut used_col = vec![false; n];
        let mut anchor_rows = Vec::with_capacity(MAX_CROSSES);
        let mut anchor_cols = Vec::with_capacity(MAX_CROSSES);
        let mut tasks = Vec::with_capacity(m + n);
        let mut samples = vec![0f64; m + n];

        let mut next_r = 0usize;
        let mut next_c = 0usize;
        for round in 0..MAX_CROSSES {
            if Instant::now() >= deadline {
                break;
            }
            let r = next_r;
            let c = next_c;
            tasks.clear();
            for i in 0..m {
                tasks.push((i, c, PRIMARY_SEED ^ seed_offset));
            }
            for j in 0..n {
                tasks.push((r, j, PRIMARY_SEED ^ seed_offset));
            }
            if pool
                .dispatch(
                    self,
                    &tasks,
                    &mut samples[..m + n],
                    helpers,
                    deadline,
                    main_scratch,
                )
                .is_none()
            {
                break;
            }
            used_row[r] = true;
            used_col[c] = true;
            anchor_rows.push(r);
            anchor_cols.push(c);
            for i in 0..m {
                let v = samples[i];
                row_sums[i] += v;
                let idx = i * n + c;
                if counts[idx] == 0 {
                    sums[idx] = v;
                    counts[idx] = 1;
                }
            }
            for j in 0..n {
                let v = samples[m + j];
                col_sums[j] += v;
                let idx = r * n + j;
                if counts[idx] == 0 {
                    sums[idx] = v;
                    counts[idx] = 1;
                }
            }
            if round + 1 < MAX_CROSSES {
                // Rounds 1-2: direct best response to the opponent's last anchor.
                // Round 3: highest-mean unsampled candidate across all anchors so far.
                let (r_scores, c_scores) = if round < 2 {
                    (&samples[..m], &samples[m..m + n])
                } else {
                    (&row_sums[..], &col_sums[..])
                };
                match (
                    pick_best_unused(r_scores, &used_row, true),
                    pick_best_unused(c_scores, &used_col, false),
                ) {
                    (Some(nr), Some(nc)) => {
                        next_r = nr;
                        next_c = nc;
                    }
                    _ => break,
                }
            }
        }
        let rounds = anchor_rows.len();
        if rounds == 0 {
            return None;
        }

        // Phase 2: fill the exact non-additive KxK tactical submatrix over top
        // candidates (plus a second CRN stream on the top core) while time allows.
        if Instant::now() < deadline {
            let top_r = top_candidates(&anchor_rows, &row_sums, SUBMATRIX_K, true);
            let top_c = top_candidates(&anchor_cols, &col_sums, SUBMATRIX_K, false);
            tasks.clear();
            for &i in &top_r {
                for &j in &top_c {
                    if counts[i * n + j] == 0 {
                        tasks.push((i, j, PRIMARY_SEED ^ seed_offset));
                    }
                }
            }
            let core_r = top_r.len().min(DOUBLE_SEED_K);
            let core_c = top_c.len().min(DOUBLE_SEED_K);
            for &i in &top_r[..core_r] {
                for &j in &top_c[..core_c] {
                    tasks.push((i, j, SECOND_SEED ^ seed_offset));
                }
            }
            if !tasks.is_empty() {
                let mut sub_out = vec![0f64; tasks.len()];
                if pool
                    .dispatch(self, &tasks, &mut sub_out, helpers, deadline, main_scratch)
                    .is_some()
                {
                    for (&(i, j, _), &v) in tasks.iter().zip(sub_out.iter()) {
                        let idx = i * n + j;
                        sums[idx] += v;
                        counts[idx] += 1;
                    }
                }
            }
        }

        // Additive completion anchored on the sampled cross intersections.
        // Direct observations (crosses + KxK tactical submatrix) are preserved.
        let scale = 1. / rounds as f64;
        let center = anchor_rows.iter().map(|&r| row_sums[r]).sum::<f64>() * scale * scale;
        for (idx, value) in sums.iter_mut().enumerate() {
            *value = if counts[idx] > 0 {
                *value / counts[idx] as f64
            } else {
                ((row_sums[idx / n] + col_sums[idx % n]) * scale - center).clamp(-1., 1.)
            };
        }
        let sample_count = counts.iter().map(|&count| usize::from(count)).sum();
        Some((sums, sample_count))
    }
}

fn trajectory_seed(base: u64, row: usize, col: usize) -> u64 {
    let mut value = base
        ^ (row as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (col as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn weighted_index(weights: &[f64], random: u64) -> usize {
    let total = weights.iter().copied().sum::<f64>().max(f64::EPSILON);
    let mut target = (random as f64 / u64::MAX as f64) * total;
    let mut last_positive = None;
    for (index, &weight) in weights.iter().enumerate() {
        let weight = weight.max(0.);
        if weight == 0. {
            continue;
        }
        last_positive = Some(index);
        if target < weight {
            return index;
        }
        target -= weight;
    }
    last_positive.unwrap_or_else(|| weights.len().saturating_sub(1))
}

#[cfg(test)]
mod complete_sampling_tests {
    use super::*;

    #[test]
    fn fixed_policy_validates_mixed_and_pure_response() {
        let mixed = CompletePolicy::Mixed(&[0., 2., 1.]);
        assert!(mixed.validate(3).is_ok());
        assert_eq!(mixed.choose(0), 1);
        assert_eq!(CompletePolicy::Mixed(&[1., 0.]).choose(u64::MAX), 0);
        assert_eq!(CompletePolicy::Pure(2).choose(0), 2);
        assert_eq!(
            CompletePolicy::Mixed(&[0., 0.]).validate(2),
            Err(CompleteSamplingError::ZeroPolicyMass)
        );
        assert_eq!(
            CompletePolicy::Mixed(&[1., f64::NAN]).validate(2),
            Err(CompleteSamplingError::InvalidProbability)
        );
        assert_eq!(
            CompletePolicy::Pure(3).validate(3),
            Err(CompleteSamplingError::PureActionOutOfRange)
        );
    }

    #[test]
    fn summary_retains_raw_completed_and_censored_records() {
        let raw = vec![
            RawCompleteTrajectory {
                sample_index: 2,
                row: 1,
                col: 0,
                seed: 12,
                policy: ContinuationPolicyMetadata::default(),
                outcome: RawCompleteOutcome::Censored {
                    steps: 4,
                    reason: CompleteCensorReason::ContinuationLimit,
                },
            },
            RawCompleteTrajectory {
                sample_index: 0,
                row: 0,
                col: 1,
                seed: 10,
                policy: ContinuationPolicyMetadata::default(),
                outcome: RawCompleteOutcome::Completed {
                    steps: 3,
                    payoff: 1.,
                },
            },
            RawCompleteTrajectory {
                sample_index: 1,
                row: 1,
                col: 0,
                seed: 11,
                policy: ContinuationPolicyMetadata::default(),
                outcome: RawCompleteOutcome::Completed {
                    steps: 5,
                    payoff: -1.,
                },
            },
        ];
        let summary = CompleteSamplingSummary::from_raw(2, 2, 4, raw);

        assert_eq!(summary.requested, 4);
        assert_eq!(summary.attempted, 3);
        assert_eq!(summary.skipped, 1);
        assert_eq!(summary.completed.len(), 2);
        assert_eq!(summary.censored.len(), 1);
        assert_eq!(summary.completed[0].sample_index, 0);
        assert_eq!(summary.censored[0].sample_index, 2);
        assert_eq!(summary.completed_sum, 0.);
        assert_eq!(summary.completed_mean, Some(0.));
        assert_eq!(summary.row_counts, vec![1, 2]);
        assert_eq!(summary.col_counts, vec![2, 1]);
        assert_eq!(summary.cells[2].completed, 1);
        assert_eq!(summary.cells[2].censored, 1);
        assert_eq!(summary.cells[2].censor_interval(), Some((-1., 0.)));
        assert_eq!(summary.censor_interval, Some((-1. / 3., 1. / 3.)));
    }

    #[test]
    fn config_keeps_deadline_and_continuation_limit_explicit() {
        let deadline = Instant::now();
        let config = CompleteSamplingConfig::new(
            CompletePolicy::Mixed(&[0.5, 0.5]),
            CompletePolicy::Pure(1),
            32,
            4,
            99,
        )
        .with_deadline(deadline)
        .with_continuation_limit(7);
        assert_eq!(config.samples, 32);
        assert_eq!(config.threads, 4);
        assert_eq!(config.seed, 99);
        assert_eq!(config.deadline, Some(deadline));
        assert_eq!(config.continuation_limit, 7);
    }

    #[test]
    fn complete_sampler_returns_raw_records_for_a_fixed_pure_response() {
        let (ctx, state) = crate::solver::search::tests::deterministic_ko();
        let rows = crate::engine::actions::legal_side_actions(&ctx, &state, 0);
        let cols = crate::engine::actions::legal_side_actions(&ctx, &state, 1);
        assert!(!rows.is_empty() && !cols.is_empty());
        let position = Position {
            ctx: &ctx,
            state: &state,
            rows: &rows,
            cols: &cols,
        };
        let summary = position
            .sample_complete(
                CompleteSamplingConfig::new(
                    CompletePolicy::Pure(0),
                    CompletePolicy::Pure(0),
                    8,
                    2,
                    1234,
                )
                .with_continuation_limit(8),
            )
            .unwrap();

        assert_eq!(summary.requested, 8);
        assert_eq!(summary.attempted, 8);
        assert_eq!(summary.skipped, 0);
        assert_eq!(summary.row_counts, vec![8]);
        assert_eq!(summary.col_counts, vec![8]);
        assert_eq!(summary.completed.len() + summary.censored.len(), 8);
        assert!(summary
            .completed
            .iter()
            .all(|trajectory| trajectory.row == 0 && trajectory.col == 0));
        assert!(summary
            .censored
            .iter()
            .all(|trajectory| trajectory.row == 0 && trajectory.col == 0));
    }
}
