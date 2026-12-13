use super::support::*;

use crate::engine::{StepOutcome, StepResult};

#[test]
fn pp_cache_instantiate_applies_deltas() {
    let ctx = test_ctx();
    let cache = PpTemplateCache::new();
    let in_state = make_state([16, 16, 16, 16]);
    let key = PpTemplateKey::new(&ctx, &in_state, &step_action(0, 0), &step_action(0, 0));

    let mut out_state = in_state.clone();
    out_state.sides[0].pokemon[0].pp[0] = 15;
    let result = StepResult {
        outcomes: vec![StepOutcome {
            prob: 1.0,
            terminal: None,
            state: out_state.clone(),
        }],
        remaining_mass: 0.0,
        branches_evaluated: 1,
        obs: ActionObservation::all_observed(),
    };
    cache.store(key.clone(), &in_state, &result, true);
    let replay = cache.lookup_and_instantiate(&key, &in_state).expect("hit");
    assert_eq!(replay.outcomes.len(), 1);
    assert_eq!(replay.outcomes[0].state.sides[0].pokemon[0].pp[0], 15);
    assert_eq!(replay.outcomes[0].prob, 1.0);
    assert!(replay.outcomes[0].terminal.is_none());

    let mut fresh_state = in_state.clone();
    fresh_state.sides[0].pokemon[0].pp[0] = 12;
    let replay = cache
        .lookup_and_instantiate(&key, &fresh_state)
        .expect("hit");
    assert_eq!(replay.outcomes[0].state.sides[0].pokemon[0].pp[0], 11);
}

#[test]
fn pp_cache_high_pp_shares_but_low_pp_stays_isolated() {
    let ctx = test_ctx();
    let high_a = make_state([16, 16, 16, 16]);
    let high_b = make_state([9, 16, 16, 16]);
    let low_a = make_state([2, 16, 16, 16]);
    let p1 = step_action(0, 0);
    let p2 = step_action(0, 0);
    let key_high_a = PpTemplateKey::new(&ctx, &high_a, &p1, &p2);
    let key_high_b = PpTemplateKey::new(&ctx, &high_b, &p1, &p2);
    let key_low_a = PpTemplateKey::new(&ctx, &low_a, &p1, &p2);
    assert_eq!(key_high_a.masked_state, key_high_b.masked_state);
    assert_ne!(key_low_a.masked_state, key_high_a.masked_state);
    assert_eq!(key_low_a.masked_state.sides[0].pokemon[0].pp[0], 2);
}

#[test]
fn pp_cache_complete_entry_is_not_downgraded() {
    let ctx = test_ctx();
    let cache = PpTemplateCache::new();
    let in_state = make_state([16, 16, 16, 16]);
    let key = PpTemplateKey::new(&ctx, &in_state, &step_action(0, 0), &step_action(0, 0));
    let mut out_state = in_state.clone();
    out_state.sides[0].pokemon[0].pp[0] = 15;
    let complete_result = StepResult {
        outcomes: vec![StepOutcome {
            prob: 1.0,
            terminal: None,
            state: out_state,
        }],
        remaining_mass: 0.0,
        branches_evaluated: 1,
        obs: ActionObservation::all_observed(),
    };
    cache.store(key.clone(), &in_state, &complete_result, true);
    let partial = StepResult {
        outcomes: vec![],
        remaining_mass: 0.5,
        branches_evaluated: 1,
        obs: ActionObservation::all_observed(),
    };
    cache.store(key.clone(), &in_state, &partial, false);
    let replay = cache
        .lookup_and_instantiate(&key, &in_state)
        .expect("still complete");
    assert_eq!(replay.outcomes.len(), 1);
    assert_eq!(replay.remaining_mass, 0.0);
}

#[test]
fn pp_cache_fails_closed_on_pp_underflow() {
    let ctx = test_ctx();
    let cache = PpTemplateCache::new();
    let in_state = make_state([16, 16, 16, 16]);
    let key = PpTemplateKey::new(&ctx, &in_state, &step_action(0, 0), &step_action(0, 0));
    let mut out_state = in_state.clone();
    out_state.sides[0].pokemon[0].pp[0] = 15;
    let result = StepResult {
        outcomes: vec![StepOutcome {
            prob: 1.0,
            terminal: None,
            state: out_state,
        }],
        remaining_mass: 0.0,
        branches_evaluated: 1,
        obs: ActionObservation::all_observed(),
    };
    cache.store(key.clone(), &in_state, &result, true);
    let mut drained = in_state.clone();
    drained.sides[0].pokemon[0].pp[0] = 0;
    assert!(cache.lookup_and_instantiate(&key, &drained).is_none());
}

#[test]
fn pp_cache_terminal_template_replays_directly() {
    let ctx = test_ctx();
    let cache = PpTemplateCache::new();
    let in_state = make_state([16, 16, 16, 16]);
    let key = PpTemplateKey::new(&ctx, &in_state, &step_action(0, 0), &step_action(0, 0));
    let mut ended = in_state.clone();
    ended.phase = BattlePhase::Ended { winner: 0 };
    let result = StepResult {
        outcomes: vec![StepOutcome {
            prob: 1.0,
            terminal: Some(1.0),
            state: ended.clone(),
        }],
        remaining_mass: 0.0,
        branches_evaluated: 1,
        obs: ActionObservation::all_observed(),
    };
    cache.store(key.clone(), &in_state, &result, true);
    let replay = cache.lookup_and_instantiate(&key, &in_state).expect("hit");
    assert_eq!(replay.outcomes[0].terminal, Some(1.0));
    assert_eq!(
        replay.outcomes[0].state.phase,
        BattlePhase::Ended { winner: 0 }
    );
}

#[test]
fn pp_cache_eight_threads_read_write_safely() {
    let ctx = Arc::new(test_ctx());
    let cache = Arc::new(PpTemplateCache::new());
    let in_state = make_state([16, 16, 16, 16]);
    let mut out_state = in_state.clone();
    out_state.sides[0].pokemon[0].pp[0] = 15;
    let result = StepResult {
        outcomes: vec![StepOutcome {
            prob: 1.0,
            terminal: None,
            state: out_state,
        }],
        remaining_mass: 0.0,
        branches_evaluated: 1,
        obs: ActionObservation::all_observed(),
    };
    let mut handles = Vec::new();
    for t in 0..THREADS {
        let ctx = Arc::clone(&ctx);
        let cache = Arc::clone(&cache);
        let in_state = in_state.clone();
        let result = result.clone();
        handles.push(thread::spawn(move || {
            for k in 0..500 {
                let mut key_state = in_state.clone();
                key_state.sides[1].pokemon[0].hp = 150 + ((k + t) % 40) as u16;
                let key =
                    PpTemplateKey::new(&ctx, &key_state, &step_action(0, 0), &step_action(0, 0));
                cache.store(key.clone(), &in_state, &result, true);
                if let Some(replay) = cache.lookup_and_instantiate(&key, &in_state) {
                    assert_eq!(replay.outcomes[0].state.sides[0].pokemon[0].pp[0], 15);
                }
            }
        }));
    }
    for handle in handles {
        handle.join().expect("thread panicked");
    }
    assert!(cache.len() <= PpTemplateCache::NUM_SHARDS * PpTemplateCache::PER_SHARD_LIMIT);
}

#[test]
fn pp_cache_by_ref_matches_owned_key_and_preserves_complete() {
    let ctx = test_ctx();
    let cache = PpTemplateCache::new();
    let in_state = make_state([16, 16, 16, 16]);
    let mut out_state = in_state.clone();
    out_state.sides[0].pokemon[0].pp[0] = 15;
    let p1 = step_action(0, 0);
    let p2 = step_action(0, 0);
    let complete_res = StepResult {
        outcomes: vec![StepOutcome {
            prob: 1.0,
            terminal: None,
            state: out_state,
        }],
        remaining_mass: 0.0,
        branches_evaluated: 1,
        obs: ActionObservation::all_observed(),
    };
    let mut masked = crate::state::PersistentState::default();
    crate::solver::signatures::canonical_masked_state_into(
        &ctx,
        &in_state,
        &mut masked,
        true,
        0,
        0,
        false,
        false,
    );
    cache.store_by_ref(&masked, &p1, &p2, &in_state, &complete_res, true);

    let incomplete_res = StepResult {
        outcomes: vec![],
        remaining_mass: 0.5,
        branches_evaluated: 0,
        obs: ActionObservation::all_observed(),
    };
    cache.store_by_ref(&masked, &p1, &p2, &in_state, &incomplete_res, false);

    let replay = cache
        .lookup_by_ref(&masked, &p1, &p2, &in_state)
        .expect("by-ref hit");
    assert_eq!(replay.remaining_mass, 0.0);
    assert_eq!(replay.outcomes.len(), 1);
    assert_eq!(replay.outcomes[0].state.sides[0].pokemon[0].pp[0], 15);
}
