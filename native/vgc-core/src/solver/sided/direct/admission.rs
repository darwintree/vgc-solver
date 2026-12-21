//! The caller checks the four live slots, native PP factoring and a repeatable
//! attack per member. Ordinary moves must cover the horizon. Fake Out is
//! root-only and the turn evaluator checks the proposer's Protect PP.

use crate::context::{
    ability_flag as ab, feature_bit, fnv1a_id, id_hash, move_flag as flag, AbilitySpec, GameType,
    ItemArchetype, ItemSpec, MoveCategory, MoveSecondarySpec, MoveSpec, MoveSpecialKind as Kind,
    MoveTargetType as Target, RulesetId, StaticContext, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::engine::{
    damage::{apply_boost_to_stat, compute_damage_rolls, DamageRollOptions},
    speed::effective_priority,
};
use crate::state::{FieldState, PersistentState, PokemonState, SideState};

fn plain_member(p: &PokemonState, canonical: &PokemonState) -> bool {
    // A native mid-battle snapshot also records moves which no remaining
    // mechanic can inspect. Consult the canonical key for *only* that
    // history. Preserve every effect and all resources of the real state.
    let observed = PokemonState {
        last_move_idx: canonical.last_move_idx,
        last_move_id_hash: canonical.last_move_id_hash,
        last_move_used_type: canonical.last_move_used_type,
        last_move_failed: canonical.last_move_failed,
        times_attacked: canonical.times_attacked,
        used_moves_mask: canonical.used_moves_mask,
        ..p.clone()
    };
    let plain = PokemonState {
        hp: p.hp,
        pp_len: p.pp_len,
        pp: p.pp,
        protect_streak: p.protect_streak,
        active_turns: p.active_turns,
        item_active: p.item_active,
        ability_active: p.ability_active,
        boosts: p.boosts,
        ..Default::default()
    };
    observed == plain
        && p.hp > 0
        && p.protect_streak <= 6
        && matches!(p.boosts, [-6..=6, -6..=6, 0, 0, 0, 0, 0])
}

fn item(it: &ItemSpec) -> bool {
    const SELF_RECOIL: u8 = 1 << 5;
    it.supported
        && !it.is_berry
        && it.cures_status == 0
        && it.seed_terrain == TerrainId::None
        && it.extended_weather == WeatherId::None
        // Grounding also consults the item ID independently of the archetype.
        && !matches!(it.id_hash, id_hash::IRON_BALL | id_hash::AIR_BALLOON)
        && match it.archetype {
            ItemArchetype::None => it.id_hash == 0 && it.opt_flags == 0,
            ItemArchetype::TypeBoost => it.affected_type != TypeId::None && it.opt_flags == 0,
            ItemArchetype::LifeOrb => it.opt_flags & !SELF_RECOIL == 0,
            _ => false,
        }
}

fn ability(a: &AbilitySpec) -> bool {
    // Only local damage modifiers. Defiant has no opposing drops to observe,
    // Grassy Surge has no entry event, and Flash Fire is checked below.
    let mut flags = a.flags;
    for bit in [
        ab::NO_OP_IN_BATTLE,
        ab::DEFIANT,
        ab::FLASH_FIRE,
        ab::ADAPTABILITY,
        ab::HUGE_POWER,
        ab::TECHNICIAN,
        ab::TOUGH_CLAWS,
        ab::SHARPNESS,
        ab::STRONG_JAW,
        ab::IRON_FIST,
        ab::MEGA_LAUNCHER,
        ab::RECKLESS,
        ab::TINTED_LENS,
        ab::SNIPER,
        ab::THICK_FAT,
        ab::FILTER,
        ab::FUR_COAT,
        ab::FLUFFY,
        ab::UNAWARE,
        ab::GRASS_PELT,
        ab::HEAVY_METAL,
        ab::LIGHT_METAL,
    ] {
        flags[bit / 64] &= !(1u64 << (bit % 64));
    }
    const GRASSY_HEAL: u8 = (1 << 2) | (1 << 3);
    const READS_BOOSTS: u8 = 1 << 4;
    let mut allowed = 0;
    if a.sets_terrain == TerrainId::Grassy {
        allowed |= GRASSY_HEAL;
    }
    if a.has_flag(ab::DEFIANT) {
        allowed |= READS_BOOSTS;
    }
    a.supported
        && flags == [0; 3]
        && a.feature_bits & !feature_bit::DEFIANT == 0
        && a.opt_flags & !allowed == 0
        && a.opt_hp_threshold == 0
        && a.sets_weather == WeatherId::None
        && matches!(a.sets_terrain, TerrainId::None | TerrainId::Grassy)
        && a.speed_double_weather == WeatherId::None
        && a.speed_double_terrain == TerrainId::None
        && a.evasion_weather == WeatherId::None
        && a.pinch_type == TypeId::None
        && a.offense_type_boost_type == TypeId::None
        && a.ate_type == TypeId::None
        && a.immune_boost_stat == 255
        && a.immune_boost_stages == 0
        && a.embody_aspect_stat == 255
        && a.contact_status == StatusId::None
        && a.contact_status_chance == 0
        && a.status_immune == 0
        && a.id_hash != id_hash::SIMPLE
        && a.id_hash != fnv1a_id(b"lightningrod")
        && a.id_hash != fnv1a_id(b"stormdrain")
        && matches!(
            (a.immune_type, a.has_flag(ab::FLASH_FIRE)),
            (TypeId::None, false) | (TypeId::Fire, true)
        )
}

fn status(ctx: &StaticContext, m: &MoveSpec) -> bool {
    m.target == Target::SelfTarget
        && m.secondaries.is_empty()
        && (m.recoil_num, m.recoil_den, m.drain_num, m.drain_den) == (0, 0, 0, 0)
        && m.opt_flags == 0
        && match m.special_kind {
            Kind::Protect => {
                m.priority == 4
                    && ctx.feature_mask & feature_bit::PROTECT_STALL != 0
                    && m.flags & flag::PROTECT != 0
                    && m.flags & !(flag::PROTECT | flag::FAIL_COPYCAT) == 0
                    && !m.has_self_boosts
                    && m.self_boosts == [0; 7]
            }
            Kind::Standard => {
                m.priority == 0
                    && m.flags == 0
                    && m.has_self_boosts
                    && matches!(m.self_boosts, [1..=6, 0, 0, 0, 0, 0, 0])
            }
            _ => false,
        }
}

fn attack(m: &MoveSpec) -> bool {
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
    const DRAIN_AND_HEAL: u8 = (1 << 0) | (1 << 1);
    const FLINCH: MoveSecondarySpec = MoveSecondarySpec {
        chance: 100,
        status: StatusId::None,
        volatile_status: 1, // Secondary encoding differs from the move's own volatile.
        has_boosts: false,
        boosts: [0; 7],
        has_self_boosts: false,
        self_boosts: [0; 7],
    };
    let fraction = match (m.recoil_num, m.recoil_den, m.drain_num, m.drain_den) {
        (0, 0, 0, 0) => true,
        (n, d, 0, 0) | (0, 0, n, d) => n > 0 && n <= d,
        _ => false,
    };
    matches!(m.target, Target::Normal | Target::Any | Target::AdjacentFoe)
        && (0..=3).contains(&m.priority)
        && m.move_type != TypeId::None
        && (m.base_power > 0 || m.special_kind == Kind::WeightTarget)
        && m.flags & flag::PROTECTABLE != 0
        && m.flags & !(TAGS | flag::SUCKER_PUNCH) == 0
        && (m.flags & flag::SUCKER_PUNCH != 0) == (m.special_kind == Kind::SuckerPunch)
        && !m.has_self_boosts
        && m.self_boosts == [0; 7]
        && fraction
        && (m.opt_flags == 0 || (m.drain_num > 0 && m.opt_flags == DRAIN_AND_HEAL))
        && match m.special_kind {
            Kind::FakeOut => m.secondaries == [FLINCH],
            Kind::Standard
            | Kind::GrassyGlide
            | Kind::WeightTarget
            | Kind::LastRespects
            | Kind::SuckerPunch => !m.has_secondary_effect(),
            _ => false,
        }
}

fn supported_move(ctx: &StaticContext, m: &MoveSpec) -> bool {
    // Native checks independent of the kind: targeting, accuracy, protection,
    // trapping and the Grassy Terrain damage modifier.
    !matches!(
        m.id_hash,
        id_hash::STRUGGLE
            | id_hash::TOXIC
            | id_hash::PHANTOM_FORCE
            | id_hash::JAW_LOCK
            | id_hash::EARTHQUAKE
            | id_hash::BULLDOZE
    ) && m.accuracy <= 100
        && m.crit_ratio == 1
        && m.multihit_min == 0
        && m.multihit_max == 0
        && m.fixed_damage_kind == 0
        && m.fixed_damage_value == 0
        && m.volatile_status == 0
        && m.status_inflict == StatusId::None
        && !m.has_target_boosts
        && m.target_boosts == [0; 7]
        && m.sets_weather == WeatherId::None
        && m.sets_terrain == TerrainId::None
        && m.opt_hp_monotone == 0
        && match m.category {
            MoveCategory::Physical => attack(m),
            MoveCategory::Status => status(ctx, m),
            MoveCategory::Special => false,
        }
}

// Zero denotes immunity in the direct table. A rule-truncated roll
// can also be zero even on a nonimmune target. Reject those on either
// table, including a partner KO before Last Respects.
fn nonzero_rolls(
    ctx: &StaticContext,
    s: &mut PersistentState,
    i: usize,
    j: usize,
    m: &MoveSpec,
) -> bool {
    let (side, slot) = (i / 2, i % 2);
    let mon = &ctx.sides[side].team[slot];
    let start = s.sides[side].pokemon[slot].boosts[0];
    let end = if mon.moves.iter().any(|m| m.has_self_boosts) {
        6
    } else {
        start
    };
    let terrain = s.field.terrain;
    let trans = Default::default();
    let valid = |state: &PersistentState| {
        [false, true].into_iter().all(|is_crit| {
            let d = compute_damage_rolls(
                ctx,
                state,
                &trans,
                side,
                slot,
                j / 2,
                j % 2,
                m,
                DamageRollOptions {
                    is_crit,
                    ..Default::default()
                },
            );
            d.immune || (d.rolls_len == 16 && !d.rolls.contains(&0))
        })
    };
    for stage in start..=end {
        s.sides[side].pokemon[slot].boosts[0] = stage;
        for alone in [false, true] {
            if alone && (side == j / 2 || m.special_kind != Kind::LastRespects) {
                continue;
            }
            s.sides[side].pokemon[slot ^ 1].fainted = alone;
            if !valid(s) {
                return false;
            }
            if terrain == TerrainId::Grassy {
                s.field.terrain = TerrainId::None;
                if !valid(s) {
                    return false;
                }
                s.field.terrain = terrain;
            }
        }
    }
    s.sides[side].pokemon[slot].boosts[0] = start;
    s.sides[side].pokemon[slot ^ 1].fainted = false;
    true
}

fn targets(ctx: &StaticContext, root: &PersistentState) -> bool {
    let mut s = root.clone();
    for (i, mon) in ctx.sides.iter().flat_map(|t| &t.team).enumerate() {
        let (side, slot) = (i / 2, i % 2);
        for (m, &pp) in mon.moves.iter().zip(&root.sides[side].pokemon[slot].pp) {
            if pp == 0 || m.category == MoveCategory::Status {
                continue;
            }
            // Grassy Glide can only lose priority after the initial turn.
            if effective_priority(ctx, root, side, slot, m) > 3 {
                return false;
            }
            for j in 0..4 {
                // Normal and Any can hit the partner, never the user.
                if i == j || (side == j / 2 && m.target == Target::AdjacentFoe) {
                    continue;
                }
                if ctx.sides[j / 2].team[j % 2].ability_spec.immune_type == m.move_type
                    || !nonzero_rolls(ctx, &mut s, i, j, m)
                {
                    return false;
                }
            }
        }
    }
    true
}

pub(super) fn supported(ctx: &StaticContext, s: &PersistentState) -> bool {
    let mut canonical = s.clone();
    canonical.canonicalize_in_place(ctx);
    let field = FieldState {
        terrain: s.field.terrain,
        terrain_turns: s.field.terrain_turns,
        last_move_id_hash: s.field.last_move_id_hash,
        ..Default::default()
    };
    if ctx.ruleset.id != RulesetId::Champions
        || ctx.game_type != GameType::Doubles
        || s.field != field
        || canonical.field.last_move_id_hash != 0
        || !matches!(
            (field.terrain, field.terrain_turns),
            (TerrainId::None, 0) | (TerrainId::Grassy, _)
        )
    {
        return false;
    }
    for (index, (team, side)) in ctx.sides.iter().zip(&s.sides).enumerate() {
        let plain = SideState {
            active_len: 2,
            active: [0, 1],
            tailwind_turns: side.tailwind_turns,
            pokemon: side.pokemon.clone(),
            ..Default::default()
        };
        if side != &plain {
            return false;
        }
        for (slot, (mon, p)) in team.team.iter().zip(&side.pokemon).enumerate() {
            if !plain_member(p, &canonical.sides[index].pokemon[slot])
                || mon.mega_forme.is_some()
                || !mon.alt_formes.is_empty()
                || apply_boost_to_stat(mon.stats.def, p.boosts[1].min(0)) == 0
                // Turn ranks reserve the low 16 bits for speed.
                || (side.tailwind_turns > 0 && mon.stats.spe > u16::MAX / 2)
                || !item(&mon.item_spec)
                || !ability(&mon.ability_spec)
                || !mon.moves.iter().all(|m| supported_move(ctx, m))
            {
                return false;
            }
        }
    }
    targets(ctx, s)
}
