//! Retained heap model shared with memory_report. The counter covers published
//! storage plus short-lived reservations. Workers synchronize publication using
//! the owning data structure's lock, never the byte counter.
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use super::arena::BoundedOutcome;
use super::memory_report::SharedAllocations;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocationStop {
    Nodes,
    Memory,
}
pub type InternResult<T> = Result<T, AllocationStop>;

#[derive(Debug, Default)]
pub struct MemoryBudget {
    retained_bytes: AtomicUsize,
    // One advance owns the graph until all its workers join. Proof and
    // subscription helpers share this ceiling without owning the advance.
    cache_limit: AtomicUsize,
}

impl MemoryBudget {
    pub(crate) fn set_cache_limit(&self, cap: usize) {
        self.cache_limit.store(cap, Relaxed);
    }

    pub(crate) fn admit_cache(&self, bytes: usize) -> bool {
        self.admit(bytes, self.cache_limit.load(Relaxed))
    }

    pub fn bytes(&self) -> usize {
        self.retained_bytes.load(Relaxed)
    }

    pub(crate) fn add(&self, bytes: usize) {
        if bytes != 0 {
            self.retained_bytes.fetch_add(bytes, Relaxed);
        }
    }

    pub(crate) fn resize(&self, old: usize, new: usize) {
        if new > old {
            self.add(new - old);
        } else if old > new {
            self.retained_bytes.fetch_sub(old - new, Relaxed);
        }
    }

    pub(crate) fn admit(&self, bytes: usize, cap: usize) -> bool {
        if cap == 0 {
            self.add(bytes);
            return true;
        }
        self.retained_bytes
            .fetch_update(Relaxed, Relaxed, |n| {
                n.checked_add(bytes).filter(|&sum| sum <= cap)
            })
            .is_ok()
    }
}

/// A formatted distribution creates fresh backing. Sharing (axis slices,
/// peeled states and tail cursors) stays within its equivalence group. The
/// concrete exact-watcher key borrows that group's charge until attachment.
/// Reconcile by allocation identity on replacement, independent of temporary
/// Arc clones held by other workers.
pub(crate) fn backing_bytes<'a>(outcomes: impl IntoIterator<Item = &'a BoundedOutcome>) -> usize {
    let mut seen = SharedAllocations::default();
    let mut bytes = 0;
    for o in outcomes {
        if let Some(s) = &o.lazy_snapshot {
            bytes += seen.state_bytes(s);
        }
        if let Some(data) = &o.box_data {
            if let Some((payload, tail)) = seen.box_bytes(data) {
                bytes += payload + tail;
            }
        }
    }
    bytes
}
