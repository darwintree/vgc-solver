//! Security frontier. Reflect upper proofs into the lower-proof ordering by
//! swapping players and negating endpoints. Ranking never changes the matrix.

use std::sync::atomic::{AtomicI32, Ordering};

use rustc_hash::FxHashSet;

use crate::solver::arena::{
    BoundSnapshot, CellConcurrency, ChunkedArena, NodeId, NodeMatrix, CELL_EXPANDING,
    DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, FRONTIER_TIE_EPSILON as TIE,
};

use super::joint;
use super::scan::{adjust_score, is_unexpanded, tie_break, tie_prefers, with_scan, Scan};
use super::{Candidate, FrontierConfig, FrontierScratch, SelectionPolicy};
use crate::solver::arena::concurrency::CounterRead;
use crate::solver::arena::storage::CellRead;

/// A mixed solution on a partially revealed matrix can concentrate every
/// worker on one reply. While just one endpoint is flat, or while the interval
/// is still wide (`> 1.0`) with one side mixed and the opposite side still pure,
/// the pilot and even workers keep probing pure certificates. Odd workers retain
/// auto selection.
pub(super) fn probe_pure(
    config: &FrontierConfig,
    matrix: &NodeMatrix,
    bound: BoundSnapshot,
    large: bool,
) -> bool {
    if !(large
        && config.selection_policy == SelectionPolicy::Auto
        && config.worker_id.is_multiple_of(2))
    {
        return false;
    }
    let flat_lower = bound.lower <= DEFAULT_LOWER + EPSILON;
    let flat_upper = bound.upper >= DEFAULT_UPPER - EPSILON;
    if flat_lower != flat_upper {
        return true;
    }
    if bound.width() <= 1.0 {
        return false;
    }
    let lower_mixed = matrix
        .lower_solution
        .as_ref()
        .is_some_and(|s| s.value > matrix.best_pure_row_floor + 1e-3);
    let upper_mixed = matrix
        .upper_solution
        .as_ref()
        .is_some_and(|s| s.value < matrix.best_pure_col_ceil - 1e-3);
    lower_mixed != upper_mixed
}

#[derive(Clone, Copy, Default)]
struct LowerRow {
    progress: f64,
    met: usize,
    unreachable: f64,
    extra_cost: f64,
}

// Read retained work only. Retired UIDs count previous replacements. Sample
// both ends for child replies and pending splits (the deferred tail is last).
fn extra_work(arena: &ChunkedArena, group: &crate::solver::arena::cell::CellEquivClass) -> f64 {
    let Some(outcomes) = group.outcomes.as_deref() else {
        return 0.;
    };
    let mut work = outcomes.len().max(group.next_outcome_uid as usize - 1);
    let (head, rest) = outcomes.split_at(outcomes.len().min(4));
    for outcome in head.iter().chain(rest.iter().rev().take(4)) {
        if let Some(data) = &outcome.box_data {
            work += data.tail.as_ref().map_or(0, |tail| tail.len());
            if !data.can_lower {
                for axis in &data.axes {
                    work += axis.entries().len().saturating_sub(1);
                }
            }
        }
        if let Some(replies) = outcome.child.and_then(|id| arena.get(id).actions2.get()) {
            work += replies.len().saturating_sub(1);
        }
    }
    (work.max(1) as f64).sqrt() - 1.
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

    fn ranks_above(&self, a: usize, b: usize, ignore_mean: bool) -> bool {
        let floor = self.signed(self.floor[a] - self.floor[b]);
        let mean = if ignore_mean {
            0.0
        } else {
            self.signed(self.sum[a] - self.sum[b]) / self.responses as f64
        };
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

    fn lower_row(&self, arena: &ChunkedArena, target: f64, worker: usize) -> Option<usize> {
        let matrix = self.matrix;
        let fraction = |v: f64| ((v + 1.) / (target + 1.)).clamp(0., 1.);
        // Missing coordinates have zero progress and unit useful capacity.
        let mut rows: smallvec::SmallVec<[LowerRow; 16]> =
            smallvec::smallvec![LowerRow::default(); matrix.m];
        with_scan!(matrix, |scan| {
            for group in &matrix.groups {
                let mut cost = None;
                for coord in &group.coords {
                    let i = coord.i as usize;
                    let (lo, hi) = scan.bounds(i, coord.j as usize);
                    let row = &mut rows[i];
                    row.progress += fraction(lo);
                    if lo >= target {
                        row.met += 1;
                    } else {
                        row.unreachable += 1. - fraction(hi);
                        row.extra_cost += *cost.get_or_insert_with(|| extra_work(arena, group));
                    }
                }
            }
        });
        // Rotate consecutive odd workers too, even on a two-row matrix.
        let start = worker.div_ceil(2) % matrix.m;
        let mut best = None;
        let n = self.responses as f64;
        for offset in 0..matrix.m {
            let i = (start + offset) % matrix.m;
            let row = rows[i];
            let remaining = n - row.progress;
            let useful = remaining - row.unreachable;
            if self.optimistic[i] <= self.incumbent + TIE || useful <= 0. {
                continue;
            }
            // Fade rotation pressure with the outstanding fraction, not
            // with the first positive change in any one reply.
            let opaque = self.opaque[i].load(Ordering::Relaxed).max(0) as f64 / 32.;
            let stalls = self.stalls[i].load(Ordering::Relaxed).max(0) as f64 / (2. * n).max(64.);
            let rank = (
                self.optimistic[i] >= target,
                row.progress - (opaque + stalls) * remaining / n,
                row.met,
                useful / (n - row.met as f64 + row.extra_cost),
                self.prior.filter(|p| p.guide_axes).map_or(0., |p| p.row[i]),
            );
            if best.is_none_or(|(_, prev)| rank > prev) {
                best = Some((i, rank));
            }
        }
        best.map(|(i, _)| i)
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
        let hedge_warmup = stuck
            && self.responses >= 16
            && self.matrix.prior.as_ref().is_some_and(|p| p.guide_axes);
        for a in 0..self.floor.len() {
            let opt = self.signed(self.optimistic[a]);
            if opt <= self.incumbent + TIE {
                continue;
            }
            let proven = self.signed(self.floor[a]) > DEFAULT_LOWER + EPSILON;
            // A pure action whose certified floor is already within 0.25 of the
            // opposite bound (and still able to close the root) should finish
            // tightening its remaining replies before rotating to unexpanded lines.
            let near_closed = proven
                && opt >= self.target - width.max(TIE)
                && self.target - self.signed(self.floor[a]) <= 0.25;

            let close = self.large
                && ((focus && opt > self.incumbent + 0.4)
                    || opt >= self.target - width.max(TIE)
                    || (proven && opt > self.incumbent + (width * 0.5).max(TIE)));
            let mut round = 0;
            if self.large {
                if !proven && self.signed(self.sum[a]) <= -(self.responses as f64) + EPSILON {
                    round += self.opaque[a].load(Ordering::Relaxed) >> 5;
                }
                let probes_per_reply = if near_closed {
                    64
                } else if focus {
                    32
                } else if proven {
                    8
                } else {
                    2
                };
                let step = (self.responses * probes_per_reply).max(64);
                round += self.stalls[a].load(Ordering::Relaxed) / step as i32;
            }
            // L5.3: finish the line with fewest blockers; on prior-guided roots
            // require 8 cleared replies before a 1-cell race pulls hedging workers.
            let cleared = self.responses.saturating_sub(self.blockers[a]);
            let progress = if !stuck || (hedge_warmup && cleared < 8) {
                0
            } else {
                cleared
            };
            let rank = (close, -round, progress);
            let ignore_mean = hedge_warmup && progress == 0;
            if best.is_none_or(|b| {
                rank > best_rank || (rank == best_rank && self.ranks_above(a, b, ignore_mean))
            }) {
                best = Some(a);
                best_rank = rank;
            }
        }
        let chosen = best.unwrap_or_else(|| {
            (1..self.floor.len()).fold(0, |b, a| if self.ranks_above(a, b, false) { a } else { b })
        });
        let chosen_near_closed = self.large
            && self.signed(self.floor[chosen]) > DEFAULT_LOWER + EPSILON
            && self.signed(self.optimistic[chosen]) >= self.target - width.max(TIE)
            && self.target - self.signed(self.floor[chosen]) <= 0.25;
        if !self.focused
            && !chosen_near_closed
            && root_turn.is_some_and(|turn| turn > 16 && turn & 3 == if self.lower { 3 } else { 2 })
        {
            return self.alternative(chosen, width).unwrap_or(chosen);
        }
        chosen
    }

    fn alternative(&self, chosen: usize, width: f64) -> Option<usize> {
        with_scan!(self.matrix, |scan| self
            .alternative_in(&scan, chosen, width))
    }

    fn alternative_in(
        &self,
        scan: &Scan<impl CellRead>,
        chosen: usize,
        width: f64,
    ) -> Option<usize> {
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
                        let (lo, hi) = scan.bounds(i, j);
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
        width: f64,
        path: &FxHashSet<NodeId>,
    ) -> Option<Candidate> {
        with_scan!(self.matrix, conc, |scan, conc| self
            .response_in(&scan, arena, config, conc, axis, width, path))
    }

    #[allow(clippy::too_many_arguments)]
    fn response_in(
        &self,
        scan: &Scan<impl CellRead>,
        arena: &ChunkedArena,
        config: &FrontierConfig,
        conc: Option<&impl CounterRead>,
        axis: usize,
        width: f64,
        path: &FxHashSet<NodeId>,
    ) -> Option<Candidate> {
        let matrix = self.matrix;
        let eps = if self.large { 1e-7 } else { TIE };
        let close_line = self.target - width.max(TIE);
        let mut best: Option<Candidate> = None;
        let mut best_endpoint = f64::INFINITY;
        let mut best_round = u32::MAX;
        let mut best_eff_gap = f64::INFINITY;
        let mut best_danger = f64::NEG_INFINITY;
        for b in 0..self.responses {
            let (i, j) = self.coords(axis, b);
            let (lo, hi) = scan.bounds(i, j);
            let gap = hi - lo;
            let endpoint = if self.lower { lo } else { -hi };
            // Endpoint and nonzero gap are cheap O(1) filters. Check the full
            // ranking before walking outcome boxes in `has_live_leaf`.
            if gap <= config.min_gap || endpoint - best_endpoint > eps {
                continue;
            }
            let in_flight = if self.large && config.virtual_loss {
                conc.map_or(0, |c| {
                    u32::from(c.get_in_flight(i, j))
                        + u32::from(c.load_state(i, j) == CELL_EXPANDING) * 2
                })
            } else {
                0
            };
            let eff_endpoint = if in_flight > 0
                && endpoint > DEFAULT_LOWER + EPSILON
                && endpoint < close_line - eps
            {
                let spread = (0.002 * in_flight as f64).min(0.01);
                (endpoint + spread).min(close_line - eps)
            } else {
                endpoint
            };
            if eff_endpoint - best_endpoint > eps {
                continue;
            }
            let round = if self.large
                && lo <= DEFAULT_LOWER + EPSILON
                && hi >= DEFAULT_UPPER - EPSILON
                && !scan.is_unexpanded(i, j)
            {
                scan.group_id(i, j).map_or(0, |gid| {
                    matrix.group(gid).probes.load(Ordering::Relaxed) >> 4
                })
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
                if (eff_endpoint - best_endpoint).abs() > eps {
                    return eff_endpoint < best_endpoint;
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
                    if scan.is_unexpanded(i, j) && scan.is_unexpanded(prev.i, prev.j) {
                        let urgency = |i, j| {
                            let estimate = self.signed(p.cells[matrix.idx(i, j)]);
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
            if better && scan.has_live_leaf(arena, i, j, path, config.min_gap) {
                best = Some(Candidate { i, j, score, gap });
                best_endpoint = eff_endpoint;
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
    if mixed && !probe_pure(config, matrix, bound, axis.large) {
        return joint::choose_unexpanded(config, matrix, false, conc, scratch);
    }
    let a = config
        .lower_target()
        .filter(|&target| step_lower && target > DEFAULT_LOWER)
        .and_then(|target| axis.lower_row(arena, target, config.worker_id))
        .unwrap_or_else(|| {
            axis.select(
                config.scheduler_width,
                at_root.then_some(scratch.proof_turn),
            )
        });
    let opt = axis.signed(axis.optimistic[a]);
    let chosen = if opt > axis.signed(axis.floor[a]) + TIE {
        axis.response(
            arena,
            config,
            conc,
            a,
            config.scheduler_width,
            &scratch.child_scratch.path,
        )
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
#[path = "tests_security.rs"]
mod tests;
