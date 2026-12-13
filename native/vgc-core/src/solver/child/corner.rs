//! Box-corner resolution helpers shared by the child selector.

use crate::solver::arena::BoundedOutcome;

use super::scratch::ChildSelectScratch;
use super::selector::{
    corner_gap, has_lower, has_upper, lower_violated, realized_lower, realized_upper,
    upper_violated, Ctx,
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
    let lo_bad = has_lower(box_outcome) && lower_violated(box_outcome, lo_val, lo_faint, lo_drain);
    let hi_bad = has_upper(box_outcome) && upper_violated(box_outcome, hi_val, hi_faint, hi_drain);
    // A one-sided box cannot improve its missing endpoint by descending
    // the opposite corner. Expose the blocking HP axis instead (L5/L6).
    let blocked = if ctx.prefer_lower {
        !has_lower(box_outcome) || lo_bad
    } else {
        !has_upper(box_outcome) || hi_bad
    };
    if !limit_reached && blocked {
        return ChildSelection::Split {
            outcome_idx: idx,
            max_single_score: max_single,
        };
    }
    let lo_gap = corner_gap(ctx, scratch, box_outcome, true);
    let hi_gap = corner_gap(ctx, scratch, box_outcome, false);
    let spread = match (box_outcome.child, box_outcome.upper_child) {
        (Some(lo), Some(hi)) if !lo_bad && !hi_bad => {
            let lo_u = ctx.arena.get(lo).bound.read().upper;
            let hi_l = ctx.arena.get(hi).bound.read().lower;
            (hi_l - lo_u).max(0.0)
        }
        _ => 0.0,
    };
    if ctx.prefer_lower && lo_gap > GAP_EPS && lo_gap >= spread {
        return materialize_corner(box_outcome, idx, true, max_single);
    }
    if !ctx.prefer_lower && hi_gap > GAP_EPS && hi_gap >= spread {
        return materialize_corner(box_outcome, idx, false, max_single);
    }
    if lo_gap > GAP_EPS && lo_gap >= spread {
        return materialize_corner(box_outcome, idx, true, max_single);
    }
    if hi_gap > GAP_EPS && hi_gap >= spread {
        return materialize_corner(box_outcome, idx, false, max_single);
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
