//! 64-way sharded joint HPxPP dominance groups.
//!
//! Mirrors the joint group in src/bounded/dominance.ts: Pareto witness sets for
//! lower and upper bounds, active nodes capped and compacted in place, and
//! lazily subscribed watchers that emit wake events from inside the shard.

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

#[derive(Debug)]
pub(crate) struct JointGroup {
    pub view: JointGroupView,
    pub lower_witnesses: Vec<JointWitness>,
    pub upper_witnesses: Vec<JointWitness>,
    pub active_nodes: Vec<NodeId>,
    pub lazy_watchers: Vec<JointLazyWatcher>,
    /// Conservative lower bound on effective `cached_lower` across `kind ∈ {0, 1}` watchers.
    pub min_lazy_lower: f64,
    /// Conservative upper bound on effective `cached_upper` across `kind ∈ {0, 2}` watchers.
    pub max_lazy_upper: f64,
}

impl JointGroup {
    fn new(sig: &JointMonoPpSignature) -> Self {
        Self {
            view: JointGroupView {
                sides: sig.sides.clone(),
                bits: sig.bits.clone(),
                modes: sig.modes.clone(),
                max_pp_loss_per_turn: sig.max_pp_loss_per_turn,
            },
            lower_witnesses: Vec::new(),
            upper_witnesses: Vec::new(),
            active_nodes: Vec::new(),
            lazy_watchers: Vec::new(),
            min_lazy_lower: DEFAULT_UPPER,
            max_lazy_upper: DEFAULT_LOWER,
        }
    }
}

pub(crate) struct JointShardStore {
    groups: ShardedMap<JointGroupKey, JointGroup>,
}

fn signature(node: &SearchNode) -> Option<&JointMonoPpSignature> {
    node.joint_sig.get().and_then(|sig| sig.as_ref())
}

impl JointShardStore {
    pub(crate) fn new() -> Self {
        Self {
            groups: ShardedMap::new(),
        }
    }

    /// Registers a node, pulls existing witnesses, and joins the active set.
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
        let mut map = self.groups.write_hash(sig.group_hash);
        let group = map.get_or_insert_with(
            sig.group_hash,
            &sig.group_key,
            || sig.group_key.clone(),
            || JointGroup::new(sig),
        );
        if group.view.sides.len() != sig.vec.len() || group.active_nodes.contains(&node_id) {
            return false;
        }
        let snap = node.bound.read();
        let mut next = snap;
        let is_root = Some(node_id) == root_id;
        for w in group.lower_witnesses.iter().filter(|_| !is_root) {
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
        for w in group.upper_witnesses.iter().filter(|_| !is_root) {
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
        let after = node.bound.read();
        if after.upper - after.lower > 1e-9 && Some(node_id) != root_id {
            compact_active(group, arena);
            if group.active_nodes.len() < MAX_JOINT_ACTIVE_NODES {
                group.active_nodes.push(node_id);
            }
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
        let mut map = self.groups.write_hash(sig.group_hash);
        let group = map.get_or_insert_with(
            sig.group_hash,
            &sig.group_key,
            || sig.group_key.clone(),
            || JointGroup::new(sig),
        );
        if group.view.sides.len() != sig.vec.len() {
            return false;
        }
        // Dead watchers are pruned eagerly by `push_lower` / `push_upper`, so a
        // full list contains only live watchers; return in O(1) without scanning.
        if group.lazy_watchers.len() >= MAX_JOINT_LAZY_WATCHERS {
            return false;
        }
        if kind != 2 {
            group.min_lazy_lower = group.min_lazy_lower.min(init_lower);
        }
        if kind != 1 {
            group.max_lazy_upper = group.max_lazy_upper.max(init_upper);
        }
        group.lazy_watchers.push(JointLazyWatcher {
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
        });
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
        let mut map = self.groups.write_hash(sig.group_hash);
        let Some(group) = map.get_mut(sig.group_hash, &sig.group_key) else {
            return Vec::new();
        };
        let mut touched = Vec::new();
        if can_lower {
            let cand = JointWitness {
                vec: sig.vec.clone(),
                pp: sig.pp.clone(),
                val: snap.lower,
                depth: snap.lower_depth,
                faint_mask: snap.lower_faint_mask,
                used_drain: snap.lower_used_drain,
            };
            prop::push_lower(arena, source_id, root_id, &cand, group, out, &mut touched);
        }
        if can_upper {
            let cand = JointWitness {
                vec: sig.vec.clone(),
                pp: sig.pp.clone(),
                val: snap.upper,
                depth: snap.upper_depth,
                faint_mask: snap.upper_faint_mask,
                used_drain: snap.upper_used_drain,
            };
            prop::push_upper(arena, source_id, root_id, &cand, group, out, &mut touched);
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
        let map = self.groups.read_hash(sig.group_hash);
        let Some(group) = map.get(sig.group_hash, &sig.group_key) else {
            return;
        };
        if group.view.sides.len() != sig.vec.len() {
            return;
        }
        for w in &group.lower_witnesses {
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
        for w in &group.upper_witnesses {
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

fn compact_active(group: &mut JointGroup, arena: &ChunkedArena) {
    if group.active_nodes.len() < MAX_JOINT_ACTIVE_NODES {
        return;
    }
    group
        .active_nodes
        .retain(|&id| arena.get(id).bound.read().width() > 1e-9);
}
