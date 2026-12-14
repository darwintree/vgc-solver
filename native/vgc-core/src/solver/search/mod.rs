//! Persistent bounded search and its one-shot compatibility entry point.
mod advance;
pub mod diagnostics;
mod forced_switch;
pub mod ops;
mod result;
mod session;
mod stats;
#[cfg(test)]
pub(crate) mod tests;

use crate::context::StaticContext;
use crate::solver::arena::{BoundSnapshot, ChunkedArena, NodeId, PpTemplateCache, ShardedTT};
use crate::solver::backup::BackupScratch;
use crate::solver::dominance::{apply_exact_wakes, DominanceIndex, ExactWakeEvent};
pub use crate::solver::frontier::{FocusGoal, FocusTarget};
use crate::solver::frontier::{FrontierConfig, SelectionPolicy};
use crate::solver::memory_budget::MemoryBudget;
use crate::solver::signatures::MonotoneAnalyzer;
use crate::state::PersistentState;
pub use advance::{Advance, AdvanceOptions};
pub use result::BoundedSolveResult;
pub use session::{SessionOptions, SessionSnapshot, SolverSession};
pub use stats::{AtomicSolveStats, SnapshotStats};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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

/// Graph and cumulative counters shared by every advance.
pub struct SharedSolver {
    pub ctx: StaticContext,
    pub analyzer: MonotoneAnalyzer,
    pub arena: ChunkedArena,
    pub tt: ShardedTT,
    pub dominance: DominanceIndex,
    pub pp_cache: PpTemplateCache,
    pub root_id: NodeId,
    pub root_is_large_matrix: AtomicBool,
    pub options: SessionOptions,
    pub memory: Arc<MemoryBudget>,
    pub stats: AtomicSolveStats,
}

impl SharedSolver {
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
}
pub(crate) fn frontier_config(solver: &Advance) -> FrontierConfig {
    FrontierConfig {
        focus: solver.limits.focus,
        focus_goal: solver.limits.focus_goal,
        max_nodes: solver.limits.max_nodes,
        min_gap: crate::solver::frontier::min_gap(solver.tolerance()),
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
    // The legacy zero-node request cannot admit even the canonical root.
    if options.max_nodes == 0 {
        let start = std::time::Instant::now();
        let solver = SharedSolver::new(ctx, options.into());
        let result = solver.empty_result(start.elapsed().as_secs_f64() * 1000.);
        let snapshot = inspect(&solver);
        crate::solver::reclaim::retire(solver);
        return (result, snapshot);
    }
    let mut session = SolverSession::new(ctx, init_state, options.into());
    let mut result = session.advance(options.into()).expect("root focus").result;
    // Preserve the legacy one-shot convention on simultaneous budget stops.
    if result.converged {
        result.stop_reason = None;
    }
    let snapshot = inspect(session.shared());
    session.close();
    (result, snapshot)
}
