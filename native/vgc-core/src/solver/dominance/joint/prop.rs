//! Joint witness insertion and lazy watcher wake emission.
//!
//! Witness insertion runs under `group.witnesses` (read-first reject, write only
//! on genuine Pareto additions); peer updates and lazy-watcher scans run under
//! `group.subscribers`. Matrix mutation is deferred outside every group lock.

use crate::solver::arena::{
    ChunkedArena, NodeId, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, MAX_JOINT_WITNESSES,
};

use super::super::{
    joint_lower_witness_dominates, joint_transfer_lower_mask, joint_transfer_upper_mask,
    joint_upper_witness_dominates,
};
use super::{
    extend_max, extend_min, joint_lower_witness_dominates_eps, joint_upper_witness_dominates_eps,
    JointGroupView, JointLazyWatcher, JointSubscribers, JointWitness,
};
use crate::solver::dominance::{LazyWakeEvent, PropagationOutput};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Lower,
    Upper,
}

impl Side {
    #[inline]
    fn dominates_eps(self, e: &JointWitness, c: &JointWitness, v: &JointGroupView, eps: f64) -> bool {
        match self {
            Self::Lower => joint_lower_witness_dominates_eps(e, c, v, eps),
            Self::Upper => joint_upper_witness_dominates_eps(e, c, v, eps),
        }
    }

    #[inline]
    fn dominates(self, e: &JointWitness, c: &JointWitness, v: &JointGroupView) -> bool {
        match self {
            Self::Lower => joint_lower_witness_dominates(e, c, v),
            Self::Upper => joint_upper_witness_dominates(e, c, v),
        }
    }

    #[inline]
    fn transfer_mask(self, w: &JointWitness, vec: &[i16], pp: &[u8], v: &JointGroupView) -> Option<u16> {
        match self {
            Self::Lower => joint_transfer_lower_mask(w, vec, pp, v),
            Self::Upper => joint_transfer_upper_mask(w, vec, pp, v),
        }
    }

    #[inline]
    fn improves(self, cand: f64, cur: f64, eps: f64) -> bool {
        if self == Self::Lower { cand > cur + eps } else { cand < cur - eps }
    }

    #[inline]
    fn outside(self, cand: &[i16], env: &[i16]) -> bool {
        if self == Self::Lower {
            cand.iter().zip(env.iter()).any(|(&c, &m)| c > m)
        } else {
            cand.iter().zip(env.iter()).any(|(&c, &m)| c < m)
        }
    }

    #[inline]
    fn weakest(self, witnesses: &[JointWitness]) -> usize {
        let mut weak = 0;
        for (i, w) in witnesses.iter().enumerate().skip(1) {
            let cur = &witnesses[weak];
            let worse = if self == Self::Lower {
                w.val < cur.val - EPSILON
            } else {
                w.val > cur.val + EPSILON
            };
            if worse || ((w.val - cur.val).abs() <= EPSILON && w.depth > cur.depth) {
                weak = i;
            }
        }
        weak
    }
}

#[inline]
fn clean_req(w: &JointLazyWatcher, mask: u16, drain: bool) -> bool {
    (w.req_no_faint_mask == 0 || (mask & w.req_no_faint_mask) == 0) && (!w.req_no_drain || !drain)
}

pub(super) fn would_insert(
    side: Side,
    witnesses: &[JointWitness],
    cand: &JointWitness,
    view: &JointGroupView,
    delta: f64,
) -> bool {
    if witnesses.iter().any(|w| side.dominates_eps(w, cand, view, delta)) {
        return false;
    }
    if witnesses.len() < MAX_JOINT_WITNESSES
        || witnesses.iter().any(|w| side.dominates(cand, w, view))
    {
        return true;
    }
    let w = &witnesses[side.weakest(witnesses)];
    side.improves(cand.val, w.val, delta)
        || ((cand.val - w.val).abs() <= EPSILON && cand.depth < w.depth)
}

pub(super) fn insert(
    side: Side,
    witnesses: &mut Vec<JointWitness>,
    cand: &JointWitness,
    view: &JointGroupView,
    delta: f64,
) -> bool {
    if witnesses.iter().any(|w| side.dominates_eps(w, cand, view, delta)) {
        return false;
    }
    witnesses.retain(|w| !side.dominates(cand, w, view));
    if witnesses.len() < MAX_JOINT_WITNESSES {
        witnesses.push(cand.clone());
        return true;
    }
    let weak = side.weakest(witnesses);
    let w = &witnesses[weak];
    if side.improves(cand.val, w.val, delta)
        || ((cand.val - w.val).abs() <= EPSILON && cand.depth < w.depth)
    {
        witnesses[weak] = cand.clone();
        return true;
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub(super) fn notify(
    side: Side,
    arena: &ChunkedArena,
    source_id: NodeId,
    root_id: Option<NodeId>,
    cand: &JointWitness,
    view: &JointGroupView,
    subs: &mut JointSubscribers,
    out: &mut PropagationOutput,
    touched: &mut Vec<NodeId>,
) {
    notify_active(side, arena, source_id, root_id, cand, view, subs, out, touched);
    notify_concrete(side, cand, view, subs, &mut out.lazy_wakes);
    notify_corners(side, cand, view, subs, &mut out.lazy_wakes);
}

#[allow(clippy::too_many_arguments)]
fn notify_active(
    side: Side,
    arena: &ChunkedArena,
    source_id: NodeId,
    root_id: Option<NodeId>,
    cand: &JointWitness,
    view: &JointGroupView,
    subs: &mut JointSubscribers,
    out: &mut PropagationOutput,
    touched: &mut Vec<NodeId>,
) {
    let (ext, env) = if side == Side::Lower {
        (subs.min_active_lower, subs.active_max_vec.as_slice())
    } else {
        (subs.max_active_upper, subs.active_min_vec.as_slice())
    };
    if subs.active_nodes.is_empty()
        || !side.improves(cand.val, ext, EPSILON)
        || side.outside(&cand.vec, env)
    {
        return;
    }
    let mut removed = false;
    let mut changed = false;
    subs.active_nodes.retain_mut(|e| {
        let peer_id = e.id;
        if peer_id == source_id || Some(peer_id) == root_id {
            return true;
        }
        let cached = if side == Side::Lower { e.cached_lower } else { e.cached_upper };
        if !side.improves(cand.val, cached, EPSILON) {
            return true;
        }
        let Some(mask) = side.transfer_mask(cand, &e.vec, &e.pp, view) else {
            return true;
        };
        let peer_node = arena.get(peer_id);
        let peer = peer_node.bound.read();
        e.cached_lower = peer.lower;
        e.cached_upper = peer.upper;
        if peer.width() <= 1e-9 {
            removed = true;
            return false;
        }
        let live = if side == Side::Lower { peer.lower } else { peer.upper };
        if !side.improves(cand.val, live, EPSILON) {
            changed = true;
            return true;
        }
        let improved = if side == Side::Lower {
            peer_node.bound.update_lower(cand.val, cand.depth, mask, cand.used_drain).lower_improved
        } else {
            peer_node.bound.update_upper(cand.val, cand.depth, mask, cand.used_drain).upper_improved
        };
        if improved {
            out.pp_updates += 1;
            out.updated_nodes.push(peer_id);
            touched.push(peer_id);
            let after = peer_node.bound.read();
            e.cached_lower = after.lower;
            e.cached_upper = after.upper;
            changed = true;
            if after.width() <= 1e-9 {
                removed = true;
                return false;
            }
        }
        true
    });
    if removed {
        rebuild_active_envelopes(subs);
    } else if changed {
        if side == Side::Lower {
            subs.min_active_lower = subs.active_nodes.iter().fold(DEFAULT_UPPER, |m, e| m.min(e.cached_lower));
        } else {
            subs.max_active_upper = subs.active_nodes.iter().fold(DEFAULT_LOWER, |m, e| m.max(e.cached_upper));
        }
    }
}

fn notify_concrete(
    side: Side,
    cand: &JointWitness,
    view: &JointGroupView,
    subs: &mut JointSubscribers,
    wakes: &mut Vec<LazyWakeEvent>,
) {
    let (ext, env) = if side == Side::Lower {
        (subs.min_concrete_lower, subs.concrete_max_vec.as_slice())
    } else {
        (subs.max_concrete_upper, subs.concrete_min_vec.as_slice())
    };
    if subs.concrete_watchers.is_empty()
        || !side.improves(cand.val, ext, EPSILON)
        || side.outside(&cand.vec, env)
    {
        return;
    }
    let mut removed = false;
    let mut changed = false;
    subs.concrete_watchers.retain_mut(|w| {
        let before = if side == Side::Lower { w.cached_lower } else { w.cached_upper };
        let keep = update_concrete_watcher(side, w, cand, view, wakes);
        let after = if side == Side::Lower { w.cached_lower } else { w.cached_upper };
        if !keep {
            removed = true;
        } else if after != before {
            changed = true;
        }
        keep
    });
    if removed {
        rebuild_concrete_envelopes(subs);
    } else if changed {
        if side == Side::Lower {
            subs.min_concrete_lower = subs.concrete_watchers.iter().fold(DEFAULT_UPPER, |m, w| m.min(w.cached_lower));
        } else {
            subs.max_concrete_upper = subs.concrete_watchers.iter().fold(DEFAULT_LOWER, |m, w| m.max(w.cached_upper));
        }
    }
}

fn notify_corners(
    side: Side,
    cand: &JointWitness,
    view: &JointGroupView,
    subs: &mut JointSubscribers,
    wakes: &mut Vec<LazyWakeEvent>,
) {
    let (watchers, ext, env) = if side == Side::Lower {
        (&mut subs.lower_watchers, &mut subs.min_lower_only, &mut subs.lower_max_vec)
    } else {
        (&mut subs.upper_watchers, &mut subs.max_upper_only, &mut subs.upper_min_vec)
    };
    if watchers.is_empty()
        || !side.improves(cand.val, *ext, EPSILON)
        || side.outside(&cand.vec, env)
    {
        return;
    }
    let mut removed = false;
    let mut next_ext = if side == Side::Lower { DEFAULT_UPPER } else { DEFAULT_LOWER };
    watchers.retain_mut(|w| {
        let (keep, eff) = update_corner_watcher(side, w, cand, view, wakes);
        if keep {
            next_ext = if side == Side::Lower { next_ext.min(eff) } else { next_ext.max(eff) };
        } else {
            removed = true;
        }
        keep
    });
    *ext = next_ext;
    if removed {
        if side == Side::Lower {
            env.fill(i16::MIN);
            for w in watchers.iter() {
                extend_max(env, &w.vec);
            }
        } else {
            env.fill(i16::MAX);
            for w in watchers.iter() {
                extend_min(env, &w.vec);
            }
        }
    }
}

fn update_concrete_watcher(
    side: Side,
    w: &mut JointLazyWatcher,
    cand: &JointWitness,
    view: &JointGroupView,
    wakes: &mut Vec<LazyWakeEvent>,
) -> bool {
    if w.cached_upper - w.cached_lower <= 1e-9 {
        return false;
    }
    let cur = if side == Side::Lower { w.cached_lower } else { w.cached_upper };
    if side.improves(cand.val, cur, EPSILON) {
        if let Some(mask) = side.transfer_mask(cand, &w.vec, &w.pp, view) {
            let (val, depth) = if side == Side::Lower {
                if cand.val > w.cached_upper {
                    (w.cached_upper, cand.depth.max(w.cached_upper_depth))
                } else {
                    (cand.val, cand.depth)
                }
            } else if cand.val < w.cached_lower {
                (w.cached_lower, cand.depth.max(w.cached_lower_depth))
            } else {
                (cand.val, cand.depth)
            };
            emit_wake(side, wakes, w, val, depth, mask, cand.used_drain);
            if side == Side::Lower {
                w.cached_lower = val;
                w.cached_lower_depth = depth;
                w.cached_lower_faint = mask;
                w.cached_lower_drain = cand.used_drain;
            } else {
                w.cached_upper = val;
                w.cached_upper_depth = depth;
                w.cached_upper_faint = mask;
                w.cached_upper_drain = cand.used_drain;
            }
        }
    }
    w.cached_upper - w.cached_lower > 1e-9
}

fn update_corner_watcher(
    side: Side,
    w: &mut JointLazyWatcher,
    cand: &JointWitness,
    view: &JointGroupView,
    wakes: &mut Vec<LazyWakeEvent>,
) -> (bool, f64) {
    let mut eff = if side == Side::Lower {
        if w.cached_lower > DEFAULT_LOWER + EPSILON
            && clean_req(w, w.cached_lower_faint, w.cached_lower_drain)
        {
            w.cached_lower
        } else {
            DEFAULT_LOWER
        }
    } else if w.cached_upper < DEFAULT_UPPER - EPSILON
        && clean_req(w, w.cached_upper_faint, w.cached_upper_drain)
    {
        w.cached_upper
    } else {
        DEFAULT_UPPER
    };
    if side.improves(cand.val, eff, EPSILON) {
        if let Some(mask) = side.transfer_mask(cand, &w.vec, &w.pp, view) {
            if clean_req(w, mask, cand.used_drain) {
                emit_wake(side, wakes, w, cand.val, cand.depth, mask, cand.used_drain);
                if side == Side::Lower {
                    w.cached_lower = cand.val;
                    w.cached_lower_depth = cand.depth;
                    w.cached_lower_faint = mask;
                    w.cached_lower_drain = cand.used_drain;
                } else {
                    w.cached_upper = cand.val;
                    w.cached_upper_depth = cand.depth;
                    w.cached_upper_faint = mask;
                    w.cached_upper_drain = cand.used_drain;
                }
                eff = cand.val;
            }
        }
    }
    let alive = if side == Side::Lower {
        eff < DEFAULT_UPPER - 1e-9
    } else {
        eff > DEFAULT_LOWER + 1e-9
    };
    (alive, eff)
}

fn emit_wake(
    side: Side,
    wakes: &mut Vec<LazyWakeEvent>,
    w: &JointLazyWatcher,
    val: f64,
    depth: u16,
    mask: u16,
    drain: bool,
) {
    let payload = Some((val, depth, mask, drain));
    wakes.push(LazyWakeEvent {
        parent: w.parent,
        group_id: w.group_id,
        outcome_idx: w.outcome_idx,
        kind: w.kind,
        lower: if side == Side::Lower { payload } else { None },
        upper: if side == Side::Upper { payload } else { None },
    });
}

fn rebuild_active_envelopes(subs: &mut JointSubscribers) {
    let (mut min_l, mut max_u) = (DEFAULT_UPPER, DEFAULT_LOWER);
    subs.active_max_vec.fill(i16::MIN);
    subs.active_min_vec.fill(i16::MAX);
    for e in &subs.active_nodes {
        min_l = min_l.min(e.cached_lower);
        max_u = max_u.max(e.cached_upper);
        extend_max(&mut subs.active_max_vec, &e.vec);
        extend_min(&mut subs.active_min_vec, &e.vec);
    }
    subs.min_active_lower = min_l;
    subs.max_active_upper = max_u;
}

fn rebuild_concrete_envelopes(subs: &mut JointSubscribers) {
    let (mut min_l, mut max_u) = (DEFAULT_UPPER, DEFAULT_LOWER);
    subs.concrete_max_vec.fill(i16::MIN);
    subs.concrete_min_vec.fill(i16::MAX);
    for w in &subs.concrete_watchers {
        min_l = min_l.min(w.cached_lower);
        max_u = max_u.max(w.cached_upper);
        extend_max(&mut subs.concrete_max_vec, &w.vec);
        extend_min(&mut subs.concrete_min_vec, &w.vec);
    }
    subs.min_concrete_lower = min_l;
    subs.max_concrete_upper = max_u;
}
