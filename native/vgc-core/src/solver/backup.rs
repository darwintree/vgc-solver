//! Chaotic backup / refresh pass over the node DAG.
//!
//! Mirrors the TS _cellBounds, _refresh, _enqueueParentCells and _backupFrom
//! routines in src/bounded-solver.ts. A node matrix lock is taken for one node
//! at a time and dropped before dominance, transposition-table or parents locks.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::TryLockError;

use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::solver::arena::{
    BoundSnapshot, BoundedOutcome, CellEquivClass, CellGroupId, ChunkedArena, NodeId, NodeMatrix,
    ParentLink, SearchNode, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, TW_P1_BIT, TW_P2_BIT,
};
use crate::solver::dominance::{apply_lazy_wakes, PropagationOutput};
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

/// (value, depth, faint_mask, used_drain) of one side of a monotone box.
fn box_side(arena: &ChunkedArena, o: &mut BoundedOutcome, k: usize) -> (f64, u16, u16, bool) {
    let default = [DEFAULT_LOWER, DEFAULT_UPPER][k];
    let (lz_lo, lz_hi) = (
        o.lazy_lower.unwrap_or(DEFAULT_LOWER),
        o.lazy_upper.unwrap_or(DEFAULT_UPPER),
    );
    let raw = match [o.child, o.upper_child][k] {
        Some(id) => {
            let s = arena.get(id).bound.read();
            Some((
                [s.lower, s.upper][k],
                [s.lower_depth, s.upper_depth][k],
                [s.lower_faint_mask, s.upper_faint_mask][k],
                [s.lower_used_drain, s.upper_used_drain][k],
            ))
        }
        None => {
            let lazy = (
                [lz_lo, lz_hi][k],
                [o.lazy_lower_depth, o.lazy_upper_depth][k],
                [o.lazy_lower_faint_mask, o.lazy_upper_faint_mask][k],
                [o.lazy_lower_used_drain, o.lazy_upper_used_drain][k],
            );
            [
                o.lazy_lower_snapshot.is_some(),
                o.lazy_upper_snapshot.is_some(),
            ][k]
                .then_some(lazy)
        }
    };
    let Some((value, depth, faint, drain)) = raw else {
        return (default, 0, 0, false);
    };
    let req_faint = [o.lower_req_no_faint_mask, o.upper_req_no_faint_mask][k];
    let req_drain = [o.lower_req_no_drain, o.upper_req_no_drain][k];
    let valid = (req_faint == 0 || faint & req_faint == 0) && (!req_drain || !drain);
    let stored = [o.valid_box_lower, o.valid_box_upper][k];
    let better = if k == LOWER {
        value > stored.unwrap_or(DEFAULT_LOWER) + EPSILON
    } else {
        value < stored.unwrap_or(DEFAULT_UPPER) - EPSILON
    };
    if valid && tightened(k, value) && better {
        if k == LOWER {
            o.valid_box_lower = Some(value);
            o.valid_box_lower_depth = depth;
            o.valid_box_lower_faint_mask = faint;
            o.valid_box_lower_used_drain = drain;
        } else {
            o.valid_box_upper = Some(value);
            o.valid_box_upper_depth = depth;
            o.valid_box_upper_faint_mask = faint;
            o.valid_box_upper_used_drain = drain;
        }
    }
    let cache = [o.valid_box_lower, o.valid_box_upper][k].map(|stored| {
        (
            stored,
            [o.valid_box_lower_depth, o.valid_box_upper_depth][k],
            [o.valid_box_lower_faint_mask, o.valid_box_upper_faint_mask][k],
            [o.valid_box_lower_used_drain, o.valid_box_upper_used_drain][k],
        )
    });
    match cache {
        Some((stored, d, f, dr)) if tightened(k, stored) => (stored, d, f, dr),
        _ => (default, 0, 0, false),
    }
}

/// Bounds and provenance of both sides of one outcome.
struct Pair {
    lo: f64,
    hi: f64,
    meta: [(u16, u16, bool); 2],
}

fn outcome_pair(arena: &ChunkedArena, o: &mut BoundedOutcome) -> Pair {
    let flat = |value: f64| Pair {
        lo: value,
        hi: value,
        meta: [(0, 0, false), (0, 0, false)],
    };
    if let Some(utility) = o.utility {
        return flat(utility);
    }
    if o.box_data.is_some() {
        let lo = box_side(arena, o, LOWER);
        let hi = box_side(arena, o, UPPER);
        return Pair {
            lo: lo.0,
            hi: hi.0,
            meta: [(lo.1, lo.2, lo.3), (hi.1, hi.2, hi.3)],
        };
    }
    if let Some(id) = o.child {
        let s = arena.get(id).bound.read();
        return Pair {
            lo: s.lower,
            hi: s.upper,
            meta: [
                (s.lower_depth, s.lower_faint_mask, s.lower_used_drain),
                (s.upper_depth, s.upper_faint_mask, s.upper_used_drain),
            ],
        };
    }
    if o.lazy_snapshot.is_some() {
        return Pair {
            lo: o.lazy_lower.unwrap_or(DEFAULT_LOWER),
            hi: o.lazy_upper.unwrap_or(DEFAULT_UPPER),
            meta: [
                (
                    o.lazy_lower_depth,
                    o.lazy_lower_faint_mask,
                    o.lazy_lower_used_drain,
                ),
                (
                    o.lazy_upper_depth,
                    o.lazy_upper_faint_mask,
                    o.lazy_upper_used_drain,
                ),
            ],
        };
    }
    Pair {
        lo: DEFAULT_LOWER,
        hi: DEFAULT_UPPER,
        meta: [(0, 0, false), (0, 0, false)],
    }
}

/// Recomputes one equivalence group's interval, mirroring _cellBounds.
pub fn compute_cell_bounds(arena: &ChunkedArena, group: &mut CellEquivClass) -> (f64, f64) {
    let Some(mut outcomes) = group.outcomes.take() else {
        return (group.lower, group.upper);
    };
    let (mut lower, mut upper) = (-group.remaining_probability, group.remaining_probability);
    let (mut depth, mut faint, mut drain) = ([0u16; 2], [0u16; 2], [false; 2]);
    for outcome in outcomes.iter_mut() {
        let pair = outcome_pair(arena, outcome);
        let o_faint = outcome.faint_mask;
        for k in [LOWER, UPPER] {
            let value = [pair.lo, pair.hi][k];
            let (d, f, dr) = pair.meta[k];
            if tightened(k, value) {
                depth[k] = depth[k].max(d.saturating_add(1));
                faint[k] |= o_faint | f;
                drain[k] |= dr;
            }
        }
        lower += outcome.probability * pair.lo;
        upper += outcome.probability * pair.hi;
    }

    let next_lower = clamp_bound(lower);
    let next_upper = clamp_bound(upper);
    if next_lower > group.lower + EPSILON {
        group.lower = group.upper.min(next_lower);
        group.lower_depth = if next_lower > group.upper {
            depth[LOWER].max(group.upper_depth)
        } else {
            depth[LOWER]
        };
        group.lower_faint_mask = faint[LOWER];
        group.lower_used_drain = drain[LOWER];
    } else if next_lower > group.lower {
        group.lower = group.upper.min(next_lower);
    }
    if next_upper < group.upper - EPSILON {
        group.upper = group.lower.max(next_upper);
        group.upper_depth = if next_upper < group.lower {
            depth[UPPER].max(group.lower_depth)
        } else {
            depth[UPPER]
        };
        group.upper_faint_mask = faint[UPPER];
        group.upper_used_drain = drain[UPPER];
    } else if next_upper < group.upper {
        group.upper = group.lower.max(next_upper);
    }
    group.outcomes = Some(outcomes);
    (group.lower, group.upper)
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
    need: &mut [bool; 2],
    prev: [Option<&[f64]>; 2],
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
        let delta = new_lo - old_lo;
        matrix.row_lower_sum[i] += delta;
        if delta > 1e-4 {
            matrix.row_stall_probes[i] = 0;
        }
        if !need[LOWER] && (delta < 0.0 || prev[UPPER].is_some_and(|p| p[j] > 0.0)) {
            need[LOWER] = true;
        }
    }
    if new_hi != old_hi {
        *mask |= 2;
        matrix.upper_matrix[idx] = new_hi;
        let delta = new_hi - old_hi;
        matrix.col_upper_sum[j] += delta;
        if delta < -1e-4 {
            matrix.col_stall_probes[j] = 0;
        }
        if !need[UPPER] && (delta > 0.0 || prev[LOWER].is_some_and(|p| p[i] > 0.0)) {
            need[UPPER] = true;
        }
    }
    if probes > 0
        && old_lo <= DEFAULT_LOWER + EPSILON
        && old_hi >= DEFAULT_UPPER - EPSILON
        && (new_lo > DEFAULT_LOWER + EPSILON || new_hi < DEFAULT_UPPER - EPSILON)
    {
        matrix.row_opaque_probes[i] -= probes as i32;
        matrix.col_opaque_probes[j] -= probes as i32;
    }
    matrix.mark_row_dirty(i);
    matrix.mark_col_dirty(j);
}

/// Rebuilds row floors and column ceils touched since the last refresh.
fn recompute_dirty_axes(matrix: &mut NodeMatrix) {
    let (m, n) = (matrix.m, matrix.n);
    for &row in std::mem::take(&mut matrix.dirty_row_list).iter() {
        let i = row as usize;
        matrix.dirty_row_flags[i] = 0;
        let (mut rf, mut rof) = (
            matrix.lower_matrix[matrix.idx(i, 0)],
            matrix.upper_matrix[matrix.idx(i, 0)],
        );
        for j in 1..n {
            let idx = matrix.idx(i, j);
            rf = rf.min(matrix.lower_matrix[idx]);
            rof = rof.min(matrix.upper_matrix[idx]);
        }
        if rf > matrix.row_floor[i] + EPSILON {
            matrix.row_stall_probes[i] = 0;
        }
        matrix.row_floor[i] = rf;
        matrix.row_opt_floor[i] = rof;
    }
    for &col in std::mem::take(&mut matrix.dirty_col_list).iter() {
        let j = col as usize;
        matrix.dirty_col_flags[j] = 0;
        let (mut cc, mut coc) = (
            matrix.upper_matrix[matrix.idx(0, j)],
            matrix.lower_matrix[matrix.idx(0, j)],
        );
        for i in 1..m {
            let idx = matrix.idx(i, j);
            cc = cc.max(matrix.upper_matrix[idx]);
            coc = coc.max(matrix.lower_matrix[idx]);
        }
        if cc < matrix.col_ceil[j] - EPSILON {
            matrix.col_stall_probes[j] = 0;
        }
        matrix.col_ceil[j] = cc;
        matrix.col_opt_ceil[j] = coc;
    }
    if m > 0 && matrix.dirty_row_flags.iter().all(|&f| f == 0) {
        matrix.best_pure_row_floor = matrix
            .row_floor
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
    }
    if n > 0 && matrix.dirty_col_flags.iter().all(|&f| f == 0) {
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
) {
    let (m, n) = (matrix.m, matrix.n);
    solver.stats.matrix_solves.fetch_add(1, Ordering::Relaxed);
    let (prev_p1, prev_p2) = match solution_slot(matrix, k) {
        Some(previous) => (Some(previous.p1.clone()), Some(previous.p2.clone())),
        None => (None, None),
    };
    let row_mins = [matrix.row_floor.as_slice(), matrix.row_opt_floor.as_slice()][k];
    let col_maxs = [matrix.col_opt_ceil.as_slice(), matrix.col_ceil.as_slice()][k];
    let data = [
        matrix.lower_matrix.as_slice(),
        matrix.upper_matrix.as_slice(),
    ][k];
    let hints = FastSolveHints {
        prev_p1: prev_p1.as_deref(),
        prev_p2: prev_p2.as_deref(),
        row_mins: Some(row_mins),
        col_maxs: Some(col_maxs),
        ..FastSolveHints::default()
    };
    let Ok(solution) = solve_matrix_fast(data, m, n, hints, &mut scratch.matrix_scratch) else {
        return;
    };

    let weights = if k == LOWER {
        &solution.p1
    } else {
        &solution.p2
    };
    scratch.sup_idx.clear();
    scratch.sup_w.clear();
    for (idx, &weight) in weights.iter().enumerate() {
        if weight > 1e-15 {
            scratch.sup_idx.push(idx);
            scratch.sup_w.push(weight);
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

    let bounded = clamp_bound(security + [-1e-10, 1e-10][k]);
    let candidate = Some((bounded, depth, faint, drain));
    if k == LOWER {
        node.bound.write_monotone(candidate, None, false);
    } else {
        node.bound.write_monotone(None, candidate, false);
    }
    *solution_slot(matrix, k) = Some(solution);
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
        match lock.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return RefreshStatus::Skipped,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        }
    } else {
        lock.lock().unwrap_or_else(|e| e.into_inner())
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
    let mut mask: u8 = if matrix.lower_solution.is_none() {
        3
    } else {
        0
    };
    let prev_p1 = matrix.upper_solution.as_ref().map(|s| s.p1.clone());
    let prev_p2 = matrix.lower_solution.as_ref().map(|s| s.p2.clone());
    let mut need = [prev_p2.is_none(), prev_p1.is_none()];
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

    for gid in std::mem::take(&mut matrix.dirty_groups) {
        let (new_lo, new_hi) = compute_cell_bounds(&solver.arena, matrix.group_mut(gid));
        for ci in 0..matrix.group(gid).coords.len() {
            let coord = matrix.group(gid).coords[ci];
            let (i, j) = (coord.i as usize, coord.j as usize);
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
                    probes: coord.probes,
                },
                &mut mask,
                &mut need,
                [prev_p1.as_deref(), prev_p2.as_deref()],
            );
            if coord.probes > 0
                && old_lo <= DEFAULT_LOWER + EPSILON
                && old_hi >= DEFAULT_UPPER - EPSILON
                && (new_lo > DEFAULT_LOWER + EPSILON || new_hi < DEFAULT_UPPER - EPSILON)
            {
                matrix.group_mut(gid).coords[ci].probes = 0;
            }
        }
        let group = matrix.group_mut(gid);
        group.dirty = false;
        group.needs_sync = false;
    }

    recompute_dirty_axes(matrix);

    if mask != 0 && (need[LOWER] || need[UPPER]) {
        if need[LOWER] || matrix.lower_solution.is_none() {
            solve_side(solver, node, matrix, LOWER, scratch);
        }
        if need[UPPER] || matrix.upper_solution.is_none() {
            solve_side(solver, node, matrix, UPPER, scratch);
        }
    }
    if try_protect_contraction(&solver.ctx, &solver.arena, node, matrix) {
        solver
            .stats
            .protect_contractions
            .fetch_add(1, Ordering::Relaxed);
    }
    solver.certify_if_exact(node, matrix);
    RefreshStatus::from_bounds(before, node.bound.read())
}

/// Chaotic backup queue mirroring _backupFrom.
pub fn backup_from(
    solver: &SharedSolver,
    start_nodes: &[NodeId],
    scratch: &mut BackupScratch,
    try_lock: bool,
) {
    scratch.queue.clear();
    scratch.queued.clear();
    let seeded: Vec<NodeId> = start_nodes
        .iter()
        .copied()
        .chain(scratch.dirty_parents.drain(..))
        .collect();
    for id in seeded {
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
        if solver.arena.try_get(node_id).is_none() {
            continue;
        }
        let status = refresh_node(solver, node_id, scratch, try_lock);
        solver.stats.backup_updates.fetch_add(1, Ordering::Relaxed);
        // A sibling may have re-dirtied the node right after this pass. Re-queue
        // so coalescing try_locks never strand an update. Uninitialized nodes
        // are skipped by refresh_node, so they must not re-enter the queue.
        let node = solver.arena.get(node_id);
        if node.is_initialized() && node.is_dirty() && scratch.queued.insert(node_id) {
            scratch.queue.push_back(node_id);
        }
        if status != RefreshStatus::Changed {
            continue;
        }
        updates += 1;

        // Dominance locks are only taken after the node matrix lock is dropped.
        let updated = solver.propagate_from(node_id, &mut scratch.prop_out);
        apply_lazy_wakes(
            &solver.arena,
            &scratch.prop_out.lazy_wakes,
            &mut scratch.dirty_parents,
        );
        for id in updated {
            solver.enqueue_parent_links(id, scratch);
        }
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
