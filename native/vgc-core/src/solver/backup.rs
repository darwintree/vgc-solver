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

/// Collapses a certified-exact node interval onto a single value.
fn certify_if_exact(solver: &SharedSolver, node: &SearchNode, matrix: &NodeMatrix) {
    let bound = node.bound.read();
    // Mirrors computeExactCertified: degenerate interval plus every
    // populated cell terminal or pointing at an exact child.
    let exact = bound.upper - bound.lower <= 1e-8
        && matrix.populated_cell_count >= matrix.m * matrix.n
        && matrix.populated_coords.iter().all(|&(_, _, gid)| {
            let group = matrix.group(gid);
            group.outcomes.as_ref().is_some_and(|outcomes| {
                group.remaining_probability == 0.0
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
        });
    if !exact {
        return;
    }
    node.bound.mark_exact();
}

/// One flat cell endpoint change.
fn solve_side(
    solver: &SharedSolver,
    node: &SearchNode,
    matrix: &mut NodeMatrix,
    k: usize,
    scratch: &mut BackupScratch,
    non_monotone: bool,
) {
    let (m, n) = (matrix.m, matrix.n);
    let previous = [&matrix.lower_solution, &matrix.upper_solution][k].as_ref();
    let prev_sup = [&matrix.lower_support, &matrix.upper_support][k].as_ref();
    let row_mins = [matrix.row_floor.as_slice(), matrix.row_opt_floor.as_slice()][k];
    let col_maxs = [matrix.col_opt_ceil.as_slice(), matrix.col_ceil.as_slice()][k];
    let data = [
        matrix.lower_matrix.as_slice(),
        matrix.upper_matrix.as_slice(),
    ][k];
    let changed = if k == LOWER {
        scratch.changed_lower.as_slice()
    } else {
        scratch.changed_upper.as_slice()
    };
    let reused = match (previous, prev_sup) {
        (Some(s), Some(sup)) => certificate::reusable_incremental(
            k,
            s,
            sup,
            data,
            row_mins,
            col_maxs,
            changed,
            non_monotone,
        ),
        (Some(s), None) => certificate::reusable(s, data, row_mins, col_maxs),
        _ => false,
    };
    if reused {
        return;
    }
    let solution = if let Some(saddle) = certificate::saddle(row_mins, col_maxs) {
        saddle
    } else {
        let hints = FastSolveHints {
            prev_p1: previous.map(|s| s.p1.as_slice()),
            prev_p2: previous.map(|s| s.p2.as_slice()),
            prev_p1_support: prev_sup.map(|s| s.p1.as_slice()),
            prev_p2_support: prev_sup.map(|s| s.p2.as_slice()),
            row_mins: Some(row_mins),
            col_maxs: Some(col_maxs),
            ..FastSolveHints::default()
        };
        solver.stats.matrix_solves.fetch_add(1, Ordering::Relaxed);
        let Ok(solution) = solve_matrix_fast(data, m, n, hints, &mut scratch.matrix_scratch) else {
            return;
        };
        solution
    };

    let built_sup = certificate::build_support(&solution, data, row_mins, col_maxs);
    scratch.sup_idx.clear();
    scratch.sup_w.clear();
    if let Some(sup) = &built_sup {
        let entries = if k == LOWER { &sup.p1 } else { &sup.p2 };
        for &(idx, weight) in entries {
            scratch.sup_idx.push(idx);
            scratch.sup_w.push(weight);
        }
    } else {
        let weights = if k == LOWER {
            &solution.p1
        } else {
            &solution.p2
        };
        for (idx, &weight) in weights.iter().enumerate() {
            if weight > 0.0 {
                scratch.sup_idx.push(idx);
                scratch.sup_w.push(weight);
            }
        }
    }

    let replies = [n, m][k];
    let index = |support, other| {
        if k == LOWER {
            matrix.idx(support, other)
        } else {
            matrix.idx(other, support)
        }
    };
    // A unit pure strategy's security is already maintained by the dirty axes.
    let bounded = if scratch.sup_w.as_slice() == [1.0] {
        let a = scratch.sup_idx[0];
        if k == LOWER {
            row_mins[a]
        } else {
            col_maxs[a]
        }
    } else {
        let mut security = [f64::INFINITY, f64::NEG_INFINITY][k];
        for other in 0..replies {
            let mut sum = 0.0;
            for (q, &support) in scratch.sup_idx.iter().enumerate() {
                sum += scratch.sup_w[q] * data[index(support, other)];
            }
            security = if k == LOWER {
                security.min(sum)
            } else {
                security.max(sum)
            };
        }

        let slack = if scratch.sup_idx.len() <= 1 {
            0.0
        } else {
            1e-12
        };
        clamp_bound(security + if k == LOWER { -slack } else { slack })
    };
    // A tie can still replace the entire proof with a broader domain or
    // a shorter proof. Only strictly worse candidates are redundant.
    let can_publish = if k == LOWER {
        bounded > DEFAULT_LOWER && bounded >= node.bound.read().lower
    } else {
        bounded < DEFAULT_UPPER && bounded <= node.bound.read().upper
    };
    if can_publish {
        // Proving support against every legal response, including off-equilibrium cells.
        let flags = [node.action_flags1.get(), node.action_flags2.get()][k];
        let (mut depth, mut faint, mut drain) = (0u16, 0u16, false);
        let mut proof = Requirements::default();
        for &support in &scratch.sup_idx {
            if let Some(&(has_drain, action_bits)) = flags.and_then(|f| f.get(support)) {
                drain |= has_drain;
                faint |= action_bits;
            }
            for other in 0..replies {
                let idx = index(support, other);
                let value = data[idx];
                if value == [DEFAULT_LOWER, DEFAULT_UPPER][k] {
                    continue;
                }
                let Some(gid) = matrix.group_id_at(idx) else {
                    proof.block();
                    depth = depth.max(1);
                    continue;
                };
                let group = matrix.group(gid);
                proof.join(&group.pp_proofs[k]);
                depth = depth.max([group.lower_depth, group.upper_depth][k].max(1));
                faint |= [group.lower_faint_mask, group.upper_faint_mask][k];
                drain |= [group.lower_used_drain, group.upper_used_drain][k];
            }
        }
        let domain = proof.publish(&solver.arena.domains, node.roster.as_ref());
        let result = node.bound.publish(
            &solver.arena.domains,
            k == LOWER,
            (bounded, depth, faint, drain, domain),
        );
        if result.changed {
            scratch.publications.push(result.snapshot);
        }
    }
    *solution_slot(matrix, k) = Some(solution);
    *support_slot(matrix, k) = built_sup;
}

/// Refresh one node, mirroring _refresh.
pub fn refresh_node(
    solver: &SharedSolver,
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
    std::mem::swap(&mut matrix.dirty_groups, &mut scratch.dirty_groups);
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
            let (old_lo, old_hi) = (matrix.lower_matrix[idx], matrix.upper_matrix[idx]);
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
    certify_if_exact(solver, node, matrix);
    RefreshStatus::from_bounds(before, node.bound.read())
}

/// Chaotic backup queue mirroring _backupFrom.
pub fn backup_from(
    solver: &SharedSolver,
    start_nodes: &[NodeId],
    scratch: &mut BackupScratch,
    coalesce: bool,
) {
    scratch.queue.clear();
    scratch.queued.clear();
    for id in start_nodes
        .iter()
        .copied()
        .chain(scratch.dirty_parents.drain(..))
    {
        if scratch.queued.insert(id) {
            scratch.queue.push_back(id);
        }
    }
    let max_updates = (solver.options.max_nodes.max(1) as u64) * 1000;

    let mut updates = 0u64;
    while let Some(node_id) = scratch.queue.pop_front() {
        scratch.queued.remove(&node_id);
        if updates > 0 && updates.is_multiple_of(64) && solver.timed_out() {
            solver.set_stop_reason("time");
            break;
        }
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
        updates += 1;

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

        if solver.stats.backup_updates.load(Ordering::Relaxed) > max_updates {
            solver.set_stop_reason("stalled");
            break;
        }
    }
    scratch.queue.clear();
    scratch.queued.clear();
}
