//! Terrain inertness static audit for protect contraction.

use smallvec::SmallVec;

use crate::context::{
    ability_flag, fnv1a_id, AbilitySpec, ItemArchetype, MoveCategory, MoveSpecialKind,
    MoveTargetType, StaticContext, StaticPokemonData, StatusId, TerrainId, TypeId,
};
use crate::engine::damage::{active_ability_spec_ctx, active_item_spec};
use crate::state::PersistentState;

fn abilities(sp: &StaticPokemonData) -> SmallVec<[&AbilitySpec; 3]> {
    let mut out: SmallVec<[&AbilitySpec; 3]> = SmallVec::new();
    out.push(&sp.ability_spec);
    if let Some(mega) = &sp.mega_forme {
        out.push(&mega.ability_spec);
    }
    out
}

pub(super) fn alive_bench(state: &PersistentState, s: usize) -> u8 {
    let side = &state.sides[s];
    let alive = side.pokemon.iter().filter(|p| !p.fainted).count() as u8;
    let mut active_alive = 0u8;
    for &idx in side.active.iter().take((side.active_len as usize).min(2)) {
        if idx >= 0 {
            if let Some(p) = side.pokemon.get(idx as usize) {
                if !p.fainted {
                    active_alive += 1;
                }
            }
        }
    }
    alive.saturating_sub(active_alive)
}

pub(super) fn is_terrain_inert(ctx: &StaticContext, state: &PersistentState) -> bool {
    let terr = state.field.terrain;
    if terr == TerrainId::None {
        return true;
    }
    if terr == TerrainId::Grassy {
        return false;
    }
    let mut battle_any_heal = false;
    for s in 0..2 {
        let sd = &state.sides[s];
        if sd.wish_turns.iter().any(|&t| t > 0) {
            battle_any_heal = true;
            break;
        }
        for (i, p) in sd.pokemon.iter().enumerate() {
            if p.fainted {
                continue;
            }
            if p.aqua_ring || p.ingrain || p.leech_seed_slot >= 0 || p.cudchew_berry_hash != 0 {
                battle_any_heal = true;
                break;
            }
            let sp = &ctx.sides[s].team[i];
            if p.item_active {
                let it = active_item_spec(sp, p);
                if it.opt_flags & (1 << 2) != 0 || it.opt_flags & 1 != 0 {
                    battle_any_heal = true;
                    break;
                }
            }
            let mut healed = false;
            for ab in abilities(sp) {
                if ab.opt_flags & (1 << 2) != 0
                    || ab.opt_flags & (1 << 3) != 0
                    || ab.sets_terrain == TerrainId::Grassy
                    || ab.has_flag(ability_flag::SEED_SOWER)
                {
                    healed = true;
                    break;
                }
            }
            if healed {
                battle_any_heal = true;
                break;
            }
            for mv in &sp.moves {
                if mv.opt_flags & (1 << 1) != 0
                    || mv.opt_flags & (1 << 2) != 0
                    || mv.opt_flags & 1 != 0
                    || mv.sets_terrain == TerrainId::Grassy
                {
                    battle_any_heal = true;
                    break;
                }
            }
        }
        if battle_any_heal {
            break;
        }
    }

    for s in 0..2 {
        let sd = &state.sides[s];
        let team = &ctx.sides[s].team;
        for (i, p) in sd.pokemon.iter().enumerate() {
            if p.fainted {
                continue;
            }
            let sp = &team[i];
            let cur = if p.item_active {
                Some(active_item_spec(sp, p))
            } else {
                None
            };
            if let Some(it) = cur {
                if matches!(
                    it.archetype,
                    ItemArchetype::TerrainSeed | ItemArchetype::TerrainExtender
                ) {
                    return false;
                }
            }
            if matches!(
                sp.item_spec.archetype,
                ItemArchetype::TerrainSeed | ItemArchetype::TerrainExtender
            ) {
                return false;
            }
            if terr == TerrainId::Misty
                && (sp.item_spec.fling_status != StatusId::None
                    || cur.is_some_and(|it| it.fling_status != StatusId::None)
                    || sd.toxic_spikes > 0
                    || state.sides[0].toxic_spikes > 0
                    || state.sides[1].toxic_spikes > 0)
            {
                return false;
            }

            let mut abs = abilities(sp);
            if p.ability_override_hash != 0 {
                abs.push(active_ability_spec_ctx(ctx, sp, p));
            }
            for ab in abs {
                if ab.sets_terrain != TerrainId::None
                    || ab.has_flag(ability_flag::SEED_SOWER)
                    || ab.has_flag(ability_flag::MIMICRY)
                    || ab.speed_double_terrain != TerrainId::None
                    || ab.has_flag(ability_flag::GRASS_PELT)
                    || ab.has_flag(ability_flag::IMPOSTER)
                {
                    return false;
                }
                if terr == TerrainId::Psychic {
                    if ab.has_flag(ability_flag::PRANKSTER) {
                        return false;
                    }
                    if ab.has_flag(ability_flag::GALE_WINGS)
                        && (p.hp >= sp.max_hp || battle_any_heal)
                    {
                        return false;
                    }
                } else if terr == TerrainId::Electric {
                    if ab.has_flag(ability_flag::EFFECT_SPORE) {
                        return false;
                    }
                } else if terr == TerrainId::Misty
                    && (ab.has_flag(ability_flag::EFFECT_SPORE)
                        || ab.contact_status != StatusId::None
                        || ab.has_flag(ability_flag::TOXIC_DEBRIS)
                        || ab.has_flag(ability_flag::POISON_TOUCH)
                        || ab.has_flag(ability_flag::SYNCHRONIZE))
                {
                    return false;
                }
            }

            for mv in &sp.moves {
                let sk = mv.special_kind;
                if matches!(
                    sk,
                    MoveSpecialKind::SetTerrain
                        | MoveSpecialKind::TerrainPulse
                        | MoveSpecialKind::SteelRoller
                        | MoveSpecialKind::SleepTalk
                        | MoveSpecialKind::Copycat
                        | MoveSpecialKind::Instruct
                        | MoveSpecialKind::Transform
                ) {
                    return false;
                }
                if terr == TerrainId::Psychic {
                    if sk == MoveSpecialKind::ExpandingForce || mv.opt_flags & (1 << 5) != 0 {
                        return false;
                    }
                    if mv.move_type == TypeId::Psychic && mv.category != MoveCategory::Status {
                        return false;
                    }
                    if mv.priority > 0
                        && !matches!(
                            mv.target,
                            MoveTargetType::SelfTarget
                                | MoveTargetType::AllySide
                                | MoveTargetType::AdjacentAlly
                                | MoveTargetType::AdjacentAllyOrSelf
                        )
                    {
                        return false;
                    }
                } else if terr == TerrainId::Electric {
                    if sk == MoveSpecialKind::RisingVoltage || mv.opt_flags & (1 << 5) != 0 {
                        return false;
                    }
                    if mv.move_type == TypeId::Electric && mv.category != MoveCategory::Status {
                        return false;
                    }
                    if mv.status_inflict == StatusId::Slp
                        || sk == MoveSpecialKind::Yawn
                        || sk == MoveSpecialKind::Rest
                        || mv.id_hash == crate::context::id_hash::DIRE_CLAW
                    {
                        return false;
                    }
                    if mv.secondaries.iter().any(|sec| sec.status == StatusId::Slp) {
                        return false;
                    }
                } else if terr == TerrainId::Misty {
                    if mv.id_hash == fnv1a_id(b"mistyexplosion") || mv.opt_flags & (1 << 5) != 0 {
                        return false;
                    }
                    if mv.move_type == TypeId::Dragon && mv.category != MoveCategory::Status {
                        return false;
                    }
                    if mv.status_inflict != StatusId::None
                        || mv.volatile_status == 2
                        || sk == MoveSpecialKind::Yawn
                        || sk == MoveSpecialKind::Rest
                        || sk == MoveSpecialKind::TriAttack
                        || sk == MoveSpecialKind::Fling
                        || sk == MoveSpecialKind::ToxicSpikes
                        || mv.id_hash == crate::context::id_hash::DIRE_CLAW
                    {
                        return false;
                    }
                    if mv
                        .secondaries
                        .iter()
                        .any(|sec| sec.status != StatusId::None || sec.volatile_status == 2)
                    {
                        return false;
                    }
                }
            }
        }
    }
    true
}
