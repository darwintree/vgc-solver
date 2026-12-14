//! Thin turn coordinator for pure lock-free single-pass branching `step_battle`.

use smallvec::SmallVec;

use crate::context::{ability_flag, MoveCategory, MoveSpecialKind, StaticContext, StatusId};
use crate::engine::actions::{can_slot_mega_evolve, check_ended};
use crate::engine::branch::{
    finalize_outcomes, finalize_outcomes_dist, merge_active_branches, WorkingBranch,
};
use crate::engine::damage::{active_ability_spec_ctx, effective_speed};
use crate::engine::effects::{
    can_trigger_sitrus, maybe_trigger_sitrus, maybe_trigger_status_berry,
};
use crate::engine::invariance::{
    ActionObservation, ACTION_OBS_EXACT, ACTION_OBS_OPP_TARGET_MATTERED,
};
use crate::engine::move_exec::execute_move_action;
use crate::engine::residual::run_end_of_turn;
use crate::engine::speed::{
    effective_priority, effective_sub_order, get_move_for_action, order_actions_with_speed_ties,
};
use crate::engine::switch::{apply_mega_evolution_branching, perform_switch_in};
use crate::engine::{terminal_utility, StepOutcome, StepResult};
use crate::state::{
    BattlePhase, PendingQueuedAction, PendingSwitchSlot, PersistentState, SideAction, SlotAction,
    TurnScratch,
};

pub use crate::engine::actions::legal_side_actions;

/// Single-pass lock-free branching battle step for normal turns and switch phases.
pub fn step_battle(
    ctx: &StaticContext,
    state: &PersistentState,
    p1_action: &SideAction,
    p2_action: &SideAction,
    scratch: &mut TurnScratch,
) -> StepResult {
    step_battle_impl(ctx, state, p1_action, p2_action, scratch, false, None)
}

/// Like `step_battle`, but keeps `HpDist`s unexpanded for distributional callers.
pub fn step_battle_dist(
    ctx: &StaticContext,
    state: &PersistentState,
    p1_action: &SideAction,
    p2_action: &SideAction,
    scratch: &mut TurnScratch,
) -> StepResult {
    step_battle_impl(ctx, state, p1_action, p2_action, scratch, true, None)
}

/// One trajectory through the same rules as the certified engine. Random
/// choices are local to this call. A sampled result never carries proof mass.
pub(crate) fn sample_phase(
    ctx: &StaticContext,
    state: &PersistentState,
    actions: [&SideAction; 2],
    scratch: &mut TurnScratch,
    seed: u64,
) -> Option<PersistentState> {
    let result = step_battle_impl(
        ctx,
        state,
        actions[0],
        actions[1],
        scratch,
        true,
        Some(seed),
    );
    scratch.sample = None;
    result.outcomes.into_iter().next().map(|o| o.state)
}

fn pick(branches: &mut Vec<WorkingBranch>, rng: &mut crate::state::SplitMix64) -> usize {
    if branches.len() <= 1 {
        return 0;
    }
    let mut q = rng.unit() * branches.iter().map(|b| b.prob).sum::<f64>();
    let i = branches
        .iter()
        .position(|b| {
            q -= b.prob;
            q < 0.0
        })
        .unwrap_or(branches.len() - 1);
    branches.swap(0, i);
    branches.truncate(1);
    branches[0].prob = 1.0;
    i
}

fn step_battle_impl(
    ctx: &StaticContext,
    state: &PersistentState,
    p1_action: &SideAction,
    p2_action: &SideAction,
    scratch: &mut TurnScratch,
    dist: bool,
    seed: Option<u64>,
) -> StepResult {
    scratch.clear();
    scratch.sample = seed.map(crate::state::SplitMix64);
    if matches!(state.phase, BattlePhase::Ended { .. }) {
        let mut s = state.clone();
        s.canonicalize_in_place(ctx);
        let term = terminal_utility(&s);
        return StepResult {
            outcomes: vec![StepOutcome {
                prob: 1.0,
                terminal: term,
                state: s,
            }],
            remaining_mass: 0.0,
            branches_evaluated: 1,
            obs: ActionObservation::all_observed(),
        };
    }

    let side_actions = [p1_action, p2_action];

    // --- Phase: Switch (faint replacement, pivot, Emergency Exit, Baton Pass, Shed Tail) ---
    if let BattlePhase::Switch {
        ref pending_slots,
        ref remaining_actions,
        needs_end_of_turn,
    } = state.phase
    {
        return step_switch_phase(
            ctx,
            state,
            side_actions,
            pending_slots,
            remaining_actions,
            needs_end_of_turn,
            scratch,
            dist,
        );
    }

    // --- Phase: Normal Turn ---
    let mut root = WorkingBranch::from_root(state.clone(), 1.0);
    let mut switches: SmallVec<[(usize, usize, usize, i32); 4]> = SmallVec::new();
    let mut megas: SmallVec<[(usize, usize, i32); 2]> = SmallVec::new();
    let mut gale_wings = SmallVec::<[(usize, usize, usize); 4]>::new();
    let mut move_queue: SmallVec<[PendingQueuedAction; 4]> = SmallVec::new();

    for (s, actions) in side_actions.iter().enumerate() {
        for &act in actions.iter() {
            match act {
                SlotAction::Switch { slot, bench_index } => {
                    let sl = slot as usize;
                    let poke_idx = root.state.sides[s].active[sl];
                    if poke_idx < 0
                        || root.state.sides[s].pokemon[poke_idx as usize].fainted
                        || root.state.sides[s].pokemon[poke_idx as usize].commanding
                    {
                        continue;
                    }
                    let spe = effective_speed(ctx, &root.state, s, poke_idx as usize);
                    switches.push((s, sl, bench_index as usize, spe));
                }
                SlotAction::Move {
                    slot,
                    move_index,
                    mega,
                    target_side,
                    target_slot,
                } => {
                    let sl = slot as usize;
                    let poke_idx = root.state.sides[s].active[sl];
                    if poke_idx < 0
                        || root.state.sides[s].pokemon[poke_idx as usize].fainted
                        || root.state.sides[s].pokemon[poke_idx as usize].commanding
                    {
                        continue;
                    }
                    let ui = poke_idx as usize;
                    let spe = effective_speed(ctx, &root.state, s, ui);
                    if mega && can_slot_mega_evolve(ctx, &root.state, s, sl) {
                        megas.push((s, sl, spe));
                    }
                    let p = &root.state.sides[s].pokemon[ui];
                    let eff_idx = if p.charging_move_idx >= 0 {
                        p.charging_move_idx
                    } else if p.locked_move_idx >= 0 {
                        p.locked_move_idx
                    } else if p.encore_move_idx >= 0 {
                        p.encore_move_idx
                    } else {
                        move_index
                    };
                    let mv = get_move_for_action(ctx, s, ui, eff_idx);
                    let prio = effective_priority(ctx, &root.state, s, ui, mv);
                    let sub_order = effective_sub_order(ctx, &root.state, s, ui, false);
                    let sp = &ctx.sides[s].team[ui];
                    let mixed_priority = mv.move_type == crate::context::TypeId::Flying
                        && p.hp_dist.is_some()
                        && p.ability_active
                        && !p.gastro_acid
                        && active_ability_spec_ctx(ctx, sp, p).has_flag(ability_flag::GALE_WINGS)
                        && crate::engine::branch::hp_min(p) < sp.max_hp
                        && crate::engine::branch::hp_max(p) == sp.max_hp;
                    if mixed_priority {
                        gale_wings.push((s, ui, move_queue.len()));
                    }
                    let exact_init = mega
                        || mixed_priority
                        || p.charging_move_idx >= 0
                        || p.locked_move_idx >= 0
                        || p.encore_move_idx >= 0
                        || p.must_recharge
                        || p.uproar_turns > 0
                        || matches!(
                            mv.special_kind,
                            MoveSpecialKind::FocusPunch
                                | MoveSpecialKind::BeakBlast
                                | MoveSpecialKind::GrassyGlide
                        )
                        || (p.status == StatusId::Slp
                            && sp.moves.iter().any(|m| {
                                matches!(
                                    m.special_kind,
                                    MoveSpecialKind::Snore | MoveSpecialKind::SleepTalk
                                )
                            }));
                    let slot_id = s * 2 + sl;
                    scratch.obs.priority[slot_id] = prio;
                    scratch.obs.sub_order[slot_id] = if sub_order == 0 { -1 } else { 0 };
                    scratch.obs.flags[slot_id] = if exact_init { ACTION_OBS_EXACT } else { 0 };
                    move_queue.push(PendingQueuedAction {
                        side: s as u8,
                        slot,
                        move_index,
                        mega,
                        target_side,
                        target_slot,
                        priority: prio,
                        speed: spe,
                        sub_order,
                    });
                }
                SlotAction::Pass { .. } => {}
            }
        }
    }

    root.remaining_actions = move_queue;

    // 1. Voluntary switches (descending speed)
    switches.sort_by(|a, b| b.3.cmp(&a.3));
    let mut batch: Vec<WorkingBranch> = vec![root];
    for (s, ui, index) in gale_wings {
        let max = ctx.sides[s].team[ui].max_hp;
        let mut next = Vec::with_capacity(batch.len() * 2);
        for branch in batch {
            let split =
                crate::engine::branch::split_branch_by_hp_predicate(branch, s, ui, scratch, |hp| {
                    hp == max
                });
            if let Some(mut full) = split.matched {
                let action = &mut full.remaining_actions[index];
                action.priority = action.priority.saturating_add(1);
                next.push(full);
            }
            next.extend(split.unmatched);
        }
        batch = next;
    }
    for (s, sl, bi, _) in switches {
        batch = perform_switch_in(ctx, batch, s, sl, bi, None, scratch);
    }

    // 2. Mega Evolutions (descending pre-Mega speed; stats & abilities update before moves)
    megas.sort_by(|a, b| b.2.cmp(&a.2));
    for (s, sl, _) in megas {
        let mut next = Vec::with_capacity(batch.len());
        for b in batch {
            next.extend(apply_mega_evolution_branching(ctx, b, s, sl, scratch));
        }
        batch = next;
    }

    // 3. Quick Draw (30% chance to move first in priority bracket for attacking moves)
    let any_quick_draw = batch.iter().any(|b| {
        b.remaining_actions.iter().any(|ra| {
            let s = ra.side as usize;
            let p_idx = b.state.sides[s].active[ra.slot as usize];
            if p_idx < 0 {
                return false;
            }
            let ui = p_idx as usize;
            let p = &b.state.sides[s].pokemon[ui];
            !p.fainted
                && p.ability_active
                && !p.gastro_acid
                && active_ability_spec_ctx(ctx, &ctx.sides[s].team[ui], p)
                    .has_flag(ability_flag::QUICK_DRAW)
        })
    });
    if any_quick_draw {
        let q_len = batch
            .first()
            .map(|b| b.remaining_actions.len())
            .unwrap_or(0);
        for qi in 0..q_len {
            let mut next = Vec::with_capacity(batch.len());
            for mut b in batch {
                let Some(&ra) = b.remaining_actions.get(qi) else {
                    next.push(b);
                    continue;
                };
                let s = ra.side as usize;
                let sl = ra.slot as usize;
                let p_idx = b.state.sides[s].active[sl];
                let triggers = if p_idx >= 0 {
                    let ui = p_idx as usize;
                    let p = &b.state.sides[s].pokemon[ui];
                    let sp = &ctx.sides[s].team[ui];
                    let eff_idx = if p.charging_move_idx >= 0 {
                        p.charging_move_idx
                    } else if p.locked_move_idx >= 0 {
                        p.locked_move_idx
                    } else if p.encore_move_idx >= 0 {
                        p.encore_move_idx
                    } else {
                        ra.move_index
                    };
                    let mv = get_move_for_action(ctx, s, ui, eff_idx);
                    if !p.fainted
                        && p.ability_active
                        && !p.gastro_acid
                        && active_ability_spec_ctx(ctx, sp, p).has_flag(ability_flag::QUICK_DRAW)
                    {
                        scratch.obs.flags[s * 2 + sl] |= ACTION_OBS_EXACT;
                    }
                    !p.fainted
                        && p.ability_active
                        && !p.gastro_acid
                        && active_ability_spec_ctx(ctx, sp, p).has_flag(ability_flag::QUICK_DRAW)
                        && mv.category != MoveCategory::Status
                } else {
                    false
                };
                if triggers {
                    let mut proc_b = b.clone();
                    proc_b.scale_probability(0.3);
                    proc_b.remaining_actions[qi].sub_order = 2;
                    b.scale_probability(0.7);
                    next.push(proc_b);
                    next.push(b);
                } else {
                    next.push(b);
                }
            }
            batch = next;
        }
    }

    // 4. Pre-turn Focus Punch / Beak Blast flags & start-of-turn berry triggers
    for b in &mut batch {
        for ra in &b.remaining_actions {
            let s = ra.side as usize;
            let sl = ra.slot as usize;
            let idx = b.state.sides[s].active[sl];
            if idx < 0 {
                continue;
            }
            let ui = idx as usize;
            let p = &b.state.sides[s].pokemon[ui];
            if p.fainted {
                continue;
            }
            let eff_idx = if p.charging_move_idx >= 0 {
                p.charging_move_idx
            } else if p.locked_move_idx >= 0 {
                p.locked_move_idx
            } else if p.encore_move_idx >= 0 {
                p.encore_move_idx
            } else {
                ra.move_index
            };
            let mv = get_move_for_action(ctx, s, ui, eff_idx);
            if mv.special_kind == MoveSpecialKind::FocusPunch {
                b.transient[s].slots[sl].focus_punch_ready = true;
            }
            if mv.special_kind == MoveSpecialKind::BeakBlast {
                b.transient[s].slots[sl].beak_blast_heating = true;
            }
        }
    }
    let active_count = (ctx.active_count as usize).min(2);
    for s in 0..2 {
        for sl in 0..active_count {
            let mut any_sitrus = false;
            for b in &mut batch {
                let idx = b.state.sides[s].active[sl];
                if idx >= 0 {
                    let ui = idx as usize;
                    maybe_trigger_status_berry(ctx, &mut b.state, s, ui, scratch);
                    if !any_sitrus && can_trigger_sitrus(ctx, &b.state, s, ui) {
                        any_sitrus = true;
                    }
                }
            }
            if any_sitrus {
                let mut next = Vec::with_capacity(batch.len());
                for b in batch {
                    let idx = b.state.sides[s].active[sl];
                    if idx >= 0 {
                        next.extend(maybe_trigger_sitrus(ctx, b, s, idx as usize, scratch));
                    } else {
                        next.push(b);
                    }
                }
                batch = next;
            }
        }
    }

    // 5. Execute moves dynamically in priority + sub_order + speed order
    let (completed, paused, ended, eval_count) = run_action_loop(ctx, batch, scratch);

    // 6. End-of-turn residual effects
    let mut all_done = run_end_of_turn(ctx, completed, scratch);
    for pw in &paused {
        if let BattlePhase::Switch {
            ref remaining_actions,
            ..
        } = pw.state.phase
        {
            for ra in remaining_actions {
                let slot_id = ra.side as usize * 2 + ra.slot as usize;
                scratch.obs.flags[slot_id] |= ACTION_OBS_EXACT | ACTION_OBS_OPP_TARGET_MATTERED;
            }
        }
    }
    all_done.extend(paused);
    all_done.extend(ended);

    let mut res = finalize_any(ctx, all_done, eval_count, dist, scratch);
    res.obs = scratch.obs;
    res
}

#[allow(clippy::too_many_arguments)]
fn step_switch_phase(
    ctx: &StaticContext,
    state: &PersistentState,
    side_actions: [&SideAction; 2],
    pending_slots: &[PendingSwitchSlot],
    remaining_actions: &[PendingQueuedAction],
    needs_end_of_turn: bool,
    scratch: &mut TurnScratch,
    dist: bool,
) -> StepResult {
    let mut switches: SmallVec<[(PendingSwitchSlot, usize, i32); 4]> = SmallVec::new();
    for &ps in pending_slots {
        let s = ps.side as usize;
        if let Some(SlotAction::Switch { bench_index, .. }) = side_actions[s]
            .iter()
            .copied()
            .find(|a| matches!(a, SlotAction::Switch { slot, .. } if *slot == ps.slot))
        {
            let prev_idx = state.sides[s].active[ps.slot as usize];
            let spe = if prev_idx >= 0 {
                effective_speed(ctx, state, s, prev_idx as usize)
            } else {
                0
            };
            switches.push((ps, bench_index as usize, spe));
        }
    }
    switches.sort_by(|a, b| b.2.cmp(&a.2));

    let mut root_state = state.clone();
    root_state.phase = BattlePhase::Turn;
    let mut root = WorkingBranch::from_root(root_state, 1.0);
    root.remaining_actions = SmallVec::from_slice(remaining_actions);

    let mut batch = vec![root];
    for (ps, bi, _) in switches {
        batch = perform_switch_in(
            ctx,
            batch,
            ps.side as usize,
            ps.slot as usize,
            bi,
            Some(&ps),
            scratch,
        );
    }

    if !remaining_actions.is_empty() {
        let (completed, paused, ended, eval_count) = run_action_loop(ctx, batch, scratch);
        let mut all_done = if needs_end_of_turn {
            run_end_of_turn(ctx, completed, scratch)
        } else {
            completed
        };
        all_done.extend(paused);
        all_done.extend(ended);
        return finalize_any(ctx, all_done, eval_count, dist, scratch);
    }

    for b in &mut batch {
        check_ended(&mut b.state, None);
    }
    let final_done = if needs_end_of_turn {
        run_end_of_turn(ctx, batch, scratch)
    } else {
        batch
    };
    finalize_any(ctx, final_done, 1, dist, scratch)
}

fn finalize_any(
    ctx: &StaticContext,
    mut branches: Vec<WorkingBranch>,
    branches_evaluated: u32,
    dist: bool,
    scratch: &mut TurnScratch,
) -> StepResult {
    if let Some(rng) = &mut scratch.sample {
        pick(&mut branches, rng);
        return StepResult {
            outcomes: branches
                .into_iter()
                .map(|b| StepOutcome {
                    prob: 1.0,
                    terminal: terminal_utility(&b.state),
                    state: b.state,
                })
                .collect(),
            remaining_mass: 0.0,
            branches_evaluated,
            obs: scratch.obs,
        };
    }
    let remaining_mass = scratch.discarded_mass;
    if dist {
        finalize_outcomes_dist(ctx, branches, remaining_mass, branches_evaluated)
    } else {
        finalize_outcomes(ctx, branches, remaining_mass, branches_evaluated)
    }
}

fn run_action_loop(
    ctx: &StaticContext,
    initial_batch: Vec<WorkingBranch>,
    scratch: &mut TurnScratch,
) -> (
    Vec<WorkingBranch>,
    Vec<WorkingBranch>,
    Vec<WorkingBranch>,
    u32,
) {
    let mut active = initial_batch;
    let mut next_active: Vec<WorkingBranch> = Vec::with_capacity(active.len().max(4));
    let mut completed: Vec<WorkingBranch> = Vec::new();
    let mut paused: Vec<WorkingBranch> = Vec::new();
    let mut ended: Vec<WorkingBranch> = Vec::new();
    let mut eval_count: u32 = 0;

    if let Some(rng) = &mut scratch.sample {
        pick(&mut active, rng);
    }
    while !active.is_empty() {
        next_active.clear();
        for mut ab in active.drain(..) {
            if matches!(ab.state.phase, BattlePhase::Ended { .. })
                || check_ended(&mut ab.state, None)
            {
                ended.push(ab);
                continue;
            }
            if ab.remaining_actions.is_empty() {
                completed.push(ab);
                continue;
            }
            let mut order = order_actions_with_speed_ties(ctx, ab);
            if let Some(rng) = &mut scratch.sample {
                if order.len() > 1 {
                    let i = (rng.unit() * order.len() as f64) as usize;
                    order.swap(0, i);
                    order.truncate(1);
                    order[0].0.prob = 1.0;
                }
            }
            for (chosen_b, qa) in order {
                eval_count = eval_count.saturating_add(1);
                let res = execute_move_action(ctx, chosen_b, qa, scratch);
                next_active.extend(res.active);
                paused.extend(res.paused);
                ended.extend(res.ended);
            }
        }
        if let Some(rng) = &mut scratch.sample {
            // A pivot or KO competes for probability with continuing moves.
            // Draw once across all three sets, before the next action.
            let running = next_active.len();
            let switching = running + paused.len();
            next_active.append(&mut paused);
            next_active.append(&mut ended);
            let i = pick(&mut next_active, rng);
            if i >= switching {
                ended.append(&mut next_active);
            } else if i >= running {
                paused.append(&mut next_active);
            }
            std::mem::swap(&mut active, &mut next_active);
        } else {
            let merged = merge_active_branches(ctx, std::mem::take(&mut next_active), scratch);
            next_active = active;
            active = merged;
        }
    }

    (completed, paused, ended, eval_count)
}
