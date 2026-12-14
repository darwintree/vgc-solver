use super::*;
use crate::engine::branch::{finalize_outcomes_dist, WorkingBranch};
use crate::engine::{legal_side_actions, step_battle, step_battle_dist};
use crate::state::{HpEntry, TurnScratch};

fn distribute(p: &mut PokemonState, low: u16, high: u16, tail: f64) {
    p.hp = low;
    p.hp_dist = Some(Box::new(smallvec::smallvec![
        HpEntry {
            hp: low,
            prob: tail
        },
        HpEntry {
            hp: high,
            prob: 1.0 - tail
        },
    ]));
}

#[test]
fn seismic_toss_then_final_gambit_uses_staraptors_remaining_hp() {
    let mut toss = make_move(
        b"seismictoss",
        TypeId::Fighting,
        MoveCategory::Physical,
        0,
        100,
        MoveSpecialKind::Standard,
    );
    toss.fixed_damage_kind = 1;
    let gambit = make_move(
        b"finalgambit",
        TypeId::Fighting,
        MoveCategory::Special,
        0,
        100,
        MoveSpecialKind::FinalGambit,
    );
    // P2 has a reserve so the 100-damage branch is an unambiguous P2 win.
    let ctx = make_ctx(
        vec![poke(b"blissey", 90, 150, 100, vec![toss.clone()])],
        vec![
            poke(b"staraptor", 150, 100, 100, vec![gambit]),
            poke(b"reserve", 1, 50, 100, vec![toss]),
        ],
    );
    for tail in [0.25, 2_f64.powi(-41)] {
        let mut state = make_state(&ctx);
        distribute(&mut state.sides[1].pokemon[0], 60, 150, tail);
        state.sides[1].pokemon[0].trapped = true;
        let [a, b] = [0, 1].map(|s| legal_side_actions(&ctx, &state, s).remove(0));
        for step in [step_battle, step_battle_dist] {
            let result = step(&ctx, &state, &a, &b, &mut TurnScratch::new());
            let won: f64 = result
                .outcomes
                .iter()
                .filter(|o| o.terminal == Some(-1.0))
                .map(|o| o.prob)
                .sum();
            assert_eq!(won, 1.0 - tail);
            if tail == 0.25 {
                assert!(result
                    .outcomes
                    .iter()
                    .any(|o| o.prob == tail && o.state.sides[0].pokemon[0].hp == 80));
            } else {
                assert_eq!(result.remaining_mass, tail);
            }
        }
        let result = solve_bounded(ctx.clone(), state, options(100, 1e-6));
        let truth = 2.0 * tail - 1.0;
        assert!(result.lower_bound <= truth && result.upper_bound >= truth);
        assert!(result.upper_bound <= truth + 1e-12);
    }
}

#[test]
fn subnormal_paralysis_after_speed_tie_remains_unknown() {
    let mut ctx = certificates::damage_position();
    ctx.ruleset.paralysis_chance = f64::from_bits(1);
    ctx.sides[0].team[0].stats.spe = 180;
    ctx.sides[0].team[0].moves[0].base_power = 500;
    let mut state = make_state(&ctx);
    state.sides[0].pokemon[0].status = StatusId::Par;
    let [a, b] = [0, 1].map(|s| legal_side_actions(&ctx, &state, s).remove(0));
    for step in [step_battle, step_battle_dist] {
        let result = step(&ctx, &state, &a, &b, &mut TurnScratch::new());
        assert!(result.remaining_mass > 0.0);
    }
    let result = solve_bounded(ctx, state, options(100, 1e-6));
    assert!(result.converged && !result.exact);
    assert!(result.lower_bound < 1.0 && result.upper_bound == 1.0);
}

#[test]
fn state_keys_keep_distinct_hp_probabilities_even_inside_one_nanounit() {
    let ctx = certificates::damage_position();
    let branch = |p| {
        let mut state = make_state(&ctx);
        distribute(&mut state.sides[0].pokemon[0], 60, 100, p);
        WorkingBranch::from_root(state, 0.5)
    };
    let delta = 2_f64.powi(-41);
    for count in [2, 3] {
        let mut batch = vec![branch(0.5), branch(0.5 + delta)];
        if count == 3 {
            batch[0].prob = 0.25;
            batch.push(batch[0].clone());
        }
        let result = finalize_outcomes_dist(&ctx, batch, 0.0, 1);
        assert_eq!(result.outcomes.len(), 2);
        let mut weights: Vec<_> = result
            .outcomes
            .iter()
            .map(|o| {
                assert_eq!(o.prob, 0.5);
                o.state.sides[0].pokemon[0].hp_dist.as_ref().unwrap()[0].prob
            })
            .collect();
        weights.sort_by(f64::total_cmp);
        assert_eq!(weights, [0.5, 0.5 + delta]);
    }
}

#[test]
fn hp_dependent_moves_match_enumerating_each_initial_hp_pair() {
    use crate::engine::branch::expand_state_hp_dists;
    use crate::state::SlotAction;
    use MoveSpecialKind::*;
    for kind in [
        Endeavor,
        HalfHp,
        HpScaledBp,
        Flail,
        Brine,
        HardPress,
        CrushGrip,
        PainSplit,
        Rest,
        HealHalf,
        Roost,
        HealWeather,
    ] {
        let category = if matches!(kind, PainSplit | Rest | HealHalf | Roost | HealWeather) {
            MoveCategory::Status
        } else {
            MoveCategory::Physical
        };
        let mut attack = make_move(b"attack", TypeId::Normal, category, 50, 100, kind);
        attack.crit_ratio = 0;
        let ctx = make_ctx(
            vec![poke(b"user", 160, 120, 100, vec![attack])],
            vec![poke(b"target", 200, 80, 100, vec![protect_move()])],
        );
        let mut state = make_state(&ctx);
        distribute(&mut state.sides[0].pokemon[0], 10, 160, 0.25);
        distribute(&mut state.sides[1].pokemon[0], 85, 200, 0.5);
        let a = legal_side_actions(&ctx, &state, 0).remove(0);
        let b = smallvec::smallvec![SlotAction::Pass { slot: 0 }];
        let run = |inputs: Vec<(PersistentState, f64)>| {
            let mut masses = std::collections::HashMap::new();
            for (start, weight) in inputs {
                let step = step_battle(&ctx, &start, &a, &b, &mut TurnScratch::new());
                assert_eq!(step.remaining_mass, 0.);
                for o in step.outcomes {
                    *masses.entry(o.state).or_insert(0.) += weight * o.prob;
                }
            }
            masses
        };
        let split = run(expand_state_hp_dists(state.clone(), 1.0));
        let folded = run(vec![(state, 1.0)]);
        assert_eq!(folded.len(), split.len(), "{kind:?}");
        for (key, mass) in split {
            assert!(
                (folded.get(&key).copied().unwrap_or(0.) - mass).abs() < 1e-14,
                "{kind:?} {mass}"
            );
        }
    }
}

#[test]
fn shed_tail_only_pivots_above_the_rounded_up_hp_cost() {
    let shed = make_move(
        b"shedtail",
        TypeId::Normal,
        MoveCategory::Status,
        0,
        100,
        MoveSpecialKind::ShedTail,
    );
    let other = poke(b"other", 100, 90, 100, vec![protect_move()]);
    let ctx = make_ctx(
        vec![poke(b"user", 151, 120, 100, vec![shed]), other.clone()],
        vec![other],
    );
    let mut state = make_state(&ctx);
    distribute(&mut state.sides[0].pokemon[0], 76, 100, 0.25);
    let a = legal_side_actions(&ctx, &state, 0).remove(0);
    let b = smallvec::smallvec![crate::state::SlotAction::Pass { slot: 0 }];
    let step = step_battle_dist(&ctx, &state, &a, &b, &mut TurnScratch::new());
    assert_eq!(step.outcomes.len(), 2);
    for o in step.outcomes {
        let p = &o.state.sides[0].pokemon[0];
        if let BattlePhase::Switch { pending_slots, .. } = o.state.phase {
            assert_eq!(
                (o.prob, p.hp, pending_slots[0].shed_tail_hp),
                (0.75, 24, 37)
            );
        } else {
            assert_eq!((o.prob, p.hp), (0.25, 76));
        }
    }
}

#[test]
fn gale_wings_priority_depends_on_the_initial_full_hp_event() {
    let mut ctx = certificates::damage_position();
    let slow = &mut ctx.sides[1].team[0];
    let flag = crate::context::ability_flag::GALE_WINGS;
    slow.ability_spec.flags[flag >> 6] |= 1 << (flag & 63);
    slow.moves[0].move_type = TypeId::Flying;
    slow.moves[0].fixed_damage_kind = 2;
    slow.moves[0].fixed_damage_value = 100;
    ctx.sides[0].team[0].moves[0].base_power = 500;
    let mut state = make_state(&ctx);
    state.sides[1].pokemon[0].ability_active = true;
    distribute(&mut state.sides[1].pokemon[0], 21, 22, 0.25);
    let [a, b] = [0, 1].map(|s| legal_side_actions(&ctx, &state, s).remove(0));
    let step = step_battle_dist(&ctx, &state, &a, &b, &mut TurnScratch::new());
    let wins = step
        .outcomes
        .iter()
        .filter(|o| o.terminal == Some(-1.))
        .map(|o| o.prob)
        .sum::<f64>();
    assert!((wins - 0.75).abs() < 1e-14);
}

#[test]
fn rounded_midpoint_covers_a_three_quarter_ulp_payoff() {
    use crate::solver::backup::BackupScratch;
    use crate::solver::search::ops;

    let ctx = certificates::damage_position();
    let (solver, root, limits) = prepare(ctx.clone(), make_state(&ctx), options(10, 0.));
    let solver = Advance::new(&solver, limits);
    let id = ops::intern_state(&solver, root, &mut BackupScratch::new()).unwrap();
    let lo = 0.25;
    let hi = lo + 2_f64.powi(-54);
    solver.arena.get(id).bound.write_monotone(
        Some((lo, 0, 0, false)),
        Some((hi, 0, 0, false)),
        false,
    );
    let result = solver.build_result(0., 0., solver.stop_reason());
    assert_eq!(result.value, lo);
    // A payoff of lo + 3 * 2^-56 is farther than the half-width 2^-55.
    assert!(result.value_error_bound >= 3.0 * 2_f64.powi(-56));
    assert_eq!(result.value_error_bound, hi - lo);
}

#[test]
fn box_format_and_split_defer_underflowed_hp_mass() {
    use crate::engine::StepOutcome;
    use crate::solver::arena::BoundedOutcome;
    use crate::solver::backup::{backup_from, BackupScratch};
    use crate::solver::search::ops;
    use crate::solver::signatures::{
        box_outcome::make_box_or_singleton, format_step_outcomes, AxisMonoMode, MultiHpAxis,
        SolverTransitionOutcome, SplitTarget,
    };

    let ctx = certificates::damage_position();
    let (solver, root, limits) = prepare(ctx.clone(), make_state(&ctx), options(10, 1e-6));
    let mut solver = solver;
    solver.analyzer.any_axis_allowed = false;
    let solver = Advance::new(&solver, limits);
    let mut state = root.clone();
    distribute(&mut state.sides[0].pokemon[0], 60, 100, f64::from_bits(1));
    let entries = *state.sides[0].pokemon[0].hp_dist.clone().unwrap();
    let step = StepOutcome {
        prob: 0.25,
        state,
        terminal: None,
    };
    let formatted = format_step_outcomes(&ctx, &solver.analyzer, &root, &[step], true);
    let mut remaining = 0.;
    assert_eq!(
        formatted
            .iter()
            .filter(|o| o.defer_subnormal(&mut remaining))
            .count(),
        1
    );
    assert!(remaining > 0.);

    // Split the same distribution lazily. All retained outcomes are terminal,
    // so only the underflowed mass prevents an exact certificate.
    let mut ended = root.clone();
    ended.phase = BattlePhase::Ended { winner: 0 };
    let axis = MultiHpAxis::new(0, 0, entries, AxisMonoMode::Opaque, false, false);
    let SolverTransitionOutcome::MonotoneBox(data) =
        make_box_or_singleton(&ctx, 0, &ended.into(), 0.25, vec![axis])
    else {
        unreachable!()
    };
    let mut scratch = BackupScratch::new();
    let id = ops::intern_state(&solver, root, &mut scratch).unwrap();
    ops::initialize_node(&solver, id);
    let lock = solver.arena.get(id).matrix.get().unwrap();
    let gid = {
        let mut matrix = lock.write().unwrap();
        let gid = matrix.get_or_create_group(0, 0).0;
        matrix.group_mut(gid).outcomes = Some(vec![
            BoundedOutcome::monotone_box(data),
            BoundedOutcome::terminal(0.75, 1., 0),
        ]);
        gid
    };
    assert!(ops::split_outcome(
        &solver,
        id,
        gid,
        0,
        0,
        SplitTarget::Any,
        &mut scratch
    ));
    assert!(lock.read().unwrap().group(gid).remaining_probability > 0.);
    backup_from(&solver, &[id], &mut scratch, false);
    let result = solver.build_result(0., 0., solver.stop_reason());
    assert!(result.converged && !result.exact);
}
