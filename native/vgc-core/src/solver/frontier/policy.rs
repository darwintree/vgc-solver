//! Root selection policy and proof-direction choice.

use crate::solver::arena::{
    BoundSnapshot, NodeId, NodeMatrix, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, FRONTIER_TIE_EPSILON,
};

use super::{FrontierConfig, FrontierScratch, SelectionPolicy};

/// Mirrors `selectionPolicyForRoot`.
pub fn selection_policy_for_root(
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    bound: BoundSnapshot,
    scratch: &mut FrontierScratch,
) -> SelectionPolicy {
    if config.selection_policy != SelectionPolicy::Auto {
        return config.selection_policy;
    }
    let (Some(lower), Some(upper)) = (&matrix.lower_solution, &matrix.upper_solution) else {
        scratch.auto_joint = false;
        return SelectionPolicy::Security;
    };
    let is_large = config.root_is_large_matrix;
    let flat_upper = upper.value >= DEFAULT_UPPER - EPSILON;
    let flat_lower = lower.value <= DEFAULT_LOWER + EPSILON;
    let lower_mixed_eps = if is_large {
        if flat_upper {
            (config.tolerance * 0.5).max(1e-3)
        } else {
            1e-3
        }
    } else {
        1e-9
    };
    let upper_mixed_eps = if is_large {
        if flat_lower {
            (config.tolerance * 0.5).max(1e-3)
        } else {
            1e-3
        }
    } else {
        1e-9
    };
    let is_mixed = lower.value > matrix.best_pure_row_floor + lower_mixed_eps
        || upper.value < matrix.best_pure_col_ceil - upper_mixed_eps;
    scratch.auto_joint = is_mixed;
    scratch.auto_joint_root_width = bound.width();
    if is_mixed {
        SelectionPolicy::Joint
    } else {
        SelectionPolicy::Security
    }
}

fn group_has_outcomes(matrix: &NodeMatrix, i: usize, j: usize) -> bool {
    matrix
        .group_id(i, j)
        .map(|gid| matrix.group(gid))
        .is_some_and(|g| g.outcomes.is_some() && g.remaining_probability <= EPSILON)
}

/// Chooses the proof direction for the first expanded node of a traversal.
pub(crate) fn choose_direction(
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    root_id: NodeId,
    node_id: NodeId,
    root_bound: BoundSnapshot,
    scratch: &mut FrontierScratch,
) -> bool {
    let m = matrix.m;
    let n = matrix.n;
    let is_large = m * n > 25;
    let r_floor = &matrix.row_floor;
    let r_opt = &matrix.row_opt_floor;
    let r_lower = &matrix.row_lower_sum;
    let c_ceil = &matrix.col_ceil;
    let c_opt = &matrix.col_opt_ceil;
    let c_upper = &matrix.col_upper_sum;
    let at_upper = root_bound.upper >= DEFAULT_UPPER - EPSILON;
    let at_lower = root_bound.lower <= DEFAULT_LOWER + EPSILON;

    if at_upper && !at_lower {
        let mut inc = 0;
        for i in 1..m {
            let tie = (r_floor[i] - r_floor[inc]).abs() <= FRONTIER_TIE_EPSILON;
            if r_floor[i] > r_floor[inc] + FRONTIER_TIE_EPSILON
                || (tie && r_lower[i] > r_lower[inc] + n as f64 * FRONTIER_TIE_EPSILON)
            {
                inc = i;
            }
        }
        let optimistic = r_opt.get(inc).copied().unwrap_or(DEFAULT_UPPER);
        if optimistic < root_bound.upper - EPSILON {
            if is_large
                && optimistic - root_bound.lower
                    > (config.tolerance * 0.5).max(FRONTIER_TIE_EPSILON)
            {
                return true;
            }
            if is_large {
                let target = root_bound.upper - config.tolerance.max(FRONTIER_TIE_EPSILON);
                let another = (0..m).any(|i| i != inc && r_opt[i] >= target);
                return if another {
                    scratch.proof_turn & 1 == 1
                } else {
                    false
                };
            }
            return false;
        }
        if scratch.proof_turn > 16 {
            let all = if is_large {
                true
            } else {
                (0..n).all(|j| group_has_outcomes(matrix, inc, j))
            };
            return if all {
                scratch.proof_turn & 3 != 0
            } else {
                true
            };
        }
        return true;
    }

    if at_lower && !at_upper {
        let mut inc = 0;
        for j in 1..n {
            let tie = (c_ceil[j] - c_ceil[inc]).abs() <= FRONTIER_TIE_EPSILON;
            if c_ceil[j] < c_ceil[inc] - FRONTIER_TIE_EPSILON
                || (tie && c_upper[j] < c_upper[inc] - m as f64 * FRONTIER_TIE_EPSILON)
            {
                inc = j;
            }
        }
        let optimistic = c_opt.get(inc).copied().unwrap_or(DEFAULT_LOWER);
        if optimistic > root_bound.lower + EPSILON {
            if is_large
                && root_bound.upper - optimistic
                    > (config.tolerance * 0.5).max(FRONTIER_TIE_EPSILON)
            {
                return false;
            }
            if is_large {
                let target = root_bound.lower + config.tolerance.max(FRONTIER_TIE_EPSILON);
                let another = (0..n).any(|j| j != inc && c_opt[j] <= target);
                return if another {
                    scratch.proof_turn & 1 == 1
                } else {
                    true
                };
            }
            return true;
        }
        if scratch.proof_turn > 16 {
            let all = if is_large {
                true
            } else {
                (0..m).all(|i| group_has_outcomes(matrix, i, inc))
            };
            return if all {
                scratch.proof_turn & 3 == 0
            } else {
                false
            };
        }
        return false;
    }

    if at_upper && at_lower {
        if is_large {
            if m >= 2 * n {
                return scratch.proof_turn & 3 != 0;
            }
            if n >= 2 * m {
                return scratch.proof_turn & 3 == 0;
            }
            return if m >= n {
                scratch.proof_turn & 1 == 0
            } else {
                scratch.proof_turn & 1 == 1
            };
        }
        let mut inc = 0;
        for i in 1..m {
            let tie = (r_floor[i] - r_floor[inc]).abs() <= FRONTIER_TIE_EPSILON;
            if r_floor[i] > r_floor[inc] + FRONTIER_TIE_EPSILON
                || (tie && r_lower[i] > r_lower[inc] + n as f64 * FRONTIER_TIE_EPSILON)
            {
                inc = i;
            }
        }
        let optimistic = r_opt.get(inc).copied().unwrap_or(DEFAULT_UPPER);
        if optimistic < root_bound.upper - EPSILON {
            return false;
        }
        if scratch.proof_turn > 16 {
            let all = (0..n).all(|j| group_has_outcomes(matrix, inc, j));
            return if all {
                scratch.proof_turn & 1 == 1
            } else {
                true
            };
        }
        return true;
    }
    let _ = (node_id, root_id);
    proof_turn_direction(scratch)
}

fn proof_turn_direction(scratch: &FrontierScratch) -> bool {
    scratch.proof_turn & 1 == 1
}

/// Recomputes row/column axis stats in place from the current cell bounds.
pub(crate) fn refresh_axis_stats(matrix: &mut NodeMatrix) {
    let (m, n) = (matrix.m, matrix.n);
    if m == 0 || n == 0 {
        return;
    }
    for j in 0..n {
        matrix.col_ceil[j] = f64::NEG_INFINITY;
        matrix.col_opt_ceil[j] = f64::NEG_INFINITY;
        matrix.col_upper_sum[j] = 0.0;
    }
    let mut best_row = f64::NEG_INFINITY;
    for i in 0..m {
        let mut rf = f64::INFINITY;
        let mut rof = f64::INFINITY;
        let mut rls = 0.0;
        for j in 0..n {
            let idx = matrix.idx(i, j);
            let lo = matrix.lower_matrix[idx];
            let hi = matrix.upper_matrix[idx];
            rf = rf.min(lo);
            rof = rof.min(hi);
            rls += lo;
            matrix.col_ceil[j] = matrix.col_ceil[j].max(hi);
            matrix.col_opt_ceil[j] = matrix.col_opt_ceil[j].max(lo);
            matrix.col_upper_sum[j] += hi;
        }
        matrix.row_floor[i] = rf;
        matrix.row_opt_floor[i] = rof;
        matrix.row_lower_sum[i] = rls;
        best_row = best_row.max(rf);
    }
    let mut best_col = f64::INFINITY;
    for j in 0..n {
        best_col = best_col.min(matrix.col_ceil[j]);
    }
    matrix.best_pure_row_floor = best_row;
    matrix.best_pure_col_ceil = best_col;
}
