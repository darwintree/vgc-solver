//! Shared item, stat-boost, status, weather/terrain, and fixed-damage helpers
//! used across switch-in, end-of-turn residual, and move execution.

use crate::context::{
    ability_flag, id_hash, ItemArchetype, StaticContext, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::engine::branch::{
    apply_fixed_damage_to_hp, apply_heal_to_hp, hp_min, is_unnerved, side_has_active_ability_flag,
    split_branch_by_threshold, HpThreshold, WorkingBranch,
};
use crate::engine::damage::{
    active_ability_spec_ctx, active_item_id_hash, active_item_spec, active_types,
    effective_field_weather, has_type, is_grounded, is_item_effect_active, slot_of_poke,
};
use crate::state::{PersistentState, TurnScratch};

/// Consumes a Pokemon's held item, triggering Unburden and Cheek Pouch if applicable.
pub fn consume_item(
    ctx: &StaticContext,
    state: &mut PersistentState,
    side_idx: usize,
    poke_idx: usize,
    is_berry: bool,
    scratch: &mut TurnScratch,
) {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let item_id = active_item_id_hash(sp, &state.sides[side_idx].pokemon[poke_idx]);
    let p = &mut state.sides[side_idx].pokemon[poke_idx];
    if !p.item_active {
        return;
    }
    p.last_item_id_hash = item_id;
    p.item_active = false;
    p.item_override_kind = 1;
    p.item_override_hash = 0;
    if is_berry {
        p.ate_berry = true;
    }
    let ab = active_ability_spec_ctx(ctx, sp, p);
    let ab_active = p.ability_active && !p.gastro_acid;
    if ab_active && ab.has_flag(ability_flag::UNBURDEN) {
        p.unburden_active = true;
    }
    if is_berry && ab_active && ab.has_flag(ability_flag::CHEEK_POUCH) && !p.fainted {
        apply_heal_to_hp(p, sp.max_hp, (sp.max_hp / 3).max(1), scratch);
    }
}

/// Restores all negative stat stages and consumes White Herb if held.
pub fn maybe_trigger_white_herb(
    ctx: &StaticContext,
    state: &mut PersistentState,
    side_idx: usize,
    poke_idx: usize,
    scratch: &mut TurnScratch,
) {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let p = &state.sides[side_idx].pokemon[poke_idx];
    if p.fainted
        || !is_item_effect_active(state, sp, p)
        || active_item_spec(sp, p).archetype != ItemArchetype::WhiteHerb
    {
        return;
    }
    let mut any_neg = false;
    for b in &mut state.sides[side_idx].pokemon[poke_idx].boosts {
        if *b < 0 {
            *b = 0;
            any_neg = true;
        }
    }
    if any_neg {
        consume_item(ctx, state, side_idx, poke_idx, false, scratch);
    }
}

/// Cures status / confusion if holding a matching Status Berry.
pub fn maybe_trigger_status_berry(
    ctx: &StaticContext,
    state: &mut PersistentState,
    side_idx: usize,
    poke_idx: usize,
    scratch: &mut TurnScratch,
) {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let p = &state.sides[side_idx].pokemon[poke_idx];
    if p.fainted || !is_item_effect_active(state, sp, p) || is_unnerved(ctx, state, side_idx) {
        return;
    }
    let it = active_item_spec(sp, p);
    if it.archetype != ItemArchetype::StatusBerry {
        return;
    }
    let cures = it.cures_status; // 0=none, 1..6=StatusId, 7=any, 8=confusion
    let cures_conf = (cures == 7 || cures == 8) && p.confusion_turns > 0;
    let cures_stat = p.status != StatusId::None
        && (cures == 7
            || cures == p.status as u8
            || (cures == StatusId::Psn as u8 && p.status == StatusId::Tox));
    if cures_conf || cures_stat {
        let pm = &mut state.sides[side_idx].pokemon[poke_idx];
        if cures_conf {
            pm.confusion_turns = 0;
        }
        if cures_stat {
            pm.status = StatusId::None;
            pm.status_turns = 0;
        }
        consume_item(ctx, state, side_idx, poke_idx, true, scratch);
    }
}

/// Triggers Electric/Grassy/Misty/Psychic Seed when matching terrain is active.
pub fn maybe_trigger_terrain_seed(
    ctx: &StaticContext,
    state: &mut PersistentState,
    side_idx: usize,
    poke_idx: usize,
    scratch: &mut TurnScratch,
) {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let p = &state.sides[side_idx].pokemon[poke_idx];
    if p.fainted || !is_item_effect_active(state, sp, p) {
        return;
    }
    let it = active_item_spec(sp, p);
    if it.archetype != ItemArchetype::TerrainSeed || state.field.terrain != it.seed_terrain {
        return;
    }
    let boost_idx = match it.seed_stat {
        1 => 1usize, // def
        2 => 3usize, // spd
        _ => return,
    };
    let pm = &mut state.sides[side_idx].pokemon[poke_idx];
    if pm.boosts[boost_idx] < 6 {
        pm.boosts[boost_idx] = (pm.boosts[boost_idx] + 1).clamp(-6, 6);
        consume_item(ctx, state, side_idx, poke_idx, false, scratch);
    }
}

/// Returns true iff the target's held item can be removed (Knock Off, Bug Bite, etc.).
#[inline]
pub fn can_remove_item(
    ctx: &StaticContext,
    state: &PersistentState,
    target_side: usize,
    target_idx: usize,
    by_opponent: bool,
) -> bool {
    let sp = &ctx.sides[target_side].team[target_idx];
    let p = &state.sides[target_side].pokemon[target_idx];
    if !p.item_active || active_item_id_hash(sp, p) == 0 || !sp.item_removable {
        return false;
    }
    if by_opponent
        && p.ability_active
        && !p.gastro_acid
        && active_ability_spec_ctx(ctx, sp, p).has_flag(ability_flag::STICKY_HOLD)
    {
        return false;
    }
    true
}

/// Applies the immediate eating effect of a Berry (used by Bug Bite / Pluck).
pub fn eat_berry_effect(
    ctx: &StaticContext,
    state: &mut PersistentState,
    side_idx: usize,
    poke_idx: usize,
    berry_spec: &crate::context::ItemSpec,
    scratch: &mut TurnScratch,
) {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let p = &state.sides[side_idx].pokemon[poke_idx];
    if p.fainted {
        return;
    }
    let ab = *active_ability_spec_ctx(ctx, sp, p);
    let ab_active = p.ability_active && !p.gastro_acid;
    let ripen_mult: u16 = if ab_active && ab.has_flag(ability_flag::RIPEN) {
        2
    } else {
        1
    };

    let pm = &mut state.sides[side_idx].pokemon[poke_idx];
    match berry_spec.archetype {
        ItemArchetype::SitrusBerry => {
            apply_heal_to_hp(pm, sp.max_hp, (sp.max_hp / 4).max(1) * ripen_mult, scratch);
        }
        ItemArchetype::OranBerry => {
            apply_heal_to_hp(pm, sp.max_hp, 10 * ripen_mult, scratch);
        }
        ItemArchetype::StatusBerry => {
            let cures = berry_spec.cures_status;
            if cures == 7 || cures == 8 {
                pm.confusion_turns = 0;
            }
            if cures == 7
                || (pm.status != StatusId::None
                    && (cures == pm.status as u8
                        || (cures == StatusId::Psn as u8 && pm.status == StatusId::Tox)))
            {
                pm.status = StatusId::None;
                pm.status_turns = 0;
            }
        }
        _ => {}
    }
    pm.ate_berry = true;
    if ab_active && ab.has_flag(ability_flag::CHEEK_POUCH) {
        apply_heal_to_hp(pm, sp.max_hp, (sp.max_hp / 3).max(1), scratch);
    }
}

/// Checks if a status condition can be legally applied to `(side_idx, poke_idx)`.
#[allow(clippy::too_many_arguments)]
pub fn can_apply_status(
    ctx: &StaticContext,
    state: &PersistentState,
    side_idx: usize,
    poke_idx: usize,
    status: StatusId,
    from_opponent: bool,
    mold_breaker: bool,
    check_safeguard: bool,
) -> bool {
    can_apply_status_ext(
        ctx,
        state,
        side_idx,
        poke_idx,
        status,
        from_opponent,
        mold_breaker,
        false,
        check_safeguard,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn can_apply_status_ext(
    ctx: &StaticContext,
    state: &PersistentState,
    side_idx: usize,
    poke_idx: usize,
    status: StatusId,
    from_opponent: bool,
    mold_breaker: bool,
    corrosion: bool,
    check_safeguard: bool,
) -> bool {
    let p = &state.sides[side_idx].pokemon[poke_idx];
    if p.fainted || p.status != StatusId::None {
        return false;
    }
    if check_safeguard && from_opponent && state.sides[side_idx].safeguard_turns > 0 {
        return false;
    }
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let types = active_types(sp, p, false);

    match status {
        StatusId::Brn if has_type(types, TypeId::Fire) => return false,
        StatusId::Par if has_type(types, TypeId::Electric) => return false,
        StatusId::Frz if has_type(types, TypeId::Ice) => return false,
        StatusId::Psn | StatusId::Tox
            if !corrosion
                && (has_type(types, TypeId::Poison) || has_type(types, TypeId::Steel)) =>
        {
            return false;
        }
        _ => {}
    }

    if is_grounded(sp, p, false, state) {
        if state.field.terrain == TerrainId::Misty {
            return false;
        }
        if status == StatusId::Slp && state.field.terrain == TerrainId::Electric {
            return false;
        }
    }

    if !mold_breaker {
        let ab = active_ability_spec_ctx(ctx, sp, p);
        if p.ability_active && !p.gastro_acid {
            if ab.status_immune == 255
                || (ab.status_immune != 0
                    && (ab.status_immune == status as u8
                        || (ab.status_immune == StatusId::Psn as u8 && status == StatusId::Tox)))
            {
                return false;
            }
            if ab.has_flag(ability_flag::PURIFYING_SALT) {
                return false;
            }
            if ab.has_flag(ability_flag::LEAF_GUARD)
                && effective_field_weather(ctx, state) == WeatherId::Sun
            {
                return false;
            }
        }
        if status == StatusId::Slp
            && side_has_active_ability_flag(ctx, state, side_idx, ability_flag::SWEET_VEIL)
        {
            return false;
        }
        if has_type(types, TypeId::Grass)
            && side_has_active_ability_flag(ctx, state, side_idx, ability_flag::FLOWER_VEIL)
        {
            return false;
        }
    }

    if status == StatusId::Slp {
        for s in 0..2 {
            let side = &state.sides[s];
            for sl in 0..(side.active_len as usize).min(2) {
                let idx = side.active[sl];
                if idx >= 0
                    && !side.pokemon[idx as usize].fainted
                    && side.pokemon[idx as usize].uproar_turns > 0
                {
                    return false;
                }
            }
        }
    }
    true
}

/// Applies a stat stage change (`stat_idx`: 0=atk..6=eva), respecting Contrary, Simple,
/// Flower Veil, Clear Body, Hyper Cutter, Big Pecks, Mirror Armor, Defiant, Competitive,
/// Opportunist, and White Herb.
#[allow(clippy::too_many_arguments)]
pub fn apply_stat_boost(
    ctx: &StaticContext,
    branch: &mut WorkingBranch,
    target_side: usize,
    target_idx: usize,
    stat_idx: usize,
    raw_delta: i8,
    from_opponent: bool,
    mold_breaker: bool,
    source: Option<(usize, usize)>,
    allow_opportunist: bool,
    scratch: &mut TurnScratch,
) -> bool {
    if stat_idx >= 7 || branch.state.sides[target_side].pokemon[target_idx].fainted {
        return false;
    }
    let sp = &ctx.sides[target_side].team[target_idx];
    let p_ref = &branch.state.sides[target_side].pokemon[target_idx];
    let ab = *active_ability_spec_ctx(ctx, sp, p_ref);
    let ab_active = p_ref.ability_active && !p_ref.gastro_acid && !mold_breaker;

    let mut delta = if ab_active && ab.has_flag(ability_flag::CONTRARY) {
        -raw_delta
    } else {
        raw_delta
    };
    if ab_active && ab.id_hash == id_hash::SIMPLE {
        delta = delta.saturating_mul(2);
    }

    if from_opponent && delta < 0 {
        if has_type(active_types(sp, p_ref, false), TypeId::Grass)
            && !mold_breaker
            && side_has_active_ability_flag(
                ctx,
                &branch.state,
                target_side,
                ability_flag::FLOWER_VEIL,
            )
        {
            return false;
        }
        if ab_active {
            if ab.has_flag(ability_flag::CLEAR_BODY)
                || (ab.has_flag(ability_flag::HYPER_CUTTER) && stat_idx == 0)
                || (ab.has_flag(ability_flag::BIG_PECKS) && stat_idx == 1)
            {
                return false;
            }
            if ab.has_flag(ability_flag::MIRROR_ARMOR) {
                if let Some((src_side, src_idx)) = source {
                    if src_side != target_side {
                        apply_stat_boost(
                            ctx, branch, src_side, src_idx, stat_idx, delta, true, false, None,
                            true, scratch,
                        );
                        return false;
                    }
                }
            }
        }
    }

    let prev = branch.state.sides[target_side].pokemon[target_idx].boosts[stat_idx];
    let next = (prev + delta).clamp(-6, 6);
    if next == prev {
        return false;
    }
    branch.state.sides[target_side].pokemon[target_idx].boosts[stat_idx] = next;

    if delta < 0 {
        if let Some(sl) = slot_of_poke(&branch.state, target_side, target_idx) {
            branch.transient[target_side].slots[sl].stat_lowered_this_turn = true;
        }
    }

    let still_ab_active = branch.state.sides[target_side].pokemon[target_idx].ability_active
        && !branch.state.sides[target_side].pokemon[target_idx].gastro_acid;
    if from_opponent && delta < 0 && still_ab_active {
        if ab.has_flag(ability_flag::DEFIANT) {
            apply_stat_boost(
                ctx,
                branch,
                target_side,
                target_idx,
                0,
                2,
                false,
                false,
                None,
                true,
                scratch,
            );
        }
        if ab.has_flag(ability_flag::COMPETITIVE) {
            apply_stat_boost(
                ctx,
                branch,
                target_side,
                target_idx,
                2,
                2,
                false,
                false,
                None,
                true,
                scratch,
            );
        }
    }

    if allow_opportunist && delta > 0 {
        let actual_delta = next - prev;
        let opp_side = 1 - target_side;
        let active_len = (branch.state.sides[opp_side].active_len as usize).min(2);
        let opp_active = branch.state.sides[opp_side].active;
        for &o_idx in opp_active.iter().take(active_len) {
            if o_idx < 0 {
                continue;
            }
            let oui = o_idx as usize;
            let op = &branch.state.sides[opp_side].pokemon[oui];
            if !op.fainted
                && op.ability_active
                && !op.gastro_acid
                && active_ability_spec_ctx(ctx, &ctx.sides[opp_side].team[oui], op)
                    .has_flag(ability_flag::OPPORTUNIST)
            {
                apply_stat_boost(
                    ctx,
                    branch,
                    opp_side,
                    oui,
                    stat_idx,
                    actual_delta,
                    false,
                    false,
                    None,
                    false,
                    scratch,
                );
            }
        }
    }

    maybe_trigger_white_herb(ctx, &mut branch.state, target_side, target_idx, scratch);
    true
}

/// Sets field weather (respecting Weather Rock 8-turn extension).
pub fn set_weather(
    ctx: &StaticContext,
    state: &mut PersistentState,
    weather: WeatherId,
    source_side: usize,
    source_idx: usize,
) {
    if weather == WeatherId::None || state.field.weather == weather {
        return;
    }
    let sp = &ctx.sides[source_side].team[source_idx];
    let p = &state.sides[source_side].pokemon[source_idx];
    let it = active_item_spec(sp, p);
    let extended = is_item_effect_active(state, sp, p)
        && it.archetype == ItemArchetype::WeatherRock
        && it.extended_weather == weather;
    state.field.weather = weather;
    state.field.weather_turns = if extended { 8 } else { 5 };
}

/// Sets field terrain (respecting Terrain Extender and triggering Terrain Seeds).
pub fn set_terrain(
    ctx: &StaticContext,
    state: &mut PersistentState,
    terrain: TerrainId,
    source_side: usize,
    source_idx: usize,
    scratch: &mut TurnScratch,
) {
    if terrain == TerrainId::None || state.field.terrain == terrain {
        return;
    }
    let sp = &ctx.sides[source_side].team[source_idx];
    let p = &state.sides[source_side].pokemon[source_idx];
    let extended = is_item_effect_active(state, sp, p)
        && active_item_spec(sp, p).archetype == ItemArchetype::TerrainExtender;
    state.field.terrain = terrain;
    state.field.terrain_turns = if extended { 8 } else { 5 };
    for s in 0..2 {
        let active_len = (state.sides[s].active_len as usize).min(2);
        let active = state.sides[s].active;
        for &a_idx in active.iter().take(active_len) {
            if a_idx >= 0 {
                maybe_trigger_terrain_seed(ctx, state, s, a_idx as usize, scratch);
            }
        }
    }
}

/// Returns true iff `(side_idx, poke_idx)` could trigger Sitrus or Oran Berry right now.
#[inline]
pub fn can_trigger_sitrus(
    ctx: &StaticContext,
    state: &PersistentState,
    side_idx: usize,
    poke_idx: usize,
) -> bool {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let p = &state.sides[side_idx].pokemon[poke_idx];
    if p.fainted || hp_min(p) > sp.max_hp / 2 || !is_item_effect_active(state, sp, p) {
        return false;
    }
    let arch = active_item_spec(sp, p).archetype;
    (arch == ItemArchetype::SitrusBerry || arch == ItemArchetype::OranBerry)
        && !is_unnerved(ctx, state, side_idx)
}

/// Triggers Sitrus / Oran Berry, splitting `HpDist` at <= 50% HP when needed.
pub fn maybe_trigger_sitrus(
    ctx: &StaticContext,
    branch: WorkingBranch,
    side_idx: usize,
    poke_idx: usize,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let p = &branch.state.sides[side_idx].pokemon[poke_idx];
    let arch = active_item_spec(sp, p).archetype;
    let is_sitrus = arch == ItemArchetype::SitrusBerry;
    let is_oran = arch == ItemArchetype::OranBerry;
    if p.fainted
        || !is_item_effect_active(&branch.state, sp, p)
        || (!is_sitrus && !is_oran)
        || is_unnerved(ctx, &branch.state, side_idx)
        || hp_min(p) > sp.max_hp / 2
    {
        return vec![branch];
    }

    let ripen_mult: u16 = if p.ability_active
        && !p.gastro_acid
        && active_ability_spec_ctx(ctx, sp, p).has_flag(ability_flag::RIPEN)
    {
        2
    } else {
        1
    };
    let heal_amt = (if is_sitrus {
        (sp.max_hp / 4).max(1)
    } else {
        10
    }) * ripen_mult;
    let split = split_branch_by_threshold(
        branch,
        side_idx,
        poke_idx,
        sp.max_hp,
        HpThreshold::HalfOrLess,
        scratch,
    );
    let mut out = Vec::with_capacity(2);
    if let Some(mut matched) = split.matched {
        apply_heal_to_hp(
            &mut matched.state.sides[side_idx].pokemon[poke_idx],
            sp.max_hp,
            heal_amt,
            scratch,
        );
        consume_item(ctx, &mut matched.state, side_idx, poke_idx, true, scratch);
        out.push(matched);
    }
    if let Some(unmatched) = split.unmatched {
        out.push(unmatched);
    }
    out
}

/// Applies fixed/indirect damage to `(side_idx, poke_idx)`, splitting on KO and Sitrus Berry.
#[allow(clippy::too_many_arguments)]
pub fn apply_fixed_damage_with_thresholds(
    ctx: &StaticContext,
    mut branch: WorkingBranch,
    side_idx: usize,
    poke_idx: usize,
    damage: u16,
    check_sitrus: bool,
    is_indirect: bool,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let p = &branch.state.sides[side_idx].pokemon[poke_idx];
    if p.fainted || damage == 0 {
        return vec![branch];
    }
    if is_indirect
        && p.ability_active
        && !p.gastro_acid
        && active_ability_spec_ctx(ctx, sp, p).has_flag(ability_flag::MAGIC_GUARD)
    {
        return vec![branch];
    }

    apply_fixed_damage_to_hp(
        &mut branch.state.sides[side_idx].pokemon[poke_idx],
        damage,
        scratch,
    );
    let ko_split = split_branch_by_threshold(
        branch,
        side_idx,
        poke_idx,
        sp.max_hp,
        HpThreshold::Ko,
        scratch,
    );
    let mut out = Vec::with_capacity(2);
    if let Some(mut ko) = ko_split.matched {
        let pk = &mut ko.state.sides[side_idx].pokemon[poke_idx];
        pk.fainted = true;
        pk.hp = 0;
        pk.hp_dist = None;
        pk.substitute_hp = 0;
        out.push(ko);
    }
    if let Some(alive) = ko_split.unmatched {
        if check_sitrus {
            out.extend(maybe_trigger_sitrus(
                ctx, alive, side_idx, poke_idx, scratch,
            ));
        } else {
            out.push(alive);
        }
    }
    out
}

/// Gastro Acid ends the current ability until switch-out. Of the abilities
/// admitted by the native engine, only Disguise has cantsuppress.
pub(super) fn suppress_ability(
    ctx: &StaticContext,
    state: &mut PersistentState,
    side: usize,
    idx: usize,
) -> bool {
    let p = &mut state.sides[side].pokemon[idx];
    let ab = active_ability_spec_ctx(ctx, &ctx.sides[side].team[idx], p);
    if p.gastro_acid || ab.has_flag(ability_flag::DISGUISE) {
        return false;
    }
    if ab.has_flag(ability_flag::FLASH_FIRE) && !ctx.ruleset.flash_fire_persists_on_ability_change {
        p.flash_fire_active = false;
    }
    if ab.has_flag(ability_flag::SLOW_START) {
        p.slow_start_turns = 0;
    }
    p.gastro_acid = true;
    p.ability_active = false;
    true
}
