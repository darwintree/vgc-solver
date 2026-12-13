//! Tests for binary solver signatures.

use smallvec::SmallVec;

use crate::context::{
    feature_bit, fnv1a_id, move_flag, AbilitySpec, GameType, ItemArchetype, ItemSpec, MoveCategory,
    MoveSpec, MoveSpecialKind, MoveTargetType, RulesetConfig, RulesetId, StaticContext,
    StaticPokemonData, StaticSideData, StaticStats, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::engine::StepOutcome;
use crate::state::{
    BattlePhase, FieldState, PersistentState, PokemonState, SideAction, SideState, SlotAction,
};

use super::box_outcome::{SolverTransitionOutcome, ViolatedSide};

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

pub(crate) fn mv(
    name: &[u8],
    move_type: TypeId,
    category: MoveCategory,
    sk: MoveSpecialKind,
) -> MoveSpec {
    MoveSpec {
        id_hash: fnv1a_id(name),
        move_type,
        category,
        base_power: 60,
        accuracy: 100,
        priority: 0,
        pp: 16,
        max_pp: 16,
        crit_ratio: 1,
        target: MoveTargetType::Normal,
        flags: move_flag::PROTECTABLE,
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
        special_kind: sk,
        opt_hp_monotone: 0,
        opt_flags: 0,
    }
}

pub(crate) fn protect(name: &[u8]) -> MoveSpec {
    let mut m = mv(
        name,
        TypeId::Normal,
        MoveCategory::Status,
        MoveSpecialKind::Protect,
    );
    m.flags |= move_flag::PROTECT;
    m
}

pub(crate) fn poke(
    ability: AbilitySpec,
    item: ItemSpec,
    moves: Vec<MoveSpec>,
) -> StaticPokemonData {
    StaticPokemonData {
        species_id_hash: fnv1a_id(b"mon"),
        level: 50,
        gender: 1,
        base_atk: 100,
        base_types: [TypeId::Normal, TypeId::None],
        weight_hg: 500,
        max_hp: 200,
        stats: StaticStats {
            atk: 150,
            def: 100,
            spa: 120,
            spd: 100,
            spe: 100,
        },
        ability_spec: ability,
        item_spec: item,
        item_removable: item.removable,
        mega_forme: None,
        alt_formes: vec![],
        moves,
    }
}

pub(crate) fn make_ctx(
    game_type: GameType,
    team0: Vec<StaticPokemonData>,
    team1: Vec<StaticPokemonData>,
) -> StaticContext {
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
        game_type,
        active_count: if game_type == GameType::Doubles { 2 } else { 1 },
        trunc_bits: true,
        feature_mask: feature_bit::MEGA | feature_bit::PROTECT_STALL | feature_bit::CHOICE_LOCK,
        track_spa_boost: [true, true],
        track_spd_boost: [true, true],
        type_chart: [0i8; 18 * 18],
        sides: [
            StaticSideData { team: team0 },
            StaticSideData { team: team1 },
        ],
        struggle_move: mv(
            b"struggle",
            TypeId::Normal,
            MoveCategory::Physical,
            MoveSpecialKind::Struggle,
        ),
    }
}

pub(crate) fn make_state(ctx: &StaticContext) -> PersistentState {
    let build_side = |s: usize| {
        let team = &ctx.sides[s].team;
        let pokemon: Vec<PokemonState> = team
            .iter()
            .map(|sp| {
                let mut pp = [0u8; 4];
                for (i, m) in sp.moves.iter().enumerate().take(4) {
                    pp[i] = m.pp;
                }
                PokemonState {
                    hp: sp.max_hp,
                    pp_len: sp.moves.len().min(4) as u8,
                    pp,
                    item_active: sp.item_spec.id_hash != 0,
                    ability_active: sp.ability_spec.id_hash != 0,
                    ..PokemonState::default()
                }
            })
            .collect();
        let active_len = ctx.active_count.min(team.len() as u8);
        let mut active = [-1i8; 2];
        for (sl, slot) in active.iter_mut().enumerate().take(active_len as usize) {
            *slot = sl as i8;
        }
        SideState {
            active_len,
            active,
            pokemon,
            ..SideState::default()
        }
    };
    PersistentState {
        field: FieldState::default(),
        sides: [build_side(0), build_side(1)],
        phase: BattlePhase::Turn,
    }
}

pub(crate) fn deal(prob: f64, state: PersistentState) -> StepOutcome {
    StepOutcome {
        prob,
        terminal: None,
        state,
    }
}

pub(crate) fn action(slot: u8, move_index: i8) -> SideAction {
    SmallVec::from_slice(&[SlotAction::Move {
        slot,
        move_index,
        mega: false,
        target_side: None,
        target_slot: None,
    }])
}

pub(crate) fn collect(ctx: &StaticContext, outs: Vec<SolverTransitionOutcome>, sum: &mut f64) {
    for o in outs {
        match o {
            SolverTransitionOutcome::Terminal { prob, .. }
            | SolverTransitionOutcome::Concrete { prob, .. } => *sum += prob,
            SolverTransitionOutcome::MonotoneBox(b) => {
                collect(ctx, b.split(ctx, ViolatedSide::None), sum)
            }
        }
    }
}
