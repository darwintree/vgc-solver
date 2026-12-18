//! Move action execution pipeline: pre-move checks, PP deduction, target resolution,
//! accuracy rolls, two-turn charge moves, multi-hit loops, and post-move effects.

use smallvec::SmallVec;

use crate::context::{
    ability_flag, fnv1a_id, id_hash, move_flag, ItemArchetype, MoveCategory, MoveSpec,
    MoveSpecialKind, MoveTargetType, StaticContext, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::engine::actions::{check_ended, legal_bench_switches};
use crate::engine::branch::{apply_heal_to_hp, hp_min, merge_active_branches, WorkingBranch};
use crate::engine::damage::{
    active_ability_spec_ctx, active_item_spec, active_stats, active_types, apply_boost_to_stat,
    clamp_i64, effective_field_weather, effective_speed, get_slot_trans, has_type, is_grounded,
    is_item_effect_active, js_round, poke_round, resolve_move_type, slot_of_poke,
    type_effectiveness,
};
use crate::engine::effects::{apply_fixed_damage_with_thresholds, apply_stat_boost, consume_item};
use crate::engine::hit::{execute_single_hit_on_target, HitExecutionOpts};
use crate::engine::invariance::{
    ActionObservation, ACTION_OBS_CATEGORY, ACTION_OBS_EXACT, ACTION_OBS_EXECUTED,
    ACTION_OBS_OPP_TARGET_MATTERED, ACTION_OBS_SLEEP_ONLY,
};
use crate::engine::residual::{inflict_confusion_ext, inflict_status_ext};
use crate::engine::speed::get_move_for_action;
use crate::engine::status_moves::{try_execute_status_move, StatusMoveOutcome};
use crate::engine::switch::perform_switch_in;
use crate::state::{
    BattlePhase, PendingQueuedAction, PendingSwitchSlot, PersistentState, SideTurnTransient,
    TurnScratch,
};

const MULTIHIT_2_5: [(u8, f64); 4] = [(2, 0.35), (3, 0.35), (4, 0.15), (5, 0.15)];

#[derive(Debug, Clone, Copy)]
pub struct ResolvedTarget {
    pub side: usize,
    pub slot: usize,
    pub poke_idx: usize,
}

pub struct MoveExecResult {
    pub active: Vec<WorkingBranch>,
    pub paused: Vec<WorkingBranch>,
    pub ended: Vec<WorkingBranch>,
}

/// Resolves targets for a move action in singles or doubles, including redirection & retargeting.
#[allow(clippy::too_many_arguments)]
pub fn resolve_targets(
    ctx: &StaticContext,
    state: &PersistentState,
    transient: &[SideTurnTransient; 2],
    atk_side: usize,
    atk_slot: usize,
    target_side_hint: Option<u8>,
    target_slot_hint: Option<u8>,
    mv: &MoveSpec,
    obs: &mut ActionObservation,
) -> SmallVec<[ResolvedTarget; 3]> {
    let opp_side = 1 - atk_side;
    let mut targets: SmallVec<[ResolvedTarget; 3]> = SmallVec::new();
    let active_count = (ctx.active_count as usize).min(2);

    let is_alive = |s: usize, sl: usize| -> bool {
        if sl >= (state.sides[s].active_len as usize).min(2) {
            return false;
        }
        let idx = state.sides[s].active[sl];
        idx >= 0 && !state.sides[s].pokemon[idx as usize].fainted
    };
    let is_targetable = |s: usize, sl: usize| -> bool {
        if !is_alive(s, sl) {
            return false;
        }
        let idx = state.sides[s].active[sl] as usize;
        if ctx.ruleset.commander_redirects_attacks && state.sides[s].pokemon[idx].commanding {
            return false;
        }
        true
    };

    if matches!(
        mv.target,
        MoveTargetType::SelfTarget | MoveTargetType::AllySide
    ) {
        if is_alive(atk_side, atk_slot) {
            let idx = state.sides[atk_side].active[atk_slot] as usize;
            targets.push(ResolvedTarget {
                side: atk_side,
                slot: atk_slot,
                poke_idx: idx,
            });
        }
        return targets;
    }
    if mv.target == MoveTargetType::FoeSide {
        return targets;
    }

    if matches!(
        mv.target,
        MoveTargetType::AllAdjacentFoes | MoveTargetType::AllAdjacent
    ) {
        for sl in 0..active_count {
            if is_targetable(opp_side, sl) {
                let idx = state.sides[opp_side].active[sl] as usize;
                targets.push(ResolvedTarget {
                    side: opp_side,
                    slot: sl,
                    poke_idx: idx,
                });
            }
        }
        if mv.target == MoveTargetType::AllAdjacent && active_count == 2 {
            let ally_slot = 1 - atk_slot;
            if is_targetable(atk_side, ally_slot) {
                let idx = state.sides[atk_side].active[ally_slot] as usize;
                targets.push(ResolvedTarget {
                    side: atk_side,
                    slot: ally_slot,
                    poke_idx: idx,
                });
            }
        }
        if targets.len() > 1 {
            targets.sort_by(|a, b| {
                effective_speed(ctx, state, b.side, b.poke_idx)
                    .cmp(&effective_speed(ctx, state, a.side, a.poke_idx))
            });
        }
        return targets;
    }

    let pref_side = if mv.id_hash == id_hash::STRUGGLE {
        opp_side
    } else {
        target_side_hint.map(|s| s as usize).unwrap_or(opp_side)
    };
    let pref_slot = target_slot_hint.map(|s| s as usize).unwrap_or(0);
    let atk_idx_i = state.sides[atk_side].active[atk_slot];
    let (atk_ab_active, ignore_redirect, atk_powder_immune) = if atk_idx_i >= 0 {
        let ui = atk_idx_i as usize;
        let sp = &ctx.sides[atk_side].team[ui];
        let p = &state.sides[atk_side].pokemon[ui];
        let ab = active_ability_spec_ctx(ctx, sp, p);
        let aa = p.ability_active && !p.gastro_acid;
        let tr = get_slot_trans(state, transient, atk_side, ui);
        let powder_imm = has_type(active_types(sp, p, tr.roosted), TypeId::Grass)
            || (aa && ab.has_flag(ability_flag::OVERCOAT))
            || (is_item_effect_active(state, sp, p)
                && active_item_spec(sp, p).archetype == ItemArchetype::SafetyGoggles);
        (aa, aa && ab.has_flag(ability_flag::STALWART), powder_imm)
    } else {
        (false, false, false)
    };
    let _ = atk_ab_active;

    // Singles/Doubles redirection (Follow Me / Rage Powder)
    if active_count == 2 && pref_side == opp_side && !ignore_redirect {
        for sl in 0..active_count {
            if !is_targetable(opp_side, sl) {
                continue;
            }
            let o_idx = state.sides[opp_side].active[sl] as usize;
            let rk = transient[opp_side].slots[sl].redirect_kind;
            if rk == 1 || (rk == 2 && !atk_powder_immune) {
                targets.push(ResolvedTarget {
                    side: opp_side,
                    slot: sl,
                    poke_idx: o_idx,
                });
                return targets;
            }
        }
        // Lightning Rod / Storm Drain single-target foe redirection
        if atk_idx_i >= 0 {
            let (eff_type, _) =
                resolve_move_type(ctx, state, transient, atk_side, atk_idx_i as usize, mv);
            for sl in 0..active_count {
                if !is_targetable(opp_side, sl) {
                    continue;
                }
                let o_idx = state.sides[opp_side].active[sl] as usize;
                let op = &state.sides[opp_side].pokemon[o_idx];
                let o_sp = &ctx.sides[opp_side].team[o_idx];
                let o_ab = active_ability_spec_ctx(ctx, o_sp, op);
                if op.ability_active
                    && !op.gastro_acid
                    && o_ab.immune_type == eff_type
                    && o_ab.immune_type != TypeId::None
                    && (o_ab.id_hash == fnv1a_id(b"lightningrod")
                        || o_ab.id_hash == fnv1a_id(b"stormdrain"))
                {
                    targets.push(ResolvedTarget {
                        side: opp_side,
                        slot: sl,
                        poke_idx: o_idx,
                    });
                    return targets;
                }
            }
        }
    }

    // Struggle has no chosen slot. After redirection, these are alternatives.
    if mv.id_hash == id_hash::STRUGGLE {
        for slot in 0..active_count {
            if is_targetable(opp_side, slot) {
                targets.push(ResolvedTarget {
                    side: opp_side,
                    slot,
                    poke_idx: state.sides[opp_side].active[slot] as usize,
                });
            }
        }
        return targets;
    }

    if ctx.active_count == 2
        && pref_side == opp_side
        && is_targetable(opp_side, 0)
        && is_targetable(opp_side, 1)
    {
        let i0 = state.sides[opp_side].active[0] as usize;
        let i1 = state.sides[opp_side].active[1] as usize;
        let p0 = &state.sides[opp_side].pokemon[i0];
        let p1 = &state.sides[opp_side].pokemon[i1];
        let ab0 = active_ability_spec_ctx(ctx, &ctx.sides[opp_side].team[i0], p0);
        let ab1 = active_ability_spec_ctx(ctx, &ctx.sides[opp_side].team[i1], p1);
        let atk_bypass_protect = if atk_idx_i >= 0 {
            let ui = atk_idx_i as usize;
            let ap = &state.sides[atk_side].pokemon[ui];
            ap.ability_active
                && !ap.gastro_acid
                && active_ability_spec_ctx(ctx, &ctx.sides[atk_side].team[ui], ap)
                    .has_flag(ability_flag::PROTECT_BYPASS_CONTACT)
        } else {
            false
        };
        let both_plain_protect_no_pressure = mv.category != MoveCategory::Status
            && (mv.flags & move_flag::PROTECTABLE) != 0
            && (mv.flags & move_flag::SUCKER_PUNCH) == 0
            && mv.special_kind != MoveSpecialKind::UpperHand
            && mv.special_kind != MoveSpecialKind::Feint
            && mv.id_hash != id_hash::PHANTOM_FORCE
            && mv.special_kind != MoveSpecialKind::ShellSideArm
            && mv.special_kind != MoveSpecialKind::Poltergeist
            && mv.special_kind != MoveSpecialKind::FutureSight
            && !atk_bypass_protect
            && transient[opp_side].slots[0].protecting
            && transient[opp_side].slots[0].protect_kind == 1
            && p0.invulnerable == 0
            && transient[opp_side].slots[1].protecting
            && transient[opp_side].slots[1].protect_kind == 1
            && p1.invulnerable == 0
            && !(p0.ability_active && !p0.gastro_acid && ab0.has_flag(ability_flag::PRESSURE))
            && !(p1.ability_active && !p1.gastro_acid && ab1.has_flag(ability_flag::PRESSURE));
        if !both_plain_protect_no_pressure {
            obs.flags[atk_side * 2 + atk_slot] |= ACTION_OBS_OPP_TARGET_MATTERED;
        }
    }

    if is_targetable(pref_side, pref_slot) {
        let idx = state.sides[pref_side].active[pref_slot] as usize;
        targets.push(ResolvedTarget {
            side: pref_side,
            slot: pref_slot,
            poke_idx: idx,
        });
        return targets;
    }

    if pref_side == atk_side
        && mv.target == MoveTargetType::AdjacentAllyOrSelf
        && is_alive(atk_side, atk_slot)
    {
        let idx = state.sides[atk_side].active[atk_slot] as usize;
        targets.push(ResolvedTarget {
            side: atk_side,
            slot: atk_slot,
            poke_idx: idx,
        });
        return targets;
    }

    if pref_side == opp_side {
        for sl in 0..active_count {
            if sl != pref_slot && is_targetable(opp_side, sl) {
                let idx = state.sides[opp_side].active[sl] as usize;
                targets.push(ResolvedTarget {
                    side: opp_side,
                    slot: sl,
                    poke_idx: idx,
                });
                return targets;
            }
        }
    }
    targets
}

/// Exact move accuracy probability matching `accuracyProbability` in `src/engine/turn.ts`.
#[allow(clippy::too_many_arguments)]
pub fn accuracy_probability(
    ctx: &StaticContext,
    state: &PersistentState,
    transient: &[SideTurnTransient; 2],
    atk_side: usize,
    atk_idx: usize,
    def_side: usize,
    def_idx: usize,
    mv: &MoveSpec,
) -> f64 {
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let def_sp = &ctx.sides[def_side].team[def_idx];
    let atk = &state.sides[atk_side].pokemon[atk_idx];
    let def = &state.sides[def_side].pokemon[def_idx];
    let atk_ab = active_ability_spec_ctx(ctx, atk_sp, atk);
    let def_ab = active_ability_spec_ctx(ctx, def_sp, def);
    let atk_ab_active = atk.ability_active && !atk.gastro_acid;
    let def_ab_active = def.ability_active && !def.gastro_acid;
    let mold_breaker = atk_ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER);

    if (atk_ab_active && atk_ab.has_flag(ability_flag::NO_GUARD))
        || (def_ab_active && def_ab.has_flag(ability_flag::NO_GUARD))
        || def.glaive_rush
    {
        return 1.0;
    }
    if let Some(def_slot) = slot_of_poke(state, def_side, def_idx) {
        if atk.lock_on_turns > 0
            && atk.lock_on_side == def_side as i8
            && atk.lock_on_slot == def_slot as i8
        {
            return 1.0;
        }
    }
    if mv.accuracy == 0 {
        return 1.0;
    }
    let atk_tr = get_slot_trans(state, transient, atk_side, atk_idx);
    if mv.id_hash == id_hash::TOXIC
        && has_type(active_types(atk_sp, atk, atk_tr.roosted), TypeId::Poison)
    {
        return 1.0;
    }

    let weather = effective_field_weather(ctx, state);
    let eff_weather = if atk_ab_active && atk_ab.has_flag(ability_flag::MEGA_SOL) {
        WeatherId::Sun
    } else {
        weather
    };

    let mut acc = mv.accuracy as i64;
    if mv.special_kind == MoveSpecialKind::WeatherAccRain {
        if eff_weather == WeatherId::Rain {
            return 1.0;
        }
        if eff_weather == WeatherId::Sun {
            acc = 50;
        }
    } else if mv.special_kind == MoveSpecialKind::WeatherAccSnow && eff_weather == WeatherId::Snow {
        return 1.0;
    }

    if state.field.gravity_turns > 0 {
        acc = poke_round(ctx.trunc_bits, acc, 5.0, 3.0);
    }
    if atk_ab_active {
        if atk_ab.has_flag(ability_flag::COMPOUND_EYES) {
            acc = poke_round(ctx.trunc_bits, acc, 5325.0, 4096.0);
        }
        if atk_ab.has_flag(ability_flag::HUSTLE) && mv.category == MoveCategory::Physical {
            acc = poke_round(ctx.trunc_bits, acc, 3277.0, 4096.0);
        }
    }
    if def_ab_active && !mold_breaker {
        if def_ab.evasion_weather != WeatherId::None && weather == def_ab.evasion_weather {
            acc = poke_round(ctx.trunc_bits, acc, 3277.0, 4096.0);
        }
        if def_ab.has_flag(ability_flag::TANGLED_FEET) && def.confusion_turns > 0 {
            acc = poke_round(ctx.trunc_bits, acc, 0.5, 1.0);
        }
    }
    if is_item_effect_active(state, atk_sp, atk)
        && active_item_spec(atk_sp, atk).archetype == ItemArchetype::WideLens
    {
        acc = poke_round(ctx.trunc_bits, acc, 4505.0, 4096.0);
    }
    if is_item_effect_active(state, def_sp, def)
        && active_item_spec(def_sp, def).archetype == ItemArchetype::BrightPowder
    {
        acc = poke_round(ctx.trunc_bits, acc, 3686.0, 4096.0);
    }

    let mut stage = atk.boosts[5] as i64;
    if def.boosts[6] != 0 && !mv.ignores_defense_and_evasion_stages() {
        stage -= def.boosts[6] as i64;
    }
    let stage = clamp_i64(stage, -6, 6);
    if stage > 0 {
        acc = ((acc as f64) * ((stage + 3) as f64) / 3.0).floor() as i64;
    } else if stage < 0 {
        acc = ((acc as f64) * 3.0 / ((3 - stage) as f64)).floor() as i64;
    }

    if acc >= 100 {
        1.0
    } else if acc <= 0 {
        0.0
    } else {
        (acc as f64) / 100.0
    }
}

/// Executes one queued move action on `ab`, returning `(active, paused, ended)` branches.
pub fn execute_move_action(
    ctx: &StaticContext,
    mut ab: WorkingBranch,
    qa: PendingQueuedAction,
    scratch: &mut TurnScratch,
) -> MoveExecResult {
    let mut paused: Vec<WorkingBranch> = Vec::new();
    let mut ended: Vec<WorkingBranch> = Vec::new();
    let actor_side = qa.side as usize;
    let opp_side = 1 - actor_side;
    let actor_slot = qa.slot as usize;
    let poke_idx_i = ab.state.sides[actor_side].active[actor_slot];
    if poke_idx_i < 0 || ab.state.sides[actor_side].pokemon[poke_idx_i as usize].fainted {
        return MoveExecResult {
            active: vec![ab],
            paused,
            ended,
        };
    }
    let poke_idx = poke_idx_i as usize;
    let atk_sp = &ctx.sides[actor_side].team[poke_idx];
    let atk_ab =
        *active_ability_spec_ctx(ctx, atk_sp, &ab.state.sides[actor_side].pokemon[poke_idx]);

    // Clear start-of-action volatiles
    ab.state.sides[actor_side].pokemon[poke_idx].glaive_rush = false;
    ab.state.sides[actor_side].pokemon[poke_idx].destiny_bond = false;
    ab.transient[actor_side].slots[actor_slot].beak_blast_heating = false;

    // BeforeMove priority: recharge (11), sleep/freeze (10), flinch (8).
    let flinched = std::mem::take(&mut ab.transient[actor_side].slots[actor_slot].flinched);
    if ab.state.sides[actor_side].pokemon[poke_idx].must_recharge {
        ab.state.sides[actor_side].pokemon[poke_idx].must_recharge = false;
        ab.transient[actor_side].slots[actor_slot].moved_this_turn = true;
        ab.state.sides[actor_side].pokemon[poke_idx].protect_streak = 0;
        return MoveExecResult {
            active: vec![ab],
            paused,
            ended,
        };
    }

    let mut move_index = {
        let p = &ab.state.sides[actor_side].pokemon[poke_idx];
        if p.charging_move_idx >= 0 {
            p.charging_move_idx
        } else if p.locked_move_idx >= 0 {
            p.locked_move_idx
        } else if p.encore_move_idx >= 0 {
            p.encore_move_idx
        } else {
            qa.move_index
        }
    };
    {
        let p = &ab.state.sides[actor_side].pokemon[poke_idx];
        if move_index >= 0
            && p.charging_move_idx < 0
            && p.locked_move_idx < 0
            && p.pp.get(move_index as usize).copied().unwrap_or(0) == 0
        {
            move_index = -1;
        }
    }
    let mv = get_move_for_action(ctx, actor_side, poke_idx, move_index);

    // A pending flinch prevents lower-priority checks, including paralysis.
    let mut pre_branches: Vec<(WorkingBranch, bool)> = Vec::with_capacity(4);
    match ab.state.sides[actor_side].pokemon[poke_idx].status {
        StatusId::Slp => {
            let p = &mut ab.state.sides[actor_side].pokemon[poke_idx];
            let tick = if p.ability_active
                && !p.gastro_acid
                && atk_ab.has_flag(ability_flag::EARLY_BIRD)
            {
                2
            } else {
                1
            };
            p.status_turns = p.status_turns.saturating_sub(tick);
            if p.status_turns == 0 {
                p.status = StatusId::None;
                pre_branches.push((ab, false));
            } else if matches!(
                mv.special_kind,
                MoveSpecialKind::Snore | MoveSpecialKind::SleepTalk
            ) {
                pre_branches.push((ab, false));
            } else {
                scratch.obs.flags[actor_side * 2 + actor_slot] |= ACTION_OBS_SLEEP_ONLY;
                pre_branches.push((ab, true));
            }
        }
        StatusId::Frz => {
            let max_turns = ctx.ruleset.freeze_max_turns;
            let forced_thaw = if max_turns > 0 {
                let p = &mut ab.state.sides[actor_side].pokemon[poke_idx];
                p.status_turns = p.status_turns.saturating_sub(1);
                p.status_turns == 0
            } else {
                false
            };
            if forced_thaw {
                let p = &mut ab.state.sides[actor_side].pokemon[poke_idx];
                p.status = StatusId::None;
                pre_branches.push((ab, false));
            } else {
                let p_thaw = ctx.ruleset.freeze_thaw_chance;
                let mut thawed = ab.clone();
                thawed.scale_probability(p_thaw);
                thawed.state.sides[actor_side].pokemon[poke_idx].status = StatusId::None;
                thawed.state.sides[actor_side].pokemon[poke_idx].status_turns = 0;
                ab.scale_probability(1.0 - p_thaw);
                pre_branches.push((thawed, false));
                pre_branches.push((ab, true));
            }
        }
        StatusId::Par if !flinched => {
            let p_para = ctx.ruleset.paralysis_chance;
            let mut full_para = ab.clone();
            full_para.scale_probability(p_para);
            ab.scale_probability(1.0 - p_para);
            pre_branches.push((ab, false));
            pre_branches.push((full_para, true));
        }
        _ => pre_branches.push((ab, false)),
    }

    let mut after_conf: Vec<(WorkingBranch, bool)> = Vec::with_capacity(pre_branches.len() * 2);
    for (mut b, immob) in pre_branches {
        if immob || flinched {
            // Only branches that reached the Flinch event can trigger Steadfast.
            let p = &b.state.sides[actor_side].pokemon[poke_idx];
            if !immob
                && p.ability_active
                && !p.gastro_acid
                && atk_ab.has_flag(ability_flag::STEADFAST)
            {
                apply_stat_boost(
                    ctx, &mut b, actor_side, poke_idx, 4, 1, false, false, None, true, scratch,
                );
            }
            after_conf.push((b, true));
            continue;
        }
        // Confusion check (decrement turns; if still > 0, 33% 40-BP typeless physical self-hit)
        let ct = b.state.sides[actor_side].pokemon[poke_idx].confusion_turns;
        if ct > 0 {
            b.state.sides[actor_side].pokemon[poke_idx].confusion_turns = ct - 1;
            if ct - 1 == 0 {
                after_conf.push((b, false));
            } else {
                let mut clear_b = b.clone();
                clear_b.scale_probability(0.67);
                after_conf.push((clear_b, false));

                b.scale_probability(0.33);
                let p = &b.state.sides[actor_side].pokemon[poke_idx];
                let ps = active_stats(atk_sp, p);
                let a_st = apply_boost_to_stat(ps.atk, p.boosts[0]);
                let d_st = apply_boost_to_stat(ps.def, p.boosts[1]).max(1);
                let lvl = (2 * (atk_sp.level as i64)) / 5 + 2;
                let base_dmg = ((lvl * 40 * a_st) / d_st) / 50 + 2;
                let mut counts: SmallVec<[(u16, u8); 16]> = SmallVec::new();
                for r in 0..16i64 {
                    let d = (((base_dmg * (100 - r)) / 100).max(1)) as u16;
                    if let Some(entry) = counts.iter_mut().find(|(v, _)| *v == d) {
                        entry.1 += 1;
                    } else {
                        counts.push((d, 1));
                    }
                }
                for (d, cnt) in counts {
                    let mut rb = b.clone();
                    rb.scale_probability(cnt as f64 / 16.0);
                    for hb in apply_fixed_damage_with_thresholds(
                        ctx, rb, actor_side, poke_idx, d, true, false, scratch,
                    ) {
                        after_conf.push((hb, true));
                    }
                }
            }
        } else {
            after_conf.push((b, false));
        }
    }

    let mut out_active: Vec<WorkingBranch> = Vec::with_capacity(after_conf.len() * 2);

    for (mut cur, immobilized) in after_conf {
        if cur.state.sides[actor_side].pokemon[poke_idx].fainted {
            if check_ended(&mut cur.state, Some(opp_side as u8)) {
                ended.push(cur);
            } else {
                out_active.push(cur);
            }
            continue;
        }
        cur.transient[actor_side].slots[actor_slot].moved_this_turn = true;
        if immobilized {
            let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            p.protect_streak = 0;
            p.charging_move_idx = -1;
            p.invulnerable = 0;
            p.last_move_failed = true;
            out_active.push(cur);
            continue;
        }

        scratch.obs.flags[actor_side * 2 + actor_slot] |= ACTION_OBS_EXECUTED;

        // Focus Punch lost focus / Taunt / Disabled mid-turn check
        if (mv.special_kind == MoveSpecialKind::FocusPunch
            && cur.transient[actor_side].slots[actor_slot].focus_punch_lost)
            || (cur.state.sides[actor_side].pokemon[poke_idx].taunt_turns > 0
                && mv.category == MoveCategory::Status)
            || (move_index >= 0
                && cur.state.sides[actor_side].pokemon[poke_idx].disabled_move_idx == move_index
                && cur.state.sides[actor_side].pokemon[poke_idx].disabled_turns > 0)
        {
            let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            p.protect_streak = 0;
            p.last_move_failed = true;
            out_active.push(cur);
            continue;
        }

        let was_charging = cur.state.sides[actor_side].pokemon[poke_idx].charging_move_idx >= 0;
        let was_locked = move_index >= 0
            && cur.state.sides[actor_side].pokemon[poke_idx].locked_move_idx == move_index;
        let targets_pre = resolve_targets(
            ctx,
            &cur.state,
            &cur.transient,
            actor_side,
            actor_slot,
            qa.target_side,
            qa.target_slot,
            mv,
            &mut scratch.obs,
        );

        // Deduct PP (not deducted again on turn 2 of two-turn charge or locked move)
        if move_index >= 0
            && !was_charging
            && !was_locked
            && cur.state.sides[actor_side].pokemon[poke_idx].uproar_turns == 0
        {
            let mut pp_cost: u8 = 1;
            for t in &targets_pre {
                if t.side != actor_side {
                    let dp = &cur.state.sides[t.side].pokemon[t.poke_idx];
                    let d_ab =
                        active_ability_spec_ctx(ctx, &ctx.sides[t.side].team[t.poke_idx], dp);
                    if dp.ability_active && !dp.gastro_acid && d_ab.has_flag(ability_flag::PRESSURE)
                    {
                        pp_cost = pp_cost.saturating_add(1);
                    }
                }
            }
            let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            let mi = move_index as usize;
            p.pp[mi] = p.pp[mi].saturating_sub(pp_cost);
            p.last_move_idx = move_index;
            p.last_move_id_hash = mv.id_hash;
            p.used_moves_mask |= 1u8 << mi;
            let lock_choice = {
                let p_ref = &cur.state.sides[actor_side].pokemon[poke_idx];
                is_item_effect_active(&cur.state, atk_sp, p_ref)
                    && active_item_spec(atk_sp, p_ref).archetype.is_choice()
                    && p_ref.choice_locked_move_idx < 0
            };
            if lock_choice {
                cur.state.sides[actor_side].pokemon[poke_idx].choice_locked_move_idx = move_index;
            }
        } else if move_index >= 0 && was_locked {
            let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            p.last_move_idx = move_index;
            p.last_move_id_hash = mv.id_hash;
            p.used_moves_mask |= 1u8 << (move_index as usize);
        } else if move_index < 0 {
            let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
            p.last_move_idx = -2;
            p.last_move_id_hash = id_hash::STRUGGLE;
        }
        let (eff_type_init, _) =
            resolve_move_type(ctx, &cur.state, &cur.transient, actor_side, poke_idx, mv);
        cur.state.sides[actor_side].pokemon[poke_idx].last_move_used_type = eff_type_init;
        if mv.id_hash != id_hash::STRUGGLE && mv.special_kind != MoveSpecialKind::Copycat {
            cur.state.field.last_move_id_hash = mv.id_hash;
        }

        // Non-protect moves reset protect_streak; clear last_move_failed before move resolves
        cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = false;
        if (mv.flags & move_flag::PROTECT) == 0 && mv.special_kind != MoveSpecialKind::Endure {
            cur.state.sides[actor_side].pokemon[poke_idx].protect_streak = 0;
        }

        // Two-turn charge moves (Solar Beam / Meteor Beam / Electro Shot / Fly / Dig / Dive / Phantom Force)
        if matches!(
            mv.special_kind,
            MoveSpecialKind::SolarBeam
                | MoveSpecialKind::MeteorBeam
                | MoveSpecialKind::ElectroShot
                | MoveSpecialKind::TwoTurnInvuln
                | MoveSpecialKind::SkyAttack
        ) {
            if was_charging {
                cur.state.sides[actor_side].pokemon[poke_idx].charging_move_idx = -1;
                cur.state.sides[actor_side].pokemon[poke_idx].invulnerable = 0;
            } else {
                let w = effective_field_weather(ctx, &cur.state);
                let p_ab_active = cur.state.sides[actor_side].pokemon[poke_idx].ability_active
                    && !cur.state.sides[actor_side].pokemon[poke_idx].gastro_acid;
                let eff_w = if p_ab_active && atk_ab.has_flag(ability_flag::MEGA_SOL) {
                    WeatherId::Sun
                } else {
                    w
                };
                if mv.special_kind == MoveSpecialKind::MeteorBeam
                    || mv.special_kind == MoveSpecialKind::ElectroShot
                {
                    apply_stat_boost(
                        ctx, &mut cur, actor_side, poke_idx, 2, 1, false, false, None, true,
                        scratch,
                    );
                }
                let instant_weather = (mv.special_kind == MoveSpecialKind::SolarBeam
                    && eff_w == WeatherId::Sun)
                    || (mv.special_kind == MoveSpecialKind::ElectroShot
                        && eff_w == WeatherId::Rain);
                let has_power_herb =
                    is_item_effect_active(
                        &cur.state,
                        atk_sp,
                        &cur.state.sides[actor_side].pokemon[poke_idx],
                    ) && active_item_spec(atk_sp, &cur.state.sides[actor_side].pokemon[poke_idx])
                        .archetype
                        == ItemArchetype::PowerHerb;
                if !instant_weather {
                    if has_power_herb {
                        consume_item(ctx, &mut cur.state, actor_side, poke_idx, false, scratch);
                    } else {
                        let p = &mut cur.state.sides[actor_side].pokemon[poke_idx];
                        p.charging_move_idx = move_index;
                        if mv.special_kind == MoveSpecialKind::TwoTurnInvuln {
                            p.invulnerable = if mv.id_hash == id_hash::DIG {
                                2
                            } else if mv.id_hash == id_hash::DIVE {
                                3
                            } else if mv.id_hash == id_hash::PHANTOM_FORCE
                                || mv.id_hash == fnv1a_id(b"shadowforce")
                            {
                                4
                            } else {
                                1
                            };
                        }
                        out_active.push(cur);
                        continue;
                    }
                }
            }
        }

        // Status / field / support / protection / healing / disruption moves
        cur = match try_execute_status_move(
            ctx,
            cur,
            actor_side,
            actor_slot,
            poke_idx,
            qa.target_slot,
            mv,
            &targets_pre,
            scratch,
        ) {
            StatusMoveOutcome::Handled {
                active,
                paused: p_list,
            } => {
                for b in active {
                    let mut b = b;
                    if b.state.phase != BattlePhase::Turn
                        || check_ended(&mut b.state, Some(actor_side as u8))
                    {
                        if matches!(b.state.phase, BattlePhase::Ended { .. }) {
                            ended.push(b);
                        } else {
                            paused.push(b);
                        }
                    } else {
                        out_active.push(b);
                    }
                }
                paused.extend(p_list);
                continue;
            }
            StatusMoveOutcome::NotHandled(b) => b,
        };

        // Pre-damage move failure checks
        if (mv.special_kind == MoveSpecialKind::FakeOut
            && cur.state.sides[actor_side].pokemon[poke_idx].active_turns > 0)
            || (mv.special_kind == MoveSpecialKind::SteelRoller
                && cur.state.field.terrain == TerrainId::None)
            || (mv.special_kind == MoveSpecialKind::BurnUp
                && !has_type(
                    active_types(
                        atk_sp,
                        &cur.state.sides[actor_side].pokemon[poke_idx],
                        cur.transient[actor_side].slots[actor_slot].roosted,
                    ),
                    TypeId::Fire,
                ))
            || (mv.special_kind == MoveSpecialKind::DoubleShock
                && !has_type(
                    active_types(
                        atk_sp,
                        &cur.state.sides[actor_side].pokemon[poke_idx],
                        cur.transient[actor_side].slots[actor_slot].roosted,
                    ),
                    TypeId::Electric,
                ))
        {
            cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            out_active.push(cur);
            continue;
        }

        // Sucker Punch / Upper Hand pre-check
        if (mv.flags & move_flag::SUCKER_PUNCH) != 0
            || mv.special_kind == MoveSpecialKind::UpperHand
        {
            let Some(t0) = targets_pre.first() else {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
                out_active.push(cur);
                continue;
            };
            let def = &cur.state.sides[t0.side].pokemon[t0.poke_idx];
            let pending_t = cur
                .remaining_actions
                .iter()
                .find(|ra| ra.side as usize == t0.side && ra.slot as usize == t0.slot)
                .copied();
            let valid = if let Some(pta) = pending_t {
                if def.must_recharge {
                    false
                } else {
                    scratch.obs.flags[t0.side * 2 + t0.slot] |=
                        if mv.special_kind == MoveSpecialKind::UpperHand {
                            ACTION_OBS_EXACT
                        } else {
                            ACTION_OBS_CATEGORY
                        };
                    let t_mi = if def.encore_move_idx >= 0 {
                        def.encore_move_idx
                    } else {
                        pta.move_index
                    };
                    let t_mv = get_move_for_action(ctx, t0.side, t0.poke_idx, t_mi);
                    t_mv.category != MoveCategory::Status
                        && (mv.special_kind != MoveSpecialKind::UpperHand || pta.priority > 0)
                }
            } else {
                false
            };
            if !valid {
                cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
                out_active.push(cur);
                continue;
            }
        }

        if targets_pre.is_empty() {
            cur.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            out_active.push(cur);
            continue;
        }

        if mv.special_kind == MoveSpecialKind::Round {
            for ra in &cur.remaining_actions {
                if ra.side as usize == actor_side && ra.slot as usize != actor_slot {
                    scratch.obs.flags[ra.side as usize * 2 + ra.slot as usize] |= ACTION_OBS_EXACT;
                }
            }
        }

        let mut execute = |branch, targets: &[ResolvedTarget]| {
            execute_damaging_targets(
                ctx,
                branch,
                actor_side,
                actor_slot,
                poke_idx,
                move_index,
                mv,
                targets,
                scratch,
                &mut out_active,
                &mut paused,
                &mut ended,
            );
        };
        if mv.id_hash == id_hash::STRUGGLE && targets_pre.len() == 2 {
            cur.scale_probability(0.5);
            execute(cur.clone(), &targets_pre[..1]);
            execute(cur, &targets_pre[1..]);
        } else {
            execute(cur, &targets_pre);
        }
    }

    let merged = merge_active_branches(ctx, out_active, scratch);
    MoveExecResult {
        active: merged,
        paused,
        ended,
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_damaging_targets(
    ctx: &StaticContext,
    cur: WorkingBranch,
    actor_side: usize,
    actor_slot: usize,
    poke_idx: usize,
    move_index: i8,
    mv: &MoveSpec,
    targets: &[ResolvedTarget],
    scratch: &mut TurnScratch,
    out_active: &mut Vec<WorkingBranch>,
    paused: &mut Vec<WorkingBranch>,
    ended: &mut Vec<WorkingBranch>,
) {
    let opp_side = 1 - actor_side;
    let atk_sp = &ctx.sides[actor_side].team[poke_idx];
    let atk_ab =
        *active_ability_spec_ctx(ctx, atk_sp, &cur.state.sides[actor_side].pokemon[poke_idx]);
    let is_spread = matches!(
        mv.target,
        MoveTargetType::AllAdjacentFoes | MoveTargetType::AllAdjacent
    ) && targets.len() > 1;
    let analytic_boost = cur.state.sides[actor_side].pokemon[poke_idx].ability_active
        && !cur.state.sides[actor_side].pokemon[poke_idx].gastro_acid
        && atk_ab.has_flag(ability_flag::ANALYTIC)
        && cur.remaining_actions.iter().all(|ra| {
            let idx = cur.state.sides[ra.side as usize].active[ra.slot as usize];
            idx < 0 || cur.state.sides[ra.side as usize].pokemon[idx as usize].fainted
        });

    let mut move_branches: Vec<(WorkingBranch, bool, bool)> =
        if mv.special_kind == MoveSpecialKind::FickleBeam {
            let mut dbl = cur.clone();
            dbl.scale_probability(0.3);
            let mut norm = cur;
            norm.scale_probability(0.7);
            vec![(norm, false, false), (dbl, false, true)]
        } else if mv.move_type == TypeId::Flying && atk_ab.has_flag(ability_flag::GALE_WINGS) {
            crate::engine::branch::expand_slot_hp(vec![cur], actor_side, poke_idx)
                .into_iter()
                .map(|b| (b, false, false))
                .collect()
        } else {
            vec![(cur, false, false)]
        };

    for &t in targets {
        let def_sp = &ctx.sides[t.side].team[t.poke_idx];
        let mut next_mb: Vec<(WorkingBranch, bool, bool)> =
            Vec::with_capacity(move_branches.len() * 2);

        // Endeavor may fail for only some HP pairs. Keep each hit flag
        // local to that pair through post-move effects.
        if mv.special_kind == MoveSpecialKind::Endeavor {
            let mut resolved = Vec::new();
            for (branch, hit, dbl) in move_branches {
                let users =
                    crate::engine::branch::expand_slot_hp(vec![branch], actor_side, poke_idx);
                for pair in crate::engine::branch::expand_slot_hp(users, t.side, t.poke_idx) {
                    resolved.push((pair, hit, dbl));
                }
            }
            move_branches = resolved;
        }
        for (mut mb, hit_any, fickle_dbl) in move_branches {
            let atk = &mb.state.sides[actor_side].pokemon[poke_idx];
            let def = &mb.state.sides[t.side].pokemon[t.poke_idx];
            if atk.fainted || def.fainted {
                next_mb.push((mb, hit_any, fickle_dbl));
                continue;
            }
            let atk_ab_active = atk.ability_active && !atk.gastro_acid;
            let mold_breaker = atk_ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER);
            let def_ab = *active_ability_spec_ctx(ctx, def_sp, def);
            let def_ab_active = def.ability_active && !def.gastro_acid && !mold_breaker;
            let def_tr = mb.transient[t.side].slots[t.slot];

            // Semi-invulnerable target check
            let locked_on = atk.lock_on_turns > 0
                && atk.lock_on_side == t.side as i8
                && atk.lock_on_slot == t.slot as i8;
            if def.invulnerable != 0
                && !(atk_ab_active && atk_ab.has_flag(ability_flag::NO_GUARD))
                && !locked_on
            {
                let can_hit = (def.invulnerable == 1
                    && (mv.id_hash == id_hash::THUNDER
                        || mv.id_hash == id_hash::HURRICANE
                        || mv.id_hash == id_hash::SMACK_DOWN))
                    || (def.invulnerable == 2 && mv.id_hash == id_hash::EARTHQUAKE)
                    || (def.invulnerable == 3 && mv.id_hash == id_hash::SURF);
                if !can_hit {
                    next_mb.push((mb, hit_any, fickle_dbl));
                    continue;
                }
            }

            if t.side == actor_side && def_ab_active && def_ab.has_flag(ability_flag::TELEPATHY) {
                next_mb.push((mb, hit_any, fickle_dbl));
                continue;
            }
            if mv.special_kind == MoveSpecialKind::Poltergeist && !def.item_active {
                next_mb.push((mb, hit_any, fickle_dbl));
                continue;
            }

            // Priority blockers (Quick Guard, Psychic Terrain, Armor Tail / Queenly Majesty)
            let eff_prio = mv.priority
                + if atk_ab_active
                    && atk_ab.has_flag(ability_flag::GALE_WINGS)
                    && mv.move_type == TypeId::Flying
                    && hp_min(atk) == atk_sp.max_hp
                {
                    1
                } else {
                    0
                }
                + if mv.special_kind == MoveSpecialKind::GrassyGlide
                    && mb.state.field.terrain == TerrainId::Grassy
                    && is_grounded(
                        atk_sp,
                        atk,
                        mb.transient[actor_side].slots[actor_slot].roosted,
                        &mb.state,
                    )
                {
                    1
                } else {
                    0
                };
            if eff_prio > 0
                && t.side != actor_side
                && (mb.transient[t.side].quick_guard
                    || (mb.state.field.terrain == TerrainId::Psychic
                        && is_grounded(def_sp, def, def_tr.roosted, &mb.state))
                    || (def_ab_active && def_ab.has_flag(ability_flag::PRIORITY_BLOCK)))
            {
                next_mb.push((mb, hit_any, fickle_dbl));
                continue;
            }

            // Wide Guard blocks spread moves
            if matches!(
                mv.target,
                MoveTargetType::AllAdjacentFoes | MoveTargetType::AllAdjacent
            ) && t.side != actor_side
                && mb.transient[t.side].wide_guard
            {
                next_mb.push((mb, hit_any, fickle_dbl));
                continue;
            }

            // Protect check (+ Feint / Phantom Force / Unseen Fist bypass)
            let mut bypass_protect = false;
            let makes_contact = (mv.flags & move_flag::CONTACT) != 0
                && !(atk_ab_active && atk_ab.has_flag(ability_flag::LONG_REACH));
            if mv.special_kind == MoveSpecialKind::Feint || mv.id_hash == id_hash::PHANTOM_FORCE {
                mb.transient[t.side].slots[t.slot].protecting = false;
                mb.transient[t.side].wide_guard = false;
                mb.transient[t.side].quick_guard = false;
            } else if (mv.flags & move_flag::PROTECTABLE) != 0 && def_tr.protecting {
                if makes_contact
                    && atk_ab_active
                    && atk_ab.has_flag(ability_flag::PROTECT_BYPASS_CONTACT)
                {
                    bypass_protect = true;
                } else {
                    if makes_contact && def_tr.protect_kind == 2 {
                        let dmg = (atk_sp.max_hp / 8).max(1);
                        for r in apply_fixed_damage_with_thresholds(
                            ctx, mb, actor_side, poke_idx, dmg, true, true, scratch,
                        ) {
                            next_mb.push((r, hit_any, fickle_dbl));
                        }
                    } else if makes_contact && def_tr.protect_kind == 3 {
                        apply_stat_boost(
                            ctx,
                            &mut mb,
                            actor_side,
                            poke_idx,
                            0,
                            -1,
                            true,
                            false,
                            Some((t.side, t.poke_idx)),
                            true,
                            scratch,
                        );
                        next_mb.push((mb, hit_any, fickle_dbl));
                    } else if makes_contact && def_tr.protect_kind == 4 {
                        for r in inflict_status_ext(
                            ctx,
                            mb,
                            actor_side,
                            poke_idx,
                            StatusId::Psn,
                            false,
                            Some((t.side, t.poke_idx)),
                            true,
                            false,
                            scratch,
                        ) {
                            next_mb.push((r, hit_any, fickle_dbl));
                        }
                    } else {
                        next_mb.push((mb, hit_any, fickle_dbl));
                    }
                    continue;
                }
            }

            // Ability & Item immunities
            let (eff_type, _) =
                resolve_move_type(ctx, &mb.state, &mb.transient, actor_side, poke_idx, mv);
            if ((mv.flags & move_flag::SOUND) != 0
                && def_ab_active
                && def_ab.has_flag(ability_flag::SOUNDPROOF))
                || ((mv.flags & move_flag::BULLET) != 0
                    && def_ab_active
                    && def_ab.has_flag(ability_flag::BULLETPROOF))
            {
                next_mb.push((mb, hit_any, fickle_dbl));
                continue;
            }
            if eff_type == TypeId::Ground
                && !is_grounded(def_sp, def, def_tr.roosted, &mb.state)
                && (def.magnet_rise_turns > 0
                    || (is_item_effect_active(&mb.state, def_sp, def)
                        && active_item_spec(def_sp, def).archetype == ItemArchetype::AirBalloon))
            {
                next_mb.push((mb, hit_any, fickle_dbl));
                continue;
            }
            if def_ab_active
                && def_ab.immune_type == eff_type
                && eff_type != TypeId::None
                && t.side != actor_side
            {
                if def_ab.has_flag(ability_flag::IMMUNE_HEAL_QUARTER) {
                    let heal = (def_sp.max_hp / 4).max(1);
                    apply_heal_to_hp(
                        &mut mb.state.sides[t.side].pokemon[t.poke_idx],
                        def_sp.max_hp,
                        heal,
                        scratch,
                    );
                }
                if def_ab.immune_boost_stat < 7 && def_ab.immune_boost_stages != 0 {
                    apply_stat_boost(
                        ctx,
                        &mut mb,
                        t.side,
                        t.poke_idx,
                        def_ab.immune_boost_stat as usize,
                        def_ab.immune_boost_stages,
                        false,
                        false,
                        None,
                        true,
                        scratch,
                    );
                }
                if def_ab.has_flag(ability_flag::FLASH_FIRE) {
                    mb.state.sides[t.side].pokemon[t.poke_idx].flash_fire_active = true;
                }
                next_mb.push((mb, hit_any, fickle_dbl));
                continue;
            }

            // Type immunity before accuracy
            let mut def_types = active_types(def_sp, def, def_tr.roosted);
            if eff_type == TypeId::Ground && is_grounded(def_sp, def, def_tr.roosted, &mb.state) {
                if def_types[0] == TypeId::Flying {
                    def_types[0] = def_types[1];
                    def_types[1] = TypeId::None;
                }
                if def_types[1] == TypeId::Flying {
                    def_types[1] = TypeId::None;
                }
            }
            let scrappy = atk_ab_active && atk_ab.has_flag(ability_flag::SCRAPPY);
            if type_effectiveness(ctx, eff_type, def_types, scrappy, mv.special_kind).0 {
                next_mb.push((mb, hit_any, fickle_dbl));
                continue;
            }

            // Accuracy roll
            let acc = accuracy_probability(
                ctx,
                &mb.state,
                &mb.transient,
                actor_side,
                poke_idx,
                t.side,
                t.poke_idx,
                mv,
            );
            // Triple Axel: 3 independent accuracy-checked hits at 20/40/60 BP
            if mv.special_kind == MoveSpecialKind::TripleAxel {
                let mut cur_ta = vec![(mb, hit_any, true)];
                for bp in [20u16, 40, 60] {
                    let mut next_ta = Vec::with_capacity(cur_ta.len() * 2);
                    for (mut item_b, landed, active_ta) in cur_ta {
                        if !active_ta
                            || item_b.state.sides[actor_side].pokemon[poke_idx].fainted
                            || item_b.state.sides[t.side].pokemon[t.poke_idx].fainted
                        {
                            next_ta.push((item_b, landed, false));
                            continue;
                        }
                        if acc < 1.0 {
                            let mut miss = item_b.clone();
                            miss.scale_probability(1.0 - acc);
                            next_ta.push((miss, landed, false));
                            item_b.scale_probability(acc);
                        }
                        if acc > 0.0 {
                            let res = execute_single_hit_on_target(
                                ctx,
                                vec![item_b],
                                actor_side,
                                poke_idx,
                                t.side,
                                t.poke_idx,
                                mv,
                                HitExecutionOpts {
                                    is_spread: false,
                                    is_final_hit: bp == 60,
                                    bypass_protect,
                                    target_slot: t.slot,
                                    move_index,
                                    analytic_boost,
                                    base_power_override: bp,
                                    ..Default::default()
                                },
                                scratch,
                            );
                            for rb in res.branches {
                                next_ta.push((rb, landed || res.any_hit_landed, true));
                            }
                        }
                    }
                    cur_ta = next_ta;
                }
                for (b, l, _) in cur_ta {
                    next_mb.push((b, l, fickle_dbl));
                }
                continue;
            }

            if acc < 1.0 {
                let mut miss = mb.clone();
                miss.scale_probability(1.0 - acc);
                next_mb.push((miss, hit_any, fickle_dbl));
                mb.scale_probability(acc);
            }
            if acc <= 0.0 {
                continue;
            }

            // Screen break before damage
            if matches!(
                mv.special_kind,
                MoveSpecialKind::ScreenBreak | MoveSpecialKind::RagingBull
            ) {
                mb.state.sides[t.side].reflect_turns = 0;
                mb.state.sides[t.side].light_screen_turns = 0;
                mb.state.sides[t.side].aurora_veil_turns = 0;
            }

            // Multi-hit / Parental Bond
            let is_pb = atk_ab_active
                && atk_ab.has_flag(ability_flag::PARENTAL_BOND)
                && mv.multihit_min == 0
                && !is_spread
                && !matches!(
                    mv.special_kind,
                    MoveSpecialKind::SelfKo | MoveSpecialKind::FinalGambit | MoveSpecialKind::Ohko
                );
            let mut plans: SmallVec<[(u8, f64); 4]> = SmallVec::new();
            if is_pb {
                plans.push((2, 1.0));
            } else if mv.multihit_min == 2 && mv.multihit_max == 5 {
                if atk_ab_active && atk_ab.has_flag(ability_flag::SKILL_LINK) {
                    plans.push((5, 1.0));
                } else {
                    plans.extend_from_slice(&MULTIHIT_2_5);
                }
            } else if mv.multihit_min > 0 {
                plans.push((mv.multihit_min, 1.0));
            } else {
                plans.push((1, 1.0));
            }

            let mut mb_opt = Some(mb);
            for (pi, &(total_hits, p_plan)) in plans.iter().enumerate() {
                let mut hb = if pi + 1 == plans.len() {
                    mb_opt.take().unwrap()
                } else {
                    mb_opt.as_ref().unwrap().clone()
                };
                hb.scale_probability(p_plan);
                let mut hit_batch = vec![hb];
                let mut landed = hit_any;
                for h in 1..=total_hits {
                    if hit_batch.is_empty() {
                        break;
                    }
                    let res = execute_single_hit_on_target(
                        ctx,
                        hit_batch,
                        actor_side,
                        poke_idx,
                        t.side,
                        t.poke_idx,
                        mv,
                        HitExecutionOpts {
                            is_spread,
                            is_final_hit: h == total_hits,
                            bypass_protect,
                            target_slot: t.slot,
                            move_index,
                            analytic_boost,
                            fickle_double: fickle_dbl,
                            parental_bond_second_hit: is_pb && h == 2,
                            run_secondaries_on_every_hit: is_pb,
                            ..Default::default()
                        },
                        scratch,
                    );
                    hit_batch = res.branches;
                    if res.any_hit_landed {
                        landed = true;
                    }
                }

                // Forced-switch damaging moves (Dragon Tail / Circle Throw)
                if (mv.flags & move_flag::FORCE_SWITCH) != 0 && landed {
                    let mut forced = Vec::with_capacity(hit_batch.len());
                    for hb in hit_batch {
                        let dp = &hb.state.sides[t.side].pokemon[t.poke_idx];
                        let d_ab = active_ability_spec_ctx(ctx, def_sp, dp);
                        let blocked = dp.ingrain
                            || (dp.ability_active
                                && !dp.gastro_acid
                                && !mold_breaker
                                && (d_ab.has_flag(ability_flag::SUCTION_CUPS)
                                    || d_ab.has_flag(ability_flag::GUARD_DOG)));
                        let bench = if blocked {
                            SmallVec::new()
                        } else {
                            legal_bench_switches(&hb.state.sides[t.side])
                        };
                        if !dp.fainted && dp.substitute_hp == 0 && !bench.is_empty() {
                            let p_sw = 1.0 / (bench.len() as f64);
                            for &bi in &bench {
                                let mut sw_b = hb.clone();
                                sw_b.scale_probability(p_sw);
                                sw_b.remaining_actions.retain(|ra| {
                                    !(ra.side as usize == t.side && ra.slot as usize == t.slot)
                                });
                                forced.extend(perform_switch_in(
                                    ctx,
                                    vec![sw_b],
                                    t.side,
                                    t.slot,
                                    bi as usize,
                                    None,
                                    scratch,
                                ));
                            }
                        } else {
                            forced.push(hb);
                        }
                    }
                    hit_batch = forced;
                }

                for b in hit_batch {
                    next_mb.push((b, landed, fickle_dbl));
                }
            }
        }
        move_branches = next_mb;
    }

    // Each spread hit has one Update after all targets, before post-move effects.
    if is_spread && super::berries::enabled(ctx) {
        move_branches = super::berries::after_spread(ctx, move_branches, scratch);
    }

    // Post-move effects
    let sheer_force = atk_ab.has_flag(ability_flag::SHEER_FORCE) && mv.has_secondary_effect();

    let finish_post_branch = |mut b: WorkingBranch,
                              hit_any: bool,
                              ended: &mut Vec<WorkingBranch>,
                              paused: &mut Vec<WorkingBranch>,
                              out_active: &mut Vec<WorkingBranch>| {
        if matches!(b.state.phase, BattlePhase::Ended { .. })
            || check_ended(&mut b.state, Some(actor_side as u8))
        {
            ended.push(b);
            return;
        }
        let mut ee_pending: Vec<PendingSwitchSlot> = Vec::new();
        for s in 0..2 {
            let active_len = (b.state.sides[s].active_len as usize).min(2);
            for sl in 0..active_len {
                if b.transient[s].slots[sl].emergency_exit_triggered {
                    b.transient[s].slots[sl].emergency_exit_triggered = false;
                    let e_idx = b.state.sides[s].active[sl];
                    if e_idx >= 0
                        && !b.state.sides[s].pokemon[e_idx as usize].fainted
                        && !legal_bench_switches(&b.state.sides[s]).is_empty()
                    {
                        ee_pending.push(PendingSwitchSlot {
                            side: s as u8,
                            slot: sl as u8,
                            revive: false,
                            baton_pass: false,
                            shed_tail_hp: 0,
                        });
                    }
                }
            }
        }
        if !ee_pending.is_empty() {
            b.state.phase = BattlePhase::Switch {
                pending_slots: ee_pending,
                remaining_actions: b.remaining_actions.to_vec(),
                needs_end_of_turn: true,
            };
            paused.push(b);
            return;
        }
        if hit_any
            && (mv.flags & move_flag::SELF_SWITCH) != 0
            && !b.state.sides[actor_side].pokemon[poke_idx].fainted
            && !legal_bench_switches(&b.state.sides[actor_side]).is_empty()
        {
            b.state.phase = BattlePhase::Switch {
                pending_slots: vec![PendingSwitchSlot {
                    side: actor_side as u8,
                    slot: actor_slot as u8,
                    revive: false,
                    baton_pass: false,
                    shed_tail_hp: 0,
                }],
                remaining_actions: b.remaining_actions.to_vec(),
                needs_end_of_turn: true,
            };
            paused.push(b);
            return;
        }
        out_active.push(b);
    };

    let apply_in_place_post = |b: &mut WorkingBranch, hit_any: bool, scratch: &mut TurnScratch| {
        if !hit_any {
            b.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
        }
        if matches!(
            mv.special_kind,
            MoveSpecialKind::SelfKo | MoveSpecialKind::FinalGambit
        ) {
            let ap = &mut b.state.sides[actor_side].pokemon[poke_idx];
            ap.hp = 0;
            ap.hp_dist = None;
            ap.fainted = true;
            check_ended(&mut b.state, Some(opp_side as u8));
        }
        if hit_any {
            if mv.special_kind == MoveSpecialKind::GlaiveRush
                && !b.state.sides[actor_side].pokemon[poke_idx].fainted
            {
                b.state.sides[actor_side].pokemon[poke_idx].glaive_rush = true;
            }
            if mv.special_kind == MoveSpecialKind::HazardClearSelf
                && !b.state.sides[actor_side].pokemon[poke_idx].fainted
            {
                let ss = &mut b.state.sides[actor_side];
                ss.stealth_rock = false;
                ss.spikes = 0;
                ss.toxic_spikes = 0;
                ss.sticky_web = false;
                ss.pokemon[poke_idx].leech_seed_slot = -1;
                ss.pokemon[poke_idx].partial_trap_turns = 0;
            }
            if mv.has_self_boosts && !b.state.sides[actor_side].pokemon[poke_idx].fainted {
                for st in 0..7 {
                    if mv.self_boosts[st] != 0 {
                        apply_stat_boost(
                            ctx,
                            b,
                            actor_side,
                            poke_idx,
                            st,
                            mv.self_boosts[st],
                            false,
                            false,
                            None,
                            true,
                            scratch,
                        );
                    }
                }
            }
            if (mv.flags & move_flag::RECHARGE) != 0
                && !b.state.sides[actor_side].pokemon[poke_idx].fainted
            {
                b.state.sides[actor_side].pokemon[poke_idx].must_recharge = true;
            }
        }
    };

    for (mut mb, hit_any, _) in move_branches {
        let has_crash = !hit_any && mv.special_kind == MoveSpecialKind::CrashRecoil;
        let has_steel_beam = mv.special_kind == MoveSpecialKind::SteelBeam;
        let has_self_lock =
            hit_any && (mv.flags & move_flag::SELF_LOCKED_MOVE) != 0 && move_index >= 0;
        let has_struggle = hit_any && mv.id_hash == id_hash::STRUGGLE;
        let has_after_lock = {
            let ap = &mb.state.sides[actor_side].pokemon[poke_idx];
            !ap.fainted && ap.locked_move_idx >= 0 && ap.locked_move_duration == 1
        };

        if !has_crash && !has_steel_beam && !has_self_lock && !has_struggle && !has_after_lock {
            apply_in_place_post(&mut mb, hit_any, scratch);
            let has_life_orb = hit_any
                && (mv.flags & move_flag::SELF_SWITCH) == 0
                && {
                    let ap = &mb.state.sides[actor_side].pokemon[poke_idx];
                    let sf = ap.ability_active && !ap.gastro_acid && sheer_force;
                    !ap.fainted
                        && !sf
                        && is_item_effect_active(&mb.state, atk_sp, ap)
                        && active_item_spec(atk_sp, ap).archetype == ItemArchetype::LifeOrb
                };
            if has_life_orb {
                let lo_dmg = (atk_sp.max_hp / 10).max(1);
                for mut r in apply_fixed_damage_with_thresholds(
                    ctx, mb, actor_side, poke_idx, lo_dmg, true, true, scratch,
                ) {
                    check_ended(&mut r.state, Some(actor_side as u8));
                    finish_post_branch(r, hit_any, ended, paused, out_active);
                }
            } else {
                finish_post_branch(mb, hit_any, ended, paused, out_active);
            }
            continue;
        }

        let mut post = vec![mb];

        if !hit_any {
            for b in &mut post {
                b.state.sides[actor_side].pokemon[poke_idx].last_move_failed = true;
            }
            if has_crash {
                let dmg = (atk_sp.max_hp / 2).max(1);
                let mut next = Vec::with_capacity(post.len());
                for b in post {
                    for mut r in apply_fixed_damage_with_thresholds(
                        ctx, b, actor_side, poke_idx, dmg, true, true, scratch,
                    ) {
                        check_ended(&mut r.state, Some(opp_side as u8));
                        next.push(r);
                    }
                }
                post = next;
            }
        }

        if matches!(
            mv.special_kind,
            MoveSpecialKind::SelfKo | MoveSpecialKind::FinalGambit
        ) {
            for b in &mut post {
                let ap = &mut b.state.sides[actor_side].pokemon[poke_idx];
                ap.hp = 0;
                ap.hp_dist = None;
                ap.fainted = true;
                check_ended(&mut b.state, Some(opp_side as u8));
            }
        }
        if has_steel_beam {
            let dmg = (js_round((atk_sp.max_hp as f64) / 2.0).max(1)) as u16;
            let mut next = Vec::with_capacity(post.len());
            for b in post {
                for mut r in apply_fixed_damage_with_thresholds(
                    ctx, b, actor_side, poke_idx, dmg, true, true, scratch,
                ) {
                    check_ended(&mut r.state, Some(actor_side as u8));
                    next.push(r);
                }
            }
            post = next;
        }

        if hit_any {
            if mv.special_kind == MoveSpecialKind::GlaiveRush {
                for b in &mut post {
                    if !b.state.sides[actor_side].pokemon[poke_idx].fainted {
                        b.state.sides[actor_side].pokemon[poke_idx].glaive_rush = true;
                    }
                }
            }
            if mv.special_kind == MoveSpecialKind::HazardClearSelf {
                for b in &mut post {
                    if !b.state.sides[actor_side].pokemon[poke_idx].fainted {
                        let ss = &mut b.state.sides[actor_side];
                        ss.stealth_rock = false;
                        ss.spikes = 0;
                        ss.toxic_spikes = 0;
                        ss.sticky_web = false;
                        ss.pokemon[poke_idx].leech_seed_slot = -1;
                        ss.pokemon[poke_idx].partial_trap_turns = 0;
                    }
                }
            }
            if mv.has_self_boosts {
                for b in &mut post {
                    if !b.state.sides[actor_side].pokemon[poke_idx].fainted {
                        for st in 0..7 {
                            if mv.self_boosts[st] != 0 {
                                apply_stat_boost(
                                    ctx,
                                    b,
                                    actor_side,
                                    poke_idx,
                                    st,
                                    mv.self_boosts[st],
                                    false,
                                    false,
                                    None,
                                    true,
                                    scratch,
                                );
                            }
                        }
                    }
                }
            }
            if (mv.flags & move_flag::RECHARGE) != 0 {
                for b in &mut post {
                    if !b.state.sides[actor_side].pokemon[poke_idx].fainted {
                        b.state.sides[actor_side].pokemon[poke_idx].must_recharge = true;
                    }
                }
            }
            if has_self_lock {
                let mut next = Vec::with_capacity(post.len() * 2);
                for mut b in post {
                    let ap = &mut b.state.sides[actor_side].pokemon[poke_idx];
                    if ap.fainted {
                        next.push(b);
                        continue;
                    }
                    if ap.locked_move_idx < 0 {
                        let mut b3 = b.clone();
                        b.scale_probability(0.5);
                        b3.scale_probability(0.5);
                        let p2 = &mut b.state.sides[actor_side].pokemon[poke_idx];
                        p2.locked_move_idx = move_index;
                        p2.locked_move_duration = 2;
                        p2.locked_move_true_duration = 2;
                        let p3 = &mut b3.state.sides[actor_side].pokemon[poke_idx];
                        p3.locked_move_idx = move_index;
                        p3.locked_move_duration = 2;
                        p3.locked_move_true_duration = 3;
                        next.push(b);
                        next.push(b3);
                    } else {
                        if ap.locked_move_true_duration >= 2 {
                            ap.locked_move_duration = 2;
                        }
                        next.push(b);
                    }
                }
                post = next;
            }
            if has_struggle {
                let dmg = (js_round((atk_sp.max_hp as f64) / 4.0).max(1)) as u16;
                let mut next = Vec::with_capacity(post.len());
                for b in post {
                    if !b.state.sides[actor_side].pokemon[poke_idx].fainted {
                        for mut r in apply_fixed_damage_with_thresholds(
                            ctx, b, actor_side, poke_idx, dmg, true, false, scratch,
                        ) {
                            check_ended(&mut r.state, Some(actor_side as u8));
                            next.push(r);
                        }
                    } else {
                        next.push(b);
                    }
                }
                post = next;
            }
            if (mv.flags & move_flag::SELF_SWITCH) == 0
                && post.iter().any(|b| {
                    let ap = &b.state.sides[actor_side].pokemon[poke_idx];
                    let sf = ap.ability_active && !ap.gastro_acid && sheer_force;
                    !ap.fainted
                        && !sf
                        && is_item_effect_active(&b.state, atk_sp, ap)
                        && active_item_spec(atk_sp, ap).archetype == ItemArchetype::LifeOrb
                })
            {
                let lo_dmg = (atk_sp.max_hp / 10).max(1);
                let mut next = Vec::with_capacity(post.len());
                for b in post {
                    let ap = &b.state.sides[actor_side].pokemon[poke_idx];
                    let sf = ap.ability_active && !ap.gastro_acid && sheer_force;
                    if !ap.fainted
                        && !sf
                        && is_item_effect_active(&b.state, atk_sp, ap)
                        && active_item_spec(atk_sp, ap).archetype == ItemArchetype::LifeOrb
                    {
                        for mut r in apply_fixed_damage_with_thresholds(
                            ctx, b, actor_side, poke_idx, lo_dmg, true, true, scratch,
                        ) {
                            check_ended(&mut r.state, Some(actor_side as u8));
                            next.push(r);
                        }
                    } else {
                        next.push(b);
                    }
                }
                post = next;
            }
        }

        // lockedmove onAfterMove
        let after_lock = if post.iter().any(|b| {
            let ap = &b.state.sides[actor_side].pokemon[poke_idx];
            !ap.fainted && ap.locked_move_idx >= 0 && ap.locked_move_duration == 1
        }) {
            let mut next = Vec::with_capacity(post.len());
            for mut b in post {
                let ap = &mut b.state.sides[actor_side].pokemon[poke_idx];
                if !ap.fainted && ap.locked_move_idx >= 0 && ap.locked_move_duration == 1 {
                    let td = ap.locked_move_true_duration;
                    ap.locked_move_idx = -1;
                    ap.locked_move_duration = 0;
                    ap.locked_move_true_duration = 0;
                    if td <= 1 {
                        next.extend(inflict_confusion_ext(
                            ctx, b, actor_side, poke_idx, false, false, scratch,
                        ));
                        continue;
                    }
                }
                next.push(b);
            }
            next
        } else {
            post
        };

        // Check ended / Emergency Exit / Pivot self-switch pause
        for b in after_lock {
            finish_post_branch(b, hit_any, ended, paused, out_active);
        }
    }
}
