//! Check the actual anytime policy (including unresolved mass) against
//! terminal Bellman values at every tuple of each small Cartesian box.
use super::*;
use crate::context::MoveCategory;
use search::{candidates, split_axis, worst_corner, Shared};

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

fn check_bound(ctx: &StaticContext, b: &HpSetBox, proof: &Proof, depth: u8) -> f64 {
    let mut memo = Distribution::default();
    let mut min = 1_f64;
    for st in concrete(b) {
        let v = exact(ctx, &st, depth, &mut memo);
        let lower = utility(point(proof, &st));
        assert!(lower <= v + 1e-12, "{lower} > {v}");
        min = min.min(v);
    }
    assert!(utility(proof.floor()) <= min + 1e-12);
    min
}

fn first(ctx: &StaticContext, b: &HpSetBox) -> transfer::Transfer {
    transfer(
        ctx,
        b,
        &legal_side_actions(ctx, &b.base, 0)[0],
        &legal_side_actions(ctx, &b.base, 1)[0],
        &mut TurnScratch::new(),
    )
}

#[test]
fn uniform_ko_maps_to_zero_and_uniform_terminal_keeps_full_mass() {
    let ctx = battle([2, 2], 2);
    let b = start(&ctx, &[((1, 0), &[1, 25, 50]), ((1, 1), &[107, 115])]);
    let tr = first(&ctx, &b);
    assert_eq!(tr.step.remaining_mass, 0.);
    for o in &tr.step.outcomes {
        let child = image(&ctx, &b, o).unwrap();
        assert_eq!(child.set((1, 0)), [0]);
        assert_eq!(child.set((1, 1)), [7, 15]);
    }
    let mut search = Search::new(&ctx, deadline(), 6, 0);
    let proof = search.prove(b.clone(), 2);
    assert_eq!(search.stats.splits, 0);
    assert!(utility(proof.floor()) > 0.99999);
    check_bound(&ctx, &b, &proof, 2);
    exhaustive(&ctx, &b, 2);
}

fn recoil(name: &[u8], ally: bool) {
    let mut ctx = if ally {
        battle([2, 2], 2)
    } else {
        battle([1, 1], 1)
    };
    let m = &mut ctx.sides[0].team[0].moves[0];
    m.id_hash = fnv1a_id(name);
    m.fixed_damage_kind = 0;
    m.target = MoveTargetType::Any;
    (
        m.move_type,
        m.category,
        m.base_power,
        m.recoil_num,
        m.recoil_den,
    ) = if name == b"bravebird" {
        (TypeId::Flying, MoveCategory::Physical, 120, 33, 100)
    } else {
        (TypeId::Fairy, MoveCategory::Special, 140, 1, 2)
    };
    let axis = if ally {
        ctx.sides[0].team[1].stats.spe = 100;
        ctx.sides[0].team[1].moves[0].fixed_damage_value = 200;
        for p in &mut ctx.sides[1].team {
            p.moves[0].fixed_damage_value = 200;
        }
        (0, 1)
    } else {
        (1, 0)
    };
    let b = start(&ctx, &[((0, 0), &[7]), (axis, &[1, 2, 30])]);
    let a = legal_side_actions(&ctx, &b.base, 0)
        .into_iter()
        .find(|r| matches!(r[0],SlotAction::Move{target_side:Some(s),..} if s as usize == axis.0))
        .unwrap();
    let d = legal_side_actions(&ctx, &b.base, 1).remove(0);
    let tr = transfer(&ctx, &b, &a, &d, &mut TurnScratch::new());
    assert!((tr.loss[axis.0][axis.1] - 1.).abs() < 1e-12);
    assert!(tr.step.outcomes.is_empty());
    // Even tiny KOs whose recoil rounds to the same amount remain unsafe.
    let mut rounded = b.clone();
    rounded.replace(&ctx, axis, vec![1, 2]).unwrap();
    assert!(transfer(&ctx, &rounded, &a, &d, &mut TurnScratch::new())
        .step
        .outcomes
        .is_empty());
    let mut search = Search::new(&ctx, deadline(), 6, 0);
    let proof = search.prove(b.clone(), 2);
    assert!(search.stats.loss_splits > 0);
    check_bound(&ctx, &b, &proof, 2);
    exhaustive(&ctx, &b, 2);
}

#[test]
fn recoil_ko_keeps_target_hp_distinct_including_ally_and_rounding() {
    recoil(b"bravebird", false);
    recoil(b"lightofruin", false);
    recoil(b"bravebird", true);
}

#[test]
fn divergent_crit_contributes_minus_one_without_renormalization() {
    let mut ctx = battle([1, 1], 1);
    let m = &mut ctx.sides[0].team[0].moves[0];
    m.fixed_damage_kind = 0;
    m.base_power = 100;
    // Normal rolls cannot KO; a crit KOs only the lower input.
    let b = start(&ctx, &[((1, 0), &[75, 110])]);
    let tr = first(&ctx, &b);
    assert!((tr.loss[1][0] - 1. / 24.).abs() < 1e-12, "{:?}", tr.loss);
    assert!((tr.step.remaining_mass - 1. / 24.).abs() < 1e-12);
    let mut search = Search::new(&ctx, deadline(), 6, 0);
    let proof = search.prove(b.clone(), 2);
    assert_eq!(search.stats.splits, 0);
    // chance() reserves native probability tolerance for unresolved mass.
    let lower = utility(proof.floor());
    assert!(lower <= 22. / 24. && lower > 22. / 24. - 3e-9, "{lower}");
    assert!(check_bound(&ctx, &b, &proof, 2) > 0.9999);
    exhaustive(&ctx, &b, 2);
}

#[test]
fn only_the_partial_sitrus_trigger_loses_credit() {
    let mut ctx = battle([1, 1], 1);
    let item = &mut ctx.sides[1].team[0].item_spec;
    item.archetype = ItemArchetype::SitrusBerry;
    item.id_hash = fnv1a_id(b"sitrusberry");
    item.is_berry = true;
    item.opt_flags |= 1;
    let m = &mut ctx.sides[0].team[0].moves[0];
    m.fixed_damage_kind = 0;
    m.base_power = 80;
    let b = start(&ctx, &[((1, 0), &[153, 170])]);
    let tr = first(&ctx, &b);
    assert!((tr.loss[1][0] - 1. / 24.).abs() < 1e-12, "{:?}", tr.loss);
    assert!(tr
        .step
        .outcomes
        .iter()
        .all(|o| mon(&o.state, (1, 0)).item_active));
    assert_eq!(Shared::new(&ctx).blocker(&b), Some((1, 0)));
    let mut search = Search::new(&ctx, deadline(), 6, 0);
    let proof = search.prove(b.clone(), 4);
    check_bound(&ctx, &b, &proof, 4);
    check_pair(
        &ctx,
        &b,
        &legal_side_actions(&ctx, &b.base, 0)[0],
        &legal_side_actions(&ctx, &b.base, 1)[0],
    );
    let mut loss = tr.loss;
    assert_eq!(split_axis(&b, &loss, 1, false, 0), None);
    let mut both = b.clone();
    both.replace(&ctx, (0, 0), vec![100, 110]).unwrap();
    loss[0][0] = 0.75;
    assert_eq!(split_axis(&both, &loss, 1, false, 0), Some((0, 0)));
}

#[test]
fn unconditional_corner_is_pointwise_safe_and_shared_across_workers() {
    let mut ctx = battle([1, 1], 1);
    ctx.sides[0].team[0].moves[0].accuracy = 90;
    let b = start(&ctx, &[((0, 0), &[60, 110]), ((1, 0), &[50, 80])]);
    let shared = Shared::new(&ctx);
    assert_eq!(shared.blocker(&b), None);
    let worst = worst_corner(&b);
    assert_eq!((mon(&worst, (0, 0)).hp, mon(&worst, (1, 0)).hp), (60, 80));
    let mut search = Search::with_shared(shared.clone(), deadline(), 6, 1000);
    let proof = search.prove(b.clone(), 0);
    let min = check_bound(&ctx, &b, &proof, 3);
    assert!((min - 0.62).abs() < 1e-10);
    assert!((utility(proof.floor()) - min).abs() < 0.001);
    assert_eq!(
        (
            search.stats.leaves,
            search.stats.corners,
            search.stats.splits
        ),
        (1, 1, 0)
    );
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut other = Search::with_shared(shared.clone(), deadline(), 6, 1000);
            assert!(Arc::ptr_eq(&proof, &other.prove(b.clone(), 0)));
            let mut subset = b.clone();
            subset.replace(&ctx, (0, 0), vec![60]).unwrap();
            assert_eq!(other.prove(subset, 0).floor(), proof.floor());
            assert_eq!((other.stats.shared_hits, other.stats.leaves), (2, 0));
        });
    });
}

#[test]
fn spent_sitrus_empty_bench_corner_and_conditional_ally() {
    let mut ctx = battle([3, 2], 2);
    for p in &mut ctx.sides[0].team {
        p.moves[0].fixed_damage_value = 200;
    }
    let item = &mut ctx.sides[1].team[0].item_spec;
    item.archetype = ItemArchetype::SitrusBerry;
    item.id_hash = fnv1a_id(b"sitrusberry");
    item.is_berry = true;
    item.opt_flags |= 1;
    let mut b = start(&ctx, &[((1, 0), &[35, 95, 170]), ((1, 1), &[1, 90])]);
    b.base.sides[1].pokemon[0].item_active = false;
    let shared = Shared::new(&ctx);
    let mut search = Search::with_shared(shared.clone(), deadline(), 6, 500);
    let proof = search.prove(b.clone(), 2);
    assert_eq!(
        (
            search.stats.corners,
            search.stats.splits,
            search.stats.leaves
        ),
        (1, 0, 1)
    );
    assert!(utility(proof.floor()) > 0.99);
    check_bound(&ctx, &b, &proof, 1);
    b.replace(&ctx, (0, 0), vec![90, 110]).unwrap();
    assert_eq!(shared.blocker(&b), Some((0, 0)));
}

#[test]
fn diverse_rows_cover_spread_and_bench_choices_against_all_replies() {
    let mut ctx = battle([3, 2], 2);
    for team in &mut ctx.sides {
        for mon in &mut team.team {
            let mut aimed = mon.moves[0].clone();
            aimed.target = MoveTargetType::AdjacentFoe;
            mon.moves.push(aimed);
        }
    }
    let b = start(&ctx, &[]);
    let rows = candidates(&ctx, &b, 6);
    assert_eq!(rows.len(), 6);
    assert!(legal_side_actions(&ctx, &b.base, 0).len() > rows.len());
    for slot in [0, 1] {
        assert!(rows
            .iter()
            .flatten()
            .any(|a| matches!(a,SlotAction::Move {slot: s,move_index:0,..} if *s==slot)));
    }
    let mut search = Search::new(&ctx, deadline(), 6, 0);
    search.prove(b.clone(), 1);
    assert_eq!(
        search.stats.cells,
        rows.len() * legal_side_actions(&ctx, &b.base, 1).len()
    );
    assert!(rows
        .iter()
        .flatten()
        .any(|a| matches!(a, SlotAction::Switch { .. })));
}

#[test]
fn double_focus_can_retarget_after_an_earlier_ko() {
    let mut ctx = battle([2, 2], 2);
    for p in &mut ctx.sides[0].team {
        p.moves[0].target = MoveTargetType::AdjacentFoe;
    }
    let b = start(&ctx, &[((1, 0), &[40, 75]), ((1, 1), &[90])]);
    let a = legal_side_actions(&ctx, &b.base, 0)
        .into_iter()
        .find(|r| {
            r.iter().all(|a| {
                matches!(
                    a,
                    SlotAction::Move {
                        target_slot: Some(0),
                        ..
                    }
                )
            })
        })
        .unwrap();
    let d = legal_side_actions(&ctx, &b.base, 1).remove(0);
    let tr = transfer(&ctx, &b, &a, &d, &mut TurnScratch::new());
    // Both inputs lose the targeted foe. Only one loses another 50 HP.
    for (s, hp) in concrete(&b).iter().zip([40, 90]) {
        let step = step_battle(&ctx, s, &a, &d, &mut TurnScratch::new());
        for o in step.outcomes {
            assert!(mon(&o.state, (1, 0)).fainted);
            assert_eq!(mon(&o.state, (1, 1)).hp, hp);
        }
    }
    assert_eq!(tr.loss[1][0], 1.);
    let mut search = Search::new(&ctx, deadline(), 6, 0);
    check_bound(&ctx, &b, &search.prove(b.clone(), 3), 3);

    let move_spec = &mut ctx.sides[0].team[0].moves[0];
    move_spec.drain_num = 1;
    move_spec.drain_den = 2;
    assert!(HpSetBox::new(&ctx, b.base).is_err());
}

#[test]
fn matching_terminal_endpoints_cannot_hide_an_interior_berry_save() {
    // A single spread hit into two opponents can end the battle before
    // they move. Here the low input faints immediately, the middle eats
    // Sitrus, and the high input survives without a berry until hit two.
    let mut ctx = battle([2, 2], 2);
    ctx.sides[0].team[0].stats.spe = 220;
    ctx.sides[0].team[0].moves[0].fixed_damage_value = 50;
    ctx.sides[0].team[1].moves[0].fixed_damage_value = 95;
    let item = &mut ctx.sides[1].team[0].item_spec;
    item.archetype = ItemArchetype::SitrusBerry;
    item.id_hash = fnv1a_id(b"sitrusberry");
    item.is_berry = true;
    item.opt_flags |= 1;
    let b = start(&ctx, &[((1, 0), &[50, 130, 140]), ((1, 1), &[10])]);
    let a = legal_side_actions(&ctx, &b.base, 0).remove(0);
    let d = legal_side_actions(&ctx, &b.base, 1).remove(0);
    for (s, ended) in concrete(&b).iter().zip([true, false, true]) {
        let step = step_battle(&ctx, s, &a, &d, &mut TurnScratch::new());
        assert!(step.outcomes.iter().all(|o| o.terminal.is_some() == ended));
    }
    assert_eq!(first(&ctx, &b).step.remaining_mass, 1.);
    exhaustive(&ctx, &b, 2);
}

#[test]
fn one_spread_hit_covers_large_simultaneous_ko_support() {
    let mut ctx = battle([2, 2], 2);
    ctx.sides[0].team[0].stats.spe = 220;
    let m = &mut ctx.sides[0].team[1].moves[0];
    m.special_kind = MoveSpecialKind::Tailwind;
    m.category = MoveCategory::Status;
    m.target = MoveTargetType::AllySide;
    m.base_power = 0;
    m.fixed_damage_kind = 0;
    let hp: Vec<u16> = (1..=50).step_by(5).collect();
    let b = start(&ctx, &[((1, 0), &hp), ((1, 1), &hp)]);
    let tr = first(&ctx, &b);
    assert_eq!(tr.step.remaining_mass, 0.);
    assert_eq!(tr.step.outcomes[0].terminal, Some(1.));
    exhaustive(&ctx, &b, 1);
}
