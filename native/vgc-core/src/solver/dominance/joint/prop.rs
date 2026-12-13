//! Joint witness insertion and lazy watcher wake emission.
//!
//! Runs under the joint group shard write lock. Only peer `SeqlockBound`
//! updates and queued wake events happen here; matrix mutation is deferred.

use crate::solver::arena::{
    ChunkedArena, NodeId, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, MAX_JOINT_WITNESSES,
};

use super::super::{
    joint_lower_witness_dominates, joint_transfer_lower_mask, joint_transfer_upper_mask,
    joint_upper_witness_dominates,
};
use super::{JointGroup, JointLazyWatcher, JointWitness};
use crate::solver::dominance::{LazyWakeEvent, PropagationOutput};

fn clean_req(w: &JointLazyWatcher, mask: u16, drain: bool) -> bool {
    (w.req_no_faint_mask == 0 || (mask & w.req_no_faint_mask) == 0) && (!w.req_no_drain || !drain)
}

pub(super) fn push_lower(
    arena: &ChunkedArena,
    source_id: NodeId,
    root_id: Option<NodeId>,
    cand: &JointWitness,
    group: &mut JointGroup,
    out: &mut PropagationOutput,
    touched: &mut Vec<NodeId>,
) {
    let dominated = group
        .lower_witnesses
        .iter()
        .any(|w| joint_lower_witness_dominates(w, cand, &group.view));
    if dominated {
        return;
    }
    group
        .lower_witnesses
        .retain(|w| !joint_lower_witness_dominates(cand, w, &group.view));
    if group.lower_witnesses.len() < MAX_JOINT_WITNESSES {
        group.lower_witnesses.push(cand.clone());
    } else {
        let weak = weakest_lower(&group.lower_witnesses);
        let w = &group.lower_witnesses[weak];
        if cand.val > w.val + EPSILON
            || ((cand.val - w.val).abs() <= EPSILON && cand.depth < w.depth)
        {
            group.lower_witnesses[weak] = cand.clone();
        }
    }

    group.active_nodes.retain(|&peer_id| {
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
        let Some(mask) = joint_transfer_lower_mask(cand, &peer_sig.vec, &peer_sig.pp, &group.view)
        else {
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

    if !group.lazy_watchers.is_empty() && cand.val > group.min_lazy_lower + EPSILON {
        let view = &group.view;
        let mut next_min = DEFAULT_UPPER;
        group.lazy_watchers.retain_mut(|w| {
            let (keep, eff_lo) = lower_watcher(w, cand, view, &mut out.lazy_wakes);
            if keep {
                if let Some(lo) = eff_lo {
                    next_min = next_min.min(lo);
                }
            }
            keep
        });
        group.min_lazy_lower = next_min;
    }
}

pub(super) fn push_upper(
    arena: &ChunkedArena,
    source_id: NodeId,
    root_id: Option<NodeId>,
    cand: &JointWitness,
    group: &mut JointGroup,
    out: &mut PropagationOutput,
    touched: &mut Vec<NodeId>,
) {
    let dominated = group
        .upper_witnesses
        .iter()
        .any(|w| joint_upper_witness_dominates(w, cand, &group.view));
    if dominated {
        return;
    }
    group
        .upper_witnesses
        .retain(|w| !joint_upper_witness_dominates(cand, w, &group.view));
    if group.upper_witnesses.len() < MAX_JOINT_WITNESSES {
        group.upper_witnesses.push(cand.clone());
    } else {
        let weak = weakest_upper(&group.upper_witnesses);
        let w = &group.upper_witnesses[weak];
        if cand.val < w.val - EPSILON
            || ((cand.val - w.val).abs() <= EPSILON && cand.depth < w.depth)
        {
            group.upper_witnesses[weak] = cand.clone();
        }
    }

    group.active_nodes.retain(|&peer_id| {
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
        let Some(mask) = joint_transfer_upper_mask(cand, &peer_sig.vec, &peer_sig.pp, &group.view)
        else {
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

    if !group.lazy_watchers.is_empty() && cand.val < group.max_lazy_upper - EPSILON {
        let view = &group.view;
        let mut next_max = DEFAULT_LOWER;
        group.lazy_watchers.retain_mut(|w| {
            let (keep, eff_hi) = upper_watcher(w, cand, view, &mut out.lazy_wakes);
            if keep {
                if let Some(hi) = eff_hi {
                    next_max = next_max.max(hi);
                }
            }
            keep
        });
        group.max_lazy_upper = next_max;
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

fn lower_watcher(
    w: &mut JointLazyWatcher,
    cand: &JointWitness,
    view: &super::JointGroupView,
    wakes: &mut Vec<LazyWakeEvent>,
) -> (bool, Option<f64>) {
    match w.kind {
        0 => {
            let alive = w.cached_upper - w.cached_lower > 1e-9;
            if !alive {
                return (false, None);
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
            (w.cached_upper - w.cached_lower > 1e-9, Some(w.cached_lower))
        }
        1 => {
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
            (eff < DEFAULT_UPPER - 1e-9, Some(eff))
        }
        _ => (true, None),
    }
}

fn upper_watcher(
    w: &mut JointLazyWatcher,
    cand: &JointWitness,
    view: &super::JointGroupView,
    wakes: &mut Vec<LazyWakeEvent>,
) -> (bool, Option<f64>) {
    match w.kind {
        0 => {
            let alive = w.cached_upper - w.cached_lower > 1e-9;
            if !alive {
                return (false, None);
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
            (w.cached_upper - w.cached_lower > 1e-9, Some(w.cached_upper))
        }
        2 => {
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
            (eff > DEFAULT_LOWER + 1e-9, Some(eff))
        }
        _ => (true, None),
    }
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
