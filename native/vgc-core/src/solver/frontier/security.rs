//! Security frontier. Reflect upper proofs into the lower-proof ordering by
//! swapping players and negating endpoints. Ranking never changes the matrix.

use std::sync::atomic::{AtomicI32, Ordering};

use rustc_hash::FxHashSet;

use crate::solver::arena::{
    BoundSnapshot, CellConcurrency, ChunkedArena, NodeId, NodeMatrix, CELL_EXPANDING,
    DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, FRONTIER_TIE_EPSILON as TIE,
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
    opaque: &'a [AtomicI32],
    stalls: &'a [AtomicI32],
    incumbent: f64,
    target: f64,
    focused: bool,
}

impl<'a> Axis<'a> {
    fn new(
        matrix: &'a NodeMatrix,
        bound: BoundSnapshot,
        lower: bool,
        prior: Option<&'a crate::solver::prior::Prior>,
    ) -> Self {
        let large = matrix.m * matrix.n > 25;
        let focused = super::policy::focus_side(matrix, bound) == Some(lower);
        if lower {
            Self {
                focused,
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
                focused,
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
                    || (mean.abs() <= TIE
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
                    round += self.opaque[a].load(Ordering::Relaxed) >> 5;
                }
                let probes_per_reply = if focus {
                    32
                } else if proven {
                    8
                } else {
                    2
                };
                let step = (self.responses * probes_per_reply).max(64);
                round += self.stalls[a].load(Ordering::Relaxed) / step as i32;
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
        if !self.focused
            && root_turn.is_some_and(|turn| turn > 16 && turn & 3 == if self.lower { 3 } else { 2 })
        {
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
            // A default endpoint cannot beat any incumbent. Reject sparse
            // lines in O(1) before reading cell groups under the root lock.
            if self.blockers[a] > self.responses / 2
                || best.is_some_and(|prev| {
                    self.signed(self.sum[a] - self.sum[prev]) <= self.responses as f64 * TIE
                })
            {
                continue;
            }
            let required = self.responses.div_ceil(2);
            if self.incumbent == DEFAULT_LOWER
                || (0..self.responses)
                    .filter(|&b| {
                        let (i, j) = self.coords(a, b);
                        let (lo, hi) = cell_bounds(self.matrix, i, j);
                        (if self.lower { lo } else { -hi }) > self.incumbent + TIE
                    })
                    .nth(required - 1)
                    .is_some()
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
        path: &FxHashSet<NodeId>,
    ) -> Option<Candidate> {
        let matrix = self.matrix;
        let eps = if self.large { 1e-7 } else { TIE };
        let mut best: Option<Candidate> = None;
        let mut best_endpoint = f64::INFINITY;
        let mut best_round = u32::MAX;
        let mut best_eff_gap = f64::INFINITY;
        let mut best_danger = f64::NEG_INFINITY;
        for b in 0..self.responses {
            let (i, j) = self.coords(axis, b);
            let (lo, hi) = cell_bounds(matrix, i, j);
            let gap = hi - lo;
            let endpoint = if self.lower { lo } else { -hi };
            // Endpoint and nonzero gap are cheap O(1) filters. Check the full
            // ranking before walking outcome boxes in `can_expand_cell`.
            if gap <= 1e-9 || endpoint - best_endpoint > eps {
                continue;
            }
            let round = if self.large
                && lo <= DEFAULT_LOWER + EPSILON
                && hi >= DEFAULT_UPPER - EPSILON
                && !is_unexpanded(matrix, i, j)
            {
                matrix
                    .group_id(i, j)
                    .map_or(0, |gid| matrix.group(gid).probes.load(Ordering::Relaxed) >> 4)
            } else {
                0
            };
            let danger = if self.lower {
                -matrix.col_upper_sum[j] / matrix.m as f64
            } else {
                matrix.row_lower_sum[i] / matrix.n as f64
            };
            let score = adjust_score(config, conc, i, j, gap);
            let eff_gap = if self.large && config.virtual_loss {
                match conc {
                    Some(c) => {
                        let expanding = if c.load_state(i, j) == CELL_EXPANDING {
                            4.0
                        } else {
                            0.0
                        };
                        gap + 2.0 * c.get_in_flight(i, j) as f64 + expanding
                    }
                    None => gap,
                }
            } else {
                gap
            };
            let better = best.is_none_or(|prev| {
                if (endpoint - best_endpoint).abs() > eps {
                    return endpoint < best_endpoint;
                }
                if round != best_round {
                    return round < best_round;
                }
                // On large matrices keep refutation-first (narrow gap first) while
                // still pushing busy/expanding cells behind idle replies.
                if config.virtual_loss {
                    if self.large {
                        if (eff_gap - best_eff_gap).abs() > TIE {
                            return eff_gap < best_eff_gap;
                        }
                    } else if (score - prev.score).abs() > TIE {
                        return score > prev.score;
                    }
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
            if better && can_expand_cell(arena, matrix, i, j, path) {
                best = Some(Candidate { i, j, score, gap });
                best_endpoint = endpoint;
                best_round = round;
                best_eff_gap = eff_gap;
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
        axis.response(arena, config, conc, a, &scratch.child_scratch.path)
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

pub(crate) fn note_probe(matrix: &NodeMatrix, i: usize, j: usize) {
    let Some(gid) = matrix.group_id(i, j) else {
        return;
    };
    let group = matrix.group(gid);
    let Some(coord) = group
        .coords
        .iter()
        .find(|c| (c.i as usize, c.j as usize) == (i, j))
    else {
        return;
    };
    coord.probes.fetch_add(1, Ordering::Relaxed);
    group.probes.fetch_add(1, Ordering::Relaxed);
    matrix.row_opaque_probes[i].fetch_add(1, Ordering::Relaxed);
    matrix.col_opaque_probes[j].fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn note_stall(matrix: &NodeMatrix, i: usize, j: usize, step_lower: bool) {
    if step_lower {
        matrix.row_stall_probes[i].fetch_add(1, Ordering::Relaxed);
    } else {
        matrix.col_stall_probes[j].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solver::frontier::policy::{choose_direction, refresh_axis_stats};

    #[test]
    fn alternative_requires_a_majority_against_the_current_incumbent() {
        for lower in [true, false] {
            let mut matrix = NodeMatrix::new(7, 7);
            // The first line has a higher sum but only three useful replies.
            for (a, values) in [(1, &[1., 1., 1.][..]), (2, &[-0.2; 4]), (3, &[0.1; 4])] {
                for (b, &v) in values.iter().enumerate() {
                    if lower {
                        matrix.lower_matrix[a * 7 + b] = v;
                    } else {
                        matrix.upper_matrix[b * 7 + a] = -v;
                    }
                }
            }
            refresh_axis_stats(&mut matrix);
            let mut bound = BoundSnapshot::default_unbounded();
            let pick = |b| Axis::new(&matrix, b, lower, None).alternative(0, 0.04);
            assert_eq!(pick(bound), Some(3));
            if lower {
                bound.lower = 0.2;
            } else {
                bound.upper = -0.2;
            }
            assert_eq!(pick(bound), None);
        }
    }

    #[test]
    fn one_sided_focus_preserves_counter_probes() {
        for lower in [true, false] {
            let mut matrix = NodeMatrix::new(6, 6);
            matrix.prior = Some(Box::new(crate::solver::prior::Prior {
                guide_axes: true,
                row: vec![1. / 6.; 6],
                col: vec![1. / 6.; 6],
                value: if lower { 0.9 } else { -0.9 },
                cells: vec![0.; 36],
            }));
            let mut bound = BoundSnapshot::default_unbounded();
            assert!(!Axis::new(&matrix, bound, lower, None).focused);
            if lower {
                bound.lower = 0.1;
            } else {
                bound.upper = -0.1;
            }
            assert!(!Axis::new(&matrix, bound, lower, None).focused);
            let prior = matrix.prior.as_mut().unwrap();
            let weights = if lower {
                &mut prior.row
            } else {
                &mut prior.col
            };
            weights.fill(0.08);
            weights[0] = 0.6;
            let mut scratch = FrontierScratch::new();
            let cfg = FrontierConfig::default();
            for t in 1..=16 {
                scratch.begin_turn();
                assert_eq!(
                    choose_direction(&cfg, &matrix, bound, &mut scratch),
                    lower ^ (t == 16)
                );
            }
            assert!(Axis::new(&matrix, bound, lower, None).focused);
            assert!(!Axis::new(&matrix, bound, !lower, None).focused);
            if lower {
                bound.lower = -0.1;
            } else {
                bound.upper = 0.1;
            }
            assert!(!Axis::new(&matrix, bound, lower, None).focused);
        }
    }

    #[test]
    fn large_matrix_virtual_loss_prefers_idle_refutation_and_diversifies_busy_cells() {
        for lower in [true, false] {
            let arena = ChunkedArena::new();
            let mut matrix = NodeMatrix::new(6, 6);
            if lower {
                // Row 0 has a narrow refutation reply at col 1 ([-1.0, -0.84], gap = 0.16).
                matrix.upper_matrix[1] = -0.84;
            } else {
                // Col 0 has a narrow refutation reply at row 1 ([0.84, 1.0], gap = 0.16).
                matrix.lower_matrix[6] = 0.84;
            }
            refresh_axis_stats(&mut matrix);
            let bound = BoundSnapshot::default_unbounded();
            let axis = Axis::new(&matrix, bound, lower, None);
            let conc = CellConcurrency::new(6, 6);
            let cfg = FrontierConfig {
                virtual_loss: true,
                worker_id: 1,
                ..FrontierConfig::default()
            };

            let empty = FxHashSet::default();
            let target = if lower { (0, 1) } else { (1, 0) };
            let idle = axis.response(&arena, &cfg, Some(&conc), 0, &empty).unwrap();
            assert_eq!((idle.i, idle.j), target);

            {
                let _busy = conc.enter_in_flight(target.0, target.1);
                let diverted = axis.response(&arena, &cfg, Some(&conc), 0, &empty).unwrap();
                assert_ne!((diverted.i, diverted.j), target);
            }

            assert!(conc.try_claim_expand(target.0, target.1));
            let diverted_expand = axis.response(&arena, &cfg, Some(&conc), 0, &empty).unwrap();
            assert_ne!((diverted_expand.i, diverted_expand.j), target);
        }
    }

    #[test]
    fn capped_incumbent_on_flat_opposite_bound_reserves_counter_probes() {
        for lower in [true, false] {
            let mut matrix = NodeMatrix::new(6, 6);
            if lower {
                // Row 0 is the incumbent with floor -0.3 and optimistic cap -0.1 (< +1.0).
                for j in 0..6 {
                    matrix.lower_matrix[j] = -0.3;
                }
                matrix.upper_matrix[0] = -0.1;
            } else {
                // Col 0 is the incumbent with ceil 0.3 and optimistic cap 0.1 (> -1.0).
                for i in 0..6 {
                    matrix.upper_matrix[i * 6] = 0.3;
                }
                matrix.lower_matrix[0] = 0.1;
            }
            refresh_axis_stats(&mut matrix);
            let mut bound = BoundSnapshot::default_unbounded();
            if lower {
                bound.lower = -0.3;
            } else {
                bound.upper = 0.3;
            }
            let cfg = FrontierConfig {
                scheduler_width: 0.04,
                ..FrontierConfig::default()
            };
            let mut scratch = FrontierScratch::new();
            for t in 1..=24 {
                scratch.begin_turn();
                let expected = if t <= 16 {
                    lower
                } else {
                    lower ^ (t & 3 == 0)
                };
                assert_eq!(choose_direction(&cfg, &matrix, bound, &mut scratch), expected);
            }
        }
    }

    #[test]
    fn small_matrix_breaks_flat_ties_by_optimistic_cap() {
        // Upper proof on a 2x4 matrix: all columns have flat ceil=1.0, but col 1 has a lower optimistic cap.
        let mut matrix = NodeMatrix::new(2, 4);
        matrix.lower_matrix[0] = 0.94;
        matrix.lower_matrix[1] = 0.90;
        matrix.lower_matrix[2] = 0.94;
        matrix.lower_matrix[3] = 0.94;
        refresh_axis_stats(&mut matrix);
        let mut bound = BoundSnapshot::default_unbounded();
        bound.lower = 0.90;
        let axis = Axis::new(&matrix, bound, false, None);
        assert_eq!(axis.select(0.04, Some(1)), 1);

        // Lower proof mirror on a 4x2 matrix: all rows have flat floor=-1.0, row 1 has higher optimistic cap.
        let mut matrix = NodeMatrix::new(4, 2);
        matrix.upper_matrix[0] = -0.94;
        matrix.upper_matrix[2] = -0.90;
        matrix.upper_matrix[4] = -0.94;
        matrix.upper_matrix[6] = -0.94;
        refresh_axis_stats(&mut matrix);
        let mut bound = BoundSnapshot::default_unbounded();
        bound.upper = -0.90;
        let axis = Axis::new(&matrix, bound, true, None);
        assert_eq!(axis.select(0.04, Some(1)), 1);
    }
}
