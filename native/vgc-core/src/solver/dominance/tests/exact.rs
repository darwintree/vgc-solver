//! Exact watcher cap, interned attachment and post-lock helper tests.

use std::sync::RwLock;

use super::support::*;
use crate::solver::arena::cell::BoundedOutcome;
use crate::solver::arena::{ChunkedArena, NodeId, SearchNode};
use crate::solver::dominance::{apply_exact_wakes, apply_lazy_wakes, LazyWakeEvent};

fn parent_with(outcomes: Vec<BoundedOutcome>) -> (ChunkedArena, NodeId, u32) {
    let arena = arena_of(&[state(100, [16, 16, 16, 16]), state(90, [16, 16, 16, 16])]);
    let parent = arena.get(NodeId(0));
    let mut matrix = crate::solver::arena::cell::NodeMatrix::new(1, 1);
    let (gid, _) = matrix.get_or_create_group(0, 0);
    matrix.group_mut(gid).outcomes = Some(outcomes);
    let _ = parent.matrix.set(RwLock::new(matrix));
    (arena, NodeId(0), gid)
}

#[test]
fn exact_watcher_per_state_cap_and_take() {
    let index = crate::solver::dominance::DominanceIndex::new();
    let arena = ChunkedArena::new();
    let snap = state(50, [16, 16, 16, 16]);
    for _ in 0..200 {
        index.register_lazy_watchers(
            &arena,
            snap.clone(),
            None,
            NodeId(0),
            0,
            0,
            0,
            0,
            false,
            -1.0,
            1.0,
        );
    }
    let mut wakes = Vec::new();
    index.on_node_interned(&snap, NodeId(7), &mut wakes);
    assert_eq!(wakes.len(), 128);
    assert!(wakes.iter().all(|w| w.target == NodeId(7)));
    let mut again = Vec::new();
    index.on_node_interned(&snap, NodeId(7), &mut again);
    assert!(again.is_empty());
}

#[test]
fn apply_exact_wakes_attaches_child_and_parent_link() {
    let snapshot = state(90, [16, 16, 16, 16]);
    let (arena, parent, gid) = parent_with(vec![]);
    let lazy = BoundedOutcome::concrete_lazy(0.5, snapshot.clone(), 0);
    {
        let lock = arena.get(parent).matrix.get().unwrap();
        let mut m = lock.write().unwrap();
        m.groups[gid as usize].outcomes = Some(vec![lazy]);
    }
    let index = crate::solver::dominance::DominanceIndex::new();
    index.register_lazy_watchers(
        &arena,
        snapshot,
        None,
        NodeId(0),
        gid,
        0,
        0,
        0,
        false,
        -1.0,
        1.0,
    );
    let mut wakes = Vec::new();
    index.on_node_interned(&arena.get(NodeId(1)).state, NodeId(1), &mut wakes);
    let mut dirty = Vec::new();
    assert_eq!(
        apply_exact_wakes(&test_ctx(), &arena, &wakes, &mut dirty),
        1
    );
    let lock = arena.get(parent).matrix.get().unwrap();
    let m = lock.read().unwrap();
    let outcome = &m.groups[gid as usize].outcomes.as_ref().unwrap()[0];
    assert_eq!(outcome.child, Some(NodeId(1)));
    assert!(outcome.lazy_snapshot.is_none());
    assert_eq!(arena.get(NodeId(1)).snapshot_parents().len(), 1);
}

#[test]
fn apply_lazy_wakes_clamps_lower_against_upper() {
    let (arena, parent, gid) = parent_with(vec![]);
    let snapshot = state(90, [16, 16, 16, 16]);
    let mut bo = BoundedOutcome::concrete_lazy(0.5, snapshot, 0);
    bo.lazy_lower = Some(-0.5);
    bo.lazy_upper = Some(0.25);
    {
        let lock = arena.get(parent).matrix.get().unwrap();
        let mut m = lock.write().unwrap();
        m.groups[gid as usize].outcomes = Some(vec![bo]);
    }
    let wake = LazyWakeEvent {
        parent: NodeId(0),
        group_id: gid,
        outcome_idx: 0,
        kind: 0,
        lower: Some((0.6, 3, 0, false, Default::default())),
        upper: None,
    };
    let mut dirty = Vec::new();
    assert_eq!(apply_lazy_wakes(&arena, &[wake], &mut dirty), 1);
    let lock = arena.get(parent).matrix.get().unwrap();
    let m = lock.read().unwrap();
    let outcome = &m.groups[gid as usize].outcomes.as_ref().unwrap()[0];
    assert_eq!(outcome.lazy_lower, Some(0.25));
    assert_eq!(outcome.lazy_lower_depth, 3);
}

fn event(kind: u8) -> LazyWakeEvent {
    LazyWakeEvent {
        parent: NodeId(0),
        group_id: 0,
        outcome_idx: 0,
        kind,
        lower: None,
        upper: None,
    }
}

pub(in crate::solver::dominance) fn lazy_box() -> BoundedOutcome {
    use crate::solver::signatures::{
        box_outcome::make_box_or_singleton, AxisMonoMode, MultiHpAxis, SolverTransitionOutcome,
    };
    use crate::state::HpEntry;
    let entries = [80, 90]
        .into_iter()
        .map(|hp| HpEntry { hp, prob: 0.5 })
        .collect();
    let axis = MultiHpAxis::new(0, 0, entries, AxisMonoMode::Unconditional, false, false);
    let SolverTransitionOutcome::MonotoneBox(data) =
        make_box_or_singleton(&test_ctx(), 0, &state(90, [16; 4]).into(), 0.5, vec![axis])
    else {
        unreachable!()
    };
    let mut outcome = BoundedOutcome::monotone_box(data);
    outcome.lazy_lower = Some(-1.0);
    outcome.lazy_upper = Some(1.0);
    outcome
}

#[test]
fn lazy_kind1_respects_no_faint_request() {
    let (arena, parent, gid) = parent_with(vec![]);
    let mut bo = lazy_box();
    bo.lower_req_no_faint_mask = 0b001;
    bo.lazy_lower = Some(0.0);
    {
        let lock = arena.get(parent).matrix.get().unwrap();
        let mut m = lock.write().unwrap();
        m.groups[gid as usize].outcomes = Some(vec![bo]);
    }
    let mut wake = event(1);
    wake.lower = Some((0.5, 2, 0b001, false, Default::default()));
    let mut dirty = Vec::new();
    assert_eq!(apply_lazy_wakes(&arena, &[wake], &mut dirty), 0);

    let mut wake = event(1);
    wake.lower = Some((0.5, 2, 0, false, Default::default()));
    assert_eq!(apply_lazy_wakes(&arena, &[wake], &mut dirty), 1);
    let _: fn(&SearchNode) -> _ = |_| ();
}

#[test]
fn lazy_kind1_respects_no_drain_request() {
    let (arena, parent, gid) = parent_with(vec![]);
    let mut bo = lazy_box();
    bo.lower_req_no_drain = true;
    bo.lazy_lower = Some(0.0);
    {
        let lock = arena.get(parent).matrix.get().unwrap();
        let mut m = lock.write().unwrap();
        m.groups[gid as usize].outcomes = Some(vec![bo]);
    }
    let mut dirty = Vec::new();
    let mut wake = event(1);
    wake.lower = Some((0.5, 2, 0, true, Default::default()));
    assert_eq!(apply_lazy_wakes(&arena, &[wake], &mut dirty), 0);
    let mut wake = event(1);
    wake.lower = Some((0.5, 2, 0, false, Default::default()));
    assert_eq!(apply_lazy_wakes(&arena, &[wake], &mut dirty), 1);
}

#[test]
fn apply_exact_wakes_for_kind2_sets_upper_child() {
    let (arena, parent, gid) = parent_with(vec![]);
    let bo = lazy_box();
    {
        let lock = arena.get(parent).matrix.get().unwrap();
        let mut m = lock.write().unwrap();
        m.groups[gid as usize].outcomes = Some(vec![bo]);
    }
    let index = crate::solver::dominance::DominanceIndex::new();
    index.register_lazy_watchers(
        &arena,
        state(90, [16, 16, 16, 16]),
        None,
        NodeId(0),
        gid,
        0,
        2,
        0,
        false,
        -1.0,
        1.0,
    );
    let mut wakes = Vec::new();
    index.on_node_interned(&arena.get(NodeId(1)).state, NodeId(1), &mut wakes);
    let mut dirty = Vec::new();
    assert_eq!(
        apply_exact_wakes(&test_ctx(), &arena, &wakes, &mut dirty),
        1
    );
    let lock = arena.get(parent).matrix.get().unwrap();
    let m = lock.read().unwrap();
    let outcome = &m.groups[gid as usize].outcomes.as_ref().unwrap()[0];
    assert_eq!(outcome.upper_child, Some(NodeId(1)));
    assert!(outcome.has_corner(false));
}

#[test]
fn apply_lazy_wakes_coalesces_multiple_events_per_parent() {
    let snap_a = state(90, [16, 16, 16, 16]);
    let snap_b = state(80, [16, 16, 16, 16]);
    let arena = arena_of(&[
        state(100, [16, 16, 16, 16]),
        state(110, [16, 16, 16, 16]),
        snap_a.clone(),
    ]);
    for pid in [NodeId(0), NodeId(1)] {
        let mut matrix = crate::solver::arena::cell::NodeMatrix::new(1, 1);
        let (gid, _) = matrix.get_or_create_group(0, 0);
        let mut o0 = BoundedOutcome::concrete_lazy(0.5, snap_a.clone(), 0);
        o0.uid = 10;
        let mut o1 = BoundedOutcome::concrete_lazy(0.5, snap_b.clone(), 0);
        o1.uid = 11;
        matrix.group_mut(gid).outcomes = Some(vec![o0, o1]);
        let _ = arena.get(pid).matrix.set(RwLock::new(matrix));
    }
    let wakes = [
        LazyWakeEvent {
            parent: NodeId(0),
            group_id: 0,
            outcome_idx: 10,
            kind: 0,
            lower: Some((0.4, 2, 0, false, Default::default())),
            upper: None,
        },
        LazyWakeEvent {
            parent: NodeId(1),
            group_id: 0,
            outcome_idx: 10,
            kind: 0,
            lower: None,
            upper: Some((-0.2, 3, 0, false, Default::default())),
        },
        LazyWakeEvent {
            parent: NodeId(0),
            group_id: 0,
            outcome_idx: 11,
            kind: 0,
            lower: Some((0.7, 2, 0, false, Default::default())),
            upper: None,
        },
    ];
    let mut dirty = Vec::new();
    assert_eq!(apply_lazy_wakes(&arena, &wakes, &mut dirty), 3);
    assert_eq!(dirty.len(), 2);
    assert!(dirty.contains(&NodeId(0)) && dirty.contains(&NodeId(1)));
    let m0 = arena.get(NodeId(0)).matrix.get().unwrap().read().unwrap();
    let outs0 = m0.groups[0].outcomes.as_ref().unwrap();
    assert_eq!(outs0[0].lazy_lower, Some(0.4));
    assert_eq!(outs0[1].lazy_lower, Some(0.7));
    let m1 = arena.get(NodeId(1)).matrix.get().unwrap().read().unwrap();
    assert_eq!(
        m1.groups[0].outcomes.as_ref().unwrap()[0].lazy_upper,
        Some(-0.2)
    );
}

#[test]
fn concurrent_corner_attachments_preserve_valid_provenance_and_link_once() {
    use crate::solver::dominance::ExactWakeEvent;
    use crate::solver::pp_domain::PpDomainId;
    let mut outcome = lazy_box();
    outcome.uid = 42;
    outcome.lazy_upper = Some(0.375);
    outcome.lazy_upper_depth = 5;
    outcome.lazy_upper_used_drain = true;
    outcome.lazy_upper_faint_mask = 2;
    outcome.lazy_upper_pp_domain = PpDomainId::UNIVERSAL;
    let (arena, parent, group_id) = parent_with(vec![outcome]);
    let ctx = test_ctx();
    let wake = ExactWakeEvent {
        parent,
        group_id,
        outcome_idx: 42,
        kind: 2,
        target: NodeId(1),
    };
    let batch = [
        ExactWakeEvent { kind: 1, ..wake },
        ExactWakeEvent {
            outcome_idx: 41,
            ..wake
        },
        wake,
    ];
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    apply_exact_wakes(&ctx, &arena, &batch, &mut vec![])
                })
            })
            .collect();
        assert_eq!(
            handles.into_iter().map(|h| h.join().unwrap()).sum::<u64>(),
            1
        );
    });
    let matrix = arena.get(parent).matrix.get().unwrap().read().unwrap();
    let o = matrix.outcome(group_id, 0).unwrap();
    assert_eq!(o.upper_child, Some(wake.target));
    assert!(o.has_lazy_corner(true));
    assert_eq!(o.valid_box_upper, Some(0.375));
    assert_eq!(o.valid_box_upper_depth, 5);
    assert_eq!(o.valid_box_upper_pp_domain, PpDomainId::UNIVERSAL);
    assert_eq!(o.valid_box_upper_faint_mask, 2);
    assert!(o.valid_box_upper_used_drain);
    drop(matrix);
    assert_eq!(arena.get(wake.target).snapshot_parents().len(), 1);
}
