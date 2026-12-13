//! 64-way sharded joint HPxPP dominance groups with split witness/subscriber locks.
//!
//! Mirrors the joint group in src/bounded/dominance.ts: Pareto witness sets for
//! lower and upper bounds, active nodes capped and compacted in place, and
//! lazily subscribed watchers that emit wake events from inside the group.
//!
//! Lock discipline:
//! - The shard map RwLock is only held to look up or insert `Arc<JointGroup>`.
//! - `group.witnesses` (RwLock) and `group.subscribers` (Mutex) are never nested.
//! - `register_node` subscribes before reading witnesses, and `propagate` writes
//!   witnesses before notifying subscribers, guaranteeing zero missed wakeups.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use smallvec::SmallVec;

use crate::solver::arena::{
    CellGroupId, ChunkedArena, NodeId, SearchNode, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON,
    MAX_JOINT_ACTIVE_NODES, MAX_JOINT_LAZY_WATCHERS, MAX_PP_PROP_DEPTH,
};
use crate::solver::signatures::{JointGroupKey, JointMonoPpSignature};

use super::{Bounds, PropagationOutput, ShardedMap};

mod prop;
mod transfer;

pub use transfer::{
    joint_lower_witness_dominates, joint_transfer_lower_mask, joint_transfer_upper_mask,
    joint_upper_witness_dominates,
};
pub(crate) use transfer::{joint_lower_witness_dominates_eps, joint_upper_witness_dominates_eps};

/// Immutable group-level part of a joint signature.
#[derive(Debug, Clone)]
pub struct JointGroupView {
    pub sides: SmallVec<[u8; 12]>,
    pub bits: SmallVec<[u16; 12]>,
    pub modes: SmallVec<[u8; 12]>,
    pub max_pp_loss_per_turn: u8,
}

/// One lower or upper witness for a joint group.
#[derive(Debug, Clone)]
pub struct JointWitness {
    pub vec: SmallVec<[i16; 12]>,
    pub pp: SmallVec<[u8; 24]>,
    pub val: f64,
    pub depth: u16,
    pub faint_mask: u16,
    pub used_drain: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct JointLazyWatcher {
    pub parent: NodeId,
    pub group_id: CellGroupId,
    pub outcome_idx: u32,
    pub kind: u8,
    pub req_no_faint_mask: u16,
    pub req_no_drain: bool,
    pub cached_lower: f64,
    pub cached_lower_depth: u16,
    pub cached_lower_faint: u16,
    pub cached_lower_drain: bool,
    pub cached_upper: f64,
    pub cached_upper_depth: u16,
    pub cached_upper_faint: u16,
    pub cached_upper_drain: bool,
    pub vec: SmallVec<[i16; 12]>,
    pub pp: SmallVec<[u8; 24]>,
}

#[derive(Debug, Default)]
pub(crate) struct JointWitnesses {
    pub lower: Vec<JointWitness>,
    pub upper: Vec<JointWitness>,
}

#[derive(Debug, Clone)]
pub(crate) struct ActiveNodeEntry {
    pub id: NodeId,
    pub vec: SmallVec<[i16; 12]>,
    pub pp: SmallVec<[u8; 24]>,
    pub cached_lower: f64,
    pub cached_upper: f64,
}

#[derive(Debug)]
pub(crate) struct JointSubscribers {
    pub active_nodes: Vec<ActiveNodeEntry>,
    pub concrete_watchers: Vec<JointLazyWatcher>,
    pub lower_watchers: Vec<JointLazyWatcher>,
    pub upper_watchers: Vec<JointLazyWatcher>,
    pub min_active_lower: f64,
    pub max_active_upper: f64,
    pub active_max_vec: SmallVec<[i16; 12]>,
    pub active_min_vec: SmallVec<[i16; 12]>,
    pub min_concrete_lower: f64,
    pub max_concrete_upper: f64,
    pub min_lower_only: f64,
    pub max_upper_only: f64,
    pub concrete_max_vec: SmallVec<[i16; 12]>,
    pub concrete_min_vec: SmallVec<[i16; 12]>,
    pub lower_max_vec: SmallVec<[i16; 12]>,
    pub upper_min_vec: SmallVec<[i16; 12]>,
}

impl JointSubscribers {
    fn new(dims: usize) -> Self {
        Self {
            active_nodes: Vec::new(),
            concrete_watchers: Vec::new(),
            lower_watchers: Vec::new(),
            upper_watchers: Vec::new(),
            min_active_lower: DEFAULT_UPPER,
            max_active_upper: DEFAULT_LOWER,
            active_max_vec: SmallVec::from_elem(i16::MIN, dims),
            active_min_vec: SmallVec::from_elem(i16::MAX, dims),
            min_concrete_lower: DEFAULT_UPPER,
            max_concrete_upper: DEFAULT_LOWER,
            min_lower_only: DEFAULT_UPPER,
            max_upper_only: DEFAULT_LOWER,
            concrete_max_vec: SmallVec::from_elem(i16::MIN, dims),
            concrete_min_vec: SmallVec::from_elem(i16::MAX, dims),
            lower_max_vec: SmallVec::from_elem(i16::MIN, dims),
            upper_min_vec: SmallVec::from_elem(i16::MAX, dims),
        }
    }

    #[inline]
    fn total_watchers(&self) -> usize {
        self.concrete_watchers.len() + self.lower_watchers.len() + self.upper_watchers.len()
    }
}

#[derive(Debug)]
pub(crate) struct JointGroup {
    pub view: JointGroupView,
    pub witnesses: RwLock<JointWitnesses>,
    pub subscribers: Mutex<JointSubscribers>,
    pub watcher_count: AtomicUsize,
}

impl JointGroup {
    fn new(sig: &JointMonoPpSignature) -> Self {
        let dims = sig.sides.len();
        Self {
            view: JointGroupView {
                sides: sig.sides.clone(),
                bits: sig.bits.clone(),
                modes: sig.modes.clone(),
                max_pp_loss_per_turn: sig.max_pp_loss_per_turn,
            },
            witnesses: RwLock::new(JointWitnesses::default()),
            subscribers: Mutex::new(JointSubscribers::new(dims)),
            watcher_count: AtomicUsize::new(0),
        }
    }
}

pub(crate) struct JointShardStore {
    groups: ShardedMap<JointGroupKey, Arc<JointGroup>>,
    tight_tol: f64,
    prop_delta: f64,
}

fn signature(node: &SearchNode) -> Option<&JointMonoPpSignature> {
    node.joint_sig.get().and_then(|sig| sig.as_ref())
}

#[inline]
fn extend_max(dst: &mut [i16], src: &[i16]) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        if s > *d {
            *d = s;
        }
    }
}

#[inline]
fn extend_min(dst: &mut [i16], src: &[i16]) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        if s < *d {
            *d = s;
        }
    }
}

impl JointShardStore {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::with_tolerance(0.0)
    }

    pub(crate) fn with_tolerance(tolerance: f64) -> Self {
        let tol = tolerance.max(0.0);
        Self {
            groups: ShardedMap::new(),
            tight_tol: tol,
            prop_delta: (tol * 0.05).clamp(0.0, 0.002),
        }
    }

    #[inline]
    fn get_group(&self, sig: &JointMonoPpSignature) -> Option<Arc<JointGroup>> {
        let map = self.groups.read_hash(sig.group_hash);
        map.get(sig.group_hash, &sig.group_key).cloned()
    }

    fn get_or_create_group(&self, sig: &JointMonoPpSignature) -> Arc<JointGroup> {
        if let Some(group) = self.get_group(sig) {
            return group;
        }
        let mut map = self.groups.write_hash(sig.group_hash);
        map.get_or_insert_with(
            sig.group_hash,
            &sig.group_key,
            || sig.group_key.clone(),
            || Arc::new(JointGroup::new(sig)),
        )
        .clone()
    }

    /// Registers a node, subscribes it, and pulls existing witnesses.
    pub(crate) fn register(
        &self,
        arena: &ChunkedArena,
        root_id: Option<NodeId>,
        node_id: NodeId,
    ) -> bool {
        let node = arena.get(node_id);
        let Some(sig) = signature(node) else {
            return false;
        };
        if sig.vec.is_empty() || sig.pp.is_empty() {
            return false;
        }
        let group = self.get_or_create_group(sig);
        if group.view.sides.len() != sig.vec.len() {
            return false;
        }
        let _ = node.joint_group.set(Arc::clone(&group));
        let is_root = Some(node_id) == root_id;
        if !is_root {
            let mut subs = group.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            if subs.active_nodes.iter().any(|e| e.id == node_id) {
                return false;
            }
            let init_snap = node.bound.read();
            if init_snap.width() > 1e-9 {
                compact_active(&mut subs, arena);
                if subs.active_nodes.len() < MAX_JOINT_ACTIVE_NODES {
                    subs.min_active_lower = subs.min_active_lower.min(init_snap.lower);
                    subs.max_active_upper = subs.max_active_upper.max(init_snap.upper);
                    extend_max(&mut subs.active_max_vec, &sig.vec);
                    extend_min(&mut subs.active_min_vec, &sig.vec);
                    subs.active_nodes.push(ActiveNodeEntry {
                        id: node_id,
                        vec: sig.vec.clone(),
                        pp: sig.pp.clone(),
                        cached_lower: init_snap.lower,
                        cached_upper: init_snap.upper,
                    });
                }
            }
        }
        if is_root {
            return true;
        }
        let snap = node.bound.read();
        let mut next = snap;
        {
            let witnesses = group.witnesses.read().unwrap_or_else(|e| e.into_inner());
            for w in &witnesses.lower {
                if w.val <= next.lower + EPSILON {
                    continue;
                }
                if let Some(mask) = joint_transfer_lower_mask(w, &sig.vec, &sig.pp, &group.view) {
                    if w.val > next.upper {
                        next.lower = next.upper;
                        next.lower_depth = w.depth.max(next.upper_depth);
                    } else {
                        next.lower = w.val;
                        next.lower_depth = w.depth;
                    }
                    next.lower_faint_mask = mask;
                    next.lower_used_drain = w.used_drain;
                }
            }
            for w in &witnesses.upper {
                if w.val >= next.upper - EPSILON {
                    continue;
                }
                if let Some(mask) = joint_transfer_upper_mask(w, &sig.vec, &sig.pp, &group.view) {
                    if w.val < next.lower {
                        next.upper = next.lower;
                        next.upper_depth = w.depth.max(next.lower_depth);
                    } else {
                        next.upper = w.val;
                        next.upper_depth = w.depth;
                    }
                    next.upper_faint_mask = mask;
                    next.upper_used_drain = w.used_drain;
                }
            }
        }
        if next.lower > snap.lower + EPSILON || next.upper < snap.upper - EPSILON {
            node.bound.write_monotone(
                Some((
                    next.lower,
                    next.lower_depth,
                    next.lower_faint_mask,
                    next.lower_used_drain,
                )),
                Some((
                    next.upper,
                    next.upper_depth,
                    next.upper_faint_mask,
                    next.upper_used_drain,
                )),
                false,
            );
        }
        true
    }

    /// Subscribes one lazy outcome to joint witness improvements.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_lazy_watcher(
        &self,
        sig: &JointMonoPpSignature,
        parent: NodeId,
        group_id: CellGroupId,
        outcome_idx: u32,
        kind: u8,
        req_no_faint_mask: u16,
        req_no_drain: bool,
        init_lower: f64,
        init_upper: f64,
    ) -> bool {
        let alive = match kind {
            0 => init_upper - init_lower > 1e-9,
            1 => init_lower < DEFAULT_UPPER - 1e-9,
            _ => init_upper > DEFAULT_LOWER + 1e-9,
        };
        if !alive {
            return false;
        }
        let group = self.get_or_create_group(sig);
        if group.view.sides.len() != sig.vec.len()
            || group.watcher_count.load(Ordering::Relaxed) >= MAX_JOINT_LAZY_WATCHERS
        {
            return false;
        }
        let mut subs = group.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        if subs.total_watchers() >= MAX_JOINT_LAZY_WATCHERS {
            group
                .watcher_count
                .store(subs.total_watchers(), Ordering::Relaxed);
            return false;
        }
        let watcher = JointLazyWatcher {
            parent,
            group_id,
            outcome_idx,
            kind,
            req_no_faint_mask,
            req_no_drain,
            cached_lower: init_lower,
            cached_lower_depth: 0,
            cached_lower_faint: 0,
            cached_lower_drain: false,
            cached_upper: init_upper,
            cached_upper_depth: 0,
            cached_upper_faint: 0,
            cached_upper_drain: false,
            vec: sig.vec.clone(),
            pp: sig.pp.clone(),
        };
        match kind {
            0 => {
                subs.min_concrete_lower = subs.min_concrete_lower.min(init_lower);
                subs.max_concrete_upper = subs.max_concrete_upper.max(init_upper);
                extend_max(&mut subs.concrete_max_vec, &sig.vec);
                extend_min(&mut subs.concrete_min_vec, &sig.vec);
                subs.concrete_watchers.push(watcher);
            }
            1 => {
                subs.min_lower_only = subs.min_lower_only.min(init_lower);
                extend_max(&mut subs.lower_max_vec, &sig.vec);
                subs.lower_watchers.push(watcher);
            }
            _ => {
                subs.max_upper_only = subs.max_upper_only.max(init_upper);
                extend_min(&mut subs.upper_min_vec, &sig.vec);
                subs.upper_watchers.push(watcher);
            }
        }
        group
            .watcher_count
            .store(subs.total_watchers(), Ordering::Relaxed);
        true
    }

    /// Pushes a source node's bounds into witnesses, active peers and watchers.
    pub(crate) fn propagate(
        &self,
        arena: &ChunkedArena,
        source_id: NodeId,
        root_id: Option<NodeId>,
        out: &mut PropagationOutput,
    ) -> Vec<NodeId> {
        let source = arena.get(source_id);
        let Some(sig) = signature(source) else {
            return Vec::new();
        };
        let snap = source.bound.read();
        let can_lower = snap.lower > DEFAULT_LOWER + EPSILON
            && snap.lower_depth > 0
            && snap.lower_depth <= MAX_PP_PROP_DEPTH;
        let can_upper = snap.upper < DEFAULT_UPPER - EPSILON
            && snap.upper_depth > 0
            && snap.upper_depth <= MAX_PP_PROP_DEPTH;
        if !can_lower && !can_upper {
            return Vec::new();
        }
        let fetched;
        let group: &JointGroup = match source.joint_group.get() {
            Some(g) => g,
            None => {
                let Some(g) = self.get_group(sig) else {
                    return Vec::new();
                };
                fetched = g;
                &fetched
            }
        };
        let lower_cand = can_lower.then(|| JointWitness {
            vec: sig.vec.clone(),
            pp: sig.pp.clone(),
            val: snap.lower,
            depth: snap.lower_depth,
            faint_mask: snap.lower_faint_mask,
            used_drain: snap.lower_used_drain,
        });
        let upper_cand = can_upper.then(|| JointWitness {
            vec: sig.vec.clone(),
            pp: sig.pp.clone(),
            val: snap.upper,
            depth: snap.upper_depth,
            faint_mask: snap.upper_faint_mask,
            used_drain: snap.upper_used_drain,
        });

        let delta = if snap.width() <= self.tight_tol + EPSILON {
            EPSILON
        } else {
            self.prop_delta.max(EPSILON)
        };
        // Fast read-only dominance rejection avoids taking any write/subscriber locks.
        let (try_lower, try_upper) = {
            let witnesses = group.witnesses.read().unwrap_or_else(|e| e.into_inner());
            let tl = lower_cand.as_ref().is_some_and(|c| {
                prop::would_insert(prop::Side::Lower, &witnesses.lower, c, &group.view, delta)
            });
            let tu = upper_cand.as_ref().is_some_and(|c| {
                prop::would_insert(prop::Side::Upper, &witnesses.upper, c, &group.view, delta)
            });
            (tl, tu)
        };
        if !try_lower && !try_upper {
            return Vec::new();
        }

        let (inserted_lower, inserted_upper) = {
            let mut witnesses = group.witnesses.write().unwrap_or_else(|e| e.into_inner());
            let il = try_lower
                && lower_cand.as_ref().is_some_and(|c| {
                    prop::insert(
                        prop::Side::Lower,
                        &mut witnesses.lower,
                        c,
                        &group.view,
                        delta,
                    )
                });
            let iu = try_upper
                && upper_cand.as_ref().is_some_and(|c| {
                    prop::insert(
                        prop::Side::Upper,
                        &mut witnesses.upper,
                        c,
                        &group.view,
                        delta,
                    )
                });
            (il, iu)
        };
        if !inserted_lower && !inserted_upper {
            return Vec::new();
        }

        let mut touched = Vec::new();
        let mut subs = group.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        if inserted_lower {
            if let Some(cand) = &lower_cand {
                prop::notify(
                    prop::Side::Lower,
                    arena,
                    source_id,
                    root_id,
                    cand,
                    &group.view,
                    &mut subs,
                    out,
                    &mut touched,
                );
            }
        }
        if inserted_upper {
            if let Some(cand) = &upper_cand {
                prop::notify(
                    prop::Side::Upper,
                    arena,
                    source_id,
                    root_id,
                    cand,
                    &group.view,
                    &mut subs,
                    out,
                    &mut touched,
                );
            }
        }
        group
            .watcher_count
            .store(subs.total_watchers(), Ordering::Relaxed);
        touched
    }

    /// Read-only joint witness lookup for an unmaterialized state.
    pub(crate) fn query(
        &self,
        sig: &JointMonoPpSignature,
        bounds: &mut Bounds,
        req: (u16, bool, u16, bool),
    ) {
        let (lo_faint, lo_drain, hi_faint, hi_drain) = req;
        let Some(group) = self.get_group(sig) else {
            return;
        };
        if group.view.sides.len() != sig.vec.len() {
            return;
        }
        let witnesses = group.witnesses.read().unwrap_or_else(|e| e.into_inner());
        for w in &witnesses.lower {
            if w.val <= bounds.lower + EPSILON {
                continue;
            }
            if let Some(mask) = joint_transfer_lower_mask(w, &sig.vec, &sig.pp, &group.view) {
                if !crate::solver::dominance::clean(mask, w.used_drain, lo_faint, lo_drain) {
                    continue;
                }
                bounds.lower = w.val.min(bounds.upper);
                bounds.lower_depth = w.depth;
                bounds.lower_faint_mask = mask;
                bounds.lower_used_drain = w.used_drain;
            }
        }
        for w in &witnesses.upper {
            if w.val >= bounds.upper - EPSILON {
                continue;
            }
            if let Some(mask) = joint_transfer_upper_mask(w, &sig.vec, &sig.pp, &group.view) {
                if !crate::solver::dominance::clean(mask, w.used_drain, hi_faint, hi_drain) {
                    continue;
                }
                bounds.upper = w.val.max(bounds.lower);
                bounds.upper_depth = w.depth;
                bounds.upper_faint_mask = mask;
                bounds.upper_used_drain = w.used_drain;
            }
        }
        bounds.clamp();
    }
}

fn compact_active(subs: &mut JointSubscribers, arena: &ChunkedArena) {
    if subs.active_nodes.len() < MAX_JOINT_ACTIVE_NODES {
        return;
    }
    let mut next_min_l = DEFAULT_UPPER;
    let mut next_max_u = DEFAULT_LOWER;
    subs.active_max_vec.fill(i16::MIN);
    subs.active_min_vec.fill(i16::MAX);
    let max_vec = &mut subs.active_max_vec;
    let min_vec = &mut subs.active_min_vec;
    subs.active_nodes.retain_mut(|e| {
        let snap = arena.get(e.id).bound.read();
        e.cached_lower = snap.lower;
        e.cached_upper = snap.upper;
        let keep = snap.width() > 1e-9;
        if keep {
            next_min_l = next_min_l.min(e.cached_lower);
            next_max_u = next_max_u.max(e.cached_upper);
            extend_max(max_vec, &e.vec);
            extend_min(min_vec, &e.vec);
        }
        keep
    });
    subs.min_active_lower = next_min_l;
    subs.max_active_upper = next_max_u;
}
