//! Thin turn coordinator for pure lock-free single-pass branching `step_battle`.

use smallvec::SmallVec;

use crate::context::{ability_flag, MoveCategory, MoveSpecialKind, StaticContext};
use crate::engine::actions::{can_slot_mega_evolve, check_ended};
use crate::engine::branch::{finalize_outcomes, merge_active_branches, WorkingBranch};
use crate::engine::damage::{active_ability_spec_ctx, effective_speed};
use crate::engine::effects::{maybe_trigger_sitrus, maybe_trigger_status_berry};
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
    scratch.clear();
    if matches!(state.phase, BattlePhase::Ended { .. }) {
        let mut s = state.clone();
        s.canonicalize_in_place(ctx);
        let term = terminal_utility(&s);
        return StepResult {
            outcomes: vec![StepOutcome { prob: 1.0, terminal: term, state: s }],
            remaining_mass: 0.0,
            branches_evaluated: 1,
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
        );
    }

    // --- Phase: Normal Turn ---
    let mut root = WorkingBranch::from_root(state.clone(), 1.0);
    let mut switches: SmallVec<[(usize, usize, usize, i32); 4]> = SmallVec::new();
    let mut megas: SmallVec<[(usize, usize, i32); 2]> = SmallVec::new();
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
                    let prio = effective_priority(ctx, &root.state, s, sl, mv);
                    let sub_order = effective_sub_order(ctx, &root.state, s, ui, false);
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
    let q_len = batch.first().map(|b| b.remaining_actions.len()).unwrap_or(0);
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
                proc_b.prob = b.prob * 0.3;
                proc_b.remaining_actions[qi].sub_order = 2;
                b.prob *= 0.7;
                next.push(proc_b);
                next.push(b);
            } else {
                next.push(b);
            }
        }
        batch = next;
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
            let mut next = Vec::with_capacity(batch.len());
            for mut b in batch {
                let idx = b.state.sides[s].active[sl];
                if idx >= 0 {
                    let ui = idx as usize;
                    maybe_trigger_status_berry(ctx, &mut b.state, s, ui, scratch);
                    next.extend(maybe_trigger_sitrus(ctx, b, s, ui, scratch));
                } else {
                    next.push(b);
                }
            }
            batch = next;
        }
    }

    // 5. Execute moves dynamically in priority + sub_order + speed order
    let (completed, paused, ended, eval_count) = run_action_loop(ctx, batch, scratch);

    // 6. End-of-turn residual effects
    let mut all_done = run_end_of_turn(ctx, completed, scratch);
    all_done.extend(paused);
    all_done.extend(ended);

    finalize_outcomes(ctx, all_done, 0.0, eval_count)
}

fn step_switch_phase(
    ctx: &StaticContext,
    state: &PersistentState,
    side_actions: [&SideAction; 2],
    pending_slots: &[PendingSwitchSlot],
    remaining_actions: &[PendingQueuedAction],
    needs_end_of_turn: bool,
    scratch: &mut TurnScratch,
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
        batch = perform_switch_in(ctx, batch, ps.side as usize, ps.slot as usize, bi, Some(&ps), scratch);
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
        return finalize_outcomes(ctx, all_done, 0.0, eval_count);
    }

    for b in &mut batch {
        check_ended(&mut b.state, None);
    }
    let final_done = if needs_end_of_turn {
        run_end_of_turn(ctx, batch, scratch)
    } else {
        batch
    };
    finalize_outcomes(ctx, final_done, 0.0, 1)
}

fn run_action_loop(
    ctx: &StaticContext,
    initial_batch: Vec<WorkingBranch>,
    scratch: &mut TurnScratch,
) -> (Vec<WorkingBranch>, Vec<WorkingBranch>, Vec<WorkingBranch>, u32) {
    let mut active = initial_batch;
    let mut completed: Vec<WorkingBranch> = Vec::new();
    let mut paused: Vec<WorkingBranch> = Vec::new();
    let mut ended: Vec<WorkingBranch> = Vec::new();
    let mut eval_count: u32 = 0;

    while !active.is_empty() {
        let mut next_active: Vec<WorkingBranch> = Vec::with_capacity(active.len() * 2);
        for mut ab in active {
            if matches!(ab.state.phase, BattlePhase::Ended { .. }) || check_ended(&mut ab.state, None) {
                ended.push(ab);
                continue;
            }
            if ab.remaining_actions.is_empty() {
                completed.push(ab);
                continue;
            }
            for (chosen_b, qa) in order_actions_with_speed_ties(ctx, ab) {
                eval_count = eval_count.saturating_add(1);
                let res = execute_move_action(ctx, chosen_b, qa, scratch);
                next_active.extend(res.active);
                paused.extend(res.paused);
                ended.extend(res.ended);
            }
        }
        active = merge_active_branches(ctx, next_active, scratch);
    }

    (completed, paused, ended, eval_count)
}
