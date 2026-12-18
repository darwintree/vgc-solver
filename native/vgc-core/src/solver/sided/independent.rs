//! Admission for composing a turn from independent native move results.
//! The caller must also require a factored PP template for the full horizon
//! and discard every branch with a surviving status before the next action.

use crate::context::{
    ability_flag, feature_bit, fnv1a_id, id_hash, move_flag as flag, AbilitySpec, GameType,
    ItemArchetype, MoveCategory, MoveSpec, MoveSpecialKind as Kind, MoveTargetType as Target,
    RulesetId, StaticContext, StaticPokemonData, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::engine::speed::effective_poke_speed;
use crate::state::{BattlePhase, FieldState, PersistentState, PokemonState, SideState};

fn local_ability(ab: &AbilitySpec) -> bool {
    // Weather/terrain speed multipliers stay dormant. A plain type immunity
    // is local, but native redirection also checks the ability ID directly.
    let mut flags = ab.flags;
    for bit in [
        ability_flag::TOUGH_CLAWS,
        ability_flag::STAMINA,
        ability_flag::NO_OP_IN_BATTLE,
    ] {
        flags[bit / 64] &= !(1u64 << (bit % 64));
    }
    flags == [0; 3]
        && ab.supported
        && ab.opt_flags == 0
        && ab.opt_hp_threshold == 0
        && ab.feature_bits & !feature_bit::STAMINA == 0
        && ab.sets_weather == WeatherId::None
        && ab.sets_terrain == TerrainId::None
        && ab.pinch_type == TypeId::None
        && ab.ate_type == TypeId::None
        && ab.offense_type_boost_type == TypeId::None
        && ab.immune_boost_stat == 255
        && ab.immune_boost_stages == 0
        && ab.embody_aspect_stat == 255
        && ab.contact_status == StatusId::None
        && ab.contact_status_chance == 0
        && ab.id_hash != fnv1a_id(b"lightningrod")
        && ab.id_hash != fnv1a_id(b"stormdrain")
        && ab.id_hash != id_hash::SIMPLE
}

fn local_boosts(b: &[i8; 7]) -> bool {
    // Defense, special attack, special defense and accuracy only.
    b[0] == 0 && b[4] == 0 && b[6] == 0 && b.iter().all(|x| (-6..=6).contains(x))
}

fn local_move(m: &MoveSpec, slowest: bool) -> bool {
    const CAN_BE_SPECIAL: u8 = 1 << 6;
    const DRAIN_AND_HEAL: u8 = (1 << 0) | (1 << 1);
    const TAGS: u32 = flag::CONTACT
        | flag::PROTECTABLE
        | flag::SOUND
        | flag::SLICING
        | flag::BITE
        | flag::PUNCH
        | flag::PULSE
        | flag::BULLET
        | flag::BYPASS_SUB
        | flag::FAIL_ENCORE
        | flag::FAIL_COPYCAT
        | flag::NO_SLEEP_TALK
        | flag::FAIL_INSTRUCT;
    if m.sets_weather != WeatherId::None
        || m.sets_terrain != TerrainId::None
        || m.recoil_num != 0
        || m.recoil_den != 0
        || m.multihit_min != 0
        || m.multihit_max != 0
        || m.fixed_damage_kind != 0
        || m.opt_hp_monotone != 0
        || m.accuracy > 100
        || matches!(
            m.id_hash,
            id_hash::STRUGGLE | id_hash::JAW_LOCK | id_hash::PHANTOM_FORCE
        )
    {
        return false;
    }
    if m.special_kind == Kind::Protect {
        return m.category == MoveCategory::Status
            && m.target == Target::SelfTarget
            && m.priority == 4
            && m.flags & flag::PROTECT != 0
            && m.flags & !(flag::PROTECT | flag::FAIL_COPYCAT) == 0
            && m.volatile_status == 0
            && m.status_inflict == StatusId::None
            && m.secondaries.is_empty()
            && !m.has_self_boosts
            && !m.has_target_boosts
            && m.drain_num == 0
            && m.drain_den == 0
            && m.opt_flags == 0;
    }
    let single = matches!(m.target, Target::Normal | Target::Any | Target::AdjacentFoe);
    // Protect precedes all attacks. Every pending target of Sucker Punch
    // therefore has a damaging command, so its pending bit suffices.
    let sucker = m.special_kind == Kind::SuckerPunch;
    if m.category == MoveCategory::Status
        || m.id_hash == id_hash::DIRE_CLAW
        || m.base_power == 0
        || m.flags & !(TAGS | flag::SUCKER_PUNCH) != 0
        || (m.flags & flag::SUCKER_PUNCH != 0) != sucker
        || !match m.special_kind {
            Kind::Standard => m.priority == 0 && (single || m.target == Target::AllAdjacentFoes),
            Kind::SuckerPunch => m.priority == 1 && single,
            Kind::ElectroShot => m.priority == 0 && single,
            _ => false,
        }
    {
        return false;
    }
    // All ordinary attacks have priority zero. No later action can observe
    // a flinch or hit the user after it drains.
    let last = slowest && m.priority == 0 && m.special_kind == Kind::Standard;
    let drain = m.drain_num != 0;
    let allowed = CAN_BE_SPECIAL | if drain { DRAIN_AND_HEAL } else { 0 };
    // The ABI encodes flinch as 2 on a move and 1 on a secondary.
    drain == (m.drain_den != 0)
        && (!drain || (last && single))
        && (m.volatile_status == 0 || (last && m.volatile_status == 2))
        && m.opt_flags & !allowed == 0
        && local_boosts(&m.self_boosts)
        && local_boosts(&m.target_boosts)
        && m.secondaries.iter().all(|e| {
            e.chance <= 100
                && (e.volatile_status == 0 || (last && e.volatile_status == 1))
                && local_boosts(&e.boosts)
                && local_boosts(&e.self_boosts)
        })
}

fn local_member(mon: &StaticPokemonData, p: &PokemonState) -> bool {
    // Admit only state carried by the board or frozen for this whole search.
    let plain = PokemonState {
        hp: p.hp,
        pp: p.pp,
        pp_len: p.pp_len,
        boosts: p.boosts,
        ability_active: p.ability_active,
        item_active: p.item_active,
        protect_streak: p.protect_streak,
        charging_move_idx: p.charging_move_idx,
        ..Default::default()
    };
    if p != &plain
        || p.hp == 0
        || p.hp > mon.max_hp
        || p.protect_streak > 6
        || !local_boosts(&p.boosts)
        || !(1..=4).contains(&mon.moves.len())
        || usize::from(p.pp_len) != mon.moves.len()
        || mon.mega_forme.is_some()
        || !mon.alt_formes.is_empty()
        || mon.item_spec.opt_flags != 0
        || mon.item_spec.is_berry
        || !local_ability(&mon.ability_spec)
    {
        return false;
    }
    if p.charging_move_idx != -1
        && !mon
            .moves
            .get(p.charging_move_idx as usize)
            .is_some_and(|m| m.special_kind == Kind::ElectroShot)
    {
        return false;
    }
    // No projected HP may exceed the starting HP of a non-healing holder.
    // A sash below full HP can then never be consumed.
    match mon.item_spec.archetype {
        ItemArchetype::None | ItemArchetype::MegaStone => true,
        ItemArchetype::FocusSash => {
            !p.item_active || (p.hp < mon.max_hp && mon.moves.iter().all(|m| m.drain_num == 0))
        }
        _ => false,
    }
}

pub(super) fn supported(ctx: &StaticContext, s: &PersistentState) -> bool {
    if ctx.ruleset.id != RulesetId::Champions
        || ctx.game_type != GameType::Doubles
        || ctx.active_count != 2
        || s.phase != BattlePhase::Turn
        || s.field != FieldState::default()
    {
        return false;
    }
    for (team, side) in ctx.sides.iter().zip(&s.sides) {
        if team.team.len() != 2 || side.pokemon.len() != 2 {
            return false;
        }
        let plain = SideState {
            active: [0, 1],
            active_len: 2,
            mega_used: side.mega_used,
            pokemon: side.pokemon.clone(),
            ..Default::default()
        };
        if side != &plain
            || !team
                .team
                .iter()
                .zip(&side.pokemon)
                .all(|(m, p)| local_member(m, p))
        {
            return false;
        }
    }
    let speeds: [i32; 4] = std::array::from_fn(|i| effective_poke_speed(ctx, s, i / 2, i % 2));
    let slowest = *speeds.iter().min().unwrap();
    speeds.iter().enumerate().all(|(i, &speed)| {
        !speeds[..i].contains(&speed)
            && ctx.sides[i / 2].team[i % 2].moves.iter().all(|m| {
                local_move(m, speed == slowest)
                    && (m.special_kind != Kind::Protect
                        || ctx.feature_mask & feature_bit::PROTECT_STALL != 0)
            })
    }) && super::admission::can_factor(ctx, s, 1)
}
