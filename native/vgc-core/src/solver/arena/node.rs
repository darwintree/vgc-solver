//! Search nodes, chunked node arena and the sharded transposition table.

use crate::solver::pp_domain::{PpDomainId, PpDomainInterner, Roster};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::solver::dominance::joint::JointGroup;
use crate::solver::dominance::monotone::MonotoneGroup;
use crate::solver::dominance::pp::PpGroup;
use crate::solver::signatures::{
    JointMonoPpSignature, MonotoneSignature, PpSignature, ProtectContractionInfo,
};
use crate::state::{fx_hash, shard_for_hash, PersistentState, PreHashedBucketMap, SideAction};

use super::seqlock::{BoundSnapshot, SeqlockBound};
use super::{CellConcurrency, NodeMatrix};
use super::{CellGroupId, NodeId};
use crate::solver::memory_budget::{AllocationStop, InternResult, MemoryBudget};
use crate::solver::memory_report::state_bytes;

/// One edge from a child node back to the parent that references it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ParentLink {
    pub parent: NodeId,
    pub group_id: CellGroupId,
}

/// Ordered parent list plus a set for O(1) deduplication.
#[derive(Debug, Default)]
pub struct ParentLinks {
    parents: Vec<ParentLink>,
    seen: FxHashSet<ParentLink>,
}

impl ParentLinks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a link and returns true when it was not already present.
    pub fn insert(&mut self, link: ParentLink) -> bool {
        if self.seen.insert(link) {
            self.parents.push(link);
            true
        } else {
            false
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        (self.parents.capacity() + self.seen.capacity()) * size_of::<ParentLink>()
    }

    pub fn snapshot(&self) -> SmallVec<[ParentLink; 4]> {
        self.parents.iter().copied().collect()
    }

    pub fn len(&self) -> usize {
        self.parents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parents.is_empty()
    }
}

/// One immutable search node with lazily published derived data.
#[derive(Debug)]
pub struct SearchNode {
    pub id: NodeId,
    pub state: PersistentState,
    pub(crate) roster: Option<Roster>,
    pub terminal: Option<f64>,
    initialized: AtomicBool,
    init_lock: Mutex<()>,
    pub actions1: OnceLock<Vec<SideAction>>,
    pub actions2: OnceLock<Vec<SideAction>>,
    pub action_flags1: OnceLock<Vec<(bool, u16)>>,
    pub action_flags2: OnceLock<Vec<(bool, u16)>>,
    pub concurrency: OnceLock<CellConcurrency>,
    pub matrix: OnceLock<RwLock<NodeMatrix>>,
    pub bound: SeqlockBound,
    dirty: AtomicBool,
    pub(crate) backup_active: AtomicBool,
    memory: Option<Arc<MemoryBudget>>,
    pub parents: Mutex<ParentLinks>,
    pub dom_registered: AtomicBool,
    pub mono_sig: OnceLock<Option<MonotoneSignature>>,
    pub pp_sig: OnceLock<Option<PpSignature>>,
    pub joint_sig: OnceLock<Option<JointMonoPpSignature>>,
    pub(crate) mono_group: OnceLock<Arc<RwLock<MonotoneGroup>>>,
    pub(crate) pp_group: OnceLock<Arc<RwLock<PpGroup>>>,
    pub(crate) joint_group: OnceLock<Arc<JointGroup>>,
    pub protect_info: OnceLock<Option<ProtectContractionInfo>>,
}

impl SearchNode {
    pub fn new(id: NodeId, state: PersistentState, terminal: Option<f64>) -> Self {
        Self::with_linear_pp(id, state, terminal, true)
    }
    fn with_linear_pp(
        id: NodeId,
        state: PersistentState,
        terminal: Option<f64>,
        linear: bool,
    ) -> Self {
        let bound = match terminal {
            Some(v) if !linear => SeqlockBound::from_snapshot(BoundSnapshot {
                lower_pp_domain: PpDomainId::SOURCE_ONLY,
                upper_pp_domain: PpDomainId::SOURCE_ONLY,
                ..BoundSnapshot::terminal(v)
            }),
            Some(v) => SeqlockBound::new_terminal(v),
            None => SeqlockBound::new_unbounded(),
        };
        Self {
            id,
            roster: if linear { Roster::read(&state) } else { None },
            state,
            terminal,
            initialized: AtomicBool::new(false),
            init_lock: Mutex::new(()),
            actions1: OnceLock::new(),
            actions2: OnceLock::new(),
            action_flags1: OnceLock::new(),
            action_flags2: OnceLock::new(),
            concurrency: OnceLock::new(),
            matrix: OnceLock::new(),
            bound,
            dirty: AtomicBool::new(terminal.is_none()),
            backup_active: AtomicBool::new(false),
            memory: None,
            parents: Mutex::new(ParentLinks::new()),
            dom_registered: AtomicBool::new(false),
            mono_sig: OnceLock::new(),
            pp_sig: OnceLock::new(),
            joint_sig: OnceLock::new(),
            mono_group: OnceLock::new(),
            pp_group: OnceLock::new(),
            joint_group: OnceLock::new(),
            protect_info: OnceLock::new(),
        }
    }

    pub fn is_terminal(&self) -> bool {
        self.terminal.is_some()
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized.load(Ordering::Acquire)
    }

    /// Publishes initialization under the init lock. Returns true if this call did it.
    pub fn publish_initialized(&self) -> bool {
        let _guard = self.init_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.initialized.load(Ordering::Relaxed) {
            return false;
        }
        self.initialized.store(true, Ordering::Release);
        true
    }

    pub fn init_guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.init_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    // Publishes initialization to other threads. The caller must hold
    // init_guard, since init_lock is not reentrant.
    pub fn publish_initialized_locked(&self) {
        self.initialized.store(true, Ordering::Release);
    }

    pub fn bound_snapshot(&self) -> BoundSnapshot {
        self.bound.read()
    }

    pub fn link_parent(&self, parent: NodeId, group_id: CellGroupId) -> bool {
        let mut links = self.parents.lock().unwrap_or_else(|e| e.into_inner());
        let before = links.heap_bytes();
        let inserted = links.insert(ParentLink { parent, group_id });
        if let Some(memory) = &self.memory {
            memory.resize(before, links.heap_bytes());
        }
        inserted
    }

    pub fn snapshot_parents(&self) -> SmallVec<[ParentLink; 4]> {
        let links = self.parents.lock().unwrap_or_else(|e| e.into_inner());
        links.snapshot()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
    }

    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }
}

/// Chunked arena of nodes indexed by monotonically increasing NodeId.
pub(crate) type ArenaChunk = Box<[OnceLock<SearchNode>]>;

#[derive(Debug)]
pub struct ChunkedArena {
    pub(crate) memory: Arc<MemoryBudget>,
    pub domains: PpDomainInterner,
    pub(crate) linear_pp: bool,
    chunks: Box<[OnceLock<ArenaChunk>]>,
    len: AtomicU32,
    alloc_lock: Mutex<()>,
}

impl ChunkedArena {
    pub const CHUNK_SHIFT: u32 = 10;
    pub const CHUNK_SIZE: usize = 1 << Self::CHUNK_SHIFT;
    pub const MAX_CHUNKS: usize = 1024;
    pub const MAX_NODES: usize = Self::CHUNK_SIZE * Self::MAX_CHUNKS;

    pub fn new() -> Self {
        let domains = PpDomainInterner::default();
        let chunks = (0..Self::MAX_CHUNKS).map(|_| OnceLock::new()).collect();
        Self {
            memory: domains.memory.clone(),
            domains,
            linear_pp: true,
            chunks,
            len: AtomicU32::new(0),
            alloc_lock: Mutex::new(()),
        }
    }

    pub fn alloc(&self, state: PersistentState, terminal: Option<f64>) -> Option<NodeId> {
        self.alloc_limited(state, terminal, Self::MAX_NODES, 0).ok()
    }

    /// Allocates while enforcing a caller-supplied cap under the allocation lock.
    pub(crate) fn alloc_limited(
        &self,
        state: PersistentState,
        terminal: Option<f64>,
        max_nodes: usize,
        cap: usize,
    ) -> InternResult<NodeId> {
        let _guard = self.alloc_lock.lock().unwrap_or_else(|e| e.into_inner());
        let slot = self.len.load(Ordering::Acquire) as usize;
        if slot >= Self::MAX_NODES || slot >= max_nodes {
            return Err(AllocationStop::Nodes);
        }
        let chunk_idx = slot >> Self::CHUNK_SHIFT;
        let offset = slot & (Self::CHUNK_SIZE - 1);
        let chunk_bytes = if offset == 0 {
            Self::CHUNK_SIZE * size_of::<OnceLock<SearchNode>>()
        } else {
            0
        };
        if !self.memory.admit(chunk_bytes + state_bytes(&state), cap) {
            return Err(AllocationStop::Memory);
        }
        let chunk = self.chunks[chunk_idx]
            .get_or_init(|| (0..Self::CHUNK_SIZE).map(|_| OnceLock::new()).collect());
        let mut node =
            SearchNode::with_linear_pp(NodeId(slot as u32), state, terminal, self.linear_pp);
        node.memory = Some(self.memory.clone());
        chunk[offset].set(node).expect("fresh arena slot");
        self.len.store(slot as u32 + 1, Ordering::Release);
        Ok(NodeId(slot as u32))
    }

    pub fn get(&self, id: NodeId) -> &SearchNode {
        self.try_get(id).expect("node id out of range")
    }

    pub fn try_get(&self, id: NodeId) -> Option<&SearchNode> {
        let slot = id.0 as usize;
        if slot >= self.len.load(Ordering::Acquire) as usize {
            return None;
        }
        let chunk = self.chunks[slot >> Self::CHUNK_SHIFT].get()?;
        chunk[slot & (Self::CHUNK_SIZE - 1)].get()
    }

    pub fn len(&self) -> usize {
        self.len.load(Ordering::Acquire) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn storage_bytes(&self) -> usize {
        size_of_val(&*self.chunks)
            + self
                .chunks
                .iter()
                .filter_map(OnceLock::get)
                .map(|chunk| size_of_val(&**chunk))
                .sum::<usize>()
    }

    pub(crate) fn into_chunks(self) -> impl Iterator<Item = ArenaChunk> {
        self.chunks
            .into_vec()
            .into_iter()
            .filter_map(OnceLock::into_inner)
    }
}

impl Default for ChunkedArena {
    fn default() -> Self {
        Self::new()
    }
}

/// Sharded transposition table keyed by canonical persistent state.
#[derive(Debug)]
pub struct ShardedTT {
    shards: Box<[RwLock<PreHashedBucketMap<PersistentState, NodeId>>]>,
}

impl ShardedTT {
    pub const NUM_SHARDS: usize = 64;

    pub fn new() -> Self {
        let shards = (0..Self::NUM_SHARDS)
            .map(|_| RwLock::new(PreHashedBucketMap::new()))
            .collect();
        Self { shards }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        use crate::solver::memory_report::{shard_bytes, state_bytes};
        shard_bytes(&self.shards, |key, _| state_bytes(key))
    }

    pub fn get(&self, state: &PersistentState) -> Option<NodeId> {
        let hash = fx_hash(state);
        let shard = &self.shards[shard_for_hash(hash, Self::NUM_SHARDS)];
        let map = shard.read().unwrap_or_else(|e| e.into_inner());
        map.get(hash, state).copied()
    }

    /// Interns a state, allocating a node when absent. Lock order is shard write
    /// lock then arena alloc lock, never the reverse.
    pub fn get_or_intern(
        &self,
        state: PersistentState,
        terminal: Option<f64>,
        arena: &ChunkedArena,
        max_nodes: usize,
    ) -> Option<(NodeId, bool)> {
        self.intern_budgeted(state, terminal, arena, max_nodes, 0)
            .ok()
    }

    pub(crate) fn intern_budgeted(
        &self,
        state: PersistentState,
        terminal: Option<f64>,
        arena: &ChunkedArena,
        max_nodes: usize,
        cap: usize,
    ) -> InternResult<(NodeId, bool)> {
        let hash = fx_hash(&state);
        let shard = &self.shards[shard_for_hash(hash, Self::NUM_SHARDS)];
        {
            let map = shard.read().unwrap_or_else(|e| e.into_inner());
            if let Some(&id) = map.get(hash, &state) {
                return Ok((id, false));
            }
        }
        let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
        if let Some(&id) = map.get(hash, &state) {
            return Ok((id, false));
        }
        let memory = &arena.memory;
        let bytes = state_bytes(&state);
        if !memory.admit(bytes, cap) {
            return Err(AllocationStop::Memory);
        }
        let id = arena
            .alloc_limited(state.clone(), terminal, max_nodes, cap)
            .inspect_err(|_| memory.resize(bytes, 0))?;
        let before = map.storage_at(hash);
        map.insert(hash, state, id);
        memory.resize(before, map.storage_at(hash));
        Ok((id, true))
    }

    pub fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|shard| shard.read().unwrap_or_else(|e| e.into_inner()).len())
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for ShardedTT {
    fn default() -> Self {
        Self::new()
    }
}
