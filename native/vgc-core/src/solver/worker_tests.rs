//! Concurrency soundness tests for the M3 worker pool.
//!
//! Baseline intervals come from the single-threaded lane on identical inputs.
//! Every parallel run must overlap that baseline, keep valid strategies and
//! report the exact root payoff dimensions.

use std::collections::HashMap;

use crate::context::{
    feature_bit, fnv1a_id, move_flag, AbilitySpec, GameType, ItemArchetype, ItemSpec, MoveCategory,
    MoveSpec, MoveSpecialKind, MoveTargetType, RulesetConfig, RulesetId, StaticContext,
    StaticPokemonData, StaticSideData, StaticStats, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::solver::search::{solve_bounded, BoundedSolveOptions, BoundedSolveResult};
use crate::state::{BattlePhase, FieldState, PersistentState, PokemonState, SideState};

const OVERLAP_EPS: f64 = 1e-5;

#[rustfmt::skip]
fn empty_ability() -> AbilitySpec {
    AbilitySpec {
        id_hash: 0, supported: true, feature_bits: 0, opt_flags: 0, opt_hp_threshold: 0,
        sets_weather: WeatherId::None, sets_terrain: TerrainId::None,
        speed_double_weather: WeatherId::None, speed_double_terrain: TerrainId::None,
        evasion_weather: WeatherId::None, pinch_type: TypeId::None,
        offense_type_boost_type: TypeId::None, offense_type_boost_mult: 0.0,
        offense_type_boost_den: 4096, ate_type: TypeId::None, immune_type: TypeId::None,
        immune_boost_stat: 255, immune_boost_stages: 0, embody_aspect_stat: 255,
        contact_status: StatusId::None, contact_status_chance: 0, status_immune: 0,
        flags: [0; 3],
    }
}

#[rustfmt::skip]
fn empty_item() -> ItemSpec {
    ItemSpec {
        id_hash: 0, archetype: ItemArchetype::None, supported: true, removable: false,
        feature_bits: 0, opt_flags: 0, affected_type: TypeId::None, cures_status: 0,
        seed_terrain: TerrainId::None, seed_stat: 0, extended_weather: WeatherId::None,
        is_berry: false, fling_power: 0, fling_status: StatusId::None, fling_volatile: 0,
    }
}

fn item_of(archetype: ItemArchetype) -> ItemSpec {
    ItemSpec {
        id_hash: (archetype as u64) + 7,
        archetype,
        removable: true,
        supported: true,
        is_berry: matches!(
            archetype,
            ItemArchetype::SitrusBerry
                | ItemArchetype::OranBerry
                | ItemArchetype::StatusBerry
                | ItemArchetype::ResistBerry
        ),
        ..empty_item()
    }
}

fn make_move(
    name: &[u8],
    category: MoveCategory,
    bp: u16,
    accuracy: u8,
    special_kind: MoveSpecialKind,
) -> MoveSpec {
    MoveSpec {
        id_hash: fnv1a_id(name),
        move_type: TypeId::Normal,
        category,
        base_power: bp,
        accuracy,
        pp: 16,
        max_pp: 16,
        crit_ratio: 1,
        target: MoveTargetType::Normal,
        flags: move_flag::PROTECTABLE,
        special_kind,
        ..blank_move()
    }
}

#[rustfmt::skip]
fn blank_move() -> MoveSpec {
    MoveSpec {
        id_hash: 0, move_type: TypeId::Normal, category: MoveCategory::Status, base_power: 0,
        accuracy: 0, priority: 0, pp: 16, max_pp: 16, crit_ratio: 1,
        target: MoveTargetType::Normal, flags: move_flag::PROTECTABLE, volatile_status: 0,
        fixed_damage_kind: 0, fixed_damage_value: 0, multihit_min: 0, multihit_max: 0,
        has_self_boosts: false, self_boosts: [0; 7], has_target_boosts: false,
        target_boosts: [0; 7], status_inflict: StatusId::None, secondaries: vec![],
        recoil_num: 0, recoil_den: 0, drain_num: 0, drain_den: 0,
        sets_weather: WeatherId::None, sets_terrain: TerrainId::None,
        special_kind: MoveSpecialKind::Standard, opt_hp_monotone: 0, opt_flags: 0,
    }
}

fn protect_move() -> MoveSpec {
    let mut m = make_move(
        b"protect",
        MoveCategory::Status,
        0,
        0,
        MoveSpecialKind::Protect,
    );
    m.flags |= move_flag::PROTECT;
    m
}

fn drain_move(bp: u16) -> MoveSpec {
    let mut m = make_move(
        b"drainpunch",
        MoveCategory::Physical,
        bp,
        100,
        MoveSpecialKind::Standard,
    );
    m.flags |= move_flag::PUNCH;
    m.drain_num = 1;
    m.drain_den = 2;
    m
}

fn poke(
    name: &[u8],
    hp: u16,
    spe: u16,
    atk: u16,
    item: ItemSpec,
    moves: Vec<MoveSpec>,
) -> StaticPokemonData {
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
        item_spec: item,
        item_removable: item.archetype != ItemArchetype::None,
        mega_forme: None,
        alt_formes: vec![],
        moves,
    }
}

#[rustfmt::skip]
fn make_ctx(
    game_type: GameType,
    active_count: u8,
    team0: Vec<StaticPokemonData>,
    team1: Vec<StaticPokemonData>,
) -> StaticContext {
    StaticContext {
        ruleset: RulesetConfig {
            id: RulesetId::Champions, paralysis_chance: 0.125, sleep_duration_count: 2,
            sleep_durations: [(2, 1.0 / 3.0), (3, 2.0 / 3.0), (0, 0.0), (0, 0.0)],
            freeze_thaw_chance: 0.25, freeze_max_turns: 3, trick_room_negates_speed: true,
            mega_evolution_enabled: true, protect_bypass_multiplier: 0.25, healer_chance: 0.5,
            flash_fire_persists_on_ability_change: true, stalwart_bypasses_sub: true,
            toxic_boost_multiplier: 2.0, last_resort_disables_in_selection: true,
            commander_redirects_attacks: true,
        },
        game_type, active_count, trunc_bits: true,
        feature_mask: feature_bit::PROTECT_STALL | feature_bit::MEGA,
        track_spa_boost: [true, true], track_spd_boost: [true, true],
        type_chart: [0i8; 18 * 18],
        sides: [StaticSideData { team: team0 }, StaticSideData { team: team1 }],
        struggle_move: make_move(b"struggle", MoveCategory::Physical, 50, 0, MoveSpecialKind::Struggle),
    }
}

fn make_state(ctx: &StaticContext) -> PersistentState {
    let build_side = |s: usize| {
        let team = &ctx.sides[s].team;
        let pokemon: Vec<PokemonState> = team
            .iter()
            .map(|sp| PokemonState {
                hp: sp.max_hp,
                pp_len: sp.moves.len().min(4) as u8,
                pp: std::array::from_fn(|i| sp.moves.get(i).map_or(0, |m| m.pp)),
                ..PokemonState::default()
            })
            .collect();
        let active_len = ctx.active_count.min(team.len() as u8);
        let active = std::array::from_fn(|i| if i < active_len as usize { i as i8 } else { -1 });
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

fn solve(
    ctx: &StaticContext,
    state: &PersistentState,
    threads: usize,
    max_nodes: usize,
    max_search_ms: u64,
    tolerance: f64,
) -> BoundedSolveResult {
    let options = BoundedSolveOptions {
        tolerance,
        max_search_ms,
        max_nodes,
        warm_start_root: true,
        lazy_cells: true,
        threads,
        ..BoundedSolveOptions::default()
    };
    solve_bounded(ctx.clone(), state.clone(), options)
}

fn assert_strategies_and_shape(result: &BoundedSolveResult) {
    let (m, n) = (result.root_actions1.len(), result.root_actions2.len());
    assert_eq!(result.payoff_matrix.len(), m * n, "payoff shape");
    assert_eq!(result.payoff_matrix_lower.len(), m * n, "lower shape");
    assert_eq!(result.payoff_matrix_upper.len(), m * n, "upper shape");
    let p1: f64 = result.p1_strategy.iter().sum();
    let p2: f64 = result.p2_strategy.iter().sum();
    assert!((p1 - 1.0).abs() < 1e-6, "p1 strategy sum {p1}");
    assert!((p2 - 1.0).abs() < 1e-6, "p2 strategy sum {p2}");
    assert!(result.lower_bound <= result.value && result.value <= result.upper_bound);
}

fn assert_overlaps(
    baseline: &BoundedSolveResult,
    parallel: &BoundedSolveResult,
    label: &str,
    tolerance: f64,
) {
    let lo = baseline.lower_bound.max(parallel.lower_bound);
    let hi = baseline.upper_bound.min(parallel.upper_bound);
    assert!(
        lo <= hi + OVERLAP_EPS,
        "{label}: intervals disjoint base=[{},{}] parallel=[{},{}]",
        baseline.lower_bound,
        baseline.upper_bound,
        parallel.lower_bound,
        parallel.upper_bound
    );
    assert_strategies_and_shape(parallel);
    if parallel.converged {
        assert!(
            parallel.upper_bound - parallel.lower_bound <= tolerance + OVERLAP_EPS,
            "{label}: false convergence width"
        );
    }
}

/// Deterministic KO battle.
fn ko_fixture() -> (StaticContext, PersistentState) {
    let hit = make_move(
        b"tackle",
        MoveCategory::Physical,
        250,
        0,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        GameType::Singles,
        1,
        vec![poke(
            b"fast",
            120,
            200,
            200,
            empty_item(),
            vec![hit.clone()],
        )],
        vec![poke(b"slow", 120, 10, 10, empty_item(), vec![hit])],
    );
    let state = make_state(&ctx);
    (ctx, state)
}

/// Stochastic damage battle.
fn stochastic_fixture() -> (StaticContext, PersistentState) {
    let hit = make_move(
        b"tackle",
        MoveCategory::Physical,
        20,
        85,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        GameType::Singles,
        1,
        vec![poke(b"one", 30, 100, 120, empty_item(), vec![hit.clone()])],
        vec![poke(b"two", 30, 90, 110, empty_item(), vec![hit])],
    );
    let state = make_state(&ctx);
    (ctx, state)
}

/// Protect stall battle that triggers contraction.
fn protect_fixture() -> (StaticContext, PersistentState) {
    let hit = make_move(
        b"tackle",
        MoveCategory::Physical,
        25,
        100,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        GameType::Singles,
        1,
        vec![poke(
            b"staller",
            40,
            120,
            100,
            empty_item(),
            vec![protect_move(), hit.clone()],
        )],
        vec![poke(b"attacker", 40, 90, 100, empty_item(), vec![hit])],
    );
    let mut state = make_state(&ctx);
    state.sides[0].pokemon[0].protect_streak = 1;
    state.sides[0].pokemon[0].active_turns = 3;
    (ctx, state)
}

/// Conditional-monotone battle: Sitrus Berry + Drain Punch + Focus Sash.
fn conditional_fixture() -> (StaticContext, PersistentState) {
    let ctx = make_ctx(
        GameType::Singles,
        1,
        vec![poke(
            b"drainer",
            24,
            110,
            110,
            item_of(ItemArchetype::SitrusBerry),
            vec![drain_move(30), protect_move()],
        )],
        vec![poke(
            b"bulky",
            24,
            90,
            100,
            item_of(ItemArchetype::SitrusBerry),
            vec![drain_move(30), protect_move()],
        )],
    );
    let state = make_state(&ctx);
    (ctx, state)
}

/// Doubles battle with two active Pokemon per side.
fn doubles_fixture() -> (StaticContext, PersistentState) {
    let hit = make_move(
        b"tackle",
        MoveCategory::Physical,
        40,
        90,
        MoveSpecialKind::Standard,
    );
    let ctx = make_ctx(
        GameType::Doubles,
        2,
        vec![
            poke(b"d1", 50, 120, 110, empty_item(), vec![hit.clone()]),
            poke(
                b"d2",
                50,
                90,
                100,
                item_of(ItemArchetype::SitrusBerry),
                vec![hit.clone(), protect_move()],
            ),
        ],
        vec![
            poke(b"e1", 50, 100, 105, empty_item(), vec![hit.clone()]),
            poke(
                b"e2",
                50,
                85,
                100,
                item_of(ItemArchetype::FocusSash),
                vec![hit, protect_move()],
            ),
        ],
    );
    let state = make_state(&ctx);
    (ctx, state)
}

fn thread_parity(
    label: &str,
    ctx: &StaticContext,
    state: &PersistentState,
    max_nodes: usize,
    tolerance: f64,
) {
    let baseline = solve(ctx, state, 1, max_nodes, 0, tolerance);
    assert_strategies_and_shape(&baseline);
    for threads in [2usize, 4, 8] {
        let parallel = solve(ctx, state, threads, max_nodes, 0, tolerance);
        let tag = format!("{label} W={threads}");
        assert_overlaps(&baseline, &parallel, &tag, tolerance);
        assert_eq!(
            parallel.converged, baseline.converged,
            "{tag}: convergence changed"
        );
    }
}

#[test]
fn thread_counts_match_single_thread_intervals() {
    let (ctx, state) = ko_fixture();
    thread_parity("ko", &ctx, &state, 50_000, 1e-3);

    let (ctx, state) = stochastic_fixture();
    thread_parity("stochastic", &ctx, &state, 20_000, 1e-3);

    let (ctx, state) = protect_fixture();
    thread_parity("protect", &ctx, &state, 20_000, 5e-3);
}

#[test]
fn conditional_monotonicity_never_narrows_unsoundly() {
    let (ctx, state) = conditional_fixture();
    let baseline = solve(&ctx, &state, 1, 20_000, 0, 1e-2);
    assert_strategies_and_shape(&baseline);
    // The fixture must actually certify; otherwise parity is vacuous.
    assert!(baseline.converged, "conditional baseline did not converge");

    for round in 0..2 {
        for threads in [4usize, 8] {
            let parallel = solve(&ctx, &state, threads, 20_000, 0, 1e-2);
            let tag = format!("conditional round={round} W={threads}");
            assert_overlaps(&baseline, &parallel, &tag, 1e-2);
            assert_eq!(
                parallel.converged, baseline.converged,
                "{tag}: convergence changed"
            );
        }
    }
}

fn xorshift(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

#[test]
fn randomized_concurrent_stress_is_sound() {
    let cases = [
        ko_fixture(),
        stochastic_fixture(),
        protect_fixture(),
        conditional_fixture(),
        doubles_fixture(),
    ];
    let node_budgets = [32usize, 96, 256, 1_200];
    let time_budgets = [0u64, 15, 40];
    let tolerances = [1e-2f64, 5e-3];

    // A full-budget reference interval must contain the true value, so every
    // partial interval has to overlap it. Same-budget W=1 baselines are only
    // deterministic when the run has no wall-clock deadline.
    let mut references: HashMap<(usize, u64), BoundedSolveResult> = HashMap::new();
    let mut baselines: HashMap<(usize, usize, u64, u64), BoundedSolveResult> = HashMap::new();
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;

    for run in 0..100 {
        let pick = xorshift(&mut rng);
        let case_idx = (pick % cases.len() as u64) as usize;
        let max_nodes = node_budgets[(xorshift(&mut rng) % node_budgets.len() as u64) as usize];
        let max_ms = time_budgets[(xorshift(&mut rng) % time_budgets.len() as u64) as usize];
        let tolerance = tolerances[(xorshift(&mut rng) % tolerances.len() as u64) as usize];
        let threads = if run % 2 == 0 { 4usize } else { 8 };

        let (ctx, state) = &cases[case_idx];
        let key = (case_idx, max_nodes, max_ms, tolerance.to_bits());
        let parallel = solve(ctx, state, threads, max_nodes, max_ms, tolerance);
        let tag = format!(
            "stress run={run} case={case_idx} W={threads} nodes={max_nodes} ms={max_ms} tol={tolerance}"
        );
        let reference = references
            .entry((case_idx, tolerance.to_bits()))
            .or_insert_with(|| {
                // A sound certificate only needs a few hundred expansions;
                // doubles with 50k nodes is far too slow in debug builds.
                let solved = solve(ctx, state, 1, 2_000, 0, 5e-2);
                assert!(
                    solved.upper_bound - solved.lower_bound <= 0.6,
                    "case={case_idx}: reference too wide"
                );
                assert_strategies_and_shape(&solved);
                solved
            });
        assert_overlaps(reference, &parallel, &tag, tolerance);

        if max_ms == 0 {
            let baseline = baselines.entry(key).or_insert_with(|| {
                let solved = solve(ctx, state, 1, max_nodes, 0, tolerance);
                assert_strategies_and_shape(&solved);
                solved
            });
            assert_overlaps(baseline, &parallel, &tag, tolerance);
        }

        if parallel.converged {
            assert!(
                parallel.upper_bound - parallel.lower_bound <= tolerance + OVERLAP_EPS,
                "{tag}: converged wider than tolerance"
            );
            assert!(
                parallel.stop_reason.is_none(),
                "{tag}: converged but stopped"
            );
        }
    }
}
