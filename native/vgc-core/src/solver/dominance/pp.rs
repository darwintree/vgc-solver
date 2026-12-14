//! 64-way sharded PP-horizon dominance groups.
//!
//! Mirrors the PP group rules in src/bounded/dominance.ts. Two nodes are
//! compatible when their PP vectors agree on every slot that is still above
//! the finite-horizon threshold on both sides.

use std::sync::{Arc, RwLock};

use smallvec::SmallVec;

use crate::context::StaticContext;
use crate::solver::arena::{
    ChunkedArena, NodeId, SearchNode, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, MAX_PP_GROUP_NODES,
    MAX_PP_PROP_DEPTH,
};
use crate::solver::signatures::{MonotoneAnalyzer, PpSignature};
use crate::state::PersistentState;

use super::{clean, Bounds, PropagationOutput, ShardedMap};

/// Two PP vectors are compatible when they only differ above the threshold.
#[inline]
pub fn pp_vectors_compatible(a: &[u8], b: &[u8], threshold: u16) -> bool {
    if a.len() != b.len() {
        return false;
    }
    if threshold >= u8::MAX as u16 {
        return a == b;
    }
    let thr = threshold as u8;
    a.iter()
        .zip(b)
        .all(|(&x, &y)| x == y || (x > thr && y > thr))
}

#[derive(Debug, Clone)]
pub(crate) struct PpNodeEntry {
    pub id: NodeId,
    pub pp: SmallVec<[u8; 24]>,
}

#[derive(Debug)]
pub(crate) struct PpGroup {
    pub nodes: Vec<PpNodeEntry>,
}

pub(crate) struct PpShardStore {
    groups: ShardedMap<PersistentState, Arc<RwLock<PpGroup>>>,
}

fn signature(node: &SearchNode) -> Option<&PpSignature> {
    node.pp_sig.get().and_then(|sig| sig.as_ref())
}

impl PpShardStore {
    pub(crate) fn new() -> Self {
        Self {
            groups: ShardedMap::new(),
        }
    }

    #[inline]
    fn get_group(&self, sig: &PpSignature) -> Option<Arc<RwLock<PpGroup>>> {
        let map = self.groups.read_hash(sig.group_hash);
        map.get(sig.group_hash, &sig.group_key).cloned()
    }

    fn get_or_create_group(&self, sig: &PpSignature) -> Arc<RwLock<PpGroup>> {
        if let Some(group) = self.get_group(sig) {
            return group;
        }
        let mut map = self.groups.write_hash(sig.group_hash);
        map.get_or_insert_with(
            sig.group_hash,
            &sig.group_key,
            || sig.group_key.clone(),
            || Arc::new(RwLock::new(PpGroup { nodes: Vec::new() })),
        )
        .clone()
    }

    /// Registers a node and pulls compatible peer bounds into it.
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
        let group_arc = self.get_or_create_group(sig);
        let _ = node.pp_group.set(Arc::clone(&group_arc));
        let mut group = group_arc.write().unwrap_or_else(|e| e.into_inner());
        if group.nodes.iter().any(|e| e.id == node_id) {
            return false;
        }
        let before = node.bound.read();
        let lost = sig.max_pp_loss_per_turn as u16;
        let is_root = Some(node_id) == root_id;
        for entry in group.nodes.iter().filter(|_| !is_root) {
            let peer_id = entry.id;
            if Some(peer_id) == root_id {
                continue;
            }
            let peer = arena.get(peer_id).bound.read();
            if peer.lower > before.lower + EPSILON
                && peer.lower_depth > 0
                && peer.lower_depth <= MAX_PP_PROP_DEPTH
                && pp_vectors_compatible(&sig.pp, &entry.pp, lost * peer.lower_depth)
            {
                node.bound.update_lower(
                    peer.lower,
                    peer.lower_depth,
                    peer.lower_faint_mask,
                    peer.lower_used_drain,
                );
            }
            if peer.upper < before.upper - EPSILON
                && peer.upper_depth > 0
                && peer.upper_depth <= MAX_PP_PROP_DEPTH
                && pp_vectors_compatible(&sig.pp, &entry.pp, lost * peer.upper_depth)
            {
                node.bound.update_upper(
                    peer.upper,
                    peer.upper_depth,
                    peer.upper_faint_mask,
                    peer.upper_used_drain,
                );
            }
        }
        if group.nodes.len() < MAX_PP_GROUP_NODES {
            group.nodes.push(PpNodeEntry {
                id: node_id,
                pp: sig.pp.clone(),
            });
        }
        true
    }

    /// Pushes a source node's bounds to PP-compatible peers.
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
        let group_arc: &RwLock<PpGroup> = match source.pp_group.get() {
            Some(g) => g,
            None => {
                let Some(g) = self.get_group(sig) else {
                    return Vec::new();
                };
                fetched = g;
                &fetched
            }
        };
        let lost = sig.max_pp_loss_per_turn as u16;
        let lower_thr = lost * snap.lower_depth;
        let upper_thr = lost * snap.upper_depth;
        let group = group_arc.read().unwrap_or_else(|e| e.into_inner());
        if group.nodes.len() <= 1 {
            return Vec::new();
        }
        let mut touched = Vec::new();
        for entry in &group.nodes {
            let peer_id = entry.id;
            if peer_id == source_id || Some(peer_id) == root_id {
                continue;
            }
            let peer_node = arena.get(peer_id);
            let peer = peer_node.bound.read();
            let mut hit = false;
            if can_lower
                && peer.lower < snap.lower - EPSILON
                && pp_vectors_compatible(&sig.pp, &entry.pp, lower_thr)
                && peer_node
                    .bound
                    .update_lower(
                        snap.lower,
                        snap.lower_depth,
                        snap.lower_faint_mask,
                        snap.lower_used_drain,
                    )
                    .lower_improved
            {
                out.pp_updates += 1;
                hit = true;
            }
            if can_upper
                && peer.upper > snap.upper + EPSILON
                && pp_vectors_compatible(&sig.pp, &entry.pp, upper_thr)
                && peer_node
                    .bound
                    .update_upper(
                        snap.upper,
                        snap.upper_depth,
                        snap.upper_faint_mask,
                        snap.upper_used_drain,
                    )
                    .upper_improved
            {
                out.pp_updates += 1;
                hit = true;
            }
            if hit {
                out.updated_nodes.push(peer_id);
                touched.push(peer_id);
            }
        }
        touched
    }

    /// Read-only PP peer lookup for an unmaterialized state, reusing `scratch`
    /// to avoid per-query `PersistentState` heap allocations.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn query(
        &self,
        analyzer: &MonotoneAnalyzer,
        ctx: &StaticContext,
        arena: &ChunkedArena,
        snapshot: &PersistentState,
        bounds: &mut Bounds,
        req: (u16, bool, u16, bool),
        scratch: &mut PersistentState,
    ) {
        if !analyzer.pp_linear_safe || !matches!(snapshot.phase, crate::state::BattlePhase::Turn) {
            return;
        }
        let mut pp: SmallVec<[u8; 24]> = SmallVec::new();
        for s in 0..2 {
            for p in &snapshot.sides[s].pokemon {
                if p.fainted {
                    continue;
                }
                if p.hp_dist.is_some() {
                    return;
                }
                let len = (p.pp_len as usize).min(4);
                for &v in &p.pp[..len] {
                    pp.push(v);
                }
            }
        }
        crate::solver::signatures::canonical_masked_state_into(
            ctx, snapshot, scratch, true, 0, 0, false, false,
        );
        let group_hash = crate::state::fx_hash(scratch);
        let (lo_faint, lo_drain, hi_faint, hi_drain) = req;
        let group_arc = {
            let shard = self.groups.read_hash(group_hash);
            shard.get(group_hash, scratch).cloned()
        };
        let Some(group_arc) = group_arc else {
            return;
        };
        let group = group_arc.read().unwrap_or_else(|e| e.into_inner());
        let lost = analyzer.max_pp_loss_per_turn as u16;
        for entry in &group.nodes {
            let peer = arena.get(entry.id).bound.read();
            if peer.lower > bounds.lower + EPSILON
                && peer.lower_depth > 0
                && peer.lower_depth <= MAX_PP_PROP_DEPTH
                && clean(
                    true,
                    peer.lower_faint_mask,
                    peer.lower_used_drain,
                    lo_faint,
                    lo_drain,
                )
                && pp_vectors_compatible(&pp, &entry.pp, lost * peer.lower_depth)
            {
                bounds.lower = peer.lower.min(bounds.upper);
                bounds.lower_depth = peer.lower_depth;
                bounds.lower_faint_mask = peer.lower_faint_mask;
                bounds.lower_used_drain = peer.lower_used_drain;
            }
            if peer.upper < bounds.upper - EPSILON
                && peer.upper_depth > 0
                && peer.upper_depth <= MAX_PP_PROP_DEPTH
                && clean(
                    false,
                    peer.upper_faint_mask,
                    peer.upper_used_drain,
                    hi_faint,
                    hi_drain,
                )
                && pp_vectors_compatible(&pp, &entry.pp, lost * peer.upper_depth)
            {
                bounds.upper = peer.upper.max(bounds.lower);
                bounds.upper_depth = peer.upper_depth;
                bounds.upper_faint_mask = peer.upper_faint_mask;
                bounds.upper_used_drain = peer.upper_used_drain;
            }
        }
        bounds.clamp();
    }
}
