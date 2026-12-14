//! Protect-streak contraction: multi-slot chain tests.

use super::super::markov::{contract_streak_lower, contract_streak_upper, StreakContract};
use super::super::{streak_success_prob, tests_support::*, try_protect_contraction};
use crate::context::GameType;
use crate::solver::arena::{
    BoundedOutcome, ChunkedArena, NodeId, NodeMatrix, SearchNode, DEFAULT_LOWER, DEFAULT_UPPER,
    EPSILON, TW_P2_BIT,
};

#[test]
fn two_slot_asymmetric_streaks_contract_with_chain_value() {
    let ctx = make_ctx(
        GameType::Doubles,
        vec![
            poke(vec![protect(), tackle()]),
            poke(vec![protect(), tackle()]),
        ],
        vec![poke(vec![tackle()]), poke(vec![tackle()])],
    );
    let mut st = make_state(&ctx);
    st.sides[0].pokemon[0].protect_streak = 1;
    st.sides[0].pokemon[1].protect_streak = 2;
    let info = info_of(&ctx, &st);
    assert_eq!(
        (info.stall_slots_count, info.streak, info.streaks),
        (2, 1, [1, 2])
    );

    let arena = ChunkedArena::new();
    let mut one_state = st.clone();
    one_state.sides[0].pokemon[0].protect_streak = 2;
    one_state.sides[0].pokemon[1].protect_streak = 0;
    one_state.sides[0].pokemon[0].hp = 150;
    let one = child_with_upper(&arena, one_state, 0.85, 0);
    let mut fail_state = st.clone();
    fail_state.sides[0].pokemon[0].protect_streak = 0;
    fail_state.sides[0].pokemon[1].protect_streak = 0;
    fail_state.sides[0].pokemon[0].hp = 140;
    let both_fail = child_with_upper(&arena, fail_state.clone(), 0.85, 0);
    let mut both_state = st.clone();
    both_state.sides[0].pokemon[0].protect_streak = 2;
    both_state.sides[0].pokemon[1].protect_streak = 3;

    let p0 = 1.0 / 3.0;
    let p1 = 1.0 / 9.0;
    let p_both = p0 * p1;
    let p_one = p0 * (1.0 - p1) + (1.0 - p0) * p1;
    let p_none = (1.0 - p0) * (1.0 - p1);

    let mut succ_single = st.clone();
    succ_single.sides[0].pokemon[0].protect_streak = 2;
    succ_single.sides[0].pokemon[1].protect_streak = 0;
    let single_fail = child_with_upper(&arena, fail_state.clone(), 0.85, 0);

    let mut matrix = NodeMatrix::new(3, 1);
    group(
        &mut matrix,
        0,
        0,
        -1.0,
        0.9,
        1,
        vec![
            lazy_outcome(p_both, both_state),
            BoundedOutcome::concrete_interned(p_one, one, 0),
            BoundedOutcome::concrete_interned(p_none, both_fail, 0),
        ],
    );
    group(
        &mut matrix,
        1,
        0,
        -1.0,
        0.9,
        1,
        vec![
            lazy_outcome(p0, succ_single),
            BoundedOutcome::concrete_interned(1.0 - p0, single_fail, 0),
        ],
    );
    group(&mut matrix, 2, 0, DEFAULT_LOWER, 0.1, 0, vec![]);

    let node = SearchNode::new(NodeId(0), st.clone(), None);
    let _ = node.protect_info.set(Some(info));
    let _ = node.actions1.set(vec![
        both(action(0, 0), action(1, 0)),
        both(action(0, 0), action(1, 1)),
        both(action(0, 1), action(1, 1)),
    ]);
    let _ = node.actions2.set(vec![both(action(0, 0), action(1, 0))]);
    let _ = node.action_flags2.set(vec![(false, 0)]);

    assert!(try_protect_contraction(&ctx, &arena, &node, &matrix));
    let snap = node.bound.read();

    let self_fail = 0.85;
    let at_k_base = (p_none + p_one) * 0.85;
    let steps = 5u32;
    let mut v = DEFAULT_UPPER;
    for step in (0..steps).rev() {
        let pk0 = streak_success_prob(1 + step as u8);
        let pk1 = streak_success_prob(2 + step as u8);
        let q = (1.0 - pk0) * (1.0 - pk1);
        let cons = q * self_fail + (1.0 - q) + pk0 * pk1 * v;
        let atk = at_k_base + pk0 * pk1 * v;
        let selfv = if step == 0 { atk.min(cons) } else { cons };
        let single0 = (1.0 - pk0) * 0.85 + pk0;
        let single0v = if step == 0 { single0.min(0.9) } else { single0 };
        v = 0.1f64.max(selfv).max(single0v);
    }
    let expected = v + 1e-10;
    assert!(
        (snap.upper - expected).abs() < 1e-12,
        "upper={} expected={}",
        snap.upper,
        expected
    );
    assert!(snap.upper < DEFAULT_UPPER - EPSILON);
}

#[test]
fn equal_tailwind_guard_blocks_dirty_witness_and_allows_clean() {
    let ctx = make_ctx(
        GameType::Singles,
        vec![poke(vec![protect(), tackle()])],
        vec![poke(vec![tackle()])],
    );
    let mut st = make_state(&ctx);
    st.sides[0].pokemon[0].protect_streak = 1;
    st.sides[0].tailwind_turns = 2;
    st.sides[1].tailwind_turns = 2;
    let info = info_of(&ctx, &st);
    assert!(info.equal_tailwind);

    let arena = ChunkedArena::new();
    let mut fail_state = st.clone();
    fail_state.sides[0].pokemon[0].protect_streak = 0;
    fail_state.sides[0].pokemon[0].hp = 120;
    let dirty = child_with_upper(&arena, fail_state, 0.8, TW_P2_BIT);
    let mut succ_state = st.clone();
    succ_state.sides[0].pokemon[0].protect_streak = 2;

    let build = |fail: NodeId| {
        let mut matrix = NodeMatrix::new(2, 1);
        group(
            &mut matrix,
            0,
            0,
            -1.0,
            0.9,
            1,
            vec![
                lazy_outcome(1.0 / 3.0, succ_state.clone()),
                BoundedOutcome::concrete_interned(2.0 / 3.0, fail, 0),
            ],
        );
        group(&mut matrix, 1, 0, DEFAULT_LOWER, 0.1, 0, vec![]);
        matrix
    };

    let node = SearchNode::new(NodeId(0), st.clone(), None);
    let _ = node.protect_info.set(Some(info.clone()));
    let _ = node.actions1.set(vec![action(0, 0), action(0, 1)]);
    let _ = node.actions2.set(vec![action(0, 0)]);
    let _ = node.action_flags2.set(vec![(false, 0)]);
    let dirty_matrix = build(dirty);
    assert!(!try_protect_contraction(&ctx, &arena, &node, &dirty_matrix));
    assert_eq!(node.bound.read().upper, DEFAULT_UPPER);

    let mut clean_fail_state = st.clone();
    clean_fail_state.sides[0].pokemon[0].protect_streak = 0;
    clean_fail_state.sides[0].pokemon[0].hp = 120;
    let clean = child_with_upper(&arena, clean_fail_state, 0.8, 0);
    let clean_matrix = build(clean);
    assert!(try_protect_contraction(&ctx, &arena, &node, &clean_matrix));
}

#[test]
fn insufficient_pp_prevents_any_contraction() {
    let ctx = make_ctx(
        GameType::Singles,
        vec![poke(vec![protect(), tackle()])],
        vec![poke(vec![tackle()])],
    );
    let mut st = make_state(&ctx);
    st.sides[0].pokemon[0].protect_streak = 1;
    st.sides[1].pokemon[0].pp[0] = 1;
    let info = info_of(&ctx, &st);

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
    let _ = node.action_flags2.set(vec![(false, 0)]);

    assert!(!try_protect_contraction(&ctx, &arena, &node, &matrix));
    assert_eq!(node.bound.read().upper, DEFAULT_UPPER);
}

#[test]
fn pure_chain_helpers_are_finite_horizon_monotone() {
    let base = StreakContract {
        s0: 1,
        s1: 1,
        one_slot: true,
        steps: 3,
        non_stall: DEFAULT_LOWER,
        self_fail: 0.5,
        self_at_k_base: 0.0,
        has_single0: false,
        single0_fail: 0.0,
        single0_at_k: 0.0,
        has_single1: false,
        single1_fail: 0.0,
        single1_at_k: 0.0,
        has_mix: false,
        mix_fail: 0.0,
        mix_at_k: 0.0,
    };
    let upper = contract_streak_upper(&base);
    let mut expected = DEFAULT_UPPER;
    for step in (0..3u8).rev() {
        let p = 1.0 / 3f64.powi((1 + step) as i32);
        expected = (1.0 - p) * 0.5 + p * expected;
    }
    assert!((upper - expected).abs() < 1e-15);
    let lower_contract = StreakContract {
        non_stall: DEFAULT_UPPER,
        ..base
    };
    let lower = contract_streak_lower(&lower_contract);
    let mut expected_lower = DEFAULT_LOWER;
    for step in (0..3u8).rev() {
        let p = 1.0 / 3f64.powi((1 + step) as i32);
        expected_lower = (1.0 - p) * 0.5 + p * expected_lower;
    }
    assert!((lower - expected_lower).abs() < 1e-15);
}

#[test]
fn two_slot_symmetric_side1_contracts_lower_bound() {
    let ctx = make_ctx(
        GameType::Doubles,
        vec![poke(vec![tackle()]), poke(vec![tackle()])],
        vec![
            poke(vec![protect(), tackle()]),
            poke(vec![protect(), tackle()]),
        ],
    );
    let mut st = make_state(&ctx);
    st.sides[1].pokemon[0].protect_streak = 1;
    st.sides[1].pokemon[1].protect_streak = 1;
    let info = info_of(&ctx, &st);
    assert_eq!((info.stalling_side, info.stall_slots_count), (1, 2));
    assert_eq!(info.streaks, [1, 1]);

    let arena = ChunkedArena::new();
    let mut both_state = st.clone();
    both_state.sides[1].pokemon[0].protect_streak = 2;
    both_state.sides[1].pokemon[1].protect_streak = 2;
    let mut one_state = st.clone();
    one_state.sides[1].pokemon[0].protect_streak = 2;
    one_state.sides[1].pokemon[1].protect_streak = 0;
    // One-success corner with a clean interned lower witness.
    let one = child_with_lower(&arena, one_state.clone(), 0.2);

    let p = 1.0 / 3.0;
    let p_both = p * p;
    let p_one = 2.0 * p * (1.0 - p);
    let p_none = (1.0 - p) * (1.0 - p);

    let mut matrix = NodeMatrix::new(1, 3);
    group(
        &mut matrix,
        0,
        0,
        -0.9,
        1.0,
        1,
        vec![
            lazy_outcome(p_both, both_state),
            BoundedOutcome::concrete_interned(p_one, one, 0),
            BoundedOutcome::terminal(p_none, -0.8, 0),
        ],
    );
    for (j, slot) in [(1usize, 0usize), (2, 1)] {
        let mut single = st.clone();
        single.sides[1].pokemon[slot].protect_streak = 2;
        single.sides[1].pokemon[1 - slot].protect_streak = 0;
        group(
            &mut matrix,
            0,
            j,
            0.6,
            1.0,
            1,
            vec![
                lazy_outcome(p, single),
                BoundedOutcome::terminal(1.0 - p, -0.8, 0),
            ],
        );
    }

    let node = SearchNode::new(NodeId(0), st.clone(), None);
    let _ = node.protect_info.set(Some(info.clone()));
    let _ = node.actions1.set(vec![action(0, 0)]);
    let _ = node.actions2.set(vec![
        both(action(0, 0), action(1, 0)),
        action(0, 0),
        action(1, 0),
    ]);
    let _ = node.action_flags1.set(vec![(false, 0)]);

    assert!(try_protect_contraction(&ctx, &arena, &node, &matrix));
    let snap = node.bound.read();

    let target = info.max_safe_streak(
        &ctx,
        &st,
        &action(0, 0),
        &[&both(action(0, 0), action(1, 0))],
        1,
    );
    let steps = u32::from(target - 1);
    let self_at_k_base = p_none * -0.8 + p_one * 0.2;
    let mut l = DEFAULT_LOWER;
    for step in (0..steps).rev() {
        let pk = streak_success_prob(1 + step as u8);
        let q = 1.0 - pk;
        let self_cons = (q * q) * -0.8 + (pk * q + q * pk) * DEFAULT_LOWER + (pk * pk) * l;
        let v_self = if step == 0 {
            (self_at_k_base + (pk * pk) * l).max(self_cons)
        } else {
            self_cons
        };
        let single_cons = q * -0.8 + pk * DEFAULT_LOWER;
        let v_single = if step == 0 {
            0.6f64.max(single_cons)
        } else {
            single_cons
        };
        l = DEFAULT_UPPER.min(v_self).min(v_single).min(v_single);
    }
    let expected = DEFAULT_LOWER.max(1.0f64.min(l - 1e-10));
    assert!(
        (snap.lower - expected).abs() < 1e-12,
        "lower={} expected={}",
        snap.lower,
        expected
    );
    assert!(snap.lower > DEFAULT_LOWER + EPSILON);
    assert_eq!(snap.upper, DEFAULT_UPPER);
}

#[test]
fn many_successes_are_never_a_unique_self_loop() {
    use super::super::{
        lower_cols::{double_col, single_col},
        upper_rows::{double_row, single_row},
    };
    let ctx = make_ctx(
        GameType::Doubles,
        vec![poke(vec![protect()]), poke(vec![protect()])],
        vec![poke(vec![tackle()]), poke(vec![tackle()])],
    );
    let arena = ChunkedArena::new();
    for slots in [1, 2] {
        let mut state = make_state(&ctx);
        for p in &mut state.sides[0].pokemon[..slots] {
            p.protect_streak = 1;
        }
        let info = info_of(&ctx, &state);
        for p in &mut state.sides[0].pokemon[..slots] {
            p.protect_streak = 2;
        }
        // 324 double successes in the Endure / Head Smash distribution.
        // 513 identical self-loop entries also exercise the uniqueness check.
        for count in [1, 324, 513] {
            let success = if slots == 1 { 1.0 / 3.0 } else { 1.0 / 9.0 };
            let mut outcomes: Vec<_> = (0..count)
                .map(|_| lazy_outcome(success / count as f64, state.clone()))
                .collect();
            if slots == 1 {
                outcomes.push(BoundedOutcome::terminal(2.0 / 3.0, 0.0, 0));
                let l = single_col(&ctx, &arena, &info, &outcomes, 1);
                let u = single_row(&ctx, &arena, &info, &outcomes, 1);
                assert!(l.feasible && u.feasible);
                assert_eq!((l.succ_count > 1, u.succ_count > 1), (count > 1, count > 1));
                assert_eq!(
                    (l.succ_is_exact_self, u.succ_is_exact_self),
                    (count == 1, count == 1)
                );
            } else {
                let mut partial = state.clone();
                partial.sides[0].pokemon[1].protect_streak = 0;
                outcomes.push(lazy_outcome(4.0 / 9.0, partial));
                outcomes.push(BoundedOutcome::terminal(4.0 / 9.0, 0.0, 0));
                let l = double_col(
                    &ctx,
                    &arena,
                    &info,
                    &outcomes,
                    success,
                    4.0 / 9.0,
                    4.0 / 9.0,
                );
                let u = double_row(
                    &ctx,
                    &arena,
                    &info,
                    &outcomes,
                    success,
                    4.0 / 9.0,
                    4.0 / 9.0,
                );
                assert!(l.feasible && u.feasible);
                assert_eq!(
                    (l.both_succ_count > 1, u.both_succ_count > 1),
                    (count > 1, count > 1)
                );
                assert_eq!(
                    (l.both_succ_exact_self, u.both_succ_exact_self),
                    (count == 1, count == 1)
                );
            }
        }
    }
}
