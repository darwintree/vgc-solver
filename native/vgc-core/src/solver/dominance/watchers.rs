//! 64-way sharded exact lazy-watcher store.
//!
//! Keyed by the interned state. A global atomic counts all watchers and caps
//! them at MAX_EXACT_LAZY_WATCHERS_TOTAL, per-state lists at 128 entries.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock, RwLockWriteGuard};

use rustc_hash::FxHashMap;

use crate::solver::arena::{CellGroupId, NodeId, MAX_EXACT_LAZY_WATCHERS_TOTAL};
use crate::state::PersistentState;

use super::{shard_index, ExactWakeEvent, MAX_EXACT_WATCHERS_PER_STATE, NUM_SHARDS};

type StateMap = FxHashMap<Arc<PersistentState>, Vec<ExactWatcher>>;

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
}

impl ExactWatcherStore {
    pub(crate) fn new() -> Self {
        let shards = (0..NUM_SHARDS)
            .map(|_| RwLock::new(StateMap::default()))
            .collect();
        Self {
            shards,
            total: AtomicUsize::new(0),
        }
    }

    fn write(&self, key: &PersistentState) -> RwLockWriteGuard<'_, StateMap> {
        self.shards[shard_index(key)]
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
        let mut map = self.write(&state);
        let list = map.entry(state).or_default();
        if list.len() >= MAX_EXACT_WATCHERS_PER_STATE {
            return false;
        }
        list.push(ExactWatcher {
            parent,
            group_id,
            outcome_idx,
            kind,
        });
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
        let removed = {
            let mut map = self.write(state);
            map.remove(state).unwrap_or_default()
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
