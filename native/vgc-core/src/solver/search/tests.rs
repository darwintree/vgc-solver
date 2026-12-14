//! End-to-end tests for the single-threaded bounded solver lane.

use crate::context::{
    feature_bit, fnv1a_id, move_flag, AbilitySpec, GameType, ItemArchetype, ItemSpec, MoveCategory,
    MoveSpec, MoveSpecialKind, MoveTargetType, RulesetConfig, RulesetId, StaticContext,
    StaticPokemonData, StaticSideData, StaticStats, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::solver::search::{solve_bounded, BoundedSolveOptions};
use crate::state::{BattlePhase, FieldState, PersistentState, PokemonState, SideState};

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

fn make_move(
    name: &[u8],
    move_type: TypeId,
    category: MoveCategory,
    bp: u16,
    accuracy: u8,
    special_kind: MoveSpecialKind,
) -> MoveSpec {
    MoveSpec {
        id_hash: fnv1a_id(name),
        move_type,
        category,
        base_power: bp,
        accuracy,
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
        special_kind,
        opt_hp_monotone: 0,
        opt_flags: 0,
    }
}

fn protect_move() -> MoveSpec {
    let mut m = make_move(
        b"protect",
        TypeId::Normal,
        MoveCategory::Status,
        0,
        0,
        MoveSpecialKind::Protect,
    );
    m.flags |= move_flag::PROTECT;
    m
}

fn poke(name: &[u8], hp: u16, spe: u16, atk: u16, moves: Vec<MoveSpec>) -> StaticPokemonData {
    StaticPokemonData {
        species_id_hash: fnv1a_id(name),
        level: 50,
        gender: 1,
        base_atk: 100,
        base_types: [TypeId::Normal, TypeId::None],
        weight_hg: 500,
        max_hp: hp,
        stats: StaticStats {
            atk,
            def: 100,
            spa: 100,
            spd: 100,
            spe,
        },
        ability_spec: empty_ability(),
        item_spec: empty_item(),
        item_removable: false,
        mega_forme: None,
        alt_formes: vec![],
        moves,
    }
}

fn make_ctx(team0: Vec<StaticPokemonData>, team1: Vec<StaticPokemonData>) -> StaticContext {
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
        game_type: GameType::Singles,
        active_count: 1,
        trunc_bits: true,
        feature_mask: feature_bit::PROTECT_STALL | feature_bit::MEGA,
        track_spa_boost: [true, true],
        track_spd_boost: [true, true],
        type_chart: {
            let mut chart = [0i8; 18 * 18];
            chart[TypeId::Fire as usize * 18 + TypeId::Grass as usize] = 1;
            chart
        },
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
                    ..PokemonState::default()
                }
            })
            .collect();
        let active_len = ctx.active_count.min(team.len() as u8);
        let mut active = [-1i8; 2];
        for (index, value) in active.iter_mut().enumerate().take(active_len as usize) {
            *value = index as i8;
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

fn options(max_nodes: usize, tolerance: f64) -> BoundedSolveOptions {
    BoundedSolveOptions {
        tolerance,
        max_search_ms: 0,
        max_nodes,
        warm_start_root: true,
        lazy_cells: true,
        ..BoundedSolveOptions::default()
    }
}

#[test]
fn terminal_root_returns_exact_value() {
    let ctx = make_ctx(
        vec![poke(b"a", 100, 100, 100, vec![])],
        vec![poke(b"b", 100, 100, 100, vec![])],
    );
    let mut state = make_state(&ctx);
    state.phase = BattlePhase::Ended { winner: 0 };
    let result = solve_bounded(ctx, state, options(1000, 1e-3));
    assert!(result.converged);
    assert!(result.exact);
    assert_eq!(result.stop_reason, None);
    assert!((result.value - 1.0).abs() < 1e-12);
    assert_eq!(result.lower_bound, result.upper_bound);
}

pub(crate) fn deterministic_ko() -> (StaticContext, PersistentState) {
    let hit = make_move(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        250,
        0,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        vec![poke(b"fast", 120, 200, 200, vec![hit.clone()])],
        vec![poke(b"slow", 120, 10, 10, vec![hit])],
    );
    let state = make_state(&ctx);
    (ctx, state)
}

#[test]
fn memory_report_after_deterministic_ko() {
    use crate::solver::memory_report::solve_bounded_with_memory_report;
    let (ctx, state) = deterministic_ko();
    let (result, report) = solve_bounded_with_memory_report(ctx, state, options(100, 1e-3));
    assert!(result.exact);
    assert_eq!(report.counts.total_nodes, result.stats.nodes);
    assert_eq!(report.counts.initialized_matrix_nodes, 1);
    assert_eq!(
        report.counts.total_matrix_coords,
        result.payoff_matrix.len()
    );
    assert!(report.arena_node_structs > 0 && report.arena_node_states > 0);
    assert!(report.tt_table >= report.arena_node_states);
    assert!(report.matrix_dense_arrays > 0);
    assert!(report.total_accounted_bytes > 0);
    assert_eq!(
        report.total_accounted_bytes,
        report
            .categories()
            .iter()
            .map(|(_, bytes)| bytes)
            .sum::<usize>()
    );
}

#[test]
fn deterministic_ko_converges_to_exact_one() {
    let (ctx, state) = deterministic_ko();
    let result = solve_bounded(ctx, state, options(50_000, 1e-3));
    assert!(result.converged, "stop={:?}", result.stop_reason);
    assert!(result.exact);
    assert!((result.value - 1.0).abs() < 1e-9, "value={}", result.value);
    assert_eq!(
        result.payoff_matrix.len(),
        result.root_actions1.len() * result.root_actions2.len()
    );
}

#[test]
fn stochastic_damage_stays_inside_certified_interval() {
    let hit = make_move(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        20,
        85,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        vec![poke(b"one", 30, 100, 120, vec![hit.clone()])],
        vec![poke(b"two", 30, 90, 110, vec![hit])],
    );
    let state = make_state(&ctx);
    let result = solve_bounded(ctx, state, options(20_000, 1e-3));
    assert!(result.lower_bound <= result.value && result.value <= result.upper_bound);
    let sum: f64 = result.p1_strategy.iter().sum();
    assert!((sum - 1.0).abs() < 1e-6, "p1 sum={sum}");
    assert_eq!(
        result.payoff_matrix.len(),
        result.root_actions1.len() * result.root_actions2.len()
    );
    assert_eq!(
        result.payoff_matrix_lower.len(),
        result.payoff_matrix_upper.len()
    );
    assert!(
        result.upper_bound - result.lower_bound <= 1e-3 + 1e-12 || result.stop_reason.is_some(),
        "width={} stop={:?}",
        result.upper_bound - result.lower_bound,
        result.stop_reason
    );
}

#[test]
fn protect_stall_triggers_contraction() {
    let hit = make_move(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        25,
        100,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        vec![poke(
            b"staller",
            40,
            120,
            100,
            vec![protect_move(), hit.clone()],
        )],
        vec![poke(b"attacker", 40, 90, 100, vec![hit])],
    );
    let mut state = make_state(&ctx);
    state.sides[0].pokemon[0].protect_streak = 1;
    state.sides[0].pokemon[0].active_turns = 3;
    let result = solve_bounded(ctx, state, options(20_000, 5e-3));
    assert!(result.lower_bound <= result.value && result.value <= result.upper_bound);
    assert!(
        result.stats.protect_contractions > 0,
        "stop={:?} expanded_cells={}",
        result.stop_reason,
        result.stats.expanded_cells
    );
}

#[test]
fn equivalence_folding_fills_cells() {
    let quick = make_move(
        b"quick",
        TypeId::Normal,
        MoveCategory::Physical,
        30,
        100,
        MoveSpecialKind::Standard,
    );
    let slow = make_move(
        b"slow",
        TypeId::Normal,
        MoveCategory::Physical,
        25,
        100,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        vec![poke(b"a", 30, 120, 100, vec![quick.clone(), slow.clone()])],
        vec![poke(b"b", 30, 90, 100, vec![quick, slow])],
    );
    let state = make_state(&ctx);
    let result = solve_bounded(ctx, state, options(20_000, 5e-3));
    assert!(
        result.stats.equiv_cells_filled > 0,
        "stop={:?} expanded_cells={}",
        result.stop_reason,
        result.stats.expanded_cells
    );
}

#[test]
fn max_nodes_stops_cleanly_without_false_convergence() {
    let hit = make_move(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        20,
        100,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        vec![poke(
            b"tank",
            400,
            100,
            80,
            vec![hit.clone(), protect_move()],
        )],
        vec![poke(b"wall", 400, 90, 80, vec![hit, protect_move()])],
    );
    let state = make_state(&ctx);
    let result = solve_bounded(ctx, state, options(4, 1e-3));
    assert_eq!(result.stop_reason.as_deref(), Some("max_nodes"));
    assert!(!result.converged);
    assert!(result.upper_bound - result.lower_bound > 1e-3);
}

#[test]
fn pure_chain_backup_has_zero_width_drift_past_ten_plies() {
    use crate::solver::arena::{BoundedOutcome, NodeMatrix};
    use crate::solver::backup::{refresh_node, BackupScratch};
    use crate::state::SideAction;

    let hit = make_move(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        20,
        100,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        vec![poke(b"a", 100, 100, 80, vec![hit.clone()])],
        vec![poke(b"b", 100, 90, 80, vec![hit])],
    );
    let base = make_state(&ctx);
    let (solver, _, _) = prepare(ctx, base.clone(), options(100, 1e-3));
    let root = solver.root_id;
    let mut nodes = vec![root];
    for depth in 1..16u16 {
        let mut st = base.clone();
        st.sides[0].pokemon[0].hp = 100 - depth;
        let id = solver.arena.alloc(st, None).unwrap();
        nodes.push(id);
    }
    for &id in &nodes {
        let node = solver.arena.get(id);
        let _ = node.actions1.set(vec![SideAction::new()]);
        let _ = node.actions2.set(vec![SideAction::new()]);
        node.publish_initialized();
        let _ = node
            .matrix
            .set(std::sync::RwLock::new(NodeMatrix::new(1, 1)));
    }
    for i in 0..16 {
        let outcome = if i + 1 < 16 {
            BoundedOutcome::concrete_interned(1.0, nodes[i + 1], 0)
        } else {
            BoundedOutcome::terminal(1.0, 1.0, 0)
        };
        let node = solver.arena.get(nodes[i]);
        let mut m = node.matrix.get().unwrap().write().unwrap();
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![outcome]);
        m.mark_group_dirty(gid);
        node.mark_dirty();
    }
    let mut scratch = BackupScratch::new();
    for &id in nodes.iter().rev() {
        refresh_node(
            &Advance::new(&solver, Default::default()),
            id,
            &mut scratch,
            false,
        );
    }
    let root_bound = solver.arena.get(root).bound.read();
    assert_eq!(root_bound.lower, 1.0);
    assert_eq!(root_bound.upper, 1.0);
    assert_eq!(root_bound.width(), 0.0);
}

mod certificates;
mod lazy;
mod probability;
mod sparse;
mod switches;

use super::{Advance, AdvanceOptions, SharedSolver, SolverSession};
fn prepare(
    ctx: StaticContext,
    mut state: PersistentState,
    o: BoundedSolveOptions,
) -> (SharedSolver, PersistentState, AdvanceOptions) {
    state.canonicalize_in_place(&ctx);
    (SharedSolver::new(ctx, o.into()), state, o.into())
}
fn search(
    solver: &Advance,
    state: PersistentState,
    on_action: impl FnMut(crate::solver::frontier::FrontierAction),
) {
    let id = super::ops::intern_state(solver, state, &mut Default::default()).unwrap();
    super::ops::initialize_node(solver, id);
    solver.run(&mut vec![id], on_action);
}
mod budget;
mod session;
