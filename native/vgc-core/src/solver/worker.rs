//! M3 worker pool: zero-unsafe multi-threaded bounded search.
//!
//! Workers share `SharedSolver` through `std::thread::scope`. Every lock the
//! search takes is scoped to one node and dropped before the next node or the
//! dominance/transposition-table locks are touched, so no two matrix locks are
//! ever nested. `InFlightGuard`s along the selected path live only for the
//! duration of the action, and are dropped before `backup_from` runs.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::solver::arena::{InFlightGuard, NodeId};
use crate::solver::backup::{backup_from, BackupScratch};
use crate::solver::frontier::{
    scan_with_path, select_frontier_with_path, FrontierAction, FrontierConfig, FrontierScratch,
};
use crate::solver::search::{frontier_config, ops, SharedSolver};
use crate::state::TurnScratch;

/// Runs the bounded search on `options.threads` workers until convergence or a
/// stop condition, leaving the root matrix and bounds fully refreshed.
///
/// Returns false when the pool did no work, so the caller keeps the
/// single-threaded lane for degenerate roots.
pub fn run_parallel_search(solver: &SharedSolver, root_id: NodeId) -> bool {
    let workers = solver.options.threads.clamp(1, 64);
    initialize_root(solver, root_id);

    if workers <= 1
        || solver.is_converged()
        || solver.timed_out()
        || root_cell_count(solver, root_id) <= 1
    {
        return false;
    }

    let done = AtomicBool::new(false);
    let active_workers = AtomicUsize::new(workers);
    let idle_polls = AtomicU32::new(0);
    let (done, active_workers, idle_polls) = (&done, &active_workers, &idle_polls);

    std::thread::scope(|scope| {
        for worker_id in 0..workers {
            scope.spawn(move || {
                worker_loop(solver, root_id, worker_id, done, active_workers, idle_polls)
            });
        }
    });

    // Flush any pending root changes after all backup owners have exited.
    let mut backup = BackupScratch::new();
    backup_from(solver, &[root_id], &mut backup, false);
    true
}

fn initialize_root(solver: &SharedSolver, root_id: NodeId) {
    let root = solver.arena.get(root_id);
    if root.terminal.is_none() && !root.is_initialized() {
        ops::initialize_node(solver, root_id);
    }
    let mut backup = BackupScratch::new();
    backup_from(solver, &[root_id], &mut backup, false);
}

fn root_cell_count(solver: &SharedSolver, root_id: NodeId) -> usize {
    let node = solver.arena.get(root_id);
    let Some(lock) = node.matrix.get() else {
        return 0;
    };
    let matrix = lock.read().unwrap_or_else(|e| e.into_inner());
    matrix.m * matrix.n
}

/// True once any stop condition holds. Sets the stop reason and `done` flag.
fn stop_requested(solver: &SharedSolver, done: &AtomicBool) -> bool {
    if solver.timed_out() {
        solver.set_stop_reason("time");
    }
    if solver.limit_reached.load(Ordering::Acquire) {
        solver.set_stop_reason("max_nodes");
    }
    let stop = done.load(Ordering::Acquire)
        || solver.timed_out()
        || solver.limit_reached.load(Ordering::Acquire)
        || solver.is_converged();
    if stop {
        done.store(true, Ordering::Release);
    }
    stop
}

fn worker_loop(
    solver: &SharedSolver,
    root_id: NodeId,
    worker_id: usize,
    done: &AtomicBool,
    active_workers: &AtomicUsize,
    idle_polls: &AtomicU32,
) {
    let config = FrontierConfig {
        // Keep worker 0 as an unperturbed principal-variation pilot (Lazy-SMP);
        // sibling workers diversify via virtual loss so narrow proofs never derail.
        virtual_loss: worker_id > 0,
        worker_id,
        ..frontier_config(solver)
    };
    let mut turn = TurnScratch::new();
    let mut backup = BackupScratch::new();
    let mut frontier = FrontierScratch::new();
    // Offset the proof turn so workers push complementary directions at once.
    frontier.proof_turn = worker_id as u32;
    let mut path: Vec<(NodeId, usize, usize)> = Vec::new();
    let mut iterations: u64 = 0;
    let mut last_action: Option<FrontierAction> = None;
    let mut last_root = solver.root_bound();
    let mut last_progress = global_progress(solver);
    let mut repeats = 0u32;
    let mut consecutive_none = 0u32;
    let mut repeat_start = Instant::now();

    loop {
        if stop_requested(solver, done) {
            return;
        }

        iterations += 1;
        if worker_id == 0 && iterations.is_multiple_of(4) && solver.arena.get(root_id).is_dirty() {
            backup_from(solver, &[root_id], &mut backup, false);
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
                    backup_from(solver, &[root_id], &mut backup, true);
                } else {
                    std::thread::yield_now();
                }
                continue;
            }
            scan_with_path(&solver.arena, root_id, config.min_gap, &mut path)
        };

        let Some(action) = action else {
            // No visible frontier. Step aside so siblings still in flight can
            // publish results; the last idle worker drains and re-checks.
            if !wait_for_work(
                solver,
                root_id,
                &mut backup,
                &mut path,
                done,
                active_workers,
                idle_polls,
            ) {
                return;
            }
            continue;
        };

        // A frontier that repeats without any global search progress or root
        // bound movement is stuck; contention while siblings advance is not.
        let root = solver.root_bound();
        let progress = global_progress(solver);
        if root.lower.to_bits() != last_root.lower.to_bits()
            || root.upper.to_bits() != last_root.upper.to_bits()
            || progress != last_progress
        {
            last_root = root;
            last_progress = progress;
            repeats = 0;
        }
        if last_action == Some(action) {
            if repeats == 0 {
                repeat_start = Instant::now();
            }
            repeats += 1;
        } else {
            last_action = Some(action);
            repeats = 0;
        }

        let (node_id, did_work) = execute_action(solver, action, &path, &mut turn, &mut backup);
        if did_work {
            // RefreshOnly / RefreshCell already observed dirty groups. Wait for
            // their publisher instead of selecting the same pending refresh again.
            let coalesce = !matches!(
                action,
                FrontierAction::RefreshOnly { .. } | FrontierAction::RefreshCell { .. }
            );
            backup_from(solver, &[node_id], &mut backup, coalesce);
        } else {
            std::thread::yield_now();
        }

        if repeats > 4096
            && (did_work
                || (repeats.is_multiple_of(256)
                    && repeat_start.elapsed() >= Duration::from_millis(250)))
        {
            solver.set_stop_reason("stalled");
            done.store(true, Ordering::Release);
            return;
        }
    }
}

#[inline]
fn global_progress(solver: &SharedSolver) -> u64 {
    solver
        .stats
        .expanded_cells
        .load(Ordering::Relaxed)
        .wrapping_add(solver.stats.box_splits.load(Ordering::Relaxed))
        .wrapping_add(solver.arena.len() as u64)
}

/// Runs one frontier action while holding the path's in-flight guards.
fn execute_action(
    solver: &SharedSolver,
    action: FrontierAction,
    path: &[(NodeId, usize, usize)],
    turn: &mut TurnScratch,
    backup: &mut BackupScratch,
) -> (NodeId, bool) {
    {
        let mut guards: Vec<InFlightGuard<'_>> = Vec::with_capacity(path.len());
        for &(node_id, i, j) in path {
            if let Some(concurrency) = solver.arena.get(node_id).concurrency.get() {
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
                target,
            } => (
                node,
                ops::split_outcome(solver, node, group_id, outcome_idx, target, backup),
            ),
            FrontierAction::MaterializeLazy {
                node,
                group_id,
                outcome_idx,
                kind,
            } => (
                node,
                ops::materialize_lazy(solver, node, group_id, outcome_idx, kind, backup),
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
    solver: &SharedSolver,
    root_id: NodeId,
    backup: &mut BackupScratch,
    path: &mut Vec<(NodeId, usize, usize)>,
    done: &AtomicBool,
    active_workers: &AtomicUsize,
    idle_polls: &AtomicU32,
) -> bool {
    active_workers.fetch_sub(1, Ordering::AcqRel);
    if stop_requested(solver, done) {
        return false;
    }
    // Yield to siblings for a bounded number of rounds. Re-activating beats
    // spinning forever if a sibling is deep in one subtree.
    for _ in 0..512 {
        if active_workers.load(Ordering::Acquire) == 0 {
            break;
        }
        if stop_requested(solver, done) {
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
    if stop_requested(solver, done) {
        return false;
    }
    // This check does not execute an action. Avoid charging any proof or probe.
    let action = scan_with_path(
        &solver.arena,
        root_id,
        crate::solver::frontier::min_gap(solver.options.tolerance),
        path,
    );
    if action.is_some() {
        active_workers.fetch_add(1, Ordering::AcqRel);
        return true;
    }
    // A sibling may have re-activated while this worker flushed.
    if active_workers.load(Ordering::Acquire) > 0 {
        active_workers.fetch_add(1, Ordering::AcqRel);
        return true;
    }
    if solver.is_converged() {
        done.store(true, Ordering::Release);
        return false;
    }
    if solver.stop_reason().is_none() {
        let reason = if solver.limit_reached.load(Ordering::Acquire) {
            "node-limit"
        } else {
            "stalled"
        };
        solver.set_stop_reason(reason);
    }
    done.store(true, Ordering::Release);
    false
}
