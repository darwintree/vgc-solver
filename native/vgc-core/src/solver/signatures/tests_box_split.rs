//! Unit tests for Fairy Aura monotonicity conditions and per-axis violation
//! box splitting without premature downgrade.

use smallvec::SmallVec;
use std::sync::Arc;

use crate::context::{ability_flag, GameType, MoveCategory, MoveSpecialKind, TypeId};
use crate::state::HpEntry;

use super::box_outcome::make_box_or_singleton;
use super::tests_support::{collect, empty_ability, empty_item, make_ctx, make_state, mv, poke};
use super::{
    AxisMonoMode, MonotoneAnalyzer, MultiHpAxis, SolverTransitionOutcome, SplitTarget,
    ViolationInfo,
};

#[test]
fn fairy_aura_monotonicity_respects_other_alive_fairy_damage() {
    let tackle = mv(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        MoveSpecialKind::Standard,
    );
    let moonblast = mv(
        b"moonblast",
        TypeId::Fairy,
        MoveCategory::Special,
        MoveSpecialKind::Standard,
    );
    let mut fairy_aura = empty_ability();
    fairy_aura.flags[ability_flag::FAIRY_AURA / 64] |= 1u64 << (ability_flag::FAIRY_AURA % 64);
    let aura_mon = || poke(fairy_aura, empty_item(), vec![moonblast.clone()]);
    let plain_mon = || poke(empty_ability(), empty_item(), vec![tackle.clone()]);

    // No other alive mon can deal Fairy damage -> Unconditional.
    let ctx_safe = make_ctx(
        GameType::Doubles,
        vec![aura_mon(), plain_mon()],
        vec![plain_mon(), plain_mon()],
    );
    let st_safe = make_state(&ctx_safe);
    let a_safe = MonotoneAnalyzer::new(&ctx_safe);
    assert_eq!(
        a_safe.classify_poke_hp(&ctx_safe, &st_safe, 0, 0, 120),
        AxisMonoMode::Unconditional
    );

    // Alive opponent with a Fairy move -> SurviveSelf until that opponent faints.
    let ctx_foe = make_ctx(
        GameType::Doubles,
        vec![aura_mon(), plain_mon()],
        vec![
            poke(empty_ability(), empty_item(), vec![moonblast.clone()]),
            plain_mon(),
        ],
    );
    let mut st_foe = make_state(&ctx_foe);
    let a_foe = MonotoneAnalyzer::new(&ctx_foe);
    assert_eq!(
        a_foe.classify_poke_hp(&ctx_foe, &st_foe, 0, 0, 120),
        AxisMonoMode::SurviveSelf
    );
    st_foe.sides[1].pokemon[0].fainted = true;
    st_foe.sides[1].pokemon[0].hp = 0;
    assert_eq!(
        a_foe.classify_poke_hp(&ctx_foe, &st_foe, 0, 0, 120),
        AxisMonoMode::Unconditional
    );

    // Alive ally with Pixilate + Normal move -> SurviveSelf.
    let mut pixilate = empty_ability();
    pixilate.ate_type = TypeId::Fairy;
    let ctx_pix = make_ctx(
        GameType::Doubles,
        vec![aura_mon(), poke(pixilate, empty_item(), vec![tackle.clone()])],
        vec![plain_mon(), plain_mon()],
    );
    let st_pix = make_state(&ctx_pix);
    let a_pix = MonotoneAnalyzer::new(&ctx_pix);
    assert_eq!(
        a_pix.classify_poke_hp(&ctx_pix, &st_pix, 0, 0, 120),
        AxisMonoMode::SurviveSelf
    );

    // Alive opponent with Copycat -> SurviveSelf.
    let copycat = mv(
        b"copycat",
        TypeId::Normal,
        MoveCategory::Status,
        MoveSpecialKind::Copycat,
    );
    let ctx_copy = make_ctx(
        GameType::Doubles,
        vec![aura_mon(), plain_mon()],
        vec![poke(empty_ability(), empty_item(), vec![copycat]), plain_mon()],
    );
    let st_copy = make_state(&ctx_copy);
    let a_copy = MonotoneAnalyzer::new(&ctx_copy);
    assert_eq!(
        a_copy.classify_poke_hp(&ctx_copy, &st_copy, 0, 0, 120),
        AxisMonoMode::SurviveSelf
    );
}

#[test]
fn per_axis_violation_split_preserves_unviolated_sibling_and_bisects_without_downgrade() {
    let tackle = mv(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        MoveSpecialKind::Standard,
    );
    let two = || {
        vec![
            poke(empty_ability(), empty_item(), vec![tackle.clone()]),
            poke(empty_ability(), empty_item(), vec![tackle.clone()]),
        ]
    };
    let ctx = make_ctx(GameType::Doubles, two(), two());
    let parent = Arc::new(make_state(&ctx));
    let mk_entries = |n: u16| -> SmallVec<[HpEntry; 16]> {
        let p = 1.0 / f64::from(n);
        (0..n).map(|i| HpEntry { hp: 50 + i, prob: p }).collect()
    };

    // Two side-0 SurviveSelf axes; only poke 1 violated lo_faint.
    let axes = vec![
        MultiHpAxis {
            side: 0,
            poke_idx: 0,
            entries: mk_entries(8),
            mode: AxisMonoMode::SurviveSelf,
            no_lower_cond: false,
            no_upper_cond: false,
        },
        MultiHpAxis {
            side: 0,
            poke_idx: 1,
            entries: mk_entries(16),
            mode: AxisMonoMode::SurviveSelf,
            no_lower_cond: false,
            no_upper_cond: false,
        },
    ];
    let SolverTransitionOutcome::MonotoneBox(bx) =
        make_box_or_singleton(&ctx, 0, &parent, 1.0, axes)
    else {
        panic!("box expected");
    };
    let viol = ViolationInfo {
        lo_faint: 1 << 1,
        ..ViolationInfo::default()
    };
    let parts = bx.split_with_violation(&ctx, viol, SplitTarget::Lower);
    assert_eq!(parts.len(), 3, "expected peeled corner + 2 contiguous halves");
    for part in &parts {
        let SolverTransitionOutcome::MonotoneBox(sub) = part else {
            panic!("sub-box expected because axis 0 stays intact");
        };
        assert_eq!(sub.axes[0].entries.len(), 8, "unviolated axis 0 intact");
        assert!(sub.can_lower, "sub-box must keep can_lower without downgrade");
        assert!(!sub.axes[1].no_lower_cond);
    }
    let SolverTransitionOutcome::MonotoneBox(b0) = &parts[0] else {
        unreachable!();
    };
    assert_eq!(b0.axes[1].entries.len(), 1);
    assert_eq!(b0.axes[1].entries[0].hp, 50);
    let mut sum = 0.0;
    collect(&ctx, parts, &mut sum);
    assert!((sum - 1.0).abs() < 1e-12);

    // Side-0 SurviveSelf + Side-1 NoDrainOpp; only lo_drain violated -> side-0 stays intact
    // and side-1 peels its HIGHEST HP corner (entries[len - 1]).
    let mix_axes = vec![
        MultiHpAxis {
            side: 0,
            poke_idx: 0,
            entries: mk_entries(8),
            mode: AxisMonoMode::SurviveSelf,
            no_lower_cond: false,
            no_upper_cond: false,
        },
        MultiHpAxis {
            side: 1,
            poke_idx: 0,
            entries: mk_entries(10),
            mode: AxisMonoMode::NoDrainOpp,
            no_lower_cond: false,
            no_upper_cond: false,
        },
    ];
    let SolverTransitionOutcome::MonotoneBox(mix) =
        make_box_or_singleton(&ctx, 0, &parent, 1.0, mix_axes)
    else {
        panic!("box expected");
    };
    let drain_viol = ViolationInfo {
        lo_drain: true,
        ..ViolationInfo::default()
    };
    let dparts = mix.split_with_violation(&ctx, drain_viol, SplitTarget::Lower);
    let SolverTransitionOutcome::MonotoneBox(peeled) = &dparts[0] else {
        panic!("sub-box expected");
    };
    assert_eq!(peeled.axes[0].entries.len(), 8);
    assert_eq!(peeled.axes[1].entries.len(), 1);
    assert_eq!(peeled.axes[1].entries[0].hp, 59);
    let mut dsum = 0.0;
    collect(&ctx, dparts, &mut dsum);
    assert!((dsum - 1.0).abs() < 1e-12);

    // Length-4 violated axis expands directly to 4 singletons in one split.
    let small_axes = vec![MultiHpAxis {
        side: 0,
        poke_idx: 0,
        entries: mk_entries(4),
        mode: AxisMonoMode::SurviveSelf,
        no_lower_cond: false,
        no_upper_cond: false,
    }];
    let SolverTransitionOutcome::MonotoneBox(small) =
        make_box_or_singleton(&ctx, 0, &parent, 1.0, small_axes)
    else {
        panic!("box expected");
    };
    let sparts = small.split_with_violation(
        &ctx,
        ViolationInfo {
            lo_faint: 1,
            ..ViolationInfo::default()
        },
        SplitTarget::Lower,
    );
    assert_eq!(sparts.len(), 4);
    assert!(sparts
        .iter()
        .all(|p| matches!(p, SolverTransitionOutcome::Concrete { .. })));
}

#[test]
fn no_all_adj_self_classification_and_exact_provenance_gating() {
    use crate::context::MoveTargetType;
    use crate::solver::arena::{
        faint_req_violated, faint_req_violation_bits, ALL_ADJ_P1_BIT, ALL_ADJ_P2_BIT,
    };

    let tackle = mv(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        MoveSpecialKind::Standard,
    );
    let mut eq = mv(
        b"earthquake",
        TypeId::Ground,
        MoveCategory::Physical,
        MoveSpecialKind::Standard,
    );
    eq.target = MoveTargetType::AllAdjacent;

    // 2v2 with no bench: ally has Earthquake -> partner classified as NoAllAdjSelf.
    let p1 = vec![
        poke(empty_ability(), empty_item(), vec![tackle.clone()]),
        poke(empty_ability(), empty_item(), vec![eq.clone(), tackle.clone()]),
    ];
    let p2 = vec![
        poke(empty_ability(), empty_item(), vec![tackle.clone()]),
        poke(empty_ability(), empty_item(), vec![eq, tackle]),
    ];
    let ctx = make_ctx(GameType::Doubles, p1, p2);
    let st = make_state(&ctx);
    let a = MonotoneAnalyzer::new(&ctx);

    assert_eq!(
        a.classify_poke_hp(&ctx, &st, 0, 0, 100),
        AxisMonoMode::NoAllAdjSelf
    );
    assert_eq!(
        a.classify_poke_hp(&ctx, &st, 1, 0, 100),
        AxisMonoMode::NoAllAdjSelf
    );
    // The Earthquake user's own ally does NOT have Earthquake -> Unconditional.
    assert_eq!(
        a.classify_poke_hp(&ctx, &st, 0, 1, 100),
        AxisMonoMode::Unconditional
    );

    let parent = Arc::new(st.clone());
    let mk_entries = |n: u16| -> SmallVec<[HpEntry; 16]> {
        (0..n)
            .map(|i| HpEntry {
                hp: 50 + i,
                prob: 1.0 / n as f64,
            })
            .collect()
    };
    let SolverTransitionOutcome::MonotoneBox(b0) = make_box_or_singleton(
        &ctx,
        0,
        &parent,
        1.0,
        vec![MultiHpAxis {
            side: 0,
            poke_idx: 0,
            entries: mk_entries(4),
            mode: AxisMonoMode::NoAllAdjSelf,
            no_lower_cond: false,
            no_upper_cond: false,
        }],
    ) else {
        panic!("box expected");
    };
    assert!(b0.can_lower && !b0.can_upper);
    // Faint without AllAdjacent is allowed; AllAdjacent without faint is allowed; both violates.
    assert!(!faint_req_violated(true, 1u16 << 0, b0.lower_req_no_faint_mask));
    assert!(!faint_req_violated(true, ALL_ADJ_P1_BIT, b0.lower_req_no_faint_mask));
    assert!(faint_req_violated(
        true,
        (1u16 << 0) | ALL_ADJ_P1_BIT,
        b0.lower_req_no_faint_mask
    ));
    assert_eq!(
        faint_req_violation_bits(true, (1u16 << 0) | ALL_ADJ_P1_BIT, b0.lower_req_no_faint_mask),
        1u16 << 0
    );

    let SolverTransitionOutcome::MonotoneBox(b1) = make_box_or_singleton(
        &ctx,
        0,
        &parent,
        1.0,
        vec![MultiHpAxis {
            side: 1,
            poke_idx: 0,
            entries: mk_entries(4),
            mode: AxisMonoMode::NoAllAdjSelf,
            no_lower_cond: false,
            no_upper_cond: false,
        }],
    ) else {
        panic!("box expected");
    };
    assert!(!b1.can_lower && b1.can_upper);
    assert!(!faint_req_violated(false, 1u16 << 6, b1.upper_req_no_faint_mask));
    assert!(!faint_req_violated(false, ALL_ADJ_P2_BIT, b1.upper_req_no_faint_mask));
    assert!(faint_req_violated(
        false,
        (1u16 << 6) | ALL_ADJ_P2_BIT,
        b1.upper_req_no_faint_mask
    ));
    assert_eq!(
        faint_req_violation_bits(
            false,
            (1u16 << 6) | ALL_ADJ_P2_BIT,
            b1.upper_req_no_faint_mask
        ),
        1u16 << 6
    );
}
