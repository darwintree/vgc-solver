//! Joint (strategy-support) frontier selection.

use crate::solver::arena::{
    CellConcurrency, ChunkedArena, NodeMatrix, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON,
    FRONTIER_TIE_EPSILON,
};

use super::scan::{adjust_score, can_expand_cell, cell_bounds, is_unexpanded, tie_break};
use super::{Candidate, FrontierConfig, FrontierScratch};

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
    let m = matrix.m;
    let n = matrix.n;
    let is_large = m * n > 25;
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
    if flat_upper && !flat_lower {
        if let Some(ls) = &matrix.lower_solution {
            let mut min_opt_ev = f64::INFINITY;
            for j in 0..n {
                let mut ev = 0.0;
                for (i, &w) in ls.p1.iter().enumerate() {
                    if w > 1e-15 {
                        ev += w * cell_bounds(matrix, i, j).1;
                    }
                }
                if ev < min_opt_ev {
                    min_opt_ev = ev;
                }
            }
            let close_target = upper_val - config.scheduler_width.max(EPSILON);
            let tighten_floor =
                lower_val + (config.scheduler_width * 0.5).max(FRONTIER_TIE_EPSILON);
            use_lower_p1 = min_opt_ev >= upper_val - EPSILON
                || (is_large && (min_opt_ev >= close_target || min_opt_ev > tighten_floor));
        }
    }

    let mut use_upper_p2 = false;
    if flat_lower && !flat_upper {
        if let Some(us) = &matrix.upper_solution {
            let mut max_opt_ev = f64::NEG_INFINITY;
            for i in 0..m {
                let mut ev = 0.0;
                for (j, &w) in us.p2.iter().enumerate() {
                    if w > 1e-15 {
                        ev += cell_bounds(matrix, i, j).0 * w;
                    }
                }
                if ev > max_opt_ev {
                    max_opt_ev = ev;
                }
            }
            let close_target = lower_val + config.scheduler_width.max(EPSILON);
            let tighten_ceil = upper_val - (config.scheduler_width * 0.5).max(FRONTIER_TIE_EPSILON);
            use_upper_p2 = max_opt_ev <= lower_val + EPSILON
                || (is_large && (max_opt_ev <= close_target || max_opt_ev < tighten_ceil));
        }
    }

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
    if let Some(found) = choose_unexpanded(config, matrix, m * n > 25, conc, scratch) {
        return Some(found);
    }
    if let Some(found) = choose_support(arena, config, matrix, conc, scratch) {
        if found.score > EPSILON {
            return Some(found);
        }
    }
    widest_gap(arena, config, matrix, conc)
}

fn choose_support(
    arena: &ChunkedArena,
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    conc: Option<&CellConcurrency>,
    scratch: &mut FrontierScratch,
) -> Option<Candidate> {
    let m = matrix.m;
    let n = matrix.n;
    let (row_weights, col_weights) = node_strategies(config, matrix, scratch);
    let mut sup_r: Vec<usize> = Vec::new();
    let mut sup_c: Vec<usize> = Vec::new();
    if let Some(rs) = row_weights.filter(|s| s.len() == m) {
        for (i, &w) in rs.iter().enumerate() {
            if w > 1e-15 {
                sup_r.push(i);
            }
        }
    }
    if let Some(cs) = col_weights.filter(|s| s.len() == n) {
        for (j, &w) in cs.iter().enumerate() {
            if w > 1e-15 {
                sup_c.push(j);
            }
        }
    }
    if sup_r.is_empty() || sup_c.is_empty() {
        return None;
    }
    let mut best: Option<Candidate> = None;
    for &i in &sup_r {
        for &j in &sup_c {
            if !can_expand_cell(arena, matrix, i, j) {
                continue;
            }
            let (lo, hi) = cell_bounds(matrix, i, j);
            let gap = hi - lo;
            let rw = row_weights.map_or(0.0, |s| s[i]);
            let cw = col_weights.map_or(0.0, |s| s[j]);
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
            if better {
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
    let m = matrix.m;
    let n = matrix.n;
    let supported = choose_unexpanded_support(config, conc, matrix, scratch);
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
            if gap <= 1e-9 {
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
    scratch: &mut FrontierScratch,
) -> Option<Candidate> {
    let m = matrix.m;
    let n = matrix.n;
    let (row_weights, col_weights) = node_strategies(config, matrix, scratch);
    let (Some(rs), Some(cs)) = (row_weights, col_weights) else {
        return None;
    };
    let mut best: Option<Candidate> = None;
    for i in 0..m {
        if rs.get(i).copied().unwrap_or(0.0) <= 1e-15 {
            continue;
        }
        for j in 0..n {
            if cs.get(j).copied().unwrap_or(0.0) <= 1e-15 {
                continue;
            }
            if !is_unexpanded(matrix, i, j) {
                continue;
            }
            let (lo, hi) = cell_bounds(matrix, i, j);
            let gap = hi - lo;
            if gap <= 1e-9 {
                continue;
            }
            let score = adjust_score(config, conc, i, j, rs[i] * cs[j] * gap);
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
) -> Option<Candidate> {
    let mut best: Option<Candidate> = None;
    for i in 0..matrix.m {
        for j in 0..matrix.n {
            if !can_expand_cell(arena, matrix, i, j) {
                continue;
            }
            let (lo, hi) = cell_bounds(matrix, i, j);
            let gap = hi - lo;
            let score = adjust_score(config, conc, i, j, gap);
            let better = match best {
                None => true,
                Some(ref b) => {
                    score > b.score + EPSILON
                        || ((score - b.score).abs() <= EPSILON && prefers(matrix, config, i, j, *b))
                }
            };
            if better {
                best = Some(Candidate { i, j, score, gap });
            }
        }
    }
    best
}
