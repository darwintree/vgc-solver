use super::*;
use crate::solver::arena::storage::{CellRead, CellStorage};
pub(super) struct CellChange {
    pub(super) i: usize,
    pub(super) j: usize,
    pub(super) old_lo: f64,
    pub(super) old_hi: f64,
    pub(super) new_lo: f64,
    pub(super) new_hi: f64,
    pub(super) probes: u32,
}

/// Records one flat matrix cell change and updates axis accumulators.
pub(super) fn record_changed(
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
    matrix.cells.publish(
        idx,
        [
            if new_lo != old_lo { new_lo } else { old_lo },
            if new_hi != old_hi { new_hi } else { old_hi },
        ],
    );
    if new_lo != old_lo {
        *mask |= 1;
        changed_lower.push((i as u16, j as u16));
        if old_lo <= DEFAULT_LOWER + FRONTIER_TIE_EPSILON
            && new_lo > DEFAULT_LOWER + FRONTIER_TIE_EPSILON
        {
            matrix.row_blockers[i] -= 1;
        } else if old_lo > DEFAULT_LOWER + FRONTIER_TIE_EPSILON
            && new_lo <= DEFAULT_LOWER + FRONTIER_TIE_EPSILON
        {
            matrix.row_blockers[i] += 1;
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
        changed_upper.push((i as u16, j as u16));
        if old_hi >= DEFAULT_UPPER - FRONTIER_TIE_EPSILON
            && new_hi < DEFAULT_UPPER - FRONTIER_TIE_EPSILON
        {
            matrix.col_blockers[j] -= 1;
        } else if old_hi < DEFAULT_UPPER - FRONTIER_TIE_EPSILON
            && new_hi >= DEFAULT_UPPER - FRONTIER_TIE_EPSILON
        {
            matrix.col_blockers[j] += 1;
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
pub(super) fn recompute_dirty_axes(matrix: &mut NodeMatrix, non_monotone: [bool; 2]) {
    let (m, n) = (matrix.m, matrix.n);
    for r_idx in 0..matrix.dirty_row_list.len() {
        let i = matrix.dirty_row_list[r_idx] as usize;
        matrix.dirty_row_flags[i] = 0;
        let rf = match &matrix.cells {
            CellStorage::Sparse(s) if !s.row_full(i) => DEFAULT_LOWER,
            CellStorage::Sparse(s) => row_min(s, i, n, LOWER),
            CellStorage::Dense(d) => row_min(d, i, n, LOWER),
        };
        if rf > matrix.row_floor[i] + EPSILON {
            matrix.row_stall_probes[i].store(0, Ordering::Relaxed);
        }
        matrix.row_floor[i] = rf;
        if !non_monotone[LOWER] && rf > matrix.best_pure_row_floor {
            matrix.best_pure_row_floor = rf;
        }
        if non_monotone[UPPER] {
            matrix.row_opt_floor[i] = match &matrix.cells {
                CellStorage::Sparse(s) => row_min(s, i, n, UPPER),
                CellStorage::Dense(d) => row_min(d, i, n, UPPER),
            };
        }
    }
    matrix.dirty_row_list.clear();

    for c_idx in 0..matrix.dirty_col_list.len() {
        let j = matrix.dirty_col_list[c_idx] as usize;
        matrix.dirty_col_flags[j] = 0;
        let cc = match &matrix.cells {
            CellStorage::Sparse(s) if !s.col_full(j) => DEFAULT_UPPER,
            CellStorage::Sparse(s) => col_max(s, j, m, n, UPPER),
            CellStorage::Dense(d) => col_max(d, j, m, n, UPPER),
        };
        if cc < matrix.col_ceil[j] - EPSILON {
            matrix.col_stall_probes[j].store(0, Ordering::Relaxed);
        }
        matrix.col_ceil[j] = cc;
        if !non_monotone[UPPER] && cc < matrix.best_pure_col_ceil {
            matrix.best_pure_col_ceil = cc;
        }
        if non_monotone[LOWER] {
            matrix.col_opt_ceil[j] = match &matrix.cells {
                CellStorage::Sparse(s) => col_max(s, j, m, n, LOWER),
                CellStorage::Dense(d) => col_max(d, j, m, n, LOWER),
            };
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

fn row_min(cells: &impl CellRead, i: usize, n: usize, k: usize) -> f64 {
    let mut min = cells.bounds(i * n)[k];
    for j in 1..n {
        if min <= DEFAULT_LOWER {
            break;
        }
        min = min.min(cells.bounds(i * n + j)[k]);
    }
    min
}

fn col_max(cells: &impl CellRead, j: usize, m: usize, n: usize, k: usize) -> f64 {
    let mut max = cells.bounds(j)[k];
    for i in 1..m {
        if max >= DEFAULT_UPPER {
            break;
        }
        max = max.max(cells.bounds(i * n + j)[k]);
    }
    max
}
