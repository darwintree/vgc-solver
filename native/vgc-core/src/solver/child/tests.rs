//! Child-selection tests.

use smallvec::SmallVec;

use crate::solver::arena::{
    BoundedOutcome, ChunkedArena, NodeId, NodeMatrix, SearchNode, DEFAULT_LOWER,
};
use crate::solver::signatures::{MonotoneBoxData, MonotoneKind, MonotoneSignature};
use crate::state::PersistentState;

use super::*;

fn state(tag: u16) -> PersistentState {
    let mut st = PersistentState::default();
    st.sides[0].pokemon = vec![crate::state::PokemonState {
        hp: tag,
        ..crate::state::PokemonState::default()
    }];
    st
}

fn arena_with_child(upper: f64, faint: u16) -> (ChunkedArena, NodeId) {
    let arena = ChunkedArena::new();
    let id = add_child(&arena, upper, faint);
    (arena, id)
}

fn add_child(arena: &ChunkedArena, upper: f64, faint: u16) -> NodeId {
    let id = arena.alloc(state(100), None).expect("alloc");
    let node = arena.get(id);
    node.bound.update_upper(upper, 2, faint, false);
    node.bound.update_lower(-0.5, 2, faint, false);
    id
}

fn select(
    arena: &ChunkedArena,
    outcomes: Vec<BoundedOutcome>,
    need_lower: bool,
    prefer_lower: bool,
) -> ChildSelection {
    let node = SearchNode::new(NodeId(0), state(200), None);
    let mut matrix = NodeMatrix::new(1, 1);
    let (gid, _) = matrix.get_or_create_group(0, 0);
    matrix.group_mut(gid).outcomes = Some(outcomes);
    let mut scratch = ChildSelectScratch::new();
    select_cell_child(
        arena,
        &node,
        &matrix,
        gid,
        need_lower,
        !need_lower,
        prefer_lower,
        &mut scratch,
    )
}

fn box_outcome(prob: f64) -> BoundedOutcome {
    BoundedOutcome::monotone_box(std::sync::Arc::new(MonotoneBoxData {
        prob,
        faint_mask: 0,
        lower_req_no_faint_mask: 0,
        lower_req_no_drain: false,
        upper_req_no_faint_mask: 0,
        upper_req_no_drain: false,
        base_state: state(1).into(),
        parent_fainted_mask: 0,
        axes: Vec::new(),
        can_lower: true,
        can_upper: true,
        tail: None,
    }))
}

#[test]
fn concrete_interned_child_beats_smaller_lazy_gap() {
    let (arena, child) = arena_with_child(0.4, 0);
    let mut lazy = BoundedOutcome::concrete_lazy(0.4, state(7), 0);
    lazy.lazy_lower = Some(-0.2);
    lazy.lazy_upper = Some(0.2);
    let outcomes = vec![BoundedOutcome::concrete_interned(0.6, child, 0), lazy];
    match select(&arena, outcomes, true, true) {
        ChildSelection::Child { node_id, .. } => assert_eq!(node_id, child),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn lazy_outcome_is_materialized_with_kind_zero() {
    let (arena, _) = arena_with_child(0.4, 0);
    let outcomes = vec![BoundedOutcome::concrete_lazy(0.9, state(9), 0)];
    match select(&arena, outcomes, true, true) {
        ChildSelection::MaterializeLazy {
            outcome_idx,
            kind,
            max_single_score,
        } => {
            assert_eq!(outcome_idx, 0);
            assert_eq!(kind, KIND_SNAPSHOT);
            assert!((max_single_score - 1.8).abs() < 1e-9);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn lazy_lower_box_corner_materializes_kind_one() {
    let (arena, _) = arena_with_child(0.4, 0);
    let mut outcome = box_outcome(0.9);
    outcome.lazy_lower_snapshot = Some(std::sync::Arc::new(state(3)));
    match select(&arena, vec![outcome], true, true) {
        ChildSelection::MaterializeLazy { kind, .. } => assert_eq!(kind, KIND_LOWER_SNAPSHOT),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn lazy_upper_box_corner_materializes_kind_two() {
    let (arena, _) = arena_with_child(0.4, 0);
    let mut outcome = box_outcome(0.9);
    outcome.lazy_upper_snapshot = Some(std::sync::Arc::new(state(3)));
    match select(&arena, vec![outcome], false, false) {
        ChildSelection::MaterializeLazy { kind, .. } => assert_eq!(kind, KIND_UPPER_SNAPSHOT),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn interned_box_corner_descends_directly() {
    let (arena, child) = arena_with_child(0.2, 0);
    let mut outcome = box_outcome(0.9);
    outcome.child = Some(child);
    match select(&arena, vec![outcome], true, true) {
        ChildSelection::Child { node_id, .. } => assert_eq!(node_id, child),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn conditional_lower_violation_emits_split() {
    let (arena, child) = arena_with_child(0.4, 0b1);
    let mut outcome = box_outcome(0.9);
    outcome.child = Some(child);
    outcome.lower_req_no_faint_mask = 0b1;
    match select(&arena, vec![outcome], true, true) {
        ChildSelection::Split { outcome_idx, .. } => assert_eq!(outcome_idx, 0),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn opaque_box_splits_when_no_corner_is_available() {
    let (arena, _) = arena_with_child(0.4, 0);
    match select(&arena, vec![box_outcome(0.9)], true, true) {
        ChildSelection::Split { outcome_idx, .. } => assert_eq!(outcome_idx, 0),
        other => panic!("unexpected {other:?}"),
    }
}

fn mono(kind: MonotoneKind, h1: Option<i16>, h2: Option<i16>) -> MonotoneSignature {
    let group_key = state(5);
    let group_hash = crate::state::fx_hash(&group_key);
    MonotoneSignature {
        group_key,
        group_hash,
        kind,
        h1,
        h2,
        vec: SmallVec::new(),
    }
}

fn with_mono(arena: &ChunkedArena, id: NodeId, sig: MonotoneSignature) {
    let _ = arena.get(id).mono_sig.set(Some(sig));
}

#[test]
fn monotone_group_prefers_high_gain_corner() {
    let (arena, a) = arena_with_child(0.9, 0);
    let b = add_child(&arena, 0.1, 0);
    with_mono(&arena, a, mono(MonotoneKind::H1, Some(10), None));
    with_mono(&arena, b, mono(MonotoneKind::H1, Some(20), None));
    let outcomes = vec![
        BoundedOutcome::concrete_interned(0.5, a, 0),
        BoundedOutcome::concrete_interned(0.5, b, 0),
    ];
    match select(&arena, outcomes, true, true) {
        ChildSelection::Child { node_id, .. } => {
            // Lower-proof gain is the total interval span the corner still
            // covers, so the wider (higher-upper) member maximises it.
            assert_eq!(node_id, a);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn two_d_group_prunes_to_pareto_corner() {
    let (arena, a) = arena_with_child(0.9, 0);
    let b = add_child(&arena, 0.2, 0);
    with_mono(&arena, a, mono(MonotoneKind::TwoD, Some(10), Some(90)));
    with_mono(&arena, b, mono(MonotoneKind::TwoD, Some(20), Some(30)));
    let outcomes = vec![
        BoundedOutcome::concrete_interned(0.4, a, 0),
        BoundedOutcome::concrete_interned(0.6, b, 0),
    ];
    for prefer_lower in [true, false] {
        match select(&arena, outcomes.clone(), prefer_lower, prefer_lower) {
            ChildSelection::Child { node_id, .. } => {
                assert!(node_id == a || node_id == b);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[test]
fn group_selection_keeps_max_single_score() {
    let (arena, a) = arena_with_child(0.6, 0);
    let b = add_child(&arena, 0.3, 0);
    with_mono(&arena, a, mono(MonotoneKind::H1, Some(1), None));
    with_mono(&arena, b, mono(MonotoneKind::H1, Some(2), None));
    let outcomes = vec![
        BoundedOutcome::concrete_interned(0.7, a, 0),
        BoundedOutcome::concrete_interned(0.3, b, 0),
    ];
    let expected = 0.7f64 * 1.1;
    match select(&arena, outcomes, true, true) {
        ChildSelection::Child {
            max_single_score, ..
        } => assert!((max_single_score - expected).abs() < 1e-9),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn path_cycle_guard_skips_descendants_already_on_the_path() {
    let (arena, child) = arena_with_child(0.5, 0);
    let outcomes = vec![BoundedOutcome::concrete_interned(1.0, child, 0)];
    let node = SearchNode::new(NodeId(0), state(200), None);
    let mut matrix = NodeMatrix::new(1, 1);
    let (gid, _) = matrix.get_or_create_group(0, 0);
    matrix.group_mut(gid).outcomes = Some(outcomes);
    let mut scratch = ChildSelectScratch::new();
    scratch.path.insert(child);
    let choice = select_cell_child(&arena, &node, &matrix, gid, true, false, true, &mut scratch);
    assert!(
        matches!(choice, ChildSelection::None { .. }),
        "unexpected {choice:?}"
    );
}

#[test]
fn large_matrix_defers_opaque_split_behind_untouched_concrete() {
    let (arena, concrete) = arena_with_child(0.4, 0);
    let mut opaque = box_outcome(0.3);
    opaque.faint_mask = u16::MAX;
    let outcomes = vec![BoundedOutcome::concrete_interned(0.7, concrete, 0), opaque];
    let node = SearchNode::new(NodeId(0), state(200), None);
    let mut matrix = NodeMatrix::new(6, 5);
    let (gid, _) = matrix.get_or_create_group(0, 0);
    matrix.group_mut(gid).outcomes = Some(outcomes);
    let mut scratch = ChildSelectScratch::new();
    let choice = select_cell_child(&arena, &node, &matrix, gid, true, false, true, &mut scratch);
    assert!(
        matches!(choice, ChildSelection::Child { .. }),
        "expected concrete descent, got {choice:?}"
    );
}

#[test]
fn valid_box_lower_fallback_restores_cached_corner() {
    // The fresh lazy lower corner is faint-dirty (violates the box condition),
    // but a previously cached valid lower corner must still be used.
    let (arena, _) = arena_with_child(0.4, 0);
    let mut outcome = box_outcome(0.9);
    outcome.lazy_lower_snapshot = Some(std::sync::Arc::new(state(3)));
    outcome.lazy_lower = Some(DEFAULT_LOWER);
    outcome.lazy_lower_faint_mask = 0b1;
    outcome.lower_req_no_faint_mask = 0b1;
    outcome.valid_box_lower = Some(-0.4);
    outcome.valid_box_lower_depth = 2;
    match select(&arena, vec![outcome], true, true) {
        ChildSelection::MaterializeLazy { kind, .. } => {
            assert_eq!(kind, KIND_LOWER_SNAPSHOT);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn interleaved_hp_groups_select_by_joint_gain() {
    let arena = ChunkedArena::new();
    let ids = [10, 20, 30].map(|hp| {
        let id = add_child(&arena, 0.5, 0);
        let kind = if hp == 20 {
            MonotoneKind::TwoD
        } else {
            MonotoneKind::H1
        };
        with_mono(&arena, id, mono(kind, Some(hp), None));
        id
    });
    let outcomes = ids
        .into_iter()
        .zip([0.3, 0.4, 0.3])
        .map(|(id, p)| BoundedOutcome::concrete_interned(p, id, 0))
        .collect::<Vec<_>>();
    for (lower, expected) in [(true, ids[0]), (false, ids[2])] {
        let choice = select(&arena, outcomes.clone(), lower, lower);
        assert!(matches!(choice, ChildSelection::Child {node_id,..} if node_id == expected));
    }
}

#[test]
fn large_matrix_weights_uninitialized_faint_and_skips_visited_children() {
    let arena = ChunkedArena::new();
    let [a, b] = [0, 1].map(|_| add_child(&arena, 0.5, 0));
    let node = SearchNode::new(NodeId(2), state(100), None);
    node.actions2.set(vec![Default::default(); 32]).unwrap();
    let mut matrix = NodeMatrix::new(1, 32);
    let gid = matrix.get_or_create_group(0, 0).0;
    matrix.group_mut(gid).outcomes = Some(vec![
        BoundedOutcome::concrete_interned(0.6, a, 0),
        BoundedOutcome::concrete_interned(0.4, b, 1 << 6),
    ]);
    let mut scratch = ChildSelectScratch::new();
    for expected in [b, a] {
        let choice =
            select_cell_child(&arena, &node, &matrix, gid, true, false, true, &mut scratch);
        assert!(matches!(choice, ChildSelection::Child {node_id,..} if node_id == expected));
        scratch.path.insert(expected);
    }
}

#[test]
fn one_sided_boxes_split_to_expose_the_requested_endpoint() {
    let (arena, child) = arena_with_child(0.4, 0);
    for lower in [false, true] {
        let mut outcome = box_outcome(1.0);
        if lower {
            outcome.upper_child = Some(child);
        } else {
            outcome.child = Some(child);
        }
        assert!(matches!(
            select(&arena, vec![outcome.clone()], lower, lower),
            ChildSelection::Split { outcome_idx: 0, .. }
        ));
        assert!(matches!(
            select(&arena, vec![outcome], !lower, !lower),
            ChildSelection::Child { node_id, .. } if node_id == child
        ));
    }
}

#[test]
fn a_large_opaque_mass_takes_priority_over_a_small_unresolved_branch() {
    let arena = ChunkedArena::new();
    let node = SearchNode::new(NodeId(0), state(200), None);
    let mut matrix = NodeMatrix::new(6, 5);
    let (gid, _) = matrix.get_or_create_group(0, 0);
    matrix.group_mut(gid).outcomes = Some(vec![
        BoundedOutcome::concrete_lazy(0.01, state(100), 0),
        box_outcome(0.99),
    ]);
    let mut scratch = ChildSelectScratch::new();
    for lower in [true, false] {
        let choice = select_cell_child(
            &arena,
            &node,
            &matrix,
            gid,
            lower,
            !lower,
            lower,
            &mut scratch,
        );
        assert!(matches!(
            choice,
            ChildSelection::Split { outcome_idx: 1, .. }
        ));
    }
}

#[test]
fn reserve_proof_ordering_favors_net_knockouts_and_keeps_raw_mass() {
    let arena = ChunkedArena::new();
    let mut st = state(100);
    for side in &mut st.sides {
        side.pokemon = vec![
            crate::state::PokemonState {
                hp: 100,
                ..Default::default()
            };
            3
        ];
    }
    let node = SearchNode::new(NodeId(0), st, None);
    node.actions1.set(vec![Default::default(); 8]).unwrap();
    node.actions2.set(vec![Default::default(); 8]).unwrap();
    let mut matrix = NodeMatrix::new(8, 8);
    let gid = matrix.get_or_create_group(0, 0).0;
    matrix.group_mut(gid).outcomes = Some(vec![
        BoundedOutcome::concrete_lazy(0.8, state(1), 0),
        BoundedOutcome::concrete_lazy(0.1, state(2), 1),
        BoundedOutcome::concrete_lazy(0.1, state(3), 1 << 6),
    ]);
    let mut scratch = ChildSelectScratch::new();
    for (bias, lower, expected) in [(false, true, 0), (true, true, 2), (true, false, 1)] {
        let choice = select_for_proof(&arena, &node, &matrix, gid, lower, bias, &mut scratch);
        assert_eq!(
            choice,
            ChildSelection::MaterializeLazy {
                outcome_idx: expected,
                kind: KIND_SNAPSHOT,
                max_single_score: 1.6
            }
        );
    }
}

#[test]
fn capped_box_corner_probes_wider_opposite_corner_when_margin_is_large() {
    use std::sync::Arc;

    let arena = ChunkedArena::new();
    let lo_id = arena.alloc(state(10), None).expect("alloc");
    arena.get(lo_id).bound.update_lower(-0.50, 1, 0, false);
    arena.get(lo_id).bound.update_upper(-0.35, 1, 0, false);

    let mut b = box_outcome(0.5);
    b.child = Some(lo_id);
    b.lazy_lower_snapshot = None;
    b.lazy_upper_snapshot = Some(Arc::new(state(20)));
    assert!(matches!(
        select(&arena, vec![b], true, true),
        ChildSelection::MaterializeLazy {
            outcome_idx: 0,
            kind: KIND_UPPER_SNAPSHOT,
            ..
        }
    ));

    // Tiny sliver above lo_u (< 0.20) avoids allocating an unmaterialized opposite corner.
    let tight_lo = arena.alloc(state(11), None).expect("alloc");
    arena.get(tight_lo).bound.update_lower(0.92, 1, 0, false);
    arena.get(tight_lo).bound.update_upper(0.96, 1, 0, false);
    let mut b2 = box_outcome(0.5);
    b2.child = Some(tight_lo);
    b2.lazy_lower_snapshot = None;
    b2.lazy_upper_snapshot = Some(Arc::new(state(21)));
    assert!(matches!(
        select(&arena, vec![b2], true, true),
        ChildSelection::Child { node_id, .. } if node_id == tight_lo
    ));

    // Upper-proof mirror: capped upper corner probes unmaterialized lower corner.
    let hi_id = arena.alloc(state(30), None).expect("alloc");
    arena.get(hi_id).bound.update_lower(0.35, 1, 0, false);
    arena.get(hi_id).bound.update_upper(0.50, 1, 0, false);
    let mut b3 = box_outcome(0.5);
    b3.upper_child = Some(hi_id);
    b3.lazy_upper_snapshot = None;
    b3.lazy_lower_snapshot = Some(Arc::new(state(40)));
    assert!(matches!(
        select(&arena, vec![b3], false, false),
        ChildSelection::MaterializeLazy {
            outcome_idx: 0,
            kind: KIND_LOWER_SNAPSHOT,
            ..
        }
    ));
}
