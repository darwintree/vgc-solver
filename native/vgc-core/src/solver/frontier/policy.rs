//! Root selection policy and proof-direction choice.

use crate::solver::arena::{
    BoundSnapshot, NodeMatrix, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, FRONTIER_TIE_EPSILON,
};

use super::{FocusGoal, FrontierConfig, FrontierScratch, SelectionPolicy};

impl FrontierConfig {
    /// Per-pass direction, independent of the residual at the current node.
    pub(super) fn lower_target(&self) -> Option<f64> {
        match self.focus_goal {
            Some(FocusGoal::LowerAtLeast(target)) => Some(target),
            _ => None,
        }
    }
}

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
            (config.scheduler_width * 0.5).max(1e-3)
        } else {
            1e-3
        }
    } else {
        1e-9
    };
    let upper_mixed_eps = if is_large {
        if flat_lower {
            (config.scheduler_width * 0.5).max(1e-3)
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
        .is_some_and(|g| g.outcomes.is_some())
}

/// Keep independent security probes on odd workers to hedge a bad rollout.
pub(super) fn ordering_prior<'a>(
    matrix: &'a NodeMatrix,
    config: &FrontierConfig,
) -> Option<&'a crate::solver::prior::Prior> {
    matrix
        .prior
        .as_deref()
        .filter(|_| config.worker_id.is_multiple_of(2))
}

/// Spend more probes on a one-sided certificate only after the bounds
/// certify its sign and the rollout places a majority on a single action.
/// A diffuse prior is a poor reason to stop exploring alternative lines.
pub(super) fn focus_side(matrix: &NodeMatrix, bound: BoundSnapshot) -> Option<bool> {
    let prior = matrix.prior.as_ref()?;
    if !prior.guide_axes || prior.value.abs() <= 0.65 {
        return None;
    }
    let lower = prior.value > 0.;
    let weights = if lower && bound.lower > EPSILON && bound.upper >= DEFAULT_UPPER - EPSILON {
        &prior.row
    } else if !lower && bound.upper < -EPSILON && bound.lower <= DEFAULT_LOWER + EPSILON {
        &prior.col
    } else {
        return None;
    };
    weights.iter().any(|&w| w > 0.5).then_some(lower)
}

/// Chooses the proof direction for the first expanded node of a traversal.
pub(crate) fn choose_direction(
    config: &FrontierConfig,
    matrix: &NodeMatrix,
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

    if let Some(lower) = focus_side(matrix, root_bound) {
        return lower ^ (scratch.proof_turn & 15 == 0);
    }
    if is_large && root_bound.width() > 1.5 {
        if let Some(prior) = ordering_prior(matrix, config) {
            if prior.guide_axes && prior.value.abs() > 0.2 {
                return (prior.value > 0.) ^ (scratch.proof_turn & 3 == 0);
            }
        }
    }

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
        let close_target = root_bound.upper - config.scheduler_width.max(FRONTIER_TIE_EPSILON);
        if is_large && root_bound.width() <= 0.25 && optimistic >= close_target {
            return scratch.proof_turn & 15 != 0;
        }
        if optimistic < root_bound.upper - EPSILON {
            if is_large
                && optimistic - root_bound.lower
                    > (config.scheduler_width * 0.5).max(FRONTIER_TIE_EPSILON)
            {
                return if scratch.proof_turn > 16 {
                    scratch.proof_turn & 3 != 0
                } else {
                    true
                };
            }
            if is_large {
                let target = root_bound.upper - config.scheduler_width.max(FRONTIER_TIE_EPSILON);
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
        let close_target = root_bound.lower + config.scheduler_width.max(FRONTIER_TIE_EPSILON);
        if is_large && root_bound.width() <= 0.25 && optimistic <= close_target {
            return scratch.proof_turn & 15 == 0;
        }
        if optimistic > root_bound.lower + EPSILON {
            if is_large
                && root_bound.upper - optimistic
                    > (config.scheduler_width * 0.5).max(FRONTIER_TIE_EPSILON)
            {
                return if scratch.proof_turn > 16 {
                    scratch.proof_turn & 3 == 0
                } else {
                    false
                };
            }
            if is_large {
                let target = root_bound.lower + config.scheduler_width.max(FRONTIER_TIE_EPSILON);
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
    if is_large && root_bound.width() > 1.0 && !at_upper && !at_lower {
        let lower_mixed = matrix
            .lower_solution
            .as_ref()
            .is_some_and(|s| s.value > matrix.best_pure_row_floor + 1e-3);
        let upper_mixed = matrix
            .upper_solution
            .as_ref()
            .is_some_and(|s| s.value < matrix.best_pure_col_ceil - 1e-3);
        if lower_mixed != upper_mixed {
            let pure_is_lower = upper_mixed;
            return pure_is_lower ^ (scratch.proof_turn & 3 == 0);
        }
    }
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
    // Count only absent coordinates first. Even a populated coordinate
    // can still pin either endpoint, including a fully unknown publication.
    matrix.row_blockers.fill(n);
    matrix.col_blockers.fill(m);
    for &(i, j, _) in &matrix.populated_coords {
        matrix.row_blockers[i as usize] -= 1;
        matrix.col_blockers[j as usize] -= 1;
    }
    for (floor, &missing) in matrix.row_floor.iter_mut().zip(&matrix.row_blockers) {
        *floor = if missing > 0 {
            DEFAULT_LOWER
        } else {
            DEFAULT_UPPER
        };
    }
    for (ceil, &missing) in matrix.col_ceil.iter_mut().zip(&matrix.col_blockers) {
        *ceil = if missing > 0 {
            DEFAULT_UPPER
        } else {
            DEFAULT_LOWER
        };
    }
    matrix.row_opt_floor.fill(DEFAULT_UPPER);
    matrix.col_opt_ceil.fill(DEFAULT_LOWER);
    matrix.row_lower_sum.fill(-(n as f64));
    matrix.col_upper_sum.fill(m as f64);
    matrix
        .cells
        .for_each_synced(&matrix.populated_coords, n, |i, j, [lo, hi]| {
            matrix.row_floor[i] = matrix.row_floor[i].min(lo);
            matrix.row_opt_floor[i] = matrix.row_opt_floor[i].min(hi);
            matrix.col_ceil[j] = matrix.col_ceil[j].max(hi);
            matrix.col_opt_ceil[j] = matrix.col_opt_ceil[j].max(lo);
            matrix.row_lower_sum[i] += lo - DEFAULT_LOWER;
            matrix.col_upper_sum[j] += hi - DEFAULT_UPPER;
            matrix.row_blockers[i] += usize::from(lo <= DEFAULT_LOWER + FRONTIER_TIE_EPSILON);
            matrix.col_blockers[j] += usize::from(hi >= DEFAULT_UPPER - FRONTIER_TIE_EPSILON);
        });
    matrix.best_pure_row_floor = matrix
        .row_floor
        .iter()
        .copied()
        .fold(DEFAULT_LOWER, f64::max);
    matrix.best_pure_col_ceil = matrix
        .col_ceil
        .iter()
        .copied()
        .fold(DEFAULT_UPPER, f64::min);
}

/// Adapt only this large child. Small descendants inherit the root direction.
pub(crate) fn local_direction(
    matrix: &NodeMatrix,
    bound: BoundSnapshot,
    inherited: bool,
    turn: u32,
) -> bool {
    match (
        bound.lower <= DEFAULT_LOWER + EPSILON,
        bound.upper >= DEFAULT_UPPER - EPSILON,
    ) {
        (true, true) if matrix.m >= 2 * matrix.n => turn & 3 != 0,
        (true, true) if matrix.n >= 2 * matrix.m => turn & 3 == 0,
        (true, true) => inherited ^ (turn & 1 != 0),
        (true, false) if turn & 3 != 0 => false,
        (false, true) if turn & 3 != 0 => true,
        _ => inherited,
    }
}
