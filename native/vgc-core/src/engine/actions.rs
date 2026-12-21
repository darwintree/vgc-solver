//! Exact legal action generator matching `src/engine/state.ts` (`legalSideActions`).

use smallvec::SmallVec;

use crate::context::{
    ability_flag, id_hash, move_flag, ItemArchetype, MoveCategory, MoveSpecialKind, MoveTargetType,
    RulesetId, StaticContext, TypeId,
};
use crate::engine::damage::{
    active_ability_spec, active_item_id_hash, active_item_spec, active_types, has_type,
    is_item_effect_active,
};
use crate::state::{BattlePhase, PersistentState, SideAction, SideState, SlotAction};

#[inline]
pub fn is_side_defeated(side: &SideState) -> bool {
    side.pokemon.iter().all(|p| p.fainted)
}

/// Checks if either or both sides are defeated and updates `state.phase` to `BattlePhase::Ended`.
#[inline]
pub fn check_ended(state: &mut PersistentState, prefer_winner: Option<u8>) -> bool {
    let p1_dead = is_side_defeated(&state.sides[0]);
    let p2_dead = is_side_defeated(&state.sides[1]);
    if p1_dead && p2_dead {
        state.phase = BattlePhase::Ended {
            winner: prefer_winner.unwrap_or(2),
        };
        return true;
    }
    if p1_dead {
        state.phase = BattlePhase::Ended { winner: 1 };
        return true;
    }
    if p2_dead {
        state.phase = BattlePhase::Ended { winner: 0 };
        return true;
    }
    false
}

/// Returns indices of alive, non-active bench Pokemon on `side`.
pub fn legal_bench_switches(side: &SideState) -> SmallVec<[u8; 6]> {
    let mut out = SmallVec::new();
    let active_len = (side.active_len as usize).min(2);
    for (i, p) in side.pokemon.iter().enumerate() {
        if p.fainted {
            continue;
        }
        let mut is_active = false;
        for sl in 0..active_len {
            if side.active[sl] == i as i8 {
                is_active = true;
                break;
            }
        }
        if !is_active {
            out.push(i as u8);
        }
    }
    out
}

/// Returns true iff `side` slot `slot` may Mega Evolve this turn.
pub fn can_slot_mega_evolve(
    ctx: &StaticContext,
    state: &PersistentState,
    side_idx: usize,
    slot: usize,
) -> bool {
    if !ctx.ruleset.mega_evolution_enabled {
        return false;
    }
    let side = &state.sides[side_idx];
    if side.mega_used {
        return false;
    }
    if slot >= (side.active_len as usize).min(2) {
        return false;
    }
    let poke_idx = side.active[slot];
    if poke_idx < 0 {
        return false;
    }
    let ui = poke_idx as usize;
    let p = &side.pokemon[ui];
    let sp = &ctx.sides[side_idx].team[ui];
    !p.fainted && !p.mega_evolved && p.item_active && sp.mega_forme.is_some()
}

/// Enumerates all legal `SlotAction`s for a single active slot, matching `legalSlotActions` in TS.
pub fn legal_slot_actions(
    ctx: &StaticContext,
    state: &PersistentState,
    side_idx: usize,
    slot: usize,
) -> Vec<SlotAction> {
    let side = &state.sides[side_idx];
    let opp_side_idx = 1 - side_idx;
    let slot_u8 = slot as u8;
    let side_u8 = side_idx as u8;
    let opp_u8 = opp_side_idx as u8;

    if let BattlePhase::Switch {
        ref pending_slots, ..
    } = state.phase
    {
        let pending = pending_slots
            .iter()
            .find(|ps| ps.side as usize == side_idx && ps.slot as usize == slot);
        let Some(ps) = pending else {
            return vec![SlotAction::Pass { slot: slot_u8 }];
        };
        if ps.revive {
            let active_len = (side.active_len as usize).min(2);
            let mut fainted_bench = Vec::new();
            for (i, p) in side.pokemon.iter().enumerate() {
                if !p.fainted {
                    continue;
                }
                let is_active = (0..active_len).any(|sl| side.active[sl] == i as i8);
                if !is_active {
                    fainted_bench.push(SlotAction::Switch {
                        slot: slot_u8,
                        bench_index: i as u8,
                    });
                }
            }
            return if fainted_bench.is_empty() {
                vec![SlotAction::Pass { slot: slot_u8 }]
            } else {
                fainted_bench
            };
        }
        let mut choices: Vec<_> = legal_bench_switches(side)
            .into_iter()
            .map(|bench_index| SlotAction::Switch {
                slot: slot_u8,
                bench_index,
            })
            .collect();
        let required = pending_slots
            .iter()
            .filter(|ps| ps.side == side_u8 && !ps.revive)
            .count();
        if choices.len() < required {
            choices.push(SlotAction::Pass { slot: slot_u8 });
        }
        return choices;
    }

    let poke_idx = if slot < (side.active_len as usize).min(2) {
        side.active[slot]
    } else {
        -1
    };
    if poke_idx < 0
        || side.pokemon[poke_idx as usize].fainted
        || side.pokemon[poke_idx as usize].commanding
    {
        return vec![SlotAction::Pass { slot: slot_u8 }];
    }

    let ui = poke_idx as usize;
    let poke = &side.pokemon[ui];
    let sp = &ctx.sides[side_idx].team[ui];
    let moves = &sp.moves;
    let mut actions = Vec::with_capacity(12);

    if poke.must_recharge {
        actions.push(SlotAction::Move {
            slot: slot_u8,
            move_index: 0,
            mega: false,
            target_side: None,
            target_slot: None,
        });
        return actions;
    }
    if poke.charging_move_idx >= 0 {
        actions.push(SlotAction::Move {
            slot: slot_u8,
            move_index: poke.charging_move_idx,
            mega: false,
            target_side: Some(opp_u8),
            target_slot: Some(0),
        });
        return actions;
    }
    if poke.locked_move_idx >= 0 {
        actions.push(SlotAction::Move {
            slot: slot_u8,
            move_index: poke.locked_move_idx,
            mega: false,
            target_side: Some(opp_u8),
            target_slot: Some(0),
        });
        return actions;
    }
    if poke.uproar_turns > 0 {
        if let Some(uproar_idx) = moves.iter().position(|m| m.id_hash == id_hash::UPROAR) {
            actions.push(SlotAction::Move {
                slot: slot_u8,
                move_index: uproar_idx as i8,
                mega: false,
                target_side: Some(opp_u8),
                target_slot: Some(0),
            });
            return actions;
        }
    }

    // Collect Imprison-blocked move hashes from opposing active Pokemon.
    let opp_side = &state.sides[opp_side_idx];
    let mut imprisoned: SmallVec<[u64; 8]> = SmallVec::new();
    for sl in 0..(opp_side.active_len as usize).min(2) {
        let o_idx = opp_side.active[sl];
        if o_idx < 0 {
            continue;
        }
        let op = &opp_side.pokemon[o_idx as usize];
        if !op.fainted && op.imprison {
            for om in &ctx.sides[opp_side_idx].team[o_idx as usize].moves {
                if om.id_hash != id_hash::STRUGGLE && !imprisoned.contains(&om.id_hash) {
                    imprisoned.push(om.id_hash);
                }
            }
        }
    }

    let can_mega = can_slot_mega_evolve(ctx, state, side_idx, slot);
    let mega_opts: &[bool] = if can_mega { &[false, true] } else { &[false] };
    let item_eff_active = is_item_effect_active(state, sp, poke);
    let has_assault_vest =
        item_eff_active && active_item_spec(sp, poke).archetype == ItemArchetype::AssaultVest;

    // Doubles selection checks target positions. Fainted allies and
    // opponents differ at execution time (failure vs redirection).
    let ally_slot = if slot == 0 { 1u8 } else { 0u8 };

    let mut usable_moves = 0usize;
    for (mi, mv) in moves.iter().enumerate() {
        let mi_i8 = mi as i8;
        if poke.pp[mi] == 0 {
            continue;
        }
        if poke.encore_move_idx >= 0 && poke.encore_move_idx != mi_i8 {
            continue;
        }
        if poke.choice_locked_move_idx >= 0
            && poke.choice_locked_move_idx != mi_i8
            && item_eff_active
        {
            continue;
        }
        if poke.disabled_move_idx == mi_i8 && poke.disabled_turns > 0 {
            continue;
        }
        if poke.tormented && poke.last_move_idx == mi_i8 {
            continue;
        }
        if !imprisoned.is_empty() && imprisoned.contains(&mv.id_hash) {
            continue;
        }
        if poke.taunt_turns > 0 && mv.category == MoveCategory::Status {
            continue;
        }
        if has_assault_vest
            && mv.category == MoveCategory::Status
            && mv.id_hash != id_hash::ME_FIRST
        {
            continue;
        }
        if poke.throat_chop_turns > 0 && (mv.flags & move_flag::SOUND) != 0 {
            continue;
        }
        if ctx.ruleset.id == RulesetId::Champions
            && mv.special_kind == MoveSpecialKind::FakeOut
            && poke.active_turns > 0
        {
            continue;
        }
        if ctx.ruleset.last_resort_disables_in_selection
            && mv.special_kind == MoveSpecialKind::LastResort
        {
            let mut disabled = moves.len() < 2;
            if !disabled {
                for (oi, om) in moves.iter().enumerate() {
                    if om.id_hash != id_hash::LAST_RESORT && (poke.used_moves_mask & (1 << oi)) == 0
                    {
                        disabled = true;
                        break;
                    }
                }
            }
            if disabled {
                continue;
            }
        }
        usable_moves += 1;

        for &mega in mega_opts {
            if ctx.active_count == 1 {
                let ts = if matches!(
                    mv.target,
                    MoveTargetType::SelfTarget | MoveTargetType::AllySide
                ) {
                    side_u8
                } else {
                    opp_u8
                };
                actions.push(SlotAction::Move {
                    slot: slot_u8,
                    move_index: mi_i8,
                    mega,
                    target_side: Some(ts),
                    target_slot: Some(0),
                });
            } else {
                match mv.target {
                    MoveTargetType::SelfTarget
                    | MoveTargetType::AllAdjacentFoes
                    | MoveTargetType::AllAdjacent
                    | MoveTargetType::FoeSide
                    | MoveTargetType::AllySide
                    | MoveTargetType::RandomNormal
                    | MoveTargetType::Scripted => {
                        actions.push(SlotAction::Move {
                            slot: slot_u8,
                            move_index: mi_i8,
                            mega,
                            target_side: None,
                            target_slot: None,
                        });
                    }
                    MoveTargetType::AdjacentAlly => {
                        actions.push(SlotAction::Move {
                            slot: slot_u8,
                            move_index: mi_i8,
                            mega,
                            target_side: Some(side_u8),
                            target_slot: Some(ally_slot),
                        });
                    }
                    MoveTargetType::AdjacentAllyOrSelf => {
                        actions.push(SlotAction::Move {
                            slot: slot_u8,
                            move_index: mi_i8,
                            mega,
                            target_side: Some(side_u8),
                            target_slot: Some(slot_u8),
                        });
                        actions.push(SlotAction::Move {
                            slot: slot_u8,
                            move_index: mi_i8,
                            mega,
                            target_side: Some(side_u8),
                            target_slot: Some(ally_slot),
                        });
                    }
                    MoveTargetType::AdjacentFoe => {
                        for ts in 0..ctx.active_count {
                            actions.push(SlotAction::Move {
                                slot: slot_u8,
                                move_index: mi_i8,
                                mega,
                                target_side: Some(opp_u8),
                                target_slot: Some(ts),
                            });
                        }
                    }
                    MoveTargetType::Normal | MoveTargetType::Any => {
                        for ts in 0..ctx.active_count {
                            actions.push(SlotAction::Move {
                                slot: slot_u8,
                                move_index: mi_i8,
                                mega,
                                target_side: Some(opp_u8),
                                target_slot: Some(ts),
                            });
                        }
                        actions.push(SlotAction::Move {
                            slot: slot_u8,
                            move_index: mi_i8,
                            mega,
                            target_side: Some(side_u8),
                            target_slot: Some(ally_slot),
                        });
                    }
                }
            }
        }
    }

    if usable_moves == 0 {
        actions.push(SlotAction::Move {
            slot: slot_u8,
            move_index: -1,
            mega: false,
            target_side: Some(opp_u8),
            target_slot: Some(0),
        });
    }

    // Check trapping (Ghost-types escape; Shadow Tag doesn't trap Shadow Tag; Shed Shell escapes).
    let my_types = active_types(sp, poke, false);
    let is_ghost = has_type(my_types, TypeId::Ghost);
    let my_ab = active_ability_spec(sp, poke);
    let has_shed_shell = item_eff_active && active_item_id_hash(sp, poke) == id_hash::SHED_SHELL;
    let has_shadow_tag =
        poke.ability_active && !poke.gastro_acid && my_ab.has_flag(ability_flag::SHADOW_TAG);
    let mut shadow_tagged = false;
    if !is_ghost && !has_shed_shell && !has_shadow_tag {
        for sl in 0..(opp_side.active_len as usize).min(2) {
            let o_idx = opp_side.active[sl];
            if o_idx < 0 {
                continue;
            }
            let op = &opp_side.pokemon[o_idx as usize];
            if !op.fainted
                && op.ability_active
                && !op.gastro_acid
                && active_ability_spec(&ctx.sides[opp_side_idx].team[o_idx as usize], op)
                    .has_flag(ability_flag::SHADOW_TAG)
            {
                shadow_tagged = true;
                break;
            }
        }
    }
    let octolock_trapped = poke.octolock_side >= 0 && poke.octolock_slot >= 0 && {
        let os = poke.octolock_side as usize;
        let osl = poke.octolock_slot as usize;
        osl < (state.sides[os].active_len as usize).min(2)
            && state.sides[os].active[osl] >= 0
            && !state.sides[os].pokemon[state.sides[os].active[osl] as usize].fainted
    };
    let is_trapped = (!has_shed_shell && poke.commanded)
        || (!is_ghost
            && !has_shed_shell
            && (poke.trapped
                || poke.ingrain
                || poke.partial_trap_turns > 0
                || state.field.fairy_lock_turns > 0
                || octolock_trapped
                || shadow_tagged));

    if !is_trapped {
        for bench_index in legal_bench_switches(side) {
            actions.push(SlotAction::Switch {
                slot: slot_u8,
                bench_index,
            });
        }
    }

    actions
}

/// Enumerates all legal `SideAction`s for `side` (singles & doubles), matching `legalSideActions` in TS.
pub fn legal_side_actions(
    ctx: &StaticContext,
    state: &PersistentState,
    side: usize,
) -> Vec<SideAction> {
    if matches!(state.phase, BattlePhase::Ended { .. }) {
        return Vec::new();
    }
    if ctx.active_count == 1 {
        return legal_slot_actions(ctx, state, side, 0)
            .into_iter()
            .map(|a| {
                let mut sa = SideAction::new();
                sa.push(a);
                sa
            })
            .collect();
    }

    let s0 = legal_slot_actions(ctx, state, side, 0);
    let s1 = legal_slot_actions(ctx, state, side, 1);
    let mut out = Vec::with_capacity(s0.len() * s1.len());
    for &a0 in &s0 {
        for &a1 in &s1 {
            if let (
                SlotAction::Switch {
                    bench_index: b0, ..
                },
                SlotAction::Switch {
                    bench_index: b1, ..
                },
            ) = (a0, a1)
            {
                if b0 == b1 {
                    continue;
                }
            }
            if let (SlotAction::Move { mega: true, .. }, SlotAction::Move { mega: true, .. }) =
                (a0, a1)
            {
                continue;
            }
            if matches!((a0, a1), (SlotAction::Pass { .. }, SlotAction::Pass { .. }))
                && matches!(&state.phase, BattlePhase::Switch { pending_slots, .. }
                    if pending_slots.iter().any(|p| p.side as usize == side && !p.revive))
                && !legal_bench_switches(&state.sides[side]).is_empty()
            {
                continue;
            }
            let mut sa = SideAction::new();
            sa.push(a0);
            sa.push(a1);
            out.push(sa);
        }
    }
    out
}
