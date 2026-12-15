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
    let (total, data) = build(&ctx, step, &mut TurnScratch::new())?;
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
