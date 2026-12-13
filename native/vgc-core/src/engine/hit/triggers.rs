use super::*;

#[inline]
pub(super) fn record_damage_transient(
    b: &mut WorkingBranch,
    target_side: usize,
    target_idx: usize,
    dealt: u16,
    cat_code: u8,
    atk_side: usize,
    target_slot: usize,
) {
    if let Some(sl) = slot_of_poke(&b.state, target_side, target_idx) {
        let tr = &mut b.transient[target_side].slots[sl];
        tr.damaged_this_turn = dealt;
        tr.damaged_category = cat_code;
        tr.damaged_by_side = atk_side as i8;
        tr.damaged_by_slot = target_slot as i8;
    }
}

#[inline]
pub(super) fn apply_final_hit_field_effects(b: &mut WorkingBranch, target_side: usize, mv: &MoveSpec) {
    match mv.special_kind {
        MoveSpecialKind::CeaselessEdge => {
            b.state.sides[target_side].spikes = (b.state.sides[target_side].spikes + 1).min(3);
        }
        MoveSpecialKind::StoneAxe => {
            b.state.sides[target_side].stealth_rock = true;
        }
        MoveSpecialKind::IceSpinner | MoveSpecialKind::SteelRoller => {
            b.state.field.terrain = TerrainId::None;
            b.state.field.terrain_turns = 0;
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_cursed_body(
    ctx: &StaticContext,
    batch: Vec<WorkingBranch>,
    atk_side: usize,
    atk_idx: usize,
    target_side: usize,
    target_idx: usize,
    mv: &MoveSpec,
    opt_move_idx: i8,
) -> Vec<WorkingBranch> {
    let def_sp = &ctx.sides[target_side].team[target_idx];
    let mut out = Vec::with_capacity(batch.len());
    for mut b in batch {
        let dp = &b.state.sides[target_side].pokemon[target_idx];
        let ap = &b.state.sides[atk_side].pokemon[atk_idx];
        let d_ab = active_ability_spec_ctx(ctx, def_sp, dp);
        let move_idx = if opt_move_idx >= 0 { opt_move_idx } else { ap.last_move_idx };
        let aroma = side_has_active_ability_flag(ctx, &b.state, atk_side, ability_flag::AROMA_VEIL);
        if dp.ability_active
            && !dp.gastro_acid
            && d_ab.has_flag(ability_flag::CURSED_BODY)
            && !ap.fainted
            && ap.disabled_turns == 0
            && move_idx >= 0
            && mv.id_hash != id_hash::STRUGGLE
            && !aroma
        {
            let mut proc_b = b.clone();
            proc_b.prob = b.prob * 0.3;
            proc_b.state.sides[atk_side].pokemon[atk_idx].disabled_move_idx = move_idx;
            proc_b.state.sides[atk_side].pokemon[atk_idx].disabled_turns = 4;
            b.prob *= 0.7;
            out.push(b);
            out.push(proc_b);
        } else {
            out.push(b);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_surviving_hit_triggers(
    ctx: &StaticContext,
    mut b: WorkingBranch,
    atk_side: usize,
    atk_idx: usize,
    target_side: usize,
    target_idx: usize,
    mv: &MoveSpec,
    opts: HitExecutionOpts,
    eff_type: TypeId,
    hit_type_mod: i8,
    is_crit: bool,
    mold_breaker: bool,
    check_half_drop: bool,
    berserk_elig: bool,
    ee_elig: bool,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let def_sp = &ctx.sides[target_side].team[target_idx];
    let eff_cat = opts.category_override.unwrap_or(mv.category);

    // Focus Punch lost + Air Balloon / Weakness Policy
    if let Some(sl) = slot_of_poke(&b.state, target_side, target_idx) {
        if b.transient[target_side].slots[sl].focus_punch_ready {
            b.transient[target_side].slots[sl].focus_punch_lost = true;
        }
    }
    b.state.sides[target_side].pokemon[target_idx].illusion_active = false;
    {
        let dp = &b.state.sides[target_side].pokemon[target_idx];
        if dp.item_active && is_item_effect_active(&b.state, def_sp, dp) {
            match active_item_spec(def_sp, dp).archetype {
                ItemArchetype::AirBalloon => {
                    consume_item(ctx, &mut b.state, target_side, target_idx, false, scratch);
                }
                ItemArchetype::WeaknessPolicy if hit_type_mod > 0 => {
                    consume_item(ctx, &mut b.state, target_side, target_idx, false, scratch);
                    apply_stat_boost(ctx, &mut b, target_side, target_idx, 0, 2, false, false, None, true, scratch);
                    apply_stat_boost(ctx, &mut b, target_side, target_idx, 2, 2, false, false, None, true, scratch);
                }
                _ => {}
            }
        }
    }

    // Defender onDamagingHit abilities
    let def_ab = *active_ability_spec_ctx(ctx, def_sp, &b.state.sides[target_side].pokemon[target_idx]);
    if b.state.sides[target_side].pokemon[target_idx].ability_active
        && !b.state.sides[target_side].pokemon[target_idx].gastro_acid
    {
        if def_ab.has_flag(ability_flag::STAMINA) {
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 1, 1, false, false, None, true, scratch);
        }
        if def_ab.has_flag(ability_flag::WATER_COMPACTION) && eff_type == TypeId::Water {
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 1, 2, false, false, None, true, scratch);
        }
        if def_ab.has_flag(ability_flag::WEAK_ARMOR) && eff_cat == MoveCategory::Physical {
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 1, -1, false, false, None, true, scratch);
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 4, 2, false, false, None, true, scratch);
        }
        if def_ab.has_flag(ability_flag::JUSTIFIED) && eff_type == TypeId::Dark {
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 0, 1, false, false, None, true, scratch);
        }
        if def_ab.has_flag(ability_flag::ANGER_POINT) && is_crit {
            b.state.sides[target_side].pokemon[target_idx].boosts[0] = 6;
        }
        if def_ab.has_flag(ability_flag::ELECTROMORPHOSIS) {
            b.state.sides[target_side].pokemon[target_idx].charged = true;
        }
        if def_ab.has_flag(ability_flag::RATTLED)
            && matches!(eff_type, TypeId::Bug | TypeId::Dark | TypeId::Ghost)
        {
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 4, 1, false, false, None, true, scratch);
        }
        if def_ab.has_flag(ability_flag::THERMAL_EXCHANGE) && eff_type == TypeId::Fire {
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 0, 1, false, false, None, true, scratch);
        }
        if def_ab.has_flag(ability_flag::SAND_SPIT) {
            set_weather(ctx, &mut b.state, crate::context::WeatherId::Sand, target_side, target_idx);
        }
        if def_ab.has_flag(ability_flag::SEED_SOWER) {
            set_terrain(ctx, &mut b.state, TerrainId::Grassy, target_side, target_idx, scratch);
        }
        if def_ab.has_flag(ability_flag::TOXIC_DEBRIS) && eff_cat == MoveCategory::Physical {
            b.state.sides[atk_side].toxic_spikes = (b.state.sides[atk_side].toxic_spikes + 1).min(2);
        }
    }

    let mut surv = vec![b];

    // Berserk / Emergency Exit <= 50% threshold split
    if check_half_drop {
        let mut next = Vec::with_capacity(surv.len() * 2);
        for sb in surv {
            let sp = split_branch_by_threshold(sb, target_side, target_idx, def_sp.max_hp, HpThreshold::HalfOrLess, scratch);
            if let Some(mut m) = sp.matched {
                if berserk_elig {
                    apply_stat_boost(ctx, &mut m, target_side, target_idx, 2, 1, false, false, None, true, scratch);
                }
                if ee_elig {
                    if let Some(sl) = slot_of_poke(&m.state, target_side, target_idx) {
                        m.transient[target_side].slots[sl].emergency_exit_triggered = true;
                    }
                }
                next.push(m);
            }
            if let Some(u) = sp.unmatched { next.push(u); }
        }
        surv = next;
    }

    surv = apply_cursed_body(ctx, surv, atk_side, atk_idx, target_side, target_idx, mv, opts.move_index);

    // Champions Spicy Spray
    if def_ab.has_flag(ability_flag::SPICY_SPRAY) {
        let mut next = Vec::with_capacity(surv.len());
        for sb in surv {
            let dp = &sb.state.sides[target_side].pokemon[target_idx];
            if dp.ability_active && !dp.gastro_acid {
                next.extend(inflict_status_ext(
                    ctx, sb, atk_side, atk_idx, StatusId::Brn, false, Some((target_side, target_idx)), true, false, scratch,
                ));
            } else {
                next.push(sb);
            }
        }
        surv = next;
    }

    surv = apply_contact_punish(ctx, surv, atk_side, atk_idx, target_side, target_idx, mv, false, opts.contact_override, scratch);

    // Knock Off / Bug Bite (StealBerry) / move-specific on-hit effects
    for sb in &mut surv {
        let atk_alive = !sb.state.sides[atk_side].pokemon[atk_idx].fainted;
        let def_alive = !sb.state.sides[target_side].pokemon[target_idx].fainted;
        if (mv.flags & move_flag::KNOCK_OFF) != 0
            && atk_alive && def_alive
            && can_remove_item(ctx, &sb.state, target_side, target_idx, !mold_breaker)
        {
            consume_item(ctx, &mut sb.state, target_side, target_idx, false, scratch);
        }
        if mv.special_kind == MoveSpecialKind::StealBerry
            && atk_alive && def_alive
            && can_remove_item(ctx, &sb.state, target_side, target_idx, !mold_breaker)
        {
            let tit = *active_item_spec(def_sp, &sb.state.sides[target_side].pokemon[target_idx]);
            if tit.is_berry {
                let dp = &mut sb.state.sides[target_side].pokemon[target_idx];
                dp.item_active = false;
                dp.item_override_kind = 1;
                dp.item_override_hash = 0;
                eat_berry_effect(ctx, &mut sb.state, atk_side, atk_idx, &tit, scratch);
            }
        }
        if !sb.state.sides[target_side].pokemon[target_idx].fainted {
            let dp = &mut sb.state.sides[target_side].pokemon[target_idx];
            if (mv.flags & move_flag::CURES_BURN) != 0 && dp.status == StatusId::Brn {
                dp.status = StatusId::None; dp.status_turns = 0;
            }
            match mv.special_kind {
                MoveSpecialKind::ThroatChop => dp.throat_chop_turns = 2,
                MoveSpecialKind::ClearSmog => dp.boosts = [0; 7],
                MoveSpecialKind::SmackDown => dp.smacked_down = true,
                MoveSpecialKind::SyrupBomb => dp.syrup_bomb_turns = 3,
                _ => {}
            }
            if mv.id_hash == id_hash::JAW_LOCK {
                let atk_g = has_type(active_types(atk_sp, &sb.state.sides[atk_side].pokemon[atk_idx], false), TypeId::Ghost);
                let def_g = has_type(active_types(def_sp, &sb.state.sides[target_side].pokemon[target_idx], false), TypeId::Ghost);
                if !atk_g && !def_g && !sb.state.sides[atk_side].pokemon[atk_idx].trapped && !sb.state.sides[target_side].pokemon[target_idx].trapped {
                    sb.state.sides[target_side].pokemon[target_idx].trapped = true;
                    sb.state.sides[atk_side].pokemon[atk_idx].trapped = true;
                }
            }
            if opts.is_final_hit {
                apply_final_hit_field_effects(sb, target_side, mv);
            }
        }
    }

    if mv.special_kind == MoveSpecialKind::PartialTrap && opts.is_final_hit {
        let mut next = Vec::with_capacity(surv.len() * 2);
        for mut sb in surv {
            let dp = &sb.state.sides[target_side].pokemon[target_idx];
            if !dp.fainted && dp.partial_trap_turns == 0 {
                let mut b6 = sb.clone();
                sb.prob *= 0.5;
                b6.prob *= 0.5;
                sb.state.sides[target_side].pokemon[target_idx].partial_trap_turns = 5;
                b6.state.sides[target_side].pokemon[target_idx].partial_trap_turns = 6;
                next.push(sb);
                next.push(b6);
            } else {
                next.push(sb);
            }
        }
        surv = next;
    }

    // Sitrus / Oran Berry check
    let mut after_sitrus = Vec::with_capacity(surv.len());
    for sb in surv {
        after_sitrus.extend(maybe_trigger_sitrus(ctx, sb, target_side, target_idx, scratch));
    }
    surv = after_sitrus;

    // Secondaries (suppressed by Sheer Force or Shield Dust)
    let atk_ab = *active_ability_spec_ctx(ctx, atk_sp, &surv[0].state.sides[atk_side].pokemon[atk_idx]);
    let sheer_force = surv[0].state.sides[atk_side].pokemon[atk_idx].ability_active
        && !surv[0].state.sides[atk_side].pokemon[atk_idx].gastro_acid
        && atk_ab.has_flag(ability_flag::SHEER_FORCE)
        && (!mv.secondaries.is_empty() || mv.special_kind == MoveSpecialKind::TriAttack);
    let shield_dust = surv[0].state.sides[target_side].pokemon[target_idx].ability_active
        && !surv[0].state.sides[target_side].pokemon[target_idx].gastro_acid
        && !mold_breaker
        && def_ab.has_flag(ability_flag::SHIELD_DUST);
    if (opts.is_final_hit || opts.run_secondaries_on_every_hit) && !sheer_force && !shield_dust {
        let mut next = Vec::with_capacity(surv.len());
        for sb in surv {
            next.extend(apply_secondaries(ctx, sb, atk_side, atk_idx, target_side, target_idx, mv, scratch));
        }
        surv = next;
    }

    // Color Change
    if opts.is_final_hit && eff_type != TypeId::None {
        for sb in &mut surv {
            let dp = &mut sb.state.sides[target_side].pokemon[target_idx];
            if !dp.fainted
                && dp.ability_active
                && !dp.gastro_acid
                && active_ability_spec_ctx(ctx, def_sp, dp).has_flag(ability_flag::COLOR_CHANGE)
                && !has_type(active_types(def_sp, dp, false), eff_type)
            {
                dp.types_override = [eff_type, TypeId::None];
            }
        }
    }
    surv
}

