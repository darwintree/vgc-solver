use super::*;
use crate::{
    engine::StepOutcome,
    solver::search::tests::{deterministic_ko, make_state},
};

#[test]
fn terminal_then_material_then_mass_across_lazy_batches() -> Result<()> {
    let (mut ctx, _) = deterministic_ko();
    for side in &mut ctx.sides {
        let bench = side.team[0].clone();
        side.team.extend([bench.clone(), bench]);
    }
    let base = make_state(&ctx);
    let branch = |ours: usize, foes: usize, prob: f64, damage: u16| {
        let mut state = base.clone();
        for (side, n) in state.sides.iter_mut().zip([ours, foes]) {
            for mon in side.pokemon.iter_mut().skip(n) {
                mon.hp = 0;
                mon.fainted = true;
            }
        }
        state.sides[0].pokemon[0].hp -= damage;
        if foes == 0 {
            state.phase = BattlePhase::Ended { winner: 0 };
        }
        StepOutcome {
            state,
            prob,
            terminal: (foes == 0).then_some(1.),
        }
    };
    let step = StepResult {
        outcomes: vec![
            branch(3, 3, 0.5, 0),
            branch(1, 3, 0.125, 0),
            branch(3, 1, 0.0625, 1),
            branch(3, 1, 0.25, 0),
            branch(1, 1, 0.03125, 0),
            branch(1, 0, 0.03125, 0),
        ],
        remaining_mass: 0.,
        branches_evaluated: 6,
        obs: Default::default(),
    };
    let game = NativeGame::new(ctx.clone())?;
    let denom = scale(step.outcomes.iter().map(|o| o.prob), 0.)?;
    let expected = [5, 4, 3, 2, 1, 0].map(|i| {
        let o = &step.outcomes[i];
        (
            game.region(o.state.clone()).unwrap(),
            weight(o.prob, denom, false).unwrap(),
        )
    });
    let (total, data) = build(&game, step, &mut TurnScratch::new())?;
    assert_eq!(total, 6);
    let mut outcomes = materialize(&game, &data, 0, 2)?;
    outcomes.extend(materialize(&game, &data, 2, 4)?);
    let actual: Vec<_> = outcomes
        .into_iter()
        .map(|o| (o.successor, o.probability_lower))
        .collect();
    assert_eq!(actual, expected);
    let sum = actual.iter().map(|(_, p)| p.ticks()).sum::<u64>();
    assert!(sum <= S && S - sum < 100_000);
    Ok(())
}

fn factored(game: &NativeGame, state: PersistentState) -> Result<Vec<Outcome>> {
    let step = StepResult {
        outcomes: vec![StepOutcome {
            state,
            prob: 1.,
            terminal: None,
        }],
        remaining_mass: 0.,
        branches_evaluated: 1,
        obs: Default::default(),
    };
    let (total, data) = build(game, step, &mut TurnScratch::new())?;
    (0..total)
        .map(|i| Ok(materialize(game, &data, i, 1)?.pop().unwrap()))
        .collect()
}

fn dist(values: &[(u16, f64)]) -> Box<crate::state::HpDist> {
    Box::new(
        values
            .iter()
            .map(|&(hp, prob)| crate::state::HpEntry { hp, prob })
            .collect(),
    )
}

#[test]
fn mixed_faint_axis_partitions_mass_before_forming_opposing_corners() -> Result<()> {
    let (ctx, mut state) = deterministic_ko();
    state.sides[0].pokemon[0].hp_dist = Some(dist(&[(80, 0.25), (20, 0.75)]));
    state.sides[1].pokemon[0].hp_dist = Some(dist(&[(100, 0.125), (0, 0.25), (40, 0.625)]));
    let game = NativeGame::new(ctx)?;
    let events = factored(&game, state)?;
    assert_eq!(events.len(), 2);
    for (e, (lo, hi, ticks)) in events.iter().zip([(100, 40, 3 * (S / 4)), (0, 0, S / 4)]) {
        let lower = game.decode(&e.successor)?;
        let upper = game.decode(e.upper_successor.as_ref().unwrap())?;
        assert_eq!(
            (lower.sides[0].pokemon[0].hp, upper.sides[0].pokemon[0].hp),
            (20, 80)
        );
        for (corner, hp) in [(lower, lo), (upper, hi)] {
            let p = &corner.sides[1].pokemon[0];
            assert_eq!((p.hp, p.fainted), (hp, hp == 0));
        }
        assert!(
            e.probability_lower.ticks() <= ticks && ticks - e.probability_lower.ticks() < 100_000
        );
    }
    Ok(())
}

#[test]
fn recoil_threshold_cannot_be_hidden_by_a_low_representative_or_last_entry() -> Result<()> {
    use crate::solver::signatures::AxisMonoMode;
    let (mut ctx, _) = deterministic_ko();
    ctx.active_count = 2;
    ctx.game_type = crate::context::GameType::Doubles;
    for side in &mut ctx.sides {
        side.team.push(side.team[0].clone());
    }
    let attacker = &mut ctx.sides[1].team[0];
    attacker.moves[0].recoil_den = 3;
    attacker.moves[0].recoil_num = 1;
    attacker.ability_spec.opt_hp_threshold = 2;
    let mut st = make_state(&ctx);
    st.sides[0].pokemon[0].hp_dist = Some(dist(&[(100, 0.5), (80, 0.5)]));
    let foe = &mut st.sides[1].pokemon[0];
    foe.ability_active = true;
    foe.hp = 10;
    foe.hp_dist = Some(dist(&[(90, 0.5), (10, 0.5)]));
    let game = NativeGame::new(ctx)?;
    let mode = |s: &PersistentState| game.analyzer.classify_poke_hp(&game.ctx, s, 0, 0, 100);
    assert_eq!(mode(&st), AxisMonoMode::Unconditional);
    let mut concrete = st.clone();
    concrete.sides[1].pokemon[0].hp_dist = None;
    concrete.sides[1].pokemon[0].hp = 90;
    assert_eq!(mode(&concrete), AxisMonoMode::SurviveSelf);
    let events = factored(&game, st)?;
    assert_eq!(events.len(), 4);
    assert!(events.iter().all(|e| e.upper_successor.is_none()));
    Ok(())
}
