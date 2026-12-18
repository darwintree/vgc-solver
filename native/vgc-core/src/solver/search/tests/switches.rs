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
fn replacement_with_no_bench_resolves_the_only_pass_as_a_loss() {
    let (ctx, mut step) = replacement(0);
    let actions = crate::engine::legal_side_actions(&ctx, &step.outcomes[0].state, 1);
    assert_eq!(actions.len(), 1);
    resolve_forced_switches(&ctx, &mut step, &mut TurnScratch::new());
    assert_eq!(step.outcomes.len(), 1);
    assert_eq!(step.outcomes[0].terminal, Some(1.0));
    assert_eq!(step.outcomes[0].prob, 0.8);
    assert_eq!(step.remaining_mass, 0.2);
}

#[test]
fn replacement_with_multiple_choices_preserves_the_decision() {
    let (ctx, mut step) = replacement(2);
    let original = step.outcomes[0].state.clone();
    assert_eq!(
        crate::engine::legal_side_actions(&ctx, &original, 1).len(),
        2
    );
    resolve_forced_switches(&ctx, &mut step, &mut TurnScratch::new());
    assert_eq!(step.outcomes.len(), 1);
    assert_eq!(step.outcomes[0].state, original);
    assert_eq!(step.outcomes[0].prob, 0.8);
    assert_eq!(step.remaining_mass, 0.2);
}

#[test]
fn diagnostics_require_pending_switches_and_unique_queued_actors() {
    use crate::abi::encode_persistent_state;
    use crate::solver::search::diagnostics::{canonicalize, validate_structure};

    let (ctx, step) = replacement(1);
    let valid = &step.outcomes[0].state;
    assert!(validate_structure(&ctx, valid).is_ok());
    for empty in [true, false] {
        let mut state = valid.clone();
        let BattlePhase::Switch {
            pending_slots,
            remaining_actions,
            ..
        } = &mut state.phase
        else {
            unreachable!()
        };
        if empty {
            pending_slots.clear();
        } else {
            remaining_actions.push(remaining_actions[0]);
        }
        assert!(validate_structure(&ctx, &state).is_err());
        assert!(canonicalize(&ctx, &encode_persistent_state(&state)).is_err());
    }
}

#[test]
fn queued_quick_draw_keeps_a_distinct_distribution_key_session_node_and_winner() {
    use crate::abi::encode_persistent_state;
    use crate::engine::branch::{finalize_outcomes_dist, WorkingBranch};
    use crate::solver::backup::BackupScratch;
    use crate::solver::search::{diagnostics::canonicalize, ops::intern_state};

    // After the forced replacement, either spread move KOs all opponents.
    let (mut ctx, _) = deterministic_ko();
    ctx.game_type = GameType::Doubles;
    ctx.active_count = 2;
    for (s, side) in ctx.sides.iter_mut().enumerate() {
        side.team[0].max_hp = 1;
        side.team[0].moves[0].target = MoveTargetType::AllAdjacentFoes;
        side.team.resize(3 - s, side.team[0].clone());
    }
    let mut normal = make_state(&ctx);
    for side in &mut normal.sides {
        side.pokemon[1].hp = 0;
        side.pokemon[1].fainted = true;
    }
    let queued = |side, speed| PendingQueuedAction {
        side,
        slot: 0,
        move_index: 0,
        mega: false,
        target_side: None,
        target_slot: None,
        priority: 0,
        speed,
        sub_order: 1,
    };
    normal.phase = BattlePhase::Switch {
        pending_slots: vec![PendingSwitchSlot {
            side: 0,
            slot: 1,
            revive: false,
            baton_pass: false,
            shed_tail_hp: 0,
        }],
        remaining_actions: vec![queued(0, 200), queued(1, 10)],
        needs_end_of_turn: true,
    };
    let mut quick = normal.clone();
    if let BattlePhase::Switch {
        remaining_actions, ..
    } = &mut quick.phase
    {
        remaining_actions[1].sub_order = 2;
    }
    let key = |state| canonicalize(&ctx, &encode_persistent_state(state)).unwrap();
    assert_ne!(key(&normal).bytes, key(&quick).bytes);
    let branches = vec![
        WorkingBranch::from_root(normal.clone(), 0.25),
        WorkingBranch::from_root(quick.clone(), 0.5),
        WorkingBranch::from_root(normal.clone(), 0.25),
    ];
    let step = finalize_outcomes_dist(&ctx, branches, 0., 3);
    assert_eq!(step.outcomes.len(), 2);
    assert!(step.outcomes.iter().all(|o| o.prob == 0.5));
    let session = SolverSession::new(ctx.clone(), normal.clone(), Default::default());
    let solver = Advance::new(session.shared(), Default::default());
    let mut scratch = BackupScratch::new();
    let ids: Vec<_> = step
        .outcomes
        .into_iter()
        .map(|o| intern_state(&solver, o.state, &mut scratch).unwrap())
        .collect();
    assert_eq!(ids[0], solver.root_id);
    assert_ne!(ids[0], ids[1]);
    assert_ne!(
        solver.arena.get(ids[0]).state,
        solver.arena.get(ids[1]).state
    );
    for (state, winner) in [(normal, 1.), (quick, -1.)] {
        let result = solve_bounded(ctx.clone(), state, options(100, 1e-6));
        assert!(result.exact);
        assert_eq!((result.lower_bound, result.upper_bound), (winner, winner));
    }
}
