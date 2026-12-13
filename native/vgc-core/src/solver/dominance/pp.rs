//! 64-way sharded PP-horizon dominance groups.
//!
//! Mirrors the PP group rules in src/bounded/dominance.ts. Two nodes are
//! compatible when their PP vectors agree on every slot that is still above
//! the finite-horizon threshold on both sides.

use crate::context::StaticContext;
use crate::solver::arena::{
    ChunkedArena, NodeId, SearchNode, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, MAX_PP_GROUP_NODES,
    MAX_PP_PROP_DEPTH,
};
use crate::solver::signatures::{MonotoneAnalyzer, PpSignature};
use crate::state::PersistentState;

use super::{clean, Bounds, PropagationOutput, ShardedMap};

/// Two PP vectors are compatible when they only differ above the threshold.
pub fn pp_vectors_compatible(a: &[u8], b: &[u8], threshold: u16) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b)
        .all(|(&x, &y)| x == y || (x as u16 > threshold && y as u16 > threshold))
}

#[derive(Debug)]
pub(crate) struct PpGroup {
    pub nodes: Vec<NodeId>,
}

pub(crate) struct PpShardStore {
    groups: ShardedMap<PersistentState, PpGroup>,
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
        let mut map = self.groups.write_hash(sig.group_hash);
        let group = map.get_or_insert_with(
            sig.group_hash,
            &sig.group_key,
            || sig.group_key.clone(),
            || PpGroup { nodes: Vec::new() },
        );
        if group.nodes.contains(&node_id) {
            return false;
        }
        let before = node.bound.read();
        let lost = sig.max_pp_loss_per_turn as u16;
        let is_root = Some(node_id) == root_id;
        for &peer_id in group.nodes.iter().filter(|_| !is_root) {
            if Some(peer_id) == root_id {
                continue;
            }
            let peer_node = arena.get(peer_id);
            let Some(peer_sig) = signature(peer_node) else {
                continue;
            };
            let peer = peer_node.bound.read();
            if peer.lower > before.lower + EPSILON
                && peer.lower_depth > 0
                && peer.lower_depth <= MAX_PP_PROP_DEPTH
                && pp_vectors_compatible(&sig.pp, &peer_sig.pp, lost * peer.lower_depth)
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
                && pp_vectors_compatible(&sig.pp, &peer_sig.pp, lost * peer.upper_depth)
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
            group.nodes.push(node_id);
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
        let lost = sig.max_pp_loss_per_turn as u16;
        let lower_thr = lost * snap.lower_depth;
        let upper_thr = lost * snap.upper_depth;
        let mut map = self.groups.write_hash(sig.group_hash);
        let Some(group) = map.get_mut(sig.group_hash, &sig.group_key) else {
            return Vec::new();
        };
        let mut touched = Vec::new();
        for &peer_id in &group.nodes {
            if peer_id == source_id || Some(peer_id) == root_id {
                continue;
            }
            let peer_node = arena.get(peer_id);
            let Some(peer_sig) = signature(peer_node) else {
                continue;
            };
            let peer = peer_node.bound.read();
            let mut hit = false;
            if can_lower
                && peer.lower < snap.lower - EPSILON
                && pp_vectors_compatible(&sig.pp, &peer_sig.pp, lower_thr)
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
                && pp_vectors_compatible(&sig.pp, &peer_sig.pp, upper_thr)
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

    /// Read-only PP peer lookup for an unmaterialized state.
    pub(crate) fn query(
        &self,
        analyzer: &MonotoneAnalyzer,
        ctx: &StaticContext,
        arena: &ChunkedArena,
        snapshot: &PersistentState,
        bounds: &mut Bounds,
        req: (u16, bool, u16, bool),
    ) {
        let Some(sig) = analyzer.pp_signature(ctx, snapshot) else {
            return;
        };
        let (lo_faint, lo_drain, hi_faint, hi_drain) = req;
        let map = self.groups.read_hash(sig.group_hash);
        let Some(group) = map.get(sig.group_hash, &sig.group_key) else {
            return;
        };
        for &peer_id in &group.nodes {
            let peer_node = arena.get(peer_id);
            let Some(peer_sig) = signature(peer_node) else {
                continue;
            };
            let peer = peer_node.bound.read();
            let lost = sig.max_pp_loss_per_turn as u16;
            if peer.lower > bounds.lower + EPSILON
                && peer.lower_depth > 0
                && peer.lower_depth <= MAX_PP_PROP_DEPTH
                && clean(
                    peer.lower_faint_mask,
                    peer.lower_used_drain,
                    lo_faint,
                    lo_drain,
                )
                && pp_vectors_compatible(&sig.pp, &peer_sig.pp, lost * peer.lower_depth)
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
                    peer.upper_faint_mask,
                    peer.upper_used_drain,
                    hi_faint,
                    hi_drain,
                )
                && pp_vectors_compatible(&sig.pp, &peer_sig.pp, lost * peer.upper_depth)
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
