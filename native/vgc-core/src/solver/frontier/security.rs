//! Security frontier. Reflect upper proofs into the lower-proof ordering by
//! swapping players and negating endpoints. Ranking never changes the matrix.

use crate::solver::arena::{
    BoundSnapshot, CellConcurrency, ChunkedArena, NodeMatrix, DEFAULT_LOWER, DEFAULT_UPPER,
    EPSILON, FRONTIER_TIE_EPSILON as TIE,
};

use super::joint;
use super::scan::{
    adjust_score, can_expand_cell, cell_bounds, is_unexpanded, tie_break, tie_prefers,
};
use super::{Candidate, FrontierConfig, FrontierScratch, SelectionPolicy};

/// A mixed solution on a partially revealed matrix can concentrate every
/// worker on one reply. While just one endpoint is flat, the pilot and even
/// workers keep probing pure certificates. Odd workers retain auto selection.
pub(super) fn probe_pure(config: &FrontierConfig, bound: BoundSnapshot, large: bool) -> bool {
    large
        && config.selection_policy == SelectionPolicy::Auto
        && config.worker_id.is_multiple_of(2)
        && ((bound.lower <= DEFAULT_LOWER + EPSILON) != (bound.upper >= DEFAULT_UPPER - EPSILON))
}

struct Axis<'a> {
    matrix: &'a NodeMatrix,
    lower: bool,
    prior: Option<&'a crate::solver::prior::Prior>,
    large: bool,
    responses: usize,
    floor: &'a [f64],
    optimistic: &'a [f64],
    sum: &'a [f64],
    blockers: &'a [usize],
    opaque: &'a [i32],
    stalls: &'a [i32],
    incumbent: f64,
    target: f64,
}

impl<'a> Axis<'a> {
    fn new(
        matrix: &'a NodeMatrix,
        bound: BoundSnapshot,
        lower: bool,
        prior: Option<&'a crate::solver::prior::Prior>,
    ) -> Self {
        let large = matrix.m * matrix.n > 25;
        if lower {
            Self {
                matrix,
                lower,
                prior,
                large,
                responses: matrix.n,
                floor: &matrix.row_floor,
                optimistic: &matrix.row_opt_floor,
                sum: &matrix.row_lower_sum,
                blockers: &matrix.row_blockers,
                opaque: &matrix.row_opaque_probes,
                stalls: &matrix.row_stall_probes,
                incumbent: bound.lower,
                target: bound.upper,
            }
        } else {
            Self {
                matrix,
                lower,
                prior,
                large,
                responses: matrix.m,
                floor: &matrix.col_ceil,
                optimistic: &matrix.col_opt_ceil,
                sum: &matrix.col_upper_sum,
                blockers: &matrix.col_blockers,
                opaque: &matrix.col_opaque_probes,
                stalls: &matrix.col_stall_probes,
                incumbent: -bound.upper,
                target: -bound.lower,
            }
        }
    }

    fn signed(&self, x: f64) -> f64 {
        if self.lower {
            x
        } else {
            -x
        }
    }
    fn coords(&self, a: usize, b: usize) -> (usize, usize) {
        if self.lower {
            (a, b)
        } else {
            (b, a)
        }
    }

    fn ranks_above(&self, a: usize, b: usize) -> bool {
        let floor = self.signed(self.floor[a] - self.floor[b]);
        let mean = self.signed(self.sum[a] - self.sum[b]) / self.responses as f64;
        if floor.abs() <= TIE && mean.abs() <= TIE {
            if let Some(p) = self.prior.filter(|p| p.guide_axes) {
                let weights = if self.lower { &p.row } else { &p.col };
                if (weights[a] - weights[b]).abs() > 0.03 {
                    return weights[a] > weights[b];
                }
            }
        }
        floor > TIE
            || (floor.abs() <= TIE
                && (mean > TIE
                    || (self.large
                        && mean.abs() <= TIE
                        && self.signed(self.optimistic[a] - self.optimistic[b]) > TIE)))
    }

    fn select(&self, width: f64, root_turn: Option<u32>) -> usize {
        let mut best = None;
        let mut best_rank = (false, 0, 0);
        let stuck = self.large && self.incumbent <= DEFAULT_LOWER + TIE;
        // On a nearly flat root the optimum may be far from either extreme.
        // Give an unfinished line more time to clear its last blockers when
        // the rollout strongly favors this proof. Other workers still rotate.
        let focus = stuck
            && self.target - self.incumbent > 1.5
            && self
                .prior
                .is_some_and(|p| p.guide_axes && self.signed(p.value) > 0.65);
        for a in 0..self.floor.len() {
            let opt = self.signed(self.optimistic[a]);
            if opt <= self.incumbent + TIE {
                continue;
            }
            let proven = self.signed(self.floor[a]) > DEFAULT_LOWER + EPSILON;

            let close = self.large
                && ((focus && opt > self.incumbent + 0.4)
                    || opt >= self.target - width.max(TIE)
                    || (proven && opt > self.incumbent + (width * 0.5).max(TIE)));
            let mut round = 0;
            if self.large {
                if !proven && self.signed(self.sum[a]) <= -(self.responses as f64) + EPSILON {
                    round += self.opaque[a] >> 5;
                }
                let probes_per_reply = if focus {
                    32
                } else if proven {
                    8
                } else {
                    2
                };
                let step = (self.responses * probes_per_reply).max(64);
                round += self.stalls[a] / step as i32;
            }
            // L5.3: among promising actions in this exploration round, finish
            // the one with fewest responses still pinning the certificate.
            let blockers = if stuck { self.blockers[a] } else { 0 };
            let rank = (close, -round, usize::MAX - blockers);
            if best
                .is_none_or(|b| rank > best_rank || (rank == best_rank && self.ranks_above(a, b)))
            {
                best = Some(a);
                best_rank = rank;
            }
        }
        let chosen = best.unwrap_or_else(|| {
            (1..self.floor.len()).fold(0, |b, a| if self.ranks_above(a, b) { a } else { b })
        });
        if root_turn.is_some_and(|turn| turn > 16 && turn & 3 == if self.lower { 3 } else { 2 }) {
            return self.alternative(chosen, width).unwrap_or(chosen);
        }
        chosen
    }

    fn alternative(&self, chosen: usize, width: f64) -> Option<usize> {
        let mut best = None;
        for a in 0..self.floor.len() {
            let opt = self.signed(self.optimistic[a]);
            if a == chosen
                || opt <= self.incumbent + width
                || opt < self.signed(self.optimistic[chosen]) - EPSILON
                || opt <= self.signed(self.floor[a]) + TIE
            {
                continue;
            }
            let beating = (0..self.responses)
                .filter(|&b| {
                    let (i, j) = self.coords(a, b);
                    let (lo, hi) = cell_bounds(self.matrix, i, j);
                    (if self.lower { lo } else { -hi }) > self.incumbent + TIE
                })
                .count();
            if beating >= self.responses.div_ceil(2)
                && best.is_none_or(|prev| {
                    self.signed(self.sum[a] - self.sum[prev]) > self.responses as f64 * TIE
                })
            {
                best = Some(a);
            }
        }
        best
    }

    fn response(
        &self,
        arena: &ChunkedArena,
        config: &FrontierConfig,
        conc: Option<&CellConcurrency>,
        axis: usize,
    ) -> Option<Candidate> {
        let matrix = self.matrix;
        let eps = if self.large { 1e-7 } else { TIE };
        let mut best: Option<Candidate> = None;
        let mut best_endpoint = f64::INFINITY;
        let mut best_round = u32::MAX;
        let mut best_danger = f64::NEG_INFINITY;
        for b in 0..self.responses {
            let (i, j) = self.coords(axis, b);
            if !can_expand_cell(arena, matrix, i, j) {
                continue;
            }
            let (lo, hi) = cell_bounds(matrix, i, j);
            let gap = hi - lo;
            let endpoint = if self.lower { lo } else { -hi };
            let round = if self.large
                && lo <= DEFAULT_LOWER + EPSILON
                && hi >= DEFAULT_UPPER - EPSILON
                && !is_unexpanded(matrix, i, j)
            {
                matrix
                    .group_id(i, j)
                    .map_or(0, |gid| matrix.group(gid).probes >> 4)
            } else {
                0
            };
            let danger = if self.lower {
                -matrix.col_upper_sum[j] / matrix.m as f64
            } else {
                matrix.row_lower_sum[i] / matrix.n as f64
            };
            let score = adjust_score(config, conc, i, j, gap);
            let better = best.is_none_or(|prev| {
                if (endpoint - best_endpoint).abs() > eps {
                    return endpoint < best_endpoint;
                }
                if round != best_round {
                    return round < best_round;
                }
                // Diversifying workers rank equally urgent responses by
                // adjusted score. The pilot keeps the TS gap ordering.
                if config.virtual_loss && (score - prev.score).abs() > TIE {
                    return score > prev.score;
                }
                if (gap - prev.gap).abs() > EPSILON {
                    return if self.large {
                        gap < prev.gap
                    } else {
                        gap > prev.gap
                    };
                }
                if let Some(p) = self.prior {
                    if is_unexpanded(matrix, i, j) && is_unexpanded(matrix, prev.i, prev.j) {
                        let urgency = |i, j| {
                            let estimate = self.signed(p.cells[matrix.idx(i, j)] as f64);
                            if estimate < self.signed(p.value) - 0.1 {
                                2. - estimate
                            } else {
                                estimate
                            }
                        };
                        let delta = urgency(i, j) - urgency(prev.i, prev.j);
                        if delta.abs() > 0.03 {
                            return delta > 0.;
                        }
                    }
                }
                if (score - prev.score).abs() <= TIE && (danger - best_danger).abs() > TIE {
                    return danger > best_danger;
                }
                tie_prefers(
                    (score, tie_break(config, i, j)),
                    (prev.score, tie_break(config, prev.i, prev.j)),
                )
            });
            if better {
                best = Some(Candidate { i, j, score, gap });
                best_endpoint = endpoint;
                best_round = round;
                best_danger = danger;
            }
        }
        best
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn choose(
    arena: &ChunkedArena,
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    conc: Option<&CellConcurrency>,
    step_lower: bool,
    scratch: &mut FrontierScratch,
    bound: BoundSnapshot,
    at_root: bool,
) -> Option<Candidate> {
    let axis = Axis::new(
        matrix,
        bound,
        step_lower,
        super::policy::ordering_prior(matrix, config),
    );
    let flat_other = if step_lower {
        matrix
            .upper_solution
            .as_ref()
            .is_some_and(|s| s.value >= DEFAULT_UPPER - EPSILON)
    } else {
        matrix
            .lower_solution
            .as_ref()
            .is_some_and(|s| s.value <= DEFAULT_LOWER + EPSILON)
    };
    let eps = if !axis.large {
        TIE
    } else if flat_other {
        (config.scheduler_width * 0.5).max(1e-3)
    } else {
        1e-3
    };
    let mixed = if step_lower {
        matrix
            .lower_solution
            .as_ref()
            .is_some_and(|s| s.value > matrix.best_pure_row_floor + eps)
    } else {
        matrix
            .upper_solution
            .as_ref()
            .is_some_and(|s| s.value < matrix.best_pure_col_ceil - eps)
    };
    if mixed && !probe_pure(config, bound, axis.large) {
        return joint::choose_unexpanded(config, matrix, false, conc, scratch);
    }
    let a = axis.select(
        config.scheduler_width,
        at_root.then_some(scratch.proof_turn),
    );
    let opt = axis.signed(axis.optimistic[a]);
    let chosen = if opt > axis.signed(axis.floor[a]) + TIE {
        axis.response(arena, config, conc, a)
    } else {
        None
    };
    if !axis.large
        && opt < DEFAULT_UPPER - EPSILON
        && chosen.is_none_or(|c| !is_unexpanded(matrix, c.i, c.j))
    {
        return joint::choose_unexpanded(config, matrix, false, conc, scratch).or(chosen);
    }
    chosen
}

pub(crate) fn note_probe(matrix: &mut NodeMatrix, i: usize, j: usize) {
    let Some(gid) = matrix.group_id(i, j) else {
        return;
    };
    let group = matrix.group_mut(gid);
    let Some(coord) = group
        .coords
        .iter_mut()
        .find(|c| (c.i as usize, c.j as usize) == (i, j))
    else {
        return;
    };
    coord.probes = coord.probes.saturating_add(1);
    group.probes = group.probes.saturating_add(1);
    matrix.row_opaque_probes[i] = matrix.row_opaque_probes[i].saturating_add(1);
    matrix.col_opaque_probes[j] = matrix.col_opaque_probes[j].saturating_add(1);
}

pub(crate) fn note_stall(matrix: &mut NodeMatrix, i: usize, j: usize, step_lower: bool) {
    if step_lower {
        matrix.row_stall_probes[i] = matrix.row_stall_probes[i].saturating_add(1);
    } else {
        matrix.col_stall_probes[j] = matrix.col_stall_probes[j].saturating_add(1);
    }
}
