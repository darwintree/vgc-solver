//! Sorted joint witness insertion and subscriber notification dispatch.
//!
//! Lower witnesses stay sorted descending by `val` (ascending `depth` on ties)
//! and upper witnesses ascending by `val` (ascending `depth` on ties), enabling
//! early-exit dominance checks, O(1) weakest lookup, and suffix-only pruning.

use super::budget::{Budget, LIVE_WATCHERS};

use crate::solver::arena::{BoundSnapshot, ChunkedArena, NodeId, EPSILON, MAX_JOINT_WITNESSES};
use crate::solver::dominance::{LazyWakeEvent, PropagationOutput};

use super::super::{
    joint_lower_witness_dominates, joint_transfer_lower_mask, joint_transfer_upper_mask,
    joint_upper_witness_dominates,
};
use super::{
    joint_lower_witness_dominates_eps, joint_upper_witness_dominates_eps, JointGroup,
    JointGroupView, JointLazyWatcher, JointWitness,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Lower,
    Upper,
}

impl Side {
    #[inline]
    fn dominates_eps(
        self,
        e: &JointWitness,
        c: &JointWitness,
        v: &JointGroupView,
        eps: f64,
    ) -> bool {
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
    pub(crate) fn transfer_mask(
        self,
        w: &JointWitness,
        vec: &[i16],
        pp: &crate::solver::pp_domain::PpVector,
        v: &JointGroupView,
    ) -> Option<u16> {
        match self {
            Self::Lower => joint_transfer_lower_mask(w, vec, pp, v),
            Self::Upper => joint_transfer_upper_mask(w, vec, pp, v),
        }
    }

    #[inline]
    pub(crate) fn improves(self, cand: f64, cur: f64, eps: f64) -> bool {
        if self == Self::Lower {
            cand > cur + eps
        } else {
            cand < cur - eps
        }
    }

    #[inline]
    pub(crate) fn outside(self, cand: &[i16], env: &[i16]) -> bool {
        if self == Self::Lower {
            cand.iter().zip(env.iter()).any(|(&c, &m)| c > m)
        } else {
            cand.iter().zip(env.iter()).any(|(&c, &m)| c < m)
        }
    }

    #[inline]
    fn could_dominate_cand(self, w_val: f64, cand_val: f64, delta: f64) -> bool {
        if self == Self::Lower {
            w_val >= cand_val - delta
        } else {
            w_val <= cand_val + delta
        }
    }

    #[inline]
    fn strictly_better_than_cand(self, w_val: f64, cand_val: f64) -> bool {
        if self == Self::Lower {
            w_val > cand_val + EPSILON
        } else {
            w_val < cand_val - EPSILON
        }
    }

    #[inline]
    fn ranks_before(self, a: &JointWitness, b: &JointWitness) -> bool {
        if self == Self::Lower {
            a.val > b.val || (a.val == b.val && a.depth <= b.depth)
        } else {
            a.val < b.val || (a.val == b.val && a.depth <= b.depth)
        }
    }
}

#[inline]
pub(crate) fn clean_req(w: &JointLazyWatcher, mask: u16, drain: bool) -> bool {
    !crate::solver::arena::faint_req_violated(w.kind == 1, mask, w.req_no_faint_mask)
        && (!w.req_no_drain || !drain)
}

#[inline]
pub(crate) fn emit_wake(
    side: Side,
    wakes: &mut Vec<LazyWakeEvent>,
    w: &JointLazyWatcher,
    val: f64,
    depth: u16,
    mask: u16,
    cand: &JointWitness,
) {
    let payload = Some((val, depth, mask, cand.used_drain, cand.domain));
    wakes.push(LazyWakeEvent {
        parent: w.parent,
        group_id: w.group_id,
        outcome_idx: w.outcome_idx,
        kind: w.kind,
        lower: if side == Side::Lower { payload } else { None },
        upper: if side == Side::Upper { payload } else { None },
    });
}

pub(super) fn would_insert(
    side: Side,
    witnesses: &[JointWitness],
    cand: &JointWitness,
    view: &JointGroupView,
    delta: f64,
) -> bool {
    for w in witnesses {
        if !side.could_dominate_cand(w.val, cand.val, delta) {
            break;
        }
        if side.dominates_eps(w, cand, view, delta) {
            return false;
        }
    }
    if witnesses.len() < MAX_JOINT_WITNESSES {
        return true;
    }
    if let Some(weak) = witnesses.last() {
        if side.improves(cand.val, weak.val, delta)
            || ((cand.val - weak.val).abs() <= EPSILON && cand.depth < weak.depth)
        {
            return true;
        }
    }
    let start = witnesses.partition_point(|w| side.strictly_better_than_cand(w.val, cand.val));
    witnesses[start..]
        .iter()
        .any(|w| side.dominates(cand, w, view))
}

pub(super) fn insert(
    side: Side,
    witnesses: &mut Vec<JointWitness>,
    cand: &JointWitness,
    view: &JointGroupView,
    delta: f64,
) -> bool {
    for w in witnesses.iter() {
        if !side.could_dominate_cand(w.val, cand.val, delta) {
            break;
        }
        if side.dominates_eps(w, cand, view, delta) {
            return false;
        }
    }
    let start = witnesses.partition_point(|w| side.strictly_better_than_cand(w.val, cand.val));
    let mut write = start;
    for read in start..witnesses.len() {
        if !side.dominates(cand, &witnesses[read], view) {
            if write != read {
                witnesses.swap(write, read);
            }
            write += 1;
        }
    }
    witnesses.truncate(write);
    if witnesses.len() >= MAX_JOINT_WITNESSES {
        let Some(weak) = witnesses.last() else {
            return false;
        };
        let beats_weak = side.improves(cand.val, weak.val, delta)
            || ((cand.val - weak.val).abs() <= EPSILON && cand.depth < weak.depth);
        if !beats_weak {
            return false;
        }
        witnesses.pop();
    }
    let pos = witnesses.partition_point(|w| side.ranks_before(w, cand));
    witnesses.insert(pos, cand.clone());
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) fn notify_group(
    side: Side,
    arena: &ChunkedArena,
    source_id: NodeId,
    root_id: Option<NodeId>,
    cand: &JointWitness,
    group: &JointGroup,
    lazy_watchers: &Budget<LIVE_WATCHERS>,
    out: &mut PropagationOutput,
    touched: &mut Vec<(NodeId, BoundSnapshot)>,
) {
    if group.active_meta.may_match(side, cand.val) {
        let mut active = group.active.lock().unwrap_or_else(|e| e.into_inner());
        let before = active.retained();
        active.notify(
            side,
            arena,
            source_id,
            root_id,
            cand,
            &group.view,
            &group.active_meta,
            out,
            touched,
        );
        arena.memory.resize(before, active.retained());
    }
    let mut removed = 0usize;
    if group.concrete_meta.may_match(side, cand.val) {
        let mut concrete = group.concrete.lock().unwrap_or_else(|e| e.into_inner());
        let before = concrete.retained();
        removed += concrete.notify(
            side,
            cand,
            &group.view,
            &group.concrete_meta,
            &mut out.lazy_wakes,
        );
        arena.memory.resize(before, concrete.retained());
    }
    let (corners_lock, corners_meta) = if side == Side::Lower {
        (&group.lower_corners, &group.lower_corners_meta)
    } else {
        (&group.upper_corners, &group.upper_corners_meta)
    };
    if corners_meta.may_match(side, cand.val) {
        let mut corners = corners_lock.lock().unwrap_or_else(|e| e.into_inner());
        let before = corners.retained();
        removed += corners.notify(cand, &group.view, corners_meta, &mut out.lazy_wakes);
        arena.memory.resize(before, corners.retained());
    }
    group.release_watchers(lazy_watchers, removed);
}
