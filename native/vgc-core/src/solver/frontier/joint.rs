//! Joint (strategy-support) frontier selection.

use rustc_hash::FxHashSet;

use crate::solver::arena::{
    CellConcurrency, ChunkedArena, NodeId, NodeMatrix, SparseSupport, DEFAULT_LOWER, DEFAULT_UPPER,
    EPSILON, FRONTIER_TIE_EPSILON,
};
use crate::solver::matrix::MatrixSolution;

use super::scan::{adjust_score, can_expand_cell, cell_bounds, is_unexpanded, tie_break};
use super::{Candidate, FrontierConfig, FrontierScratch};

// Keep the positive entries in axis order. Only the scheduling heuristic
// uses this cutoff; the LP certificate still sees every positive weight.
type Support = smallvec::SmallVec<[(usize, f64); 4]>;

enum SupportRef<'a> {
    Borrowed(&'a [(usize, f64)]),
    Owned(Support),
}

impl SupportRef<'_> {
    #[inline]
    fn as_slice(&self) -> &[(usize, f64)] {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(v) => v.as_slice(),
        }
    }
}

fn support(weights: &[f64]) -> Support {
    weights
        .iter()
        .copied()
        .enumerate()
        .filter(|&(_, w)| w > 1e-15)
        .collect()
}

fn cached_or_scan<'a>(
    sol: Option<&'a MatrixSolution>,
    cached: Option<&'a SparseSupport>,
    is_p1: bool,
    limit: usize,
) -> SupportRef<'a> {
    if let Some(sup) = cached {
        return SupportRef::Borrowed(if is_p1 { &sup.p1 } else { &sup.p2 });
    }
    match sol {
        Some(s) => {
            let weights = if is_p1 { &s.p1 } else { &s.p2 };
            SupportRef::Owned(support(&weights[..weights.len().min(limit)]))
        }
        None => SupportRef::Borrowed(&[]),
    }
}

fn prefers(
    matrix: &NodeMatrix,
    config: &FrontierConfig,
    i: usize,
    j: usize,
    prev: Candidate,
) -> bool {
    if let Some(p) = &matrix.prior {
        let delta = p.joint(i, j) - p.joint(prev.i, prev.j);
        if delta.abs() > EPSILON {
            return delta > 0.;
        }
    }
    tie_break(config, i, j) > tie_break(config, prev.i, prev.j)
}

fn strategy_sides(config: &FrontierConfig, matrix: &NodeMatrix) -> (bool, bool) {
    let m = matrix.m;
    let n = matrix.n;
    let is_large = m * n > 25;
    let clean = matrix.flat_synced && matrix.dirty_groups.is_empty() && !matrix.full_refresh_needed;
    let upper_val = matrix
        .upper_solution
        .as_ref()
        .map_or(DEFAULT_UPPER, |s| s.value);
    let lower_val = matrix
        .lower_solution
        .as_ref()
        .map_or(DEFAULT_LOWER, |s| s.value);
    let flat_upper = upper_val >= DEFAULT_UPPER - EPSILON;
    let flat_lower = lower_val <= DEFAULT_LOWER + EPSILON;

    let mut use_lower_p1 = false;
    if flat_upper && !flat_lower && matrix.lower_solution.is_some() {
        let active_ref = cached_or_scan(
            matrix.lower_solution.as_ref(),
            matrix.lower_support.as_ref(),
            true,
            m,
        );
        let active = active_ref.as_slice();
        let min_opt_ev = if clean && active.len() == 1 && active[0].1 > 1e-15 {
            active[0].1 * matrix.row_opt_floor[active[0].0]
        } else {
            let mut min_ev = f64::INFINITY;
            for j in 0..n {
                let mut ev = 0.0;
                for &(i, w) in active {
                    if w > 1e-15 {
                        let hi = if clean {
                            matrix.upper_matrix[i * n + j]
                        } else {
                            cell_bounds(matrix, i, j).1
                        };
                        ev += w * hi;
                    }
                }
                if ev < min_ev {
                    min_ev = ev;
                }
            }
            min_ev
        };
        let close_target = upper_val - config.scheduler_width.max(EPSILON);
        let tighten_floor = lower_val + (config.scheduler_width * 0.5).max(FRONTIER_TIE_EPSILON);
        use_lower_p1 = min_opt_ev >= upper_val - EPSILON
            || (is_large && (min_opt_ev >= close_target || min_opt_ev > tighten_floor));
    }

    let mut use_upper_p2 = false;
    if flat_lower && !flat_upper && matrix.upper_solution.is_some() {
        let active_ref = cached_or_scan(
            matrix.upper_solution.as_ref(),
            matrix.upper_support.as_ref(),
            false,
            n,
        );
        let active = active_ref.as_slice();
        let max_opt_ev = if clean && active.len() == 1 && active[0].1 > 1e-15 {
            active[0].1 * matrix.col_opt_ceil[active[0].0]
        } else {
            let mut max_ev = f64::NEG_INFINITY;
            for i in 0..m {
                let mut ev = 0.0;
                let row_off = i * n;
                for &(j, w) in active {
                    if w > 1e-15 {
                        let lo = if clean {
                            matrix.lower_matrix[row_off + j]
                        } else {
                            cell_bounds(matrix, i, j).0
                        };
                        ev += lo * w;
                    }
                }
                if ev > max_ev {
                    max_ev = ev;
                }
            }
            max_ev
        };
        let close_target = lower_val + config.scheduler_width.max(EPSILON);
        let tighten_ceil = upper_val - (config.scheduler_width * 0.5).max(FRONTIER_TIE_EPSILON);
        use_upper_p2 = max_opt_ev <= lower_val + EPSILON
            || (is_large && (max_opt_ev <= close_target || max_opt_ev < tighten_ceil));
    }
    (use_lower_p1, use_upper_p2)
}

/// Per-node joint strategies matching `src/bounded/frontier-selector.ts` lines 242-295:
/// normally `row = upper_solution.p1` (optimistic P1) and `col = lower_solution.p2`
/// (pessimistic P2), switching to `lower_solution.p1` / `upper_solution.p2` under
/// flat-bound dual-optimality witnesses. Falls back to scratch overrides in unit tests.
pub(crate) fn node_strategies<'a>(
    config: &FrontierConfig,
    matrix: &'a NodeMatrix,
    scratch: &'a FrontierScratch,
) -> (Option<&'a [f64]>, Option<&'a [f64]>) {
    if matrix.lower_solution.is_none() && matrix.upper_solution.is_none() {
        return (
            scratch.row_strategy.as_deref(),
            scratch.col_strategy.as_deref(),
        );
    }
    let (use_lower_p1, use_upper_p2) = strategy_sides(config, matrix);
    let row = if use_lower_p1 {
        matrix.lower_solution.as_ref().map(|s| s.p1.as_slice())
    } else {
        matrix.upper_solution.as_ref().map(|s| s.p1.as_slice())
    };
    let col = if use_upper_p2 {
        matrix.upper_solution.as_ref().map(|s| s.p2.as_slice())
    } else {
        matrix.lower_solution.as_ref().map(|s| s.p2.as_slice())
    };
    (row, col)
}

/// Joint selection over positive strategy support, then widest-gap fallback.
pub(crate) fn choose(
    arena: &ChunkedArena,
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    conc: Option<&CellConcurrency>,
    scratch: &mut FrontierScratch,
) -> Option<Candidate> {
    let m = matrix.m;
    let n = matrix.n;
    if m == 0 || n == 0 {
        return None;
    }
    // One strategy selection per locked visit, even when all supported
    // cells are populated and the next action must descend.
    let active = active_pairs(config, matrix, scratch);
    let active_slices = [active[0].as_slice(), active[1].as_slice()];
    if let Some(found) = unexpanded(config, matrix, m * n > 25, conc, &active_slices) {
        return Some(found);
    }
    let path = &scratch.child_scratch.path;
    if let Some(found) = choose_support(arena, config, matrix, conc, &active_slices, path) {
        if found.score > EPSILON {
            return Some(found);
        }
    }
    widest_gap(arena, config, matrix, conc, path)
}

fn active_pairs<'a>(
    config: &FrontierConfig,
    matrix: &'a NodeMatrix,
    scratch: &'a FrontierScratch,
) -> [SupportRef<'a>; 2] {
    if matrix.lower_solution.is_none() && matrix.upper_solution.is_none() {
        return [
            scratch
                .row_strategy
                .as_deref()
                .map(|w| SupportRef::Owned(support(&w[..w.len().min(matrix.m)])))
                .unwrap_or(SupportRef::Borrowed(&[])),
            scratch
                .col_strategy
                .as_deref()
                .map(|w| SupportRef::Owned(support(&w[..w.len().min(matrix.n)])))
                .unwrap_or(SupportRef::Borrowed(&[])),
        ];
    }
    let (use_lower_p1, use_upper_p2) = strategy_sides(config, matrix);
    let row = if use_lower_p1 {
        cached_or_scan(
            matrix.lower_solution.as_ref(),
            matrix.lower_support.as_ref(),
            true,
            matrix.m,
        )
    } else {
        cached_or_scan(
            matrix.upper_solution.as_ref(),
            matrix.upper_support.as_ref(),
            true,
            matrix.m,
        )
    };
    let col = if use_upper_p2 {
        cached_or_scan(
            matrix.upper_solution.as_ref(),
            matrix.upper_support.as_ref(),
            false,
            matrix.n,
        )
    } else {
        cached_or_scan(
            matrix.lower_solution.as_ref(),
            matrix.lower_support.as_ref(),
            false,
            matrix.n,
        )
    };
    [row, col]
}

fn choose_support(
    arena: &ChunkedArena,
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    conc: Option<&CellConcurrency>,
    &[rows, cols]: &[&[(usize, f64)]; 2],
    path: &FxHashSet<NodeId>,
) -> Option<Candidate> {
    let mut best: Option<Candidate> = None;
    for &(i, rw) in rows {
        if rw <= 1e-15 {
            continue;
        }
        for &(j, cw) in cols {
            if cw <= 1e-15 {
                continue;
            }
            let (lo, hi) = cell_bounds(matrix, i, j);
            let gap = hi - lo;
            if gap <= config.min_gap {
                continue;
            }
            let score = adjust_score(config, conc, i, j, rw * cw * gap);
            let better = match best {
                None => true,
                Some(ref b) => {
                    score > b.score + EPSILON
                        || ((score - b.score).abs() <= EPSILON
                            && (gap > b.gap + EPSILON
                                || ((gap - b.gap).abs() <= EPSILON
                                    && prefers(matrix, config, i, j, *b))))
                }
            };
            if better && can_expand_cell(arena, matrix, i, j, path, config.min_gap) {
                best = Some(Candidate { i, j, score, gap });
            }
        }
    }
    best
}

/// Unexpanded cells on the equilibrium support, else the widest unexpanded gap.
pub(crate) fn choose_unexpanded(
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    require_support: bool,
    conc: Option<&CellConcurrency>,
    scratch: &mut FrontierScratch,
) -> Option<Candidate> {
    let active = active_pairs(config, matrix, scratch);
    let active_slices = [active[0].as_slice(), active[1].as_slice()];
    unexpanded(config, matrix, require_support, conc, &active_slices)
}

fn unexpanded(
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    require_support: bool,
    conc: Option<&CellConcurrency>,
    active: &[&[(usize, f64)]; 2],
) -> Option<Candidate> {
    let m = matrix.m;
    let n = matrix.n;
    let supported = choose_unexpanded_support(config, conc, matrix, active);
    if require_support || supported.is_some_and(|c| c.score > EPSILON) {
        return supported;
    }
    let mut best: Option<Candidate> = None;
    for i in 0..m {
        for j in 0..n {
            if !is_unexpanded(matrix, i, j) {
                continue;
            }
            let (lo, hi) = cell_bounds(matrix, i, j);
            let gap = hi - lo;
            if gap <= config.min_gap {
                continue;
            }
            let score = adjust_score(config, conc, i, j, gap);
            if best.is_none_or(|b| {
                if (score - b.score).abs() <= FRONTIER_TIE_EPSILON {
                    prefers(matrix, config, i, j, b)
                } else {
                    score > b.score
                }
            }) {
                best = Some(Candidate { i, j, score, gap });
            }
        }
    }
    best
}

fn choose_unexpanded_support(
    config: &FrontierConfig,
    conc: Option<&CellConcurrency>,
    matrix: &NodeMatrix,
    &[rows, cols]: &[&[(usize, f64)]; 2],
) -> Option<Candidate> {
    let mut best: Option<Candidate> = None;
    for &(i, rw) in rows {
        if rw <= 1e-15 {
            continue;
        }
        for &(j, cw) in cols {
            if cw <= 1e-15 {
                continue;
            }
            if !is_unexpanded(matrix, i, j) {
                continue;
            }
            let (lo, hi) = cell_bounds(matrix, i, j);
            let gap = hi - lo;
            if gap <= config.min_gap {
                continue;
            }
            let score = adjust_score(config, conc, i, j, rw * cw * gap);
            if best.is_none_or(|b| {
                if (score - b.score).abs() <= FRONTIER_TIE_EPSILON {
                    prefers(matrix, config, i, j, b)
                } else {
                    score > b.score
                }
            }) {
                best = Some(Candidate { i, j, score, gap });
            }
        }
    }
    best
}

/// Best-first fallback on raw cell gap, used when support scores vanish.
pub(crate) fn widest_gap(
    arena: &ChunkedArena,
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    conc: Option<&CellConcurrency>,
    path: &FxHashSet<NodeId>,
) -> Option<Candidate> {
    let mut best: Option<Candidate> = None;
    for i in 0..matrix.m {
        for j in 0..matrix.n {
            let (lo, hi) = cell_bounds(matrix, i, j);
            let gap = hi - lo;
            if gap <= config.min_gap {
                continue;
            }
            let score = adjust_score(config, conc, i, j, gap);
            let better = match best {
                None => true,
                Some(ref b) => {
                    score > b.score + EPSILON
                        || ((score - b.score).abs() <= EPSILON && prefers(matrix, config, i, j, *b))
                }
            };
            if better && can_expand_cell(arena, matrix, i, j, path, config.min_gap) {
                best = Some(Candidate { i, j, score, gap });
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solver::arena::BoundedOutcome;
    use crate::state::PersistentState;

    #[test]
    fn sparse_support_preserves_coordinates_and_reuses_populated_cells() {
        let arena = ChunkedArena::new();
        let mut matrix = NodeMatrix::new(8, 8);
        let mut scratch = FrontierScratch::new();
        let mut rows = vec![0.; 8];
        let mut cols = vec![0.; 8];
        rows[2] = 0.75;
        rows[7] = 0.25;
        cols[5] = 1.;
        scratch.set_strategies(rows, cols);
        for i in [2, 7] {
            let gid = matrix.get_or_create_group(i, 5).0;
            matrix.group_mut(gid).outcomes = Some(vec![BoundedOutcome::concrete_lazy(
                1.,
                PersistentState::default(),
                0,
            )]);
        }
        let c = choose(
            &arena,
            &FrontierConfig::default(),
            &matrix,
            None,
            &mut scratch,
        )
        .unwrap();
        assert_eq!((c.i, c.j, c.score), (2, 5, 1.5));
    }
}
