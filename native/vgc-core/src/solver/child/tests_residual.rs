use super::*;
use crate::solver::arena::BoundedOutcome;
use crate::solver::frontier::FocusGoal::{self, LowerAtLeast, UpperAtMost};
use crate::solver::residual::WeightedSum;
use crate::solver::signatures::{MonotoneBoxData, MonotoneKind, MonotoneSignature};

fn child(arena: &ChunkedArena, lo: f64, hi: f64) -> NodeId {
    let id = arena.alloc(Default::default(), None).unwrap();
    let bound = &arena.get(id).bound;
    bound.update_lower(lo, 1, 0, false);
    bound.update_upper(hi, 1, 0, false);
    id
}

fn choose(
    arena: &ChunkedArena,
    outcomes: Vec<BoundedOutcome>,
    remaining: f64,
    prefer_lower: bool,
    goal: FocusGoal,
) -> (ChildSelection, Option<FocusGoal>) {
    let mut matrix = NodeMatrix::new(1, 1);
    let gid = matrix.get_or_create_group(0, 0).0;
    let group = matrix.group_mut(gid);
    group.outcomes = Some(outcomes);
    group.remaining_probability = remaining;
    let (choice, next) = select_with_residual(
        arena,
        &SearchNode::new(NodeId(99), Default::default(), None),
        &matrix,
        gid,
        prefer_lower,
        false,
        0.,
        Some(ResidualGoal(goal)),
        &mut ChildSelectScratch::new(),
    );
    (choice, next.map(|g| g.0))
}

fn edge(p: f64, id: NodeId) -> BoundedOutcome {
    BoundedOutcome::concrete_interned(p, id, 0)
}

#[test]
fn deterministic_targets_follow_the_child_and_refresh_from_its_live_interval() {
    let arena = ChunkedArena::new();
    let id = child(&arena, -1., 1.);
    for goal in [UpperAtMost(0.1), LowerAtLeast(-0.1)] {
        assert_eq!(
            choose(&arena, vec![edge(1., id)], 0., true, goal).1,
            Some(goal)
        );
    }
    arena.get(id).bound.update_upper(0.1, 1, 0, false);
    for (goal, next) in [
        (UpperAtMost(0.1), None),
        (LowerAtLeast(0.1), Some(LowerAtLeast(0.1))),
        (LowerAtLeast(0.1_f64.next_up()), None),
        (UpperAtMost(-1.), Some(UpperAtMost(-1.))),
    ] {
        assert_eq!(choose(&arena, vec![edge(1., id)], 0., false, goal).1, next);
    }
}

#[test]
fn asymmetric_chance_caps_ranking_and_accounts_for_terminal_payoffs() {
    let arena = ChunkedArena::new();
    let a = child(&arena, -1., 1.);
    let b = child(&arena, -1., 1.);
    let outcomes = vec![
        edge(0.125, a),
        edge(0.625, b),
        BoundedOutcome::terminal(0.25, -1., 0),
    ];
    // Both terms can cover the deficit, so the first wins the tie. Raw
    // maximum mass remains 0.625 * 2, independent of the target.
    for (goal, expected) in [
        (UpperAtMost(0.375), UpperAtMost(0.)),
        (LowerAtLeast(-0.875), LowerAtLeast(0.)),
    ] {
        let (selection, next) = choose(&arena, outcomes.clone(), 0., true, goal);
        assert_eq!(
            selection,
            ChildSelection::Child {
                node_id: a,
                max_single_score: 1.25
            }
        );
        assert_eq!(next, Some(expected));
    }
    // Only the larger term can cover this deficit of 0.625.
    let (selection, next) = choose(&arena, outcomes, 0., true, UpperAtMost(-0.125));
    assert!(matches!(selection, ChildSelection::Child { node_id, .. } if node_id == b));
    assert_eq!(next, Some(UpperAtMost(0.)));
}

#[test]
fn unresolvable_reserve_widens_both_sides_without_receiving_an_allocation() {
    let arena = ChunkedArena::new();
    let id = child(&arena, -1., 1.);
    for (goal, expected) in [
        (UpperAtMost(0.75), UpperAtMost(0.)),
        (LowerAtLeast(-0.75), LowerAtLeast(0.)),
        (UpperAtMost(0.), UpperAtMost(-1.)),
        (LowerAtLeast(0.), LowerAtLeast(1.)),
    ] {
        assert_eq!(
            choose(&arena, vec![edge(0.25, id)], 0.75, false, goal).1,
            Some(expected)
        );
    }
    let (selection, next) = choose(&arena, vec![], 1., false, UpperAtMost(0.));
    assert!(matches!(selection, ChildSelection::None { .. }));
    assert_eq!(next, None);
}

#[test]
fn unit_weight_preserves_tiny_reserve_and_other_positive_terms() {
    let arena = ChunkedArena::new();
    let id = child(&arena, -1., 0.);
    let target = 2_f64.powi(-55);
    let mass = 2_f64.powi(-54);
    for (outcomes, reserve) in [
        (vec![edge(1., id)], mass),
        (
            vec![edge(1., id), BoundedOutcome::terminal(mass, 1., 0)],
            0.,
        ),
    ] {
        let (_, next) = choose(&arena, outcomes, reserve, false, UpperAtMost(target));
        assert_eq!(next, Some(UpperAtMost(-target)));
    }
}

#[test]
fn proportional_allocation_uses_each_terms_width() {
    let arena = ChunkedArena::new();
    let a = child(&arena, -0.5, 0.5);
    let b = child(&arena, -1., 1.);
    // C = 1.5, D = 1.125 exceeds either capacity, so move 75% of the width.
    for (goal, expected) in [
        (UpperAtMost(-0.375), UpperAtMost(-0.5)),
        (LowerAtLeast(0.375), LowerAtLeast(0.5)),
    ] {
        let (choice, next) = choose(&arena, vec![edge(0.5, a), edge(0.5, b)], 0., true, goal);
        assert!(matches!(choice, ChildSelection::Child { node_id, .. } if node_id == b));
        assert_eq!(next, Some(expected));
    }
}

#[test]
fn a_positive_deficit_smaller_than_one_endpoint_ulp_still_moves_inward() {
    let arena = ChunkedArena::new();
    let id = child(&arena, -1., 1.);
    for (utility, goal, next) in [
        (
            -1.,
            UpperAtMost(0_f64.next_down()),
            UpperAtMost(1_f64.next_down()),
        ),
        (
            1.,
            LowerAtLeast(0_f64.next_up()),
            LowerAtLeast((-1_f64).next_up()),
        ),
    ] {
        let outcomes = vec![edge(0.5, id), BoundedOutcome::terminal(0.5, utility, 0)];
        assert_eq!(choose(&arena, outcomes, 0., false, goal).1, Some(next));
    }
}

#[test]
fn invalid_arithmetic_declines_guidance() {
    for (weight, lo, hi) in [
        (f64::NAN, -1., 1.),
        (1., 0., f64::INFINITY),
        (1., -f64::MAX, f64::MAX),
        (-0.5, 0., 1.),
        (1., 1., -1.),
    ] {
        assert!(WeightedSum::default().add(weight, lo, hi).is_none());
    }
    assert!(WeightedSum::with_reserve(f64::NAN).is_none());
    let mut sum = WeightedSum::default();
    sum.add(1., -1., 1.).unwrap();
    assert!(sum.allocate(ResidualGoal(UpperAtMost(f64::NAN))).is_none());
}

#[test]
fn monotone_gain_winner_inherits_its_own_probability() {
    let arena = ChunkedArena::new();
    let a = child(&arena, -1., 1.);
    let b = child(&arena, -1., 1.);
    for (id, hp) in [(a, 10), (b, 20)] {
        arena
            .get(id)
            .mono_sig
            .set(Some(MonotoneSignature {
                group_key: Default::default(),
                group_hash: 1,
                kind: MonotoneKind::H1,
                h1: Some(hp),
                h2: None,
                vec: Default::default(),
            }))
            .unwrap();
    }
    // The upper prefix gain selects the second roll even when the two
    // rolls share an interned node. Its target is 1 - 0.375 / 0.75.
    for first in [a, b] {
        let outcomes = vec![edge(0.25, first), edge(0.75, b)];
        let (choice, next) = choose(&arena, outcomes, 0., false, UpperAtMost(0.625));
        assert!(matches!(choice, ChildSelection::Child { node_id, .. } if node_id == b));
        assert_eq!(next, Some(UpperAtMost(0.5)));
    }
}

fn hp_box(lo: NodeId, hi: NodeId) -> BoundedOutcome {
    let mut outcome = BoundedOutcome::monotone_box(
        MonotoneBoxData {
            prob: 1.,
            faint_mask: 0,
            lower_req_no_faint_mask: 0,
            lower_req_no_drain: false,
            upper_req_no_faint_mask: 0,
            upper_req_no_drain: false,
            base_state: Default::default(),
            parent_fainted_mask: 0,
            axes: vec![],
            can_lower: true,
            can_upper: true,
            tail: None,
        }
        .into(),
    );
    outcome.child = Some(lo);
    outcome.upper_child = Some(hi);
    outcome
}

#[test]
fn only_the_matching_corner_inherits_even_when_the_preference_is_reversed() {
    let arena = ChunkedArena::new();
    let lo = child(&arena, -1., 1.);
    let hi = child(&arena, -1., 1.);
    for lower in [false, true] {
        for goal in [UpperAtMost(0.), LowerAtLeast(0.)] {
            let (choice, next) = choose(&arena, vec![hp_box(lo, hi)], 0., lower, goal);
            let expected = if lower { lo } else { hi };
            assert!(matches!(choice, ChildSelection::Child { node_id, .. } if node_id == expected));
            assert_eq!(next, (lower == ResidualGoal(goal).lower()).then_some(goal));
        }
    }
}

#[test]
fn capped_corner_probes_and_refuted_extremes_preserve_box_refinement() {
    for lower in [false, true] {
        let arena = ChunkedArena::new();
        let lo = child(&arena, -1., if lower { -0.875 } else { 1. });
        let hi = child(&arena, if lower { -1. } else { 0.875 }, 1.);
        let goal = if lower {
            LowerAtLeast(0.)
        } else {
            UpperAtMost(0.)
        };
        let (choice, next) = choose(&arena, vec![hp_box(lo, hi)], 0., lower, goal);
        let opposite = if lower { hi } else { lo };
        assert!(matches!(choice, ChildSelection::Child { node_id, .. } if node_id == opposite));
        assert_eq!(next, None);
        arena.get(lo).bound.update_upper(-0.875, 1, 0, false);
        arena.get(hi).bound.update_lower(0.875, 1, 0, false);
        let (choice, next) = choose(&arena, vec![hp_box(lo, hi)], 0., lower, goal);
        assert!(matches!(
            choice,
            ChildSelection::Split { outcome_idx: 0, .. }
        ));
        assert_eq!(next, None);
    }
}

#[test]
fn a_locally_refuted_upper_corner_can_still_be_probed_without_a_target() {
    let arena = ChunkedArena::new();
    let lo = child(&arena, -0.25, 0.25);
    let hi = child(&arena, 0.125, 1.);
    let (choice, next) = choose(&arena, vec![hp_box(lo, hi)], 0., false, UpperAtMost(0.));
    assert!(matches!(choice, ChildSelection::Child { node_id, .. } if node_id == hi));
    assert_eq!(next, None);
}

#[test]
fn lazy_and_guarded_box_endpoints_contribute_to_a_concrete_target() {
    let arena = ChunkedArena::new();
    let id = child(&arena, -1., 1.);
    let lo = child(&arena, -1., 1.);
    let hi = child(&arena, -1., 1.);
    arena.get(hi).bound.update_upper(0., 1, 0, true);
    let mut guarded = hp_box(lo, hi);
    guarded.probability = 0.125;
    guarded.upper_req_no_drain = true;
    guarded.valid_box_upper = Some(0.5);
    let mut lazy =
        BoundedOutcome::concrete_lazy(0.125, crate::state::PersistentState::default(), 0);
    lazy.lazy_upper = Some(-0.5);
    // The invalid upper corner leaves the cached box upper intact. Its
    // contribution cancels the lazy term, leaving E_U = 0.75.
    let outcomes = vec![guarded, lazy, edge(0.75, id)];
    let (choice, next) = choose(&arena, outcomes, 0., false, UpperAtMost(0.375));
    assert!(matches!(choice, ChildSelection::Child { node_id, .. } if node_id == id));
    assert_eq!(next, Some(UpperAtMost(0.5)));
}

#[test]
fn guided_large_cell_defers_opaque_work_only_for_comparable_untouched_mass() {
    let arena = ChunkedArena::new();
    let id = child(&arena, -1., 1.);
    let node = SearchNode::new(NodeId(99), Default::default(), None);
    let mut matrix = NodeMatrix::new(6, 6);
    let gid = matrix.get_or_create_group(0, 0).0;
    for p in [0.25, 0.75] {
        let mut opaque = hp_box(id, id);
        opaque.child = None;
        opaque.upper_child = None;
        opaque.probability = p;
        matrix.group_mut(gid).outcomes = Some(vec![opaque, edge(1. - p, id)]);
        // Both useful scores are capped at the same deficit.
        let (choice, next) = select_with_residual(
            &arena,
            &node,
            &matrix,
            gid,
            false,
            false,
            0.,
            Some(ResidualGoal(UpperAtMost(0.625))),
            &mut ChildSelectScratch::new(),
        );
        if p < 0.5 {
            assert!(matches!(choice, ChildSelection::Child { node_id, .. } if node_id == id));
            assert_eq!(next, Some(ResidualGoal(UpperAtMost(0.5))));
        } else {
            assert!(matches!(
                choice,
                ChildSelection::Split { outcome_idx: 0, .. }
            ));
            assert_eq!(next, None);
        }
    }
}
