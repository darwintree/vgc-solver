//! 64-way sharded monotone-HP dominance groups.
//!
//! Mirrors the monotone store in src/bounded/dominance.ts. Groups are keyed by
//! a masked persistent state. One-dimensional groups keep nodes sorted by HP
//! coordinate, two-dimensional and ND groups keep Pareto frontiers.

use crate::solver::pp_domain::PpDomainId;
use std::sync::{Arc, RwLock};

use smallvec::SmallVec;

use crate::context::StaticContext;
use crate::solver::arena::{BoundSnapshot, ChunkedArena, NodeId, SearchNode, EPSILON};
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
    pub domain: PpDomainId,
    pub faint_mask: u16,
    pub used_drain: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct FrontierNd {
    pub vec: SmallVec<[i16; 12]>,
    pub val: f64,
    pub depth: u16,
    pub domain: PpDomainId,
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
    pub(crate) fn heap_bytes(&self) -> usize {
        use crate::solver::memory_report::{spill, state_bytes, vec_bytes};
        self.groups.heap_bytes(state_bytes, |lock| {
            let g = lock.read().unwrap_or_else(|e| e.into_inner());
            let mut bytes =
                vec_bytes(&g.nodes) + vec_bytes(&g.lower_frontier) + vec_bytes(&g.upper_frontier);
            for frontier in [&g.lower_frontier_nd, &g.upper_frontier_nd] {
                bytes +=
                    vec_bytes(frontier) + frontier.iter().map(|w| spill(&w.vec)).sum::<usize>();
            }
            bytes
        })
    }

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

    fn get_or_create_group(
        &self,
        arena: &ChunkedArena,
        sig: &MonotoneSignature,
    ) -> Arc<RwLock<MonotoneGroup>> {
        if let Some(group) = self.get_group(sig) {
            return group;
        }
        let mut map = self.groups.write_hash(sig.group_hash);
        if let Some(group) = map.get(sig.group_hash, &sig.group_key) {
            return group.clone();
        }
        let key = sig.group_key.clone();
        let group = Arc::new(RwLock::new(MonotoneGroup::new(sig.kind)));
        let before = map.storage_at(sig.group_hash);
        let owned = crate::solver::memory_report::state_bytes(&key)
            + crate::solver::memory_report::arc_bytes(&group);
        map.insert(sig.group_hash, key, group.clone());
        arena
            .memory
            .add(map.storage_at(sig.group_hash) - before + owned);
        group
    }

    /// Registers a node and pulls existing group bounds into it.
    pub(crate) fn register(
        &self,
        arena: &ChunkedArena,
        root_id: Option<NodeId>,
        node_id: NodeId,
    ) -> Option<BoundSnapshot> {
        let node = arena.get(node_id);
        let sig = signature(node)?;
        let group_arc = self.get_or_create_group(arena, sig);
        let mut group = group_arc.write().unwrap_or_else(|e| e.into_inner());
        if group.kind != sig.kind {
            return None;
        }
        let _ = node.mono_group.set(Arc::clone(&group_arc));
        if group.nodes.iter().any(|entry| entry.id == node_id) {
            return None;
        }
        let snapshot = if is_root(node_id, root_id) {
            node.bound.read()
        } else {
            pull_initial(arena, node_id, sig, &group)
        };
        let before = crate::solver::memory_report::vec_bytes(&group.nodes);
        insert_node(node_id, sig, &mut group);
        arena.memory.resize(
            before,
            crate::solver::memory_report::vec_bytes(&group.nodes),
        );
        Some(snapshot)
    }

    /// Pushes a source node's bounds to group peers, returning touched peers.
    pub(crate) fn propagate(
        &self,
        arena: &ChunkedArena,
        source_id: NodeId,
        root_id: Option<NodeId>,
        out: &mut PropagationOutput,
    ) -> Vec<(NodeId, BoundSnapshot)> {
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
        let bytes = |g: &MonotoneGroup| {
            use crate::solver::memory_report::{spill, vec_bytes};
            let mut bytes = vec_bytes(&g.lower_frontier)
                + vec_bytes(&g.upper_frontier)
                + vec_bytes(&g.lower_frontier_nd)
                + vec_bytes(&g.upper_frontier_nd);
            if sig.vec.spilled() {
                bytes += g
                    .lower_frontier_nd
                    .iter()
                    .chain(&g.upper_frontier_nd)
                    .map(|w| spill(&w.vec))
                    .sum::<usize>();
            }
            bytes
        };
        let before = bytes(&group);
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
        arena.memory.resize(before, bytes(&group));
        touched
    }

    /// Read-only frontier and peer lookup for an unmaterialized state, reusing `scratch`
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
        if !matches!(snapshot.phase, crate::state::BattlePhase::Turn) {
            return;
        }
        let mut mask_hp_bits = 0u16;
        let mut vec: smallvec::SmallVec<[i16; 12]> = smallvec::SmallVec::new();
        let mut s0_count = 0u8;
        let mut s1_count = 0u8;
        let mut s0_hp = 0u16;
        let mut s1_hp = 0u16;
        for s in 0..2 {
            for (i, p) in snapshot.sides[s].pokemon.iter().enumerate() {
                if p.fainted {
                    continue;
                }
                if p.hp_dist.is_some() {
                    return;
                }
                if analyzer.classify_poke_hp(ctx, snapshot, s, i, p.hp)
                    == crate::solver::signatures::AxisMonoMode::Unconditional
                {
                    mask_hp_bits |= 1u16 << (s * 6 + i);
                    if s == 0 {
                        vec.push(p.hp as i16);
                        s0_count += 1;
                        s0_hp = p.hp;
                    } else {
                        vec.push(-(p.hp as i16));
                        s1_count += 1;
                        s1_hp = p.hp;
                    }
                }
            }
        }
        if vec.is_empty() {
            return;
        }
        crate::solver::signatures::canonical_masked_state_into(
            ctx,
            snapshot,
            scratch,
            false,
            mask_hp_bits,
            0,
            false,
            false,
        );
        let group_hash = crate::state::fx_hash(scratch);
        let group_arc = {
            let shard = self.groups.read_hash(group_hash);
            shard.get(group_hash, scratch).cloned()
        };
        let Some(group_arc) = group_arc else {
            return;
        };
        let kind = if s0_count <= 1 && s1_count <= 1 {
            match (s0_count == 1, s1_count == 1) {
                (true, true) => MonotoneKind::TwoD,
                (true, false) => MonotoneKind::H1,
                (false, true) => MonotoneKind::H2,
                (false, false) => return,
            }
        } else {
            MonotoneKind::ND
        };
        let group = group_arc.read().unwrap_or_else(|e| e.into_inner());
        if group.kind != kind {
            return;
        }
        match kind {
            MonotoneKind::ND => query::query_nd(&group, &vec, bounds, req),
            MonotoneKind::TwoD => query::query_2d(&group, s0_hp as i16, s1_hp as i16, bounds, req),
            MonotoneKind::H1 => query::query_1d(arena, &group, s0_hp as i16, bounds, req),
            MonotoneKind::H2 => query::query_1d(arena, &group, -(s1_hp as i16), bounds, req),
        }
        bounds.clamp();
    }
}

fn pull_initial(
    arena: &ChunkedArena,
    node_id: NodeId,
    sig: &MonotoneSignature,
    group: &MonotoneGroup,
) -> BoundSnapshot {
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
                    next.lower_pp_domain = f.domain;
                }
            }
            for f in &group.upper_frontier_nd {
                if f.val < next.upper && vec_dominates(&f.vec, &sig.vec) {
                    next.upper = f.val;
                    next.upper_depth = f.depth;
                    next.upper_faint_mask = f.faint_mask;
                    next.upper_used_drain = f.used_drain;
                    next.upper_pp_domain = f.domain;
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
                    next.lower_pp_domain = f.domain;
                }
            }
            for f in &group.upper_frontier {
                if f.h1 >= h1 && f.h2 <= h2 && f.val < next.upper {
                    next.upper = f.val;
                    next.upper_depth = f.depth;
                    next.upper_faint_mask = f.faint_mask;
                    next.upper_used_drain = f.used_drain;
                    next.upper_pp_domain = f.domain;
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
                    next.lower_pp_domain = peer.lower_pp_domain;
                }
            }
            if lo < group.nodes.len() {
                let peer = arena.get(group.nodes[lo].id).bound.read();
                if peer.upper < next.upper {
                    next.upper = peer.upper;
                    next.upper_depth = peer.upper_depth;
                    next.upper_faint_mask = peer.upper_faint_mask;
                    next.upper_used_drain = peer.upper_used_drain;
                    next.upper_pp_domain = peer.upper_pp_domain;
                }
            }
        }
    }
    if next.upper < next.lower {
        next.upper = next.lower;
        next.upper_depth = next.lower_depth.max(next.upper_depth);
    }
    node.bound
        .write_proofs(
            Some(&arena.domains),
            Some(next.endpoint(true)),
            Some(next.endpoint(false)),
            false,
        )
        .snapshot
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
