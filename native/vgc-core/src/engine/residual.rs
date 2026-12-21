//! Exact End-of-Turn residual pipeline matching `runEndOfTurn` in `src/engine/turn.ts`.

use smallvec::SmallVec;

use crate::context::{
    ability_flag, id_hash, ItemArchetype, StaticContext, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::engine::actions::{check_ended, legal_bench_switches};
use crate::engine::berries;
use crate::engine::branch::{
    apply_damage_rolls_to_hp, apply_heal_to_hp, is_unnerved, split_branch_by_threshold,
    HpThreshold, TransientSide, WorkingBranch,
};
use crate::engine::damage::{
    active_ability_spec_ctx, active_item_spec, active_types, effective_field_weather,
    get_or_compute_damage_rolls, has_type, is_grounded, is_item_effect_active, DamageRollOptions,
};
use crate::engine::effects::{
    apply_fixed_damage_with_thresholds, apply_stat_boost, can_apply_status, can_apply_status_ext,
    consume_item, maybe_trigger_sitrus, maybe_trigger_status_berry,
};
use crate::engine::speed::sorted_active_slots_desc;
use crate::state::{BattlePhase, PendingSwitchSlot, TurnScratch};

#[inline]
fn indirect_chip(
    ctx: &StaticContext,
    b: WorkingBranch,
    side: usize,
    poke: usize,
    dmg: u16,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    apply_fixed_damage_with_thresholds(
        ctx,
        b,
        side,
        poke,
        dmg,
        !berries::enabled(ctx),
        true,
        scratch,
    )
}

/// Inflicts a status condition with exact Sleep duration branching per `ctx.ruleset.sleep_durations`,
/// Freeze max turns, immediate Status Berry consumption, and Synchronize reflection.
#[allow(clippy::too_many_arguments)]
pub fn inflict_status_branching(
    ctx: &StaticContext,
    branch: WorkingBranch,
    side_idx: usize,
    poke_idx: usize,
    status: StatusId,
    from_opponent: bool,
    mold_breaker: bool,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    inflict_status_ext(
        ctx,
        branch,
        side_idx,
        poke_idx,
        status,
        mold_breaker,
        None,
        from_opponent,
        false,
        scratch,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn inflict_status_ext(
    ctx: &StaticContext,
    mut branch: WorkingBranch,
    side_idx: usize,
    poke_idx: usize,
    status: StatusId,
    mold_breaker: bool,
    source: Option<(usize, usize)>,
    from_opponent_default: bool,
    corrosion: bool,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    let from_opp = source
        .map(|(s, _)| s != side_idx)
        .unwrap_or(from_opponent_default);
    if !can_apply_status_ext(
        ctx,
        &branch.state,
        side_idx,
        poke_idx,
        status,
        from_opp,
        mold_breaker,
        corrosion,
        true,
    ) {
        return vec![branch];
    }

    let sp = &ctx.sides[side_idx].team[poke_idx];
    if status == StatusId::Slp {
        let p = &branch.state.sides[side_idx].pokemon[poke_idx];
        let it = active_item_spec(sp, p);
        let will_cure = is_item_effect_active(&branch.state, sp, p)
            && !is_unnerved(ctx, &branch.state, side_idx)
            && it.archetype == ItemArchetype::StatusBerry
            && (it.cures_status == 7 || it.cures_status == StatusId::Slp as u8);
        if will_cure {
            consume_item(ctx, &mut branch.state, side_idx, poke_idx, true, scratch);
            return vec![branch];
        }
        let count = (ctx.ruleset.sleep_duration_count as usize).min(4);
        if count <= 1 {
            let dur = if count == 1 {
                ctx.ruleset.sleep_durations[0].0
            } else {
                2
            };
            let pk = &mut branch.state.sides[side_idx].pokemon[poke_idx];
            pk.status = StatusId::Slp;
            pk.status_turns = dur;
            return vec![branch];
        }
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let (dur, p_dur) = ctx.ruleset.sleep_durations[i];
            if p_dur <= 0.0 {
                continue;
            }
            let mut b = branch.clone();
            b.scale_probability(p_dur);
            let pk = &mut b.state.sides[side_idx].pokemon[poke_idx];
            pk.status = StatusId::Slp;
            pk.status_turns = dur;
            out.push(b);
        }
        return if out.is_empty() { vec![branch] } else { out };
    }

    let ab = *active_ability_spec_ctx(ctx, sp, &branch.state.sides[side_idx].pokemon[poke_idx]);
    let ab_active = branch.state.sides[side_idx].pokemon[poke_idx].ability_active
        && !branch.state.sides[side_idx].pokemon[poke_idx].gastro_acid;
    {
        let p = &mut branch.state.sides[side_idx].pokemon[poke_idx];
        p.status = status;
        p.status_turns = if status == StatusId::Frz {
            ctx.ruleset.freeze_max_turns
        } else {
            0
        };
    }
    maybe_trigger_status_berry(ctx, &mut branch.state, side_idx, poke_idx, scratch);

    if from_opp
        && ab_active
        && ab.has_flag(ability_flag::SYNCHRONIZE)
        && matches!(
            status,
            StatusId::Brn | StatusId::Par | StatusId::Psn | StatusId::Tox
        )
    {
        if let Some((src_side, src_idx)) = source {
            return inflict_status_ext(
                ctx, branch, src_side, src_idx, status, false, None, true, false, scratch,
            );
        }
    }
    vec![branch]
}

/// Inflicts Confusion with uniform 2..=5 turn duration branching (0.25 each) and Status Berry cure.
pub fn inflict_confusion_branching(
    ctx: &StaticContext,
    branch: WorkingBranch,
    side_idx: usize,
    poke_idx: usize,
    from_opponent: bool,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    inflict_confusion_ext(
        ctx,
        branch,
        side_idx,
        poke_idx,
        from_opponent,
        false,
        scratch,
    )
}

pub fn inflict_confusion_ext(
    ctx: &StaticContext,
    branch: WorkingBranch,
    side_idx: usize,
    poke_idx: usize,
    from_opponent: bool,
    mold_breaker: bool,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let p = &branch.state.sides[side_idx].pokemon[poke_idx];
    if p.fainted
        || p.confusion_turns > 0
        || (from_opponent && branch.state.sides[side_idx].safeguard_turns > 0)
        || (p.ability_active
            && !p.gastro_acid
            && !mold_breaker
            && active_ability_spec_ctx(ctx, sp, p).has_flag(ability_flag::OWN_TEMPO))
        || (is_grounded(sp, p, false, &branch.state)
            && branch.state.field.terrain == TerrainId::Misty)
    {
        return vec![branch];
    }

    let mut out = Vec::with_capacity(4);
    for dur in 2u8..=5u8 {
        let mut b = branch.clone();
        b.scale_probability(0.25);
        b.state.sides[side_idx].pokemon[poke_idx].confusion_turns = dur;
        maybe_trigger_status_berry(ctx, &mut b.state, side_idx, poke_idx, scratch);
        out.push(b);
    }
    out
}

/// Runs the complete End-of-Turn residual pipeline across a batch of completed branches.
pub fn run_end_of_turn(
    ctx: &StaticContext,
    states: Vec<WorkingBranch>,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    let mut out = Vec::with_capacity(states.len());
    let mut branches: Vec<WorkingBranch> = Vec::with_capacity(2);
    let mut next: Vec<WorkingBranch> = Vec::with_capacity(2);

    for mut ws in states {
        if matches!(ws.state.phase, BattlePhase::Ended { .. }) || check_ended(&mut ws.state, None) {
            out.push(ws);
            continue;
        }

        let active_slots = sorted_active_slots_desc(ctx, &ws.state);
        ws.remaining_actions.clear();
        branches.clear();
        branches.push(ws);

        // 1. Weather residual (Sandstorm 1/16, Dry Skin, Rain Dish, Ice Body, Solar Power)
        if branches[0].state.field.weather != WeatherId::None {
            for entry in &active_slots {
                let sp = &ctx.sides[entry.side].team[entry.poke_idx];
                next.clear();
                for mut b in branches.drain(..) {
                    let w = effective_field_weather(ctx, &b.state);
                    let p = &b.state.sides[entry.side].pokemon[entry.poke_idx];
                    if p.fainted {
                        next.push(b);
                        continue;
                    }
                    let ab = *active_ability_spec_ctx(ctx, sp, p);
                    let ab_active = p.ability_active && !p.gastro_acid;
                    match w {
                        WeatherId::Sand => {
                            let types = active_types(
                                sp,
                                p,
                                b.transient[entry.side].slots[entry.slot].roosted,
                            );
                            let immune = has_type(types, TypeId::Rock)
                                || has_type(types, TypeId::Ground)
                                || has_type(types, TypeId::Steel)
                                || (ab_active
                                    && (ab.has_flag(ability_flag::OVERCOAT)
                                        || ab.has_flag(ability_flag::MAGIC_GUARD)
                                        || ab.has_flag(ability_flag::SAND_FORCE)
                                        || ab.speed_double_weather == WeatherId::Sand
                                        || ab.evasion_weather == WeatherId::Sand))
                                || (is_item_effect_active(&b.state, sp, p)
                                    && active_item_spec(sp, p).archetype
                                        == ItemArchetype::SafetyGoggles);
                            if !immune {
                                next.extend(indirect_chip(
                                    ctx,
                                    b,
                                    entry.side,
                                    entry.poke_idx,
                                    (sp.max_hp / 16).max(1),
                                    scratch,
                                ));
                                continue;
                            }
                        }
                        WeatherId::Rain if ab_active => {
                            let heal = if ab.has_flag(ability_flag::DRY_SKIN) {
                                (sp.max_hp / 8).max(1)
                            } else if ab.has_flag(ability_flag::RAIN_DISH) {
                                (sp.max_hp / 16).max(1)
                            } else {
                                0
                            };
                            if heal > 0 {
                                apply_heal_to_hp(
                                    &mut b.state.sides[entry.side].pokemon[entry.poke_idx],
                                    sp.max_hp,
                                    heal,
                                    scratch,
                                );
                            }
                        }
                        WeatherId::Snow if ab_active && ab.has_flag(ability_flag::ICE_BODY) => {
                            apply_heal_to_hp(
                                &mut b.state.sides[entry.side].pokemon[entry.poke_idx],
                                sp.max_hp,
                                (sp.max_hp / 16).max(1),
                                scratch,
                            );
                        }
                        WeatherId::Sun
                            if ab_active
                                && (ab.has_flag(ability_flag::SOLAR_POWER)
                                    || ab.has_flag(ability_flag::DRY_SKIN)) =>
                        {
                            next.extend(indirect_chip(
                                ctx,
                                b,
                                entry.side,
                                entry.poke_idx,
                                (sp.max_hp / 8).max(1),
                                scratch,
                            ));
                            continue;
                        }
                        _ => {}
                    }
                    next.push(b);
                }
                std::mem::swap(&mut branches, &mut next);
            }
            // Weather has its own Update before terrain recovery.
            if berries::enabled(ctx) {
                berries::update(ctx, &mut branches, scratch);
            }
        }

        // 2. Wish & Future Sight / Doom Desire slot conditions
        for s in 0..2 {
            for sl in 0..(ctx.active_count as usize).min(2) {
                for b in &mut branches {
                    if b.state.sides[s].wish_turns[sl] > 0 {
                        b.state.sides[s].wish_turns[sl] -= 1;
                        if b.state.sides[s].wish_turns[sl] == 0 {
                            let idx = b.state.sides[s].active[sl];
                            let heal_hp = b.state.sides[s].wish_hp[sl];
                            if idx >= 0 && !b.state.sides[s].pokemon[idx as usize].fainted {
                                let ui = idx as usize;
                                apply_heal_to_hp(
                                    &mut b.state.sides[s].pokemon[ui],
                                    ctx.sides[s].team[ui].max_hp,
                                    heal_hp,
                                    scratch,
                                );
                            }
                            b.state.sides[s].wish_hp[sl] = 0;
                        }
                    }
                }

                if branches
                    .iter()
                    .any(|b| b.state.sides[s].future_moves[sl].is_some())
                {
                    next.clear();
                    for mut b in branches.drain(..) {
                        let triggered = b.state.sides[s].future_moves[sl]
                            .as_mut()
                            .map(|fm| {
                                fm.turns = fm.turns.saturating_sub(1);
                                fm.turns == 0
                            })
                            .unwrap_or(false);
                        if triggered {
                            let fm = b.state.sides[s].future_moves[sl].take().unwrap();
                            let t_idx = b.state.sides[s].active[sl];
                            if t_idx >= 0 && !b.state.sides[s].pokemon[t_idx as usize].fainted {
                                let tui = t_idx as usize;
                                let (src_side, src_idx) =
                                    (fm.source_side as usize, fm.source_idx as usize);
                                if let Some(fm_move) = ctx.sides[src_side].team[src_idx]
                                    .moves
                                    .iter()
                                    .find(|m| m.id_hash == fm.move_id_hash)
                                {
                                    let roll_res = get_or_compute_damage_rolls(
                                        &mut scratch.damage_cache,
                                        ctx,
                                        &b.state,
                                        &b.transient,
                                        src_side,
                                        src_idx,
                                        s,
                                        tui,
                                        fm_move,
                                        DamageRollOptions::default(),
                                    );
                                    if !roll_res.immune {
                                        apply_damage_rolls_to_hp(
                                            &mut b.state.sides[s].pokemon[tui],
                                            &roll_res.rolls,
                                            0,
                                            scratch,
                                        );
                                        let max_hp = ctx.sides[s].team[tui].max_hp;
                                        let ko_split = split_branch_by_threshold(
                                            b,
                                            s,
                                            tui,
                                            max_hp,
                                            HpThreshold::Ko,
                                            scratch,
                                        );
                                        if let Some(mut ko) = ko_split.matched {
                                            let pk = &mut ko.state.sides[s].pokemon[tui];
                                            pk.fainted = true;
                                            pk.hp = 0;
                                            pk.hp_dist = None;
                                            next.push(ko);
                                        }
                                        if let Some(alive) = ko_split.unmatched {
                                            next.extend(maybe_trigger_sitrus(
                                                ctx, alive, s, tui, scratch,
                                            ));
                                        }
                                        continue;
                                    }
                                }
                            }
                        }
                        next.push(b);
                    }
                    std::mem::swap(&mut branches, &mut next);
                }
            }
        }

        // 3. Grassy Terrain (1/16), Aqua Ring (1/16), Ingrain (1/16), Leftovers (1/16)
        for entry in &active_slots {
            let sp = &ctx.sides[entry.side].team[entry.poke_idx];
            let heal_amt = (sp.max_hp / 16).max(1);
            for b in &mut branches {
                let roosted = b.transient[entry.side].slots[entry.slot].roosted;
                let (fainted, aqua, ingrain, has_lefties, grounded) = {
                    let p = &b.state.sides[entry.side].pokemon[entry.poke_idx];
                    (
                        p.fainted,
                        p.aqua_ring,
                        p.ingrain,
                        is_item_effect_active(&b.state, sp, p)
                            && active_item_spec(sp, p).archetype == ItemArchetype::Leftovers,
                        b.state.field.terrain == TerrainId::Grassy
                            && is_grounded(sp, p, roosted, &b.state),
                    )
                };
                if fainted {
                    continue;
                }
                let pm = &mut b.state.sides[entry.side].pokemon[entry.poke_idx];
                if grounded {
                    apply_heal_to_hp(pm, sp.max_hp, heal_amt, scratch);
                }
                if aqua {
                    apply_heal_to_hp(pm, sp.max_hp, heal_amt, scratch);
                }
                if ingrain {
                    apply_heal_to_hp(pm, sp.max_hp, heal_amt, scratch);
                }
                if has_lefties {
                    apply_heal_to_hp(pm, sp.max_hp, heal_amt, scratch);
                }
            }
        }

        // 4. Leech Seed (1/8 drain; Magic Guard immune; Liquid Ooze damages recipient)
        for entry in &active_slots {
            if !branches.iter().any(|b| {
                let p = &b.state.sides[entry.side].pokemon[entry.poke_idx];
                !p.fainted && p.leech_seed_slot >= 0
            }) {
                continue;
            }
            let sp = &ctx.sides[entry.side].team[entry.poke_idx];
            let opp_side = 1 - entry.side;
            let dmg = (sp.max_hp / 8).max(1);
            next.clear();
            for b in branches.drain(..) {
                let p = &b.state.sides[entry.side].pokemon[entry.poke_idx];
                if p.fainted || p.leech_seed_slot < 0 {
                    next.push(b);
                    continue;
                }
                let rec_idx = b.state.sides[opp_side].active[(p.leech_seed_slot as usize).min(1)];
                if rec_idx < 0 || b.state.sides[opp_side].pokemon[rec_idx as usize].fainted {
                    next.push(b);
                    continue;
                }
                let ab = active_ability_spec_ctx(ctx, sp, p);
                let ab_active = p.ability_active && !p.gastro_acid;
                if ab_active && ab.has_flag(ability_flag::MAGIC_GUARD) {
                    next.push(b);
                    continue;
                }
                let liquid_ooze = ab_active && ab.has_flag(ability_flag::LIQUID_OOZE);
                let rec_ui = rec_idx as usize;
                for mut r in indirect_chip(ctx, b, entry.side, entry.poke_idx, dmg, scratch) {
                    if liquid_ooze {
                        next.extend(indirect_chip(ctx, r, opp_side, rec_ui, dmg, scratch));
                    } else {
                        apply_heal_to_hp(
                            &mut r.state.sides[opp_side].pokemon[rec_ui],
                            ctx.sides[opp_side].team[rec_ui].max_hp,
                            dmg,
                            scratch,
                        );
                        next.push(r);
                    }
                }
            }
            std::mem::swap(&mut branches, &mut next);
        }

        // 5. Burn / Poison / Toxic residual damage (or Poison Heal)
        for entry in &active_slots {
            if !branches.iter().any(|b| {
                let p = &b.state.sides[entry.side].pokemon[entry.poke_idx];
                !p.fainted && matches!(p.status, StatusId::Brn | StatusId::Psn | StatusId::Tox)
            }) {
                continue;
            }
            let sp = &ctx.sides[entry.side].team[entry.poke_idx];
            next.clear();
            for mut b in branches.drain(..) {
                let (fainted, status, ab_active, heatproof, poison_heal) = {
                    let p = &b.state.sides[entry.side].pokemon[entry.poke_idx];
                    let ab = active_ability_spec_ctx(ctx, sp, p);
                    (
                        p.fainted,
                        p.status,
                        p.ability_active && !p.gastro_acid,
                        ab.has_flag(ability_flag::HEATPROOF),
                        ab.has_flag(ability_flag::POISON_HEAL),
                    )
                };
                if fainted {
                    next.push(b);
                    continue;
                }
                match status {
                    StatusId::Brn => {
                        let dmg = (sp.max_hp / if ab_active && heatproof { 32 } else { 16 }).max(1);
                        next.extend(indirect_chip(
                            ctx,
                            b,
                            entry.side,
                            entry.poke_idx,
                            dmg,
                            scratch,
                        ));
                    }
                    StatusId::Psn | StatusId::Tox if ab_active && poison_heal => {
                        apply_heal_to_hp(
                            &mut b.state.sides[entry.side].pokemon[entry.poke_idx],
                            sp.max_hp,
                            (sp.max_hp / 8).max(1),
                            scratch,
                        );
                        next.push(b);
                    }
                    StatusId::Psn => {
                        next.extend(indirect_chip(
                            ctx,
                            b,
                            entry.side,
                            entry.poke_idx,
                            (sp.max_hp / 8).max(1),
                            scratch,
                        ));
                    }
                    StatusId::Tox => {
                        let pm = &mut b.state.sides[entry.side].pokemon[entry.poke_idx];
                        pm.status_turns = (pm.status_turns.saturating_add(1)).min(15);
                        let dmg =
                            (((sp.max_hp as u32) * (pm.status_turns as u32)) / 16).max(1) as u16;
                        next.extend(indirect_chip(
                            ctx,
                            b,
                            entry.side,
                            entry.poke_idx,
                            dmg,
                            scratch,
                        ));
                    }
                    _ => next.push(b),
                }
            }
            std::mem::swap(&mut branches, &mut next);
        }

        // 6. Curse (1/4), Partial Trap (1/8), Octolock, Syrup Bomb, Perish Song, Yawn
        for entry in &active_slots {
            if !branches.iter().any(|b| {
                let p = &b.state.sides[entry.side].pokemon[entry.poke_idx];
                !p.fainted
                    && (p.cursed
                        || p.partial_trap_turns > 0
                        || (p.octolock_side >= 0 && p.octolock_slot >= 0)
                        || p.syrup_bomb_turns > 0
                        || p.perish_turns > 0
                        || p.yawn_turns > 0)
            }) {
                continue;
            }
            let sp = &ctx.sides[entry.side].team[entry.poke_idx];
            next.clear();
            for b in branches.drain(..) {
                let cur_list = if !b.state.sides[entry.side].pokemon[entry.poke_idx].fainted
                    && b.state.sides[entry.side].pokemon[entry.poke_idx].cursed
                {
                    indirect_chip(
                        ctx,
                        b,
                        entry.side,
                        entry.poke_idx,
                        (sp.max_hp / 4).max(1),
                        scratch,
                    )
                } else {
                    vec![b]
                };

                let mut after_pt = Vec::with_capacity(cur_list.len());
                for mut br in cur_list {
                    let pt = br.state.sides[entry.side].pokemon[entry.poke_idx].partial_trap_turns;
                    if !br.state.sides[entry.side].pokemon[entry.poke_idx].fainted && pt > 0 {
                        br.state.sides[entry.side].pokemon[entry.poke_idx].partial_trap_turns =
                            pt - 1;
                        after_pt.extend(indirect_chip(
                            ctx,
                            br,
                            entry.side,
                            entry.poke_idx,
                            (sp.max_hp / 8).max(1),
                            scratch,
                        ));
                    } else {
                        after_pt.push(br);
                    }
                }

                for mut br in after_pt {
                    if br.state.sides[entry.side].pokemon[entry.poke_idx].fainted {
                        next.push(br);
                        continue;
                    }
                    let (os, osl) = (
                        br.state.sides[entry.side].pokemon[entry.poke_idx].octolock_side,
                        br.state.sides[entry.side].pokemon[entry.poke_idx].octolock_slot,
                    );
                    if os >= 0 && osl >= 0 {
                        let src_idx = br.state.sides[os as usize].active[osl as usize];
                        if src_idx >= 0
                            && !br.state.sides[os as usize].pokemon[src_idx as usize].fainted
                        {
                            let src = Some((os as usize, src_idx as usize));
                            apply_stat_boost(
                                ctx,
                                &mut br,
                                entry.side,
                                entry.poke_idx,
                                1,
                                -1,
                                true,
                                false,
                                src,
                                true,
                                scratch,
                            );
                            apply_stat_boost(
                                ctx,
                                &mut br,
                                entry.side,
                                entry.poke_idx,
                                3,
                                -1,
                                true,
                                false,
                                src,
                                true,
                                scratch,
                            );
                        } else {
                            let p = &mut br.state.sides[entry.side].pokemon[entry.poke_idx];
                            p.octolock_side = -1;
                            p.octolock_slot = -1;
                        }
                    }
                    if br.state.sides[entry.side].pokemon[entry.poke_idx].syrup_bomb_turns > 0 {
                        apply_stat_boost(
                            ctx,
                            &mut br,
                            entry.side,
                            entry.poke_idx,
                            4,
                            -1,
                            true,
                            false,
                            None,
                            true,
                            scratch,
                        );
                        br.state.sides[entry.side].pokemon[entry.poke_idx].syrup_bomb_turns -= 1;
                    }
                    if br.state.sides[entry.side].pokemon[entry.poke_idx].perish_turns > 0 {
                        let p = &mut br.state.sides[entry.side].pokemon[entry.poke_idx];
                        p.perish_turns -= 1;
                        if p.perish_turns == 0 {
                            p.hp = 0;
                            p.hp_dist = None;
                            p.fainted = true;
                            next.push(br);
                            continue;
                        }
                    }
                    if br.state.sides[entry.side].pokemon[entry.poke_idx].yawn_turns > 0 {
                        let p = &mut br.state.sides[entry.side].pokemon[entry.poke_idx];
                        p.yawn_turns -= 1;
                        if p.yawn_turns == 0 {
                            next.extend(inflict_status_branching(
                                ctx,
                                br,
                                entry.side,
                                entry.poke_idx,
                                StatusId::Slp,
                                true,
                                false,
                                scratch,
                            ));
                            continue;
                        }
                    }
                    next.push(br);
                }
            }
            std::mem::swap(&mut branches, &mut next);
        }

        // 7. End-of-turn abilities: Hydration, Shed Skin (33%), Healer (doubles), Moody
        for entry in &active_slots {
            let sp = &ctx.sides[entry.side].team[entry.poke_idx];
            if !branches.iter().any(|b| {
                let p = &b.state.sides[entry.side].pokemon[entry.poke_idx];
                if p.fainted || !p.ability_active || p.gastro_acid {
                    return false;
                }
                let ab = active_ability_spec_ctx(ctx, sp, p);
                ab.has_flag(ability_flag::HYDRATION)
                    || ab.has_flag(ability_flag::SHED_SKIN)
                    || ab.has_flag(ability_flag::HEALER)
                    || ab.has_flag(ability_flag::MOODY)
            }) {
                continue;
            }
            next.clear();
            for mut b in branches.drain(..) {
                let p = &b.state.sides[entry.side].pokemon[entry.poke_idx];
                if p.fainted {
                    next.push(b);
                    continue;
                }
                let ab = *active_ability_spec_ctx(ctx, sp, p);
                let ab_active = p.ability_active && !p.gastro_acid;
                if ab_active
                    && ab.has_flag(ability_flag::HYDRATION)
                    && effective_field_weather(ctx, &b.state) == WeatherId::Rain
                    && p.status != StatusId::None
                {
                    let pm = &mut b.state.sides[entry.side].pokemon[entry.poke_idx];
                    pm.status = StatusId::None;
                    pm.status_turns = 0;
                }
                let mut cur_list = if ab_active
                    && ab.has_flag(ability_flag::SHED_SKIN)
                    && b.state.sides[entry.side].pokemon[entry.poke_idx].status != StatusId::None
                {
                    let mut cured = b.clone();
                    cured.scale_probability(0.33);
                    let pm = &mut cured.state.sides[entry.side].pokemon[entry.poke_idx];
                    pm.status = StatusId::None;
                    pm.status_turns = 0;
                    b.scale_probability(0.67);
                    vec![cured, b]
                } else {
                    vec![b]
                };
                if ab_active && ab.has_flag(ability_flag::HEALER) && ctx.active_count == 2 {
                    let ally_slot = if entry.slot == 0 { 1 } else { 0 };
                    let p_cure = ctx.ruleset.healer_chance;
                    let mut after_h = Vec::with_capacity(cur_list.len() * 2);
                    for mut br in cur_list {
                        let a_idx = br.state.sides[entry.side].active[ally_slot];
                        if a_idx >= 0
                            && !br.state.sides[entry.side].pokemon[a_idx as usize].fainted
                            && br.state.sides[entry.side].pokemon[a_idx as usize].status
                                != StatusId::None
                        {
                            let mut cured = br.clone();
                            cured.scale_probability(p_cure);
                            let am = &mut cured.state.sides[entry.side].pokemon[a_idx as usize];
                            am.status = StatusId::None;
                            am.status_turns = 0;
                            br.scale_probability(1.0 - p_cure);
                            after_h.push(cured);
                            after_h.push(br);
                        } else {
                            after_h.push(br);
                        }
                    }
                    cur_list = after_h;
                }
                // Moody: +2 random non-maxed stat, -1 random different non-mined stat among 0..5
                if ab_active && ab.has_flag(ability_flag::MOODY) {
                    let mut after_moody = Vec::with_capacity(cur_list.len() * 4);
                    for br in cur_list {
                        let pk = &br.state.sides[entry.side].pokemon[entry.poke_idx];
                        if pk.fainted {
                            after_moody.push(br);
                            continue;
                        }
                        let mut up_cands: SmallVec<[usize; 5]> = SmallVec::new();
                        for si in 0..5 {
                            if pk.boosts[si] < 6 {
                                up_cands.push(si);
                            }
                        }
                        type MoodyPair = (Option<usize>, Option<usize>, f64);
                        let mut pairs: SmallVec<[MoodyPair; 20]> = SmallVec::new();
                        if !up_cands.is_empty() {
                            let p_up = 1.0 / (up_cands.len() as f64);
                            for &up in &up_cands {
                                let mut down_cands: SmallVec<[usize; 5]> = SmallVec::new();
                                for si in 0..5 {
                                    if si != up && pk.boosts[si] > -6 {
                                        down_cands.push(si);
                                    }
                                }
                                if !down_cands.is_empty() {
                                    let p_down = 1.0 / (down_cands.len() as f64);
                                    for &down in &down_cands {
                                        pairs.push((Some(up), Some(down), p_up * p_down));
                                    }
                                } else {
                                    pairs.push((Some(up), None, p_up));
                                }
                            }
                        } else {
                            let mut down_cands: SmallVec<[usize; 5]> = SmallVec::new();
                            for si in 0..5 {
                                if pk.boosts[si] > -6 {
                                    down_cands.push(si);
                                }
                            }
                            if !down_cands.is_empty() {
                                let p_down = 1.0 / (down_cands.len() as f64);
                                for &down in &down_cands {
                                    pairs.push((None, Some(down), p_down));
                                }
                            }
                        }
                        if pairs.is_empty() {
                            after_moody.push(br);
                        } else {
                            for (up, down, pr) in pairs {
                                let mut child = br.clone();
                                child.scale_probability(pr);
                                if let Some(u) = up {
                                    apply_stat_boost(
                                        ctx,
                                        &mut child,
                                        entry.side,
                                        entry.poke_idx,
                                        u,
                                        2,
                                        false,
                                        false,
                                        None,
                                        true,
                                        scratch,
                                    );
                                }
                                if let Some(d) = down {
                                    apply_stat_boost(
                                        ctx,
                                        &mut child,
                                        entry.side,
                                        entry.poke_idx,
                                        d,
                                        -1,
                                        false,
                                        false,
                                        None,
                                        true,
                                        scratch,
                                    );
                                }
                                after_moody.push(child);
                            }
                        }
                    }
                    cur_list = after_moody;
                }
                next.extend(cur_list);
            }
            std::mem::swap(&mut branches, &mut next);
        }

        // 8. Speed Boost, Slow Start, Flame/Toxic Orb, timers, transient resets, phase transition
        for mut b in branches.drain(..) {
            for s in 0..2 {
                {
                    let side = &mut b.state.sides[s];
                    side.tailwind_turns = side.tailwind_turns.saturating_sub(1);
                    side.reflect_turns = side.reflect_turns.saturating_sub(1);
                    side.light_screen_turns = side.light_screen_turns.saturating_sub(1);
                    side.aurora_veil_turns = side.aurora_veil_turns.saturating_sub(1);
                    side.safeguard_turns = side.safeguard_turns.saturating_sub(1);
                }
                let active_len = (b.state.sides[s].active_len as usize).min(2);
                let active = b.state.sides[s].active;
                for (sl, &idx) in active.iter().enumerate().take(active_len) {
                    if idx < 0 {
                        continue;
                    }
                    let ui = idx as usize;
                    let sp = &ctx.sides[s].team[ui];
                    let switched_in = b.transient[s].slots[sl].switched_in_this_turn;
                    let keep_stall =
                        b.transient[s].slots[sl].protecting || b.transient[s].slots[sl].enduring;
                    let (fainted, ab_active, speed_boost, slow_start, orb_status) = {
                        let p = &b.state.sides[s].pokemon[ui];
                        let ab = active_ability_spec_ctx(ctx, sp, p);
                        let orb = if !p.fainted
                            && p.status == StatusId::None
                            && is_item_effect_active(&b.state, sp, p)
                        {
                            match active_item_spec(sp, p).archetype {
                                ItemArchetype::FlameOrb => Some(StatusId::Brn),
                                ItemArchetype::ToxicOrb => Some(StatusId::Tox),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        (
                            p.fainted,
                            p.ability_active && !p.gastro_acid,
                            ab.has_flag(ability_flag::SPEED_BOOST),
                            ab.has_flag(ability_flag::SLOW_START),
                            orb,
                        )
                    };
                    if !fainted && ab_active && speed_boost && !switched_in {
                        apply_stat_boost(
                            ctx, &mut b, s, ui, 4, 1, false, false, None, true, scratch,
                        );
                    }
                    if !fainted && ab_active && slow_start && !switched_in {
                        b.state.sides[s].pokemon[ui].slow_start_turns = b.state.sides[s].pokemon
                            [ui]
                            .slow_start_turns
                            .saturating_sub(1);
                    }
                    if let Some(st) = orb_status {
                        if can_apply_status(ctx, &b.state, s, ui, st, false, false, false) {
                            let pm = &mut b.state.sides[s].pokemon[ui];
                            pm.status = st;
                            pm.status_turns = 0;
                        }
                    }

                    let p = &mut b.state.sides[s].pokemon[ui];
                    if !keep_stall {
                        p.protect_streak = 0;
                    }
                    if !p.fainted {
                        // Switching in uses the outgoing slot's action. The entrant
                        // still has its first move attempt on the following turn.
                        if !switched_in {
                            p.active_turns = p.active_turns.saturating_add(1);
                        }
                        if p.encore_move_idx >= 0 {
                            p.encore_turns = p.encore_turns.saturating_sub(1);
                            if p.encore_turns == 0 || p.pp[p.encore_move_idx as usize] == 0 {
                                p.encore_move_idx = -1;
                                p.encore_turns = 0;
                            }
                        }
                        if p.disabled_move_idx >= 0 {
                            p.disabled_turns = p.disabled_turns.saturating_sub(1);
                            if p.disabled_turns == 0 {
                                p.disabled_move_idx = -1;
                                p.disabled_turns = 0;
                            }
                        }
                        p.taunt_turns = p.taunt_turns.saturating_sub(1);
                        p.throat_chop_turns = p.throat_chop_turns.saturating_sub(1);
                        p.magnet_rise_turns = p.magnet_rise_turns.saturating_sub(1);
                        if p.lock_on_turns > 0 {
                            p.lock_on_turns -= 1;
                            if p.lock_on_turns == 0 {
                                p.lock_on_side = -1;
                                p.lock_on_slot = -1;
                            }
                        }
                        if p.uproar_turns > 0 {
                            if p.throat_chop_turns > 0 || p.last_move_id_hash == id_hash::STRUGGLE {
                                p.uproar_turns = 0;
                            } else {
                                p.uproar_turns -= 1;
                            }
                        }
                        if p.locked_move_idx >= 0 {
                            if p.status == StatusId::Slp {
                                p.locked_move_idx = -1;
                                p.locked_move_duration = 0;
                                p.locked_move_true_duration = 0;
                            } else {
                                p.locked_move_true_duration =
                                    p.locked_move_true_duration.saturating_sub(1);
                                p.locked_move_duration = p.locked_move_duration.saturating_sub(1);
                            }
                        }
                    }
                }
                b.transient[s] = TransientSide::default();
            }

            {
                let f = &mut b.state.field;
                if f.weather_turns > 0 {
                    f.weather_turns -= 1;
                    if f.weather_turns == 0 {
                        f.weather = WeatherId::None;
                    }
                }
                if f.terrain_turns > 0 {
                    f.terrain_turns -= 1;
                    if f.terrain_turns == 0 {
                        f.terrain = TerrainId::None;
                    }
                }
                f.trick_room_turns = f.trick_room_turns.saturating_sub(1);
                f.gravity_turns = f.gravity_turns.saturating_sub(1);
                f.magic_room_turns = f.magic_room_turns.saturating_sub(1);
                f.wonder_room_turns = f.wonder_room_turns.saturating_sub(1);
                f.fairy_lock_turns = f.fairy_lock_turns.saturating_sub(1);
            }

            if check_ended(&mut b.state, None) {
                out.push(b);
                continue;
            }

            let has_expired_lock = (0..2).any(|s| {
                let active_len = (b.state.sides[s].active_len as usize).min(2);
                b.state.sides[s].active[..active_len].iter().any(|&idx| {
                    idx >= 0 && {
                        let p = &b.state.sides[s].pokemon[idx as usize];
                        !p.fainted && p.locked_move_idx >= 0 && p.locked_move_duration == 0
                    }
                })
            });

            if !has_expired_lock {
                request_replacements(ctx, &mut b);
                out.push(b);
                continue;
            }

            let mut final_branches = vec![b];
            for s in 0..2 {
                let active_len = (final_branches[0].state.sides[s].active_len as usize).min(2);
                let active = final_branches[0].state.sides[s].active;
                for &idx in active.iter().take(active_len) {
                    if idx < 0 {
                        continue;
                    }
                    let ui = idx as usize;
                    let mut next_fb = Vec::with_capacity(final_branches.len());
                    for mut fb in final_branches {
                        let expired = !fb.state.sides[s].pokemon[ui].fainted
                            && fb.state.sides[s].pokemon[ui].locked_move_idx >= 0
                            && fb.state.sides[s].pokemon[ui].locked_move_duration == 0;
                        if expired {
                            let td = fb.state.sides[s].pokemon[ui].locked_move_true_duration;
                            let p = &mut fb.state.sides[s].pokemon[ui];
                            p.locked_move_idx = -1;
                            p.locked_move_duration = 0;
                            p.locked_move_true_duration = 0;
                            if td <= 1 {
                                next_fb.extend(inflict_confusion_branching(
                                    ctx, fb, s, ui, false, scratch,
                                ));
                                continue;
                            }
                        }
                        next_fb.push(fb);
                    }
                    final_branches = next_fb;
                }
            }

            for mut fb in final_branches {
                request_replacements(ctx, &mut fb);
                out.push(fb);
            }
        }
    }
    // Other residual handlers resolve faints individually but share one Update.
    if berries::enabled(ctx) {
        berries::update(ctx, &mut out, scratch);
    }
    out
}

fn request_replacements(ctx: &StaticContext, b: &mut WorkingBranch) {
    let mut pending_slots: SmallVec<[PendingSwitchSlot; 4]> = SmallVec::new();
    for s in 0..2 {
        let side = &b.state.sides[s];
        if legal_bench_switches(side).is_empty() {
            continue;
        }
        for sl in 0..(ctx.active_count as usize).min(2) {
            let idx = side.active[sl];
            if idx < 0 || side.pokemon[idx as usize].fainted {
                pending_slots.push(PendingSwitchSlot {
                    side: s as u8,
                    slot: sl as u8,
                    revive: false,
                    baton_pass: false,
                    shed_tail_hp: 0,
                });
            }
        }
    }
    b.state.phase = if !pending_slots.is_empty() {
        BattlePhase::Switch {
            pending_slots: pending_slots.into_vec(),
            remaining_actions: Vec::new(),
            needs_end_of_turn: false,
        }
    } else {
        BattlePhase::Turn
    };
}
