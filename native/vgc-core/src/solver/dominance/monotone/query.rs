//! Read-only monotone queries. Runs under the group shard read lock and only
//! reads peer `SeqlockBound` snapshots.

use crate::solver::arena::ChunkedArena;

use super::{lower_pos, vec_dominates, MonotoneGroup};
use crate::solver::dominance::{clean, Bounds};

pub(crate) type Req = (u16, bool, u16, bool);

pub(super) fn apply_lower(peer: &crate::solver::arena::BoundSnapshot, bounds: &mut Bounds) {
    bounds.lower = peer.lower;
    bounds.lower_depth = peer.lower_depth;
    bounds.lower_faint_mask = peer.lower_faint_mask;
    bounds.lower_used_drain = peer.lower_used_drain;
    bounds.lower_pp_domain = peer.lower_pp_domain;
}

pub(super) fn apply_upper(peer: &crate::solver::arena::BoundSnapshot, bounds: &mut Bounds) {
    bounds.upper = peer.upper;
    bounds.upper_depth = peer.upper_depth;
    bounds.upper_faint_mask = peer.upper_faint_mask;
    bounds.upper_used_drain = peer.upper_used_drain;
    bounds.upper_pp_domain = peer.upper_pp_domain;
}

pub(super) fn query_1d(
    arena: &ChunkedArena,
    group: &MonotoneGroup,
    target: i16,
    bounds: &mut Bounds,
    req: Req,
) {
    let (lo_faint, lo_drain, hi_faint, hi_drain) = req;
    let lo = lower_pos(group, target);
    if lo > 0 {
        let peer = arena.get(group.nodes[lo - 1].id).bound.read();
        if peer.lower > bounds.lower
            && clean(
                true,
                peer.lower_faint_mask,
                peer.lower_used_drain,
                lo_faint,
                lo_drain,
            )
        {
            apply_lower(&peer, bounds);
        }
    }
    if lo < group.nodes.len() {
        let peer = arena.get(group.nodes[lo].id).bound.read();
        if group.nodes[lo].coord == target
            && peer.lower > bounds.lower
            && clean(
                true,
                peer.lower_faint_mask,
                peer.lower_used_drain,
                lo_faint,
                lo_drain,
            )
        {
            apply_lower(&peer, bounds);
        }
        if peer.upper < bounds.upper
            && clean(
                false,
                peer.upper_faint_mask,
                peer.upper_used_drain,
                hi_faint,
                hi_drain,
            )
        {
            apply_upper(&peer, bounds);
        }
    }
}

pub(super) fn query_2d(group: &MonotoneGroup, h1: i16, h2: i16, bounds: &mut Bounds, req: Req) {
    let (lo_faint, lo_drain, hi_faint, hi_drain) = req;
    for f in &group.lower_frontier {
        if f.h1 <= h1
            && f.h2 >= h2
            && f.val > bounds.lower
            && clean(true, f.faint_mask, f.used_drain, lo_faint, lo_drain)
        {
            bounds.lower = f.val;
            bounds.lower_depth = f.depth;
            bounds.lower_faint_mask = f.faint_mask;
            bounds.lower_used_drain = f.used_drain;
            bounds.lower_pp_domain = f.domain;
        }
    }
    for f in &group.upper_frontier {
        if f.h1 >= h1
            && f.h2 <= h2
            && f.val < bounds.upper
            && clean(false, f.faint_mask, f.used_drain, hi_faint, hi_drain)
        {
            bounds.upper = f.val;
            bounds.upper_depth = f.depth;
            bounds.upper_faint_mask = f.faint_mask;
            bounds.upper_used_drain = f.used_drain;
            bounds.upper_pp_domain = f.domain;
        }
    }
}

pub(super) fn query_nd(group: &MonotoneGroup, vec: &[i16], bounds: &mut Bounds, req: Req) {
    let (lo_faint, lo_drain, hi_faint, hi_drain) = req;
    for f in &group.lower_frontier_nd {
        if f.val > bounds.lower
            && vec_dominates(vec, &f.vec)
            && clean(true, f.faint_mask, f.used_drain, lo_faint, lo_drain)
        {
            bounds.lower = f.val;
            bounds.lower_depth = f.depth;
            bounds.lower_faint_mask = f.faint_mask;
            bounds.lower_used_drain = f.used_drain;
            bounds.lower_pp_domain = f.domain;
        }
    }
    for f in &group.upper_frontier_nd {
        if f.val < bounds.upper
            && vec_dominates(&f.vec, vec)
            && clean(false, f.faint_mask, f.used_drain, hi_faint, hi_drain)
        {
            bounds.upper = f.val;
            bounds.upper_depth = f.depth;
            bounds.upper_faint_mask = f.faint_mask;
            bounds.upper_used_drain = f.used_drain;
            bounds.upper_pp_domain = f.domain;
        }
    }
}
