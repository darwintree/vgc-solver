//! Try to improve a single witness against *every* legal pure reply.
use super::scan::{adjust_score, tie_break, Scan};
use super::{Candidate, FrontierConfig, FrontierScratch};
use crate::solver::arena::{storage::CellRead, ChunkedArena, SearchNode};
use crate::solver::residual::{ResidualGoal, WeightedSum};
use smallvec::SmallVec;

pub(super) fn choose(
    arena: &ChunkedArena,
    node: &SearchNode,
    scan: &Scan<impl CellRead>,
    config: &FrontierConfig,
    scratch: &FrontierScratch,
    goal: ResidualGoal,
) -> Option<(Candidate, ResidualGoal)> {
    let matrix = scan.matrix;
    let (weights, actions, replies) = if goal.lower() {
        (&matrix.lower_solution.as_ref()?.p1, matrix.m, matrix.n)
    } else {
        (&matrix.upper_solution.as_ref()?.p2, matrix.n, matrix.m)
    };
    if weights.len() != actions
        || weights.iter().any(|&w| !w.is_finite() || w < 0.)
        || (weights.iter().sum::<f64>() - 1.).abs() > 1e-11
    {
        return None;
    }
    // Equal intervals give no reason to follow an arbitrary LP tie.
    // Missing coordinates share the default interval, including sparse pages.
    let baseline = if matrix.populated_coords.len() < matrix.m * matrix.n {
        (-1., 1.)
    } else {
        scan.bounds(0, 0)
    };
    if matrix.m * matrix.n > 1
        && matrix
            .populated_coords
            .iter()
            .all(|&(i, j, _)| scan.bounds(i as usize, j as usize) == baseline)
    {
        return None;
    }

    let support: SmallVec<[(usize, f64); 4]> = weights
        .iter()
        .copied()
        .enumerate()
        .filter(|&(_, w)| w > 0.)
        .collect();
    let mut best = None;
    let mut rank = (0., 0);
    for reply in 0..replies {
        let coord = |k| if goal.lower() { (k, reply) } else { (reply, k) };
        let mut sum = WeightedSum::default();
        for &(k, weight) in &support {
            let (i, j) = coord(k);
            let (lo, hi) = scan.bounds(i, j);
            sum.add(weight, lo, hi)?;
        }
        // Even a late, off-support reply can invalidate this whole witness.
        if goal.refuted(sum.lo, sum.hi) {
            return None;
        }
        if goal.satisfied(sum.lo, sum.hi) {
            continue;
        }
        let allocation = sum.allocate(goal)?;
        for &(k, weight) in &support {
            let (i, j) = coord(k);
            let (lo, hi) = scan.bounds(i, j);
            let gap = hi - lo;
            let useful = allocation.useful(weight * gap);
            if gap <= config.min_gap || useful <= 0. {
                continue;
            }
            let score = adjust_score(config, node.concurrency.get(), i, j, useful);
            let next = (score, tie_break(config, i, j));
            if next <= rank
                || !scan.has_live_leaf(arena, i, j, &scratch.child_scratch.path, config.min_gap)
            {
                continue;
            }
            let target = allocation.target(weight, lo, hi)?;
            best = Some((Candidate { i, j, score, gap }, target));
            rank = next;
        }
    }
    best
}
