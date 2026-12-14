//! Scoped workers for one bounded search advance.
//!
//! Workers share `Advance` through `std::thread::scope`. Every lock the
//! search takes is scoped to one node and dropped before the next node or the
//! dominance/transposition-table locks are touched, so no two matrix locks are
//! ever nested. `InFlightGuard`s along the selected path live only for the
//! duration of the action, and are dropped before `backup_from` runs.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::solver::arena::{InFlightGuard, NodeId};
use crate::solver::backup::{backup_from, BackupScratch};
use crate::solver::frontier::{
    scan_with_path, select_frontier_with_path, FrontierAction, FrontierConfig, FrontierScratch,
};
use crate::solver::search::{frontier_config, ops, Advance};
use crate::state::TurnScratch;

/// Runs the bounded search on `options.threads` workers until convergence or a
/// stop condition, leaving the root matrix and bounds fully refreshed.
///
/// Returns false when the pool did no work, so the caller keeps the
/// single-threaded lane for degenerate roots.
pub fn run_parallel_search(solver: &Advance, root_id: NodeId, pending: &mut BackupScratch) -> bool {
    let workers = solver.options.threads.clamp(1, 64);

    if workers <= 1
        || solver.focus_resolved()
        || solver.timed_out()
        || (solver.limits.focus == crate::solver::frontier::FocusTarget::Root
            && root_cell_count(solver, root_id) <= 1)
    {
        return false;
    }

    let active_workers = AtomicUsize::new(workers);
    let idle_polls = AtomicU32::new(0);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|id| {
                let (active, polls) = (&active_workers, &idle_polls);
                scope.spawn(move || {
                    let mut backup = BackupScratch::new();
                    worker_loop(solver, root_id, id, active, polls, &mut backup);
                    backup.queue.extend(backup.dirty_parents);
                    backup.queue
                })
            })
            .collect();
        for handle in handles {
            pending.dirty_parents.extend(handle.join().unwrap());
        }
    });
    pending.dirty_parents.push(root_id);
    true
}

fn root_cell_count(solver: &Advance, root_id: NodeId) -> usize {
    let node = solver.arena.get(root_id);
    let Some(lock) = node.matrix.get() else {
        return 0;
    };
    let matrix = lock.read().unwrap_or_else(|e| e.into_inner());
    matrix.m * matrix.n
}

fn worker_loop(
    solver: &Advance,
    root_id: NodeId,
    worker_id: usize,
    active_workers: &AtomicUsize,
    idle_polls: &AtomicU32,
    backup: &mut BackupScratch,
) {
    let config = FrontierConfig {
        // Keep worker 0 as an unperturbed principal-variation pilot (Lazy-SMP);
        // sibling workers diversify via virtual loss so narrow proofs never derail.
        virtual_loss: worker_id > 0,
        worker_id,
        ..frontier_config(solver)
    };
    let mut turn = TurnScratch::new();

    let mut frontier = FrontierScratch::new();
    // Offset the proof turn so workers push complementary directions at once.
    frontier.proof_turn = worker_id as u32;
    let mut path: Vec<(NodeId, usize, usize)> = Vec::new();
    let mut iterations: u64 = 0;
    let mut stall = StallDetector::default();
    let mut consecutive_none = 0u32;
    let mut repeat_start = Instant::now();

    loop {
        if solver.stopped() {
            return;
        }

        iterations += 1;
        if worker_id == 0 && iterations.is_multiple_of(4) && solver.arena.get(root_id).is_dirty() {
            backup_from(solver, &[root_id], backup, false);
            if solver.goal_resolved() {
                return;
            }
        }

        let selected =
            select_frontier_with_path(&solver.arena, root_id, &config, &mut frontier, &mut path);
        let action = if let Some(act) = selected {
            consecutive_none = 0;
            Some(act)
        } else {
            consecutive_none += 1;
            // Under multi-threaded search, a single None during descent usually
            // means a sibling just solved a leaf before its parent refreshed.
            // Retry the primary frontier (flushing a dirty root if needed)
            // before falling back to the unguided graph scan.
            if consecutive_none < 3 {
                if solver.arena.get(root_id).is_dirty() {
                    backup_from(solver, &[root_id], backup, true);
                } else {
                    std::thread::yield_now();
                }
                continue;
            }
            scan_with_path(&solver.arena, root_id, &config, &mut path)
        };

        let Some(action) = action else {
            // No visible frontier. Step aside so siblings still in flight can
            // publish results; the last idle worker drains and re-checks.
            if !wait_for_work(
                solver,
                root_id,
                backup,
                &mut path,
                active_workers,
                idle_polls,
            ) {
                return;
            }
            continue;
        };

        stall.observe(solver, action);
        if stall.repeats == 1 {
            repeat_start = Instant::now();
        }

        if solver.goal_resolved() {
            return;
        }
        let (node_id, did_work) = execute_action(solver, action, &path, &mut turn, backup);
        if did_work {
            // RefreshOnly / RefreshCell already observed dirty groups. Wait for
            // their publisher instead of selecting the same pending refresh again.
            let coalesce = !is_refresh(action);
            backup_from(solver, &[node_id], backup, coalesce);
        } else {
            std::thread::yield_now();
        }

        if stall.stalled()
            && (did_work
                || (stall.repeats.is_multiple_of(256)
                    && repeat_start.elapsed() >= Duration::from_millis(250)))
        {
            solver.set_stop_reason("stalled");
            solver.done.store(true, Ordering::Release);
            return;
        }
    }
}

fn is_refresh(action: FrontierAction) -> bool {
    matches!(
        action,
        FrontierAction::RefreshOnly { .. } | FrontierAction::RefreshCell { .. }
    )
}

/// Guided and ordinary passes can alternate between different refreshes.
/// Count the entire run until a bound moves or a worker grows the graph.
#[derive(Default)]
pub(super) struct StallDetector {
    last_action: Option<FrontierAction>,
    progress: (u64, u64, u64),
    repeats: u32,
}

impl StallDetector {
    pub(super) fn observe(&mut self, solver: &Advance, action: FrontierAction) {
        let root = solver.root_bound();
        let progress = (
            root.lower.to_bits(),
            root.upper.to_bits(),
            global_progress(solver),
        );
        let repeated = self
            .last_action
            .is_some_and(|last| last == action || (is_refresh(last) && is_refresh(action)));
        self.repeats = if repeated && self.progress == progress {
            self.repeats.saturating_add(1)
        } else {
            0
        };
        self.progress = progress;
        self.last_action = Some(action);
    }

    pub(super) fn stalled(&self) -> bool {
        self.repeats > 4096
    }
}

#[inline]
fn global_progress(solver: &Advance) -> u64 {
    solver
        .stats
        .expanded_cells
        .load(Ordering::Relaxed)
        .wrapping_add(solver.stats.box_splits.load(Ordering::Relaxed))
        .wrapping_add(solver.arena.len() as u64)
}

/// Runs one frontier action while holding the path's in-flight guards.
pub(crate) fn execute_action(
    solver: &Advance,
    action: FrontierAction,
    path: &[(NodeId, usize, usize)],
    turn: &mut TurnScratch,
    backup: &mut BackupScratch,
) -> (NodeId, bool) {
    {
        let mut guards: Vec<InFlightGuard<'_>> = Vec::with_capacity(path.len());
        for &(node_id, i, j) in path {
            if let Some(concurrency) = solver.arena.get(node_id).concurrency.get() {
                if !concurrency.ensure_page(i, j, solver) {
                    return (node_id, false);
                }
                guards.push(concurrency.enter_in_flight(i, j));
            }
        }
        let result = match action {
            FrontierAction::Initialize { node } => {
                ops::initialize_node(solver, node);
                (node, true)
            }
            FrontierAction::ExpandCell { node, i, j, .. } => {
                (node, ops::expand_cell(solver, node, i, j, turn, backup))
            }
            FrontierAction::SplitOutcome {
                node,
                group_id,
                outcome_idx,
                outcome_uid,
                target,
            } => (
                node,
                ops::split_outcome(
                    solver,
                    node,
                    group_id,
                    outcome_idx,
                    outcome_uid,
                    target,
                    backup,
                ),
            ),
            FrontierAction::MaterializeLazy {
                node,
                group_id,
                outcome_idx,
                outcome_uid,
                kind,
            } => (
                node,
                ops::materialize_lazy(
                    solver,
                    node,
                    group_id,
                    outcome_idx,
                    outcome_uid,
                    kind,
                    backup,
                ),
            ),
            FrontierAction::RefreshOnly { node } => (node, true),
            FrontierAction::RefreshCell { node, i, j } => {
                (node, ops::mark_cell_dirty(solver, node, i, j))
            }
        };
        // Guards are released here, before any backup pass takes a lock.
        drop(guards);
        result
    }
}

/// Idle protocol. Returns true when a frontier action was found again.
#[allow(clippy::too_many_arguments)]
fn wait_for_work(
    solver: &Advance,
    root_id: NodeId,
    backup: &mut BackupScratch,
    path: &mut Vec<(NodeId, usize, usize)>,
    active_workers: &AtomicUsize,
    idle_polls: &AtomicU32,
) -> bool {
    active_workers.fetch_sub(1, Ordering::AcqRel);
    if solver.stopped() {
        return false;
    }
    // Yield to siblings for a bounded number of rounds. Re-activating beats
    // spinning forever if a sibling is deep in one subtree.
    for _ in 0..512 {
        if active_workers.load(Ordering::Acquire) == 0 {
            break;
        }
        if solver.stopped() {
            return false;
        }
        idle_polls.fetch_add(1, Ordering::Relaxed);
        std::thread::yield_now();
    }

    if active_workers.load(Ordering::Acquire) > 0 {
        active_workers.fetch_add(1, Ordering::AcqRel);
        return true;
    }

    // Last worker standing: flush stranded dirty nodes, then retry selection.
    backup_from(solver, &[root_id], backup, false);
    if solver.stopped() {
        return false;
    }
    // This check does not execute an action. Avoid charging any proof or probe.
    let action = scan_with_path(&solver.arena, root_id, &frontier_config(solver), path);
    if action.is_some() {
        active_workers.fetch_add(1, Ordering::AcqRel);
        return true;
    }
    // A sibling may have re-activated while this worker flushed.
    if active_workers.load(Ordering::Acquire) > 0 {
        active_workers.fetch_add(1, Ordering::AcqRel);
        return true;
    }
    if solver.focus_resolved() {
        solver.done.store(true, Ordering::Release);
        return false;
    }
    if solver.stop_reason().is_none() {
        let reason = if solver.node_limit_reached.load(Ordering::Acquire) {
            "node-limit"
        } else {
            "stalled"
        };
        solver.set_stop_reason(reason);
    }
    solver.done.store(true, Ordering::Release);
    false
}
