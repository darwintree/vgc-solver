//! Box-corner resolution helpers shared by the child selector.

use crate::solver::arena::{BoundedOutcome, DEFAULT_LOWER, DEFAULT_UPPER};

use super::scratch::ChildSelectScratch;
use super::selector::{
    corner_gap, lower_violated, realized_lower, realized_upper, upper_violated, Ctx,
};
use super::{ChildSelection, GAP_EPS};

pub(crate) fn resolve_corner_box(
    ctx: &Ctx<'_>,
    scratch: &ChildSelectScratch,
    limit_reached: bool,
    box_outcome: &BoundedOutcome,
    idx: usize,
    max_single: f64,
) -> ChildSelection {
    let (lo_val, lo_faint, lo_drain) = realized_lower(box_outcome, ctx.arena);
    let (hi_val, hi_faint, hi_drain) = realized_upper(box_outcome, ctx.arena);
    let lo_bad =
        box_outcome.has_corner(true) && lower_violated(box_outcome, lo_val, lo_faint, lo_drain);
    let hi_bad =
        box_outcome.has_corner(false) && upper_violated(box_outcome, hi_val, hi_faint, hi_drain);
    // A one-sided box cannot improve its missing endpoint by descending
    // the opposite corner. Expose the blocking HP axis instead (L5/L6).
    let blocked = if ctx.prefer_lower {
        !box_outcome.has_corner(true) || lo_bad
    } else {
        !box_outcome.has_corner(false) || hi_bad
    };
    if !limit_reached && blocked {
        return ChildSelection::Split {
            outcome_idx: idx,
            max_single_score: max_single,
        };
    }
    let lo_gap = corner_gap(ctx, scratch, box_outcome, true);
    let hi_gap = corner_gap(ctx, scratch, box_outcome, false);
    let lo_u = match box_outcome.child {
        Some(lo) if !lo_bad => ctx.arena.get(lo).bound.read().upper,
        _ => DEFAULT_UPPER,
    };
    let hi_l = match box_outcome.upper_child {
        Some(hi) if !hi_bad => ctx.arena.get(hi).bound.read().lower,
        _ => DEFAULT_LOWER,
    };
    let lo_l = if !lo_bad { lo_val } else { DEFAULT_LOWER };
    let hi_u = if !hi_bad { hi_val } else { DEFAULT_UPPER };
    let spread = (hi_l - lo_u).max(0.0);
    // If the preferred corner's own ceiling/floor already caps its improvement
    // below the box's potential spread, probe the wider opposite corner so we
    // can prove the spread and split the box instead of grinding one corner.
    // Require a meaningful margin before materializing a fresh opposite corner.
    let lo_margin = if box_outcome.upper_child.is_some() {
        lo_gap + GAP_EPS
    } else {
        (2.0 * lo_gap).max(0.20)
    };
    let hi_margin = if box_outcome.child.is_some() {
        hi_gap + GAP_EPS
    } else {
        (2.0 * hi_gap).max(0.20)
    };
    let lo_capped = hi_u - lo_u > lo_margin && hi_gap > lo_gap + GAP_EPS;
    let hi_capped = hi_l - lo_l > hi_margin && lo_gap > hi_gap + GAP_EPS;
    if ctx.prefer_lower {
        if lo_capped && hi_gap > ctx.min_gap && hi_gap >= spread {
            return materialize_corner(box_outcome, idx, false, max_single);
        }
        if lo_gap > ctx.min_gap && lo_gap >= spread {
            return materialize_corner(box_outcome, idx, true, max_single);
        }
        if hi_gap > ctx.min_gap && hi_gap >= spread {
            return materialize_corner(box_outcome, idx, false, max_single);
        }
    } else {
        if hi_capped && lo_gap > ctx.min_gap && lo_gap >= spread {
            return materialize_corner(box_outcome, idx, true, max_single);
        }
        if hi_gap > ctx.min_gap && hi_gap >= spread {
            return materialize_corner(box_outcome, idx, false, max_single);
        }
        if lo_gap > ctx.min_gap && lo_gap >= spread {
            return materialize_corner(box_outcome, idx, true, max_single);
        }
    }
    if !limit_reached {
        return ChildSelection::Split {
            outcome_idx: idx,
            max_single_score: max_single,
        };
    }
    ChildSelection::None {
        max_single_score: max_single,
    }
}

fn materialize_corner(
    box_outcome: &BoundedOutcome,
    idx: usize,
    lower: bool,
    max_single: f64,
) -> ChildSelection {
    let existing = if lower {
        box_outcome.child
    } else {
        box_outcome.upper_child
    };
    if let Some(node_id) = existing {
        return ChildSelection::Child {
            node_id,
            max_single_score: max_single,
        };
    }
    ChildSelection::MaterializeLazy {
        outcome_idx: idx,
        kind: if lower {
            super::KIND_LOWER_SNAPSHOT
        } else {
            super::KIND_UPPER_SNAPSHOT
        },
        max_single_score: max_single,
    }
}
