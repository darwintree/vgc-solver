use super::*;
use crate::engine::{ActionObservation, StepOutcome, StepResult};
use crate::solver::search::forced_switch::resolve_forced_switches;
use crate::state::{HpEntry, PendingQueuedAction, PendingSwitchSlot, TurnScratch};

fn replacement(bench: usize) -> (StaticContext, StepResult) {
    let attack = make_move(
        b"hit",
        TypeId::Normal,
        MoveCategory::Physical,
        80,
        50,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        vec![poke(b"one", 100, 120, 100, vec![attack.clone()])],
        vec![poke(b"two", 1, 90, 100, vec![attack]); bench + 1],
    );
    let mut state = make_state(&ctx);
    state.sides[1].pokemon[0].hp = 0;
    state.sides[1].pokemon[0].fainted = true;
    state.sides[0].pokemon[0].hp_dist = Some(Box::new(smallvec::smallvec![
        HpEntry { hp: 90, prob: 0.25 },
        HpEntry {
            hp: 100,
            prob: 0.75
        },
    ]));
    state.phase = BattlePhase::Switch {
        pending_slots: vec![PendingSwitchSlot {
            side: 1,
            slot: 0,
            revive: false,
            baton_pass: false,
            shed_tail_hp: 0,
        }],
        remaining_actions: vec![PendingQueuedAction {
            side: 0,
            slot: 0,
            move_index: 0,
            mega: false,
            target_side: Some(1),
            target_slot: Some(0),
            priority: 0,
            speed: 120,
            sub_order: 0,
        }],
        needs_end_of_turn: true,
    };
    let step = StepResult {
        outcomes: vec![StepOutcome {
            prob: 0.8,
            terminal: None,
            state,
        }],
        remaining_mass: 0.2,
        branches_evaluated: 1,
        obs: ActionObservation {
            flags: [1, 0, 0, 0],
            ..ActionObservation::default()
        },
    };
    (ctx, step)
}

#[test]
fn forced_replacement_composes_a_queued_attack_and_preserves_turn_observation() {
    let (ctx, mut step) = replacement(1);
    let obs = step.obs;
    let hp = step.outcomes[0].state.sides[0].pokemon[0].hp_dist.clone();
    // Two equivalent paths reach the replacement. Each has a 50% KO chance.
    step.outcomes[0].prob = 0.3;
    let mut other = step.outcomes[0].clone();
    other.prob = 0.5;
    other.state.field.last_move_id_hash = 42;
    step.outcomes.push(other);
    resolve_forced_switches(&ctx, &mut step, &mut TurnScratch::new());
    assert_eq!(step.obs, obs);
    assert_eq!(step.remaining_mass, 0.2);
    let win: f64 = step
        .outcomes
        .iter()
        .filter(|o| o.terminal == Some(1.0))
        .map(|o| o.prob)
        .sum();
    assert!((win - 0.4).abs() < 1e-9);
    let mut ongoing = step.outcomes.iter().filter(|o| o.terminal.is_none());
    let miss = ongoing.next().unwrap();
    assert!(ongoing.next().is_none());
    assert!((miss.prob - 0.4).abs() < 1e-9);
    assert_eq!(miss.state.phase, BattlePhase::Turn);
    assert_eq!(miss.state.sides[1].active[0], 1);
    assert_eq!(miss.state.sides[0].pokemon[0].hp_dist, hp);
}

#[test]
fn replacement_requires_one_legal_action_on_each_side() {
    for bench in [0, 2] {
        let (ctx, mut step) = replacement(bench);
        let original = step.outcomes[0].state.clone();
        resolve_forced_switches(&ctx, &mut step, &mut TurnScratch::new());
        assert_eq!(step.outcomes.len(), 1);
        assert_eq!(step.outcomes[0].state, original);
        assert_eq!(step.outcomes[0].prob, 0.8);
        assert_eq!(step.remaining_mass, 0.2);
    }
}
