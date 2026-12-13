//! PP finite-horizon compatibility tests.

use super::support::*;
use crate::solver::arena::{ChunkedArena, NodeId, SearchNode, EPSILON, MAX_PP_PROP_DEPTH};
use crate::solver::dominance::pp::{pp_vectors_compatible, PpShardStore};
use crate::solver::dominance::PropagationOutput;

fn peer(arena: &ChunkedArena, id: NodeId) -> crate::solver::arena::BoundSnapshot {
    arena.get(id).bound.read()
}

#[test]
fn compatible_above_threshold_only() {
    assert!(pp_vectors_compatible(&[10, 10], &[10, 10], 0));
    assert!(pp_vectors_compatible(&[10, 10], &[12, 10], 9));
    assert!(!pp_vectors_compatible(&[10, 10], &[12, 10], 10));
    assert!(pp_vectors_compatible(&[10, 10], &[12, 11], 9));
    assert!(!pp_vectors_compatible(&[10], &[10, 10], 0));
}

fn pp_arena(pp_a: [u8; 4], pp_b: [u8; 4]) -> (ChunkedArena, NodeId, NodeId) {
    let key = state(100, [16, 16, 16, 16]);
    let arena = arena_of(&[key.clone(), key.clone()]);
    let (a, b) = (NodeId(0), NodeId(1));
    let _ = arena.get(a).pp_sig.set(Some(pp_sig(key.clone(), pp_a, 1)));
    let _ = arena.get(b).pp_sig.set(Some(pp_sig(key, pp_b, 1)));
    (arena, a, b)
}

#[test]
fn pp_propagation_respects_horizon_threshold() {
    let (arena, a, b) = pp_arena([9, 9, 9, 9], [14, 14, 14, 14]);
    let store = PpShardStore::new();
    assert!(store.register(&arena, None, a));
    assert!(store.register(&arena, None, b));
    arena.get(a).bound.update_lower(0.5, 2, 0, false);
    let mut out = PropagationOutput::default();
    store.propagate(&arena, a, None, &mut out);
    // Threshold = 1 * depth 2 = 2, so 9 vs 14 is compatible.
    assert!((peer(&arena, b).lower - 0.5).abs() <= EPSILON);
}

#[test]
fn pp_propagation_blocked_outside_horizon() {
    let (arena, a, b) = pp_arena([2, 2, 2, 2], [14, 14, 14, 14]);
    let store = PpShardStore::new();
    assert!(store.register(&arena, None, a));
    assert!(store.register(&arena, None, b));
    arena.get(a).bound.update_lower(0.5, 2, 0, false);
    let mut out = PropagationOutput::default();
    store.propagate(&arena, a, None, &mut out);
    // 2 > threshold 2 is false, so vectors are incompatible.
    assert!((peer(&arena, b).lower + 1.0).abs() <= EPSILON);
    assert_eq!(out.pp_updates, 0);
}

#[test]
fn pp_depth_zero_or_beyond_cap_never_propagates() {
    let (arena, a, b) = pp_arena([16, 16, 16, 16], [16, 16, 16, 16]);
    let store = PpShardStore::new();
    assert!(store.register(&arena, None, a));
    assert!(store.register(&arena, None, b));
    arena.get(a).bound.update_lower(0.5, 0, 0, false);
    let mut out = PropagationOutput::default();
    store.propagate(&arena, a, None, &mut out);
    assert!((peer(&arena, b).lower + 1.0).abs() <= EPSILON);

    arena
        .get(a)
        .bound
        .update_lower(0.6, MAX_PP_PROP_DEPTH + 1, 0, false);
    let mut out = PropagationOutput::default();
    store.propagate(&arena, a, None, &mut out);
    assert!((peer(&arena, b).lower + 1.0).abs() <= EPSILON);

    arena
        .get(a)
        .bound
        .update_lower(0.7, MAX_PP_PROP_DEPTH, 0, false);
    let mut out = PropagationOutput::default();
    store.propagate(&arena, a, None, &mut out);
    assert!((peer(&arena, b).lower - 0.7).abs() <= EPSILON);
}

#[test]
fn pp_depth_cap_boundary_is_inclusive() {
    let (arena, a, b) = pp_arena([16, 16, 16, 16], [16, 16, 16, 16]);
    let store = PpShardStore::new();
    assert!(store.register(&arena, None, a));
    assert!(store.register(&arena, None, b));
    arena
        .get(b)
        .bound
        .update_lower(0.4, MAX_PP_PROP_DEPTH, 0, false);
    let mut out = PropagationOutput::default();
    store.propagate(&arena, b, None, &mut out);
    assert!((peer(&arena, a).lower - 0.4).abs() <= EPSILON);
    let _: fn(&SearchNode) -> _ = |_| ();
}
