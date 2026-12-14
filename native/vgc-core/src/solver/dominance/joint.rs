//! 64-way sharded joint HPxPP dominance groups with split witness and
//! four-way subscriber locks (`active`, `concrete`, `lower_corners`, `upper_corners`).
//!
//! Lock discipline:
//! - The shard map RwLock is only held to look up or insert `Arc<JointGroup>`.
//! - `group.witnesses` (RwLock) and the four subscriber Mutexes are never nested.
//! - `register_node` subscribes (and publishes atomic envelopes) before reading
//!   witnesses, while `propagate` writes witnesses before checking atomic envelopes
//!   and notifying subscribers, guaranteeing zero missed wakeups.

use crate::solver::pp_domain::{CanonicalPpDomain, PpDomainId, PpVector};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use smallvec::SmallVec;

use crate::solver::arena::{
    BoundSnapshot, CellGroupId, ChunkedArena, NodeId, SearchNode, DEFAULT_LOWER, DEFAULT_UPPER,
    EPSILON, MAX_JOINT_LAZY_WATCHERS,
};
use crate::solver::signatures::{JointGroupKey, JointMonoPpSignature};

use super::{Bounds, PropagationOutput, ShardedMap};

mod budget;
mod filters;
mod prop;
mod subs;
mod transfer;

pub use transfer::{
    joint_lower_witness_dominates, joint_transfer_lower_mask, joint_transfer_upper_mask,
    joint_upper_witness_dominates,
};
pub(crate) use transfer::{joint_lower_witness_dominates_eps, joint_upper_witness_dominates_eps};

use budget::{Budget, LAZY_GROUPS, LIVE_WATCHERS};
use filters::{CornerAtomics, SubAtomics};
use prop::Side;
use subs::{ActiveSubList, ConcreteWatchList, CornerWatchList};

/// Immutable group-level part of a joint signature.
#[derive(Debug, Clone)]
pub struct JointGroupView {
    pub sides: SmallVec<[u8; 12]>,
    pub bits: SmallVec<[u16; 12]>,
    pub modes: SmallVec<[u8; 12]>,
}

/// One lower or upper witness for a joint group.
#[derive(Debug, Clone)]
pub struct JointWitness {
    pub vec: SmallVec<[i16; 12]>,
    pub domain: PpDomainId,
    // Decoded once when published. None means bucket-universal.
    pub coverage: Option<CanonicalPpDomain>,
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
    pub pp: PpVector,
}

#[derive(Debug, Default)]
pub(crate) struct JointWitnesses {
    pub lower: Vec<JointWitness>,
    pub upper: Vec<JointWitness>,
}

#[derive(Debug)]
pub(crate) struct JointGroup {
    pub view: JointGroupView,
    pub witnesses: RwLock<JointWitnesses>,
    pub active: Mutex<ActiveSubList>,
    pub active_meta: SubAtomics,
    pub concrete: Mutex<ConcreteWatchList>,
    pub concrete_meta: SubAtomics,
    pub lower_corners: Mutex<CornerWatchList>,
    pub lower_corners_meta: CornerAtomics,
    pub upper_corners: Mutex<CornerWatchList>,
    pub upper_corners_meta: CornerAtomics,
    watcher_count: Budget<MAX_JOINT_LAZY_WATCHERS>,
    lazy_only: AtomicBool,
    sweep_backoff: AtomicU32,
    sweeping: AtomicBool,
}

impl JointGroup {
    fn release_watchers(&self, global: &Budget<LIVE_WATCHERS>, removed: usize) {
        if removed > 0 {
            self.watcher_count.release(removed);
            global.release(removed);
        }
    }

    fn new(sig: &JointMonoPpSignature, lazy_only: bool) -> Self {
        let dims = sig.sides.len();
        Self {
            view: JointGroupView {
                sides: sig.sides.clone(),
                bits: sig.bits.clone(),
                modes: sig.modes.clone(),
            },
            witnesses: RwLock::new(JointWitnesses::default()),
            active: Mutex::new(ActiveSubList::new(dims)),
            active_meta: SubAtomics::new(),
            concrete: Mutex::new(ConcreteWatchList::new(dims)),
            concrete_meta: SubAtomics::new(),
            lower_corners: Mutex::new(CornerWatchList::new(Side::Lower, dims)),
            lower_corners_meta: CornerAtomics::new(Side::Lower),
            upper_corners: Mutex::new(CornerWatchList::new(Side::Upper, dims)),
            upper_corners_meta: CornerAtomics::new(Side::Upper),
            watcher_count: Budget::default(),
            lazy_only: AtomicBool::new(lazy_only),
            sweep_backoff: AtomicU32::new(0),
            sweeping: AtomicBool::new(false),
        }
    }
}

pub(crate) struct JointShardStore {
    groups: ShardedMap<JointGroupKey, Arc<JointGroup>>,
    lazy_groups: Budget<LAZY_GROUPS>,
    lazy_watchers: Budget<LIVE_WATCHERS>,
    tight_tol: f64,
    prop_delta: f64,
}

fn signature(node: &SearchNode) -> Option<&JointMonoPpSignature> {
    node.joint_sig.get().and_then(|sig| sig.as_ref())
}

#[inline]
pub(super) fn extend_max(dst: &mut [i16], src: &[i16]) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        if s > *d {
            *d = s;
        }
    }
}

#[inline]
pub(super) fn extend_min(dst: &mut [i16], src: &[i16]) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        if s < *d {
            *d = s;
        }
    }
}

impl JointShardStore {
    pub(crate) fn heap_bytes(
        &self,
        counts: &mut crate::solver::memory_report::MemoryCounts,
    ) -> usize {
        use crate::solver::memory_report::{spill, state_bytes, vec_bytes};
        counts.joint_lazy_only_groups = self.lazy_groups.used();
        let bytes = self.groups.heap_bytes(
            |key| state_bytes(&key.state),
            |group| {
                counts.joint_groups += 1;
                let view = &group.view;
                let mut bytes = spill(&view.sides) + spill(&view.bits) + spill(&view.modes);
                {
                    let w = group.witnesses.read().unwrap_or_else(|e| e.into_inner());
                    for list in [&w.lower, &w.upper] {
                        bytes +=
                            vec_bytes(list) + list.iter().map(|x| spill(&x.vec)).sum::<usize>();
                    }
                }
                bytes += group
                    .active
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .heap_bytes();
                bytes += group
                    .concrete
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .heap_bytes(&mut counts.joint_watchers);
                for corners in [&group.lower_corners, &group.upper_corners] {
                    bytes += corners
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .heap_bytes(&mut counts.joint_watchers);
                }
                bytes
            },
        );
        debug_assert_eq!(counts.joint_watchers, self.lazy_watchers.used());
        bytes
    }

    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::with_tolerance(0.0)
    }

    pub(crate) fn with_tolerance(tolerance: f64) -> Self {
        let tol = tolerance.max(0.0);
        Self {
            groups: ShardedMap::new(),
            lazy_groups: Budget::default(),
            lazy_watchers: Budget::default(),
            tight_tol: tol,
            prop_delta: (tol * 0.05).clamp(0.0, 0.002),
        }
    }

    #[inline]
    fn get_group(&self, sig: &JointMonoPpSignature) -> Option<Arc<JointGroup>> {
        let map = self.groups.read_hash(sig.group_hash);
        map.get(sig.group_hash, &sig.group_key).cloned()
    }

    fn get_or_create_group(
        &self,
        sig: &JointMonoPpSignature,
        lazy: bool,
    ) -> Option<Arc<JointGroup>> {
        let group = if let Some(group) = self.get_group(sig) {
            group
        } else {
            let mut map = self.groups.write_hash(sig.group_hash);
            // Recheck under the insertion lock. Only the winning creator pays.
            if let Some(group) = map.get(sig.group_hash, &sig.group_key) {
                group.clone()
            } else {
                if lazy && !self.lazy_groups.reserve() {
                    return None;
                }
                let group = Arc::new(JointGroup::new(sig, lazy));
                map.insert(sig.group_hash, sig.group_key.clone(), group.clone());
                group
            }
        };
        if !lazy && group.lazy_only.swap(false, Ordering::Relaxed) {
            self.lazy_groups.release(1);
        }
        Some(group)
    }

    fn admit_watcher(&self, sig: &JointMonoPpSignature) -> Option<Arc<JointGroup>> {
        if sig.sides.len() != sig.vec.len() || !self.lazy_watchers.reserve() {
            return None;
        }
        let group = self
            .get_or_create_group(sig, true)
            .filter(|g| g.view.sides.len() == sig.vec.len() && g.watcher_count.reserve());
        if group.is_none() {
            self.lazy_watchers.release(1);
        }
        group
    }

    /// Registers a node, subscribes it, and pulls existing witnesses.
    pub(crate) fn register(
        &self,
        arena: &ChunkedArena,
        root_id: Option<NodeId>,
        node_id: NodeId,
    ) -> Option<BoundSnapshot> {
        let node = arena.get(node_id);
        let sig = signature(node)?;
        if sig.vec.is_empty() {
            return None;
        }
        let group = self.get_or_create_group(sig, false)?;
        if group.view.sides.len() != sig.vec.len() {
            return None;
        }
        let _ = node.joint_group.set(Arc::clone(&group));
        let is_root = Some(node_id) == root_id;
        if !is_root {
            let init_snap = node.bound.read();
            let mut active = group.active.lock().unwrap_or_else(|e| e.into_inner());
            if !active.subscribe(
                arena,
                node_id,
                &sig.vec,
                &sig.pp,
                (init_snap.lower, init_snap.upper),
                &group.active_meta,
            ) {
                return None;
            }
        }
        if is_root {
            return Some(node.bound.read());
        }
        let snap = node.bound.read();
        let mut next = snap;
        {
            let witnesses = group.witnesses.read().unwrap_or_else(|e| e.into_inner());
            for w in &witnesses.lower {
                if w.val <= next.lower + EPSILON {
                    break;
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
                    next.lower_pp_domain = w.domain;
                }
            }
            for w in &witnesses.upper {
                if w.val >= next.upper - EPSILON {
                    break;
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
                    next.upper_pp_domain = w.domain;
                }
            }
        }
        if next.lower > snap.lower + EPSILON || next.upper < snap.upper - EPSILON {
            return Some(
                node.bound
                    .write_proofs(
                        Some(&arena.domains),
                        Some(next.endpoint(true)),
                        Some(next.endpoint(false)),
                        false,
                    )
                    .snapshot,
            );
        }
        Some(snap)
    }

    /// Subscribes one lazy outcome to joint witness improvements.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_lazy_watcher(
        &self,
        arena: &ChunkedArena,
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
        let Some(group) = self.admit_watcher(sig).or_else(|| {
            let group = self.get_group(sig)?;
            if group.try_sweep_stale(arena, &self.lazy_watchers) == 0 {
                return None;
            }
            self.admit_watcher(sig)
        }) else {
            return false;
        };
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
            pp: sig.pp,
        };
        match kind {
            0 => {
                let mut concrete = group.concrete.lock().unwrap_or_else(|e| e.into_inner());
                concrete.push(watcher, &group.concrete_meta);
            }
            1 => {
                let mut corners = group
                    .lower_corners
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                corners.push(watcher, &group.lower_corners_meta);
            }
            _ => {
                let mut corners = group
                    .upper_corners
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                corners.push(watcher, &group.upper_corners_meta);
            }
        }
        true
    }

    /// Pushes a source node's bounds into witnesses, active peers and watchers.
    #[cfg(test)]
    pub(crate) fn propagate(
        &self,
        arena: &ChunkedArena,
        source_id: NodeId,
        root_id: Option<NodeId>,
        out: &mut PropagationOutput,
    ) -> Vec<(NodeId, BoundSnapshot)> {
        self.propagate_snapshot(
            arena,
            source_id,
            root_id,
            arena.get(source_id).bound.read(),
            out,
        )
    }

    pub(crate) fn propagate_snapshot(
        &self,
        arena: &ChunkedArena,
        source_id: NodeId,
        root_id: Option<NodeId>,
        snap: BoundSnapshot,
        out: &mut PropagationOutput,
    ) -> Vec<(NodeId, BoundSnapshot)> {
        let source = arena.get(source_id);
        let Some(sig) = signature(source) else {
            return Vec::new();
        };
        let can_lower =
            snap.lower > DEFAULT_LOWER + EPSILON && snap.lower_pp_domain != PpDomainId::SOURCE_ONLY;
        let can_upper =
            snap.upper < DEFAULT_UPPER - EPSILON && snap.upper_pp_domain != PpDomainId::SOURCE_ONLY;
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
            domain: snap.lower_pp_domain,
            coverage: (snap.lower_pp_domain != PpDomainId::UNIVERSAL)
                .then(|| arena.domains.get(snap.lower_pp_domain)),
            val: snap.lower,
            depth: snap.lower_depth,
            faint_mask: snap.lower_faint_mask,
            used_drain: snap.lower_used_drain,
        });
        let upper_cand = can_upper.then(|| JointWitness {
            vec: sig.vec.clone(),
            domain: snap.upper_pp_domain,
            coverage: (snap.upper_pp_domain != PpDomainId::UNIVERSAL)
                .then(|| arena.domains.get(snap.upper_pp_domain)),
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
                prop::would_insert(Side::Lower, &witnesses.lower, c, &group.view, delta)
            });
            let tu = upper_cand.as_ref().is_some_and(|c| {
                prop::would_insert(Side::Upper, &witnesses.upper, c, &group.view, delta)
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
                    prop::insert(Side::Lower, &mut witnesses.lower, c, &group.view, delta)
                });
            let iu = try_upper
                && upper_cand.as_ref().is_some_and(|c| {
                    prop::insert(Side::Upper, &mut witnesses.upper, c, &group.view, delta)
                });
            (il, iu)
        };
        if !inserted_lower && !inserted_upper {
            return Vec::new();
        }

        let mut touched = Vec::new();
        if inserted_lower {
            if let Some(cand) = &lower_cand {
                prop::notify_group(
                    Side::Lower,
                    arena,
                    source_id,
                    root_id,
                    cand,
                    group,
                    &self.lazy_watchers,
                    out,
                    &mut touched,
                );
            }
        }
        if inserted_upper {
            if let Some(cand) = &upper_cand {
                prop::notify_group(
                    Side::Upper,
                    arena,
                    source_id,
                    root_id,
                    cand,
                    group,
                    &self.lazy_watchers,
                    out,
                    &mut touched,
                );
            }
        }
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
                break;
            }
            if let Some(mask) = joint_transfer_lower_mask(w, &sig.vec, &sig.pp, &group.view) {
                if !crate::solver::dominance::clean(true, mask, w.used_drain, lo_faint, lo_drain) {
                    continue;
                }
                bounds.lower = w.val.min(bounds.upper);
                bounds.lower_depth = w.depth;
                bounds.lower_faint_mask = mask;
                bounds.lower_used_drain = w.used_drain;
                bounds.lower_pp_domain = w.domain;
            }
        }
        for w in &witnesses.upper {
            if w.val >= bounds.upper - EPSILON {
                break;
            }
            if let Some(mask) = joint_transfer_upper_mask(w, &sig.vec, &sig.pp, &group.view) {
                if !crate::solver::dominance::clean(false, mask, w.used_drain, hi_faint, hi_drain) {
                    continue;
                }
                bounds.upper = w.val.max(bounds.lower);
                bounds.upper_depth = w.depth;
                bounds.upper_faint_mask = mask;
                bounds.upper_used_drain = w.used_drain;
                bounds.upper_pp_domain = w.domain;
            }
        }
        bounds.clamp();
    }
}
