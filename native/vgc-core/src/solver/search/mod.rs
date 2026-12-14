//! Core bounded solve loop and the M3-ready shared solver state.
//!
//! Mirrors `solveSync` in `src/bounded-solver.ts` for the single-threaded lane.
//! All shared state lives behind interior mutability so M3 workers can later
//! run the same frontier/backup functions concurrently.

mod forced_switch;
pub mod ops;

#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use crate::context::StaticContext;
use crate::solver::arena::BoundSnapshot;
use crate::solver::arena::{ChunkedArena, NodeId, PpTemplateCache, ShardedTT};
use crate::solver::backup::{backup_from, BackupScratch};
use crate::solver::dominance::{apply_exact_wakes, DominanceIndex, ExactWakeEvent};
use crate::solver::frontier::{
    find_any_frontier, select_frontier, FrontierAction, FrontierConfig, FrontierScratch,
    SelectionPolicy,
};
use crate::solver::matrix::{solve_matrix_fast, FastSolveHints, MatrixScratch};
use crate::solver::signatures::MonotoneAnalyzer;
use crate::state::{PersistentState, SideAction, TurnScratch};

/// Anytime solver configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundedSolveOptions {
    pub tolerance: f64,
    /// Wall-clock budget in milliseconds. Zero disables the budget.
    pub max_search_ms: u64,
    pub max_nodes: usize,
    pub warm_start_root: bool,
    pub lazy_cells: bool,
    /// Allow the root rollout to guide frontier ordering.
    pub enable_prior: bool,
    pub selection_policy: SelectionPolicy,
    pub threads: usize,
}

impl Default for BoundedSolveOptions {
    fn default() -> Self {
        Self {
            tolerance: 1e-3,
            max_search_ms: 0,
            max_nodes: 500_000,
            warm_start_root: true,
            lazy_cells: true,
            enable_prior: true,
            selection_policy: SelectionPolicy::Auto,
            threads: 1,
        }
    }
}

/// Lock-free counters shared by every worker.
#[derive(Debug, Default)]
pub struct AtomicSolveStats {
    pub expanded_states: AtomicU64,
    pub solved_states: AtomicU64,
    pub discovered_states: AtomicU64,
    pub transition_calls: AtomicU64,
    pub simulator_runs: AtomicU64,
    pub memo_hits: AtomicU64,
    pub pp_cache_hits: AtomicU64,
    pub backup_updates: AtomicU64,
    pub expanded_cells: AtomicU64,
    pub matrix_solves: AtomicU64,
    pub terminal_envelopes: AtomicU64,
    pub monotone_updates: AtomicU64,
    pub pp_bound_updates: AtomicU64,
    pub box_splits: AtomicU64,
    pub equiv_cells_filled: AtomicU64,
    pub protect_contractions: AtomicU64,
    pub gpu_prior_calls: AtomicU64,
    /// Fractional milliseconds stored as raw f64 bits.
    pub gpu_prior_ms_bits: AtomicU64,
}

impl AtomicSolveStats {
    pub fn new() -> Self {
        Self::default()
    }

    fn load_all(&self) -> [u64; 17] {
        [
            self.expanded_states.load(Ordering::Relaxed),
            self.solved_states.load(Ordering::Relaxed),
            self.discovered_states.load(Ordering::Relaxed),
            self.transition_calls.load(Ordering::Relaxed),
            self.simulator_runs.load(Ordering::Relaxed),
            self.memo_hits.load(Ordering::Relaxed),
            self.pp_cache_hits.load(Ordering::Relaxed),
            self.backup_updates.load(Ordering::Relaxed),
            self.expanded_cells.load(Ordering::Relaxed),
            self.matrix_solves.load(Ordering::Relaxed),
            self.terminal_envelopes.load(Ordering::Relaxed),
            self.monotone_updates.load(Ordering::Relaxed),
            self.pp_bound_updates.load(Ordering::Relaxed),
            self.box_splits.load(Ordering::Relaxed),
            self.equiv_cells_filled.load(Ordering::Relaxed),
            self.protect_contractions.load(Ordering::Relaxed),
            self.gpu_prior_calls.load(Ordering::Relaxed),
        ]
    }
}

/// Plain-value snapshot of AtomicSolveStats plus timing and node count.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SnapshotStats {
    pub expanded_states: u64,
    pub solved_states: u64,
    pub discovered_states: u64,
    pub transition_calls: u64,
    pub simulator_runs: u64,
    pub memo_hits: u64,
    pub pp_cache_hits: u64,
    pub backup_updates: u64,
    pub expanded_cells: u64,
    pub matrix_solves: u64,
    pub terminal_envelopes: u64,
    pub monotone_updates: u64,
    pub pp_bound_updates: u64,
    pub box_splits: u64,
    pub equiv_cells_filled: u64,
    pub protect_contractions: u64,
    pub gpu_prior_calls: u64,
    pub gpu_prior_ms: f64,
    pub prepare_ms: f64,
    pub search_ms: f64,
    pub nodes: usize,
}

impl AtomicSolveStats {
    pub fn snapshot(&self, nodes: usize, prepare_ms: f64, search_ms: f64) -> SnapshotStats {
        let s = self.load_all();
        SnapshotStats {
            expanded_states: s[0],
            solved_states: s[1],
            discovered_states: s[2],
            transition_calls: s[3],
            simulator_runs: s[4],
            memo_hits: s[5],
            pp_cache_hits: s[6],
            backup_updates: s[7],
            expanded_cells: s[8],
            matrix_solves: s[9],
            terminal_envelopes: s[10],
            monotone_updates: s[11],
            pp_bound_updates: s[12],
            box_splits: s[13],
            equiv_cells_filled: s[14],
            protect_contractions: s[15],
            gpu_prior_calls: s[16],
            gpu_prior_ms: f64::from_bits(self.gpu_prior_ms_bits.load(Ordering::Relaxed)),
            prepare_ms,
            search_ms,
            nodes,
        }
    }
}

/// Solver output: a certified interval plus root matrices and strategies.
#[derive(Debug, Clone, PartialEq)]
pub struct BoundedSolveResult {
    pub value: f64,
    pub lower_bound: f64,
    pub upper_bound: f64,
    pub value_error_bound: f64,
    pub converged: bool,
    pub exact: bool,
    pub stop_reason: Option<String>,
    pub root_actions1: Vec<SideAction>,
    pub root_actions2: Vec<SideAction>,
    pub p1_strategy: Vec<f64>,
    pub p2_strategy: Vec<f64>,
    pub payoff_matrix: Vec<f64>,
    pub payoff_matrix_lower: Vec<f64>,
    pub payoff_matrix_upper: Vec<f64>,
    pub stats: SnapshotStats,
}

/// Every lock-free resource one solve shares with its workers.
pub struct SharedSolver {
    pub ctx: StaticContext,
    pub analyzer: MonotoneAnalyzer,
    pub arena: ChunkedArena,
    pub tt: ShardedTT,
    pub dominance: DominanceIndex,
    pub pp_cache: PpTemplateCache,
    pub root_id: NodeId,
    pub root_is_large_matrix: AtomicBool,
    pub options: BoundedSolveOptions,
    pub stats: AtomicSolveStats,
    pub start_instant: Instant,
    pub deadline: Option<Instant>,
    pub limit_reached: AtomicBool,
    pub stop_reason: Mutex<Option<String>>,
}

impl SharedSolver {
    pub fn timed_out(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    pub fn set_stop_reason(&self, reason: &str) {
        let mut guard = self.stop_reason.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(reason.to_string());
        }
    }

    pub(crate) fn stop_reason(&self) -> Option<String> {
        self.stop_reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn root_bound(&self) -> BoundSnapshot {
        self.arena.get(self.root_id).bound.read()
    }

    pub fn is_converged(&self) -> bool {
        let bound = self.root_bound();
        bound.upper - bound.lower <= self.options.tolerance
    }

    /// Consume all registration or propagation output before reusing scratch.
    pub(crate) fn drain_propagation(&self, scratch: &mut BackupScratch) {
        let out = &mut scratch.prop_out;
        self.stats
            .monotone_updates
            .fetch_add(out.monotone_updates, Ordering::Relaxed);
        self.stats
            .pp_bound_updates
            .fetch_add(out.pp_updates, Ordering::Relaxed);
        crate::solver::dominance::apply_lazy_wakes(
            &self.arena,
            &out.lazy_wakes,
            &mut scratch.dirty_parents,
        );
        let mut peers = std::mem::take(&mut out.updated_nodes);
        out.clear();
        for id in peers.drain(..) {
            self.enqueue_parent_links(id, scratch);
        }
        scratch.prop_out.updated_nodes = peers;
    }

    /// Marks every parent cell of a child dirty and queues the parents.
    pub fn enqueue_parent_links(&self, child_id: NodeId, scratch: &mut BackupScratch) {
        let Some(child) = self.arena.try_get(child_id) else {
            return;
        };
        scratch.parent_links.clear();
        scratch.parent_links.extend(child.snapshot_parents());
        let links = std::mem::take(&mut scratch.parent_links);
        // Consecutive edges into the same matrix need just one write lock.
        for batch in links.chunk_by(|a, b| a.parent == b.parent) {
            let id = batch[0].parent;
            let Some(parent) = self.arena.try_get(id) else {
                continue;
            };
            if let Some(lock) = parent.matrix.get() {
                let mut matrix = lock.write().unwrap_or_else(|e| e.into_inner());
                for link in batch {
                    matrix.mark_group_dirty(link.group_id);
                }
            }
            parent.mark_dirty();
            scratch.dirty_parents.push(id);
        }
        scratch.parent_links = links;
    }

    /// Applies interned-child wakeups without holding any matrix lock.
    pub fn apply_interned_wakes(
        &self,
        wakes: &[ExactWakeEvent],
        scratch: &mut BackupScratch,
    ) -> u64 {
        apply_exact_wakes(&self.ctx, &self.arena, wakes, &mut scratch.dirty_parents)
    }

    /// Read-only lazy bounds lookup with the four guard conditions.
    pub(crate) fn query_lazy(
        &self,
        state: &PersistentState,
        req: (u16, bool, u16, bool),
    ) -> crate::solver::dominance::LazySnapshotBounds {
        self.dominance.query_lazy_snapshot(
            &self.ctx,
            &self.analyzer,
            &self.arena,
            &self.tt,
            state,
            req.0,
            req.1,
            req.2,
            req.3,
        )
    }

    /// Links an interned child and subscribes its lazy watchers. Both must run
    /// after the parent matrix lock is dropped.
    pub(crate) fn link_child(
        &self,
        parent: NodeId,
        group_id: crate::solver::arena::CellGroupId,
        child: NodeId,
    ) {
        if let Some(node) = self.arena.try_get(child) {
            node.link_parent(parent, group_id);
        }
    }

    pub fn build_result(&self, prepare_ms: f64, search_ms: f64) -> BoundedSolveResult {
        let node = self.arena.get(self.root_id);
        let bound = node.bound.read();
        let actions1: Vec<SideAction> = node.actions1.get().cloned().unwrap_or_default();
        let actions2: Vec<SideAction> = node.actions2.get().cloned().unwrap_or_default();
        let (m, n) = (actions1.len(), actions2.len());

        let mut lower_solution = None;
        let mut upper_solution = None;
        let (mut lower_matrix, mut upper_matrix) = (Vec::new(), Vec::new());
        if let Some(lock) = node.matrix.get() {
            let matrix = lock.read().unwrap_or_else(|e| e.into_inner());
            lower_matrix = matrix.cells.dense().lower_matrix.clone();
            upper_matrix = matrix.cells.dense().upper_matrix.clone();
            lower_solution = matrix.lower_solution.clone();
            upper_solution = matrix.upper_solution.clone();
        }

        let payoff_matrix = lower_matrix
            .iter()
            .zip(upper_matrix.iter())
            .map(|(lo, hi)| (lo + hi) / 2.0)
            .collect::<Vec<f64>>();

        let solve = |matrix: &[f64]| {
            if m == 0 || n == 0 || matrix.len() != m * n {
                return None;
            }
            solve_matrix_fast(
                matrix,
                m,
                n,
                FastSolveHints::default(),
                &mut MatrixScratch::new(),
            )
            .ok()
        };
        let p1_strategy = distribution(
            lower_solution
                .or_else(|| solve(&lower_matrix))
                .map(|s| s.p1),
            m,
        );
        let p2_strategy = distribution(
            upper_solution
                .or_else(|| solve(&upper_matrix))
                .map(|s| s.p2),
            n,
        );

        let width = (bound.upper - bound.lower).max(0.0);
        let value = (bound.lower + bound.upper) / 2.0;
        // FastTwoSum detects a downward-rounded distance from the actual
        // midpoint. Keep representable distances (including zero) exact.
        let distance = |mut a: f64, mut b: f64| {
            if a.abs() < b.abs() {
                std::mem::swap(&mut a, &mut b);
            }
            let sum = a + b;
            if sum - a < b {
                sum.next_up()
            } else {
                sum
            }
        };
        let stop_reason = self.stop_reason();
        let converged = width <= self.options.tolerance;
        BoundedSolveResult {
            value,
            lower_bound: bound.lower,
            upper_bound: bound.upper,
            value_error_bound: distance(value, -bound.lower).max(distance(bound.upper, -value)),
            converged,
            exact: bound.exact_certified && width <= 1e-8,
            stop_reason: if converged { None } else { stop_reason },
            root_actions1: actions1,
            root_actions2: actions2,
            p1_strategy,
            p2_strategy,
            payoff_matrix,
            payoff_matrix_lower: lower_matrix,
            payoff_matrix_upper: upper_matrix,
            stats: self.stats.snapshot(self.arena.len(), prepare_ms, search_ms),
        }
    }

    /// Result for a solve that could not even intern the root (node limit 0).
    fn empty_result(&self, prepare_ms: f64, search_start: Instant) -> BoundedSolveResult {
        self.set_stop_reason("max_nodes");
        BoundedSolveResult {
            value: 0.0,
            lower_bound: -1.0,
            upper_bound: 1.0,
            value_error_bound: 1.0,
            converged: false,
            exact: false,
            stop_reason: self.stop_reason(),
            root_actions1: Vec::new(),
            root_actions2: Vec::new(),
            p1_strategy: Vec::new(),
            p2_strategy: Vec::new(),
            payoff_matrix: Vec::new(),
            payoff_matrix_lower: Vec::new(),
            payoff_matrix_upper: Vec::new(),
            stats: self.stats.snapshot(
                0,
                prepare_ms,
                search_start.elapsed().as_secs_f64() * 1000.0,
            ),
        }
    }
}

fn distribution(candidate: Option<Vec<f64>>, size: usize) -> Vec<f64> {
    if size == 0 {
        return Vec::new();
    }
    if let Some(mut weights) = candidate {
        let total: f64 = weights.iter().sum();
        if weights.len() == size
            && total.is_finite()
            && total > 0.0
            && weights.iter().all(|&p| p >= 0.0)
        {
            for p in &mut weights {
                *p /= total;
            }
            return weights;
        }
    }
    vec![1.0 / size as f64; size]
}

pub(crate) fn frontier_config(solver: &SharedSolver) -> FrontierConfig {
    FrontierConfig {
        max_nodes: solver.options.max_nodes,
        min_gap: crate::solver::frontier::min_gap(solver.options.tolerance),
        selection_policy: solver.options.selection_policy,
        root_is_large_matrix: solver.root_is_large_matrix.load(Ordering::Relaxed),
        ..FrontierConfig::default()
    }
}

/// Solves one battle position to a certified interval.
pub fn solve_bounded(
    ctx: StaticContext,
    init_state: PersistentState,
    options: BoundedSolveOptions,
) -> BoundedSolveResult {
    solve_and_inspect(ctx, init_state, options, |_| ()).0
}

pub(super) fn solve_and_inspect<T>(
    ctx: StaticContext,
    init_state: PersistentState,
    options: BoundedSolveOptions,
    inspect: impl FnOnce(&SharedSolver) -> T,
) -> (BoundedSolveResult, T) {
    let (mut solver, canonical, prepare_ms) = prepare(ctx, init_state, options);
    search(&mut solver, canonical, |_| {});
    let result = if solver.arena.is_empty() {
        solver.empty_result(prepare_ms, solver.start_instant)
    } else {
        let search_ms = solver.start_instant.elapsed().as_secs_f64() * 1000.0;
        solver.build_result(prepare_ms, search_ms)
    };
    let snapshot = inspect(&solver);
    crate::solver::reclaim::retire(solver);
    (result, snapshot)
}

fn prepare(
    ctx: StaticContext,
    init_state: PersistentState,
    options: BoundedSolveOptions,
) -> (SharedSolver, PersistentState, f64) {
    let start = Instant::now();
    let mut canonical = init_state;
    canonical.canonicalize_in_place(&ctx);
    let analyzer = MonotoneAnalyzer::new(&ctx);
    let prepare_ms = start.elapsed().as_secs_f64() * 1000.0;

    let search_start = Instant::now();
    let deadline = if options.max_search_ms == 0 {
        None
    } else {
        Some(search_start + std::time::Duration::from_millis(options.max_search_ms))
    };
    let mut arena = ChunkedArena::new();
    arena.linear_pp = analyzer.pp_linear_safe;
    let solver = SharedSolver {
        ctx,
        analyzer,
        arena,
        tt: ShardedTT::new(),
        dominance: DominanceIndex::with_tolerance(options.tolerance),
        pp_cache: PpTemplateCache::new(),
        root_id: NodeId(0),
        root_is_large_matrix: AtomicBool::new(false),
        options,
        stats: AtomicSolveStats::new(),
        start_instant: search_start,
        deadline,
        limit_reached: AtomicBool::new(false),
        stop_reason: Mutex::new(None),
    };

    (solver, canonical, prepare_ms)
}

fn search(
    solver: &mut SharedSolver,
    canonical: PersistentState,
    mut on_action: impl FnMut(FrontierAction),
) {
    let (mut backup, mut turn) = (BackupScratch::new(), TurnScratch::new());
    let Some(root_id) = ops::intern_state(solver, canonical, &mut backup) else {
        return;
    };
    solver.root_id = root_id;
    if solver.options.max_nodes < 2 {
        solver.set_stop_reason("max_nodes");
        return;
    }
    if solver.arena.get(root_id).terminal.is_some() {
        return;
    }

    if solver.options.warm_start_root {
        ops::initialize_node(solver, root_id);
        backup_from(solver, &[root_id], &mut backup, false);
    }

    if solver.options.threads > 1 && crate::solver::worker::run_parallel_search(solver, root_id) {
        backup_from(solver, &[root_id], &mut backup, false);
        return;
    }

    let mut frontier = FrontierScratch::new();
    let mut last_action: Option<FrontierAction> = None;
    let mut repeats = 0u32;
    let mut last_root_bound = solver.root_bound();
    loop {
        if solver.is_converged() {
            break;
        }
        if solver.timed_out() {
            solver.set_stop_reason("time");
            break;
        }
        if solver.limit_reached.load(Ordering::Acquire) {
            solver.set_stop_reason("max_nodes");
            break;
        }
        let config = frontier_config(solver);
        let action = select_frontier(&solver.arena, root_id, &config, &mut frontier)
            .or_else(|| find_any_frontier(&solver.arena, root_id, &config, &mut frontier));
        let Some(action) = action else {
            if solver.stop_reason().is_none() {
                let reason = if solver.limit_reached.load(Ordering::Acquire) {
                    "node-limit"
                } else {
                    "stalled"
                };
                solver.set_stop_reason(reason);
            }
            break;
        };
        // A frontier that cannot make progress repeats verbatim without
        // moving the root interval. Detect that instead of spinning forever.
        let root_bound = solver.root_bound();
        if root_bound.lower.to_bits() != last_root_bound.lower.to_bits()
            || root_bound.upper.to_bits() != last_root_bound.upper.to_bits()
        {
            last_root_bound = root_bound;
            repeats = 0;
        }
        if last_action == Some(action) {
            repeats += 1;
            if repeats > 4096 {
                solver.set_stop_reason("stalled");
                break;
            }
        } else {
            last_action = Some(action);
            repeats = 0;
        }
        on_action(action);
        let node_id = match action {
            FrontierAction::Initialize { node } => {
                ops::initialize_node(solver, node);
                node
            }
            FrontierAction::ExpandCell { node, i, j, .. } => {
                ops::expand_cell(solver, node, i, j, &mut turn, &mut backup);
                node
            }
            FrontierAction::SplitOutcome {
                node,
                group_id,
                outcome_idx,
                target,
            } => {
                ops::split_outcome(solver, node, group_id, outcome_idx, target, &mut backup);
                node
            }
            FrontierAction::MaterializeLazy {
                node,
                group_id,
                outcome_idx,
                kind,
            } => {
                ops::materialize_lazy(solver, node, group_id, outcome_idx, kind, &mut backup);
                node
            }
            FrontierAction::RefreshOnly { node } => node,
            FrontierAction::RefreshCell { node, i, j } => {
                ops::mark_cell_dirty(solver, node, i, j);
                node
            }
        };
        backup_from(solver, &[node_id], &mut backup, false);
    }

    backup_from(solver, &[root_id], &mut backup, false);
}
