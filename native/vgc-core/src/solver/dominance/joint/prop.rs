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
use super::{extend_max, extend_min, JointGroupView, JointLazyWatcher, JointSubscribers, JointWitness};
use crate::solver::dominance::{LazyWakeEvent, PropagationOutput};

fn clean_req(w: &JointLazyWatcher, mask: u16, drain: bool) -> bool {
    (w.req_no_faint_mask == 0 || (mask & w.req_no_faint_mask) == 0) && (!w.req_no_drain || !drain)
}

#[inline]
fn cand_exceeds_max(cand: &[i16], max_vec: &[i16]) -> bool {
    cand.iter().zip(max_vec.iter()).any(|(&c, &m)| c > m)
}

#[inline]
fn cand_below_min(cand: &[i16], min_vec: &[i16]) -> bool {
    cand.iter().zip(min_vec.iter()).any(|(&c, &m)| c < m)
}

pub(super) fn would_insert_lower(
    witnesses: &[JointWitness],
    cand: &JointWitness,
    view: &JointGroupView,
) -> bool {
    !witnesses
        .iter()
        .any(|w| joint_lower_witness_dominates(w, cand, view))
}

pub(super) fn would_insert_upper(
    witnesses: &[JointWitness],
    cand: &JointWitness,
    view: &JointGroupView,
) -> bool {
    !witnesses
        .iter()
        .any(|w| joint_upper_witness_dominates(w, cand, view))
}

pub(super) fn insert_lower(
    witnesses: &mut Vec<JointWitness>,
    cand: &JointWitness,
    view: &JointGroupView,
) -> bool {
    if witnesses
        .iter()
        .any(|w| joint_lower_witness_dominates(w, cand, view))
    {
        return false;
    }
    witnesses.retain(|w| !joint_lower_witness_dominates(cand, w, view));
    if witnesses.len() < MAX_JOINT_WITNESSES {
        witnesses.push(cand.clone());
        return true;
    }
    let weak = weakest_lower(witnesses);
    let w = &witnesses[weak];
    if cand.val > w.val + EPSILON || ((cand.val - w.val).abs() <= EPSILON && cand.depth < w.depth) {
        witnesses[weak] = cand.clone();
        return true;
    }
    false
}

pub(super) fn insert_upper(
    witnesses: &mut Vec<JointWitness>,
    cand: &JointWitness,
    view: &JointGroupView,
) -> bool {
    if witnesses
        .iter()
        .any(|w| joint_upper_witness_dominates(w, cand, view))
    {
        return false;
    }
    witnesses.retain(|w| !joint_upper_witness_dominates(cand, w, view));
    if witnesses.len() < MAX_JOINT_WITNESSES {
        witnesses.push(cand.clone());
        return true;
    }
    let weak = weakest_upper(witnesses);
    let w = &witnesses[weak];
    if cand.val < w.val - EPSILON || ((cand.val - w.val).abs() <= EPSILON && cand.depth < w.depth) {
        witnesses[weak] = cand.clone();
        return true;
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub(super) fn notify_lower(
    arena: &ChunkedArena,
    source_id: NodeId,
    root_id: Option<NodeId>,
    cand: &JointWitness,
    view: &JointGroupView,
    subs: &mut JointSubscribers,
    out: &mut PropagationOutput,
    touched: &mut Vec<NodeId>,
) {
    subs.active_nodes.retain(|&peer_id| {
        if peer_id == source_id || Some(peer_id) == root_id {
            return arena.get(peer_id).bound.read().width() > 1e-9;
        }
        let peer_node = arena.get(peer_id);
        let peer = peer_node.bound.read();
        if peer.width() <= 1e-9 {
            return false;
        }
        if peer.lower >= cand.val - EPSILON {
            return true;
        }
        let Some(peer_sig) = peer_node.joint_sig.get().and_then(|s| s.as_ref()) else {
            return true;
        };
        let Some(mask) = joint_transfer_lower_mask(cand, &peer_sig.vec, &peer_sig.pp, view) else {
            return true;
        };
        let res = peer_node
            .bound
            .update_lower(cand.val, cand.depth, mask, cand.used_drain);
        if res.lower_improved {
            out.pp_updates += 1;
            out.updated_nodes.push(peer_id);
            touched.push(peer_id);
            return peer_node.bound.read().width() > 1e-9;
        }
        true
    });

    if !subs.concrete_watchers.is_empty()
        && cand.val > subs.min_concrete_lower + EPSILON
        && !cand_exceeds_max(&cand.vec, &subs.concrete_max_vec)
    {
        let mut next_min = DEFAULT_UPPER;
        subs.concrete_max_vec.fill(i16::MIN);
        subs.concrete_min_vec.fill(i16::MAX);
        let mut next_max_u = DEFAULT_LOWER;
        let max_vec = &mut subs.concrete_max_vec;
        let min_vec = &mut subs.concrete_min_vec;
        subs.concrete_watchers.retain_mut(|w| {
            let keep = lower_concrete_watcher(w, cand, view, &mut out.lazy_wakes);
            if keep {
                next_min = next_min.min(w.cached_lower);
                next_max_u = next_max_u.max(w.cached_upper);
                extend_max(max_vec, &w.vec);
                extend_min(min_vec, &w.vec);
            }
            keep
        });
        subs.min_concrete_lower = next_min;
        subs.max_concrete_upper = next_max_u;
    }

    if !subs.lower_watchers.is_empty()
        && cand.val > subs.min_lower_only + EPSILON
        && !cand_exceeds_max(&cand.vec, &subs.lower_max_vec)
    {
        let mut next_min = DEFAULT_UPPER;
        subs.lower_max_vec.fill(i16::MIN);
        let max_vec = &mut subs.lower_max_vec;
        subs.lower_watchers.retain_mut(|w| {
            let (keep, eff_lo) = lower_corner_watcher(w, cand, view, &mut out.lazy_wakes);
            if keep {
                next_min = next_min.min(eff_lo);
                extend_max(max_vec, &w.vec);
            }
            keep
        });
        subs.min_lower_only = next_min;
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn notify_upper(
    arena: &ChunkedArena,
    source_id: NodeId,
    root_id: Option<NodeId>,
    cand: &JointWitness,
    view: &JointGroupView,
    subs: &mut JointSubscribers,
    out: &mut PropagationOutput,
    touched: &mut Vec<NodeId>,
) {
    subs.active_nodes.retain(|&peer_id| {
        if peer_id == source_id || Some(peer_id) == root_id {
            return arena.get(peer_id).bound.read().width() > 1e-9;
        }
        let peer_node = arena.get(peer_id);
        let peer = peer_node.bound.read();
        if peer.width() <= 1e-9 {
            return false;
        }
        if peer.upper <= cand.val + EPSILON {
            return true;
        }
        let Some(peer_sig) = peer_node.joint_sig.get().and_then(|s| s.as_ref()) else {
            return true;
        };
        let Some(mask) = joint_transfer_upper_mask(cand, &peer_sig.vec, &peer_sig.pp, view) else {
            return true;
        };
        let res = peer_node
            .bound
            .update_upper(cand.val, cand.depth, mask, cand.used_drain);
        if res.upper_improved {
            out.pp_updates += 1;
            out.updated_nodes.push(peer_id);
            touched.push(peer_id);
            return peer_node.bound.read().width() > 1e-9;
        }
        true
    });

    if !subs.concrete_watchers.is_empty()
        && cand.val < subs.max_concrete_upper - EPSILON
        && !cand_below_min(&cand.vec, &subs.concrete_min_vec)
    {
        let mut next_max = DEFAULT_LOWER;
        let mut next_min_l = DEFAULT_UPPER;
        subs.concrete_max_vec.fill(i16::MIN);
        subs.concrete_min_vec.fill(i16::MAX);
        let max_vec = &mut subs.concrete_max_vec;
        let min_vec = &mut subs.concrete_min_vec;
        subs.concrete_watchers.retain_mut(|w| {
            let keep = upper_concrete_watcher(w, cand, view, &mut out.lazy_wakes);
            if keep {
                next_max = next_max.max(w.cached_upper);
                next_min_l = next_min_l.min(w.cached_lower);
                extend_max(max_vec, &w.vec);
                extend_min(min_vec, &w.vec);
            }
            keep
        });
        subs.max_concrete_upper = next_max;
        subs.min_concrete_lower = next_min_l;
    }

    if !subs.upper_watchers.is_empty()
        && cand.val < subs.max_upper_only - EPSILON
        && !cand_below_min(&cand.vec, &subs.upper_min_vec)
    {
        let mut next_max = DEFAULT_LOWER;
        subs.upper_min_vec.fill(i16::MAX);
        let min_vec = &mut subs.upper_min_vec;
        subs.upper_watchers.retain_mut(|w| {
            let (keep, eff_hi) = upper_corner_watcher(w, cand, view, &mut out.lazy_wakes);
            if keep {
                next_max = next_max.max(eff_hi);
                extend_min(min_vec, &w.vec);
            }
            keep
        });
        subs.max_upper_only = next_max;
    }
}

fn weakest_lower(witnesses: &[JointWitness]) -> usize {
    let mut weak = 0;
    for (i, w) in witnesses.iter().enumerate().skip(1) {
        let cur = &witnesses[weak];
        if w.val < cur.val - EPSILON || ((w.val - cur.val).abs() <= EPSILON && w.depth > cur.depth)
        {
            weak = i;
        }
    }
    weak
}

fn weakest_upper(witnesses: &[JointWitness]) -> usize {
    let mut weak = 0;
    for (i, w) in witnesses.iter().enumerate().skip(1) {
        let cur = &witnesses[weak];
        if w.val > cur.val + EPSILON || ((w.val - cur.val).abs() <= EPSILON && w.depth > cur.depth)
        {
            weak = i;
        }
    }
    weak
}

fn lower_concrete_watcher(
    w: &mut JointLazyWatcher,
    cand: &JointWitness,
    view: &JointGroupView,
    wakes: &mut Vec<LazyWakeEvent>,
) -> bool {
    if w.cached_upper - w.cached_lower <= 1e-9 {
        return false;
    }
    if w.cached_lower < cand.val - EPSILON {
        if let Some(mask) = joint_transfer_lower_mask(cand, &w.vec, &w.pp, view) {
            let (val, depth) = if cand.val > w.cached_upper {
                (w.cached_upper, cand.depth.max(w.cached_upper_depth))
            } else {
                (cand.val, cand.depth)
            };
            wake_lower(wakes, w, val, depth, mask, cand.used_drain);
            w.cached_lower = val;
            w.cached_lower_depth = depth;
            w.cached_lower_faint = mask;
            w.cached_lower_drain = cand.used_drain;
        }
    }
    w.cached_upper - w.cached_lower > 1e-9
}

fn lower_corner_watcher(
    w: &mut JointLazyWatcher,
    cand: &JointWitness,
    view: &JointGroupView,
    wakes: &mut Vec<LazyWakeEvent>,
) -> (bool, f64) {
    let cur_valid = w.cached_lower > DEFAULT_LOWER + EPSILON
        && (w.req_no_faint_mask == 0 || (w.cached_lower_faint & w.req_no_faint_mask) == 0)
        && (!w.req_no_drain || !w.cached_lower_drain);
    let mut eff = if cur_valid {
        w.cached_lower
    } else {
        DEFAULT_LOWER
    };
    if eff < cand.val - EPSILON {
        if let Some(mask) = joint_transfer_lower_mask(cand, &w.vec, &w.pp, view) {
            if clean_req(w, mask, cand.used_drain) {
                wake_lower(wakes, w, cand.val, cand.depth, mask, cand.used_drain);
                w.cached_lower = cand.val;
                w.cached_lower_depth = cand.depth;
                w.cached_lower_faint = mask;
                w.cached_lower_drain = cand.used_drain;
                eff = cand.val;
            }
        }
    }
    (eff < DEFAULT_UPPER - 1e-9, eff)
}

fn upper_concrete_watcher(
    w: &mut JointLazyWatcher,
    cand: &JointWitness,
    view: &JointGroupView,
    wakes: &mut Vec<LazyWakeEvent>,
) -> bool {
    if w.cached_upper - w.cached_lower <= 1e-9 {
        return false;
    }
    if w.cached_upper > cand.val + EPSILON {
        if let Some(mask) = joint_transfer_upper_mask(cand, &w.vec, &w.pp, view) {
            let (val, depth) = if cand.val < w.cached_lower {
                (w.cached_lower, cand.depth.max(w.cached_lower_depth))
            } else {
                (cand.val, cand.depth)
            };
            wake_upper(wakes, w, val, depth, mask, cand.used_drain);
            w.cached_upper = val;
            w.cached_upper_depth = depth;
            w.cached_upper_faint = mask;
            w.cached_upper_drain = cand.used_drain;
        }
    }
    w.cached_upper - w.cached_lower > 1e-9
}

fn upper_corner_watcher(
    w: &mut JointLazyWatcher,
    cand: &JointWitness,
    view: &JointGroupView,
    wakes: &mut Vec<LazyWakeEvent>,
) -> (bool, f64) {
    let cur_valid = w.cached_upper < DEFAULT_UPPER - EPSILON
        && (w.req_no_faint_mask == 0 || (w.cached_upper_faint & w.req_no_faint_mask) == 0)
        && (!w.req_no_drain || !w.cached_upper_drain);
    let mut eff = if cur_valid {
        w.cached_upper
    } else {
        DEFAULT_UPPER
    };
    if eff > cand.val + EPSILON {
        if let Some(mask) = joint_transfer_upper_mask(cand, &w.vec, &w.pp, view) {
            if clean_req(w, mask, cand.used_drain) {
                wake_upper(wakes, w, cand.val, cand.depth, mask, cand.used_drain);
                w.cached_upper = cand.val;
                w.cached_upper_depth = cand.depth;
                w.cached_upper_faint = mask;
                w.cached_upper_drain = cand.used_drain;
                eff = cand.val;
            }
        }
    }
    (eff > DEFAULT_LOWER + 1e-9, eff)
}

fn wake_lower(
    wakes: &mut Vec<LazyWakeEvent>,
    w: &JointLazyWatcher,
    val: f64,
    depth: u16,
    mask: u16,
    drain: bool,
) {
    wakes.push(LazyWakeEvent {
        parent: w.parent,
        group_id: w.group_id,
        outcome_idx: w.outcome_idx,
        kind: w.kind,
        lower: Some((val, depth, mask, drain)),
        upper: None,
    });
}

fn wake_upper(
    wakes: &mut Vec<LazyWakeEvent>,
    w: &JointLazyWatcher,
    val: f64,
    depth: u16,
    mask: u16,
    drain: bool,
) {
    wakes.push(LazyWakeEvent {
        parent: w.parent,
        group_id: w.group_id,
        outcome_idx: w.outcome_idx,
        kind: w.kind,
        lower: None,
        upper: Some((val, depth, mask, drain)),
    });
}
