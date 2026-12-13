//! 64-way sharded monotone-HP dominance groups.
//!
//! Mirrors the monotone store in src/bounded/dominance.ts. Groups are keyed by
//! a masked persistent state. One-dimensional groups keep nodes sorted by HP
//! coordinate, two-dimensional and ND groups keep Pareto frontiers.

use std::sync::{Arc, RwLock};

use smallvec::SmallVec;

use crate::context::StaticContext;
use crate::solver::arena::{ChunkedArena, NodeId, SearchNode, EPSILON};
use crate::solver::signatures::{MonotoneAnalyzer, MonotoneKind, MonotoneSignature};
use crate::state::PersistentState;

use super::{Bounds, PropagationOutput, ShardedMap};

mod prop;
mod query;

/// True when a dominates b in every coordinate (larger is better).
pub fn vec_dominates(a: &[i16], b: &[i16]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x >= y)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Frontier2D {
    pub h1: i16,
    pub h2: i16,
    pub val: f64,
    pub depth: u16,
    pub faint_mask: u16,
    pub used_drain: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct FrontierNd {
    pub vec: SmallVec<[i16; 12]>,
    pub val: f64,
    pub depth: u16,
    pub faint_mask: u16,
    pub used_drain: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MonoEntry {
    pub id: NodeId,
    pub coord: i16,
}

#[derive(Debug)]
pub(crate) struct MonotoneGroup {
    pub kind: MonotoneKind,
    pub nodes: Vec<MonoEntry>,
    pub lower_frontier: Vec<Frontier2D>,
    pub upper_frontier: Vec<Frontier2D>,
    pub lower_frontier_nd: Vec<FrontierNd>,
    pub upper_frontier_nd: Vec<FrontierNd>,
}

impl MonotoneGroup {
    fn new(kind: MonotoneKind) -> Self {
        Self {
            kind,
            nodes: Vec::new(),
            lower_frontier: Vec::new(),
            upper_frontier: Vec::new(),
            lower_frontier_nd: Vec::new(),
            upper_frontier_nd: Vec::new(),
        }
    }
}

pub(crate) struct MonotoneShardStore {
    groups: ShardedMap<PersistentState, Arc<RwLock<MonotoneGroup>>>,
}

pub(crate) fn signature(node: &SearchNode) -> Option<&MonotoneSignature> {
    node.mono_sig.get().and_then(|sig| sig.as_ref())
}

fn coord(sig: &MonotoneSignature) -> i16 {
    match sig.kind {
        MonotoneKind::H1 => sig.h1.unwrap_or(0),
        _ => -sig.h2.unwrap_or(0),
    }
}

fn is_root(node_id: NodeId, root_id: Option<NodeId>) -> bool {
    Some(node_id) == root_id
}

pub(crate) fn lower_pos(group: &MonotoneGroup, target: i16) -> usize {
    group.nodes.partition_point(|entry| entry.coord < target)
}

impl MonotoneShardStore {
    pub(crate) fn new() -> Self {
        Self {
            groups: ShardedMap::new(),
        }
    }

    #[inline]
    fn get_group(&self, sig: &MonotoneSignature) -> Option<Arc<RwLock<MonotoneGroup>>> {
        let map = self.groups.read_hash(sig.group_hash);
        map.get(sig.group_hash, &sig.group_key).cloned()
    }

    fn get_or_create_group(&self, sig: &MonotoneSignature) -> Arc<RwLock<MonotoneGroup>> {
        if let Some(group) = self.get_group(sig) {
            return group;
        }
        let mut map = self.groups.write_hash(sig.group_hash);
        map.get_or_insert_with(
            sig.group_hash,
            &sig.group_key,
            || sig.group_key.clone(),
            || Arc::new(RwLock::new(MonotoneGroup::new(sig.kind))),
        )
        .clone()
    }

    /// Registers a node and pulls existing group bounds into it.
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
        let mut group = group_arc.write().unwrap_or_else(|e| e.into_inner());
        if group.kind != sig.kind {
            return false;
        }
        let _ = node.mono_group.set(Arc::clone(&group_arc));
        if group.nodes.iter().any(|entry| entry.id == node_id) {
            return false;
        }
        if !is_root(node_id, root_id) {
            pull_initial(arena, node_id, sig, &group);
        }
        insert_node(node_id, sig, &mut group);
        true
    }

    /// Pushes a source node's bounds to group peers, returning touched peers.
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
        let can_lower = snap.lower > crate::solver::arena::DEFAULT_LOWER + EPSILON;
        let can_upper = snap.upper < crate::solver::arena::DEFAULT_UPPER - EPSILON;
        if !can_lower && !can_upper {
            return Vec::new();
        }
        let fetched;
        let group_arc: &RwLock<MonotoneGroup> = match source.mono_group.get() {
            Some(g) => g,
            None => {
                let Some(g) = self.get_group(sig) else {
                    return Vec::new();
                };
                fetched = g;
                &fetched
            }
        };
        if matches!(sig.kind, MonotoneKind::H1 | MonotoneKind::H2) {
            let group = group_arc.read().unwrap_or_else(|e| e.into_inner());
            if group.kind != sig.kind || group.nodes.len() <= 1 {
                return Vec::new();
            }
            let mut touched = Vec::new();
            prop::propagate_1d(
                arena,
                source_id,
                coord(sig),
                (can_lower, can_upper),
                &group,
                root_id,
                out,
                &mut touched,
            );
            return touched;
        }
        // Fast read-only dominance rejection avoids taking the group write lock
        // when the source bound is already covered by the Pareto frontier.
        let (try_lo, try_hi) = {
            let group = group_arc.read().unwrap_or_else(|e| e.into_inner());
            if group.kind != sig.kind {
                return Vec::new();
            }
            match sig.kind {
                MonotoneKind::ND => {
                    prop::would_insert_nd(&snap, &sig.vec, (can_lower, can_upper), &group)
                }
                MonotoneKind::TwoD => prop::would_insert_2d(
                    &snap,
                    (sig.h1.unwrap_or(0), sig.h2.unwrap_or(0)),
                    (can_lower, can_upper),
                    &group,
                ),
                MonotoneKind::H1 | MonotoneKind::H2 => unreachable!(),
            }
        };
        if !try_lo && !try_hi {
            return Vec::new();
        }
        let mut group = group_arc.write().unwrap_or_else(|e| e.into_inner());
        if group.kind != sig.kind {
            return Vec::new();
        }
        let mut touched = Vec::new();
        match sig.kind {
            MonotoneKind::ND => prop::propagate_nd(
                arena,
                source_id,
                &sig.vec,
                (try_lo, try_hi),
                &mut group,
                root_id,
                out,
                &mut touched,
            ),
            MonotoneKind::TwoD => prop::propagate_2d(
                arena,
                source_id,
                (sig.h1.unwrap_or(0), sig.h2.unwrap_or(0)),
                (try_lo, try_hi),
                &mut group,
                root_id,
                out,
                &mut touched,
            ),
            MonotoneKind::H1 | MonotoneKind::H2 => unreachable!(),
        }
        touched
    }

    /// Read-only frontier and peer lookup for an unmaterialized state.
    pub(crate) fn query(
        &self,
        analyzer: &MonotoneAnalyzer,
        ctx: &StaticContext,
        arena: &ChunkedArena,
        snapshot: &PersistentState,
        bounds: &mut Bounds,
        req: (u16, bool, u16, bool),
    ) {
        let Some(sig) = analyzer.monotone_signature(ctx, snapshot) else {
            return;
        };
        let Some(group_arc) = self.get_group(&sig) else {
            return;
        };
        let group = group_arc.read().unwrap_or_else(|e| e.into_inner());
        if group.kind != sig.kind {
            return;
        }
        match sig.kind {
            MonotoneKind::ND => query::query_nd(&group, &sig.vec, bounds, req),
            MonotoneKind::TwoD => {
                query::query_2d(&group, sig.h1.unwrap_or(0), sig.h2.unwrap_or(0), bounds, req)
            }
            MonotoneKind::H1 | MonotoneKind::H2 => {
                query::query_1d(arena, &group, coord(&sig), bounds, req)
            }
        }
        bounds.clamp();
    }
}

fn pull_initial(
    arena: &ChunkedArena,
    node_id: NodeId,
    sig: &MonotoneSignature,
    group: &MonotoneGroup,
) {
    let node = arena.get(node_id);
    let cur = node.bound.read();
    let mut next = cur;
    match sig.kind {
        MonotoneKind::ND => {
            for f in &group.lower_frontier_nd {
                if f.val > next.lower && vec_dominates(&sig.vec, &f.vec) {
                    next.lower = f.val;
                    next.lower_depth = f.depth;
                    next.lower_faint_mask = f.faint_mask;
                    next.lower_used_drain = f.used_drain;
                }
            }
            for f in &group.upper_frontier_nd {
                if f.val < next.upper && vec_dominates(&f.vec, &sig.vec) {
                    next.upper = f.val;
                    next.upper_depth = f.depth;
                    next.upper_faint_mask = f.faint_mask;
                    next.upper_used_drain = f.used_drain;
                }
            }
        }
        MonotoneKind::TwoD => {
            let h1 = sig.h1.unwrap_or(0);
            let h2 = sig.h2.unwrap_or(0);
            for f in &group.lower_frontier {
                if f.h1 <= h1 && f.h2 >= h2 && f.val > next.lower {
                    next.lower = f.val;
                    next.lower_depth = f.depth;
                    next.lower_faint_mask = f.faint_mask;
                    next.lower_used_drain = f.used_drain;
                }
            }
            for f in &group.upper_frontier {
                if f.h1 >= h1 && f.h2 <= h2 && f.val < next.upper {
                    next.upper = f.val;
                    next.upper_depth = f.depth;
                    next.upper_faint_mask = f.faint_mask;
                    next.upper_used_drain = f.used_drain;
                }
            }
        }
        MonotoneKind::H1 | MonotoneKind::H2 => {
            let lo = lower_pos(group, coord(sig));
            if lo > 0 {
                let peer = arena.get(group.nodes[lo - 1].id).bound.read();
                if peer.lower > next.lower {
                    next.lower = peer.lower;
                    next.lower_depth = peer.lower_depth;
                    next.lower_faint_mask = peer.lower_faint_mask;
                    next.lower_used_drain = peer.lower_used_drain;
                }
            }
            if lo < group.nodes.len() {
                let peer = arena.get(group.nodes[lo].id).bound.read();
                if peer.upper < next.upper {
                    next.upper = peer.upper;
                    next.upper_depth = peer.upper_depth;
                    next.upper_faint_mask = peer.upper_faint_mask;
                    next.upper_used_drain = peer.upper_used_drain;
                }
            }
        }
    }
    if next.upper < next.lower {
        next.upper = next.lower;
        next.upper_depth = next.lower_depth.max(next.upper_depth);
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
}

fn insert_node(node_id: NodeId, sig: &MonotoneSignature, group: &mut MonotoneGroup) {
    match sig.kind {
        MonotoneKind::ND => {
            if group.nodes.len() < crate::solver::arena::MAX_ND_GROUP_NODES {
                group.nodes.push(MonoEntry {
                    id: node_id,
                    coord: 0,
                });
            }
        }
        MonotoneKind::TwoD => group.nodes.push(MonoEntry {
            id: node_id,
            coord: 0,
        }),
        MonotoneKind::H1 | MonotoneKind::H2 => {
            let target = coord(sig);
            let lo = lower_pos(group, target);
            group.nodes.insert(
                lo,
                MonoEntry {
                    id: node_id,
                    coord: target,
                },
            );
        }
    }
}
