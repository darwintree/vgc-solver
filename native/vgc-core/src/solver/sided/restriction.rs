//! Reject known discrepancies between the Champions simulator and native
//! move data or damage rounding. All fixed-slot proof schedules, including
//! the generic fallback, use the same native calculator.

use crate::{
    context::{
        ability_flag as ab, fnv1a_id, move_flag as flag, ItemArchetype as Item, MoveCategory,
        MoveSpec, MoveSpecialKind as Kind, MoveTargetType, RulesetId, StaticContext,
        StaticPokemonData, TerrainId, TypeId,
    },
    engine::damage::{is_grounded, is_item_effect_active, type_effectiveness},
    state::PersistentState,
};

// The ABI retains the ID but drops these Dex effects. Keep these checks at
// the input boundary until the compiler can carry the effects explicitly.
const EXTRA_EFFECTS: &[u64] = &[
    fnv1a_id(b"gigatonhammer"),  // cantusetwice
    fnv1a_id(b"saltcure"),       // residual volatile
    fnv1a_id(b"spectralthief"),  // stealsBoosts (custom)
    fnv1a_id(b"sunsteelstrike"), // ignoreAbility (custom)
];

// Compare the native per-source rounding with one Showdown BasePower
// event. Ability, type item, terrain have decreasing event priorities.
fn power_matches(bp: u32, modifiers: [u32; 3]) -> bool {
    let mut native = bp;
    let mut chain = 4096;
    for modifier in modifiers {
        native = (native * modifier + 2047) >> 12;
        chain = (chain * modifier + 2048) >> 12;
    }
    native == (bp * chain + 2047) >> 12
}

fn base_power_safe(
    mon: &StaticPokemonData,
    m: &MoveSpec,
    active: bool,
    typed: bool,
    grass: bool,
) -> bool {
    let has = |bit| active && mon.ability_spec.has_flag(bit);
    let matches = |bp| {
        let ability = if (has(ab::TECHNICIAN) && bp <= 60)
            || (has(ab::SHARPNESS) && m.flags & flag::SLICING != 0)
            || (has(ab::STRONG_JAW) && m.flags & flag::BITE != 0)
            || (has(ab::MEGA_LAUNCHER) && m.flags & flag::PULSE != 0)
        {
            6144
        } else if (has(ab::TOUGH_CLAWS) && m.flags & flag::CONTACT != 0)
            || (has(ab::SHEER_FORCE) && m.has_secondary_effect())
        {
            5325
        } else if (has(ab::IRON_FIST) && m.flags & flag::PUNCH != 0)
            || (has(ab::RECKLESS) && m.recoil_num != 0)
        {
            4915
        } else {
            4096
        };
        let item = if typed { 4915 } else { 4096 };
        power_matches(bp, [ability, item, 4096])
            && (!grass || power_matches(bp, [ability, item, 5325]))
    };
    match m.special_kind {
        Kind::WeightTarget => [20, 40, 60, 80, 100, 120].into_iter().all(matches),
        Kind::LastRespects => [50, 100].into_iter().all(matches),
        _ => matches(u32::from(m.base_power)),
    }
}

pub(super) fn check(ctx: &StaticContext, s: &PersistentState) -> Result<(), &'static str> {
    if ctx.ruleset.id != RulesetId::Champions {
        return Ok(());
    }
    let members = || {
        ctx.sides
            .iter()
            .flat_map(|t| &t.team)
            .zip(s.sides.iter().flat_map(|t| &t.pokemon))
            .enumerate()
    };
    for (i, (mon, p)) in members() {
        let item = is_item_effect_active(s, mon, p);
        let orb = item && mon.item_spec.archetype == Item::LifeOrb;
        let active = p.ability_active && !p.gastro_acid;
        for (m, pp) in mon.moves.iter().zip(p.pp) {
            if pp == 0 || m.category != MoveCategory::Physical {
                continue;
            }
            if EXTRA_EFFECTS.contains(&m.id_hash) {
                return Err("unmodelled move effect in Champions");
            }
            let typed = item
                && mon.item_spec.archetype == Item::TypeBoost
                && mon.item_spec.affected_type == m.move_type;
            let grass = m.move_type == TypeId::Grass
                && s.field.terrain == TerrainId::Grassy
                && is_grounded(mon, p, false, s);
            if (typed || grass) && !base_power_safe(mon, m, active, typed, grass) {
                return Err("incompatible BasePower rounding");
            }
            for (j, (target, q)) in members() {
                if i == j || (i / 2 == j / 2 && m.target == MoveTargetType::AdjacentFoe) {
                    continue;
                }
                let (immune, eff) =
                    type_effectiveness(ctx, m.move_type, target.base_types, false, m.special_kind);
                if immune {
                    continue;
                }
                let def =
                    |bit| q.ability_active && !q.gastro_acid && target.ability_spec.has_flag(bit);
                let fluffy = def(ab::FLUFFY);
                // Fluffy applies one combined modifier even on Fire contact.
                // Reject any potentially stacked ModifyDamage event, including crits.
                let factors = [
                    fluffy && m.move_type == TypeId::Fire,
                    fluffy && m.flags & flag::CONTACT != 0,
                    def(ab::FILTER) && eff > 0,
                    active && mon.ability_spec.has_flag(ab::SNIPER),
                    active && mon.ability_spec.has_flag(ab::TINTED_LENS) && eff < 0,
                    orb,
                ];
                if factors.into_iter().filter(|&v| v).count() > 1 {
                    return Err("unverified ModifyDamage rounding");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        context::GameType,
        solver::protect::tests_support::{make_ctx, make_state, mv, poke},
    };

    fn battle(id: &[u8], ty: TypeId, power: u16, max_pp: u8) -> (StaticContext, PersistentState) {
        // make_state initializes remaining PP from the fixture's pp field.
        let strike = |id: &[u8], move_type, base_power, pp| MoveSpec {
            move_type,
            base_power,
            pp,
            max_pp: pp,
            flags: flag::CONTACT | flag::PROTECTABLE,
            ..mv(id, MoveCategory::Physical, Kind::Standard)
        };
        let other = poke(vec![strike(b"dragonclaw", TypeId::Dragon, 80, 16)]);
        let ctx = make_ctx(
            GameType::Doubles,
            vec![poke(vec![strike(id, ty, power, max_pp)]), other.clone()],
            vec![other; 2],
        );
        let s = make_state(&ctx);
        (ctx, s)
    }

    #[test]
    fn standard_moves_require_complete_effects() {
        for (id, ty, power, pp) in [
            (b"saltcure".as_slice(), TypeId::Rock, 40, 16),
            (b"gigatonhammer".as_slice(), TypeId::Steel, 160, 8),
        ] {
            let (ctx, s) = battle(id, ty, power, pp);
            assert!(check(&ctx, &s).is_err());
        }
    }

    #[test]
    fn compare_the_whole_power_event_including_terrain_expiry() {
        let (mut ctx, mut s) = battle(b"grassyglide", TypeId::Grass, 55, 20);
        let attacker = &mut ctx.sides[0].team[0];
        attacker.moves[0].special_kind = Kind::GrassyGlide;
        attacker.item_spec.id_hash = fnv1a_id(b"miracleseed");
        attacker.item_spec.archetype = Item::TypeBoost;
        attacker.item_spec.affected_type = TypeId::Grass;
        attacker.ability_spec.flags[ab::TECHNICIAN / 64] |= 1 << (ab::TECHNICIAN % 64);
        s.sides[0].pokemon[0].item_active = true;
        s.field.terrain = TerrainId::Grassy;
        s.field.terrain_turns = 1;
        assert!(check(&ctx, &s).is_ok());
        s.sides[0].pokemon[0].ability_active = true;
        assert!(check(&ctx, &s).is_err());
        s.field = Default::default();
        assert!(check(&ctx, &s).is_err());
    }

    #[test]
    fn fire_contact_needs_a_combined_fluffy_modifier() {
        let (mut ctx, mut s) = battle(b"bitterblade", TypeId::Fire, 90, 12);
        let target = &mut ctx.sides[1].team[0];
        target.ability_spec.flags[ab::FLUFFY / 64] |= 1 << (ab::FLUFFY % 64);
        s.sides[1].pokemon[0].ability_active = true;
        assert!(check(&ctx, &s).is_err());
    }
}
