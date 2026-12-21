//! Unit tests for M1a native engine modules:
//! `actions`, `branch`, `damage`, `speed`, `switch`, `residual`.

use smallvec::SmallVec;

use crate::context::{
    ability_flag, feature_bit, fnv1a_id, move_flag, AbilitySpec, GameType, ItemArchetype, ItemSpec,
    MoveCategory, MoveSpec, MoveSpecialKind, MoveTargetType, RulesetConfig, RulesetId,
    StaticContext, StaticFormeData, StaticPokemonData, StaticSideData, StaticStats, StatusId,
    TerrainId, TypeId, WeatherId,
};
use crate::engine::actions::legal_side_actions;
use crate::engine::branch::{
    apply_damage_rolls_to_hp, finalize_outcomes, hp_max, hp_min, merge_active_branches,
    split_branch_by_threshold, HpThreshold, WorkingBranch,
};
use crate::engine::damage::{compute_damage_rolls, DamageRollOptions};
use crate::engine::residual::run_end_of_turn;
use crate::engine::speed::{effective_priority, effective_speed, order_actions_with_speed_ties};
use crate::engine::switch::{apply_mega_evolution, on_switch_out, perform_switch_in};
use crate::state::{
    BattlePhase, FieldState, PendingQueuedAction, PendingSwitchSlot, PersistentState, PokemonState,
    SideState, SlotAction, TurnScratch,
};

fn empty_ability() -> AbilitySpec {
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

fn ability_with_flag(name: &[u8], bit: usize) -> AbilitySpec {
    let mut ab = empty_ability();
    ab.id_hash = fnv1a_id(name);
    ab.flags[bit >> 6] |= 1u64 << (bit & 63);
    ab
}

fn empty_item() -> ItemSpec {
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

fn item_of(name: &[u8], archetype: ItemArchetype) -> ItemSpec {
    let mut it = empty_item();
    it.id_hash = fnv1a_id(name);
    it.archetype = archetype;
    it.removable = archetype != ItemArchetype::MegaStone;
    it.is_berry = matches!(
        archetype,
        ItemArchetype::SitrusBerry
            | ItemArchetype::OranBerry
            | ItemArchetype::StatusBerry
            | ItemArchetype::ResistBerry
    );
    it
}

fn make_move(
    name: &[u8],
    move_type: TypeId,
    category: MoveCategory,
    bp: u16,
    priority: i8,
    target: MoveTargetType,
    special_kind: MoveSpecialKind,
) -> MoveSpec {
    MoveSpec {
        id_hash: fnv1a_id(name),
        move_type,
        category,
        base_power: bp,
        accuracy: 100,
        priority,
        pp: 16,
        max_pp: 16,
        crit_ratio: 1,
        target,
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
        special_kind,
        opt_hp_monotone: 0,
        opt_flags: 0,
    }
}

fn make_poke(
    name: &[u8],
    types: [TypeId; 2],
    max_hp: u16,
    spe: u16,
    ability: AbilitySpec,
    item: ItemSpec,
    moves: Vec<MoveSpec>,
) -> StaticPokemonData {
    StaticPokemonData {
        species_id_hash: fnv1a_id(name),
        level: 50,
        gender: 1,
        base_atk: 100,
        base_types: types,
        weight_hg: 500,
        max_hp,
        stats: StaticStats {
            atk: 150,
            def: 100,
            spa: 120,
            spd: 100,
            spe,
        },
        ability_spec: ability,
        item_spec: item,
        item_removable: item.removable,
        mega_forme: None,
        alt_formes: vec![],
        moves,
    }
}

fn make_ctx(
    game_type: GameType,
    team0: Vec<StaticPokemonData>,
    team1: Vec<StaticPokemonData>,
) -> StaticContext {
    let mut type_chart = [0i8; 18 * 18];
    type_chart[(TypeId::Fire as usize) * 18 + (TypeId::Grass as usize)] = 1;
    type_chart[(TypeId::Rock as usize) * 18 + (TypeId::Fire as usize)] = 1;
    type_chart[(TypeId::Rock as usize) * 18 + (TypeId::Flying as usize)] = 1;
    type_chart[(TypeId::Normal as usize) * 18 + (TypeId::Ghost as usize)] = -99;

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
        feature_mask: feature_bit::MEGA | feature_bit::HAZARDS | feature_bit::TAUNT,
        track_spa_boost: [true, true],
        track_spd_boost: [true, true],
        type_chart,
        sides: [
            StaticSideData { team: team0 },
            StaticSideData { team: team1 },
        ],
        struggle_move: make_move(
            b"struggle",
            TypeId::Normal,
            MoveCategory::Physical,
            50,
            0,
            MoveTargetType::RandomNormal,
            MoveSpecialKind::Struggle,
        ),
    }
}

fn make_state(ctx: &StaticContext) -> PersistentState {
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

#[test]
fn legal_side_actions_doubles_mega_taunt_trapping_and_switch() {
    let atk_mv = make_move(
        b"flamethrower",
        TypeId::Fire,
        MoveCategory::Special,
        90,
        0,
        MoveTargetType::Normal,
        MoveSpecialKind::Standard,
    );
    let status_mv = make_move(
        b"protect",
        TypeId::Normal,
        MoveCategory::Status,
        0,
        4,
        MoveTargetType::SelfTarget,
        MoveSpecialKind::Protect,
    );
    let mut p0 = make_poke(
        b"charizard",
        [TypeId::Fire, TypeId::Flying],
        160,
        100,
        empty_ability(),
        item_of(b"charizarditey", ItemArchetype::MegaStone),
        vec![atk_mv.clone(), status_mv.clone()],
    );
    p0.mega_forme = Some(StaticFormeData {
        species_id_hash: fnv1a_id(b"charizardmegay"),
        types: [TypeId::Fire, TypeId::Flying],
        weight_hg: 1005,
        stats: StaticStats {
            atk: 120,
            def: 100,
            spa: 180,
            spd: 135,
            spe: 100,
        },
        ability_spec: empty_ability(),
    });
    let p1 = p0.clone();
    let bench = make_poke(
        b"bulbasaur",
        [TypeId::Grass, TypeId::Poison],
        120,
        60,
        empty_ability(),
        empty_item(),
        vec![atk_mv.clone()],
    );
    let ctx = make_ctx(
        GameType::Doubles,
        vec![p0.clone(), p1, bench.clone()],
        vec![p0, bench],
    );
    let mut state = make_state(&ctx);

    let acts = legal_side_actions(&ctx, &state, 0);
    // Neither action pair may Mega-evolve both active slots simultaneously
    assert!(!acts.iter().any(|sa| {
        matches!(
            (sa[0], sa[1]),
            (
                SlotAction::Move { mega: true, .. },
                SlotAction::Move { mega: true, .. }
            )
        )
    }));
    // Neither action pair may switch both slots to the same bench Pokemon
    assert!(!acts.iter().any(|sa| {
        matches!(
            (sa[0], sa[1]),
            (SlotAction::Switch { bench_index: a, .. }, SlotAction::Switch { bench_index: b, .. }) if a == b
        )
    }));

    // Taunt blocks Status moves (Protect)
    state.sides[0].pokemon[0].taunt_turns = 2;
    let taunted = legal_side_actions(&ctx, &state, 0);
    assert!(taunted
        .iter()
        .all(|sa| { !matches!(sa[0], SlotAction::Move { move_index: 1, .. }) }));

    // Trapped prevents switching for slot 0
    state.sides[0].pokemon[0].trapped = true;
    let trapped = legal_side_actions(&ctx, &state, 0);
    assert!(trapped
        .iter()
        .all(|sa| !matches!(sa[0], SlotAction::Switch { .. })));

    // Forced switch phase for slot 0 only
    state.phase = BattlePhase::Switch {
        pending_slots: vec![PendingSwitchSlot {
            side: 0,
            slot: 0,
            revive: false,
            baton_pass: false,
            shed_tail_hp: 0,
        }],
        remaining_actions: vec![],
        needs_end_of_turn: false,
    };
    let sw_acts = legal_side_actions(&ctx, &state, 0);
    assert_eq!(sw_acts.len(), 1);
    assert_eq!(
        sw_acts[0][0],
        SlotAction::Switch {
            slot: 0,
            bench_index: 2
        }
    );
    assert_eq!(sw_acts[0][1], SlotAction::Pass { slot: 1 });

    // Ended phase returns empty
    state.phase = BattlePhase::Ended { winner: 0 };
    assert!(legal_side_actions(&ctx, &state, 0).is_empty());
}

#[test]
fn damage_rolls_stab_super_effective_and_burn() {
    let flare = make_move(
        b"flareblitz",
        TypeId::Fire,
        MoveCategory::Physical,
        120,
        0,
        MoveTargetType::Normal,
        MoveSpecialKind::Standard,
    );
    let atk = make_poke(
        b"arcanine",
        [TypeId::Fire, TypeId::None],
        180,
        110,
        empty_ability(),
        empty_item(),
        vec![flare.clone()],
    );
    let def = make_poke(
        b"tangela",
        [TypeId::Grass, TypeId::None],
        180,
        80,
        empty_ability(),
        empty_item(),
        vec![flare.clone()],
    );
    let ctx = make_ctx(GameType::Singles, vec![atk], vec![def]);
    let mut state = make_state(&ctx);
    let trans = [Default::default(); 2];

    let normal = compute_damage_rolls(
        &ctx,
        &state,
        &trans,
        0,
        0,
        1,
        0,
        &flare,
        DamageRollOptions::default(),
    );
    assert!(!normal.immune);
    assert_eq!(normal.type_mod, 1);
    assert!(normal.rolls[0] > normal.rolls[15]);
    assert!(normal.rolls[15] > 100);

    // Burn halves physical damage
    state.sides[0].pokemon[0].status = StatusId::Brn;
    let burned = compute_damage_rolls(
        &ctx,
        &state,
        &trans,
        0,
        0,
        1,
        0,
        &flare,
        DamageRollOptions::default(),
    );
    assert!(burned.rolls[0] < normal.rolls[15]);
}

#[test]
fn damage_rolls_apply_rule_truncation_before_hp_saturation() {
    let mut bird = make_move(
        b"bravebird",
        TypeId::Flying,
        MoveCategory::Physical,
        120,
        0,
        MoveTargetType::Any,
        MoveSpecialKind::Standard,
    );
    bird.recoil_num = 33;
    bird.recoil_den = 100;
    let mut atk = make_poke(
        b"metagross",
        [TypeId::Steel, TypeId::Psychic],
        155,
        122,
        ability_with_flag(b"hugepower", ability_flag::HUGE_POWER),
        item_of(b"lifeorb", ItemArchetype::LifeOrb),
        vec![bird.clone()],
    );
    atk.level = 150;
    atk.stats.atk = 185;
    let mut def = make_poke(
        b"heracross",
        [TypeId::Bug, TypeId::Fighting],
        155,
        105,
        empty_ability(),
        empty_item(),
        vec![],
    );
    def.stats.def = 88;
    let mut ctx = make_ctx(GameType::Singles, vec![atk], vec![def]);
    for ty in [TypeId::Bug, TypeId::Fighting] {
        ctx.type_chart[TypeId::Flying as usize * 18 + ty as usize] = 1;
    }
    let mut state = make_state(&ctx);
    state.sides[0].pokemon[0].boosts[0] = 5;
    state.sides[1].pokemon[0].boosts[1] = -6;
    let rolls = |ctx: &StaticContext, is_crit| {
        compute_damage_rolls(
            ctx,
            &state,
            &Default::default(),
            0,
            0,
            1,
            0,
            &bird,
            DamageRollOptions {
                is_crit,
                ..Default::default()
            },
        )
        .rolls
    };

    // Champions: 1294 Atk vs 22 Def. The 96% critical roll is 50_420
    // before Life Orb and 65_536 afterwards. The 100% roll is 68_271.
    ctx.trunc_bits = false;
    assert_eq!(rolls(&ctx, false)[4], 43_689);
    let crit = rolls(&ctx, true);
    assert_eq!(&crit[..5], &[u16::MAX; 5]);
    assert_eq!(crit[5], 64_855);

    ctx.trunc_bits = true;
    let crit = rolls(&ctx, true);
    assert_eq!([crit[0], crit[4], crit[5]], [2_735, 0, 64_855]);
}

#[test]
fn hp_dist_convolution_threshold_split_and_branch_merging() {
    let mv = make_move(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        40,
        0,
        MoveTargetType::Normal,
        MoveSpecialKind::Standard,
    );
    let p = make_poke(
        b"snorlax",
        [TypeId::Normal, TypeId::None],
        100,
        50,
        empty_ability(),
        empty_item(),
        vec![mv],
    );
    let ctx = make_ctx(GameType::Singles, vec![p.clone()], vec![p]);
    let state = make_state(&ctx);
    let mut scratch = TurnScratch::new();

    let mut branch = WorkingBranch::from_root(state, 1.0);
    // 16 rolls from 45..=60 on 100 HP -> remaining HP 40..=55 (crosses 50% threshold!)
    let rolls: [u16; 16] = [
        45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60,
    ];
    apply_damage_rolls_to_hp(
        &mut branch.state.sides[1].pokemon[0],
        &rolls,
        0,
        &mut scratch,
    );
    assert_eq!(hp_min(&branch.state.sides[1].pokemon[0]), 40);
    assert_eq!(hp_max(&branch.state.sides[1].pokemon[0]), 55);

    let split = split_branch_by_threshold(branch, 1, 0, 100, HpThreshold::HalfOrLess, &mut scratch);
    assert!(split.did_split);
    let matched = split.matched.unwrap();
    let unmatched = split.unmatched.unwrap();
    // 40..=50 is 11 outcomes, 51..=55 is 5 outcomes
    assert!((matched.prob - 11.0 / 16.0).abs() < 1e-9);
    assert!((unmatched.prob - 5.0 / 16.0).abs() < 1e-9);

    // Merging two identical branches sums probabilities; finalize_outcomes expands to 16 discrete states
    let dup = matched.clone();
    let mut b1 = matched;
    b1.prob = 0.25;
    let mut b2 = dup;
    b2.prob = 0.25;
    let merged = merge_active_branches(&ctx, vec![b1, b2], &mut scratch);
    assert_eq!(merged.len(), 1);
    assert!((merged[0].prob - 0.5).abs() < 1e-9);

    let res = finalize_outcomes(&ctx, vec![merged[0].clone(), unmatched], 0.0, 2);
    let total_prob: f64 = res.outcomes.iter().map(|o| o.prob).sum();
    assert!((total_prob - (0.5 + 5.0 / 16.0)).abs() < 1e-9);
    assert!(res
        .outcomes
        .iter()
        .all(|o| o.state.sides[1].pokemon[0].hp_dist.is_none()));
}

#[test]
fn speed_ordering_trick_room_priority_and_ties() {
    let quick = make_move(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        40,
        0,
        MoveTargetType::Normal,
        MoveSpecialKind::Standard,
    );
    let status = make_move(
        b"thunderwave",
        TypeId::Electric,
        MoveCategory::Status,
        0,
        0,
        MoveTargetType::Normal,
        MoveSpecialKind::Standard,
    );
    let p_fast = make_poke(
        b"jolteon",
        [TypeId::Electric, TypeId::None],
        140,
        130,
        ability_with_flag(b"prankster", ability_flag::PRANKSTER),
        empty_item(),
        vec![quick.clone(), status.clone()],
    );
    let p_tie = make_poke(
        b"aerodactyl",
        [TypeId::Rock, TypeId::Flying],
        140,
        130,
        empty_ability(),
        empty_item(),
        vec![quick.clone()],
    );
    let ctx = make_ctx(GameType::Singles, vec![p_fast], vec![p_tie]);
    let mut state = make_state(&ctx);

    // Prankster gives +1 priority to Status moves
    assert_eq!(effective_priority(&ctx, &state, 0, 0, &status), 1);
    assert_eq!(effective_priority(&ctx, &state, 0, 0, &quick), 0);

    // Exact 2-way speed tie branches 50/50
    let mut rem: SmallVec<[PendingQueuedAction; 4]> = SmallVec::new();
    rem.push(PendingQueuedAction {
        side: 0,
        slot: 0,
        move_index: 0,
        mega: false,
        target_side: Some(1),
        target_slot: Some(0),
        priority: 0,
        speed: 130,
        sub_order: 1,
    });
    rem.push(PendingQueuedAction {
        side: 1,
        slot: 0,
        move_index: 0,
        mega: false,
        target_side: Some(0),
        target_slot: Some(0),
        priority: 0,
        speed: 130,
        sub_order: 1,
    });
    let branch = WorkingBranch::with_actions(state.clone(), 1.0, [Default::default(); 2], rem);
    let ordered = order_actions_with_speed_ties(&ctx, branch);
    assert_eq!(ordered.len(), 2);
    assert!((ordered[0].0.prob - 0.5).abs() < 1e-9);
    assert!((ordered[1].0.prob - 0.5).abs() < 1e-9);
    assert_ne!(ordered[0].1.side, ordered[1].1.side);

    // Trick Room negates effective speed (under Champions ruleset)
    state.field.trick_room_turns = 4;
    let b_tr = WorkingBranch::from_root(state, 1.0);
    assert_eq!(effective_speed(&ctx, &b_tr, 0, 0), -130);
}

#[test]
fn switch_hazards_intimidate_mega_and_residual_eot() {
    let mv = make_move(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        40,
        0,
        MoveTargetType::Normal,
        MoveSpecialKind::Standard,
    );
    let regen = make_poke(
        b"slowbro",
        [TypeId::Water, TypeId::Psychic],
        180,
        50,
        ability_with_flag(b"regenerator", ability_flag::REGENERATOR),
        empty_item(),
        vec![mv.clone()],
    );
    let mut intim = make_poke(
        b"incineroar",
        [TypeId::Fire, TypeId::Dark],
        160,
        80,
        ability_with_flag(b"intimidate", ability_flag::INTIMIDATE),
        item_of(b"mega", ItemArchetype::MegaStone),
        vec![mv.clone()],
    );
    intim.mega_forme = Some(StaticFormeData {
        species_id_hash: fnv1a_id(b"incineroarmega"),
        types: [TypeId::Fire, TypeId::Dark],
        weight_hg: 900,
        stats: StaticStats {
            atk: 180,
            def: 120,
            spa: 100,
            spd: 120,
            spe: 100,
        },
        ability_spec: ability_with_flag(b"intimidate", ability_flag::INTIMIDATE),
    });
    let opp = make_poke(
        b"kingambit",
        [TypeId::Dark, TypeId::Steel],
        200,
        70,
        ability_with_flag(b"defiant", ability_flag::DEFIANT),
        item_of(b"leftovers", ItemArchetype::Leftovers),
        vec![mv],
    );
    let ctx = make_ctx(GameType::Singles, vec![regen, intim], vec![opp]);
    let mut state = make_state(&ctx);
    state.sides[0].pokemon[0].hp = 90;
    state.sides[0].stealth_rock = true;
    state.sides[0].sticky_web = true;
    state.sides[1].pokemon[0].hp = 160;

    let mut scratch = TurnScratch::new();
    let root = WorkingBranch::from_root(state, 1.0);
    let after_sw = perform_switch_in(&ctx, vec![root], 0, 0, 1, None, &mut scratch);
    assert_eq!(after_sw.len(), 1);
    let b = &after_sw[0];
    // Slowbro healed +60 via Regenerator on switch-out (90 -> 150)
    assert_eq!(b.state.sides[0].pokemon[0].hp, 150);
    // Incineroar (Fire/Dark, 2x weak to Rock) took 1/4 = 40 SR damage (160 -> 120) and -1 Spe from Sticky Web
    assert_eq!(b.state.sides[0].pokemon[1].hp, 120);
    assert_eq!(b.state.sides[0].pokemon[1].boosts[4], -1);
    // Opponent Defiant went -1 Atk from Intimidate then +2 Atk from Defiant = +1 Atk
    assert_eq!(b.state.sides[1].pokemon[0].boosts[0], 1);

    // Mega Evolution sets mega_evolved & mega_used and re-triggers Intimidate -> Defiant (+2 net -> +2 Atk)
    let after_mega = apply_mega_evolution(&ctx, b.clone(), 0, 0, &mut scratch);
    assert!(after_mega.state.sides[0].mega_used);
    assert!(after_mega.state.sides[0].pokemon[1].mega_evolved);
    assert_eq!(after_mega.state.sides[1].pokemon[0].boosts[0], 2);

    // End-of-turn residual: Leftovers (+12 on 200 max_hp), Burn (-10 on 160 max_hp), Sandstorm (Steel immune, Fire/Dark takes 10)
    let mut eot_branch = after_mega;
    eot_branch.state.field.weather = WeatherId::Sand;
    eot_branch.state.field.weather_turns = 1;
    eot_branch.state.sides[0].pokemon[1].status = StatusId::Brn;
    let after_eot = run_end_of_turn(&ctx, vec![eot_branch], &mut scratch);
    assert_eq!(after_eot.len(), 1);
    let eb = &after_eot[0];
    assert_eq!(eb.state.field.weather, WeatherId::None);
    assert_eq!(eb.state.sides[0].pokemon[1].hp, 120 - 10 - 10); // Sand + Burn
    assert_eq!(eb.state.sides[1].pokemon[0].hp, 160 + 12); // Steel immune to Sand + Leftovers

    // Direct switch-out cleanup resets boosts
    let mut sw_out = eb.clone();
    on_switch_out(&ctx, &mut sw_out, 1, 0, &mut scratch);
    assert_eq!(sw_out.state.sides[1].pokemon[0].boosts, [0; 7]);
}

mod m2a {
    use std::collections::HashMap;

    use super::*;
    use smallvec::smallvec;

    use crate::engine::action_order::sort_legal_actions;
    use crate::engine::branch::expand_state_hp_dists;
    use crate::engine::invariance::{
        compute_equivalent_actions, ActionObservation, ACTION_OBS_CATEGORY, ACTION_OBS_EXECUTED,
        ACTION_OBS_OPP_TARGET_MATTERED, ACTION_OBS_SLEEP_ONLY,
    };
    use crate::engine::move_exec::resolve_targets;
    use crate::engine::turn::{step_battle, step_battle_dist};
    use crate::state::{SideAction, SideTurnTransient};

    fn move_action(
        slot: u8,
        move_index: i8,
        mega: bool,
        target_side: Option<u8>,
        target_slot: Option<u8>,
    ) -> SlotAction {
        SlotAction::Move {
            slot,
            move_index,
            mega,
            target_side,
            target_slot,
        }
    }

    fn unobserved_obs(flags: [u8; 4]) -> ActionObservation {
        ActionObservation {
            flags,
            priority: [0; 4],
            sub_order: [0; 4],
        }
    }

    #[test]
    fn equivalence_folds_unacted_same_priority_moves_only() {
        let tackle = make_move(
            b"tackle",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let scratch_mv = make_move(
            b"scratch",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let quick_attack = make_move(
            b"quickattack",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            1,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let p0 = make_poke(
            b"a",
            [TypeId::Normal, TypeId::None],
            100,
            100,
            empty_ability(),
            empty_item(),
            vec![tackle, scratch_mv, quick_attack],
        );
        let p1 = p0.clone();
        let ctx = make_ctx(GameType::Singles, vec![p0], vec![p1]);
        let state = make_state(&ctx);
        let chosen: SideAction = smallvec![move_action(0, 0, false, Some(1), Some(0))];
        let all: Vec<SideAction> = vec![
            chosen.clone(),
            smallvec![move_action(0, 1, false, Some(1), Some(0))],
            smallvec![move_action(0, 2, false, Some(1), Some(0))],
            smallvec![move_action(0, 0, true, Some(1), Some(0))],
        ];
        let obs = unobserved_obs([0; 4]);
        let eq = compute_equivalent_actions(&ctx, &state, 0, &chosen, &all, &obs);
        assert_eq!(eq.as_slice(), &[0, 1]);
    }

    #[test]
    fn equivalence_sleep_only_rejects_snore_and_sleep_talk() {
        let tackle = make_move(
            b"tackle",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let snore = make_move(
            b"snore",
            TypeId::Normal,
            MoveCategory::Special,
            50,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Snore,
        );
        let scratch_mv = make_move(
            b"scratch",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let p0 = make_poke(
            b"a",
            [TypeId::Normal, TypeId::None],
            100,
            100,
            empty_ability(),
            empty_item(),
            vec![tackle, snore, scratch_mv],
        );
        let p1 = p0.clone();
        let ctx = make_ctx(GameType::Singles, vec![p0], vec![p1]);
        let mut state = make_state(&ctx);
        state.sides[0].pokemon[0].status = StatusId::Slp;
        state.sides[0].pokemon[0].status_turns = 2;
        let chosen: SideAction = smallvec![move_action(0, 0, false, Some(1), Some(0))];
        let all: Vec<SideAction> = vec![
            chosen.clone(),
            smallvec![move_action(0, 1, false, Some(1), Some(0))],
            smallvec![move_action(0, 2, false, Some(1), Some(0))],
        ];
        let obs = unobserved_obs([ACTION_OBS_SLEEP_ONLY; 4]);
        let eq = compute_equivalent_actions(&ctx, &state, 0, &chosen, &all, &obs);
        assert_eq!(eq.as_slice(), &[0, 2]);
    }

    #[test]
    fn sucker_punch_category_keeps_damaging_moves_together() {
        let a = make_move(
            b"tackle",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let b = make_move(
            b"scratch",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let status = make_move(
            b"swordsdance",
            TypeId::Normal,
            MoveCategory::Status,
            0,
            0,
            MoveTargetType::SelfTarget,
            MoveSpecialKind::Standard,
        );
        let p0 = make_poke(
            b"a",
            [TypeId::Normal, TypeId::None],
            100,
            100,
            empty_ability(),
            empty_item(),
            vec![a, b, status],
        );
        let p1 = p0.clone();
        let ctx = make_ctx(GameType::Singles, vec![p0], vec![p1]);
        let state = make_state(&ctx);
        let chosen: SideAction = smallvec![move_action(0, 0, false, Some(1), Some(0))];
        let all: Vec<SideAction> = vec![
            chosen.clone(),
            smallvec![move_action(0, 1, false, Some(1), Some(0))],
            smallvec![move_action(0, 2, false, Some(1), Some(0))],
        ];
        let obs = unobserved_obs([ACTION_OBS_CATEGORY; 4]);
        let eq = compute_equivalent_actions(&ctx, &state, 0, &chosen, &all, &obs);
        assert_eq!(eq.as_slice(), &[0, 1]);
    }

    #[test]
    fn mode2_target_slot_folds_only_when_unobserved() {
        let tackle = make_move(
            b"tackle",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let p0 = make_poke(
            b"a",
            [TypeId::Normal, TypeId::None],
            100,
            100,
            empty_ability(),
            empty_item(),
            vec![tackle],
        );
        let p1 = p0.clone();
        let ctx = make_ctx(
            GameType::Doubles,
            vec![p0.clone(), p1.clone()],
            vec![p0, p1],
        );
        let state = make_state(&ctx);
        let chosen: SideAction = smallvec![
            move_action(0, 0, false, Some(1), Some(0)),
            move_action(1, 0, false, Some(1), Some(0)),
        ];
        let swapped: SideAction = smallvec![
            move_action(0, 0, false, Some(1), Some(1)),
            move_action(1, 0, false, Some(1), Some(0)),
        ];
        let all = vec![chosen.clone(), swapped];
        let obs = unobserved_obs([ACTION_OBS_EXECUTED; 4]);
        assert_eq!(
            compute_equivalent_actions(&ctx, &state, 0, &chosen, &all, &obs).as_slice(),
            &[0, 1]
        );
        let obs = unobserved_obs([ACTION_OBS_EXECUTED | ACTION_OBS_OPP_TARGET_MATTERED; 4]);
        assert!(compute_equivalent_actions(&ctx, &state, 0, &chosen, &all, &obs).is_empty());
    }

    #[test]
    fn resolve_targets_marks_opponent_slot_mattering() {
        let tackle = make_move(
            b"tackle",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let p0 = make_poke(
            b"a",
            [TypeId::Normal, TypeId::None],
            100,
            100,
            empty_ability(),
            empty_item(),
            vec![tackle.clone()],
        );
        let p1 = p0.clone();
        let ctx = make_ctx(
            GameType::Doubles,
            vec![p0.clone(), p1.clone()],
            vec![p0, p1],
        );

        let both = make_state(&ctx);
        let trans = [SideTurnTransient::default(); 2];
        let mut obs = unobserved_obs([0; 4]);
        resolve_targets(
            &ctx,
            &both,
            &trans,
            0,
            0,
            Some(1),
            Some(0),
            &tackle,
            &mut obs,
        );
        assert_ne!(obs.flags[0] & ACTION_OBS_OPP_TARGET_MATTERED, 0);

        let mut one = make_state(&ctx);
        one.sides[1].active[1] = -1;
        let mut obs = unobserved_obs([0; 4]);
        resolve_targets(
            &ctx,
            &one,
            &trans,
            0,
            0,
            Some(1),
            Some(0),
            &tackle,
            &mut obs,
        );
        assert_eq!(obs.flags[0] & ACTION_OBS_OPP_TARGET_MATTERED, 0);
    }

    #[test]
    fn slower_mon_koed_before_moving_keeps_slot_unobserved() {
        let fast_mv = make_move(
            b"bodyslam",
            TypeId::Normal,
            MoveCategory::Physical,
            120,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let tackle = make_move(
            b"tackle",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let scratch_mv = make_move(
            b"scratch",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let quick_attack = make_move(
            b"quickattack",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            1,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let fast = make_poke(
            b"fast",
            [TypeId::Normal, TypeId::None],
            100,
            200,
            empty_ability(),
            empty_item(),
            vec![fast_mv],
        );
        let slow = make_poke(
            b"slow",
            [TypeId::Normal, TypeId::None],
            10,
            10,
            empty_ability(),
            empty_item(),
            vec![tackle, scratch_mv, quick_attack],
        );
        let ctx = make_ctx(GameType::Singles, vec![fast], vec![slow]);
        let state = make_state(&ctx);
        let p1: SideAction = smallvec![move_action(0, 0, false, Some(1), Some(0))];
        let p2: SideAction = smallvec![move_action(0, 0, false, Some(0), Some(0))];
        let mut scratch = TurnScratch::new();
        let res = step_battle(&ctx, &state, &p1, &p2, &mut scratch);
        assert_eq!(
            res.obs.flags[1] & (ACTION_OBS_EXECUTED | ACTION_OBS_SLEEP_ONLY),
            0
        );
        let chosen: SideAction = smallvec![move_action(0, 0, false, Some(0), Some(0))];
        let all: Vec<SideAction> = vec![
            chosen.clone(),
            smallvec![move_action(0, 1, false, Some(0), Some(0))],
            smallvec![move_action(0, 2, false, Some(0), Some(0))],
        ];
        let eq = compute_equivalent_actions(&ctx, &state, 1, &chosen, &all, &res.obs);
        assert_eq!(eq.as_slice(), &[0, 1]);
    }

    #[test]
    fn distributional_step_matches_discrete_after_expansion() {
        let move_spec = make_move(
            b"tackle",
            TypeId::Normal,
            MoveCategory::Physical,
            20,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let p0 = make_poke(
            b"a",
            [TypeId::Normal, TypeId::None],
            400,
            100,
            empty_ability(),
            empty_item(),
            vec![move_spec],
        );
        let p1 = p0.clone();
        let ctx = make_ctx(GameType::Singles, vec![p0], vec![p1]);
        let state = make_state(&ctx);
        let p1a: SideAction = smallvec![move_action(0, 0, false, Some(1), Some(0))];
        let p2a: SideAction = smallvec![SlotAction::Pass { slot: 0 }];
        let mut discrete_scratch = TurnScratch::new();
        let discrete = step_battle(&ctx, &state, &p1a, &p2a, &mut discrete_scratch);
        let mut dist_scratch = TurnScratch::new();
        let dist = step_battle_dist(&ctx, &state, &p1a, &p2a, &mut dist_scratch);
        assert!(dist.outcomes.iter().any(|o| o
            .state
            .sides
            .iter()
            .any(|s| s.pokemon.iter().any(|p| p.hp_dist.is_some()))));

        let aggregate = |res: &crate::engine::StepResult| {
            let mut map: HashMap<u64, f64> = HashMap::new();
            for o in &res.outcomes {
                for (st, p) in expand_state_hp_dists(o.state.clone(), o.prob) {
                    *map.entry(st.canonical_hash(&ctx)).or_default() += p;
                }
            }
            map
        };
        let d0 = aggregate(&discrete);
        let d1 = aggregate(&dist);
        let mut keys: Vec<u64> = d0.keys().chain(d1.keys()).copied().collect();
        keys.sort_unstable();
        keys.dedup();
        let tvd: f64 = keys
            .iter()
            .map(|k| {
                let a = d0.get(k).copied().unwrap_or(0.0);
                let b = d1.get(k).copied().unwrap_or(0.0);
                (a - b).abs()
            })
            .sum::<f64>()
            * 0.5;
        assert!(tvd <= 1e-12, "TVD too large: {tvd}");
    }

    #[test]
    fn sort_legal_actions_permutes_and_ranks_high_value_first() {
        let fake_out = make_move(
            b"fakeout",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            3,
            MoveTargetType::Normal,
            MoveSpecialKind::FakeOut,
        );
        let strong = make_move(
            b"gigaimpact",
            TypeId::Normal,
            MoveCategory::Physical,
            250,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let tackle = make_move(
            b"tackle",
            TypeId::Normal,
            MoveCategory::Physical,
            40,
            0,
            MoveTargetType::Normal,
            MoveSpecialKind::Standard,
        );
        let p0 = make_poke(
            b"a",
            [TypeId::Normal, TypeId::None],
            100,
            100,
            empty_ability(),
            empty_item(),
            vec![fake_out, strong, tackle],
        );
        let p1 = p0.clone();
        let weak_foe = make_poke(
            b"foe",
            [TypeId::Normal, TypeId::None],
            40,
            50,
            empty_ability(),
            empty_item(),
            vec![],
        );
        let ctx = make_ctx(
            GameType::Doubles,
            vec![p0.clone(), p1],
            vec![weak_foe.clone(), weak_foe],
        );
        let mut state = make_state(&ctx);
        state.sides[0].pokemon[0].active_turns = 1;

        let fake: SideAction = smallvec![
            move_action(0, 0, false, Some(1), Some(0)),
            SlotAction::Pass { slot: 1 }
        ];
        let lethal: SideAction = smallvec![
            move_action(0, 1, false, Some(1), Some(0)),
            SlotAction::Pass { slot: 1 }
        ];
        let ally_attack: SideAction = smallvec![
            move_action(0, 2, false, Some(0), Some(1)),
            SlotAction::Pass { slot: 1 }
        ];
        let original = vec![fake.clone(), ally_attack.clone(), lethal.clone()];
        let mut actions = original.clone();
        sort_legal_actions(&ctx, &state, 0, &mut actions);
        for sa in &original {
            assert_eq!(
                actions.iter().filter(|x| *x == sa).count(),
                original.iter().filter(|x| *x == sa).count()
            );
        }
        assert_eq!(actions[0], lethal);
        assert_eq!(actions[2], ally_attack);
    }
}

#[test]
fn terminal_distributions_keep_wins_and_draws_separate_in_any_order() {
    use crate::engine::branch::finalize_outcomes_dist;
    let p = make_poke(
        b"test",
        [TypeId::Normal, TypeId::None],
        100,
        50,
        empty_ability(),
        empty_item(),
        vec![],
    );
    let ctx = make_ctx(GameType::Singles, vec![p.clone()], vec![p]);
    let mut branches = [(0, 0.25), (1, 0.125), (2, 0.5), (1, 0.125)].map(|(winner, prob)| {
        let mut s = make_state(&ctx);
        s.phase = BattlePhase::Ended { winner };
        WorkingBranch::from_root(s, prob)
    });
    for _ in 0..branches.len() {
        for finish in [finalize_outcomes, finalize_outcomes_dist] {
            let result = finish(&ctx, branches.to_vec(), 0., 4);
            assert_eq!(result.remaining_mass, 0.);
            assert_eq!(result.outcomes.len(), 3);
            for (utility, expected) in [(1., 0.25), (-1., 0.25), (0., 0.5)] {
                let outcome = result
                    .outcomes
                    .iter()
                    .find(|o| o.terminal == Some(utility))
                    .unwrap();
                assert_eq!(outcome.prob, expected);
            }
        }
        branches.rotate_left(1);
    }
}

#[test]
fn tiny_branches_and_discrete_hp_tails_accumulate_once() {
    use crate::engine::branch::{finalize_outcomes_dist, EPS};
    use crate::state::HpEntry;

    let p = make_poke(
        b"test",
        [TypeId::Normal, TypeId::None],
        100,
        50,
        empty_ability(),
        empty_item(),
        vec![],
    );
    let ctx = make_ctx(GameType::Singles, vec![p.clone()], vec![p]);
    let branch = |prob| WorkingBranch::from_root(make_state(&ctx), prob);
    let mut scratch = TurnScratch::new();
    let tail = EPS / 2.;
    for count in 1..=3 {
        let batch = vec![branch(tail); count];
        assert!(merge_active_branches(&ctx, batch, &mut scratch).is_empty());
        for finish in [finalize_outcomes, finalize_outcomes_dist] {
            let result = finish(&ctx, vec![branch(EPS); count], scratch.discarded_mass, 1);
            assert!(result.outcomes.is_empty());
            assert!((result.remaining_mass - (tail + EPS) * count as f64).abs() < 1e-26);
        }
        scratch.clear();
    }
    let sub_ulp = finalize_outcomes(&ctx, vec![branch(1e-40)], tail, 1);
    assert_eq!(sub_ulp.remaining_mass, tail.next_up());
    let mut hp = branch(0.5);
    hp.state.sides[0].pokemon[0].hp_dist = Some(Box::new(smallvec::smallvec![
        HpEntry { hp: 99, prob: EPS },
        HpEntry {
            hp: 100,
            prob: 1. - EPS
        },
    ]));
    for branches in [vec![hp.clone()], vec![hp, branch(0.5)]] {
        assert_eq!(
            finalize_outcomes(&ctx, branches, 0., 1).remaining_mass,
            tail
        );
    }
}
