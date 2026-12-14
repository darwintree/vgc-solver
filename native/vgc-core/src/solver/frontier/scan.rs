//! Cell bounds, expandability and virtual-loss score adjustment.

use rustc_hash::FxHashSet;

use crate::solver::arena::{
    faint_req_violated, BoundedOutcome, CellConcurrency, ChunkedArena, NodeId, NodeMatrix,
    CELL_EXPANDING, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, FRONTIER_TIE_EPSILON,
};

use super::FrontierConfig;

/// Live bounds of one cell, preferring flat arrays once `refresh_node` has
/// synced all dirty equivalence groups.
#[inline]
pub(crate) fn cell_bounds(matrix: &NodeMatrix, i: usize, j: usize) -> (f64, f64) {
    if matrix.flat_synced && matrix.dirty_groups.is_empty() && !matrix.full_refresh_needed {
        let idx = matrix.idx(i, j);
        return (matrix.lower_matrix[idx], matrix.upper_matrix[idx]);
    }
    match matrix.group_id(i, j) {
        Some(gid) => {
            let g = matrix.group(gid);
            (g.lower, g.upper)
        }
        None => {
            let idx = matrix.idx(i, j);
            (matrix.lower_matrix[idx], matrix.upper_matrix[idx])
        }
    }
}

/// Mirrors `canExpandCell`: unresolved interval with at least one live leaf.
pub(crate) fn is_unexpanded(matrix: &NodeMatrix, i: usize, j: usize) -> bool {
    match matrix.group_id(i, j) {
        Some(gid) => matrix.group(gid).outcomes.is_none(),
        None => true,
    }
}

pub(crate) fn box_live_gap(arena: &ChunkedArena, outcome: &BoundedOutcome) -> f64 {
    let has_lo = outcome.child.is_some() || outcome.lazy_lower_snapshot.is_some();
    let (lo_val, lo_faint, lo_drain) = match outcome.child {
        Some(id) => {
            let s = arena.get(id).bound.read();
            (s.lower, s.lower_faint_mask, s.lower_used_drain)
        }
        None if outcome.lazy_lower_snapshot.is_some() => (
            outcome.lazy_lower.unwrap_or(DEFAULT_LOWER),
            outcome.lazy_lower_faint_mask,
            outcome.lazy_lower_used_drain,
        ),
        None => (DEFAULT_LOWER, 0, false),
    };
    let lo_bad = has_lo
        && lo_val > DEFAULT_LOWER + EPSILON
        && (faint_req_violated(true, lo_faint, outcome.lower_req_no_faint_mask)
            || (outcome.lower_req_no_drain && lo_drain));

    let has_hi = outcome.upper_child.is_some() || outcome.lazy_upper_snapshot.is_some();
    let (hi_val, hi_faint, hi_drain) = match outcome.upper_child {
        Some(id) => {
            let s = arena.get(id).bound.read();
            (s.upper, s.upper_faint_mask, s.upper_used_drain)
        }
        None if outcome.lazy_upper_snapshot.is_some() => (
            outcome.lazy_upper.unwrap_or(DEFAULT_UPPER),
            outcome.lazy_upper_faint_mask,
            outcome.lazy_upper_used_drain,
        ),
        None => (DEFAULT_UPPER, 0, false),
    };
    let hi_bad = has_hi
        && hi_val < DEFAULT_UPPER - EPSILON
        && (faint_req_violated(false, hi_faint, outcome.upper_req_no_faint_mask)
            || (outcome.upper_req_no_drain && hi_drain));

    let lo = if has_lo && !lo_bad {
        lo_val
    } else {
        DEFAULT_LOWER
    }
    .max(outcome.valid_box_lower.unwrap_or(DEFAULT_LOWER));
    let hi = if has_hi && !hi_bad {
        hi_val
    } else {
        DEFAULT_UPPER
    }
    .min(outcome.valid_box_upper.unwrap_or(DEFAULT_UPPER));
    hi - lo
}

pub(crate) fn can_expand_cell(
    arena: &ChunkedArena,
    matrix: &NodeMatrix,
    i: usize,
    j: usize,
    path: &FxHashSet<NodeId>,
) -> bool {
    let (lo, hi) = cell_bounds(matrix, i, j);
    if hi - lo <= 1e-9 {
        return false;
    }
    let Some(gid) = matrix.group_id(i, j) else {
        return true;
    };
    let group = matrix.group(gid);
    let Some(outcomes) = group.outcomes.as_ref() else {
        return true;
    };
    // Native turns are single-pass. Discarded mass widens the certificate
    // but only retained successors can be refined after publication.
    for outcome in outcomes {
        if outcome.utility.is_some() {
            continue;
        }
        if let Some(box_data) = outcome.box_data.as_ref() {
            if box_live_gap(arena, outcome) <= 1e-9 {
                continue;
            }
            let lo_live = outcome
                .child
                .is_some_and(|id| !path.contains(&id) && arena.get(id).bound.read().width() > 1e-9)
                || (outcome.child.is_none() && outcome.lazy_lower_snapshot.is_some());
            let hi_live = outcome
                .upper_child
                .is_some_and(|id| !path.contains(&id) && arena.get(id).bound.read().width() > 1e-9)
                || (outcome.upper_child.is_none() && outcome.lazy_upper_snapshot.is_some());
            let splittable =
                box_data.tail.is_some() || box_data.axes.iter().any(|a| a.entries.len() > 1);
            if lo_live || hi_live || splittable {
                return true;
            }
            continue;
        }
        if let Some(child_id) = outcome.child {
            if !path.contains(&child_id) && arena.get(child_id).bound.read().width() > 1e-9 {
                return true;
            }
        } else if outcome.lazy_snapshot.is_some() {
            let gap = outcome.lazy_upper.unwrap_or(DEFAULT_UPPER)
                - outcome.lazy_lower.unwrap_or(DEFAULT_LOWER);
            if gap > 1e-9 {
                return true;
            }
        }
    }
    false
}

/// Applies virtual-loss damping and deterministic tie diversification.
pub(crate) fn adjust_score(
    config: &FrontierConfig,
    concurrency: Option<&CellConcurrency>,
    i: usize,
    j: usize,
    score: f64,
) -> f64 {
    if !config.virtual_loss {
        return score;
    }
    let Some(conc) = concurrency else {
        return score;
    };
    let mut adjusted = score;
    if conc.load_state(i, j) == CELL_EXPANDING {
        adjusted *= 0.05;
    }
    let in_flight = conc.get_in_flight(i, j) as f64;
    if in_flight > 0.0 {
        adjusted /= 1.0 + in_flight;
    }
    adjusted
}

/// Deterministic sibling diversification for exact score ties.
pub(crate) fn tie_break(config: &FrontierConfig, i: usize, j: usize) -> u64 {
    if !config.virtual_loss {
        return 0;
    }
    let mixed = (i as u64)
        .wrapping_mul(31)
        .wrapping_add((j as u64).wrapping_mul(17))
        .wrapping_add(config.worker_id as u64);
    // SplitMix64 finaliser keeps adjacent coordinates well separated.
    let mut z = mixed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// True when `a` should beat `b` on a tie, given their deterministic hashes.
pub(crate) fn tie_prefers(a: (f64, u64), b: (f64, u64)) -> bool {
    if (a.0 - b.0).abs() <= FRONTIER_TIE_EPSILON {
        return a.1 > b.1;
    }
    a.0 > b.0
}
