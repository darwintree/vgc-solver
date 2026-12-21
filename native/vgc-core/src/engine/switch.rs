//! Mega Evolution, switch-out cleanup, switch-in entry hazards, and switch-in abilities.

use smallvec::SmallVec;

use crate::context::{
    ability_flag, id_hash, GameType, ItemArchetype, MoveSpecialKind, StaticContext, StatusId,
    TerrainId, TypeId, WeatherId,
};
use crate::engine::actions::can_slot_mega_evolve;
use crate::engine::branch::{
    apply_heal_to_hp, merge_active_branches, side_has_active_ability_flag, WorkingBranch,
};
use crate::engine::damage::{
    active_ability_spec_ctx, active_item_spec, active_stats, active_types, apply_boost_to_stat,
    has_type, is_grounded, is_item_effect_active, slot_of_poke, type_effectiveness,
};
use crate::engine::effects::{
    apply_fixed_damage_with_thresholds, apply_stat_boost, can_apply_status, consume_item,
    maybe_trigger_status_berry, maybe_trigger_terrain_seed, set_terrain, set_weather,
};
use crate::state::{PendingSwitchSlot, PokemonState, SlotTurnTransient, TurnScratch};

/// Applies Mega Evolution for `(side_idx, slot)` and triggers its new entry ability.
pub fn apply_mega_evolution(
    ctx: &StaticContext,
    mut branch: WorkingBranch,
    side_idx: usize,
    slot: usize,
    scratch: &mut TurnScratch,
) -> WorkingBranch {
    if !can_slot_mega_evolve(ctx, &branch.state, side_idx, slot) {
        return branch;
    }
    let poke_idx = branch.state.sides[side_idx].active[slot] as usize;
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let old_ab_hash =
        active_ability_spec_ctx(ctx, sp, &branch.state.sides[side_idx].pokemon[poke_idx]).id_hash;

    {
        let p = &mut branch.state.sides[side_idx].pokemon[poke_idx];
        if old_ab_hash == id_hash::FLASH_FIRE && !ctx.ruleset.flash_fire_persists_on_ability_change
        {
            p.flash_fire_active = false;
        }
        if old_ab_hash == id_hash::SLOW_START {
            p.slow_start_turns = 0;
        }
        p.mega_evolved = true;
        p.ability_override_hash = 0;
        p.types_override = [TypeId::None, TypeId::None];
    }
    branch.state.sides[side_idx].mega_used = true;
    trigger_entry_abilities(ctx, &mut branch, side_idx, poke_idx, scratch);
    branch
}

/// Applies Mega Evolution for `(side_idx, slot)` with branching entry abilities (e.g. Trace).
pub fn apply_mega_evolution_branching(
    ctx: &StaticContext,
    mut branch: WorkingBranch,
    side_idx: usize,
    slot: usize,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    if !can_slot_mega_evolve(ctx, &branch.state, side_idx, slot) {
        return vec![branch];
    }
    let poke_idx = branch.state.sides[side_idx].active[slot] as usize;
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let old_ab_hash =
        active_ability_spec_ctx(ctx, sp, &branch.state.sides[side_idx].pokemon[poke_idx]).id_hash;
    {
        let p = &mut branch.state.sides[side_idx].pokemon[poke_idx];
        if old_ab_hash == id_hash::FLASH_FIRE && !ctx.ruleset.flash_fire_persists_on_ability_change
        {
            p.flash_fire_active = false;
        }
        if old_ab_hash == id_hash::SLOW_START {
            p.slow_start_turns = 0;
        }
        p.mega_evolved = true;
        p.ability_override_hash = 0;
        p.types_override = [TypeId::None, TypeId::None];
    }
    branch.state.sides[side_idx].mega_used = true;
    trigger_entry_abilities_branching(ctx, branch, side_idx, poke_idx, scratch)
}

/// Triggers entry abilities with Trace branching (copies random opposing active ability).
pub fn trigger_entry_abilities_branching(
    ctx: &StaticContext,
    mut branch: WorkingBranch,
    side_idx: usize,
    poke_idx: usize,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let p_ref = &branch.state.sides[side_idx].pokemon[poke_idx];
    if !p_ref.fainted
        && p_ref.ability_active
        && !p_ref.gastro_acid
        && active_ability_spec_ctx(ctx, sp, p_ref).has_flag(ability_flag::TRACE)
    {
        let opp_side = 1 - side_idx;
        let mut cands: SmallVec<[u64; 2]> = SmallVec::new();
        let opp_len = (branch.state.sides[opp_side].active_len as usize).min(2);
        for sl in 0..opp_len {
            let o_idx = branch.state.sides[opp_side].active[sl];
            if o_idx < 0 {
                continue;
            }
            let op = &branch.state.sides[opp_side].pokemon[o_idx as usize];
            if op.fainted {
                continue;
            }
            let o_ab = active_ability_spec_ctx(ctx, &ctx.sides[opp_side].team[o_idx as usize], op);
            if o_ab.id_hash != 0
                && !o_ab.has_flag(ability_flag::TRACE)
                && !o_ab.has_flag(ability_flag::DISGUISE)
                && !o_ab.has_flag(ability_flag::COMMANDER)
                && !o_ab.has_flag(ability_flag::ZERO_TO_HERO)
                && !o_ab.has_flag(ability_flag::IMPOSTER)
                && !o_ab.has_flag(ability_flag::ILLUSION)
                && !o_ab.has_flag(ability_flag::RECEIVER)
                && !o_ab.has_flag(ability_flag::STANCE_CHANGE)
                && !o_ab.has_flag(ability_flag::SHIELDS_DOWN)
                && !o_ab.has_flag(ability_flag::ICE_FACE)
                && !o_ab.has_flag(ability_flag::GULP_MISSILE)
                && !o_ab.has_flag(ability_flag::HUNGER_SWITCH)
            {
                cands.push(o_ab.id_hash);
            }
        }
        if !cands.is_empty() {
            let prob = 1.0 / (cands.len() as f64);
            let mut out = Vec::with_capacity(cands.len());
            let mut branch_opt = Some(branch);
            for (ci, &ab_hash) in cands.iter().enumerate() {
                let mut child = if ci + 1 == cands.len() {
                    branch_opt.take().unwrap()
                } else {
                    branch_opt.as_ref().unwrap().clone()
                };
                child.scale_probability(prob);
                child.state.sides[side_idx].pokemon[poke_idx].ability_override_hash = ab_hash;
                trigger_entry_abilities(ctx, &mut child, side_idx, poke_idx, scratch);
                out.push(child);
            }
            return out;
        }
    }
    trigger_entry_abilities(ctx, &mut branch, side_idx, poke_idx, scratch);
    vec![branch]
}

/// Resets boosts & volatiles and applies switch-out abilities (Natural Cure, Regenerator).
pub fn on_switch_out(
    ctx: &StaticContext,
    branch: &mut WorkingBranch,
    side_idx: usize,
    poke_idx: usize,
    scratch: &mut TurnScratch,
) {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    if let Some(sl) = slot_of_poke(&branch.state, side_idx, poke_idx) {
        branch.transient[side_idx].slots[sl] = SlotTurnTransient::default();
    }

    let p = &mut branch.state.sides[side_idx].pokemon[poke_idx];
    let ab = *active_ability_spec_ctx(ctx, sp, p);
    let ab_active = p.ability_active && !p.gastro_acid;
    let was_fainted = p.fainted;

    // Preserve persistent cross-switch fields while resetting all boosts and volatiles.
    let saved_hp = p.hp;
    let saved_hp_dist = p.hp_dist.take();
    let saved_pp_len = p.pp_len;
    let saved_pp = p.pp;
    let saved_status = p.status;
    let saved_status_turns = p.status_turns;
    let saved_item_active = p.item_active;
    let saved_item_override_kind = p.item_override_kind;
    let saved_item_override_hash = p.item_override_hash;
    let saved_last_item = p.last_item_id_hash;
    let saved_ate_berry = p.ate_berry;
    let saved_ability_used = p.ability_used;
    let saved_mega = p.mega_evolved;
    let saved_forme = p.forme_idx;
    let saved_bond = p.bond_triggered;
    let saved_disguise = p.disguise_busted;
    let saved_times_attacked = p.times_attacked;

    *p = PokemonState {
        hp: saved_hp,
        hp_dist: saved_hp_dist,
        fainted: was_fainted,
        pp_len: saved_pp_len,
        pp: saved_pp,
        status: saved_status,
        status_turns: saved_status_turns,
        item_active: saved_item_active,
        item_override_kind: saved_item_override_kind,
        item_override_hash: saved_item_override_hash,
        last_item_id_hash: saved_last_item,
        ate_berry: saved_ate_berry,
        ability_active: sp.ability_spec.id_hash != 0
            || (saved_mega
                && sp
                    .mega_forme
                    .as_ref()
                    .map(|m| m.ability_spec.id_hash != 0)
                    .unwrap_or(false)),
        ability_used: saved_ability_used,
        mega_evolved: saved_mega,
        forme_idx: saved_forme,
        bond_triggered: saved_bond,
        disguise_busted: saved_disguise,
        times_attacked: saved_times_attacked,
        ..PokemonState::default()
    };

    if ab_active && !was_fainted {
        if ab.has_flag(ability_flag::NATURAL_CURE) {
            p.status = StatusId::None;
            p.status_turns = 0;
        }
        if ab.has_flag(ability_flag::REGENERATOR) {
            apply_heal_to_hp(p, sp.max_hp, (sp.max_hp / 3).max(1), scratch);
        }
    }
}

/// Triggers switch-in / Mega-entry abilities (Weather, Terrain, Intimidate, Hospitality, etc.).
pub fn trigger_entry_abilities(
    ctx: &StaticContext,
    branch: &mut WorkingBranch,
    side_idx: usize,
    poke_idx: usize,
    scratch: &mut TurnScratch,
) {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let p_ref = &branch.state.sides[side_idx].pokemon[poke_idx];
    if p_ref.fainted || !p_ref.ability_active || p_ref.gastro_acid {
        return;
    }
    let ab = *active_ability_spec_ctx(ctx, sp, p_ref);
    let opp_side = 1 - side_idx;

    if ab.sets_weather != WeatherId::None {
        set_weather(ctx, &mut branch.state, ab.sets_weather, side_idx, poke_idx);
    }
    if ab.sets_terrain != TerrainId::None {
        set_terrain(
            ctx,
            &mut branch.state,
            ab.sets_terrain,
            side_idx,
            poke_idx,
            scratch,
        );
    }
    if ab.has_flag(ability_flag::CURES_BURN_ON_START)
        && branch.state.sides[side_idx].pokemon[poke_idx].status == StatusId::Brn
    {
        let pm = &mut branch.state.sides[side_idx].pokemon[poke_idx];
        pm.status = StatusId::None;
        pm.status_turns = 0;
    }
    if ab.has_flag(ability_flag::SLOW_START) {
        branch.state.sides[side_idx].pokemon[poke_idx].slow_start_turns = 5;
    }
    if ab.embody_aspect_stat < 7 {
        apply_stat_boost(
            ctx,
            branch,
            side_idx,
            poke_idx,
            ab.embody_aspect_stat as usize,
            1,
            false,
            false,
            None,
            true,
            scratch,
        );
    }
    if ab.has_flag(ability_flag::DOWNLOAD) {
        let (mut total_def, mut total_spd) = (0i64, 0i64);
        let wr = branch.state.field.wonder_room_turns > 0;
        let opp_len = (branch.state.sides[opp_side].active_len as usize).min(2);
        for sl in 0..opp_len {
            let o_idx = branch.state.sides[opp_side].active[sl];
            if o_idx < 0 {
                continue;
            }
            let oui = o_idx as usize;
            let op = &branch.state.sides[opp_side].pokemon[oui];
            if op.fainted {
                continue;
            }
            let os = active_stats(&ctx.sides[opp_side].team[oui], op);
            total_def += apply_boost_to_stat(if wr { os.spd } else { os.def }, op.boosts[1]);
            total_spd += apply_boost_to_stat(if wr { os.def } else { os.spd }, op.boosts[3]);
        }
        if total_def > 0 && total_def >= total_spd {
            apply_stat_boost(
                ctx, branch, side_idx, poke_idx, 2, 1, false, false, None, true, scratch,
            );
        } else if total_spd > 0 {
            apply_stat_boost(
                ctx, branch, side_idx, poke_idx, 0, 1, false, false, None, true, scratch,
            );
        }
    }
    if ab.has_flag(ability_flag::SCREEN_CLEANER) {
        for s in 0..2 {
            branch.state.sides[s].reflect_turns = 0;
            branch.state.sides[s].light_screen_turns = 0;
            branch.state.sides[s].aurora_veil_turns = 0;
        }
    }
    if ab.has_flag(ability_flag::CURIOUS_MEDICINE) && ctx.game_type == GameType::Doubles {
        let my_len = (branch.state.sides[side_idx].active_len as usize).min(2);
        let my_active = branch.state.sides[side_idx].active;
        for &a_idx in my_active.iter().take(my_len) {
            if a_idx >= 0 && a_idx as usize != poke_idx {
                let aui = a_idx as usize;
                if !branch.state.sides[side_idx].pokemon[aui].fainted {
                    branch.state.sides[side_idx].pokemon[aui].boosts = [0; 7];
                }
            }
        }
    }
    if ab.has_flag(ability_flag::HOSPITALITY) && ctx.game_type == GameType::Doubles {
        let my_len = (branch.state.sides[side_idx].active_len as usize).min(2);
        let my_active = branch.state.sides[side_idx].active;
        for &a_idx in my_active.iter().take(my_len) {
            if a_idx >= 0 && a_idx as usize != poke_idx {
                let aui = a_idx as usize;
                if !branch.state.sides[side_idx].pokemon[aui].fainted {
                    let ally_max = ctx.sides[side_idx].team[aui].max_hp;
                    apply_heal_to_hp(
                        &mut branch.state.sides[side_idx].pokemon[aui],
                        ally_max,
                        (ally_max / 4).max(1),
                        scratch,
                    );
                }
            }
        }
    }
    if ab.has_flag(ability_flag::SUPERSWEET_SYRUP)
        && !branch.state.sides[side_idx].pokemon[poke_idx].ability_used
    {
        branch.state.sides[side_idx].pokemon[poke_idx].ability_used = true;
        let opp_len = (branch.state.sides[opp_side].active_len as usize).min(2);
        let opp_active = branch.state.sides[opp_side].active;
        for &o_idx in opp_active.iter().take(opp_len) {
            if o_idx < 0 {
                continue;
            }
            let oui = o_idx as usize;
            let op = &branch.state.sides[opp_side].pokemon[oui];
            if !op.fainted && op.substitute_hp == 0 {
                apply_stat_boost(
                    ctx,
                    branch,
                    opp_side,
                    oui,
                    6,
                    -1,
                    true,
                    false,
                    Some((side_idx, poke_idx)),
                    true,
                    scratch,
                );
            }
        }
    }
    if ab.has_flag(ability_flag::INTIMIDATE) {
        let opp_len = (branch.state.sides[opp_side].active_len as usize).min(2);
        let opp_active = branch.state.sides[opp_side].active;
        for &o_idx in opp_active.iter().take(opp_len) {
            if o_idx < 0 {
                continue;
            }
            let oui = o_idx as usize;
            let opp_sp = &ctx.sides[opp_side].team[oui];
            let (fainted, sub_hp, opp_ab, opp_ab_active, has_orb, prev_atk) = {
                let op = &branch.state.sides[opp_side].pokemon[oui];
                (
                    op.fainted,
                    op.substitute_hp,
                    *active_ability_spec_ctx(ctx, opp_sp, op),
                    op.ability_active && !op.gastro_acid,
                    is_item_effect_active(&branch.state, opp_sp, op)
                        && active_item_spec(opp_sp, op).archetype == ItemArchetype::AdrenalineOrb,
                    op.boosts[0],
                )
            };
            if fainted || sub_hp > 0 {
                continue;
            }
            let mut adrenaline_blocked = false;
            if opp_ab_active && opp_ab.has_flag(ability_flag::GUARD_DOG) {
                adrenaline_blocked = prev_atk >= 6;
                apply_stat_boost(
                    ctx, branch, opp_side, oui, 0, 1, false, false, None, true, scratch,
                );
            } else if opp_ab_active
                && (opp_ab.has_flag(ability_flag::INNER_FOCUS)
                    || opp_ab.has_flag(ability_flag::OBLIVIOUS)
                    || opp_ab.has_flag(ability_flag::OWN_TEMPO)
                    || opp_ab.has_flag(ability_flag::SCRAPPY))
            {
                // Blocked by ability -> Adrenaline Orb still triggers.
            } else {
                let would_drop = !(opp_ab_active && opp_ab.has_flag(ability_flag::CONTRARY));
                let opp_types =
                    active_types(opp_sp, &branch.state.sides[opp_side].pokemon[oui], false);
                let blocked = (has_type(opp_types, TypeId::Grass)
                    && side_has_active_ability_flag(
                        ctx,
                        &branch.state,
                        opp_side,
                        ability_flag::FLOWER_VEIL,
                    ))
                    || (opp_ab_active
                        && (opp_ab.has_flag(ability_flag::CLEAR_BODY)
                            || opp_ab.has_flag(ability_flag::HYPER_CUTTER)
                            || opp_ab.has_flag(ability_flag::MIRROR_ARMOR)));
                adrenaline_blocked = !blocked
                    && if would_drop {
                        prev_atk <= -6
                    } else {
                        prev_atk >= 6
                    };
                apply_stat_boost(
                    ctx,
                    branch,
                    opp_side,
                    oui,
                    0,
                    -1,
                    true,
                    false,
                    Some((side_idx, poke_idx)),
                    true,
                    scratch,
                );
                if opp_ab_active && opp_ab.has_flag(ability_flag::RATTLED) {
                    apply_stat_boost(
                        ctx, branch, opp_side, oui, 4, 1, false, false, None, true, scratch,
                    );
                }
            }
            if has_orb
                && !adrenaline_blocked
                && branch.state.sides[opp_side].pokemon[oui].boosts[4] < 6
            {
                consume_item(ctx, &mut branch.state, opp_side, oui, false, scratch);
                apply_stat_boost(
                    ctx, branch, opp_side, oui, 4, 1, false, false, None, true, scratch,
                );
            }
        }
    }
    maybe_trigger_terrain_seed(ctx, &mut branch.state, side_idx, poke_idx, scratch);
}

/// Executes a switch-in for `(side_idx, slot) -> bench_index` across a batch of branches,
/// applying switch-out cleanup, Baton Pass/Shed Tail, Healing Wish, entry hazards, and abilities.
pub fn perform_switch_in(
    ctx: &StaticContext,
    batch: Vec<WorkingBranch>,
    side_idx: usize,
    slot: usize,
    bench_index: usize,
    switch_meta: Option<&PendingSwitchSlot>,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    let mut next_batch = Vec::with_capacity(batch.len());
    let sp = &ctx.sides[side_idx].team[bench_index];
    let batch = if batch
        .iter()
        .any(|b| b.state.sides[side_idx].healing_wish[slot])
    {
        crate::engine::branch::expand_slot_hp(batch, side_idx, bench_index)
    } else {
        batch
    };

    for mut ab in batch {
        if let Some(meta) = switch_meta {
            if meta.revive {
                let target = &mut ab.state.sides[side_idx].pokemon[bench_index];
                if target.fainted {
                    target.fainted = false;
                    target.hp = (sp.max_hp / 2).max(1);
                    target.hp_dist = None;
                    target.status = StatusId::None;
                    target.status_turns = 0;
                }
                next_batch.push(ab);
                continue;
            }
        }

        ab.remaining_actions
            .retain(|ra| !(ra.side as usize == side_idx && ra.slot as usize == slot));

        let prev_idx = ab.state.sides[side_idx].active[slot];
        let baton_copy: Option<PokemonState> = if switch_meta.map(|m| m.baton_pass).unwrap_or(false)
            && prev_idx >= 0
            && prev_idx as usize != bench_index
        {
            Some(ab.state.sides[side_idx].pokemon[prev_idx as usize].clone())
        } else {
            None
        };

        if prev_idx >= 0 && prev_idx as usize != bench_index {
            on_switch_out(ctx, &mut ab, side_idx, prev_idx as usize, scratch);
        }

        ab.state.sides[side_idx].active[slot] = bench_index as i8;
        ab.transient[side_idx].slots[slot] = SlotTurnTransient {
            switched_in_this_turn: true,
            ..SlotTurnTransient::default()
        };
        {
            let inc = &mut ab.state.sides[side_idx].pokemon[bench_index];
            inc.active_turns = 0;
            if let Some(prev) = baton_copy {
                inc.boosts = prev.boosts;
                inc.substitute_hp = prev.substitute_hp;
                inc.leech_seed_slot = prev.leech_seed_slot;
                inc.focus_energy = prev.focus_energy;
                inc.magnet_rise_turns = prev.magnet_rise_turns;
                inc.aqua_ring = prev.aqua_ring;
                inc.ingrain = prev.ingrain;
                inc.power_trick = prev.power_trick;
                inc.perish_turns = prev.perish_turns;
                inc.confusion_turns = prev.confusion_turns;
                inc.trapped = prev.trapped;
                if prev.gastro_acid {
                    inc.gastro_acid = true;
                    inc.ability_active = false;
                }
            }
            if let Some(meta) = switch_meta {
                if meta.shed_tail_hp > 0 {
                    inc.substitute_hp = meta.shed_tail_hp;
                }
            }
        }

        if ab.state.sides[side_idx].healing_wish[slot] {
            let inc = &mut ab.state.sides[side_idx].pokemon[bench_index];
            if !inc.fainted && (inc.hp < sp.max_hp || inc.status != StatusId::None) {
                inc.hp = sp.max_hp;
                inc.hp_dist = None;
                inc.status = StatusId::None;
                inc.status_turns = 0;
                ab.state.sides[side_idx].healing_wish[slot] = false;
            }
        }

        let grounded = is_grounded(
            sp,
            &ab.state.sides[side_idx].pokemon[bench_index],
            false,
            &ab.state,
        );
        let mut branches = vec![ab];

        // 1. Stealth Rock
        if branches[0].state.sides[side_idx].stealth_rock
            && !branches[0].state.sides[side_idx].pokemon[bench_index].fainted
        {
            let types = active_types(
                sp,
                &branches[0].state.sides[side_idx].pokemon[bench_index],
                false,
            );
            let (immune, eff_mod) =
                type_effectiveness(ctx, TypeId::Rock, types, false, MoveSpecialKind::Standard);
            if !immune {
                let scale = 2.0f64.powi(eff_mod as i32);
                let sr_dmg = (((sp.max_hp as f64) * scale / 8.0).trunc() as u16).max(1);
                let mut after_sr = Vec::with_capacity(branches.len());
                for b in branches {
                    after_sr.extend(apply_fixed_damage_with_thresholds(
                        ctx,
                        b,
                        side_idx,
                        bench_index,
                        sr_dmg,
                        true,
                        true,
                        scratch,
                    ));
                }
                branches = after_sr;
            }
        }

        // 2. Spikes (grounded only: 1/8, 1/6, 1/4)
        let spikes = branches[0].state.sides[side_idx].spikes;
        if spikes > 0 && grounded {
            let denom: u16 = match spikes {
                1 => 8,
                2 => 6,
                _ => 4,
            };
            let spk_dmg = (sp.max_hp / denom).max(1);
            let mut after_spk = Vec::with_capacity(branches.len());
            for b in branches {
                if !b.state.sides[side_idx].pokemon[bench_index].fainted {
                    after_spk.extend(apply_fixed_damage_with_thresholds(
                        ctx,
                        b,
                        side_idx,
                        bench_index,
                        spk_dmg,
                        true,
                        true,
                        scratch,
                    ));
                } else {
                    after_spk.push(b);
                }
            }
            branches = after_spk;
        }

        // 3. Toxic Spikes, Sticky Web, Entry Abilities
        for mut b in branches {
            if b.state.sides[side_idx].pokemon[bench_index].fainted {
                next_batch.push(b);
                continue;
            }
            let inc_types = active_types(sp, &b.state.sides[side_idx].pokemon[bench_index], false);
            if b.state.sides[side_idx].toxic_spikes > 0 && grounded {
                if has_type(inc_types, TypeId::Poison) {
                    b.state.sides[side_idx].toxic_spikes = 0;
                } else if !has_type(inc_types, TypeId::Steel)
                    && b.state.sides[side_idx].pokemon[bench_index].status == StatusId::None
                {
                    let st = if b.state.sides[side_idx].toxic_spikes >= 2 {
                        StatusId::Tox
                    } else {
                        StatusId::Psn
                    };
                    if can_apply_status(ctx, &b.state, side_idx, bench_index, st, true, false, true)
                    {
                        let inc = &mut b.state.sides[side_idx].pokemon[bench_index];
                        inc.status = st;
                        inc.status_turns = 0;
                        maybe_trigger_status_berry(
                            ctx,
                            &mut b.state,
                            side_idx,
                            bench_index,
                            scratch,
                        );
                    }
                }
            }
            if b.state.sides[side_idx].sticky_web && grounded {
                apply_stat_boost(
                    ctx,
                    &mut b,
                    side_idx,
                    bench_index,
                    4,
                    -1,
                    true,
                    false,
                    None,
                    true,
                    scratch,
                );
            }
            next_batch.extend(trigger_entry_abilities_branching(
                ctx,
                b,
                side_idx,
                bench_index,
                scratch,
            ));
        }
    }

    merge_active_branches(ctx, next_batch, scratch)
}
