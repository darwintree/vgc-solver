//! Non-damaging and special-effect status move execution matching `src/engine/turn.ts`.

use crate::context::{
    ability_flag, id_hash, move_flag, ItemArchetype, MoveCategory, MoveSpec, MoveSpecialKind,
    MoveTargetType, StaticContext, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::engine::actions::legal_bench_switches;
use crate::engine::branch::{
    apply_heal_to_hp, expand_slot_hp, side_has_active_ability_flag, split_branch_by_hp_predicate,
    WorkingBranch,
};
use crate::engine::damage::{
    active_ability_spec_ctx, active_item_spec, active_stats, active_types, apply_boost_to_stat,
    effective_field_weather, get_slot_trans, has_type, is_item_effect_active, js_round,
    type_effectiveness,
};
use crate::engine::effects::{
    apply_fixed_damage_with_thresholds, apply_stat_boost, can_apply_status_ext, consume_item,
    maybe_trigger_status_berry, set_terrain, set_weather,
};
use crate::engine::invariance::{ACTION_OBS_EXACT, ACTION_OBS_OPP_TARGET_MATTERED};
use crate::engine::move_exec::{accuracy_probability, ResolvedTarget};
use crate::engine::residual::{inflict_confusion_ext, inflict_status_ext};
use crate::engine::switch::perform_switch_in;
use crate::state::{BattlePhase, FutureMoveSlot, PendingSwitchSlot, TurnScratch};

/// Result of attempting status-move handling (`WorkingBranch` kept inline to avoid heap
/// allocation on every damaging move in the hot path).
#[allow(clippy::large_enum_variant)]
pub enum StatusMoveOutcome {
    /// Status move was completely handled; produces `(active, paused)` branches.
    Handled {
        active: Vec<WorkingBranch>,
        paused: Vec<WorkingBranch>,
    },
    /// Move is not a handled status move; return branch to damaging move pipeline.
    NotHandled(WorkingBranch),
}

#[inline]
fn done_active(b: WorkingBranch) -> StatusMoveOutcome {
    StatusMoveOutcome::Handled {
        active: vec![b],
        paused: Vec::new(),
    }
}

/// Attempts to execute a status / field / support / protection / healing / disruption move.
#[allow(clippy::too_many_arguments)]
pub fn try_execute_status_move(
    ctx: &StaticContext,
    mut cur: WorkingBranch,
    actor_side: usize,
    actor_slot: usize,
    poke_idx: usize,
    target_slot_hint: Option<u8>,
    mv: &MoveSpec,
    targets_pre: &[ResolvedTarget],
    scratch: &mut TurnScratch,
) -> StatusMoveOutcome {
    let opp_side = 1 - actor_side;
    let atk_sp = &ctx.sides[actor_side].team[poke_idx];
    let atk_ab =
        *active_ability_spec_ctx(ctx, atk_sp, &cur.state.sides[actor_side].pokemon[poke_idx]);
    let atk_ab_active = cur.state.sides[actor_side].pokemon[poke_idx].ability_active
        && !cur.state.sides[actor_side].pokemon[poke_idx].gastro_acid;

    // 1. Protect / Spiky Shield / King's Shield / Baneful Bunker / Endure
    if (mv.flags & move_flag::PROTECT) != 0 || mv.special_kind == MoveSpecialKind::Endure {
        let someone_left = cur.remaining_actions.iter().any(|ra| {
            let r_idx = cur.state.sides[ra.side as usize].active[ra.slot as usize];
            r_idx >= 0 && !cur.state.sides[ra.side as usize].pokemon[r_idx as usize].fainted
        });
        if !someone_left {
            let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            p.protect_streak = 0;
            p.last_move_failed = true;
            return done_active(cur);
        }
        let streak = cur.state.sides[actor_side].pokemon[poke_idx].protect_streak;
        let denom: f64 = if streak == 0 {
            1.0
        } else {
            (3u32.saturating_pow(streak as u32).min(729)) as f64
        };
        let p_succ = 1.0 / denom;
        let mut active = Vec::with_capacity(2);
        if p_succ >= 1.0 {
            apply_protect_success(&mut cur, actor_side, actor_slot, poke_idx, mv.special_kind);
            active.push(cur);
        } else {
            let mut succ = cur.clone();
            succ.scale_probability(p_succ);
            apply_protect_success(&mut succ, actor_side, actor_slot, poke_idx, mv.special_kind);
            cur.scale_probability(1.0 - p_succ);
            let pk = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            pk.protect_streak = 0;
            pk.last_move_failed = true;
            active.push(succ);
            active.push(cur);
        }
        return StatusMoveOutcome::Handled {
            active,
            paused: Vec::new(),
        };
    }

    match mv.special_kind {
        MoveSpecialKind::WideGuard => {
            cur.transient[actor_side].wide_guard = true;
            return done_active(cur);
        }
        MoveSpecialKind::QuickGuard => {
            cur.transient[actor_side].quick_guard = true;
            return done_active(cur);
        }
        MoveSpecialKind::Redirect => {
            if ctx.active_count > 1 {
                cur.transient[actor_side].slots[actor_slot].redirect_kind =
                    if mv.id_hash == id_hash::RAGE_POWDER {
                        2
                    } else {
                        1
                    };
            } else {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::AllySwitch => {
            if ctx.active_count == 2 {
                cur.state.sides[actor_side].active.swap(0, 1);
                cur.transient[actor_side].slots.swap(0, 1);
            } else {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::HelpingHand => {
            let ally_slot = if actor_slot == 0 { 1 } else { 0 };
            let ally_idx = if ctx.active_count == 2 {
                cur.state.sides[actor_side].active[ally_slot]
            } else {
                -1
            };
            let will_move = ally_idx >= 0
                && cur
                    .remaining_actions
                    .iter()
                    .any(|ra| ra.side as usize == actor_side && ra.slot as usize == ally_slot);
            if ally_idx >= 0
                && !cur.state.sides[actor_side].pokemon[ally_idx as usize].fainted
                && will_move
            {
                cur.transient[actor_side].slots[ally_slot].helping_hand_count =
                    cur.transient[actor_side].slots[ally_slot]
                        .helping_hand_count
                        .saturating_add(1);
            } else {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::AfterYou | MoveSpecialKind::Quash => {
            if let Some(t) = targets_pre.first() {
                if let Some(ra) = cur
                    .remaining_actions
                    .iter_mut()
                    .find(|x| x.side as usize == t.side && x.slot as usize == t.slot)
                {
                    scratch.obs.flags[t.side * 2 + t.slot] |= ACTION_OBS_EXACT;
                    if mv.special_kind == MoveSpecialKind::AfterYou {
                        ra.priority = 100;
                        ra.sub_order = 10;
                    } else {
                        ra.priority = -100;
                        ra.sub_order = 0;
                    }
                    return done_active(cur);
                }
            }
            cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            return done_active(cur);
        }
        MoveSpecialKind::StealthRock
        | MoveSpecialKind::Spikes
        | MoveSpecialKind::ToxicSpikes
        | MoveSpecialKind::StickyWeb => {
            let opp_mb = !(atk_ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER))
                && side_has_active_ability_flag(
                    ctx,
                    &cur.state,
                    opp_side,
                    ability_flag::MAGIC_BOUNCE,
                );
            let dest = if opp_mb { actor_side } else { opp_side };
            match mv.special_kind {
                MoveSpecialKind::StealthRock => cur.state.sides[dest].stealth_rock = true,
                MoveSpecialKind::Spikes => {
                    cur.state.sides[dest].spikes = (cur.state.sides[dest].spikes + 1).min(3);
                }
                MoveSpecialKind::ToxicSpikes => {
                    cur.state.sides[dest].toxic_spikes =
                        (cur.state.sides[dest].toxic_spikes + 1).min(2);
                }
                MoveSpecialKind::StickyWeb => cur.state.sides[dest].sticky_web = true,
                _ => {}
            }
            return done_active(cur);
        }
        MoveSpecialKind::Tailwind => {
            if cur.state.sides[actor_side].tailwind_turns == 0 {
                cur.state.sides[actor_side].tailwind_turns = 4;
            } else {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::Reflect | MoveSpecialKind::LightScreen | MoveSpecialKind::AuroraVeil => {
            let p = &cur.state.sides[actor_side].pokemon[poke_idx];
            let light_clay = is_item_effect_active(&cur.state, atk_sp, p)
                && active_item_spec(atk_sp, p).archetype == ItemArchetype::LightClay;
            let turns = if light_clay { 8 } else { 5 };
            match mv.special_kind {
                MoveSpecialKind::Reflect => {
                    if cur.state.sides[actor_side].reflect_turns == 0 {
                        cur.state.sides[actor_side].reflect_turns = turns;
                    } else {
                        cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
                    }
                }
                MoveSpecialKind::LightScreen => {
                    if cur.state.sides[actor_side].light_screen_turns == 0 {
                        cur.state.sides[actor_side].light_screen_turns = turns;
                    } else {
                        cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
                    }
                }
                MoveSpecialKind::AuroraVeil => {
                    if effective_field_weather(ctx, &cur.state) == WeatherId::Snow
                        && cur.state.sides[actor_side].aurora_veil_turns == 0
                    {
                        cur.state.sides[actor_side].aurora_veil_turns = turns;
                    } else {
                        cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
                    }
                }
                _ => {}
            }
            return done_active(cur);
        }
        MoveSpecialKind::Safeguard => {
            if cur.state.sides[actor_side].safeguard_turns == 0 {
                cur.state.sides[actor_side].safeguard_turns = 5;
            } else {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::TrickRoom => {
            cur.state.field.trick_room_turns = if cur.state.field.trick_room_turns > 0 {
                0
            } else {
                5
            };
            return done_active(cur);
        }
        MoveSpecialKind::Gravity => {
            if cur.state.field.gravity_turns == 0 {
                cur.state.field.gravity_turns = 5;
            } else {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::FairyLock => {
            if cur.state.field.fairy_lock_turns == 0 {
                cur.state.field.fairy_lock_turns = 2;
            } else {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::MagicRoom => {
            cur.state.field.magic_room_turns = if cur.state.field.magic_room_turns > 0 {
                0
            } else {
                5
            };
            return done_active(cur);
        }
        MoveSpecialKind::WonderRoom => {
            cur.state.field.wonder_room_turns = if cur.state.field.wonder_room_turns > 0 {
                0
            } else {
                5
            };
            return done_active(cur);
        }
        MoveSpecialKind::SetWeather if mv.sets_weather != WeatherId::None => {
            set_weather(ctx, &mut cur.state, mv.sets_weather, actor_side, poke_idx);
            return done_active(cur);
        }
        MoveSpecialKind::SetTerrain if mv.sets_terrain != TerrainId::None => {
            set_terrain(
                ctx,
                &mut cur.state,
                mv.sets_terrain,
                actor_side,
                poke_idx,
                scratch,
            );
            return done_active(cur);
        }
        MoveSpecialKind::ChillyReception => {
            set_weather(ctx, &mut cur.state, WeatherId::Snow, actor_side, poke_idx);
            if !legal_bench_switches(&cur.state.sides[actor_side]).is_empty() {
                cur.state.phase = BattlePhase::Switch {
                    pending_slots: vec![PendingSwitchSlot {
                        side: actor_side as u8,
                        slot: actor_slot as u8,
                        revive: false,
                        baton_pass: false,
                        shed_tail_hp: 0,
                    }],
                    remaining_actions: cur.remaining_actions.iter().copied().collect(),
                    needs_end_of_turn: true,
                };
                return StatusMoveOutcome::Handled {
                    active: Vec::new(),
                    paused: vec![cur],
                };
            }
            return done_active(cur);
        }
        MoveSpecialKind::Haze => {
            for s in 0..2 {
                let len = (cur.state.sides[s].active_len as usize).min(2);
                for sl in 0..len {
                    let idx = cur.state.sides[s].active[sl];
                    if idx >= 0 {
                        cur.state.sides[s].pokemon[idx as usize].boosts = [0; 7];
                    }
                }
            }
            return done_active(cur);
        }
        MoveSpecialKind::TidyUp => {
            for s in 0..2 {
                cur.state.sides[s].stealth_rock = false;
                cur.state.sides[s].spikes = 0;
                cur.state.sides[s].toxic_spikes = 0;
                cur.state.sides[s].sticky_web = false;
                let len = (cur.state.sides[s].active_len as usize).min(2);
                for sl in 0..len {
                    let idx = cur.state.sides[s].active[sl];
                    if idx >= 0 {
                        cur.state.sides[s].pokemon[idx as usize].substitute_hp = 0;
                    }
                }
            }
            apply_stat_boost(
                ctx, &mut cur, actor_side, poke_idx, 0, 1, false, false, None, true, scratch,
            );
            apply_stat_boost(
                ctx, &mut cur, actor_side, poke_idx, 4, 1, false, false, None, true, scratch,
            );
            return done_active(cur);
        }
        MoveSpecialKind::CourtChange => {
            let [s0, s1] = &mut cur.state.sides;
            std::mem::swap(&mut s0.stealth_rock, &mut s1.stealth_rock);
            std::mem::swap(&mut s0.spikes, &mut s1.spikes);
            std::mem::swap(&mut s0.toxic_spikes, &mut s1.toxic_spikes);
            std::mem::swap(&mut s0.sticky_web, &mut s1.sticky_web);
            std::mem::swap(&mut s0.tailwind_turns, &mut s1.tailwind_turns);
            std::mem::swap(&mut s0.reflect_turns, &mut s1.reflect_turns);
            std::mem::swap(&mut s0.light_screen_turns, &mut s1.light_screen_turns);
            std::mem::swap(&mut s0.aurora_veil_turns, &mut s1.aurora_veil_turns);
            std::mem::swap(&mut s0.safeguard_turns, &mut s1.safeguard_turns);
            return done_active(cur);
        }
        MoveSpecialKind::PerishSong => {
            for s in 0..2 {
                let len = (cur.state.sides[s].active_len as usize).min(2);
                for sl in 0..len {
                    let idx = cur.state.sides[s].active[sl];
                    if idx < 0 {
                        continue;
                    }
                    let ui = idx as usize;
                    let tp = &mut cur.state.sides[s].pokemon[ui];
                    if tp.fainted || tp.perish_turns > 0 {
                        continue;
                    }
                    if tp.ability_active
                        && !tp.gastro_acid
                        && active_ability_spec_ctx(ctx, &ctx.sides[s].team[ui], tp)
                            .has_flag(ability_flag::SOUNDPROOF)
                    {
                        continue;
                    }
                    tp.perish_turns = 4;
                }
            }
            return done_active(cur);
        }
        MoveSpecialKind::Wish => {
            if cur.state.sides[actor_side].wish_turns[actor_slot] == 0 {
                cur.state.sides[actor_side].wish_turns[actor_slot] = 2;
                cur.state.sides[actor_side].wish_hp[actor_slot] = (atk_sp.max_hp / 2).max(1);
            } else {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::FutureSight => {
            scratch.obs.flags[actor_side * 2 + actor_slot] |= ACTION_OBS_OPP_TARGET_MATTERED;
            let tslot = (target_slot_hint.unwrap_or(0) as usize).min(1);
            if cur.state.sides[opp_side].future_moves[tslot].is_none() {
                cur.state.sides[opp_side].future_moves[tslot] = Some(FutureMoveSlot {
                    turns: 3,
                    source_side: actor_side as u8,
                    source_idx: poke_idx as u8,
                    move_id_hash: mv.id_hash,
                });
            } else {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::HealBell => {
            for tp in &mut cur.state.sides[actor_side].pokemon {
                if !tp.fainted {
                    tp.status = StatusId::None;
                    tp.status_turns = 0;
                }
            }
            return done_active(cur);
        }
        MoveSpecialKind::CorrosiveGas => {
            for t in targets_pre {
                let dp = &cur.state.sides[t.side].pokemon[t.poke_idx];
                let dsp = &ctx.sides[t.side].team[t.poke_idx];
                let prot =
                    get_slot_trans(&cur.state, &cur.transient, t.side, t.poke_idx).protecting;
                let sticky = dp.ability_active
                    && !dp.gastro_acid
                    && active_ability_spec_ctx(ctx, dsp, dp).has_flag(ability_flag::STICKY_HOLD);
                if !dp.fainted && !prot && dp.item_active && dsp.item_removable && !sticky {
                    consume_item(ctx, &mut cur.state, t.side, t.poke_idx, false, scratch);
                }
            }
            return done_active(cur);
        }
        MoveSpecialKind::ShedTail => {
            let cost = atk_sp.max_hp.div_ceil(2);
            if cur.state.sides[actor_side].pokemon[poke_idx].substitute_hp > 0
                || legal_bench_switches(&cur.state.sides[actor_side]).is_empty()
            {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
                return done_active(cur);
            }
            let split =
                split_branch_by_hp_predicate(cur, actor_side, poke_idx, scratch, |hp| hp > cost);
            let mut active = Vec::new();
            let mut paused = Vec::new();
            if let Some(mut failed) = split.unmatched {
                failed.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
                active.push(failed);
            }
            if let Some(mut paid) = split.matched {
                let sub_hp = (atk_sp.max_hp / 4).max(1);
                paid.state.sides[actor_side].pokemon[poke_idx].substitute_hp = sub_hp;
                for mut b in apply_fixed_damage_with_thresholds(
                    ctx, paid, actor_side, poke_idx, cost, true, false, scratch,
                ) {
                    b.state.phase = BattlePhase::Switch {
                        pending_slots: vec![PendingSwitchSlot {
                            side: actor_side as u8,
                            slot: actor_slot as u8,
                            revive: false,
                            baton_pass: false,
                            shed_tail_hp: sub_hp,
                        }],
                        remaining_actions: b.remaining_actions.iter().copied().collect(),
                        needs_end_of_turn: true,
                    };
                    paused.push(b);
                }
            }
            return StatusMoveOutcome::Handled { active, paused };
        }
        MoveSpecialKind::Substitute => {
            let cost = atk_sp.max_hp / 4;
            if cur.state.sides[actor_side].pokemon[poke_idx].substitute_hp == 0 && cost > 0 {
                let sp = split_branch_by_hp_predicate(cur, actor_side, poke_idx, scratch, |hp| {
                    hp > cost
                });
                let mut active = Vec::with_capacity(2);
                if let Some(mut m) = sp.matched {
                    m.state.sides[actor_side].pokemon[poke_idx].substitute_hp = cost;
                    active.extend(apply_fixed_damage_with_thresholds(
                        ctx, m, actor_side, poke_idx, cost, true, false, scratch,
                    ));
                }
                if let Some(mut u) = sp.unmatched {
                    u.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
                    active.push(u);
                }
                return StatusMoveOutcome::Handled {
                    active,
                    paused: Vec::new(),
                };
            }
            cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            return done_active(cur);
        }
        MoveSpecialKind::BellyDrum => {
            let cost = atk_sp.max_hp / 2;
            if cur.state.sides[actor_side].pokemon[poke_idx].boosts[0] < 6
                && atk_sp.max_hp > 1
                && cost > 0
            {
                let sp = split_branch_by_hp_predicate(cur, actor_side, poke_idx, scratch, |hp| {
                    hp > cost
                });
                let mut active = Vec::with_capacity(2);
                if let Some(m) = sp.matched {
                    for mut b in apply_fixed_damage_with_thresholds(
                        ctx, m, actor_side, poke_idx, cost, true, false, scratch,
                    ) {
                        if !b.state.sides[actor_side].pokemon[poke_idx].fainted {
                            apply_stat_boost(
                                ctx, &mut b, actor_side, poke_idx, 0, 12, false, false, None, true,
                                scratch,
                            );
                        }
                        active.push(b);
                    }
                }
                if let Some(mut u) = sp.unmatched {
                    u.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
                    active.push(u);
                }
                return StatusMoveOutcome::Handled {
                    active,
                    paused: Vec::new(),
                };
            }
            cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            return done_active(cur);
        }
        MoveSpecialKind::ClangorousSoul => {
            let cost = atk_sp.max_hp / 3;
            if cost > 0 {
                let sp = split_branch_by_hp_predicate(cur, actor_side, poke_idx, scratch, |hp| {
                    hp > cost
                });
                let mut active = Vec::with_capacity(2);
                if let Some(m) = sp.matched {
                    for mut b in apply_fixed_damage_with_thresholds(
                        ctx, m, actor_side, poke_idx, cost, true, false, scratch,
                    ) {
                        if !b.state.sides[actor_side].pokemon[poke_idx].fainted {
                            for si in 0..5 {
                                apply_stat_boost(
                                    ctx, &mut b, actor_side, poke_idx, si, 1, false, false, None,
                                    true, scratch,
                                );
                            }
                        }
                        active.push(b);
                    }
                }
                if let Some(mut u) = sp.unmatched {
                    u.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
                    active.push(u);
                }
                return StatusMoveOutcome::Handled {
                    active,
                    paused: Vec::new(),
                };
            }
            return done_active(cur);
        }
        MoveSpecialKind::NoRetreat => {
            if !cur.state.sides[actor_side].pokemon[poke_idx].no_retreat_used {
                cur.state.sides[actor_side].pokemon[poke_idx].no_retreat_used = true;
                cur.state.sides[actor_side].pokemon[poke_idx].trapped = true;
                for si in 0..5 {
                    apply_stat_boost(
                        ctx, &mut cur, actor_side, poke_idx, si, 1, false, false, None, true,
                        scratch,
                    );
                }
            } else {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::Curse => {
            let is_ghost = has_type(
                active_types(
                    atk_sp,
                    &cur.state.sides[actor_side].pokemon[poke_idx],
                    false,
                ),
                TypeId::Ghost,
            );
            if !is_ghost {
                apply_stat_boost(
                    ctx, &mut cur, actor_side, poke_idx, 4, -1, false, false, None, true, scratch,
                );
                apply_stat_boost(
                    ctx, &mut cur, actor_side, poke_idx, 0, 1, false, false, None, true, scratch,
                );
                apply_stat_boost(
                    ctx, &mut cur, actor_side, poke_idx, 1, 1, false, false, None, true, scratch,
                );
                return done_active(cur);
            }
            if let Some(t) = targets_pre.first() {
                if !cur.state.sides[t.side].pokemon[t.poke_idx].cursed {
                    cur.state.sides[t.side].pokemon[t.poke_idx].cursed = true;
                    let cost = (atk_sp.max_hp / 2).max(1);
                    let active = apply_fixed_damage_with_thresholds(
                        ctx, cur, actor_side, poke_idx, cost, true, false, scratch,
                    );
                    return StatusMoveOutcome::Handled {
                        active,
                        paused: Vec::new(),
                    };
                }
            }
            cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            return done_active(cur);
        }
        MoveSpecialKind::FocusEnergy => {
            let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            if !p.focus_energy {
                p.focus_energy = true;
            } else {
                p.last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::DragonCheer => {
            let ally_slot = if actor_slot == 0 { 1 } else { 0 };
            let ally_idx = if ctx.active_count == 2 {
                cur.state.sides[actor_side].active[ally_slot]
            } else {
                -1
            };
            if ally_idx >= 0 && !cur.state.sides[actor_side].pokemon[ally_idx as usize].fainted {
                let aui = ally_idx as usize;
                if cur.state.sides[actor_side].pokemon[aui].dragon_cheer == 0 {
                    let is_dragon = has_type(
                        active_types(
                            &ctx.sides[actor_side].team[aui],
                            &cur.state.sides[actor_side].pokemon[aui],
                            false,
                        ),
                        TypeId::Dragon,
                    );
                    cur.state.sides[actor_side].pokemon[aui].dragon_cheer =
                        if is_dragon { 2 } else { 1 };
                }
            } else {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::Charge => {
            cur.state.sides[actor_side].pokemon[poke_idx].charged = true;
            apply_stat_boost(
                ctx, &mut cur, actor_side, poke_idx, 3, 1, false, false, None, true, scratch,
            );
            return done_active(cur);
        }
        MoveSpecialKind::AquaRing => {
            let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            if !p.aqua_ring {
                p.aqua_ring = true;
            } else {
                p.last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::Ingrain => {
            let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            if !p.ingrain {
                p.ingrain = true;
                p.trapped = true;
            } else {
                p.last_move_failed = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::DestinyBond => {
            cur.state.sides[actor_side].pokemon[poke_idx].destiny_bond = true;
            return done_active(cur);
        }
        MoveSpecialKind::MagnetRise => {
            let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            if p.magnet_rise_turns > 0
                || p.ingrain
                || p.smacked_down
                || cur.state.field.gravity_turns > 0
            {
                p.last_move_failed = true;
            } else {
                p.magnet_rise_turns = 5;
            }
            return done_active(cur);
        }
        MoveSpecialKind::PowerTrick | MoveSpecialKind::PowerShift => {
            let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            p.power_trick = !p.power_trick;
            return done_active(cur);
        }
        MoveSpecialKind::Imprison => {
            let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            if p.imprison {
                p.last_move_failed = true;
            } else {
                p.imprison = true;
            }
            return done_active(cur);
        }
        MoveSpecialKind::HealHalf
        | MoveSpecialKind::Roost
        | MoveSpecialKind::HealWeather
        | MoveSpecialKind::Rest => {
            let split = split_branch_by_hp_predicate(cur, actor_side, poke_idx, scratch, |hp| {
                hp >= atk_sp.max_hp
            });
            let mut active = Vec::with_capacity(2);
            if let Some(mut full) = split.matched {
                full.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
                active.push(full);
            }
            let Some(mut cur) = split.unmatched else {
                return StatusMoveOutcome::Handled {
                    active,
                    paused: Vec::new(),
                };
            };
            if mv.special_kind == MoveSpecialKind::Rest {
                let leaf_guard = atk_ab_active
                    && atk_ab.has_flag(ability_flag::LEAF_GUARD)
                    && effective_field_weather(ctx, &cur.state) == WeatherId::Sun;
                let slp_imm = (atk_ab_active
                    && (atk_ab.status_immune == StatusId::Slp as u8
                        || atk_ab.status_immune == 255))
                    || side_has_active_ability_flag(
                        ctx,
                        &cur.state,
                        actor_side,
                        ability_flag::SWEET_VEIL,
                    );
                if !leaf_guard && !slp_imm {
                    let pm = &mut cur.state.sides[actor_side].pokemon[poke_idx];
                    pm.hp = atk_sp.max_hp;
                    pm.hp_dist = None;
                    pm.status = StatusId::Slp;
                    pm.status_turns = 3;
                    maybe_trigger_status_berry(ctx, &mut cur.state, actor_side, poke_idx, scratch);
                } else {
                    cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
                }
            } else {
                let heal_amt = match mv.special_kind {
                    MoveSpecialKind::HealWeather => {
                        let w = effective_field_weather(ctx, &cur.state);
                        let f = if mv.id_hash == id_hash::SHORE_UP {
                            if w == WeatherId::Sand {
                                2.0 / 3.0
                            } else {
                                0.5
                            }
                        } else if w == WeatherId::Sun {
                            2.0 / 3.0
                        } else if w != WeatherId::None {
                            0.25
                        } else {
                            0.5
                        };
                        js_round((atk_sp.max_hp as f64) * f).max(1) as u16
                    }
                    _ => js_round((atk_sp.max_hp as f64) / 2.0).max(1) as u16,
                };
                apply_heal_to_hp(
                    &mut cur.state.sides[actor_side].pokemon[poke_idx],
                    atk_sp.max_hp,
                    heal_amt,
                    scratch,
                );
                if mv.special_kind == MoveSpecialKind::Roost {
                    cur.transient[actor_side].slots[actor_slot].roosted = true;
                }
            }
            active.push(cur);
            return StatusMoveOutcome::Handled {
                active,
                paused: Vec::new(),
            };
        }
        MoveSpecialKind::Encore
        | MoveSpecialKind::Taunt
        | MoveSpecialKind::Disable
        | MoveSpecialKind::Torment => {
            return execute_disruption_move(
                ctx,
                cur,
                actor_side,
                actor_slot,
                poke_idx,
                mv,
                targets_pre,
            );
        }
        _ => {}
    }

    // Pure self-targeting standard Status move (Swords Dance, Calm Mind, Nasty Plot, etc.)
    if mv.category == MoveCategory::Status
        && mv.target == MoveTargetType::SelfTarget
        && mv.special_kind == MoveSpecialKind::Standard
    {
        if mv.has_self_boosts {
            for i in 0..7 {
                if mv.self_boosts[i] != 0 {
                    apply_stat_boost(
                        ctx,
                        &mut cur,
                        actor_side,
                        poke_idx,
                        i,
                        mv.self_boosts[i],
                        false,
                        false,
                        None,
                        true,
                        scratch,
                    );
                }
            }
        }
        return done_active(cur);
    }

    // Targeted Status moves
    if mv.category == MoveCategory::Status {
        return execute_targeted_status_move(
            ctx,
            cur,
            actor_side,
            actor_slot,
            poke_idx,
            mv,
            targets_pre,
            scratch,
        );
    }

    StatusMoveOutcome::NotHandled(cur)
}

fn apply_protect_success(
    b: &mut WorkingBranch,
    side: usize,
    slot: usize,
    poke_idx: usize,
    sk: MoveSpecialKind,
) {
    if sk == MoveSpecialKind::Endure {
        b.transient[side].slots[slot].enduring = true;
    } else {
        b.transient[side].slots[slot].protecting = true;
        b.transient[side].slots[slot].protect_kind = match sk {
            MoveSpecialKind::SpikyShield => 2,
            MoveSpecialKind::KingsShield => 3,
            MoveSpecialKind::BanefulBunker => 4,
            _ => 1,
        };
    }
    let pk = &mut b.state.sides[side].pokemon[poke_idx];
    pk.protect_streak = (pk.protect_streak + 1).min(6);
}

#[allow(clippy::too_many_arguments)]
fn execute_disruption_move(
    ctx: &StaticContext,
    mut cur: WorkingBranch,
    actor_side: usize,
    actor_slot: usize,
    poke_idx: usize,
    mv: &MoveSpec,
    targets_pre: &[ResolvedTarget],
) -> StatusMoveOutcome {
    let Some(t0) = targets_pre.first() else {
        cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
        return done_active(cur);
    };
    let atk_sp = &ctx.sides[actor_side].team[poke_idx];
    let atk_p = &cur.state.sides[actor_side].pokemon[poke_idx];
    let atk_ab = *active_ability_spec_ctx(ctx, atk_sp, atk_p);
    let atk_ab_active = atk_p.ability_active && !atk_p.gastro_acid;
    let mold_breaker = atk_ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER);

    let (mut t_side, mut t_slot, mut t_idx) = (t0.side, t0.slot, t0.poke_idx);
    if (mv.flags & move_flag::REFLECTABLE) != 0 && !mold_breaker && t_side != actor_side {
        let dp0 = &cur.state.sides[t_side].pokemon[t_idx];
        if dp0.ability_active
            && !dp0.gastro_acid
            && active_ability_spec_ctx(ctx, &ctx.sides[t_side].team[t_idx], dp0)
                .has_flag(ability_flag::MAGIC_BOUNCE)
        {
            t_side = actor_side;
            t_slot = actor_slot;
            t_idx = poke_idx;
        }
    }

    let def = &cur.state.sides[t_side].pokemon[t_idx];
    let def_sp = &ctx.sides[t_side].team[t_idx];
    let def_ab = active_ability_spec_ctx(ctx, def_sp, def);
    let def_prot = get_slot_trans(&cur.state, &cur.transient, t_side, t_idx).protecting;
    let prankster_blocked = atk_ab_active
        && atk_ab.has_flag(ability_flag::PRANKSTER)
        && t_side != actor_side
        && has_type(active_types(def_sp, def, false), TypeId::Dark);
    let aroma = !mold_breaker
        && side_has_active_ability_flag(ctx, &cur.state, t_side, ability_flag::AROMA_VEIL);

    if ((mv.flags & move_flag::PROTECTABLE) != 0 && def_prot && t_side != actor_side)
        || prankster_blocked
        || aroma
        || (def.ability_active
            && !def.gastro_acid
            && !mold_breaker
            && def_ab.has_flag(ability_flag::GOOD_AS_GOLD)
            && t_side != actor_side)
    {
        cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
        return done_active(cur);
    }

    let invalid = match mv.special_kind {
        MoveSpecialKind::Encore => {
            def.encore_move_idx >= 0
                || def.last_move_idx < 0
                || def_sp
                    .moves
                    .get(def.last_move_idx as usize)
                    .map(|m| {
                        (m.flags & move_flag::FAIL_ENCORE) != 0
                            || def.pp[def.last_move_idx as usize] == 0
                    })
                    .unwrap_or(true)
        }
        MoveSpecialKind::Taunt => {
            def.taunt_turns > 0
                || (def.ability_active
                    && !def.gastro_acid
                    && !mold_breaker
                    && def_ab.has_flag(ability_flag::OBLIVIOUS))
        }
        MoveSpecialKind::Disable => {
            def.disabled_move_idx >= 0
                || def.last_move_idx < 0
                || def.pp.get(def.last_move_idx as usize).copied().unwrap_or(0) == 0
        }
        MoveSpecialKind::Torment => def.tormented,
        _ => true,
    };
    if invalid {
        cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
        return done_active(cur);
    }

    let acc = if t_side == actor_side {
        1.0
    } else {
        accuracy_probability(
            ctx,
            &cur.state,
            &cur.transient,
            actor_side,
            poke_idx,
            t_side,
            t_idx,
            mv,
        )
    };
    let mut active = Vec::with_capacity(2);
    if acc < 1.0 {
        let mut miss = cur.clone();
        miss.scale_probability(1.0 - acc);
        miss.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
        active.push(miss);
        cur.scale_probability(acc);
    }
    if acc > 0.0 {
        let will_move = cur
            .remaining_actions
            .iter()
            .any(|ra| ra.side as usize == t_side && ra.slot as usize == t_slot);
        let dp = &mut cur.state.sides[t_side].pokemon[t_idx];
        match mv.special_kind {
            MoveSpecialKind::Encore => {
                dp.encore_move_idx = dp.last_move_idx;
                dp.encore_turns = if will_move { 3 } else { 4 };
            }
            MoveSpecialKind::Taunt => dp.taunt_turns = if will_move { 3 } else { 4 },
            MoveSpecialKind::Disable => {
                dp.disabled_move_idx = dp.last_move_idx;
                dp.disabled_turns = if will_move { 4 } else { 5 };
            }
            MoveSpecialKind::Torment => dp.tormented = true,
            _ => {}
        }
        active.push(cur);
    }
    StatusMoveOutcome::Handled {
        active,
        paused: Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_targeted_status_move(
    ctx: &StaticContext,
    mut cur: WorkingBranch,
    actor_side: usize,
    actor_slot: usize,
    poke_idx: usize,
    mv: &MoveSpec,
    targets_pre: &[ResolvedTarget],
    scratch: &mut TurnScratch,
) -> StatusMoveOutcome {
    let Some(t0) = targets_pre.first() else {
        cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
        return done_active(cur);
    };
    let atk_sp = &ctx.sides[actor_side].team[poke_idx];
    let atk_p = &cur.state.sides[actor_side].pokemon[poke_idx];
    let atk_ab = *active_ability_spec_ctx(ctx, atk_sp, atk_p);
    let atk_ab_active = atk_p.ability_active && !atk_p.gastro_acid;
    let mold_breaker = atk_ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER);
    let corrosion = atk_ab_active && atk_ab.has_flag(ability_flag::CORROSION);

    let (mut t_side, mut t_slot, mut t_idx) = (t0.side, t0.slot, t0.poke_idx);
    let mut bounced = false;
    if (mv.flags & move_flag::REFLECTABLE) != 0 && !mold_breaker && t_side != actor_side {
        let dp0 = &cur.state.sides[t_side].pokemon[t_idx];
        if dp0.ability_active
            && !dp0.gastro_acid
            && active_ability_spec_ctx(ctx, &ctx.sides[t_side].team[t_idx], dp0)
                .has_flag(ability_flag::MAGIC_BOUNCE)
        {
            t_side = actor_side;
            t_slot = actor_slot;
            t_idx = poke_idx;
            bounced = true;
        }
    }

    let def = &cur.state.sides[t_side].pokemon[t_idx];
    let def_sp = &ctx.sides[t_side].team[t_idx];
    let def_ab = *active_ability_spec_ctx(ctx, def_sp, def);
    let def_active = def.ability_active && !def.gastro_acid && !mold_breaker;
    let def_tr = get_slot_trans(&cur.state, &cur.transient, t_side, t_idx);
    let def_types = active_types(def_sp, def, def_tr.roosted);
    let bypass_sub = (mv.flags & move_flag::BYPASS_SUB) != 0
        || (atk_ab_active
            && (atk_ab.has_flag(ability_flag::INFILTRATOR)
                || (ctx.ruleset.stalwart_bypasses_sub && atk_ab.has_flag(ability_flag::STALWART))));
    let blocked_sub = !bounced
        && def.substitute_hp > 0
        && !bypass_sub
        && !matches!(
            mv.special_kind,
            MoveSpecialKind::PsychUp
                | MoveSpecialKind::PowerSwap
                | MoveSpecialKind::GuardSwap
                | MoveSpecialKind::SpeedSwap
        );
    let prankster_blocked = !bounced
        && atk_ab_active
        && atk_ab.has_flag(ability_flag::PRANKSTER)
        && t_side != actor_side
        && has_type(def_types, TypeId::Dark);
    let powder_blocked = (mv.flags & move_flag::POWDER) != 0
        && (has_type(def_types, TypeId::Grass)
            || (def_active && def_ab.has_flag(ability_flag::OVERCOAT))
            || (is_item_effect_active(&cur.state, def_sp, def)
                && active_item_spec(def_sp, def).archetype == ItemArchetype::SafetyGoggles));

    if (!bounced && (mv.flags & move_flag::PROTECTABLE) != 0 && def_tr.protecting)
        || blocked_sub
        || prankster_blocked
        || (!bounced
            && def_active
            && def_ab.has_flag(ability_flag::GOOD_AS_GOLD)
            && t_side != actor_side)
        || powder_blocked
        || (mv.status_inflict != StatusId::None
            && !can_apply_status_ext(
                ctx,
                &cur.state,
                t_side,
                t_idx,
                mv.status_inflict,
                t_side != actor_side,
                mold_breaker,
                corrosion,
                true,
            ))
        || (mv.move_type == TypeId::Electric
            && mv.status_inflict == StatusId::Par
            && type_effectiveness(ctx, TypeId::Electric, def_types, false, mv.special_kind).0)
        || (mv.special_kind == MoveSpecialKind::LeechSeed
            && (has_type(def_types, TypeId::Grass) || def.leech_seed_slot >= 0))
        || (mv.special_kind == MoveSpecialKind::Yawn
            && (def.yawn_turns > 0
                || !can_apply_status_ext(
                    ctx,
                    &cur.state,
                    t_side,
                    t_idx,
                    StatusId::Slp,
                    t_side != actor_side,
                    mold_breaker,
                    false,
                    true,
                )))
    {
        cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
        return done_active(cur);
    }

    let acc = if bounced {
        1.0
    } else {
        accuracy_probability(
            ctx,
            &cur.state,
            &cur.transient,
            actor_side,
            poke_idx,
            t_side,
            t_idx,
            mv,
        )
    };
    let mut active = Vec::with_capacity(2);
    let mut paused = Vec::new();
    if acc < 1.0 {
        let mut miss = cur.clone();
        miss.scale_probability(1.0 - acc);
        miss.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
        active.push(miss);
        cur.scale_probability(acc);
    }
    if acc <= 0.0 {
        return StatusMoveOutcome::Handled { active, paused };
    }

    match mv.special_kind {
        MoveSpecialKind::GastroAcid => {
            cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed =
                !super::effects::suppress_ability(ctx, &mut cur.state, t_side, t_idx);
            active.push(cur);
        }
        MoveSpecialKind::Defog => {
            cur.state.sides[t_side].reflect_turns = 0;
            cur.state.sides[t_side].light_screen_turns = 0;
            cur.state.sides[t_side].aurora_veil_turns = 0;
            cur.state.sides[t_side].safeguard_turns = 0;
            for s in 0..2 {
                cur.state.sides[s].stealth_rock = false;
                cur.state.sides[s].spikes = 0;
                cur.state.sides[s].toxic_spikes = 0;
                cur.state.sides[s].sticky_web = false;
            }
            apply_stat_boost(
                ctx,
                &mut cur,
                t_side,
                t_idx,
                6,
                -1,
                !bounced,
                mold_breaker,
                Some((actor_side, poke_idx)),
                true,
                scratch,
            );
            active.push(cur);
        }
        MoveSpecialKind::ForceSwitch => {
            let dp = &cur.state.sides[t_side].pokemon[t_idx];
            let blocked = dp.ingrain
                || (dp.ability_active
                    && !dp.gastro_acid
                    && !mold_breaker
                    && (def_ab.has_flag(ability_flag::SUCTION_CUPS)
                        || def_ab.has_flag(ability_flag::GUARD_DOG)));
            let bench = if blocked {
                Default::default()
            } else {
                legal_bench_switches(&cur.state.sides[t_side])
            };
            if !bench.is_empty() {
                let p_sw = 1.0 / (bench.len() as f64);
                for &bi in &bench {
                    let mut child = cur.clone();
                    child.scale_probability(p_sw);
                    child
                        .remaining_actions
                        .retain(|ra| !(ra.side as usize == t_side && ra.slot as usize == t_slot));
                    active.extend(perform_switch_in(
                        ctx,
                        vec![child],
                        t_side,
                        t_slot,
                        bi as usize,
                        None,
                        scratch,
                    ));
                }
            } else {
                active.push(cur);
            }
        }
        MoveSpecialKind::PartingShot => {
            let s1 = apply_stat_boost(
                ctx,
                &mut cur,
                t_side,
                t_idx,
                0,
                -1,
                !bounced,
                mold_breaker,
                Some((actor_side, poke_idx)),
                true,
                scratch,
            );
            let s2 = apply_stat_boost(
                ctx,
                &mut cur,
                t_side,
                t_idx,
                2,
                -1,
                !bounced,
                mold_breaker,
                Some((actor_side, poke_idx)),
                true,
                scratch,
            );
            let mirrored = cur.state.sides[t_side].pokemon[t_idx].ability_active
                && !cur.state.sides[t_side].pokemon[t_idx].gastro_acid
                && !mold_breaker
                && def_ab.has_flag(ability_flag::MIRROR_ARMOR);
            if (s1 || s2 || mirrored)
                && !bounced
                && !cur.state.sides[actor_side].pokemon[poke_idx].fainted
                && !legal_bench_switches(&cur.state.sides[actor_side]).is_empty()
            {
                cur.state.phase = BattlePhase::Switch {
                    pending_slots: vec![PendingSwitchSlot {
                        side: actor_side as u8,
                        slot: actor_slot as u8,
                        revive: false,
                        baton_pass: false,
                        shed_tail_hp: 0,
                    }],
                    remaining_actions: cur.remaining_actions.iter().copied().collect(),
                    needs_end_of_turn: true,
                };
                paused.push(cur);
            } else {
                active.push(cur);
            }
        }
        MoveSpecialKind::LeechSeed => {
            cur.state.sides[t_side].pokemon[t_idx].leech_seed_slot = actor_slot as i8;
            active.push(cur);
        }
        MoveSpecialKind::Yawn => {
            cur.state.sides[t_side].pokemon[t_idx].yawn_turns = 2;
            active.push(cur);
        }
        MoveSpecialKind::HealPulse => {
            let mult = if atk_ab_active && atk_ab.has_flag(ability_flag::MEGA_LAUNCHER) {
                0.75
            } else {
                0.5
            };
            let amt = js_round((def_sp.max_hp as f64) * mult).max(1) as u16;
            apply_heal_to_hp(
                &mut cur.state.sides[t_side].pokemon[t_idx],
                def_sp.max_hp,
                amt,
                scratch,
            );
            active.push(cur);
        }
        MoveSpecialKind::StrengthSap => {
            let t_atk = apply_boost_to_stat(
                active_stats(def_sp, &cur.state.sides[t_side].pokemon[t_idx]).atk,
                cur.state.sides[t_side].pokemon[t_idx].boosts[0],
            );
            let lowered = apply_stat_boost(
                ctx,
                &mut cur,
                t_side,
                t_idx,
                0,
                -1,
                !bounced,
                mold_breaker,
                Some((actor_side, poke_idx)),
                true,
                scratch,
            );
            if lowered && t_atk > 0 {
                let looze = cur.state.sides[t_side].pokemon[t_idx].ability_active
                    && !cur.state.sides[t_side].pokemon[t_idx].gastro_acid
                    && !mold_breaker
                    && def_ab.has_flag(ability_flag::LIQUID_OOZE);
                if looze {
                    active.extend(apply_fixed_damage_with_thresholds(
                        ctx,
                        cur,
                        actor_side,
                        poke_idx,
                        t_atk as u16,
                        true,
                        true,
                        scratch,
                    ));
                } else {
                    apply_heal_to_hp(
                        &mut cur.state.sides[actor_side].pokemon[poke_idx],
                        atk_sp.max_hp,
                        t_atk as u16,
                        scratch,
                    );
                    active.push(cur);
                }
            } else {
                active.push(cur);
            }
        }
        MoveSpecialKind::PainSplit => {
            let users = expand_slot_hp(vec![cur], actor_side, poke_idx);
            for mut branch in expand_slot_hp(users, t_side, t_idx) {
                let sum = branch.state.sides[actor_side].pokemon[poke_idx].hp as u32
                    + branch.state.sides[t_side].pokemon[t_idx].hp as u32;
                let avg = (sum / 2).max(1) as u16;
                branch.state.sides[actor_side].pokemon[poke_idx].hp = avg.min(atk_sp.max_hp);
                branch.state.sides[t_side].pokemon[t_idx].hp = avg.min(def_sp.max_hp);
                active.push(branch);
            }
        }
        MoveSpecialKind::Soak => {
            cur.state.sides[t_side].pokemon[t_idx].types_override = [TypeId::Water, TypeId::None];
            active.push(cur);
        }
        MoveSpecialKind::MagicPowder => {
            cur.state.sides[t_side].pokemon[t_idx].types_override = [TypeId::Psychic, TypeId::None];
            active.push(cur);
        }
        MoveSpecialKind::TopsyTurvy => {
            for b in &mut cur.state.sides[t_side].pokemon[t_idx].boosts {
                *b = -*b;
            }
            active.push(cur);
        }
        MoveSpecialKind::PsychUp => {
            let b = cur.state.sides[t_side].pokemon[t_idx].boosts;
            cur.state.sides[actor_side].pokemon[poke_idx].boosts = b;
            active.push(cur);
        }
        MoveSpecialKind::PowerSwap => {
            let (a0, a2) = (
                cur.state.sides[actor_side].pokemon[poke_idx].boosts[0],
                cur.state.sides[actor_side].pokemon[poke_idx].boosts[2],
            );
            let (d0, d2) = (
                cur.state.sides[t_side].pokemon[t_idx].boosts[0],
                cur.state.sides[t_side].pokemon[t_idx].boosts[2],
            );
            cur.state.sides[actor_side].pokemon[poke_idx].boosts[0] = d0;
            cur.state.sides[actor_side].pokemon[poke_idx].boosts[2] = d2;
            cur.state.sides[t_side].pokemon[t_idx].boosts[0] = a0;
            cur.state.sides[t_side].pokemon[t_idx].boosts[2] = a2;
            active.push(cur);
        }
        MoveSpecialKind::GuardSwap => {
            let (a1, a3) = (
                cur.state.sides[actor_side].pokemon[poke_idx].boosts[1],
                cur.state.sides[actor_side].pokemon[poke_idx].boosts[3],
            );
            let (d1, d3) = (
                cur.state.sides[t_side].pokemon[t_idx].boosts[1],
                cur.state.sides[t_side].pokemon[t_idx].boosts[3],
            );
            cur.state.sides[actor_side].pokemon[poke_idx].boosts[1] = d1;
            cur.state.sides[actor_side].pokemon[poke_idx].boosts[3] = d3;
            cur.state.sides[t_side].pokemon[t_idx].boosts[1] = a1;
            cur.state.sides[t_side].pokemon[t_idx].boosts[3] = a3;
            active.push(cur);
        }
        MoveSpecialKind::SpeedSwap => {
            let s_a = active_stats(atk_sp, &cur.state.sides[actor_side].pokemon[poke_idx]).spe;
            let s_d = active_stats(def_sp, &cur.state.sides[t_side].pokemon[t_idx]).spe;
            let ap = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            ap.stat_override_mask |= 1 << 4;
            ap.stat_override[4] = s_d;
            let dp = &mut cur.state.sides[t_side].pokemon[t_idx];
            dp.stat_override_mask |= 1 << 4;
            dp.stat_override[4] = s_a;
            active.push(cur);
        }
        MoveSpecialKind::PowerSplit => {
            let s_a = active_stats(atk_sp, &cur.state.sides[actor_side].pokemon[poke_idx]);
            let s_d = active_stats(def_sp, &cur.state.sides[t_side].pokemon[t_idx]);
            let (avg_atk, avg_spa) = ((s_a.atk + s_d.atk) / 2, (s_a.spa + s_d.spa) / 2);
            let ap = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            ap.stat_override_mask |= (1 << 0) | (1 << 2);
            ap.stat_override[0] = avg_atk;
            ap.stat_override[2] = avg_spa;
            let dp = &mut cur.state.sides[t_side].pokemon[t_idx];
            dp.stat_override_mask |= (1 << 0) | (1 << 2);
            dp.stat_override[0] = avg_atk;
            dp.stat_override[2] = avg_spa;
            active.push(cur);
        }
        MoveSpecialKind::GuardSplit => {
            let s_a = active_stats(atk_sp, &cur.state.sides[actor_side].pokemon[poke_idx]);
            let s_d = active_stats(def_sp, &cur.state.sides[t_side].pokemon[t_idx]);
            let (avg_def, avg_spd) = ((s_a.def + s_d.def) / 2, (s_a.spd + s_d.spd) / 2);
            let ap = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            ap.stat_override_mask |= (1 << 1) | (1 << 3);
            ap.stat_override[1] = avg_def;
            ap.stat_override[3] = avg_spd;
            let dp = &mut cur.state.sides[t_side].pokemon[t_idx];
            dp.stat_override_mask |= (1 << 1) | (1 << 3);
            dp.stat_override[1] = avg_def;
            dp.stat_override[3] = avg_spd;
            active.push(cur);
        }
        MoveSpecialKind::Spite => {
            let dp = &mut cur.state.sides[t_side].pokemon[t_idx];
            if dp.last_move_idx >= 0 {
                let mi = dp.last_move_idx as usize;
                if mi < 4 && dp.pp[mi] > 0 {
                    dp.pp[mi] = dp.pp[mi].saturating_sub(4);
                }
            }
            active.push(cur);
        }
        MoveSpecialKind::TrapTarget => {
            if has_type(def_types, TypeId::Ghost) || cur.state.sides[t_side].pokemon[t_idx].trapped
            {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            } else {
                cur.state.sides[t_side].pokemon[t_idx].trapped = true;
            }
            active.push(cur);
        }
        MoveSpecialKind::LockOn => {
            let ap = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            ap.lock_on_turns = 2;
            ap.lock_on_side = t_side as i8;
            ap.lock_on_slot = t_slot as i8;
            active.push(cur);
        }
        _ => {
            if mv.has_target_boosts {
                for i in 0..7 {
                    if mv.target_boosts[i] != 0 {
                        apply_stat_boost(
                            ctx,
                            &mut cur,
                            t_side,
                            t_idx,
                            i,
                            mv.target_boosts[i],
                            actor_side != t_side,
                            mold_breaker,
                            Some((actor_side, poke_idx)),
                            true,
                            scratch,
                        );
                    }
                }
            }
            if mv.status_inflict != StatusId::None {
                active.extend(inflict_status_ext(
                    ctx,
                    cur,
                    t_side,
                    t_idx,
                    mv.status_inflict,
                    mold_breaker,
                    Some((actor_side, poke_idx)),
                    true,
                    corrosion,
                    scratch,
                ));
            } else if mv.volatile_status == 1 {
                active.extend(inflict_confusion_ext(
                    ctx,
                    cur,
                    t_side,
                    t_idx,
                    actor_side != t_side,
                    mold_breaker,
                    scratch,
                ));
            } else {
                active.push(cur);
            }
        }
    }
    StatusMoveOutcome::Handled { active, paused }
}
