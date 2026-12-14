//! Reclaim obsolete subscriptions only when admission would otherwise fail.
//! Matrix locks never overlap a subscriber, witness or shard lock.
use super::*;
use crate::solver::arena::CellGroupId;
use crate::solver::dominance::{
    apply::outcome_index,
    joint::{
        budget::{Budget, LIVE_WATCHERS},
        JointGroup,
    },
};
use rustc_hash::FxHashSet;
use std::sync::atomic::{AtomicBool, Ordering};

const MIN_BACKOFF_SCAN: usize = 32;
const MAX_EMPTY_SWEEP_BACKOFF: u32 = 16_384;

struct SweepGuard<'a>(&'a AtomicBool);

impl Drop for SweepGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Target(NodeId, CellGroupId, u32, u8);

impl Target {
    fn of(w: &JointLazyWatcher) -> Self {
        Self(w.parent, w.group_id, w.outcome_idx, w.kind)
    }

    fn live(self, arena: &ChunkedArena) -> bool {
        let Self(parent, group, uid, kind) = self;
        let Some(lock) = arena.try_get(parent).and_then(|node| node.matrix.get()) else {
            return false;
        };
        let matrix = lock.read().unwrap_or_else(|e| e.into_inner());
        let Some(outcomes) = matrix
            .groups
            .get(group as usize)
            .and_then(|g| g.outcomes.as_ref())
        else {
            return false;
        };
        let Some(index) = outcome_index(outcomes, uid) else {
            return false;
        };
        let o = &outcomes[index];
        match kind {
            0 => o.child.is_none() && o.lazy_snapshot.is_some(),
            1 | 2 => o.has_lazy_corner(kind == 1),
            _ => false,
        }
    }
}

// UIDs are stable across splices and a resolved slot never reopens. Match
// targets again under the lock since propagation may have swapped entries.
fn prune<H>(
    hot: &mut Vec<H>,
    cold: &mut Vec<JointLazyWatcher>,
    stale: &FxHashSet<Target>,
) -> usize {
    let before = cold.len();
    for i in (0..before).rev() {
        if stale.contains(&Target::of(&cold[i])) {
            hot.swap_remove(i);
            cold.swap_remove(i);
        }
    }
    before - cold.len()
}

impl JointGroup {
    pub(in crate::solver::dominance::joint) fn try_sweep_stale(
        &self,
        arena: &ChunkedArena,
        global: &Budget<LIVE_WATCHERS>,
    ) -> usize {
        let mut cur = self.sweep_backoff.load(Ordering::Relaxed);
        while cur > 0 {
            match self.sweep_backoff.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return 0,
                Err(next) => cur = next,
            }
        }
        if self
            .sweeping
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return 0;
        }
        let _guard = SweepGuard(&self.sweeping);
        if self.sweep_backoff.load(Ordering::Relaxed) > 0 {
            return 0;
        }
        let (scanned, removed) = self.sweep_stale(arena);
        if removed == 0 && scanned >= MIN_BACKOFF_SCAN {
            let backoff = (scanned.saturating_mul(4)).min(MAX_EMPTY_SWEEP_BACKOFF as usize) as u32;
            self.sweep_backoff.store(backoff, Ordering::Relaxed);
        }
        drop(_guard);
        self.release_watchers(global, removed);
        removed
    }

    fn sweep_stale(&self, arena: &ChunkedArena) -> (usize, usize) {
        let mut targets = Vec::new();
        {
            let list = self.concrete.lock().unwrap_or_else(|e| e.into_inner());
            targets.extend(list.cold.iter().map(Target::of));
        }
        let corners = [
            (&self.lower_corners, &self.lower_corners_meta),
            (&self.upper_corners, &self.upper_corners_meta),
        ];
        for (lock, _) in corners {
            let list = lock.lock().unwrap_or_else(|e| e.into_inner());
            targets.extend(list.cold.iter().map(Target::of));
        }
        let scanned = targets.len();
        let stale: FxHashSet<_> = targets.into_iter().filter(|t| !t.live(arena)).collect();
        if stale.is_empty() {
            return (scanned, 0);
        }
        let mut removed = 0;
        {
            let list = &mut *self.concrete.lock().unwrap_or_else(|e| e.into_inner());
            let before = list.retained();
            removed += prune(&mut list.hot, &mut list.cold, &stale);
            arena.memory.resize(before, list.retained());
            if removed != 0 {
                list.rebuild(&self.concrete_meta);
            }
        }
        for (lock, meta) in corners {
            let list = &mut *lock.lock().unwrap_or_else(|e| e.into_inner());
            let before = list.retained();
            let n = prune(&mut list.hot, &mut list.cold, &stale);
            arena.memory.resize(before, list.retained());
            if n > 0 {
                list.ext = match list.side {
                    Side::Lower => list.hot.iter().fold(DEFAULT_UPPER, |v, h| v.min(h.eff)),
                    Side::Upper => list.hot.iter().fold(DEFAULT_LOWER, |v, h| v.max(h.eff)),
                };
                list.rebuild_env();
                meta.store(list.cold.len(), list.ext);
                removed += n;
            }
        }
        (scanned, removed)
    }
}
