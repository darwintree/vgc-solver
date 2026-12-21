//! Exact Gen 9 / Pokemon Champions 16-roll damage calculator and stat/speed helpers.
//! Rolls preserve the HP loss computed by `src/engine/damage.ts` for every u16 HP.
//! The hot path makes no heap allocations.

use rustc_hash::FxHashMap;

use crate::context::{
    ability_flag, id_hash, move_flag, AbilitySpec, GameType, ItemArchetype, ItemSpec, MoveCategory,
    MoveSpec, MoveSpecialKind, StaticContext, StaticPokemonData, StaticStats, StatusId, TerrainId,
    TypeId, WeatherId,
};
use crate::state::{PersistentState, PokemonState, SideTurnTransient, SlotTurnTransient};

const BOOST_TABLE: [f64; 7] = [1.0, 1.5, 2.0, 2.5, 3.0, 3.5, 4.0];
const SUPREME_OVERLORD_MODS: [f64; 6] = [4096.0, 4506.0, 4915.0, 5325.0, 5734.0, 6144.0];

static EMPTY_ITEM_SPEC: ItemSpec = ItemSpec {
    id_hash: 0,
    archetype: ItemArchetype::None,
    supported: true,
    removable: false,
    feature_bits: 0,
    opt_flags: 0,
    affected_type: TypeId::None,
    cures_status: 0,
    seed_terrain: TerrainId::None,
    seed_stat: 0,
    extended_weather: WeatherId::None,
    is_berry: false,
    fling_power: 0,
    fling_status: StatusId::None,
    fling_volatile: 0,
};

static DEFAULT_SLOT_TRANS: SlotTurnTransient = SlotTurnTransient {
    protecting: false,
    protect_kind: 0,
    enduring: false,
    roosted: false,
    flinched: false,
    moved_this_turn: false,
    switched_in_this_turn: false,
    helping_hand_count: 0,
    redirect_kind: 0,
    focus_punch_ready: false,
    focus_punch_lost: false,
    beak_blast_heating: false,
    electrified: false,
    emergency_exit_triggered: false,
    damaged_this_turn: 0,
    damaged_category: 0,
    damaged_by_side: -1,
    damaged_by_slot: -1,
    stat_lowered_this_turn: false,
};

/// Exact JS `trunc(ctx, num, bits)` matching `src/engine/damage.ts`.
#[inline]
pub fn trunc_num(trunc_bits: bool, num: f64, bits: u32) -> i64 {
    let t = num.trunc() as i64;
    if !trunc_bits {
        return t;
    }
    let u = (t as u64) as u32;
    if bits > 0 {
        (u % (1u32 << bits)) as i64
    } else {
        u as i64
    }
}

/// Exact Showdown Gen 9 / Champions `Battle#modify` (4096-scaled `pokeRound`).
#[inline]
pub fn poke_round(trunc_bits: bool, value: i64, numerator: f64, denominator: f64) -> i64 {
    let modifier = trunc_num(trunc_bits, numerator * 4096.0 / denominator, 0);
    let prod = trunc_num(trunc_bits, (value as f64) * (modifier as f64), 0);
    trunc_num(trunc_bits, ((prod + 2048 - 1) as f64) / 4096.0, 0)
}

/// Exact JS `Math.round(x)` (half toward +Infinity).
#[inline]
pub fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

#[inline]
pub fn clamp_i64(n: i64, min: i64, max: i64) -> i64 {
    n.clamp(min, max)
}

#[inline]
pub fn apply_boost_to_stat(base_stat: u16, boost: i8) -> i64 {
    let clamped = boost.clamp(-6, 6);
    if clamped >= 0 {
        ((base_stat as f64) * BOOST_TABLE[clamped as usize]).floor() as i64
    } else {
        ((base_stat as f64) / BOOST_TABLE[(-clamped) as usize]).floor() as i64
    }
}

#[inline]
pub fn slot_of_poke(state: &PersistentState, side_idx: usize, poke_idx: usize) -> Option<usize> {
    let side = &state.sides[side_idx];
    (0..(side.active_len as usize).min(2)).find(|&sl| side.active[sl] == poke_idx as i8)
}

#[inline]
pub fn get_slot_trans<'a>(
    state: &PersistentState,
    trans: &'a [SideTurnTransient; 2],
    side_idx: usize,
    poke_idx: usize,
) -> &'a SlotTurnTransient {
    if let Some(sl) = slot_of_poke(state, side_idx, poke_idx) {
        &trans[side_idx].slots[sl]
    } else {
        &DEFAULT_SLOT_TRANS
    }
}

#[inline]
pub fn active_species_id(sp: &StaticPokemonData, p: &PokemonState) -> u64 {
    if p.forme_idx >= 0 {
        if let Some(af) = sp.alt_formes.get(p.forme_idx as usize) {
            return af.species_id_hash;
        }
    }
    if p.mega_evolved {
        if let Some(ref mf) = sp.mega_forme {
            return mf.species_id_hash;
        }
    }
    sp.species_id_hash
}

#[inline]
pub fn active_stats(sp: &StaticPokemonData, p: &PokemonState) -> StaticStats {
    let mut s = if p.forme_idx >= 0 {
        sp.alt_formes
            .get(p.forme_idx as usize)
            .map(|af| af.stats)
            .unwrap_or(sp.stats)
    } else if p.mega_evolved {
        sp.mega_forme
            .as_ref()
            .map(|mf| mf.stats)
            .unwrap_or(sp.stats)
    } else {
        sp.stats
    };
    if p.stat_override_mask != 0 {
        if (p.stat_override_mask & (1 << 0)) != 0 {
            s.atk = p.stat_override[0];
        }
        if (p.stat_override_mask & (1 << 1)) != 0 {
            s.def = p.stat_override[1];
        }
        if (p.stat_override_mask & (1 << 2)) != 0 {
            s.spa = p.stat_override[2];
        }
        if (p.stat_override_mask & (1 << 3)) != 0 {
            s.spd = p.stat_override[3];
        }
        if (p.stat_override_mask & (1 << 4)) != 0 {
            s.spe = p.stat_override[4];
        }
    }
    if p.power_trick {
        StaticStats {
            atk: s.def,
            def: s.atk,
            spa: s.spa,
            spd: s.spd,
            spe: s.spe,
        }
    } else {
        s
    }
}

#[inline]
pub fn active_ability_spec<'a>(sp: &'a StaticPokemonData, p: &PokemonState) -> &'a AbilitySpec {
    if p.forme_idx >= 0 {
        if let Some(af) = sp.alt_formes.get(p.forme_idx as usize) {
            return &af.ability_spec;
        }
    }
    if p.mega_evolved {
        if let Some(ref mf) = sp.mega_forme {
            return &mf.ability_spec;
        }
    }
    &sp.ability_spec
}

/// Resolves active ability including `ability_override_hash` (e.g. from Trace).
#[inline]
pub fn active_ability_spec_ctx<'a>(
    ctx: &'a StaticContext,
    sp: &'a StaticPokemonData,
    p: &PokemonState,
) -> &'a AbilitySpec {
    if p.ability_override_hash != 0 {
        let target = p.ability_override_hash;
        for side in &ctx.sides {
            for mon in &side.team {
                if mon.ability_spec.id_hash == target {
                    return &mon.ability_spec;
                }
                if let Some(ref mf) = mon.mega_forme {
                    if mf.ability_spec.id_hash == target {
                        return &mf.ability_spec;
                    }
                }
            }
        }
    }
    active_ability_spec(sp, p)
}

#[inline]
pub fn active_item_id_hash(sp: &StaticPokemonData, p: &PokemonState) -> u64 {
    if !p.item_active {
        return 0;
    }
    match p.item_override_kind {
        0 => sp.item_spec.id_hash,
        1 => 0,
        _ => p.item_override_hash,
    }
}

#[inline]
pub fn active_item_spec<'a>(sp: &'a StaticPokemonData, p: &PokemonState) -> &'a ItemSpec {
    if !p.item_active || p.item_override_kind == 1 {
        return &EMPTY_ITEM_SPEC;
    }
    &sp.item_spec
}

#[inline]
pub fn is_item_effect_active(
    state: &PersistentState,
    sp: &StaticPokemonData,
    p: &PokemonState,
) -> bool {
    if !p.item_active || active_item_id_hash(sp, p) == 0 || state.field.magic_room_turns > 0 {
        return false;
    }
    if p.ability_active
        && !p.gastro_acid
        && active_ability_spec(sp, p).has_flag(ability_flag::KLUTZ)
    {
        return false;
    }
    true
}

#[inline]
pub fn active_types(sp: &StaticPokemonData, p: &PokemonState, roosted: bool) -> [TypeId; 2] {
    let base = if p.types_override[0] != TypeId::None || p.types_override[1] != TypeId::None {
        p.types_override
    } else if p.forme_idx >= 0 {
        sp.alt_formes
            .get(p.forme_idx as usize)
            .map(|af| af.types)
            .unwrap_or(sp.base_types)
    } else if p.mega_evolved {
        sp.mega_forme
            .as_ref()
            .map(|mf| mf.types)
            .unwrap_or(sp.base_types)
    } else {
        sp.base_types
    };
    if !roosted {
        return base;
    }
    let mut out = [TypeId::None; 2];
    let mut n = 0;
    for t in base {
        if t != TypeId::None && t != TypeId::Flying {
            out[n] = t;
            n += 1;
        }
    }
    if n == 0 {
        out[0] = TypeId::Normal;
    }
    out
}

#[inline]
pub fn has_type(types: [TypeId; 2], target: TypeId) -> bool {
    target != TypeId::None && (types[0] == target || types[1] == target)
}

#[inline]
pub fn active_weight_hg(sp: &StaticPokemonData, p: &PokemonState) -> i64 {
    let mut hg = if p.forme_idx >= 0 {
        sp.alt_formes
            .get(p.forme_idx as usize)
            .map(|af| af.weight_hg)
            .unwrap_or(sp.weight_hg)
    } else if p.mega_evolved {
        sp.mega_forme
            .as_ref()
            .map(|mf| mf.weight_hg)
            .unwrap_or(sp.weight_hg)
    } else {
        sp.weight_hg
    } as i64;
    if p.ability_active && !p.gastro_acid {
        let ab = active_ability_spec(sp, p);
        if ab.has_flag(ability_flag::HEAVY_METAL) {
            hg *= 2;
        } else if ab.has_flag(ability_flag::LIGHT_METAL) {
            hg = (hg / 2).max(1);
        }
    }
    hg.max(1)
}

#[inline]
pub fn is_grounded(
    sp: &StaticPokemonData,
    p: &PokemonState,
    roosted: bool,
    state: &PersistentState,
) -> bool {
    if p.ingrain || p.smacked_down || state.field.gravity_turns > 0 {
        return true;
    }
    let item_id = active_item_id_hash(sp, p);
    let item_active_now = item_id != 0 && is_item_effect_active(state, sp, p);
    if item_active_now && item_id == id_hash::IRON_BALL {
        return true;
    }
    if has_type(active_types(sp, p, roosted), TypeId::Flying) {
        return false;
    }
    let ab = active_ability_spec(sp, p);
    if p.ability_active && !p.gastro_acid && ab.immune_type == TypeId::Ground {
        return false;
    }
    if p.magnet_rise_turns > 0 {
        return false;
    }
    if item_active_now && item_id == id_hash::AIR_BALLOON {
        return false;
    }
    true
}

/// Returns active weather, suppressed to `WeatherId::None` if any active Pokemon has Cloud Nine.
#[inline]
pub fn effective_field_weather(ctx: &StaticContext, state: &PersistentState) -> WeatherId {
    if state.field.weather == WeatherId::None {
        return WeatherId::None;
    }
    for s in 0..2 {
        let side = &state.sides[s];
        for sl in 0..(side.active_len as usize).min(2) {
            let idx = side.active[sl];
            if idx < 0 {
                continue;
            }
            let p = &side.pokemon[idx as usize];
            if !p.fainted
                && p.ability_active
                && !p.gastro_acid
                && active_ability_spec(&ctx.sides[s].team[idx as usize], p)
                    .has_flag(ability_flag::CLOUD_NINE)
            {
                return WeatherId::None;
            }
        }
    }
    state.field.weather
}

/// Speed stat before Trick Room inversion (used by Gyro Ball / Electro Ball & `effective_speed`).
pub fn raw_effective_speed(
    ctx: &StaticContext,
    state: &PersistentState,
    side_idx: usize,
    poke_idx: usize,
) -> i64 {
    let sp = &ctx.sides[side_idx].team[poke_idx];
    let p = &state.sides[side_idx].pokemon[poke_idx];
    let stats = active_stats(sp, p);
    let ab = active_ability_spec_ctx(ctx, sp, p);
    let ab_active = p.ability_active && !p.gastro_acid;
    let weather = effective_field_weather(ctx, state);

    let mut spe = apply_boost_to_stat(stats.spe, p.boosts[4]);

    if ab_active {
        if ab.speed_double_weather != WeatherId::None && weather == ab.speed_double_weather {
            spe = poke_round(ctx.trunc_bits, spe, 2.0, 1.0);
        }
        if ab.speed_double_terrain != TerrainId::None
            && state.field.terrain == ab.speed_double_terrain
        {
            spe = poke_round(ctx.trunc_bits, spe, 2.0, 1.0);
        }
        if ab.has_flag(ability_flag::UNBURDEN) && p.unburden_active && !p.item_active {
            spe = poke_round(ctx.trunc_bits, spe, 2.0, 1.0);
        }
        if ab.has_flag(ability_flag::QUICK_FEET) && p.status != StatusId::None {
            spe = poke_round(ctx.trunc_bits, spe, 1.5, 1.0);
        }
        if ab.has_flag(ability_flag::SLOW_START) && p.slow_start_turns > 0 {
            spe = poke_round(ctx.trunc_bits, spe, 0.5, 1.0);
        }
    }

    if is_item_effect_active(state, sp, p) {
        let it = active_item_spec(sp, p);
        if it.archetype == ItemArchetype::ChoiceScarf {
            spe = poke_round(ctx.trunc_bits, spe, 1.5, 1.0);
        } else if it.archetype == ItemArchetype::IronBall {
            spe = poke_round(ctx.trunc_bits, spe, 0.5, 1.0);
        }
    }

    if p.status == StatusId::Par && !(ab_active && ab.has_flag(ability_flag::QUICK_FEET)) {
        spe = poke_round(ctx.trunc_bits, spe, 0.5, 1.0);
    }

    if state.sides[side_idx].tailwind_turns > 0 {
        spe = poke_round(ctx.trunc_bits, spe, 2.0, 1.0);
    }

    spe
}

#[inline]
pub fn effective_speed(
    ctx: &StaticContext,
    state: &PersistentState,
    side_idx: usize,
    poke_idx: usize,
) -> i32 {
    let spe = raw_effective_speed(ctx, state, side_idx, poke_idx);
    if state.field.trick_room_turns > 0 {
        if ctx.ruleset.trick_room_negates_speed {
            (-spe) as i32
        } else {
            trunc_num(ctx.trunc_bits, (10000 - spe) as f64, 13) as i32
        }
    } else if ctx.ruleset.trick_room_negates_speed {
        spe as i32
    } else {
        trunc_num(ctx.trunc_bits, spe as f64, 13) as i32
    }
}

pub fn resolve_move_type(
    ctx: &StaticContext,
    state: &PersistentState,
    trans: &[SideTurnTransient; 2],
    atk_side: usize,
    atk_idx: usize,
    mv: &MoveSpec,
) -> (TypeId, bool) {
    let sp = &ctx.sides[atk_side].team[atk_idx];
    let p = &state.sides[atk_side].pokemon[atk_idx];
    let st_tr = get_slot_trans(state, trans, atk_side, atk_idx);
    let ab = active_ability_spec_ctx(ctx, sp, p);
    let ab_active = p.ability_active && !p.gastro_acid;
    let mut move_type = mv.move_type;
    let mut ate_boosted = false;

    match mv.special_kind {
        MoveSpecialKind::WeatherBall => match effective_field_weather(ctx, state) {
            WeatherId::Sun => move_type = TypeId::Fire,
            WeatherId::Rain => move_type = TypeId::Water,
            WeatherId::Sand => move_type = TypeId::Rock,
            WeatherId::Snow => move_type = TypeId::Ice,
            WeatherId::None => {}
        },
        MoveSpecialKind::TerrainPulse => {
            if is_grounded(sp, p, st_tr.roosted, state) {
                match state.field.terrain {
                    TerrainId::Electric => move_type = TypeId::Electric,
                    TerrainId::Grassy => move_type = TypeId::Grass,
                    TerrainId::Misty => move_type = TypeId::Fairy,
                    TerrainId::Psychic => move_type = TypeId::Psychic,
                    TerrainId::None => {}
                }
            }
        }
        MoveSpecialKind::RagingBull => {
            let sid = active_species_id(sp, p);
            if sid == id_hash::TAUROS_PALDEA_COMBAT {
                move_type = TypeId::Fighting;
            } else if sid == id_hash::TAUROS_PALDEA_BLAZE {
                move_type = TypeId::Fire;
            } else if sid == id_hash::TAUROS_PALDEA_AQUA {
                move_type = TypeId::Water;
            }
        }
        MoveSpecialKind::AuraWheel => {
            move_type = if active_species_id(sp, p) == id_hash::MORPEKO_HANGRY {
                TypeId::Dark
            } else {
                TypeId::Electric
            };
        }
        _ => {}
    }

    if ab_active {
        if ab.ate_type != TypeId::None
            && move_type == TypeId::Normal
            && mv.category != MoveCategory::Status
            && mv.id_hash != id_hash::TECHNO_BLAST
            && mv.id_hash != id_hash::WEATHER_BALL
            && mv.id_hash != id_hash::TERRAIN_PULSE
        {
            move_type = ab.ate_type;
            ate_boosted = true;
        } else if ab.has_flag(ability_flag::LIQUID_VOICE) && (mv.flags & move_flag::SOUND) != 0 {
            move_type = TypeId::Water;
        }
    }

    if st_tr.electrified && mv.id_hash != id_hash::STRUGGLE {
        move_type = TypeId::Electric;
        ate_boosted = false;
    }

    (move_type, ate_boosted)
}

#[inline]
pub fn type_effectiveness(
    ctx: &StaticContext,
    move_type: TypeId,
    defender_types: [TypeId; 2],
    scrappy: bool,
    special_kind: MoveSpecialKind,
) -> (bool, i8) {
    if move_type == TypeId::None {
        return (false, 0);
    }
    let mut mod_sum: i32 = 0;
    for dt in defender_types {
        if dt == TypeId::None {
            continue;
        }
        if special_kind == MoveSpecialKind::FreezeDry && dt == TypeId::Water {
            mod_sum += 1;
            continue;
        }
        if scrappy
            && dt == TypeId::Ghost
            && (move_type == TypeId::Normal || move_type == TypeId::Fighting)
        {
            continue;
        }
        let e = ctx.type_effectiveness(move_type, dt);
        if e == -99 {
            return (true, 0);
        }
        mod_sum += e as i32;
    }
    if special_kind == MoveSpecialKind::FlyingPress {
        for dt in defender_types {
            if dt == TypeId::None {
                continue;
            }
            let e = ctx.type_effectiveness(TypeId::Flying, dt);
            if e == -99 {
                return (true, 0);
            }
            mod_sum += e as i32;
        }
    }
    (false, mod_sum.clamp(-6, 6) as i8)
}

#[inline]
pub fn has_pinch_boost(ab: &AbilitySpec, move_type: TypeId) -> bool {
    ab.pinch_type != TypeId::None && ab.pinch_type == move_type
}

fn has_active_field_ability(ctx: &StaticContext, state: &PersistentState, bit: usize) -> bool {
    for s in 0..2 {
        let side = &state.sides[s];
        for sl in 0..(side.active_len as usize).min(2) {
            let idx = side.active[sl];
            if idx < 0 {
                continue;
            }
            let p = &side.pokemon[idx as usize];
            if !p.fainted
                && p.ability_active
                && !p.gastro_acid
                && active_ability_spec(&ctx.sides[s].team[idx as usize], p).has_flag(bit)
            {
                return true;
            }
        }
    }
    false
}

fn count_active_side_ability(
    ctx: &StaticContext,
    state: &PersistentState,
    side_idx: usize,
    exclude_idx: usize,
    bit: usize,
) -> usize {
    let mut count = 0;
    let side = &state.sides[side_idx];
    for sl in 0..(side.active_len as usize).min(2) {
        let idx = side.active[sl];
        if idx < 0 || idx as usize == exclude_idx {
            continue;
        }
        let p = &side.pokemon[idx as usize];
        if !p.fainted
            && p.ability_active
            && !p.gastro_acid
            && active_ability_spec(&ctx.sides[side_idx].team[idx as usize], p).has_flag(bit)
        {
            count += 1;
        }
    }
    count
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DamageRollOptions {
    pub is_crit: bool,
    pub is_spread: bool,
    pub pinch_active: bool,
    pub multiscale_active: bool,
    pub bypass_protect: bool,
    pub resist_berry_active: bool,
    pub analytic_boost: bool,
    pub fickle_double: bool,
    pub base_power_override: u16,
    pub category_override: Option<MoveCategory>,
    pub contact_override: Option<bool>,
    pub parental_bond_second_hit: bool,
    pub tera_shell_active: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct DamageRollResult {
    pub immune: bool,
    pub type_mod: i8,
    pub effective_type: TypeId,
    pub rolls_len: u8,
    pub rolls: [u16; 16],
}

/// Zero-allocation binary key for per-turn `TurnScratch::damage_cache`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DamageCacheKey {
    pub atk_side: u8,
    pub atk_idx: u8,
    pub def_side: u8,
    pub def_idx: u8,
    pub move_id_hash: u64,
    pub flags: u32,
    pub atk_boosts: [i8; 5],
    pub def_boosts: [i8; 5],
    pub atk_status: StatusId,
    pub def_status: StatusId,
    pub weather: WeatherId,
    pub terrain: TerrainId,
    pub atk_types: [TypeId; 2],
    pub def_types: [TypeId; 2],
    pub bp_override: u16,
    pub dynamic_a: u16,
    pub dynamic_b: u16,
    pub extra_bits: u32,
}

#[allow(clippy::too_many_arguments)]
pub fn get_or_compute_damage_rolls(
    cache: &mut FxHashMap<DamageCacheKey, DamageRollResult>,
    ctx: &StaticContext,
    state: &PersistentState,
    trans: &[SideTurnTransient; 2],
    atk_side: usize,
    atk_idx: usize,
    def_side: usize,
    def_idx: usize,
    mv: &MoveSpec,
    opts: DamageRollOptions,
) -> DamageRollResult {
    let atk_p = &state.sides[atk_side].pokemon[atk_idx];
    let def_p = &state.sides[def_side].pokemon[def_idx];
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let def_sp = &ctx.sides[def_side].team[def_idx];
    let atk_tr = get_slot_trans(state, trans, atk_side, atk_idx);
    let def_tr = get_slot_trans(state, trans, def_side, def_idx);

    let effective_cat = opts.category_override.unwrap_or(mv.category);
    let is_phys = effective_cat == MoveCategory::Physical;
    let def_screen = if is_phys {
        state.sides[def_side].reflect_turns > 0 || state.sides[def_side].aurora_veil_turns > 0
    } else {
        state.sides[def_side].light_screen_turns > 0 || state.sides[def_side].aurora_veil_turns > 0
    };

    let mut flags: u32 = 0;
    if atk_p.mega_evolved {
        flags |= 1 << 0;
    }
    if def_p.mega_evolved {
        flags |= 1 << 1;
    }
    if opts.is_crit {
        flags |= 1 << 2;
    }
    if opts.is_spread {
        flags |= 1 << 3;
    }
    if opts.pinch_active {
        flags |= 1 << 4;
    }
    if opts.multiscale_active {
        flags |= 1 << 5;
    }
    if opts.bypass_protect {
        flags |= 1 << 6;
    }
    if opts.resist_berry_active {
        flags |= 1 << 7;
    }
    if atk_p.item_active {
        flags |= 1 << 8;
    }
    if def_p.item_active {
        flags |= 1 << 9;
    }
    if atk_p.flash_fire_active {
        flags |= 1 << 10;
    }
    if def_screen {
        flags |= 1 << 11;
    }
    if opts.analytic_boost {
        flags |= 1 << 12;
    }
    if opts.fickle_double {
        flags |= 1 << 13;
    }
    if opts.parental_bond_second_hit {
        flags |= 1 << 14;
    }
    if opts.tera_shell_active {
        flags |= 1 << 15;
    }
    if atk_p.charged {
        flags |= 1 << 16;
    }
    if atk_tr.electrified {
        flags |= 1 << 17;
    }
    if def_p.glaive_rush {
        flags |= 1 << 18;
    }
    if def_tr.switched_in_this_turn {
        flags |= 1 << 19;
    }
    if def_tr.moved_this_turn {
        flags |= 1 << 20;
    }
    if def_tr.damaged_this_turn > 0 {
        flags |= 1 << 21;
    }
    if atk_tr.damaged_this_turn > 0 {
        flags |= 1 << 22;
    }
    if atk_tr.stat_lowered_this_turn {
        flags |= 1 << 23;
    }
    if atk_p.last_move_failed {
        flags |= 1 << 24;
    }
    if atk_p.slow_start_turns > 0 {
        flags |= 1 << 25;
    }
    if state.field.wonder_room_turns > 0 {
        flags |= 1 << 26;
    }
    if state.field.magic_room_turns > 0 {
        flags |= 1 << 27;
    }
    if state.field.gravity_turns > 0 {
        flags |= 1 << 28;
    }
    if atk_p.gastro_acid {
        flags |= 1 << 29;
    }
    if def_p.gastro_acid {
        flags |= 1 << 30;
    }
    if atk_p.power_trick || def_p.power_trick {
        flags |= 1 << 31;
    }

    let (dynamic_a, dynamic_b) = match mv.special_kind {
        MoveSpecialKind::HpScaledBp
        | MoveSpecialKind::Brine
        | MoveSpecialKind::Flail
        | MoveSpecialKind::HardPress
        | MoveSpecialKind::CrushGrip => (atk_p.hp, def_p.hp),
        MoveSpecialKind::RageFist => (atk_p.times_attacked as u16, 0),
        MoveSpecialKind::LastRespects => (
            state.sides[atk_side]
                .pokemon
                .iter()
                .filter(|p| p.fainted)
                .count() as u16,
            0,
        ),
        MoveSpecialKind::GyroBall | MoveSpecialKind::ElectroBall => (
            raw_effective_speed(ctx, state, atk_side, atk_idx) as u16,
            raw_effective_speed(ctx, state, def_side, def_idx) as u16,
        ),
        _ => (0, 0),
    };

    let mut extra_bits: u32 = (atk_tr.helping_hand_count as u32)
        | ((atk_p.stat_override_mask as u32) << 4)
        | ((def_p.stat_override_mask as u32) << 10)
        | ((effective_cat as u32) << 16);
    if let Some(c) = opts.contact_override {
        extra_bits |= if c { 1 << 18 } else { 1 << 19 };
    }
    if mv.special_kind == MoveSpecialKind::StoredPower {
        // Pack positive boost sum
        let pos: u32 = atk_p
            .boosts
            .iter()
            .filter(|&&b| b > 0)
            .map(|&b| b as u32)
            .sum();
        extra_bits |= (pos & 0x3f) << 20;
    }
    if atk_sp.ability_spec.has_flag(ability_flag::SUPREME_OVERLORD) {
        let fallen = state.sides[atk_side]
            .pokemon
            .iter()
            .filter(|p| p.fainted)
            .count() as u32;
        extra_bits |= (fallen & 0x7) << 26;
    }
    // Track ally abilities on field (Fairy Aura / Steely Spirit / Friend Guard / Plus-Minus)
    let atk_ally_alive = ctx.active_count == 2
        && state.sides[atk_side]
            .active
            .iter()
            .filter(|&&i| i >= 0 && !state.sides[atk_side].pokemon[i as usize].fainted)
            .count()
            == 2;
    let def_ally_alive = ctx.active_count == 2
        && state.sides[def_side]
            .active
            .iter()
            .filter(|&&i| i >= 0 && !state.sides[def_side].pokemon[i as usize].fainted)
            .count()
            == 2;
    if atk_ally_alive {
        extra_bits |= 1 << 29;
    }
    if def_ally_alive {
        extra_bits |= 1 << 30;
    }

    // Only skip cache if stat_override_mask != 0 (rare Power Split/Guard Split)
    let use_cache = atk_p.stat_override_mask == 0 && def_p.stat_override_mask == 0;
    let key = DamageCacheKey {
        atk_side: atk_side as u8,
        atk_idx: atk_idx as u8,
        def_side: def_side as u8,
        def_idx: def_idx as u8,
        move_id_hash: mv.id_hash,
        flags,
        atk_boosts: [
            atk_p.boosts[0],
            atk_p.boosts[1],
            atk_p.boosts[2],
            atk_p.boosts[3],
            atk_p.boosts[4],
        ],
        def_boosts: [
            def_p.boosts[0],
            def_p.boosts[1],
            def_p.boosts[2],
            def_p.boosts[3],
            def_p.boosts[4],
        ],
        atk_status: atk_p.status,
        def_status: def_p.status,
        weather: effective_field_weather(ctx, state),
        terrain: state.field.terrain,
        atk_types: active_types(atk_sp, atk_p, atk_tr.roosted),
        def_types: active_types(def_sp, def_p, def_tr.roosted),
        bp_override: opts.base_power_override,
        dynamic_a,
        dynamic_b,
        extra_bits,
    };

    if use_cache {
        if let Some(&cached) = cache.get(&key) {
            return cached;
        }
    }

    let result = compute_damage_rolls(
        ctx, state, trans, atk_side, atk_idx, def_side, def_idx, mv, opts,
    );
    if use_cache {
        cache.insert(key, result);
    }
    result
}

#[allow(clippy::too_many_arguments)]
pub fn compute_damage_rolls(
    ctx: &StaticContext,
    state: &PersistentState,
    trans: &[SideTurnTransient; 2],
    atk_side: usize,
    atk_idx: usize,
    def_side: usize,
    def_idx: usize,
    mv: &MoveSpec,
    opts: DamageRollOptions,
) -> DamageRollResult {
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let def_sp = &ctx.sides[def_side].team[def_idx];
    let atk_p = &state.sides[atk_side].pokemon[atk_idx];
    let def_p = &state.sides[def_side].pokemon[def_idx];
    let atk_tr = get_slot_trans(state, trans, atk_side, atk_idx);
    let def_tr = get_slot_trans(state, trans, def_side, def_idx);

    let atk_types = active_types(atk_sp, atk_p, atk_tr.roosted);
    let def_types = active_types(def_sp, def_p, def_tr.roosted);
    let atk_stats = active_stats(atk_sp, atk_p);
    let def_stats = active_stats(def_sp, def_p);
    let atk_ab = active_ability_spec_ctx(ctx, atk_sp, atk_p);
    let def_ab = active_ability_spec_ctx(ctx, def_sp, def_p);
    let atk_ab_active = atk_p.ability_active && !atk_p.gastro_acid;
    let mold_breaker = atk_ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER);
    let def_ab_active = def_p.ability_active && !def_p.gastro_acid && !mold_breaker;
    let weather = effective_field_weather(ctx, state);
    let effective_category = opts.category_override.unwrap_or(mv.category);
    let base_contact = opts
        .contact_override
        .unwrap_or((mv.flags & move_flag::CONTACT) != 0);
    let makes_contact =
        base_contact && !(atk_ab_active && atk_ab.has_flag(ability_flag::LONG_REACH));
    let atk_item_spec = active_item_spec(atk_sp, atk_p);
    let def_item_spec = active_item_spec(def_sp, def_p);

    let (move_type, ate_boosted) = resolve_move_type(ctx, state, trans, atk_side, atk_idx, mv);

    let (eff_immune, eff_mod) = type_effectiveness(
        ctx,
        move_type,
        def_types,
        atk_ab_active && atk_ab.has_flag(ability_flag::SCRAPPY),
        mv.special_kind,
    );
    if eff_immune {
        return DamageRollResult {
            immune: true,
            type_mod: 0,
            effective_type: move_type,
            rolls_len: 0,
            rolls: [0; 16],
        };
    }
    let type_mod =
        if opts.tera_shell_active && def_ab_active && def_ab.has_flag(ability_flag::TERA_SHELL) {
            -1
        } else {
            eff_mod
        };

    // Fixed damage moves (Seismic Toss, Night Shade)
    if mv.fixed_damage_kind != 0 {
        let dmg = if mv.fixed_damage_kind == 1 {
            atk_sp.level as u16
        } else {
            mv.fixed_damage_value
        };
        let mut rolls = [0u16; 16];
        rolls[0] = dmg;
        return DamageRollResult {
            immune: false,
            type_mod,
            effective_type: move_type,
            rolls_len: 1,
            rolls,
        };
    }

    // Dynamic base power
    let mut base_power: i64 = if opts.base_power_override > 0 {
        opts.base_power_override as i64
    } else {
        mv.base_power as i64
    };

    match mv.special_kind {
        MoveSpecialKind::Facade if atk_p.status != StatusId::None => {
            base_power = (mv.base_power as i64) * 2;
        }
        MoveSpecialKind::Hex if def_p.status != StatusId::None => {
            base_power = (mv.base_power as i64) * 2;
        }
        MoveSpecialKind::Venoshock
            if def_p.status == StatusId::Psn || def_p.status == StatusId::Tox =>
        {
            base_power = (mv.base_power as i64) * 2;
        }
        MoveSpecialKind::Acrobatics if !atk_p.item_active => {
            base_power = (mv.base_power as i64) * 2;
        }
        MoveSpecialKind::Brine if (def_p.hp as i64) * 2 <= def_sp.max_hp as i64 => {
            base_power = (mv.base_power as i64) * 2;
        }
        MoveSpecialKind::WeatherBall if weather != WeatherId::None => {
            base_power = 100;
        }
        MoveSpecialKind::TerrainPulse
            if state.field.terrain != TerrainId::None
                && is_grounded(atk_sp, atk_p, atk_tr.roosted, state) =>
        {
            base_power = 100;
        }
        MoveSpecialKind::StoredPower => {
            let mut total_pos = 0i64;
            for b in atk_p.boosts {
                if b > 0 {
                    total_pos += b as i64;
                }
            }
            base_power = 20 + 20 * total_pos;
        }
        MoveSpecialKind::HpScaledBp => {
            base_power = ((150 * (atk_p.hp as i64)) / (atk_sp.max_hp as i64)).max(1);
        }
        MoveSpecialKind::WeightTarget => {
            let def_w = active_weight_hg(def_sp, def_p);
            base_power = if def_w >= 2000 {
                120
            } else if def_w >= 1000 {
                100
            } else if def_w >= 500 {
                80
            } else if def_w >= 250 {
                60
            } else if def_w >= 100 {
                40
            } else {
                20
            };
        }
        MoveSpecialKind::WeightRatio => {
            let ratio = active_weight_hg(atk_sp, atk_p) / active_weight_hg(def_sp, def_p).max(1);
            base_power = if ratio >= 5 {
                120
            } else if ratio >= 4 {
                100
            } else if ratio >= 3 {
                80
            } else if ratio >= 2 {
                60
            } else {
                40
            };
        }
        MoveSpecialKind::GyroBall => {
            let atk_spe = raw_effective_speed(ctx, state, atk_side, atk_idx);
            let def_spe = raw_effective_speed(ctx, state, def_side, def_idx);
            base_power = (25 * def_spe / atk_spe.max(1) + 1).min(150);
        }
        MoveSpecialKind::ElectroBall => {
            let atk_spe = raw_effective_speed(ctx, state, atk_side, atk_idx);
            let def_spe = raw_effective_speed(ctx, state, def_side, def_idx);
            let ratio = atk_spe / def_spe.max(1);
            base_power = if ratio >= 4 {
                150
            } else if ratio >= 3 {
                120
            } else if ratio >= 2 {
                80
            } else if ratio >= 1 {
                60
            } else {
                40
            };
        }
        MoveSpecialKind::Flail => {
            let ratio = ((48 * (atk_p.hp as i64)) / (atk_sp.max_hp as i64)).max(1);
            base_power = if ratio <= 1 {
                200
            } else if ratio <= 4 {
                150
            } else if ratio <= 9 {
                100
            } else if ratio <= 16 {
                80
            } else if ratio <= 32 {
                40
            } else {
                20
            };
        }
        MoveSpecialKind::HardPress => {
            let frac = (def_p.hp as i64) * 4096 / (def_sp.max_hp as i64);
            base_power = (((100 * (100 * frac) + 2048 - 1) / 4096) / 100).max(1);
        }
        MoveSpecialKind::CrushGrip => {
            let frac = (def_p.hp as i64) * 4096 / (def_sp.max_hp as i64);
            base_power = (((120 * (100 * frac) + 2048 - 1) / 4096) / 100).max(1);
        }
        MoveSpecialKind::LastRespects => {
            let fainted = state.sides[atk_side]
                .pokemon
                .iter()
                .filter(|p| p.fainted)
                .count() as i64;
            base_power = 50 + 50 * fainted;
        }
        MoveSpecialKind::RageFist => {
            base_power = 50 + 50 * (atk_p.times_attacked.min(6) as i64);
        }
        MoveSpecialKind::Payback if def_tr.moved_this_turn || def_tr.switched_in_this_turn => {
            base_power = (mv.base_power as i64) * 2;
        }
        MoveSpecialKind::Avalanche
            if atk_tr.damaged_this_turn > 0 && atk_tr.damaged_by_side == def_side as i8 =>
        {
            base_power = (mv.base_power as i64) * 2;
        }
        MoveSpecialKind::Assurance if def_tr.damaged_this_turn > 0 => {
            base_power = (mv.base_power as i64) * 2;
        }
        MoveSpecialKind::LashOut if atk_tr.stat_lowered_this_turn => {
            base_power = (mv.base_power as i64) * 2;
        }
        MoveSpecialKind::StompingTantrum if atk_p.last_move_failed => {
            base_power = (mv.base_power as i64) * 2;
        }
        MoveSpecialKind::FickleBeam if opts.fickle_double => {
            base_power = (mv.base_power as i64) * 2;
        }
        MoveSpecialKind::GravApple if state.field.gravity_turns > 0 => {
            base_power = poke_round(ctx.trunc_bits, base_power, 1.5, 1.0);
        }
        MoveSpecialKind::ExpandingForce
            if state.field.terrain == TerrainId::Psychic
                && is_grounded(atk_sp, atk_p, atk_tr.roosted, state) =>
        {
            base_power = poke_round(ctx.trunc_bits, base_power, 1.5, 1.0);
        }
        MoveSpecialKind::RisingVoltage
            if state.field.terrain == TerrainId::Electric
                && is_grounded(def_sp, def_p, def_tr.roosted, state) =>
        {
            base_power *= 2;
        }
        _ => {
            if mv.id_hash == id_hash::MISTY_EXPLOSION
                && state.field.terrain == TerrainId::Misty
                && is_grounded(atk_sp, atk_p, atk_tr.roosted, state)
            {
                base_power = poke_round(ctx.trunc_bits, base_power, 1.5, 1.0);
            }
        }
    }

    base_power = base_power.max(1);

    // BasePower modifiers
    let effective_weather = if atk_ab_active && atk_ab.has_flag(ability_flag::MEGA_SOL) {
        WeatherId::Sun
    } else {
        weather
    };
    if mv.special_kind == MoveSpecialKind::SolarBeam
        && effective_weather != WeatherId::None
        && effective_weather != WeatherId::Sun
    {
        base_power = poke_round(ctx.trunc_bits, base_power, 0.5, 1.0);
    }
    if (mv.flags & move_flag::KNOCK_OFF) != 0
        && def_p.item_active
        && def_item_spec.id_hash != 0
        && def_item_spec.removable
    {
        base_power = poke_round(ctx.trunc_bits, base_power, 1.5, 1.0);
    }
    if atk_p.charged && move_type == TypeId::Electric {
        base_power = poke_round(ctx.trunc_bits, base_power, 2.0, 1.0);
    }
    for _ in 0..atk_tr.helping_hand_count {
        base_power = poke_round(ctx.trunc_bits, base_power, 1.5, 1.0);
    }
    if ate_boosted {
        base_power = poke_round(ctx.trunc_bits, base_power, 4915.0, 4096.0);
    }
    if move_type == TypeId::Fairy && has_active_field_ability(ctx, state, ability_flag::FAIRY_AURA)
    {
        base_power = poke_round(ctx.trunc_bits, base_power, 5448.0, 4096.0);
    }
    if move_type == TypeId::Steel {
        let ss_count = usize::from(atk_ab_active && atk_ab.has_flag(ability_flag::STEELY_SPIRIT))
            + count_active_side_ability(ctx, state, atk_side, atk_idx, ability_flag::STEELY_SPIRIT);
        for _ in 0..ss_count {
            base_power = poke_round(ctx.trunc_bits, base_power, 1.5, 1.0);
        }
    }
    if atk_ab_active {
        if atk_ab.has_flag(ability_flag::TECHNICIAN) && base_power <= 60 {
            base_power = poke_round(ctx.trunc_bits, base_power, 1.5, 1.0);
        }
        if atk_ab.has_flag(ability_flag::TOUGH_CLAWS) && makes_contact {
            base_power = poke_round(ctx.trunc_bits, base_power, 5325.0, 4096.0);
        }
        if atk_ab.has_flag(ability_flag::SHEER_FORCE) && mv.has_secondary_effect() {
            base_power = poke_round(ctx.trunc_bits, base_power, 5325.0, 4096.0);
        }
        if atk_ab.has_flag(ability_flag::SHARPNESS) && (mv.flags & move_flag::SLICING) != 0 {
            base_power = poke_round(ctx.trunc_bits, base_power, 1.5, 1.0);
        }
        if atk_ab.has_flag(ability_flag::STRONG_JAW) && (mv.flags & move_flag::BITE) != 0 {
            base_power = poke_round(ctx.trunc_bits, base_power, 1.5, 1.0);
        }
        if atk_ab.has_flag(ability_flag::IRON_FIST) && (mv.flags & move_flag::PUNCH) != 0 {
            base_power = poke_round(ctx.trunc_bits, base_power, 4915.0, 4096.0);
        }
        if atk_ab.has_flag(ability_flag::MEGA_LAUNCHER) && (mv.flags & move_flag::PULSE) != 0 {
            base_power = poke_round(ctx.trunc_bits, base_power, 1.5, 1.0);
        }
        if atk_ab.has_flag(ability_flag::RECKLESS)
            && (mv.recoil_num > 0 || mv.special_kind == MoveSpecialKind::CrashRecoil)
        {
            base_power = poke_round(ctx.trunc_bits, base_power, 4915.0, 4096.0);
        }
        if atk_ab.has_flag(ability_flag::PUNK_ROCK) && (mv.flags & move_flag::SOUND) != 0 {
            base_power = poke_round(ctx.trunc_bits, base_power, 5325.0, 4096.0);
        }
        if atk_ab.has_flag(ability_flag::TOXIC_BOOST)
            && effective_category == MoveCategory::Physical
            && (atk_p.status == StatusId::Psn || atk_p.status == StatusId::Tox)
        {
            base_power = poke_round(
                ctx.trunc_bits,
                base_power,
                ctx.ruleset.toxic_boost_multiplier,
                1.0,
            );
        }
        if atk_ab.has_flag(ability_flag::ANALYTIC) && opts.analytic_boost {
            base_power = poke_round(ctx.trunc_bits, base_power, 5325.0, 4096.0);
        }
        if atk_ab.has_flag(ability_flag::RIVALRY) && atk_sp.gender != 0 && def_sp.gender != 0 {
            let mult = if atk_sp.gender == def_sp.gender {
                1.25
            } else {
                0.75
            };
            base_power = poke_round(ctx.trunc_bits, base_power, mult, 1.0);
        }
        if atk_ab.has_flag(ability_flag::SUPREME_OVERLORD) {
            let fallen = state.sides[atk_side]
                .pokemon
                .iter()
                .filter(|p| p.fainted)
                .count()
                .min(5);
            if fallen > 0 {
                base_power = poke_round(
                    ctx.trunc_bits,
                    base_power,
                    SUPREME_OVERLORD_MODS[fallen],
                    4096.0,
                );
            }
        }
        if atk_ab.has_flag(ability_flag::SAND_FORCE)
            && weather == WeatherId::Sand
            && matches!(move_type, TypeId::Rock | TypeId::Ground | TypeId::Steel)
        {
            base_power = poke_round(ctx.trunc_bits, base_power, 5325.0, 4096.0);
        }
    }
    if def_ab_active && def_ab.has_flag(ability_flag::DRY_SKIN) && move_type == TypeId::Fire {
        base_power = poke_round(ctx.trunc_bits, base_power, 5120.0, 4096.0);
    }
    if is_item_effect_active(state, atk_sp, atk_p) {
        match atk_item_spec.archetype {
            ItemArchetype::TypeBoost if atk_item_spec.affected_type == move_type => {
                base_power = poke_round(ctx.trunc_bits, base_power, 4915.0, 4096.0);
            }
            ItemArchetype::MuscleBand if effective_category == MoveCategory::Physical => {
                base_power = poke_round(ctx.trunc_bits, base_power, 4505.0, 4096.0);
            }
            ItemArchetype::WiseGlasses if effective_category == MoveCategory::Special => {
                base_power = poke_round(ctx.trunc_bits, base_power, 4505.0, 4096.0);
            }
            ItemArchetype::NormalGem if move_type == TypeId::Normal => {
                base_power = poke_round(ctx.trunc_bits, base_power, 5325.0, 4096.0);
            }
            _ => {}
        }
    }

    // Terrain base power modifiers
    let atk_grounded = is_grounded(atk_sp, atk_p, atk_tr.roosted, state);
    let def_grounded = is_grounded(def_sp, def_p, def_tr.roosted, state);
    if atk_grounded
        && ((state.field.terrain == TerrainId::Electric && move_type == TypeId::Electric)
            || (state.field.terrain == TerrainId::Grassy && move_type == TypeId::Grass)
            || (state.field.terrain == TerrainId::Psychic && move_type == TypeId::Psychic))
    {
        base_power = poke_round(ctx.trunc_bits, base_power, 5325.0, 4096.0);
    }
    if def_grounded {
        if state.field.terrain == TerrainId::Misty && move_type == TypeId::Dragon {
            base_power = poke_round(ctx.trunc_bits, base_power, 0.5, 1.0);
        }
        if state.field.terrain == TerrainId::Grassy
            && (mv.id_hash == id_hash::EARTHQUAKE || mv.id_hash == id_hash::BULLDOZE)
        {
            base_power = poke_round(ctx.trunc_bits, base_power, 0.5, 1.0);
        }
    }
    base_power = base_power.max(1);

    // Offensive / Defensive stat selection
    let is_phys = effective_category == MoveCategory::Physical;
    let use_def_for_atk = mv.special_kind == MoveSpecialKind::BodyPress;
    let use_target_atk = mv.special_kind == MoveSpecialKind::FoulPlay;
    let target_phys_def = is_phys || mv.special_kind == MoveSpecialKind::Psyshock;
    let wonder_room = state.field.wonder_room_turns > 0;
    let eff_target_phys_def = if wonder_room {
        !target_phys_def
    } else {
        target_phys_def
    };

    let mut atk_boost = if use_target_atk {
        def_p.boosts[0]
    } else if use_def_for_atk {
        atk_p.boosts[1]
    } else {
        atk_p.boosts[if is_phys { 0 } else { 2 }]
    };
    let mut def_boost = def_p.boosts[if target_phys_def { 1 } else { 3 }];

    if def_ab_active && def_ab.has_flag(ability_flag::UNAWARE) {
        atk_boost = 0;
    }
    if def_boost != 0
        && (mv.ignores_defense_and_evasion_stages()
            || (atk_ab_active && atk_ab.has_flag(ability_flag::UNAWARE)))
    {
        def_boost = 0;
    }
    if opts.is_crit {
        if atk_boost < 0 {
            atk_boost = 0;
        }
        if def_boost > 0 {
            def_boost = 0;
        }
    }

    let raw_atk_base = if use_target_atk {
        def_stats.atk
    } else if use_def_for_atk {
        atk_stats.def
    } else if is_phys {
        atk_stats.atk
    } else {
        atk_stats.spa
    };
    let raw_def_base = if eff_target_phys_def {
        def_stats.def
    } else {
        def_stats.spd
    };

    let mut attack = apply_boost_to_stat(raw_atk_base, atk_boost);
    let mut defense = apply_boost_to_stat(raw_def_base, def_boost);

    // ModifyAtk / ModifySpA
    if atk_ab_active {
        if opts.pinch_active && has_pinch_boost(atk_ab, move_type) {
            attack = poke_round(ctx.trunc_bits, attack, 1.5, 1.0);
        }
        if atk_ab.offense_type_boost_type != TypeId::None
            && atk_ab.offense_type_boost_type == move_type
        {
            let den = if atk_ab.offense_type_boost_den > 0 {
                atk_ab.offense_type_boost_den as f64
            } else {
                1.0
            };
            attack = poke_round(
                ctx.trunc_bits,
                attack,
                atk_ab.offense_type_boost_mult as f64,
                den,
            );
        }
        if atk_ab.has_flag(ability_flag::HUGE_POWER) && is_phys && !use_def_for_atk {
            attack = poke_round(ctx.trunc_bits, attack, 2.0, 1.0);
        }
        if atk_ab.has_flag(ability_flag::SLOW_START)
            && is_phys
            && !use_def_for_atk
            && atk_p.slow_start_turns > 0
        {
            attack = poke_round(ctx.trunc_bits, attack, 0.5, 1.0);
        }
        if atk_ab.has_flag(ability_flag::GUTS)
            && is_phys
            && !use_def_for_atk
            && atk_p.status != StatusId::None
        {
            attack = poke_round(ctx.trunc_bits, attack, 1.5, 1.0);
        }
        if atk_ab.has_flag(ability_flag::HUSTLE) && is_phys && !use_def_for_atk {
            attack = poke_round(ctx.trunc_bits, attack, 1.5, 1.0);
        }
        if atk_ab.has_flag(ability_flag::WATER_BUBBLE) && move_type == TypeId::Water {
            attack = poke_round(ctx.trunc_bits, attack, 2.0, 1.0);
        }
        if atk_ab.has_flag(ability_flag::SOLAR_POWER) && !is_phys && weather == WeatherId::Sun {
            attack = poke_round(ctx.trunc_bits, attack, 1.5, 1.0);
        }
        if atk_ab.has_flag(ability_flag::STAKEOUT) && def_tr.switched_in_this_turn {
            attack = poke_round(ctx.trunc_bits, attack, 2.0, 1.0);
        }
        if atk_ab.has_flag(ability_flag::PLUS_MINUS)
            && !is_phys
            && count_active_side_ability(ctx, state, atk_side, atk_idx, ability_flag::PLUS_MINUS)
                > 0
        {
            attack = poke_round(ctx.trunc_bits, attack, 1.5, 1.0);
        }
    }
    if atk_p.flash_fire_active && move_type == TypeId::Fire {
        attack = poke_round(ctx.trunc_bits, attack, 1.5, 1.0);
    }
    if is_item_effect_active(state, atk_sp, atk_p) {
        match atk_item_spec.archetype {
            ItemArchetype::LightBall if active_species_id(atk_sp, atk_p) == id_hash::PIKACHU => {
                attack = poke_round(ctx.trunc_bits, attack, 2.0, 1.0);
            }
            ItemArchetype::ChoiceBand if is_phys && !use_def_for_atk => {
                attack = poke_round(ctx.trunc_bits, attack, 1.5, 1.0);
            }
            ItemArchetype::ChoiceSpecs if !is_phys && !use_def_for_atk => {
                attack = poke_round(ctx.trunc_bits, attack, 1.5, 1.0);
            }
            _ => {}
        }
    }
    if def_ab_active {
        if def_ab.has_flag(ability_flag::THICK_FAT)
            && (move_type == TypeId::Fire || move_type == TypeId::Ice)
        {
            attack = poke_round(ctx.trunc_bits, attack, 0.5, 1.0);
        }
        if def_ab.has_flag(ability_flag::HEATPROOF) && move_type == TypeId::Fire {
            attack = poke_round(ctx.trunc_bits, attack, 0.5, 1.0);
        }
        if def_ab.has_flag(ability_flag::WATER_BUBBLE) && move_type == TypeId::Fire {
            attack = poke_round(ctx.trunc_bits, attack, 0.5, 1.0);
        }
        if def_ab.has_flag(ability_flag::PURIFYING_SALT) && move_type == TypeId::Ghost {
            attack = poke_round(ctx.trunc_bits, attack, 0.5, 1.0);
        }
        if def_ab.has_flag(ability_flag::FUR_COAT) && target_phys_def {
            defense = poke_round(ctx.trunc_bits, defense, 2.0, 1.0);
        }
        if def_ab.has_flag(ability_flag::MARVEL_SCALE)
            && target_phys_def
            && def_p.status != StatusId::None
        {
            defense = poke_round(ctx.trunc_bits, defense, 1.5, 1.0);
        }
        if def_ab.has_flag(ability_flag::GRASS_PELT)
            && target_phys_def
            && state.field.terrain == TerrainId::Grassy
        {
            defense = poke_round(ctx.trunc_bits, defense, 1.5, 1.0);
        }
    }
    if !target_phys_def
        && is_item_effect_active(state, def_sp, def_p)
        && def_item_spec.archetype == ItemArchetype::AssaultVest
    {
        defense = poke_round(ctx.trunc_bits, defense, 1.5, 1.0);
    }

    // Weather defense boosts
    if weather == WeatherId::Sand && !target_phys_def && has_type(def_types, TypeId::Rock) {
        defense = poke_round(ctx.trunc_bits, defense, 1.5, 1.0);
    }
    if weather == WeatherId::Snow && target_phys_def && has_type(def_types, TypeId::Ice) {
        defense = poke_round(ctx.trunc_bits, defense, 1.5, 1.0);
    }

    // Base damage formula: int(int(int(2 * L / 5 + 2) * P * A / D) / 50) + 2
    let level_term = trunc_num(ctx.trunc_bits, 2.0 * (atk_sp.level as f64) / 5.0 + 2.0, 0);
    let num1 = trunc_num(
        ctx.trunc_bits,
        (level_term as f64) * (base_power as f64) * (attack as f64),
        0,
    );
    let num2 = trunc_num(ctx.trunc_bits, (num1 as f64) / (defense as f64), 0);
    let mut base_damage = trunc_num(ctx.trunc_bits, (num2 as f64) / 50.0, 0) + 2;

    if opts.is_spread {
        base_damage = poke_round(ctx.trunc_bits, base_damage, 0.75, 1.0);
    }

    if effective_weather == WeatherId::Sun {
        if move_type == TypeId::Fire {
            base_damage = poke_round(ctx.trunc_bits, base_damage, 1.5, 1.0);
        } else if move_type == TypeId::Water {
            base_damage = poke_round(ctx.trunc_bits, base_damage, 0.5, 1.0);
        }
    } else if effective_weather == WeatherId::Rain {
        if move_type == TypeId::Water {
            base_damage = poke_round(ctx.trunc_bits, base_damage, 1.5, 1.0);
        } else if move_type == TypeId::Fire {
            base_damage = poke_round(ctx.trunc_bits, base_damage, 0.5, 1.0);
        }
    }

    if opts.is_crit {
        base_damage = trunc_num(ctx.trunc_bits, (base_damage as f64) * 1.5, 0);
    }

    let is_stab = has_type(atk_types, move_type);
    let stab_mult = if is_stab {
        if atk_ab_active && atk_ab.has_flag(ability_flag::ADAPTABILITY) {
            2.0
        } else {
            1.5
        }
    } else {
        1.0
    };
    let is_burned_phys = atk_p.status == StatusId::Brn
        && is_phys
        && !(atk_ab_active && atk_ab.has_flag(ability_flag::GUTS))
        && mv.special_kind != MoveSpecialKind::Facade;
    let has_life_orb = is_item_effect_active(state, atk_sp, atk_p)
        && atk_item_spec.archetype == ItemArchetype::LifeOrb;
    let has_expert_belt = is_item_effect_active(state, atk_sp, atk_p)
        && atk_item_spec.archetype == ItemArchetype::ExpertBelt
        && type_mod > 0;
    let has_infiltrator = atk_ab_active && atk_ab.has_flag(ability_flag::INFILTRATOR);
    let has_screen = !opts.is_crit
        && !has_infiltrator
        && if is_phys {
            state.sides[def_side].reflect_turns > 0 || state.sides[def_side].aurora_veil_turns > 0
        } else {
            state.sides[def_side].light_screen_turns > 0
                || state.sides[def_side].aurora_veil_turns > 0
        };
    let friend_guard_count = if !mold_breaker {
        count_active_side_ability(ctx, state, def_side, def_idx, ability_flag::FRIEND_GUARD)
    } else {
        0
    };

    let mut rolls = [0u16; 16];
    for (r, roll_slot) in rolls.iter_mut().enumerate() {
        let mut d = trunc_num(
            ctx.trunc_bits,
            (trunc_num(ctx.trunc_bits, (base_damage as f64) * ((100 - r) as f64), 0) as f64)
                / 100.0,
            0,
        );
        if is_stab {
            d = poke_round(ctx.trunc_bits, d, stab_mult, 1.0);
        }
        if type_mod > 0 {
            for _ in 0..type_mod {
                d *= 2;
            }
        } else if type_mod < 0 {
            for _ in type_mod..0 {
                d = trunc_num(ctx.trunc_bits, (d as f64) / 2.0, 0);
            }
        }
        if is_burned_phys {
            d = poke_round(ctx.trunc_bits, d, 0.5, 1.0);
        }

        // Final ModifyDamage chain
        if opts.parental_bond_second_hit {
            d = poke_round(ctx.trunc_bits, d, 0.25, 1.0);
        }
        if def_p.glaive_rush {
            d = poke_round(ctx.trunc_bits, d, 2.0, 1.0);
        }
        if has_screen {
            let num = if ctx.game_type == GameType::Doubles {
                2732.0
            } else {
                2048.0
            };
            d = poke_round(ctx.trunc_bits, d, num, 4096.0);
        }
        if opts.multiscale_active && def_ab_active && def_ab.has_flag(ability_flag::MULTISCALE) {
            d = poke_round(ctx.trunc_bits, d, 0.5, 1.0);
        }
        if def_ab_active {
            if def_ab.has_flag(ability_flag::AURA_GUARD) && makes_contact {
                d = poke_round(ctx.trunc_bits, d, 0.5, 1.0);
            }
            if def_ab.has_flag(ability_flag::FILTER) && type_mod > 0 {
                d = poke_round(ctx.trunc_bits, d, 0.75, 1.0);
            }
            if def_ab.has_flag(ability_flag::FLUFFY) {
                if makes_contact {
                    d = poke_round(ctx.trunc_bits, d, 0.5, 1.0);
                }
                if move_type == TypeId::Fire {
                    d = poke_round(ctx.trunc_bits, d, 2.0, 1.0);
                }
            }
            if def_ab.has_flag(ability_flag::ICE_SCALES)
                && effective_category == MoveCategory::Special
            {
                d = poke_round(ctx.trunc_bits, d, 0.5, 1.0);
            }
            if def_ab.has_flag(ability_flag::PUNK_ROCK) && (mv.flags & move_flag::SOUND) != 0 {
                d = poke_round(ctx.trunc_bits, d, 0.5, 1.0);
            }
        }
        for _ in 0..friend_guard_count {
            d = poke_round(ctx.trunc_bits, d, 0.75, 1.0);
        }
        if atk_ab_active {
            if atk_ab.has_flag(ability_flag::SNIPER) && opts.is_crit {
                d = poke_round(ctx.trunc_bits, d, 1.5, 1.0);
            }
            if atk_ab.has_flag(ability_flag::TINTED_LENS) && type_mod < 0 {
                d = poke_round(ctx.trunc_bits, d, 2.0, 1.0);
            }
        }
        if has_expert_belt {
            d = poke_round(ctx.trunc_bits, d, 4915.0, 4096.0);
        }
        if has_life_orb {
            d = poke_round(ctx.trunc_bits, d, 5324.0, 4096.0);
        }
        if opts.resist_berry_active {
            d = poke_round(ctx.trunc_bits, d, 0.5, 1.0);
            if def_p.ability_active && !def_p.gastro_acid && def_ab.has_flag(ability_flag::RIPEN) {
                d = poke_round(ctx.trunc_bits, d, 0.5, 1.0);
            }
        }
        if opts.bypass_protect && ctx.ruleset.protect_bypass_multiplier != 1.0 {
            d = poke_round(
                ctx.trunc_bits,
                d,
                ctx.ruleset.protect_bypass_multiplier,
                1.0,
            );
        }

        if d == 0 {
            d = 1;
        }
        // Preserve rule-defined truncation, then cap the roll to the largest possible HP loss.
        *roll_slot = trunc_num(ctx.trunc_bits, d as f64, 16).min(i64::from(u16::MAX)) as u16;
    }

    DamageRollResult {
        immune: false,
        type_mod,
        effective_type: move_type,
        rolls_len: 16,
        rolls,
    }
}
