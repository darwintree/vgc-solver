//! Limits only optional joint subscriptions. A rejected subscription leaves
//! the existing certified endpoints available for on-demand requery.
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub(super) const LIVE_WATCHERS: usize = 524_288;
pub(super) const LAZY_GROUPS: usize = 16_384;

/// Counts live entries plus reservations in progress. Shard and subscriber
/// locks publish the actual data, so the CAS only needs atomicity.
#[derive(Default, Debug)]
pub(super) struct Budget<const LIMIT: usize>(AtomicUsize);

impl<const LIMIT: usize> Budget<LIMIT> {
    pub(super) fn reserve(&self) -> bool {
        self.0
            .fetch_update(Relaxed, Relaxed, |n| (n < LIMIT).then_some(n + 1))
            .is_ok()
    }

    pub(super) fn release(&self, count: usize) {
        self.0
            .fetch_update(Relaxed, Relaxed, |n| n.checked_sub(count))
            .expect("joint reservation underflow");
    }

    pub(super) fn used(&self) -> usize {
        self.0.load(Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        JointMonoPpSignature, JointShardStore, NodeId, PpDomainId, PropagationOutput,
        MAX_JOINT_LAZY_WATCHERS,
    };
    use super::*;
    use crate::solver::arena::{BoundedOutcome, ChunkedArena, NodeMatrix};
    use crate::solver::dominance::{
        apply_exact_wakes,
        tests::exact::lazy_box,
        tests::support::test_ctx,
        tests::support::{arena_of, joint_sig, state},
        DominanceIndex, ExactWakeEvent,
    };

    fn sig(hp: u16) -> JointMonoPpSignature {
        joint_sig(state(hp, [16; 4]), [100, -100], [16; 4], [0; 2])
    }

    fn watched_arena(hp: u16) -> ChunkedArena {
        let arena = arena_of(&[state(hp, [16; 4]), state(90, [16; 4]), state(90, [16; 4])]);
        let mut matrix = NodeMatrix::new(1, 1);
        let gid = matrix.get_or_create_group(0, 0).0;
        let mut concrete = BoundedOutcome::concrete_lazy(0.5, state(90, [16; 4]), 0);
        concrete.uid = 1;
        let mut corners = lazy_box();
        corners.uid = 2;
        matrix.group_mut(gid).outcomes = Some(vec![concrete, corners]);
        arena
            .get(NodeId(1))
            .matrix
            .set(std::sync::RwLock::new(matrix))
            .unwrap();
        arena
    }

    fn subscribe(
        arena: &ChunkedArena,
        store: &JointShardStore,
        sig: &JointMonoPpSignature,
        kind: u8,
    ) -> bool {
        store.register_lazy_watcher(
            arena,
            sig,
            NodeId(1),
            0,
            if kind == 0 { 1 } else { 2 },
            kind,
            0,
            false,
            -1.0,
            1.0,
        )
    }

    #[test]
    fn concurrent_admission_and_removal_balance_both_watcher_counts() {
        let arena = watched_arena(90);
        let index = DominanceIndex::new();
        let store = &index.joint;
        // Reserve all but two slots without allocating half a million test records.
        for _ in 0..LIVE_WATCHERS - 2 {
            assert!(store.lazy_watchers.reserve());
        }
        let s = sig(90);
        assert!(subscribe(&arena, store, &s, 0));
        std::thread::scope(|scope| {
            let joins: Vec<_> = (0..12)
                .map(|_| scope.spawn(|| subscribe(&arena, store, &s, 1)))
                .collect();
            let admitted = joins
                .into_iter()
                .map(|j| usize::from(j.join().unwrap()))
                .sum::<usize>();
            assert_eq!(admitted, 1);
        });
        let group = store.get_group(&s).unwrap();
        assert_eq!(group.watcher_count.used(), 2);
        assert_eq!(store.lazy_groups.used(), 1);
        assert!(!subscribe(&arena, store, &sig(80), 2));
        let snapshot = state(80, [16; 4]);
        index.register_lazy_watchers(
            &arena,
            snapshot.clone(),
            Some(&sig(80)),
            NodeId(1),
            0,
            4,
            0,
            0,
            false,
            -1.0,
            1.0,
        );
        let mut exact = vec![];
        index.on_node_interned(&snapshot, NodeId(3), &mut exact);
        assert_eq!(exact.len(), 1);
        assert_eq!(store.lazy_groups.used(), 1);

        let source = NodeId(0);
        let node = arena.get(source);
        node.joint_sig.set(Some(s.clone())).unwrap();
        store.register(&arena, None, source).unwrap();
        assert_eq!(store.lazy_groups.used(), 0);
        node.bound.publish(
            &arena.domains,
            true,
            (1.0, 2, 0, false, PpDomainId::UNIVERSAL),
        );
        let mut out = PropagationOutput::default();
        store.propagate(&arena, source, None, &mut out);
        assert_eq!(out.lazy_wakes.len(), 2);
        store.propagate(&arena, source, None, &mut out);
        assert_eq!(group.watcher_count.used(), 0);
        assert_eq!(store.lazy_watchers.used(), LIVE_WATCHERS - 2);
        assert!(subscribe(&arena, store, &s, 2));
        assert!(subscribe(&arena, store, &sig(80), 0));
        assert!(!subscribe(&arena, store, &sig(70), 1));
        store.lazy_watchers.release(LIVE_WATCHERS - 2);
        let mut counts = Default::default();
        store.heap_bytes(&mut counts);
        assert_eq!(
            (
                counts.joint_groups,
                counts.joint_lazy_only_groups,
                counts.joint_watchers
            ),
            (2, 1, 2)
        );
    }

    #[test]
    fn group_limit_rejects_only_new_lazy_groups_and_activation_releases_once() {
        let arena = watched_arena(80);
        let store = JointShardStore::new();
        for _ in 0..LAZY_GROUPS - 1 {
            assert!(store.lazy_groups.reserve());
        }
        let s = sig(90);
        assert!(subscribe(&arena, &store, &s, 1));
        assert!(subscribe(&arena, &store, &s, 2));
        assert!(!subscribe(&arena, &store, &sig(80), 0));
        assert_eq!(store.lazy_watchers.used(), 2);
        let group = store.get_group(&s).unwrap();
        for _ in 2..MAX_JOINT_LAZY_WATCHERS {
            assert!(group.watcher_count.reserve());
        }
        assert!(!subscribe(&arena, &store, &s, 1));
        assert_eq!(store.lazy_watchers.used(), 2);
        group.watcher_count.release(MAX_JOINT_LAZY_WATCHERS - 2);

        for (i, hp) in [80, 90, 90].into_iter().enumerate() {
            arena
                .get(NodeId(i as u32))
                .joint_sig
                .set(Some(sig(hp)))
                .unwrap();
        }
        store.register(&arena, None, NodeId(0)).unwrap();
        assert!(subscribe(&arena, &store, &sig(80), 0));
        assert_eq!(store.lazy_groups.used(), LAZY_GROUPS);
        std::thread::scope(|scope| {
            for i in 1..=2 {
                let (store, arena) = (&store, &arena);
                scope.spawn(move || store.register(arena, None, NodeId(i)).unwrap());
            }
        });
        assert_eq!(store.lazy_groups.used(), LAZY_GROUPS - 1);
        assert!(subscribe(&arena, &store, &sig(70), 1));
        assert!(!subscribe(&arena, &store, &sig(60), 1));
        assert_eq!(store.lazy_watchers.used(), 4);
    }

    #[test]
    fn capped_admission_recovers_resolved_and_split_slots() {
        for global in [true, false] {
            let arena = watched_arena(90);
            let store = JointShardStore::new();
            let s = sig(90);
            assert!(subscribe(&arena, &store, &s, 1));
            assert!(subscribe(&arena, &store, &s, 2));
            let group = store.get_group(&s).unwrap();
            if global {
                for _ in 2..LIVE_WATCHERS {
                    assert!(store.lazy_watchers.reserve());
                }
            } else {
                for _ in 2..MAX_JOINT_LAZY_WATCHERS {
                    assert!(group.watcher_count.reserve());
                }
            }
            let attach = |outcome_idx, kind| {
                let wake = ExactWakeEvent {
                    parent: NodeId(1),
                    group_id: 0,
                    outcome_idx,
                    kind,
                    target: NodeId(0),
                };
                assert_eq!(
                    apply_exact_wakes(&test_ctx(), &arena, &[wake], &mut vec![]),
                    1
                );
            };
            attach(2, 2);
            assert!(subscribe(&arena, &store, &s, 0));
            assert!(!subscribe(&arena, &store, &s, 0)); // lower side is still live
            {
                let mut m = arena.get(NodeId(1)).matrix.get().unwrap().write().unwrap();
                let mut replacement = lazy_box();
                replacement.uid = 3;
                m.group_mut(0).outcomes.as_mut().unwrap()[1] = replacement;
            }
            let watch_new = |kind| {
                store.register_lazy_watcher(&arena, &s, NodeId(1), 0, 3, kind, 0, false, -1.0, 1.0)
            };
            assert!(watch_new(1));
            attach(1, 0);
            assert!(watch_new(2));
            assert!(!watch_new(2));
            if global {
                store.lazy_watchers.release(LIVE_WATCHERS - 2);
            } else {
                group.watcher_count.release(MAX_JOINT_LAZY_WATCHERS - 2);
            }
            assert_eq!(store.lazy_watchers.used(), 2);
            assert_eq!(group.watcher_count.used(), 2);
            let mut counts = Default::default();
            store.heap_bytes(&mut counts);
            assert_eq!(counts.joint_watchers, 2);
        }
    }
}
