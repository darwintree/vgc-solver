//! Chaotic backup / refresh pass over the node DAG.
//!
//! Mirrors the TS _cellBounds, _refresh, _enqueueParentCells and _backupFrom
//! routines in src/bounded-solver.ts. A node matrix lock is taken for one node
//! at a time and dropped before dominance, transposition-table or parents locks.

mod axes;
use crate::solver::pp_domain::Requirements;
use axes::{recompute_dirty_axes, record_changed, CellChange};
mod cell;
mod certificate;
mod solve;
use solve::solve_side;

pub(crate) use cell::box_side;
use cell::compute_cell_bounds;

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::TryLockError;

use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::solver::arena::{
    BoundSnapshot, CellGroupId, NodeId, NodeMatrix, ParentLink, SearchNode, SparseSupport,
    DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, FRONTIER_TIE_EPSILON, PROBABILITY_SUM_TOLERANCE,
};
use crate::solver::dominance::PropagationOutput;
use crate::solver::matrix::{solve_matrix_fast, FastSolveHints, MatrixScratch, MatrixSolution};
use crate::solver::protect::contract_snapshot;
use crate::solver::search::SharedSolver;

/// Matrix side index: 0 = lower / P1 rows, 1 = upper / P2 columns.
const LOWER: usize = 0;
const UPPER: usize = 1;

/// Result of one refresh attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshStatus {
    Skipped,
    Unchanged,
    Changed,
}

impl RefreshStatus {
    fn from_bounds(before: BoundSnapshot, after: BoundSnapshot) -> Self {
        let changed = after != before;
        if changed {
            Self::Changed
        } else {
            Self::Unchanged
        }
    }
}

/// Caller-owned scratch for repeated backup passes.
#[derive(Default)]
pub struct BackupScratch {
    pub matrix_scratch: MatrixScratch,
    // Worker-local LP input, reused across nodes and sides.
    pub(crate) payoff: Vec<f64>,
    pub prop_out: PropagationOutput,
    // One publication per matrix side and at most one Protect contraction.
    publications: SmallVec<[BoundSnapshot; 3]>,
    pub dirty_parents: Vec<NodeId>,
    pub queue: VecDeque<NodeId>,
    pub queued: FxHashSet<NodeId>,
    pub parent_links: SmallVec<[ParentLink; 8]>,
    pub sup_idx: Vec<usize>,
    pub sup_w: Vec<f64>,
    pub dirty_groups: Vec<CellGroupId>,
    pub changed_lower: Vec<(u16, u16)>,
    pub changed_upper: Vec<(u16, u16)>,
}

impl BackupScratch {
    pub fn new() -> Self {
        Self::default()
    }
}

#[inline]
fn clamp_bound(value: f64) -> f64 {
    value.clamp(DEFAULT_LOWER, DEFAULT_UPPER)
}

/// True when this side's endpoint is strictly inside the default interval.
#[inline]
fn tightened(k: usize, value: f64) -> bool {
    if k == LOWER {
        value > DEFAULT_LOWER + EPSILON
    } else {
        value < DEFAULT_UPPER - EPSILON
    }
}

fn solution_slot(matrix: &mut NodeMatrix, k: usize) -> &mut Option<MatrixSolution> {
    [&mut matrix.lower_solution, &mut matrix.upper_solution][k]
}

fn support_slot(matrix: &mut NodeMatrix, k: usize) -> &mut Option<SparseSupport> {
    [&mut matrix.lower_support, &mut matrix.upper_support][k]
}

/// A child can publish exact while this parent still holds an older cell.
/// Check both the group and each coordinate visible to snapshot readers.
fn certify_if_exact(solver: &SharedSolver, node: &SearchNode, matrix: &NodeMatrix) {
    let bound = node.bound.read();
    let closed = |lo: f64, hi: f64| (0.0..=1e-8).contains(&(hi - lo));
    let exact = closed(bound.lower, bound.upper)
        && matrix.dirty_groups.is_empty()
        && matrix.flat_synced
        && !matrix.full_refresh_needed
        && matrix.populated_coords.len() == matrix.m * matrix.n
        && matrix.groups.iter().all(|group| {
            group.outcomes.as_ref().is_some_and(|outcomes| {
                closed(group.lower, group.upper)
                    && group.remaining_probability == 0.0
                    && (outcomes.iter().map(|o| o.probability).sum::<f64>() - 1.0).abs()
                        <= PROBABILITY_SUM_TOLERANCE
                    && outcomes.iter().all(|outcome| {
                        outcome.utility.is_some()
                            || (outcome.box_data.is_none()
                                && outcome.child.is_some_and(|child| {
                                    solver.arena.get(child).bound.read().exact_certified
                                }))
                    })
            })
        })
        && matrix.populated_coords.iter().all(|&(i, j, _)| {
            let [lo, hi] = matrix.cells.bounds(matrix.idx(i as usize, j as usize));
            closed(lo, hi)
        });
    if !exact {
        return;
    }
    node.bound.mark_exact();
}

/// Refresh one node, mirroring _refresh.
pub fn refresh_node(
    solver: &crate::solver::search::Advance,
    node_id: NodeId,
    scratch: &mut BackupScratch,
    try_lock: bool,
) -> RefreshStatus {
    scratch.publications.clear();
    let node = solver.arena.get(node_id);
    if node.terminal.is_some() {
        node.take_dirty();
        return RefreshStatus::Unchanged;
    }
    if !node.is_initialized() {
        return RefreshStatus::Unchanged;
    }
    let Some(lock) = node.matrix.get() else {
        return RefreshStatus::Unchanged;
    };
    let mut guard = if try_lock {
        match lock.try_write() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return RefreshStatus::Skipped,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        }
    } else {
        lock.write().unwrap_or_else(|e| e.into_inner())
    };
    let matrix = &mut *guard;
    let dirty = node.take_dirty();
    if !dirty
        && !matrix.full_refresh_needed
        && matrix.dirty_groups.is_empty()
        && matrix.lower_solution.is_some()
        && matrix.upper_solution.is_some()
    {
        return RefreshStatus::Unchanged;
    }

    let old_bytes = matrix.axis_bytes();
    let before = node.bound.read();
    let mut mask = u8::from(matrix.lower_solution.is_none())
        | (u8::from(matrix.upper_solution.is_none()) << 1);
    let (m, n) = (matrix.m, matrix.n);
    if m == 0 || n == 0 {
        return RefreshStatus::Unchanged;
    }

    if matrix.full_refresh_needed {
        matrix.full_refresh_needed = false;
        for gid in 0..matrix.groups.len() {
            matrix.mark_group_dirty(gid as CellGroupId);
        }
    }

    scratch.changed_lower.clear();
    scratch.changed_upper.clear();
    let mut non_monotone = [false; 2];
    scratch.dirty_groups.clear();
    scratch.dirty_groups.append(&mut matrix.dirty_groups);
    for g_idx in 0..scratch.dirty_groups.len() {
        let gid = scratch.dirty_groups[g_idx];
        let (new_lo, new_hi) = compute_cell_bounds(solver, node, matrix.group_mut(gid));
        for ci in 0..matrix.group(gid).coords.len() {
            let (i, j, probes) = {
                let coord = &matrix.group(gid).coords[ci];
                (
                    coord.i as usize,
                    coord.j as usize,
                    coord.probes.load(Ordering::Relaxed),
                )
            };
            let idx = matrix.idx(i, j);
            let [old_lo, old_hi] = matrix.cells.bounds(idx);
            if old_lo == new_lo && old_hi == new_hi {
                continue;
            }
            record_changed(
                matrix,
                CellChange {
                    i,
                    j,
                    old_lo,
                    old_hi,
                    new_lo,
                    new_hi,
                    probes,
                },
                &mut mask,
                &mut scratch.changed_lower,
                &mut scratch.changed_upper,
                &mut non_monotone,
            );
            if probes > 0
                && old_lo <= DEFAULT_LOWER + EPSILON
                && old_hi >= DEFAULT_UPPER - EPSILON
                && (new_lo > DEFAULT_LOWER + EPSILON || new_hi < DEFAULT_UPPER - EPSILON)
            {
                let group = matrix.group(gid);
                let prev = group.probes.load(Ordering::Relaxed);
                group
                    .probes
                    .store(prev.saturating_sub(probes), Ordering::Relaxed);
                group.coords[ci].probes.store(0, Ordering::Relaxed);
            }
        }
        let group = matrix.group_mut(gid);
        group.dirty = false;
        group.needs_sync = false;
    }
    scratch.dirty_groups.clear();
    matrix.flat_synced = true;

    if mask != 0 {
        recompute_dirty_axes(matrix, non_monotone);
        for k in [LOWER, UPPER] {
            if mask & (1 << k) != 0 {
                solve_side(solver, node, matrix, k, scratch, non_monotone[k]);
            }
        }
    }
    if node_id != solver.root_id {
        if let Some(snapshot) = contract_snapshot(&solver.ctx, &solver.arena, node, matrix) {
            scratch.publications.push(snapshot);
            solver
                .stats
                .protect_contractions
                .fetch_add(1, Ordering::Relaxed);
        }
    }
    // Cached strategies are optional. Keep the published proof even when
    // the first warm-up cannot retain the extra vectors at the current cap.
    let new_bytes = matrix.axis_bytes();
    if new_bytes <= old_bytes {
        solver.memory.resize(old_bytes, new_bytes);
    } else if !solver.memory.admit_cache(new_bytes - old_bytes) {
        matrix.lower_solution = None;
        matrix.upper_solution = None;
        matrix.lower_support = None;
        matrix.upper_support = None;
        solver.memory.resize(old_bytes, matrix.axis_bytes());
    }
    certify_if_exact(solver, node, matrix);
    if node_id == solver.root_id {
        solver.publish_focus(matrix);
    }
    RefreshStatus::from_bounds(before, node.bound.read())
}

/// Chaotic backup queue mirroring _backupFrom.
pub fn backup_from(
    solver: &crate::solver::search::Advance,
    start_nodes: &[NodeId],
    scratch: &mut BackupScratch,
    coalesce: bool,
) {
    for id in start_nodes
        .iter()
        .copied()
        .chain(scratch.dirty_parents.drain(..))
    {
        if scratch.queued.insert(id) {
            scratch.queue.push_back(id);
        }
    }

    let max_updates = (solver.limits.max_nodes.max(1) as u64).saturating_mul(1000);
    while !scratch.queue.is_empty() {
        // Leave remaining publications queued for a later advance.
        if solver.goal_resolved() {
            break;
        }
        if solver.timed_out() {
            solver.set_stop_reason("time");
            break;
        }
        if solver.stats.backup_updates.load(Ordering::Relaxed) - solver.backup_updates_at_start
            >= max_updates
        {
            solver.set_stop_reason("stalled");
            solver.done.store(true, Ordering::Release);
            break;
        }
        let node_id = scratch.queue.pop_front().unwrap();
        scratch.queued.remove(&node_id);
        let Some(node) = solver.arena.try_get(node_id) else {
            continue;
        };
        // A single worker drains this node's dirty groups. The AcqRel handoff
        // pairs a losing worker's dirty publication with the owner's recheck.
        // After release, a new publisher can itself become the next owner.
        if coalesce && node.backup_active.swap(true, Ordering::AcqRel) {
            continue;
        }
        let status = refresh_node(solver, node_id, scratch, false);
        solver.stats.backup_updates.fetch_add(1, Ordering::Relaxed);
        if coalesce {
            node.backup_active.swap(false, Ordering::AcqRel);
        }
        if node.is_initialized() && node.is_dirty() && scratch.queued.insert(node_id) {
            scratch.queue.push_back(node_id);
        }
        if status != RefreshStatus::Changed {
            continue;
        }

        // Dominance locks are only taken after the node matrix lock is dropped.
        solver.dominance.propagate_snapshots(
            &solver.arena,
            node_id,
            Some(solver.root_id),
            &scratch.publications,
            &mut scratch.prop_out,
        );
        solver.drain_propagation(scratch);
        solver.enqueue_parent_links(node_id, scratch);
        for id in scratch.dirty_parents.drain(..) {
            if scratch.queued.insert(id) {
                scratch.queue.push_back(id);
            }
        }
    }
}

#[test]
fn exact_child_requires_synchronized_parent_publications() {
    use crate::solver::arena::BoundedOutcome;
    use crate::solver::search::{tests::deterministic_ko, SolverSession};
    let (ctx, state) = deterministic_ko();
    let session = SolverSession::new(ctx, state.clone(), Default::default());
    let solver = session.shared();
    let child = solver.arena.alloc(state, Some(1.)).unwrap();
    let root = solver.arena.get(solver.root_id);
    root.bound.update_lower(1., 1, 0, false);
    let mut m = root.matrix.get().unwrap().write().unwrap();
    let gid = m.get_or_create_group(0, 0).0;
    m.group_mut(gid).outcomes = Some(vec![BoundedOutcome::concrete_interned(1., child, 0)]);
    m.dirty_groups.clear();
    m.group_mut(gid).dirty = false;
    m.flat_synced = true;
    let certified = |matrix: &NodeMatrix| {
        certify_if_exact(solver, root, matrix);
        root.bound.read().exact_certified
    };
    // The child completed after this coordinate's most recent backup.
    assert!(!certified(&m));
    m.group_mut(gid).lower = 1.;
    assert!(!certified(&m));
    m.cells.publish(0, [1., 1.]);
    m.group_mut(gid).lower = -1.;
    assert!(!certified(&m));
    m.group_mut(gid).lower = 1.;
    m.mark_group_dirty(gid);
    assert!(!certified(&m));
    m.dirty_groups.clear();
    m.group_mut(gid).dirty = false;
    assert!(certified(&m));
}
