//! Read-only chance estimates, independent of the group's last publication.
use super::selector::{corner_hi, corner_lo, lower_violated, upper_violated};
use crate::solver::arena::{BoundedOutcome, ChunkedArena, NodeId, DEFAULT_LOWER, DEFAULT_UPPER};
use crate::solver::residual::{Allocation, ResidualGoal, WeightedSum};

fn bounds(arena: &ChunkedArena, outcome: &BoundedOutcome) -> (f64, f64) {
    if let Some(value) = outcome.utility {
        (value, value)
    } else if outcome.box_data.is_some() {
        (corner_lo(outcome, arena), corner_hi(outcome, arena))
    } else if let Some(child) = outcome.child {
        let snap = arena.get(child).bound.read();
        (snap.lower, snap.upper)
    } else if outcome.lazy_snapshot.is_some() {
        (
            outcome.lazy_lower.unwrap_or(DEFAULT_LOWER),
            outcome.lazy_upper.unwrap_or(DEFAULT_UPPER),
        )
    } else {
        (DEFAULT_LOWER, DEFAULT_UPPER)
    }
}

pub(super) fn allocate(
    arena: &ChunkedArena,
    outcomes: &[BoundedOutcome],
    remaining: f64,
    goal: ResidualGoal,
) -> Option<Allocation> {
    let mut sum = WeightedSum::with_reserve(remaining)?;
    for outcome in outcomes {
        let (lo, hi) = bounds(arena, outcome);
        sum.add(outcome.probability, lo, hi)?;
    }
    sum.allocate(goal)
}

/// Only the actual selected child can inherit a target. The opposite
/// corner can help prove a spread, but is not a witness for this side.
pub(super) fn inherit(
    arena: &ChunkedArena,
    outcome: &BoundedOutcome,
    child: NodeId,
    allocation: Allocation,
) -> Option<ResidualGoal> {
    let (lo, hi) = bounds(arena, outcome);
    let goal = allocation.target(outcome.probability, lo, hi)?;
    let snap = arena.get(child).bound.read();
    if outcome.box_data.is_some() {
        let eligible = if goal.lower() {
            outcome.child == Some(child)
                && !lower_violated(
                    outcome,
                    snap.lower,
                    snap.lower_faint_mask,
                    snap.lower_used_drain,
                )
        } else {
            outcome.upper_child == Some(child)
                && !upper_violated(
                    outcome,
                    snap.upper,
                    snap.upper_faint_mask,
                    snap.upper_used_drain,
                )
        };
        if !eligible {
            return None;
        }
    }
    goal.pending(snap.lower, snap.upper).then_some(goal)
}
