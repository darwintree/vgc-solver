//! Shared fixtures for dominance tests.

use smallvec::SmallVec;

use crate::context::{
    feature_bit, AbilitySpec, GameType, ItemArchetype, ItemSpec, MoveCategory, MoveSpec,
    MoveSpecialKind, MoveTargetType, RulesetConfig, RulesetId, StaticContext, StaticPokemonData,
    StaticSideData, StaticStats, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::solver::arena::ChunkedArena;
use crate::solver::signatures::{
    JointGroupKey, JointMonoPpSignature, MonotoneKind, MonotoneSignature, PpSignature,
};
use crate::state::{BattlePhase, FieldState, PersistentState, PokemonState, SideState};

pub(crate) fn state(hp: u16, pp: [u8; 4]) -> PersistentState {
    let side = |hp: u16, pp: [u8; 4]| SideState {
        active_len: 1,
        active: [0, -1],
        pokemon: vec![PokemonState {
            hp,
            pp_len: 4,
            pp,
            ..PokemonState::default()
        }],
        ..SideState::default()
    };
    PersistentState {
        field: FieldState::default(),
        sides: [side(hp, pp), side(hp, pp)],
        phase: BattlePhase::Turn,
    }
}

pub(crate) fn arena_of(states: &[PersistentState]) -> ChunkedArena {
    let arena = ChunkedArena::new();
    for st in states {
        arena.alloc(st.clone(), None).expect("arena alloc");
    }
    arena
}

pub(crate) fn mono_sig(
    state_key: PersistentState,
    hp: i16,
    kind: MonotoneKind,
) -> MonotoneSignature {
    let group_hash = crate::state::fx_hash(&state_key);
    MonotoneSignature {
        group_key: state_key,
        group_hash,
        kind,
        h1: if matches!(kind, MonotoneKind::H1 | MonotoneKind::TwoD) {
            Some(hp)
        } else {
            None
        },
        h2: if matches!(kind, MonotoneKind::H2 | MonotoneKind::TwoD) {
            Some(hp)
        } else {
            None
        },
        vec: if matches!(kind, MonotoneKind::ND) {
            SmallVec::from_slice(&[hp, hp])
        } else {
            SmallVec::new()
        },
    }
}

pub(crate) fn pp_sig(state_key: PersistentState, pp: [u8; 4]) -> PpSignature {
    let group_hash = crate::state::fx_hash(&state_key);
    PpSignature {
        template_compatible: false,
        group_key: state_key,
        group_hash,
        pp: test_pp(pp),
    }
}

pub(crate) fn joint_sig(
    state_key: PersistentState,
    vec: [i16; 2],
    pp: [u8; 4],
    modes: [u8; 2],
) -> JointMonoPpSignature {
    let group_key = JointGroupKey {
        state: state_key,
        mask_hp_bits: 0,
        mode_tag: 0,
        turn0_mask: 0,
    };
    let group_hash = crate::state::fx_hash(&group_key);
    JointMonoPpSignature {
        group_key,
        group_hash,
        vec: SmallVec::from_slice(&vec),
        sides: SmallVec::from_slice(&[0u8, 1u8]),
        bits: SmallVec::from_slice(&[1u16, 2u16]),
        modes: SmallVec::from_slice(&modes),
        pp: test_pp(pp),
    }
}

pub(crate) fn empty_ability() -> AbilitySpec {
    AbilitySpec {
        id_hash: 0,
        supported: true,
        feature_bits: 0,
        opt_flags: 0,
        opt_hp_threshold: 0,
        sets_weather: WeatherId::None,
        sets_terrain: TerrainId::None,
        speed_double_weather: WeatherId::None,
        speed_double_terrain: TerrainId::None,
        evasion_weather: WeatherId::None,
        pinch_type: TypeId::None,
        offense_type_boost_type: TypeId::None,
        offense_type_boost_mult: 0.0,
        offense_type_boost_den: 4096,
        ate_type: TypeId::None,
        immune_type: TypeId::None,
        immune_boost_stat: 255,
        immune_boost_stages: 0,
        embody_aspect_stat: 255,
        contact_status: StatusId::None,
        contact_status_chance: 0,
        status_immune: 0,
        flags: [0; 3],
    }
}

pub(crate) fn empty_item() -> ItemSpec {
    ItemSpec {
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
    }
}

fn tackle() -> MoveSpec {
    MoveSpec {
        id_hash: 1,
        move_type: TypeId::Normal,
        category: MoveCategory::Physical,
        base_power: 60,
        accuracy: 100,
        priority: 0,
        pp: 16,
        max_pp: 16,
        crit_ratio: 1,
        target: MoveTargetType::Normal,
        flags: 0,
        volatile_status: 0,
        fixed_damage_kind: 0,
        fixed_damage_value: 0,
        multihit_min: 0,
        multihit_max: 0,
        has_self_boosts: false,
        self_boosts: [0; 7],
        has_target_boosts: false,
        target_boosts: [0; 7],
        status_inflict: StatusId::None,
        secondaries: vec![],
        recoil_num: 0,
        recoil_den: 0,
        drain_num: 0,
        drain_den: 0,
        sets_weather: WeatherId::None,
        sets_terrain: TerrainId::None,
        special_kind: MoveSpecialKind::Standard,
        opt_hp_monotone: 0,
        opt_flags: 0,
    }
}

fn static_pokemon() -> StaticPokemonData {
    StaticPokemonData {
        species_id_hash: 7,
        level: 50,
        gender: 1,
        base_atk: 100,
        base_types: [TypeId::Normal, TypeId::None],
        weight_hg: 500,
        max_hp: 200,
        stats: StaticStats {
            atk: 100,
            def: 100,
            spa: 100,
            spd: 100,
            spe: 100,
        },
        ability_spec: empty_ability(),
        item_spec: empty_item(),
        item_removable: false,
        mega_forme: None,
        alt_formes: vec![],
        moves: vec![tackle()],
    }
}

pub(crate) fn test_ctx() -> StaticContext {
    StaticContext {
        ruleset: RulesetConfig {
            id: RulesetId::Champions,
            paralysis_chance: 0.125,
            sleep_duration_count: 2,
            sleep_durations: [(2, 1.0 / 3.0), (3, 2.0 / 3.0), (0, 0.0), (0, 0.0)],
            freeze_thaw_chance: 0.25,
            freeze_max_turns: 3,
            trick_room_negates_speed: true,
            mega_evolution_enabled: true,
            protect_bypass_multiplier: 0.25,
            healer_chance: 0.5,
            flash_fire_persists_on_ability_change: true,
            stalwart_bypasses_sub: true,
            toxic_boost_multiplier: 2.0,
            last_resort_disables_in_selection: true,
            commander_redirects_attacks: true,
        },
        game_type: GameType::Doubles,
        active_count: 2,
        trunc_bits: true,
        feature_mask: feature_bit::MEGA,
        track_spa_boost: [true, true],
        track_spd_boost: [true, true],
        type_chart: [0i8; 18 * 18],
        sides: [
            StaticSideData {
                team: vec![static_pokemon()],
            },
            StaticSideData {
                team: vec![static_pokemon()],
            },
        ],
        struggle_move: tackle(),
    }
}

pub(crate) fn test_pp(pp: [u8; 4]) -> [u8; 24] {
    let mut v = [0; 24];
    v[..4].copy_from_slice(&pp);
    v
}
