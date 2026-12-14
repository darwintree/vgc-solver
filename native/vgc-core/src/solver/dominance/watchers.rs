//! 64-way sharded exact lazy-watcher store.
//!
//! Keyed by the interned state. A global atomic counts all watchers and caps
//! them at MAX_EXACT_LAZY_WATCHERS_TOTAL, per-state lists at 128 entries.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock, RwLockWriteGuard};

use crate::solver::arena::{CellGroupId, NodeId, MAX_EXACT_LAZY_WATCHERS_TOTAL};
use crate::state::{fx_hash, shard_for_hash, PersistentState, PreHashedBucketMap};

use super::{ExactWakeEvent, MAX_EXACT_WATCHERS_PER_STATE, NUM_SHARDS};

use crate::solver::memory_report::{arc_bytes, state_bytes, vec_bytes};
type StateMap = PreHashedBucketMap<Arc<PersistentState>, WatchList>;
#[derive(Default)]
struct WatchList {
    watchers: Vec<ExactWatcher>,
    // Concrete keys borrow a published lazy allocation. A canonical
    // box corner exists only in this index and owns its state charge.
    key_bytes: usize,
}
impl WatchList {
    fn bytes(&self) -> usize {
        self.key_bytes + vec_bytes(&self.watchers)
    }
}

#[derive(Debug, Clone, Copy)]
struct ExactWatcher {
    parent: NodeId,
    group_id: CellGroupId,
    outcome_idx: u32,
    kind: u8,
}

pub(crate) struct ExactWatcherStore {
    shards: Box<[RwLock<StateMap>]>,
    total: AtomicUsize,
    pub(crate) memory: Arc<crate::solver::memory_budget::MemoryBudget>,
}

impl ExactWatcherStore {
    pub(crate) fn heap_bytes(
        &self,
        seen: &mut crate::solver::memory_report::SharedAllocations,
        count: &mut usize,
    ) -> usize {
        use crate::solver::memory_report::{shard_bytes, vec_bytes};
        shard_bytes(&self.shards, |state, watchers| {
            let watchers = &watchers.watchers;
            *count += watchers.len();
            seen.state_bytes(state) + vec_bytes(watchers)
        })
    }

    pub(crate) fn new() -> Self {
        let shards = (0..NUM_SHARDS)
            .map(|_| RwLock::new(StateMap::new()))
            .collect();
        Self {
            shards,
            total: AtomicUsize::new(0),
            memory: Default::default(),
        }
    }

    #[inline]
    fn write_hash(&self, hash: u64) -> RwLockWriteGuard<'_, StateMap> {
        self.shards[shard_for_hash(hash, NUM_SHARDS)]
            .write()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Registers one exact watcher when the global and per-state caps allow it.
    pub(crate) fn register(
        &self,
        state: Arc<PersistentState>,
        parent: NodeId,
        group_id: CellGroupId,
        outcome_idx: u32,
        kind: u8,
    ) -> bool {
        if self.total.load(Ordering::Acquire) >= MAX_EXACT_LAZY_WATCHERS_TOTAL {
            return false;
        }
        let hash = fx_hash(&*state);
        let mut map = self.write_hash(hash);
        let state_ref = &*state;
        let old = map.storage_at(hash);
        let item =
            map.get_or_insert_with(hash, state_ref, || Arc::clone(&state), WatchList::default);
        let before = old + item.bytes();
        let list = &mut item.watchers;
        if list.is_empty() && kind != 0 {
            item.key_bytes = arc_bytes(&state) + state_bytes(&state);
        }
        if list.len() >= MAX_EXACT_WATCHERS_PER_STATE {
            return false;
        }
        list.push(ExactWatcher {
            parent,
            group_id,
            outcome_idx,
            kind,
        });
        let bytes = item.bytes();
        self.memory.resize(before, map.storage_at(hash) + bytes);
        self.total.fetch_add(1, Ordering::AcqRel);
        true
    }

    /// Removes and reports every watcher for `state`.
    pub(crate) fn take_for_state(
        &self,
        state: &PersistentState,
        node_id: NodeId,
        out: &mut Vec<ExactWakeEvent>,
    ) -> usize {
        let hash = fx_hash(state);
        let removed = {
            let mut map = self.write_hash(hash);
            let before = map.storage_at(hash);
            let removed = map.remove(hash, state).unwrap_or_default();
            self.memory
                .resize(before + removed.bytes(), map.storage_at(hash));
            removed.watchers
        };
        for w in &removed {
            out.push(ExactWakeEvent {
                parent: w.parent,
                group_id: w.group_id,
                outcome_idx: w.outcome_idx,
                kind: w.kind,
                target: node_id,
            });
        }
        if !removed.is_empty() {
            self.total.fetch_sub(removed.len(), Ordering::AcqRel);
        }
        removed.len()
    }
}
