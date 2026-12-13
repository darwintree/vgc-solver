//! Protect-streak contraction: single-slot and guard tests.

use super::super::{streak_success_prob, tests_support::*, try_protect_contraction};
use crate::context::GameType;
use crate::solver::arena::{
    BoundedOutcome, ChunkedArena, NodeId, NodeMatrix, SearchNode, DEFAULT_LOWER, DEFAULT_UPPER,
};

#[test]
fn markov_success_probability_matches_power_of_three() {
    for streak in 1..=6u8 {
        let expected = 1.0 / 3f64.powi(streak as i32).min(729.0);
        assert!((streak_success_prob(streak) - expected).abs() < 1e-15);
    }
}

#[test]
fn single_slot_upper_contraction_matches_geometric_closed_form() {
    let ctx = make_ctx(
        GameType::Singles,
        vec![poke(vec![protect(), tackle()])],
        vec![poke(vec![tackle()])],
    );
    let mut st = make_state(&ctx);
    st.sides[0].pokemon[0].protect_streak = 1;
    let info = info_of(&ctx, &st);
    assert_eq!(
        (info.stalling_side, info.stall_slots_count, info.streak),
        (0, 1, 1)
    );

    let arena = ChunkedArena::new();
    let mut fail_state = st.clone();
    fail_state.sides[0].pokemon[0].protect_streak = 0;
    fail_state.sides[0].pokemon[0].hp = 120;
    let fail = child_with_upper(&arena, fail_state, 0.8, 0);
    let mut succ_state = st.clone();
    succ_state.sides[0].pokemon[0].protect_streak = 2;

    let mut matrix = NodeMatrix::new(2, 1);
    group(
        &mut matrix,
        0,
        0,
        -1.0,
        0.9,
        1,
        vec![
            lazy_outcome(1.0 / 3.0, succ_state),
            BoundedOutcome::concrete_interned(2.0 / 3.0, fail, 0),
        ],
    );
    group(&mut matrix, 1, 0, DEFAULT_LOWER, 0.1, 0, vec![]);

    let node = SearchNode::new(NodeId(0), st, None);
    let _ = node.protect_info.set(Some(info));
    let _ = node.actions1.set(vec![action(0, 0), action(0, 1)]);
    let _ = node.actions2.set(vec![action(0, 0)]);
    let _ = node.action_flags2.set(vec![(false, false)]);

    assert!(try_protect_contraction(&ctx, &arena, &node, &matrix));
    let snap = node.bound.read();
    // Finite horizon k=1..6 keeps the same fail bound; only p^steps leaks.
    let expected = 0.8 + (1.0 - 0.8) * 3f64.powi(-15) + 1e-10;
    assert!(
        (snap.upper - expected).abs() < 1e-12,
        "upper={} expected={}",
        snap.upper,
        expected
    );
    // steps + maxProofDepth, where the failed branch adds one proof level.
    assert_eq!(snap.upper_depth, 7);
    assert_eq!(snap.lower, DEFAULT_LOWER);
}

#[test]
fn single_slot_lower_contraction_mirrors_upper() {
    let ctx = make_ctx(
        GameType::Singles,
        vec![poke(vec![tackle()])],
        vec![poke(vec![protect(), tackle()])],
    );
    let mut st = make_state(&ctx);
    st.sides[1].pokemon[0].protect_streak = 1;
    let info = info_of(&ctx, &st);
    assert_eq!(
        (info.stalling_side, info.stall_slots_count, info.streak),
        (1, 1, 1)
    );

    let arena = ChunkedArena::new();
    let mut fail_state = st.clone();
    fail_state.sides[1].pokemon[0].protect_streak = 0;
    fail_state.sides[1].pokemon[0].hp = 120;
    let fail = child_with_lower(&arena, fail_state, -0.6);
    let mut succ_state = st.clone();
    succ_state.sides[1].pokemon[0].protect_streak = 2;

    let mut matrix = NodeMatrix::new(1, 2);
    group(
        &mut matrix,
        0,
        0,
        -0.9,
        1.0,
        1,
        vec![
            lazy_outcome(1.0 / 3.0, succ_state),
            BoundedOutcome::concrete_interned(2.0 / 3.0, fail, 0),
        ],
    );
    group(&mut matrix, 0, 1, -0.1, DEFAULT_UPPER, 0, vec![]);

    let node = SearchNode::new(NodeId(0), st, None);
    let _ = node.protect_info.set(Some(info));
    let _ = node.actions1.set(vec![action(0, 0)]);
    let _ = node.actions2.set(vec![action(0, 0), action(0, 1)]);
    let _ = node.action_flags1.set(vec![(false, false)]);

    assert!(try_protect_contraction(&ctx, &arena, &node, &matrix));
    let snap = node.bound.read();
    let expected = -0.6 - (0.4) * 3f64.powi(-15) - 1e-10;
    assert!(
        (snap.lower - expected).abs() < 1e-12,
        "lower={} expected={}",
        snap.lower,
        expected
    );
    assert_eq!(snap.upper, DEFAULT_UPPER);
}
