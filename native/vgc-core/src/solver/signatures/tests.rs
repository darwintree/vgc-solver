//! Tests for binary solver signatures.

use smallvec::SmallVec;

use crate::context::{
    fnv1a_id, move_flag, GameType, MoveCategory, MoveSpecialKind, StatusId, TerrainId, TypeId,
};
use crate::state::{HpDist, HpEntry, SideAction, SlotAction};

use super::analyzer::{AxisMonoMode, MonotoneAnalyzer};
use super::box_format::format_step_outcomes;
use super::box_outcome::{
    make_box_or_singleton, MultiHpAxis, SolverTransitionOutcome, SplitTarget, ViolatedSide,
};
use super::protect_info::protect_contraction_info;
use super::tests_support::*;
#[test]
fn analyzer_1v1_monotone_modes() {
    let tackle = mv(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        GameType::Singles,
        vec![poke(empty_ability(), empty_item(), vec![tackle.clone()])],
        vec![poke(empty_ability(), empty_item(), vec![tackle.clone()])],
    );
    let st = make_state(&ctx);
    let a = MonotoneAnalyzer::new(&ctx);
    assert_eq!(
        a.classify_poke_hp(&ctx, &st, 0, 0, 150),
        AxisMonoMode::Unconditional
    );

    let mut sitrus = empty_item();
    sitrus.id_hash = fnv1a_id(b"sitrusberry");
    sitrus.opt_flags = 1;
    let ctx2 = make_ctx(
        GameType::Singles,
        vec![poke(empty_ability(), sitrus, vec![tackle.clone()])],
        vec![poke(empty_ability(), empty_item(), vec![tackle.clone()])],
    );
    let st2 = make_state(&ctx2);
    let a2 = MonotoneAnalyzer::new(&ctx2);
    assert_eq!(
        a2.classify_poke_hp(&ctx2, &st2, 0, 0, 150),
        AxisMonoMode::Opaque
    );

    let mut pinch = empty_ability();
    pinch.id_hash = fnv1a_id(b"blaze");
    pinch.opt_hp_threshold = 1;
    pinch.pinch_type = TypeId::Fire;
    let fire = mv(
        b"ember",
        TypeId::Fire,
        MoveCategory::Special,
        MoveSpecialKind::Standard,
    );
    let ctx3 = make_ctx(
        GameType::Singles,
        vec![poke(pinch, empty_item(), vec![fire])],
        vec![poke(empty_ability(), empty_item(), vec![tackle])],
    );
    let st3 = make_state(&ctx3);
    let a3 = MonotoneAnalyzer::new(&ctx3);
    assert_eq!(
        a3.classify_poke_hp(&ctx3, &st3, 0, 0, 70),
        AxisMonoMode::Opaque
    );
    assert_eq!(
        a3.classify_poke_hp(&ctx3, &st3, 0, 0, 60),
        AxisMonoMode::Unconditional
    );
}

#[test]
fn hp_range_matches_pointwise_checks_across_ability_thresholds() {
    // A small odd maximum lets us exhaust all intervals, including zero and empty ranges.
    const MAX_HP: u16 = 11;
    let fire = mv(
        b"ember",
        TypeId::Fire,
        MoveCategory::Special,
        MoveSpecialKind::Standard,
    );
    let mut mon = poke(empty_ability(), empty_item(), vec![fire]);
    mon.max_hp = MAX_HP;
    for (game, idx) in [(GameType::Singles, 0), (GameType::Doubles, 1)] {
        let team = vec![mon.clone(); idx + 1];
        let mut ctx = make_ctx(game, team.clone(), team);
        for threshold in 0..=5 {
            let ab = &mut ctx.sides[1].team[idx].ability_spec;
            ab.id_hash = fnv1a_id(b"threshold");
            ab.opt_hp_threshold = threshold;
            ab.pinch_type = TypeId::Fire;
            let a = MonotoneAnalyzer::new(&ctx);
            let mut st = make_state(&ctx);
            for heal in [false, true] {
                st.sides[1].pokemon[idx].aqua_ring = heal;
                for lo in 0..=MAX_HP {
                    for hi in 0..=MAX_HP {
                        assert_eq!(
                            a.is_poke_hp_range_monotone(&ctx, &st, 1, idx, lo, hi),
                            (lo..=hi).all(|hp| a.is_poke_hp_monotone(&ctx, &st, 1, idx, hp)),
                            "{game:?} threshold={threshold} heal={heal} {lo}..={hi}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn analyzer_doubles_survive_and_no_drain() {
    let tackle = mv(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        MoveSpecialKind::Standard,
    );
    let team = || {
        (0..3)
            .map(|_| poke(empty_ability(), empty_item(), vec![tackle.clone()]))
            .collect::<Vec<_>>()
    };
    let ctx = make_ctx(GameType::Doubles, team(), team());
    let st = make_state(&ctx);
    let a = MonotoneAnalyzer::new(&ctx);
    assert_eq!(
        a.classify_poke_hp(&ctx, &st, 0, 0, 200),
        AxisMonoMode::SurviveSelf
    );

    let two = || {
        (0..2)
            .map(|_| poke(empty_ability(), empty_item(), vec![tackle.clone()]))
            .collect::<Vec<_>>()
    };
    let mut drain = mv(
        b"gigadrain",
        TypeId::Grass,
        MoveCategory::Special,
        MoveSpecialKind::Standard,
    );
    drain.opt_flags = 1;
    let mut foe = two();
    foe[0] = poke(empty_ability(), empty_item(), vec![drain]);
    let ctx2 = make_ctx(GameType::Doubles, two(), foe);
    let st2 = make_state(&ctx2);
    let a2 = MonotoneAnalyzer::new(&ctx2);
    assert_eq!(
        a2.classify_poke_hp(&ctx2, &st2, 0, 0, 200),
        AxisMonoMode::NoDrainOpp
    );
    assert!(!a2.is_poke_hp_range_monotone(&ctx2, &st2, 0, 0, 1, 200));
}

#[test]
fn signatures_mask_hp_and_high_pp() {
    let tackle = mv(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        GameType::Singles,
        vec![poke(empty_ability(), empty_item(), vec![tackle.clone()])],
        vec![poke(empty_ability(), empty_item(), vec![tackle])],
    );
    let a = MonotoneAnalyzer::new(&ctx);
    let mut s1 = make_state(&ctx);
    s1.sides[0].pokemon[0].hp = 150;
    let mut s2 = s1.clone();
    s2.sides[0].pokemon[0].hp = 100;

    let m1 = a.monotone_signature(&ctx, &s1).unwrap();
    let m2 = a.monotone_signature(&ctx, &s2).unwrap();
    assert_eq!(m1.group_key, m2.group_key);
    assert_ne!(m1.h1, m2.h1);

    let p1 = a.pp_signature(&ctx, &s1).unwrap();
    let mut s3 = s1.clone();
    s3.sides[0].pokemon[0].pp[0] = 3;
    assert_eq!(a.pp_signature(&ctx, &s3).unwrap().group_key, p1.group_key);
    let mut s4 = s1.clone();
    s4.sides[0].pokemon[0].pp[0] = 2;
    assert_eq!(a.pp_signature(&ctx, &s4).unwrap().group_key, p1.group_key);
    let mut s5 = s1.clone();
    s5.sides[0].pokemon[0].status = StatusId::Brn;
    assert_ne!(a.pp_signature(&ctx, &s5).unwrap().group_key, p1.group_key);
    let mut s6 = s1.clone();
    s6.sides[0].pokemon[0].protect_streak = 1;
    assert_ne!(
        a.monotone_signature(&ctx, &s6).unwrap().group_key,
        m1.group_key
    );

    let j1 = a.joint_mono_pp_signature(&ctx, &s1).unwrap();
    let j2 = a.joint_mono_pp_signature(&ctx, &s2).unwrap();
    assert_eq!(j1.group_key, j2.group_key);
    assert_eq!(
        a.joint_mono_pp_signature(&ctx, &s3).unwrap().group_key,
        j2.group_key
    );
    assert_eq!(
        a.joint_mono_pp_signature(&ctx, &s4).unwrap().group_key,
        j2.group_key
    );
    s4.sides[0].pokemon[0].pp[0] = 0;
    assert_ne!(a.pp_signature(&ctx, &s4).unwrap().group_key, p1.group_key);
    assert_ne!(
        a.joint_mono_pp_signature(&ctx, &s4).unwrap().group_key,
        j2.group_key
    );
}

#[test]
fn boxes_split_preserve_probability_and_conditions() {
    let tackle = mv(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        GameType::Singles,
        vec![poke(empty_ability(), empty_item(), vec![tackle.clone()])],
        vec![poke(empty_ability(), empty_item(), vec![tackle])],
    );
    let a = MonotoneAnalyzer::new(&ctx);
    let parent = make_state(&ctx);
    let mut child = parent.clone();
    let dist: HpDist = (0..5)
        .map(|i| HpEntry {
            hp: 60 + i,
            prob: 0.2,
        })
        .collect();
    child.sides[0].pokemon[0].hp = 60;
    child.sides[0].pokemon[0].hp_dist = Some(Box::new(dist));
    let outs = format_step_outcomes(&ctx, &a, &parent, &[deal(1.0, child)], true);
    assert_eq!(outs.len(), 1);
    let SolverTransitionOutcome::MonotoneBox(b) = &outs[0] else {
        panic!("box expected")
    };
    assert_eq!(b.lower_state().unwrap().sides[0].pokemon[0].hp, 60);
    assert_eq!(b.upper_state().unwrap().sides[0].pokemon[0].hp, 64);
    let mut sum = 0.0;
    collect(&ctx, outs, &mut sum);
    assert!((sum - 1.0).abs() < 1e-12, "sum={sum}");

    let entries: SmallVec<[HpEntry; 16]> = (0..3)
        .map(|i| HpEntry {
            hp: 80 + i,
            prob: 0.3,
        })
        .collect();
    let axis = |side, mode, no_lower_cond, no_upper_cond| {
        MultiHpAxis::new(side, 0, entries.clone(), mode, no_lower_cond, no_upper_cond)
    };
    let lower_box = |side, mode| match make_box_or_singleton(
        &ctx,
        0,
        &std::sync::Arc::new(parent.clone()),
        1.0,
        vec![axis(side, mode, false, false)],
    ) {
        SolverTransitionOutcome::MonotoneBox(b) => b,
        _ => panic!("box expected"),
    };
    let nod = lower_box(0, AxisMonoMode::NoDrainOpp);
    assert!(nod.can_lower && nod.can_upper && nod.upper_req_no_drain);
    assert_eq!(nod.lower_req_no_faint_mask, 1);
    let nod1 = lower_box(1, AxisMonoMode::NoDrainOpp);
    assert!(nod1.lower_req_no_drain);
    assert_eq!(nod1.upper_req_no_faint_mask, 1 << 6);
    let ss0 = lower_box(0, AxisMonoMode::SurviveSelf);
    assert!(ss0.can_lower && !ss0.can_upper);
    assert_eq!(ss0.lower_req_no_faint_mask, 1);
    let ss1 = lower_box(1, AxisMonoMode::SurviveSelf);
    assert!(!ss1.can_lower && ss1.can_upper);
    assert_eq!(ss1.upper_req_no_faint_mask, 1 << 6);

    let mut sum2 = 0.0;
    collect(
        &ctx,
        vec![SolverTransitionOutcome::MonotoneBox(ss0)],
        &mut sum2,
    );
    assert!((sum2 - 1.0).abs() < 1e-12, "sum={sum2}");
}

#[test]
fn protect_contraction_info_and_methods() {
    let tackle = mv(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        MoveSpecialKind::Standard,
    );
    let shield = protect(b"spikyshield");
    let team = || {
        vec![poke(
            empty_ability(),
            empty_item(),
            vec![shield.clone(), tackle.clone()],
        )]
    };
    let ctx = make_ctx(GameType::Singles, team(), team());
    let mut st = make_state(&ctx);
    st.sides[0].pokemon[0].protect_streak = 2;
    let a = MonotoneAnalyzer::new(&ctx);
    let info = protect_contraction_info(&ctx, &a, &st).unwrap();
    assert_eq!(
        (info.stalling_side, info.stall_slots_count, info.streak),
        (0, 1, 2)
    );
    assert_eq!(info.base_key.sides[0].pokemon[0].protect_streak, 0);
    assert!(info.stall_has_contact_protect);
    assert_eq!(info.stall_action_mask(&ctx, &st, &action(0, 0)), 1);
    assert_eq!(info.stall_action_count(&ctx, &st, &action(0, 0)), 1);

    let status = mv(
        b"calmmind",
        TypeId::Normal,
        MoveCategory::Status,
        MoveSpecialKind::Standard,
    );
    let contact = mv(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        MoveSpecialKind::Standard,
    );
    let mut contact = contact;
    contact.flags |= move_flag::CONTACT;
    let mut opp_team = team();
    opp_team[0] = poke(empty_ability(), empty_item(), vec![contact, status]);
    let ctx_opp = make_ctx(GameType::Singles, team(), opp_team);
    let info_opp =
        protect_contraction_info(&ctx_opp, &MonotoneAnalyzer::new(&ctx_opp), &st).unwrap();
    assert!(info_opp.is_opponent_action_eligible(&ctx_opp, &st, &action(0, 1)));
    assert!(!info_opp.is_opponent_action_eligible(&ctx_opp, &st, &action(0, 0)));
    let switch: SideAction = SmallVec::from_slice(&[SlotAction::Switch {
        slot: 0,
        bench_index: 1,
    }]);
    assert!(!info_opp.is_opponent_action_eligible(&ctx_opp, &st, &switch));

    let mut low = st.clone();
    low.sides[0].pokemon[0].pp[0] = 1;
    low.sides[1].pokemon[0].pp[1] = 1;
    let self_action = action(0, 0);
    assert_eq!(
        info.max_safe_streak(&ctx, &low, &action(0, 1), &[&self_action], 1),
        info.streak
    );

    let mut out = st.clone();
    out.sides[0].pokemon[0].protect_streak = 3;
    let inspected = info.inspect_outcome(&ctx, &out).unwrap();
    assert!(inspected.valid && inspected.base_key.is_some());
    assert_eq!(inspected.succ_count, 1);

    let two = || {
        (0..2)
            .map(|_| {
                poke(
                    empty_ability(),
                    empty_item(),
                    vec![shield.clone(), tackle.clone()],
                )
            })
            .collect::<Vec<_>>()
    };
    let ctx2 = make_ctx(GameType::Doubles, two(), two());
    let mut st2 = make_state(&ctx2);
    st2.sides[0].pokemon[0].protect_streak = 1;
    st2.sides[0].pokemon[1].protect_streak = 2;
    let a2 = MonotoneAnalyzer::new(&ctx2);
    let info2 = protect_contraction_info(&ctx2, &a2, &st2).unwrap();
    assert_eq!(
        (info2.stall_slots_count, info2.streak, info2.streaks),
        (2, 1, [1, 2])
    );
    let both: SideAction = SmallVec::from_slice(&[action(0, 0)[0], action(1, 0)[0]]);
    assert_eq!(info2.stall_action_mask(&ctx2, &st2, &both), 3);
    assert_eq!(info2.stall_action_count(&ctx2, &st2, &both), 2);

    let mut tw = st.clone();
    tw.sides[0].tailwind_turns = 2;
    tw.sides[1].tailwind_turns = 2;
    let info_tw = protect_contraction_info(&ctx, &a, &tw).unwrap();
    assert!(info_tw.equal_tailwind);
    assert_eq!(info_tw.base_key.sides[0].tailwind_turns, 0);

    let mut terr = st.clone();
    terr.field.terrain = TerrainId::Electric;
    terr.field.terrain_turns = 2;
    let info_terr = protect_contraction_info(&ctx, &a, &terr).unwrap();
    assert!(info_terr.inert_terrain);
    assert_eq!(info_terr.base_key.field.terrain, TerrainId::None);
}

#[test]
fn small_tail_bucket_preserves_probability() {
    let tackle = || {
        mv(
            b"tackle",
            TypeId::Normal,
            MoveCategory::Physical,
            MoveSpecialKind::Standard,
        )
    };
    let ctx = make_ctx(
        GameType::Singles,
        vec![poke(empty_ability(), empty_item(), vec![tackle()])],
        vec![poke(empty_ability(), empty_item(), vec![tackle()])],
    );
    let st = make_state(&ctx);
    let a = MonotoneAnalyzer::new(&ctx);
    let probs = [0.24, 0.24, 0.24, 0.24, 0.001, 0.001, 0.001, 0.001, 0.0049];
    let steps: Vec<_> = probs.iter().map(|&p| deal(p, st.clone())).collect();
    let outs = format_step_outcomes(&ctx, &a, &st, &steps, false);
    assert!(matches!(
        outs.last(),
        Some(SolverTransitionOutcome::MonotoneBox(_))
    ));
    let mut sum = 0.0;
    collect(&ctx, outs, &mut sum);
    assert!((sum - probs.iter().sum::<f64>()).abs() < 1e-12);
}

#[test]
fn directional_split_peels_only_requested_survive_self_axis() {
    let tackle = mv(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        GameType::Singles,
        vec![poke(empty_ability(), empty_item(), vec![tackle.clone()])],
        vec![poke(empty_ability(), empty_item(), vec![tackle])],
    );
    let parent = make_state(&ctx);
    let entries: SmallVec<[HpEntry; 16]> = (0..8)
        .map(|i| HpEntry {
            hp: 50 + i,
            prob: 0.125,
        })
        .collect();
    let axes = vec![
        MultiHpAxis::new(
            0,
            0,
            entries.clone(),
            AxisMonoMode::SurviveSelf,
            false,
            false,
        ),
        MultiHpAxis::new(1, 0, entries, AxisMonoMode::SurviveSelf, false, false),
    ];
    let SolverTransitionOutcome::MonotoneBox(opaque) =
        make_box_or_singleton(&ctx, 0, &std::sync::Arc::new(parent), 1.0, axes)
    else {
        panic!("opaque box expected");
    };
    assert!(!opaque.can_lower && !opaque.can_upper);

    let hi_parts = opaque.split_for(&ctx, ViolatedSide::None, SplitTarget::Upper);
    assert_eq!(hi_parts.len(), 5);
    let mut hi_unlocked_mass = 0.0;
    for part in &hi_parts {
        let SolverTransitionOutcome::MonotoneBox(b) = part else {
            panic!("sub-box expected");
        };
        assert_eq!(b.axes[1].entries().len(), 8, "side 1 axis must stay intact");
        if b.can_upper {
            assert_eq!(b.axes[0].entries().len(), 1);
            hi_unlocked_mass += b.prob;
        }
    }
    assert!((hi_unlocked_mass - 0.5).abs() < 1e-12);
    let mut sum_hi = 0.0;
    collect(&ctx, hi_parts, &mut sum_hi);
    assert!((sum_hi - 1.0).abs() < 1e-12);

    let lo_parts = opaque.split_for(&ctx, ViolatedSide::None, SplitTarget::Lower);
    assert_eq!(lo_parts.len(), 5);
    let mut lo_unlocked_mass = 0.0;
    for part in &lo_parts {
        let SolverTransitionOutcome::MonotoneBox(b) = part else {
            panic!("sub-box expected");
        };
        assert_eq!(b.axes[0].entries().len(), 8, "side 0 axis must stay intact");
        if b.can_lower {
            assert_eq!(b.axes[1].entries().len(), 1);
            lo_unlocked_mass += b.prob;
        }
    }
    assert!((lo_unlocked_mass - 0.5).abs() < 1e-12);
    let mut sum_lo = 0.0;
    collect(&ctx, lo_parts, &mut sum_lo);
    assert!((sum_lo - 1.0).abs() < 1e-12);
}

#[test]
fn move_provenance_includes_selected_queued_and_redirected_actions() {
    use crate::context::MoveTargetType;
    use crate::solver::arena::{ALL_ADJ_P1_BIT, TW_P2_BIT};
    use crate::solver::protect::tests_support::{
        action, both, make_ctx, make_state, mv, poke, tackle,
    };
    use crate::state::{BattlePhase, PendingQueuedAction};
    let mut drain = tackle();
    drain.opt_flags |= 1;
    let mut spread = tackle();
    spread.target = MoveTargetType::AllAdjacent;
    let wind = mv(b"tailwind", MoveCategory::Status, MoveSpecialKind::Tailwind);
    let encore = mv(b"encore", MoveCategory::Status, MoveSpecialKind::Encore);
    let swap = mv(
        b"allyswitch",
        MoveCategory::Status,
        MoveSpecialKind::AllySwitch,
    );
    let ctx = make_ctx(
        GameType::Doubles,
        vec![
            poke(vec![tackle(), drain, swap]),
            poke(vec![tackle(), spread]),
        ],
        vec![poke(vec![tackle(), wind]), poke(vec![tackle(), encore])],
    );
    let mut st = make_state(&ctx);
    let a = [both(action(0, 0), action(1, 0))];
    let b = [both(action(0, 0), action(1, 1))];
    let selected = [both(action(0, 1), action(1, 1))];
    let tailwind = [both(action(0, 1), action(1, 0))];
    let expected = (true, ALL_ADJ_P1_BIT | TW_P2_BIT);
    let check = |st: &_, actions| {
        for side in MonotoneAnalyzer::action_flags(&ctx, st, actions) {
            assert_eq!(side, [expected]);
        }
    };
    check(&st, [&selected, &tailwind]);
    for side in &mut st.sides {
        side.pokemon[0].last_move_idx = 1;
    }
    st.sides[0].pokemon[1].last_move_idx = 1;
    check(&st, [&a, &b]);
    let switched = [both(action(0, 2), action(1, 1))];
    let [rows, _] = MonotoneAnalyzer::action_flags(&ctx, &st, [&switched, &a]);
    assert!(rows[0].0 && rows[0].1 & ALL_ADJ_P1_BIT != 0);

    let queued = |side, slot| PendingQueuedAction {
        side,
        slot,
        move_index: 1,
        mega: false,
        target_side: None,
        target_slot: None,
        priority: 0,
        speed: 0,
        sub_order: 0,
    };
    let empty = [SideAction::new()];
    for remaining_actions in [
        vec![queued(1, 1)],
        vec![queued(0, 0), queued(0, 1), queued(1, 0)],
    ] {
        st.phase = BattlePhase::Switch {
            pending_slots: vec![],
            remaining_actions,
            needs_end_of_turn: true,
        };
        check(&st, [&empty, &empty]);
    }
    st.phase = BattlePhase::Turn;
    st.sides[0].pokemon[0].encore_move_idx = 1;
    st.sides[0].pokemon[1].locked_move_idx = 1;
    st.sides[1].pokemon[0].charging_move_idx = 1;
    check(&st, [&a, &a]);
}
