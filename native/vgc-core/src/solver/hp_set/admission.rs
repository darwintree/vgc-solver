//! Positive list for the pathwise translation in transfer.rs. Narrower than
//! native admission, including dormant moves, items and potential formes.
use crate::context::{
    ability_flag as ab, move_flag as flag, AbilitySpec, ItemArchetype as Item, MoveSpec,
    MoveSpecialKind as Kind, StaticContext, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::engine::check_admission;
use crate::solver::search::diagnostics::validate_structure;
use crate::state::{BattlePhase, PersistentState};

fn ability(a: &AbilitySpec) -> bool {
    let mut allowed = [0u64; 3];
    for bit in [
        ab::SOUNDPROOF,
        ab::FAIRY_AURA,
        ab::COMPETITIVE,
        ab::CONTRARY,
        ab::UNNERVE,
    ] {
        allowed[bit / 64] |= 1 << (bit % 64);
    }
    a.supported
        && a.flags.iter().zip(allowed).all(|(&f, mask)| f & !mask == 0)
        && a.opt_hp_threshold == 0
        && a.pinch_type == TypeId::None
        && a.immune_type == TypeId::None
        && a.contact_status == StatusId::None
        && a.sets_weather == WeatherId::None
        && matches!(a.sets_terrain, TerrainId::None | TerrainId::Grassy)
}

fn status(s: StatusId) -> bool {
    matches!(
        s,
        StatusId::None | StatusId::Slp | StatusId::Frz | StatusId::Par
    )
}

fn supported_move(m: &MoveSpec) -> bool {
    // The implicit lottery includes poison. Residual loss is outside the
    // one-hit HP translation even when the ABI secondary list is empty.
    if m.id_hash == crate::context::id_hash::DIRE_CLAW {
        return false;
    }
    matches!(
        m.special_kind,
        Kind::Standard
            | Kind::Protect
            | Kind::Tailwind
            | Kind::FakeOut
            | Kind::GrassyGlide
            | Kind::Struggle
    ) && m.flags
        & !(flag::CONTACT
            | flag::PROTECTABLE
            | flag::SOUND
            | flag::SLICING
            | flag::BITE
            | flag::PUNCH
            | flag::PULSE
            | flag::BULLET
            | flag::POWDER
            | flag::REFLECTABLE
            | flag::BYPASS_SUB
            | flag::FAIL_ENCORE
            | flag::FAIL_COPYCAT
            | flag::NO_SLEEP_TALK
            | flag::FAIL_INSTRUCT
            | flag::PROTECT)
        == 0
        && matches!((m.multihit_min, m.multihit_max), (0, 0) | (2, 2))
        && (m.recoil_num == 0 || (m.recoil_den > 0 && m.multihit_max == 0))
        && m.drain_num == 0
        && m.fixed_damage_kind <= 2
        && m.sets_weather == WeatherId::None
        && m.sets_terrain == TerrainId::None
        && m.accuracy <= 100
        && status(m.status_inflict)
        && m.secondaries
            .iter()
            .all(|x| status(x.status) && x.chance <= 100)
}

pub(super) fn check(ctx: &StaticContext, state: &PersistentState) -> Result<(), &'static str> {
    if !check_admission(ctx).supported
        || ctx.struggle_move.special_kind != Kind::Struggle
        || !supported_move(&ctx.struggle_move)
    {
        return Err("unsupported context");
    }
    validate_structure(ctx, state)?;
    if state.field.weather != WeatherId::None
        || !matches!(state.field.terrain, TerrainId::None | TerrainId::Grassy)
        || matches!(&state.phase, BattlePhase::Switch { pending_slots, .. }
            if pending_slots.iter().any(|p| p.revive || p.baton_pass || p.shed_tail_hp != 0))
    {
        return Err("unsupported field or switch");
    }
    let mut unnerve = false;
    let mut berry = false;
    for (side, team) in state.sides.iter().zip(&ctx.sides) {
        if side.healing_wish.contains(&true)
            || side.wish_turns != [0; 2]
            || side.future_moves.iter().any(Option::is_some)
            || side.stealth_rock
            || side.spikes != 0
            || side.toxic_spikes != 0
            || side.sticky_web
        {
            return Err("unsupported delayed or switch effect");
        }
        for (p, sp) in side.pokemon.iter().zip(&team.team) {
            if p.hp_dist.is_some() || (p.hp == 0) != p.fainted || p.hp > sp.max_hp {
                return Err("expected concrete HP");
            }
            if p.fainted {
                continue;
            }
            if p.ability_override_hash != 0
                || p.item_override_hash != 0
                || p.item_override_kind > 1
                || p.forme_idx != -1
                || p.mega_evolved && sp.mega_forme.is_none()
                || p.cudchew_turns != 0
                || p.substitute_hp != 0
                || p.leech_seed_slot >= 0
                || p.cursed
                || p.perish_turns != 0
                || p.partial_trap_turns != 0
                || p.aqua_ring
                || p.ingrain
                || p.destiny_bond
                || p.commanding
                || p.commanded
                || !status(p.status)
                || p.pp_len as usize != sp.moves.len()
                || sp.moves.len() > 4
                || [p.encore_move_idx, p.locked_move_idx, p.charging_move_idx]
                    .iter()
                    .any(|&i| i < -1 || i >= p.pp_len as i8)
            {
                return Err("unsupported dynamic effect");
            }
            // Native admission currently vetoes all alternate formes. Also
            // audit their flags here if the native set is widened later.
            for a in std::iter::once(&sp.ability_spec).chain(
                sp.mega_forme
                    .iter()
                    .chain(&sp.alt_formes)
                    .map(|f| &f.ability_spec),
            ) {
                if !ability(a) {
                    return Err("unsupported ability");
                }
                unnerve |= a.has_flag(ab::UNNERVE);
            }
            if !matches!(
                sp.item_spec.archetype,
                Item::None | Item::MegaStone | Item::TypeBoost | Item::LifeOrb | Item::SitrusBerry
            ) || (sp.item_spec.archetype == Item::SitrusBerry
                && (!sp.item_spec.is_berry || sp.item_spec.id_hash == 0))
                || !sp.moves.iter().all(supported_move)
            {
                return Err("unsupported item or move");
            }
            berry |= sp.item_spec.archetype == Item::SitrusBerry;
        }
    }
    if unnerve && berry && ctx.feature_mask & (1 << 31) == 0 {
        return Err("missing field-wide berry checkpoints");
    }
    Ok(())
}
