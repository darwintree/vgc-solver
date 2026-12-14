//! Probability-weighted cell bounds and their provenance.

use crate::solver::arena::{
    faint_req_violated, BoundedOutcome, CellEquivClass, ChunkedArena, DEFAULT_LOWER, DEFAULT_UPPER,
    EPSILON,
};

use super::{clamp_bound, tightened, LOWER, UPPER};

/// (value, depth, faint_mask, used_drain) of one side of a monotone box.
pub(crate) fn box_side(
    arena: &ChunkedArena,
    o: &mut BoundedOutcome,
    k: usize,
) -> (f64, u16, u16, bool) {
    let default = [DEFAULT_LOWER, DEFAULT_UPPER][k];
    let (lz_lo, lz_hi) = (
        o.lazy_lower.unwrap_or(DEFAULT_LOWER),
        o.lazy_upper.unwrap_or(DEFAULT_UPPER),
    );
    let raw = match [o.child, o.upper_child][k] {
        Some(id) => {
            let s = arena.get(id).bound.read();
            Some((
                [s.lower, s.upper][k],
                [s.lower_depth, s.upper_depth][k],
                [s.lower_faint_mask, s.upper_faint_mask][k],
                [s.lower_used_drain, s.upper_used_drain][k],
            ))
        }
        None => {
            let lazy = (
                [lz_lo, lz_hi][k],
                [o.lazy_lower_depth, o.lazy_upper_depth][k],
                [o.lazy_lower_faint_mask, o.lazy_upper_faint_mask][k],
                [o.lazy_lower_used_drain, o.lazy_upper_used_drain][k],
            );
            [
                o.lazy_lower_snapshot.is_some(),
                o.lazy_upper_snapshot.is_some(),
            ][k]
                .then_some(lazy)
        }
    };
    if let Some((value, depth, faint, drain)) = raw {
        let req_faint = [o.lower_req_no_faint_mask, o.upper_req_no_faint_mask][k];
        let req_drain = [o.lower_req_no_drain, o.upper_req_no_drain][k];
        let valid = !faint_req_violated(k == LOWER, faint, req_faint) && (!req_drain || !drain);
        let stored = [o.valid_box_lower, o.valid_box_upper][k];
        let better = if k == LOWER {
            value > stored.unwrap_or(DEFAULT_LOWER) + EPSILON
        } else {
            value < stored.unwrap_or(DEFAULT_UPPER) - EPSILON
        };
        if valid && tightened(k, value) && better {
            if k == LOWER {
                o.valid_box_lower = Some(value);
                o.valid_box_lower_depth = depth;
                o.valid_box_lower_faint_mask = faint;
                o.valid_box_lower_used_drain = drain;
            } else {
                o.valid_box_upper = Some(value);
                o.valid_box_upper_depth = depth;
                o.valid_box_upper_faint_mask = faint;
                o.valid_box_upper_used_drain = drain;
            }
        }
    }
    let cache = [o.valid_box_lower, o.valid_box_upper][k].map(|stored| {
        (
            stored,
            [o.valid_box_lower_depth, o.valid_box_upper_depth][k],
            [o.valid_box_lower_faint_mask, o.valid_box_upper_faint_mask][k],
            [o.valid_box_lower_used_drain, o.valid_box_upper_used_drain][k],
        )
    });
    match cache {
        Some((stored, d, f, dr)) if tightened(k, stored) => (stored, d, f, dr),
        _ => (default, 0, 0, false),
    }
}

/// Bounds and provenance of both sides of one outcome.
struct Pair {
    lo: f64,
    hi: f64,
    meta: [(u16, u16, bool); 2],
}

fn outcome_pair(arena: &ChunkedArena, o: &mut BoundedOutcome) -> Pair {
    let flat = |value: f64| Pair {
        lo: value,
        hi: value,
        meta: [(0, 0, false), (0, 0, false)],
    };
    if let Some(utility) = o.utility {
        return flat(utility);
    }
    if o.box_data.is_some() {
        let lo = box_side(arena, o, LOWER);
        let hi = box_side(arena, o, UPPER);
        return Pair {
            lo: lo.0,
            hi: hi.0,
            meta: [(lo.1, lo.2, lo.3), (hi.1, hi.2, hi.3)],
        };
    }
    if let Some(id) = o.child {
        let s = arena.get(id).bound.read();
        return Pair {
            lo: s.lower,
            hi: s.upper,
            meta: [
                (s.lower_depth, s.lower_faint_mask, s.lower_used_drain),
                (s.upper_depth, s.upper_faint_mask, s.upper_used_drain),
            ],
        };
    }
    if o.lazy_snapshot.is_some() {
        return Pair {
            lo: o.lazy_lower.unwrap_or(DEFAULT_LOWER),
            hi: o.lazy_upper.unwrap_or(DEFAULT_UPPER),
            meta: [
                (
                    o.lazy_lower_depth,
                    o.lazy_lower_faint_mask,
                    o.lazy_lower_used_drain,
                ),
                (
                    o.lazy_upper_depth,
                    o.lazy_upper_faint_mask,
                    o.lazy_upper_used_drain,
                ),
            ],
        };
    }
    Pair {
        lo: DEFAULT_LOWER,
        hi: DEFAULT_UPPER,
        meta: [(0, 0, false), (0, 0, false)],
    }
}

/// Recomputes one equivalence group's interval, mirroring _cellBounds.
pub fn compute_cell_bounds(arena: &ChunkedArena, group: &mut CellEquivClass) -> (f64, f64) {
    let Some(mut outcomes) = group.outcomes.take() else {
        return (group.lower, group.upper);
    };
    let (mut lower, mut upper) = (-group.remaining_probability, group.remaining_probability);
    let (mut depth, mut faint, mut drain) = ([0u16; 2], [0u16; 2], [false; 2]);
    for outcome in outcomes.iter_mut() {
        let pair = outcome_pair(arena, outcome);
        let o_faint = outcome.faint_mask;
        for k in [LOWER, UPPER] {
            let value = [pair.lo, pair.hi][k];
            let (d, f, dr) = pair.meta[k];
            if tightened(k, value) {
                depth[k] = depth[k].max(d.saturating_add(1));
                faint[k] |= o_faint | f;
                drain[k] |= dr;
            }
        }
        lower += outcome.probability * pair.lo;
        upper += outcome.probability * pair.hi;
    }

    let next_lower = clamp_bound(lower);
    let next_upper = clamp_bound(upper);
    if next_lower > group.lower + EPSILON {
        group.lower = group.upper.min(next_lower);
        group.lower_depth = if next_lower > group.upper {
            depth[LOWER].max(group.upper_depth)
        } else {
            depth[LOWER]
        };
        group.lower_faint_mask = faint[LOWER];
        group.lower_used_drain = drain[LOWER];
    } else if next_lower > group.lower {
        group.lower = group.upper.min(next_lower);
    }
    if next_upper < group.upper - EPSILON {
        group.upper = group.lower.max(next_upper);
        group.upper_depth = if next_upper < group.lower {
            depth[UPPER].max(group.lower_depth)
        } else {
            depth[UPPER]
        };
        group.upper_faint_mask = faint[UPPER];
        group.upper_used_drain = drain[UPPER];
    } else if next_upper < group.upper {
        group.upper = group.lower.max(next_upper);
    }
    group.outcomes = Some(outcomes);
    (group.lower, group.upper)
}
