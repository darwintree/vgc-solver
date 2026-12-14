//! Monotone H1 / H2 / TwoD / ND dominance tests.

use super::support::*;
use crate::solver::arena::{
    BoundSnapshot, ChunkedArena, NodeId, SearchNode, DEFAULT_UPPER, EPSILON,
};
use crate::solver::dominance::monotone::MonotoneShardStore;
use crate::solver::dominance::PropagationOutput;
use crate::solver::pp_domain::PpDomainId;
use crate::solver::signatures::MonotoneKind;

fn bound(node: &SearchNode) -> BoundSnapshot {
    node.bound.read()
}

fn prop(store: &MonotoneShardStore, arena: &ChunkedArena, id: NodeId) -> PropagationOutput {
    let mut out = PropagationOutput::default();
    store.propagate(arena, id, None, &mut out);
    out
}

fn h1_arena() -> (ChunkedArena, NodeId, NodeId) {
    let key = state(100, [16, 16, 16, 16]);
    let arena = arena_of(&[key.clone(), key.clone()]);
    let (a, b) = (NodeId(0), NodeId(1));
    let _ = arena
        .get(a)
        .mono_sig
        .set(Some(mono_sig(key.clone(), 100, MonotoneKind::H1)));
    let _ = arena
        .get(b)
        .mono_sig
        .set(Some(mono_sig(key, 120, MonotoneKind::H1)));
    (arena, a, b)
}

#[test]
fn h1_lower_moves_to_larger_hp_and_upper_to_smaller() {
    let (arena, a, b) = h1_arena();
    let store = MonotoneShardStore::new();
    store.register(&arena, None, a).unwrap();
    store.register(&arena, None, b).unwrap();

    arena.get(a).bound.update_lower(0.4, 1, 0, false);
    let out = prop(&store, &arena, a);
    assert!((bound(arena.get(b)).lower - 0.4).abs() <= EPSILON);
    assert!(out.monotone_updates >= 1);

    arena.get(b).bound.update_upper(0.8, 1, 0, false);
    prop(&store, &arena, b);
    assert!((bound(arena.get(a)).upper - 0.8).abs() <= EPSILON);
}

#[test]
fn h2_lower_moves_to_smaller_opponent_hp_only() {
    // Coordinate is -h2, so lower transfers to smaller P2 HP and upper to larger.
    let key = state(100, [16, 16, 16, 16]);
    let arena = arena_of(&[key.clone(), key.clone(), key.clone()]);
    let (mid, small, large) = (NodeId(0), NodeId(1), NodeId(2));
    for (id, h2) in [(mid, 100), (small, 80), (large, 120)] {
        let _ = arena
            .get(id)
            .mono_sig
            .set(Some(mono_sig(key.clone(), h2, MonotoneKind::H2)));
    }
    let store = MonotoneShardStore::new();
    for id in [mid, small, large] {
        store.register(&arena, None, id).unwrap();
    }

    arena.get(mid).bound.update_lower(0.35, 1, 0, false);
    prop(&store, &arena, mid);
    assert!((bound(arena.get(small)).lower - 0.35).abs() <= EPSILON);
    assert!((bound(arena.get(large)).lower + 1.0).abs() <= EPSILON);

    arena.get(mid).bound.update_upper(0.75, 1, 0, false);
    prop(&store, &arena, mid);
    assert!((bound(arena.get(large)).upper - 0.75).abs() <= EPSILON);
    assert!((bound(arena.get(small)).upper - 1.0).abs() <= EPSILON);
}

#[test]
fn root_is_never_updated_by_peers() {
    let (arena, a, b) = h1_arena();
    let store = MonotoneShardStore::new();
    store.register(&arena, Some(a), a).unwrap();
    store.register(&arena, Some(a), b).unwrap();
    arena.get(a).bound.update_lower(0.25, 1, 0, false);
    let mut out = PropagationOutput::default();
    store.propagate(&arena, a, Some(a), &mut out);
    // Source equals root: peers may still be tightened, root stays at 0.25.
    assert!((bound(arena.get(a)).lower - 0.25).abs() <= EPSILON);
}

#[test]
fn two_d_frontier_dominates_wider_hp_region() {
    let key = state(100, [16, 16, 16, 16]);
    let arena = arena_of(&[key.clone(), key.clone(), key.clone()]);
    let (source, covered, outside) = (NodeId(0), NodeId(1), NodeId(2));
    for (id, h1, h2) in [(source, 90, 110), (covered, 100, 100), (outside, 80, 130)] {
        let mut sig = mono_sig(key.clone(), h1, MonotoneKind::TwoD);
        sig.h2 = Some(h2);
        let _ = arena.get(id).mono_sig.set(Some(sig));
    }
    let store = MonotoneShardStore::new();
    store.register(&arena, None, source).unwrap();
    arena.get(source).bound.update_lower(0.3, 2, 0, false);
    prop(&store, &arena, source);

    store.register(&arena, None, covered).unwrap();
    assert!((bound(arena.get(covered)).lower - 0.3).abs() <= EPSILON);
    store.register(&arena, None, outside).unwrap();
    assert!((bound(arena.get(outside)).lower + 1.0).abs() <= EPSILON);
}

#[test]
fn two_d_upper_frontier_only_covers_weak_side() {
    let key = state(100, [16, 16, 16, 16]);
    let arena = arena_of(&[key.clone(), key.clone()]);
    let (strong, weak) = (NodeId(0), NodeId(1));
    for (id, h1, h2) in [(strong, 120, 80), (weak, 80, 120)] {
        let mut sig = mono_sig(key.clone(), h1, MonotoneKind::TwoD);
        sig.h2 = Some(h2);
        let _ = arena.get(id).mono_sig.set(Some(sig));
    }
    let store = MonotoneShardStore::new();
    store.register(&arena, None, strong).unwrap();
    arena.get(strong).bound.update_upper(0.2, 1, 0, false);
    prop(&store, &arena, strong);
    store.register(&arena, None, weak).unwrap();
    assert!((bound(arena.get(weak)).upper - 0.2).abs() <= EPSILON);
}

#[test]
fn nd_frontier_respects_vector_dominance() {
    let key = state(100, [16, 16, 16, 16]);
    let arena = arena_of(&[key.clone(), key.clone(), key.clone()]);
    let (low, high, mid) = (NodeId(0), NodeId(1), NodeId(2));
    for (id, vec) in [(low, [5, 5]), (high, [6, 6]), (mid, [4, 4])] {
        let mut sig = mono_sig(key.clone(), vec[0], MonotoneKind::ND);
        sig.vec = smallvec::SmallVec::from_slice(&vec);
        let _ = arena.get(id).mono_sig.set(Some(sig));
    }
    let store = MonotoneShardStore::new();
    for id in [low, high, mid] {
        store.register(&arena, None, id).unwrap();
    }
    arena.get(low).bound.update_lower(0.1, 1, 0, false);
    prop(&store, &arena, low);
    assert!((bound(arena.get(high)).lower - 0.1).abs() <= EPSILON);
    assert!((bound(arena.get(mid)).lower + 1.0).abs() <= EPSILON);

    arena.get(low).bound.update_upper(0.9, 1, 0, false);
    prop(&store, &arena, low);
    assert!((bound(arena.get(mid)).upper - 0.9).abs() <= EPSILON);
    assert!((bound(arena.get(high)).upper - 1.0).abs() <= EPSILON);
}

#[test]
fn nd_duplicate_lower_frontier_caps_and_keeps_best() {
    let key = state(100, [16, 16, 16, 16]);
    let arena = arena_of(&[key.clone(), key.clone()]);
    let (a, b) = (NodeId(0), NodeId(1));
    for id in [a, b] {
        let mut sig = mono_sig(key.clone(), 5, MonotoneKind::ND);
        sig.vec = smallvec::SmallVec::from_slice(&[5, 5]);
        let _ = arena.get(id).mono_sig.set(Some(sig));
    }
    let store = MonotoneShardStore::new();
    store.register(&arena, None, a).unwrap();
    arena.get(a).bound.update_lower(0.6, 1, 0, false);
    prop(&store, &arena, a);
    store.register(&arena, None, b).unwrap();
    assert!((bound(arena.get(b)).lower - 0.6).abs() <= EPSILON);
    let _ = DEFAULT_UPPER;
}

#[test]
fn pp_and_hp_bounds_cross_in_both_directions() {
    let index = crate::solver::dominance::DominanceIndex::new();
    let key = state(100, [16; 4]);
    let arena = arena_of(&[key.clone(), key.clone(), key.clone()]);
    let [a, b, c] = [NodeId(0), NodeId(1), NodeId(2)];
    for (id, pp) in [(a, 12), (b, 16)] {
        arena
            .get(id)
            .pp_sig
            .set(Some(pp_sig(key.clone(), [pp; 4])))
            .unwrap();
        index.pp.register(&arena, None, id).unwrap();
    }
    for (id, hp) in [(b, 100), (c, 120)] {
        arena
            .get(id)
            .mono_sig
            .set(Some(mono_sig(key.clone(), hp, MonotoneKind::H1)))
            .unwrap();
        index.monotone.register(&arena, None, id).unwrap();
    }
    let mut out = PropagationOutput::default();
    arena.get(a).bound.publish(
        &arena.domains,
        true,
        (0.25, 2, 0, false, PpDomainId::UNIVERSAL),
    );
    index.propagate(&arena, a, None, &mut out);
    assert_eq!(bound(arena.get(c)).lower, 0.25);
    out.clear();
    arena.get(c).bound.publish(
        &arena.domains,
        false,
        (0.5, 2, 0, false, PpDomainId::UNIVERSAL),
    );
    index.propagate(&arena, c, None, &mut out);
    assert_eq!(bound(arena.get(a)).upper, 0.5);
}

#[test]
fn two_d_scratch_query_enforces_both_hp_directions_soundly() {
    use crate::solver::arena::DEFAULT_LOWER;
    use crate::solver::dominance::Bounds;
    use crate::solver::signatures::MonotoneAnalyzer;
    use crate::state::PersistentState;

    let ctx = test_ctx();
    let analyzer = MonotoneAnalyzer::new(&ctx);
    let mut base = state(100, [16, 16, 16, 16]);
    base.canonicalize_in_place(&ctx);
    let arena = arena_of(std::slice::from_ref(&base));
    let n0 = NodeId(0);
    let sig = analyzer
        .monotone_signature(&ctx, &base)
        .expect("2D signature");
    assert_eq!(sig.kind, MonotoneKind::TwoD);
    arena.get(n0).mono_sig.set(Some(sig)).unwrap();

    let store = MonotoneShardStore::new();
    store.register(&arena, None, n0).unwrap();
    arena.get(n0).bound.update_lower(0.5, 2, 0, false);
    arena.get(n0).bound.update_upper(0.7, 2, 0, false);
    prop(&store, &arena, n0);

    let mut scratch = PersistentState::default();
    let check = |h1: u16, h2: u16, scratch: &mut PersistentState| {
        let mut s = base.clone();
        s.sides[0].pokemon[0].hp = h1;
        s.sides[1].pokemon[0].hp = h2;
        let mut b = Bounds::unbounded();
        store.query(
            &analyzer,
            &ctx,
            &arena,
            &s,
            &mut b,
            (0, false, 0, false),
            scratch,
        );
        (b.lower, b.upper)
    };

    // Better for P1 (h1 >= 100, h2 <= 100): inherits lower only.
    assert_eq!(check(120, 80, &mut scratch), (0.5, DEFAULT_UPPER));
    // Worse for P1 (h1 <= 100, h2 >= 100): inherits upper only.
    assert_eq!(check(80, 120, &mut scratch), (DEFAULT_LOWER, 0.7));
    // Incomparable (h1 > 100, h2 > 100): must inherit neither bound.
    assert_eq!(
        check(120, 120, &mut scratch),
        (DEFAULT_LOWER, DEFAULT_UPPER)
    );
    // Incomparable (h1 < 100, h2 < 100): must inherit neither bound.
    assert_eq!(check(80, 80, &mut scratch), (DEFAULT_LOWER, DEFAULT_UPPER));
}
