//! Sharded dominance index: monotone-HP groups, per-move PP groups,
//! joint HPxPP groups and exact lazy watchers.
//!
//! Mirrors the dominance index in src/bounded/dominance.ts. Every store is
//! keyed by a binary signature and split across 64 RwLock shards. No lock is
//! ever held while taking a SearchNode matrix or parents lock; matrix/parents
//! mutation happens in the free post-lock helpers in apply.rs.

use crate::solver::pp_domain::PpDomainId;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::context::StaticContext;
use crate::solver::arena::{
    BoundSnapshot, CellGroupId, ChunkedArena, NodeId, ShardedTT, DEFAULT_LOWER, DEFAULT_UPPER,
    EPSILON,
};
use crate::solver::signatures::{JointMonoPpSignature, MonotoneAnalyzer};
use crate::state::{shard_for_hash, PersistentState, PreHashedBucketMap};

pub mod apply;
pub mod joint;
pub mod monotone;
pub mod pp;
pub mod watchers;

#[cfg(test)]
mod tests;

pub use apply::{apply_exact_wakes, apply_lazy_wakes};
pub use joint::{
    joint_lower_witness_dominates, joint_transfer_lower_mask, joint_transfer_upper_mask,
    joint_upper_witness_dominates,
};
pub use monotone::vec_dominates;

use joint::JointShardStore;
use monotone::MonotoneShardStore;
use pp::PpShardStore;
use watchers::ExactWatcherStore;

/// Per-state cap on exact lazy watchers, matching the reference implementation.
pub(crate) const MAX_EXACT_WATCHERS_PER_STATE: usize = 128;
pub(crate) const NUM_SHARDS: usize = 64;

/// Fixed-size 64-way pre-hashed sharded map (zero double-hashing).
pub(crate) struct ShardedMap<K, V> {
    shards: Box<[RwLock<PreHashedBucketMap<K, V>>]>,
}

impl<K, G> ShardedMap<K, Arc<G>> {
    // Each key owns one group. Node handles refer to those same groups.
    // Release shard locks before inspecting any of the group's locks.
    fn heap_bytes(
        &self,
        key_bytes: impl Fn(&K) -> usize,
        mut group_bytes: impl FnMut(&G) -> usize,
    ) -> usize {
        let mut bytes = size_of_val(&*self.shards);
        let mut groups = Vec::new();
        for shard in &self.shards {
            bytes += shard
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .heap_bytes(|key, group| {
                    groups.push(Arc::clone(group));
                    key_bytes(key) + crate::solver::memory_report::arc_bytes(group)
                });
            for group in groups.drain(..) {
                bytes += group_bytes(&group);
            }
        }
        bytes
    }
}

impl<K: Eq, V> ShardedMap<K, V> {
    pub(crate) fn new() -> Self {
        let shards = (0..NUM_SHARDS)
            .map(|_| RwLock::new(PreHashedBucketMap::new()))
            .collect();
        Self { shards }
    }

    #[inline]
    pub(crate) fn read_hash(&self, hash: u64) -> RwLockReadGuard<'_, PreHashedBucketMap<K, V>> {
        self.shards[shard_for_hash(hash, NUM_SHARDS)]
            .read()
            .unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    pub(crate) fn write_hash(&self, hash: u64) -> RwLockWriteGuard<'_, PreHashedBucketMap<K, V>> {
        self.shards[shard_for_hash(hash, NUM_SHARDS)]
            .write()
            .unwrap_or_else(|e| e.into_inner())
    }
}

impl<K: Eq, V> Default for ShardedMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

/// Mutable bound accumulator shared by the monotone / PP / joint queries.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub lower: f64,
    pub upper: f64,
    pub lower_pp_domain: PpDomainId,
    pub lower_depth: u16,
    pub upper_pp_domain: PpDomainId,
    pub upper_depth: u16,
    pub lower_faint_mask: u16,
    pub lower_used_drain: bool,
    pub upper_faint_mask: u16,
    pub upper_used_drain: bool,
}

impl Bounds {
    pub fn unbounded() -> Self {
        Self {
            lower: DEFAULT_LOWER,
            upper: DEFAULT_UPPER,
            lower_pp_domain: PpDomainId::SOURCE_ONLY,
            lower_depth: 0,
            upper_pp_domain: PpDomainId::SOURCE_ONLY,
            upper_depth: 0,
            lower_faint_mask: 0,
            lower_used_drain: false,
            upper_faint_mask: 0,
            upper_used_drain: false,
        }
    }

    pub(crate) fn clamp(&mut self) {
        if self.upper < self.lower {
            self.upper = self.lower;
            self.upper_depth = self.lower_depth.max(self.upper_depth);
        }
    }
}

impl Default for Bounds {
    fn default() -> Self {
        Self::unbounded()
    }
}

/// Faint-mask / drain cleanliness test used by every query path.
#[inline]
pub(crate) fn clean(
    is_lower: bool,
    faint_mask: u16,
    used_drain: bool,
    req_faint: u16,
    req_drain: bool,
) -> bool {
    !crate::solver::arena::faint_req_violated(is_lower, faint_mask, req_faint)
        && (!req_drain || !used_drain)
}

/// True when (lo, hi) is strictly tighter than (prev_lo, prev_hi).
#[inline]
pub(crate) fn tighter(lo: f64, hi: f64, prev_lo: f64, prev_hi: f64) -> bool {
    lo > prev_lo + EPSILON || hi < prev_hi - EPSILON
}

/// Read-only snapshot of a not-yet-materialized state.
#[derive(Debug, Clone)]
pub struct LazySnapshotBounds {
    pub node: Option<NodeId>,
    pub joint_sig: Option<JointMonoPpSignature>,
    pub lower: f64,
    pub upper: f64,
    pub lower_pp_domain: PpDomainId,
    pub lower_depth: u16,
    pub upper_pp_domain: PpDomainId,
    pub upper_depth: u16,
    pub lower_faint_mask: u16,
    pub lower_used_drain: bool,
    pub upper_faint_mask: u16,
    pub upper_used_drain: bool,
}

impl Default for LazySnapshotBounds {
    fn default() -> Self {
        Self {
            node: None,
            joint_sig: None,
            lower: DEFAULT_LOWER,
            upper: DEFAULT_UPPER,
            lower_pp_domain: PpDomainId::SOURCE_ONLY,
            lower_depth: 0,
            upper_pp_domain: PpDomainId::SOURCE_ONLY,
            upper_depth: 0,
            lower_faint_mask: 0,
            lower_used_drain: false,
            upper_faint_mask: 0,
            upper_used_drain: false,
        }
    }
}

/// Bound improvement destined for a parent cell's lazy outcome.
#[derive(Debug, Clone)]
pub struct LazyWakeEvent {
    pub parent: NodeId,
    pub group_id: CellGroupId,
    pub outcome_idx: u32,
    pub kind: u8,
    pub lower: Option<crate::solver::arena::seqlock::Endpoint>,
    pub upper: Option<crate::solver::arena::seqlock::Endpoint>,
}

/// A lazy outcome that should now materialize into an interned node.
#[derive(Debug, Clone, Copy)]
pub struct ExactWakeEvent {
    pub parent: NodeId,
    pub group_id: CellGroupId,
    pub outcome_idx: u32,
    pub kind: u8,
    pub target: NodeId,
}

/// Result of one propagation pass.
#[derive(Debug, Clone, Default)]
pub struct PropagationOutput {
    pub updated_nodes: Vec<NodeId>,
    pub lazy_wakes: Vec<LazyWakeEvent>,
    pub monotone_updates: u64,
    pub pp_updates: u64,
}

impl PropagationOutput {
    pub fn clear(&mut self) {
        self.updated_nodes.clear();
        self.lazy_wakes.clear();
        self.monotone_updates = 0;
        self.pp_updates = 0;
    }
}

/// Owns all dominance stores.
pub struct DominanceIndex {
    pub(crate) monotone: MonotoneShardStore,
    pub(crate) pp: PpShardStore,
    pub(crate) joint: JointShardStore,
    pub(crate) exact: ExactWatcherStore,
}

impl DominanceIndex {
    pub fn new() -> Self {
        Self::with_tolerance(0.0)
    }

    pub fn with_tolerance(tolerance: f64) -> Self {
        Self {
            monotone: MonotoneShardStore::new(),
            pp: PpShardStore::with_tolerance(tolerance),
            joint: JointShardStore::with_tolerance(tolerance),
            exact: ExactWatcherStore::new(),
        }
    }

    /// Registers a node in every dominance group its signatures support.
    ///
    /// Only the thread that wins the registration swap does the work, so
    /// concurrent registration of one node is idempotent.
    pub fn register_node(
        &self,
        ctx: &StaticContext,
        analyzer: &MonotoneAnalyzer,
        arena: &ChunkedArena,
        node_id: NodeId,
        root_id: Option<NodeId>,
        out: &mut PropagationOutput,
    ) {
        let Some(node) = arena.try_get(node_id) else {
            return;
        };
        if node.is_terminal()
            || node
                .dom_registered
                .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        let _ = node
            .mono_sig
            .set(analyzer.monotone_signature(ctx, &node.state));
        let _ = node.pp_sig.set(analyzer.pp_signature(ctx, &node.state));
        let _ = node
            .joint_sig
            .set(analyzer.joint_mono_pp_signature(ctx, &node.state));

        arena
            .memory
            .add(crate::solver::memory_report::signature_bytes(node));
        let start = node.bound_snapshot();
        let pulls = [
            self.pp.register(arena, root_id, node_id),
            self.monotone.register(arena, root_id, node_id),
            self.joint.register(arena, root_id, node_id),
        ];

        let after = node.bound_snapshot();
        if tighter(after.lower, after.upper, start.lower, start.upper) {
            out.updated_nodes.push(node_id);
        }
        if after.lower > DEFAULT_LOWER || after.upper < DEFAULT_UPPER {
            let mut snapshots = smallvec::SmallVec::<[BoundSnapshot; 5]>::new();
            for snap in [start]
                .into_iter()
                .chain(pulls.into_iter().flatten())
                .chain([after])
            {
                if (snap.lower > DEFAULT_LOWER || snap.upper < DEFAULT_UPPER)
                    && snapshots.last() != Some(&snap)
                {
                    snapshots.push(snap);
                }
            }
            self.propagate_snapshots(arena, node_id, root_id, &snapshots, out);
        }
    }

    /// Propagates a node's tightened bounds through all three group stores.
    pub fn propagate(
        &self,
        arena: &ChunkedArena,
        source_id: NodeId,
        root_id: Option<NodeId>,
        out: &mut PropagationOutput,
    ) {
        let snapshot = arena.get(source_id).bound.read();
        self.propagate_snapshots(arena, source_id, root_id, &[snapshot], out);
    }

    /// A later, stronger publication can have a narrower PP domain. Index
    /// the snapshots accepted by the writer, even if propagation is delayed.
    pub(crate) fn propagate_snapshots(
        &self,
        arena: &ChunkedArena,
        source_id: NodeId,
        root_id: Option<NodeId>,
        snapshots: &[BoundSnapshot],
        out: &mut PropagationOutput,
    ) {
        let mono = self.monotone.propagate(arena, source_id, root_id, out);
        for (id, snap) in mono {
            self.pp.propagate_snapshot(arena, id, root_id, snap, out);
        }
        for &snap in snapshots {
            let pp = self
                .pp
                .propagate_snapshot(arena, source_id, root_id, snap, out);
            let joint = self
                .joint
                .propagate_snapshot(arena, source_id, root_id, snap, out);
            // Each pass releases its group lock before crossing to the other
            // index. Only direct peers get a second hop.
            for (id, accepted) in joint {
                self.pp
                    .propagate_snapshot(arena, id, root_id, accepted, out);
            }
            for id in pp {
                self.monotone.propagate(arena, id, root_id, out);
            }
        }
    }

    /// Read-only lookup of existing node / frontier / peer bounds.
    #[allow(clippy::too_many_arguments)]
    pub fn query_lazy_snapshot(
        &self,
        ctx: &StaticContext,
        analyzer: &MonotoneAnalyzer,
        arena: &ChunkedArena,
        tt: &ShardedTT,
        snapshot: &PersistentState,
        req_lower_no_faint_mask: u16,
        req_lower_no_drain: bool,
        req_upper_no_faint_mask: u16,
        req_upper_no_drain: bool,
    ) -> LazySnapshotBounds {
        if let Some(id) = tt.get(snapshot) {
            if let Some(node) = arena.try_get(id) {
                let snap = node.bound.read();
                return LazySnapshotBounds {
                    node: Some(id),
                    joint_sig: None,
                    lower: snap.lower,
                    upper: snap.upper,
                    lower_pp_domain: snap.lower_pp_domain,
                    lower_depth: snap.lower_depth,
                    upper_pp_domain: snap.upper_pp_domain,
                    upper_depth: snap.upper_depth,
                    lower_faint_mask: snap.lower_faint_mask,
                    lower_used_drain: snap.lower_used_drain,
                    upper_faint_mask: snap.upper_faint_mask,
                    upper_used_drain: snap.upper_used_drain,
                };
            }
        }
        let req = (
            req_lower_no_faint_mask,
            req_lower_no_drain,
            req_upper_no_faint_mask,
            req_upper_no_drain,
        );
        self.query_groups(ctx, analyzer, arena, snapshot, req)
    }

    fn query_groups(
        &self,
        ctx: &StaticContext,
        analyzer: &MonotoneAnalyzer,
        arena: &ChunkedArena,
        snapshot: &PersistentState,
        req: (u16, bool, u16, bool),
    ) -> LazySnapshotBounds {
        let mut bounds = Bounds::unbounded();
        let mut joint_sig = None;
        let sig = analyzer.joint_mono_pp_signature(ctx, snapshot);
        if let Some(s) = &sig {
            if !s.vec.is_empty() {
                self.joint.query(s, &mut bounds, req);
                joint_sig = sig;
            }
        }
        if bounds.upper - bounds.lower > 1e-9 {
            thread_local! {
                static QUERY_SCRATCH: std::cell::RefCell<PersistentState> =
                    std::cell::RefCell::new(PersistentState::default());
            }
            QUERY_SCRATCH.with(|cell| {
                let mut fallback;
                let mut guard = cell.try_borrow_mut().ok();
                let scratch = match guard.as_deref_mut() {
                    Some(s) => s,
                    None => {
                        fallback = PersistentState::default();
                        &mut fallback
                    }
                };
                self.monotone
                    .query(analyzer, ctx, arena, snapshot, &mut bounds, req, scratch);
                if bounds.upper - bounds.lower > 1e-9 {
                    self.pp
                        .query(analyzer, ctx, arena, snapshot, &mut bounds, req, scratch);
                }
            });
        }
        LazySnapshotBounds {
            node: None,
            joint_sig,
            lower: bounds.lower,
            upper: bounds.upper,
            lower_pp_domain: bounds.lower_pp_domain,
            lower_depth: bounds.lower_depth,
            upper_pp_domain: bounds.upper_pp_domain,
            upper_depth: bounds.upper_depth,
            lower_faint_mask: bounds.lower_faint_mask,
            lower_used_drain: bounds.lower_used_drain,
            upper_faint_mask: bounds.upper_faint_mask,
            upper_used_drain: bounds.upper_used_drain,
        }
    }

    /// Subscribes a lazy outcome to both exact and joint wakeups.
    #[allow(clippy::too_many_arguments)]
    pub fn register_lazy_watchers(
        &self,
        arena: &ChunkedArena,
        snapshot: impl Into<std::sync::Arc<PersistentState>>,
        joint_sig: Option<&JointMonoPpSignature>,
        parent: NodeId,
        group_id: CellGroupId,
        outcome_idx: u32,
        kind: u8,
        req_no_faint_mask: u16,
        req_no_drain: bool,
        init_lower: f64,
        init_upper: f64,
    ) {
        self.exact
            .register(snapshot.into(), parent, group_id, outcome_idx, kind);
        if let Some(sig) = joint_sig {
            if !sig.vec.is_empty() && !sig.pp.is_empty() {
                self.joint.register_lazy_watcher(
                    arena,
                    sig,
                    parent,
                    group_id,
                    outcome_idx,
                    kind,
                    req_no_faint_mask,
                    req_no_drain,
                    init_lower,
                    init_upper,
                );
            }
        }
    }

    /// Removes every exact watcher waiting on a now-interned state.
    pub fn on_node_interned(
        &self,
        state: &PersistentState,
        node_id: NodeId,
        out: &mut Vec<ExactWakeEvent>,
    ) {
        self.exact.take_for_state(state, node_id, out);
    }
}

impl Default for DominanceIndex {
    fn default() -> Self {
        Self::new()
    }
}
