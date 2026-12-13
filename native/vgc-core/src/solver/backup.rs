//! Chaotic backup / refresh pass over the node DAG.
//!
//! Mirrors the TS _cellBounds, _refresh, _enqueueParentCells and _backupFrom
//! routines in src/bounded-solver.ts. A node matrix lock is taken for one node
//! at a time and dropped before dominance, transposition-table or parents locks.

mod cell;
mod certificate;

pub(crate) use cell::box_side;
pub use cell::compute_cell_bounds;

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::TryLockError;

use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::solver::arena::{
    BoundSnapshot, CellGroupId, NodeId, NodeMatrix, ParentLink, SearchNode, SparseSupport,
    DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, FRONTIER_TIE_EPSILON, PROBABILITY_SUM_TOLERANCE,
    TW_P1_BIT, TW_P2_BIT,
};
use crate::solver::dominance::PropagationOutput;
use crate::solver::matrix::{solve_matrix_fast, FastSolveHints, MatrixScratch, MatrixSolution};
use crate::solver::protect::try_protect_contraction;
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
        let changed = (after.lower - before.lower).abs() > EPSILON
            || (after.upper - before.upper).abs() > EPSILON
            || after.exact_certified != before.exact_certified;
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
struct CellChange {
    i: usize,
    j: usize,
    old_lo: f64,
    old_hi: f64,
    new_lo: f64,
    new_hi: f64,
    probes: u32,
}

/// Records one flat matrix cell change and updates axis accumulators.
fn record_changed(
    matrix: &mut NodeMatrix,
    change: CellChange,
    mask: &mut u8,
    changed_lower: &mut Vec<(u16, u16)>,
    changed_upper: &mut Vec<(u16, u16)>,
    non_monotone: &mut [bool; 2],
) {
    let CellChange {
        i,
        j,
        old_lo,
        old_hi,
        new_lo,
        new_hi,
        probes,
    } = change;
    let idx = matrix.idx(i, j);
    if new_lo != old_lo {
        *mask |= 1;
        matrix.lower_matrix[idx] = new_lo;
        changed_lower.push((i as u16, j as u16));
        if old_lo <= DEFAULT_LOWER + FRONTIER_TIE_EPSILON
            && new_lo > DEFAULT_LOWER + FRONTIER_TIE_EPSILON
        {
            matrix.row_blockers[i] -= 1;
        }
        let delta = new_lo - old_lo;
        matrix.row_lower_sum[i] += delta;
        if delta > 1e-4 {
            matrix.row_stall_probes[i].store(0, Ordering::Relaxed);
        }
        if new_lo > old_lo {
            if new_lo > matrix.col_opt_ceil[j] {
                matrix.col_opt_ceil[j] = new_lo;
            }
            if old_lo <= matrix.row_floor[i] {
                matrix.mark_row_dirty(i);
            }
        } else {
            non_monotone[LOWER] = true;
            matrix.mark_row_dirty(i);
            matrix.mark_col_dirty(j);
        }
    }
    if new_hi != old_hi {
        *mask |= 2;
        matrix.upper_matrix[idx] = new_hi;
        changed_upper.push((i as u16, j as u16));
        if old_hi >= DEFAULT_UPPER - FRONTIER_TIE_EPSILON
            && new_hi < DEFAULT_UPPER - FRONTIER_TIE_EPSILON
        {
            matrix.col_blockers[j] -= 1;
        }
        let delta = new_hi - old_hi;
        matrix.col_upper_sum[j] += delta;
        if delta < -1e-4 {
            matrix.col_stall_probes[j].store(0, Ordering::Relaxed);
        }
        if new_hi < old_hi {
            if new_hi < matrix.row_opt_floor[i] {
                matrix.row_opt_floor[i] = new_hi;
            }
            if old_hi >= matrix.col_ceil[j] {
                matrix.mark_col_dirty(j);
            }
        } else {
            non_monotone[UPPER] = true;
            matrix.mark_row_dirty(i);
            matrix.mark_col_dirty(j);
        }
    }
    if probes > 0
        && old_lo <= DEFAULT_LOWER + EPSILON
        && old_hi >= DEFAULT_UPPER - EPSILON
        && (new_lo > DEFAULT_LOWER + EPSILON || new_hi < DEFAULT_UPPER - EPSILON)
    {
        matrix.row_opaque_probes[i].fetch_sub(probes as i32, Ordering::Relaxed);
        matrix.col_opaque_probes[j].fetch_sub(probes as i32, Ordering::Relaxed);
    }
}

/// Rebuilds row floors and column ceils touched since the last refresh.
fn recompute_dirty_axes(matrix: &mut NodeMatrix, non_monotone: [bool; 2]) {
    let (m, n) = (matrix.m, matrix.n);
    for r_idx in 0..matrix.dirty_row_list.len() {
        let i = matrix.dirty_row_list[r_idx] as usize;
        matrix.dirty_row_flags[i] = 0;
        let row = &matrix.lower_matrix[i * n..(i + 1) * n];
        let mut rf = row[0];
        if rf > DEFAULT_LOWER {
            for &v in &row[1..] {
                rf = rf.min(v);
                if rf <= DEFAULT_LOWER {
                    break;
                }
            }
        }
        if rf > matrix.row_floor[i] + EPSILON {
            matrix.row_stall_probes[i].store(0, Ordering::Relaxed);
        }
        matrix.row_floor[i] = rf;
        if !non_monotone[LOWER] && rf > matrix.best_pure_row_floor {
            matrix.best_pure_row_floor = rf;
        }
        if non_monotone[UPPER] {
            let urow = &matrix.upper_matrix[i * n..(i + 1) * n];
            let mut rof = urow[0];
            for &v in &urow[1..] {
                rof = rof.min(v);
            }
            matrix.row_opt_floor[i] = rof;
        }
    }
    matrix.dirty_row_list.clear();

    for c_idx in 0..matrix.dirty_col_list.len() {
        let j = matrix.dirty_col_list[c_idx] as usize;
        matrix.dirty_col_flags[j] = 0;
        let mut cc = matrix.upper_matrix[j];
        if cc < DEFAULT_UPPER {
            for i in 1..m {
                cc = cc.max(matrix.upper_matrix[i * n + j]);
                if cc >= DEFAULT_UPPER {
                    break;
                }
            }
        }
        if cc < matrix.col_ceil[j] - EPSILON {
            matrix.col_stall_probes[j].store(0, Ordering::Relaxed);
        }
        matrix.col_ceil[j] = cc;
        if !non_monotone[UPPER] && cc < matrix.best_pure_col_ceil {
            matrix.best_pure_col_ceil = cc;
        }
        if non_monotone[LOWER] {
            let mut coc = matrix.lower_matrix[j];
            for i in 1..m {
                coc = coc.max(matrix.lower_matrix[i * n + j]);
            }
            matrix.col_opt_ceil[j] = coc;
        }
    }
    matrix.dirty_col_list.clear();

    if non_monotone[LOWER] && m > 0 {
        matrix.best_pure_row_floor = matrix
            .row_floor
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
    }
    if non_monotone[UPPER] && n > 0 {
        matrix.best_pure_col_ceil = matrix
            .col_ceil
            .iter()
            .copied()
            .fold(f64::INFINITY, f64::min);
    }
}

/// Solves one side of the node matrix and applies the security interval.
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

    // Security value and provenance over the opponent support, one pass.
    let flags = [node.action_flags1.get(), node.action_flags2.get()][k];
    let tailwind_bit = [TW_P1_BIT, TW_P2_BIT][k];
    let (mut depth, mut faint, mut drain) = (0u16, 0u16, false);
    for &support in &scratch.sup_idx {
        if let Some(&(has_drain, has_tailwind)) = flags.and_then(|f| f.get(support)) {
            drain |= has_drain;
            if has_tailwind {
                faint |= tailwind_bit;
            }
        }
    }
    let mut security = [f64::INFINITY, f64::NEG_INFINITY][k];
    for other in 0..[n, m][k] {
        let mut sum = 0.0;
        for (q, &support) in scratch.sup_idx.iter().enumerate() {
            let (i, j) = if k == LOWER {
                (support, other)
            } else {
                (other, support)
            };
            let idx = matrix.idx(i, j);
            let value = [&matrix.lower_matrix, &matrix.upper_matrix][k][idx];
            sum += scratch.sup_w[q] * value;
            if !tightened(k, value) {
                continue;
            }
            match matrix.group_id(i, j).map(|gid| matrix.group(gid)) {
                Some(group) if k == LOWER => {
                    depth = depth.max(group.lower_depth.max(1));
                    faint |= group.lower_faint_mask;
                    drain |= group.lower_used_drain;
                }
                Some(group) => {
                    depth = depth.max(group.upper_depth.max(1));
                    faint |= group.upper_faint_mask;
                    drain |= group.upper_used_drain;
                }
                None => depth = depth.max(1),
            }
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
    let bounded = clamp_bound(security + if k == LOWER { -slack } else { slack });
    let candidate = Some((bounded, depth, faint, drain));
    if k == LOWER {
        node.bound.write_monotone(candidate, None, false);
    } else {
        node.bound.write_monotone(None, candidate, false);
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
        let (new_lo, new_hi) = compute_cell_bounds(&solver.arena, matrix.group_mut(gid));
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
    if node_id != solver.root_id
        && try_protect_contraction(&solver.ctx, &solver.arena, node, matrix)
    {
        solver
            .stats
            .protect_contractions
            .fetch_add(1, Ordering::Relaxed);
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
        solver.dominance.propagate(
            &solver.arena,
            node_id,
            Some(solver.root_id),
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
