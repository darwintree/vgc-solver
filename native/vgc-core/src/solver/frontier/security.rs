//! Security-row / security-column frontier selection.

use crate::solver::arena::{
    CellConcurrency, ChunkedArena, NodeMatrix, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON,
    FRONTIER_TIE_EPSILON,
};

use super::joint;
use super::scan::{adjust_score, can_expand_cell, cell_bounds, tie_break, tie_prefers};
use super::{Candidate, FrontierConfig, FrontierScratch};

/// Picks the security frontier for the current proof direction.
pub(crate) fn choose(
    arena: &ChunkedArena,
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    conc: Option<&CellConcurrency>,
    step_lower: bool,
    scratch: &mut FrontierScratch,
) -> Option<Candidate> {
    let m = matrix.m;
    let n = matrix.n;
    let is_large = m * n > 25;
    let mixed_eps = if is_large { 1e-3 } else { 1e-9 };
    let lower_mixed = matrix
        .lower_solution
        .as_ref()
        .is_some_and(|s| s.value > matrix.best_pure_row_floor + mixed_eps);
    let upper_mixed = matrix
        .upper_solution
        .as_ref()
        .is_some_and(|s| s.value < matrix.best_pure_col_ceil - mixed_eps);
    let mixed_improvement = (step_lower && lower_mixed) || (!step_lower && upper_mixed);
    let mut prefer_unexpanded = mixed_improvement;

    let mut chosen = if mixed_improvement {
        joint::choose_unexpanded(config, matrix, is_large, scratch)
            .or_else(|| joint::choose(arena, config, matrix, conc, scratch))
    } else if step_lower {
        let candidate = lower_row(arena, config, matrix, conc, &mut prefer_unexpanded);
        if prefer_unexpanded {
            joint::choose_unexpanded(config, matrix, is_large, scratch).or(candidate)
        } else {
            candidate
        }
    } else {
        let candidate = upper_column(arena, config, matrix, conc, &mut prefer_unexpanded);
        if prefer_unexpanded {
            joint::choose_unexpanded(config, matrix, is_large, scratch).or(candidate)
        } else {
            candidate
        }
    };

    if chosen.as_ref().is_none_or(|c| c.gap <= 1e-9) {
        chosen = joint::choose(arena, config, matrix, conc, scratch);
    }
    let mut chosen = chosen?;
    if chosen.score <= EPSILON {
        if let Some(fallback) = joint::widest_gap(arena, config, matrix, conc) {
            chosen = fallback;
        }
    }
    Some(chosen)
}

fn row_bounds(matrix: &NodeMatrix) -> (f64, f64) {
    let lower = matrix
        .row_floor
        .iter()
        .copied()
        .fold(DEFAULT_LOWER, f64::max);
    let upper = matrix
        .col_ceil
        .iter()
        .copied()
        .fold(DEFAULT_UPPER, f64::min);
    (lower, upper)
}

fn lower_row(
    arena: &ChunkedArena,
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    conc: Option<&CellConcurrency>,
    prefer_unexpanded: &mut bool,
) -> Option<Candidate> {
    let m = matrix.m;
    let n = matrix.n;
    let is_large = m * n > 25;
    let (node_lower, node_upper) = row_bounds(matrix);
    let mut row = usize::MAX;
    let mut best_close = -1i32;
    let mut best_round = u32::MAX;
    let close_target = node_upper - config.tolerance.max(FRONTIER_TIE_EPSILON);
    let tighten_floor = node_lower + (config.tolerance * 0.5).max(FRONTIER_TIE_EPSILON);
    let base_step = (2 * n).max(64) as i32;
    let proven_step = (8 * n).max(64) as i32;
    for i in 0..m {
        if matrix.row_opt_floor[i] <= node_lower + FRONTIER_TIE_EPSILON {
            continue;
        }
        let can_close = i32::from(
            is_large
                && (matrix.row_opt_floor[i] >= close_target
                    || (matrix.row_floor[i] > DEFAULT_LOWER + EPSILON
                        && matrix.row_opt_floor[i] > tighten_floor)),
        );
        let opaque_round = if is_large
            && matrix.row_floor[i] <= DEFAULT_LOWER + EPSILON
            && matrix.row_lower_sum[i] <= -(n as f64) + EPSILON
        {
            (matrix.row_opaque_probes[i] >> 5) as u32
        } else {
            0
        };
        let step = if matrix.row_floor[i] > DEFAULT_LOWER + EPSILON {
            proven_step
        } else {
            base_step
        };
        let stall_round = if is_large {
            (matrix.row_stall_probes[i].max(0) / step) as u32
        } else {
            0
        };
        let round = opaque_round.wrapping_add(stall_round);
        let better = row == usize::MAX
            || can_close > best_close
            || (can_close == best_close
                && (round < best_round || (round == best_round && row_rank(matrix, i, row, n))));
        if better {
            row = i;
            best_close = can_close;
            best_round = round;
        }
    }
    if row == usize::MAX {
        row = 0;
        for i in 1..m {
            if row_rank(matrix, i, row, n) {
                row = i;
            }
        }
    }
    if !is_large && matrix.row_opt_floor[row] < DEFAULT_UPPER - EPSILON {
        *prefer_unexpanded = true;
    }
    if matrix.row_opt_floor[row] - matrix.row_floor[row] <= FRONTIER_TIE_EPSILON {
        return None;
    }
    pick_column(arena, config, matrix, conc, row, is_large)
}

fn row_rank(matrix: &NodeMatrix, i: usize, row: usize, n: usize) -> bool {
    let tie = (matrix.row_floor[i] - matrix.row_floor[row]).abs() <= FRONTIER_TIE_EPSILON;
    matrix.row_floor[i] > matrix.row_floor[row] + FRONTIER_TIE_EPSILON
        || (tie
            && matrix.row_lower_sum[i]
                > matrix.row_lower_sum[row] + n as f64 * FRONTIER_TIE_EPSILON)
}

fn cell_probes(matrix: &NodeMatrix, i: usize, j: usize) -> i64 {
    matrix
        .group_id(i, j)
        .map_or(0, |gid| i64::from(matrix.group(gid).probes))
}

fn pick_column(
    arena: &ChunkedArena,
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    conc: Option<&CellConcurrency>,
    row: usize,
    is_large: bool,
) -> Option<Candidate> {
    let n = matrix.n;
    let bound_tie_eps = if is_large { 1e-7 } else { FRONTIER_TIE_EPSILON };
    let mut best: Option<Candidate> = None;
    let mut best_bound = f64::INFINITY;
    let mut best_round = i64::MAX;
    let mut best_hash = 0u64;
    for j in 0..n {
        if !can_expand_cell(arena, matrix, row, j) {
            continue;
        }
        let (lo, hi) = cell_bounds(matrix, row, j);
        let gap = hi - lo;
        let cell_round = if is_large {
            cell_probes(matrix, row, j) >> 4
        } else {
            0
        };
        let better_gap = if is_large {
            best.map_or(gap > 0.0, |b| gap < b.gap - EPSILON)
        } else {
            best.map_or(gap > 0.0, |b| gap > b.gap + EPSILON)
        };
        let score = adjust_score(config, conc, row, j, gap);
        let hash = tie_break(config, row, j);
        let better = match best {
            None => true,
            Some(ref b) => {
                let bound_tie = (lo - best_bound).abs() <= bound_tie_eps;
                if lo < best_bound - bound_tie_eps {
                    true
                } else if bound_tie {
                    cell_round < best_round
                        || (cell_round == best_round
                            && (better_gap
                                || ((gap - b.gap).abs() <= EPSILON
                                    && tie_prefers((score, hash), (b.score, best_hash)))))
                } else {
                    false
                }
            }
        };
        if better {
            best = Some(Candidate {
                i: row,
                j,
                score,
                gap,
            });
            best_bound = lo;
            best_round = cell_round;
            best_hash = hash;
        }
    }
    best.map(|c| Candidate {
        i: c.i,
        j: c.j,
        score: c.gap,
        gap: c.gap,
    })
}

fn upper_column(
    arena: &ChunkedArena,
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    conc: Option<&CellConcurrency>,
    prefer_unexpanded: &mut bool,
) -> Option<Candidate> {
    let m = matrix.m;
    let n = matrix.n;
    let is_large = m * n > 25;
    let (node_lower, node_upper) = row_bounds(matrix);
    let mut column = usize::MAX;
    let mut best_close = -1i32;
    let mut best_round = u32::MAX;
    let close_target = node_lower + config.tolerance.max(FRONTIER_TIE_EPSILON);
    let tighten_ceil = node_upper - (config.tolerance * 0.5).max(FRONTIER_TIE_EPSILON);
    let base_step = (2 * m).max(64) as i32;
    let proven_step = (8 * m).max(64) as i32;
    for j in 0..n {
        if matrix.col_opt_ceil[j] >= node_upper - FRONTIER_TIE_EPSILON {
            continue;
        }
        let can_close = i32::from(
            is_large
                && (matrix.col_opt_ceil[j] <= close_target
                    || (matrix.col_ceil[j] < DEFAULT_UPPER - EPSILON
                        && matrix.col_opt_ceil[j] < tighten_ceil)),
        );
        let opaque_round = if is_large
            && matrix.col_ceil[j] >= DEFAULT_UPPER - EPSILON
            && matrix.col_upper_sum[j] >= m as f64 - EPSILON
        {
            (matrix.col_opaque_probes[j] >> 5) as u32
        } else {
            0
        };
        let step = if matrix.col_ceil[j] < DEFAULT_UPPER - EPSILON {
            proven_step
        } else {
            base_step
        };
        let stall_round = if is_large {
            (matrix.col_stall_probes[j].max(0) / step) as u32
        } else {
            0
        };
        let round = opaque_round.wrapping_add(stall_round);
        let better = column == usize::MAX
            || can_close > best_close
            || (can_close == best_close
                && (round < best_round
                    || (round == best_round && column_rank(matrix, j, column, m))));
        if better {
            column = j;
            best_close = can_close;
            best_round = round;
        }
    }
    if column == usize::MAX {
        column = 0;
        for j in 1..n {
            if column_rank(matrix, j, column, m) {
                column = j;
            }
        }
    }
    if !is_large && matrix.col_opt_ceil[column] > DEFAULT_LOWER + EPSILON {
        *prefer_unexpanded = true;
    }
    if matrix.col_ceil[column] - matrix.col_opt_ceil[column] <= FRONTIER_TIE_EPSILON {
        return None;
    }
    pick_row(arena, config, matrix, conc, column, is_large)
}

fn column_rank(matrix: &NodeMatrix, j: usize, column: usize, m: usize) -> bool {
    let tie = (matrix.col_ceil[j] - matrix.col_ceil[column]).abs() <= FRONTIER_TIE_EPSILON;
    matrix.col_ceil[j] < matrix.col_ceil[column] - FRONTIER_TIE_EPSILON
        || (tie
            && matrix.col_upper_sum[j]
                < matrix.col_upper_sum[column] - m as f64 * FRONTIER_TIE_EPSILON)
}

fn pick_row(
    arena: &ChunkedArena,
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    conc: Option<&CellConcurrency>,
    column: usize,
    is_large: bool,
) -> Option<Candidate> {
    let m = matrix.m;
    let bound_tie_eps = if is_large { 1e-7 } else { FRONTIER_TIE_EPSILON };
    let mut best: Option<Candidate> = None;
    let mut best_bound = f64::NEG_INFINITY;
    let mut best_round = i64::MAX;
    let mut best_hash = 0u64;
    for i in 0..m {
        if !can_expand_cell(arena, matrix, i, column) {
            continue;
        }
        let (lo, hi) = cell_bounds(matrix, i, column);
        let gap = hi - lo;
        let cell_round = if is_large {
            cell_probes(matrix, i, column) >> 4
        } else {
            0
        };
        let better_gap = if is_large {
            best.map_or(gap > 0.0, |b| gap < b.gap - EPSILON)
        } else {
            best.map_or(gap > 0.0, |b| gap > b.gap + EPSILON)
        };
        let score = adjust_score(config, conc, i, column, gap);
        let hash = tie_break(config, i, column);
        let better = match best {
            None => true,
            Some(ref b) => {
                let bound_tie = (hi - best_bound).abs() <= bound_tie_eps;
                if hi > best_bound + bound_tie_eps {
                    true
                } else if bound_tie {
                    cell_round < best_round
                        || (cell_round == best_round
                            && (better_gap
                                || ((gap - b.gap).abs() <= EPSILON
                                    && tie_prefers((score, hash), (b.score, best_hash)))))
                } else {
                    false
                }
            }
        };
        if better {
            best = Some(Candidate {
                i,
                j: column,
                score,
                gap,
            });
            best_bound = hi;
            best_round = cell_round;
            best_hash = hash;
        }
    }
    best.map(|c| Candidate {
        i: c.i,
        j: c.j,
        score: c.gap,
        gap: c.gap,
    })
}

/// Marks a fully unknown chosen cell as probed, mirroring TS large-matrix rotation.
pub(crate) fn note_probe(matrix: &mut NodeMatrix, i: usize, j: usize, step_lower: bool) {
    if let Some(gid) = matrix.group_id(i, j) {
        let group = matrix.group_mut(gid);
        group.probes = group.probes.saturating_add(1);
    }
    if step_lower {
        matrix.row_opaque_probes[i] = matrix.row_opaque_probes[i].saturating_add(1);
    } else {
        matrix.col_opaque_probes[j] = matrix.col_opaque_probes[j].saturating_add(1);
    }
}

/// Records a stalled probe for large-matrix rotation.
pub(crate) fn note_stall(matrix: &mut NodeMatrix, i: usize, j: usize, step_lower: bool) {
    if step_lower {
        matrix.row_stall_probes[i] = matrix.row_stall_probes[i].saturating_add(1);
    } else {
        matrix.col_stall_probes[j] = matrix.col_stall_probes[j].saturating_add(1);
    }
}
