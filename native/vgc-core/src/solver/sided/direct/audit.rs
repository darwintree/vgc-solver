//! Independent finite-horizon audit. Native actions, actual PP and discrete
//! transitions at every decision. Neither side gets credit for surviving a
//! cutoff, so the second table cannot be inferred by subtracting from one.
use super::{
    duel::Duel,
    finish::Finish,
    guide::Guide,
    model::{Board, Cmd, Game, PASS},
    run, safe, Certificate,
};
use crate::{
    context::{
        fnv1a_id, move_flag, GameType, ItemArchetype, MoveCategory, MoveSecondarySpec, MoveSpec,
        MoveSpecialKind as Kind, MoveTargetType as Target, StaticContext, StatusId, TerrainId,
        TypeId,
    },
    engine::{legal_side_actions, step_battle},
    solver::{
        matrix::{solve_zero_sum_matrix, verify_security_bounds, MatrixScratch},
        protect::tests_support::{make_ctx, make_state, mv, poke, protect, tackle},
        sided::{certify_with_schedule, Schedule},
    },
    state::{BattlePhase, PersistentState as State, SlotAction, TurnScratch},
};
use rustc_hash::FxHashMap;
use std::time::{Duration, Instant};

const EPS: f64 = 1e-9;
const BUDGET: Duration = Duration::from_secs(10);

struct Tables {
    size: [usize; 2],
    // Each player is the maximizer in their own row-major table.
    cells: [Vec<f64>; 2],
}

impl Tables {
    fn ceilings(&self, lp: &mut MatrixScratch) -> [f64; 2] {
        std::array::from_fn(|s| {
            let (m, n) = (self.size[s], self.size[s ^ 1]);
            let a = &self.cells[s];
            let mut sol = solve_zero_sum_matrix(a, m, n, lp).unwrap();
            for w in [&mut sol.p1, &mut sol.p2] {
                assert!(w.iter().all(|p| p.is_finite() && *p >= 0.));
                let sum = w.iter().sum::<f64>();
                assert!((sum - 1.).abs() < EPS);
                for p in w {
                    *p /= sum;
                }
            }
            // Independently price every pure deviation against the dual
            // mixture. Never use the restricted solver's reported value.
            let (lo, hi) = verify_security_bounds(a, m, n, &sol.p1, &sol.p2);
            assert!((lo - hi).abs() < EPS, "native LP gap [{lo}, {hi}]");
            hi
        })
    }

    fn audit(&self, cert: &Certificate, side: usize, label: &str) {
        let n = self.size[side ^ 1];
        let mut seen = vec![false; self.size[side]];
        assert_eq!(cert.rows.len(), cert.scores.len(), "{label}");
        for (&row, scores) in cert.rows.iter().zip(&cert.scores) {
            assert!(row < seen.len() && !seen[row], "{label}, row {row}");
            seen[row] = true;
            assert_eq!(scores.len(), n, "{label}, row {row}");
            for (col, &v) in scores.iter().enumerate() {
                let cap = self.cells[side][row * n + col];
                assert!(
                    (0.0..=1.).contains(&v) && v <= cap + EPS && (cap > 0. || v == 0.),
                    "{label}, native (own {row}, reply {col}): certified {v}, ceiling {cap}"
                );
            }
        }
        if !cert.rows.is_empty() {
            let mut lp = MatrixScratch::new();
            let cap = self.ceilings(&mut lp)[side];
            let low = safe(&cert.scores.concat(), n, &mut lp);
            assert!(
                (0.0..=1.).contains(&low) && low <= cap + EPS,
                "{label}: {low} > {cap}"
            );
        }
    }
}

struct Native<'a> {
    ctx: &'a StaticContext,
    scratch: TurnScratch,
    lp: MatrixScratch,
    // Preserve the entire native key, including all remaining PP, by depth.
    memo: Vec<FxHashMap<State, [f64; 2]>>,
}

impl<'a> Native<'a> {
    fn new(ctx: &'a StaticContext, depth: usize) -> Self {
        Self {
            ctx,
            scratch: TurnScratch::new(),
            lp: MatrixScratch::new(),
            memo: vec![FxHashMap::default(); depth],
        }
    }

    fn matrix(&mut self, state: &State, left: usize) -> Tables {
        assert_eq!(state.phase, BattlePhase::Turn);
        let [rows, cols] = [0, 1].map(|s| legal_side_actions(self.ctx, state, s));
        let (m, n) = (rows.len(), cols.len());
        assert!(m > 0 && n > 0);
        let mut cells = [vec![0.; m * n], vec![0.; m * n]];
        for (i, a) in rows.iter().enumerate() {
            for (j, b) in cols.iter().enumerate() {
                let step = step_battle(self.ctx, state, a, b, &mut self.scratch);
                assert_eq!(step.remaining_mass, 0., "{left} turns, {a:?} vs {b:?}");
                let mut mass = 0.;
                for o in step.outcomes {
                    assert!(o.prob.is_finite() && o.prob > 0.);
                    mass += o.prob;
                    let v = match o.terminal {
                        Some(u) => [(1. + u) / 2., (1. - u) / 2.],
                        None if left == 1 => [0.; 2],
                        None => self.value(o.state, left - 1),
                    };
                    cells[0][i * n + j] += o.prob * v[0];
                    cells[1][j * m + i] += o.prob * v[1];
                }
                assert!((mass - 1.).abs() < 1e-11, "{a:?} vs {b:?}, mass {mass}");
            }
        }
        Tables {
            size: [m, n],
            cells,
        }
    }

    fn value(&mut self, mut state: State, left: usize) -> [f64; 2] {
        state.canonicalize_in_place(self.ctx);
        if let Some(&v) = self.memo[left].get(&state) {
            return v;
        }
        let v = self.matrix(&state, left).ceilings(&mut self.lp);
        self.memo[left].insert(state, v);
        v
    }

    // Check even the children that were never on a proposed support.
    fn audit_children(&mut self, root: &State, label: &str) {
        let depth = self.memo.len();
        let g = Game::compile(self.ctx, root, depth as u8);
        let pp = g.moves.map(|m| m.initial_pp);
        let finish = Finish::new(&g);
        for side in 0..2 {
            let mut duel = Duel::new(&g, side, &pp, 4, depth);
            let deadline = Instant::now() + BUDGET;
            let mut ended = false;
            for (left, states) in self.memo.iter().enumerate().skip(1) {
                let ply = depth - left;
                for (state, &caps) in states {
                    let b = Board::read(state);
                    let replies = &g.reduced[b.mask() as usize][side ^ 1];
                    for reply in legal_side_actions(self.ctx, state, side ^ 1) {
                        let mut pair = [PASS; 2];
                        for &action in &reply {
                            let (slot, index, aim) = match action {
                                SlotAction::Pass { .. } => continue,
                                SlotAction::Move {
                                    slot,
                                    move_index,
                                    target_side,
                                    target_slot,
                                    mega: false,
                                } if move_index >= 0 => {
                                    (slot, move_index, target_side.zip(target_slot))
                                }
                                _ => panic!("{label}, unexpected action {action:?}"),
                            };
                            let user = 2 * (side ^ 1) + slot as usize;
                            let mut target = aim.map_or(user, |(s, t)| usize::from(2 * s + t));
                            // Only vacant enemy aims redirect. An attempted
                            // empty ally attack must retain its identity.
                            if target / 2 == side && b.hp[target].hi == 0 {
                                target ^= 1;
                            }
                            pair[slot as usize] =
                                Cmd((16 * user + 4 * index as usize + target) as u8);
                        }
                        assert!(
                            replies.contains(&pair),
                            "{label}, ply {ply}, {b:?}, lost {reply:?}"
                        );
                    }
                    let f = finish.score(&g, b, ply, side);
                    let d = duel.score(b, ply, &mut self.lp, deadline, &mut ended);
                    assert!(!ended, "{label}, duel interrupted");
                    for (source, v) in [("finish", f), ("duel", d)] {
                        assert!(
                            (0.0..=1.).contains(&v) && v <= caps[side] + EPS,
                            "{label}, {source}, ply {ply}, side {side}, {b:?}: {v} vs {caps:?}"
                        );
                    }
                }
            }
        }
    }
}

fn audit(
    ctx: &StaticContext,
    state: &State,
    depth: u8,
    case: &str,
    settings: &[(u32, u32)],
) -> Tables {
    let mut native = Native::new(ctx, depth as usize);
    let tables = native.matrix(state, depth as usize);
    native.audit_children(state, case);
    for &(rollouts, seed) in settings {
        for side in [0, 1] {
            let label =
                format!("{case}, depth {depth}, side {side}, rollouts {rollouts}, seed {seed}");
            let cert = if depth == 2 {
                // Direct currently starts at depth three. Exercise the
                // public schedule at two, as well as its two-ply children.
                certify_with_schedule(
                    ctx,
                    state,
                    side,
                    depth,
                    BUDGET,
                    Schedule::Direct {
                        rollouts,
                        seed,
                        parallel: false,
                        approximate: false,
                    },
                )
                .unwrap()
            } else {
                let c = run(
                    ctx,
                    state,
                    side,
                    depth,
                    BUDGET,
                    Instant::now(),
                    rollouts,
                    seed,
                )
                .unwrap_or_else(|| panic!("{label}: not admitted"));
                assert!(c.stats.direct, "{label}");
                assert_eq!(c.stats.horizon, depth, "{label}");
                assert_eq!(c.stats.rollouts, rollouts as usize, "{label}");
                assert_eq!(c.stats.policy_samples > 0, rollouts > 0, "{label}");
                c
            };
            assert_eq!(cert.stats.stop, None, "{label}");
            tables.audit(&cert, side, &label);
        }
    }
    tables
}

// Synthetic mechanics use the shared fixture's 16 PP unless overridden.
// Keep the joint matrices small without filtering the resulting actions.
fn strike() -> MoveSpec {
    MoveSpec {
        flags: move_flag::PROTECTABLE,
        target: Target::AdjacentFoe,
        ..tackle()
    }
}

fn guard() -> MoveSpec {
    MoveSpec {
        target: Target::SelfTarget,
        priority: 4,
        ..protect()
    }
}

fn boost() -> MoveSpec {
    MoveSpec {
        target: Target::SelfTarget,
        has_self_boosts: true,
        self_boosts: [2, 0, 0, 0, 0, 0, 0],
        ..mv(b"swordsdance", MoveCategory::Status, Kind::Standard)
    }
}

fn sucker() -> MoveSpec {
    MoveSpec {
        id_hash: fnv1a_id(b"suckerpunch"),
        special_kind: Kind::SuckerPunch,
        priority: 1,
        move_type: TypeId::Dark,
        flags: move_flag::PROTECTABLE | move_flag::SUCKER_PUNCH,
        ..strike()
    }
}

fn trade() -> MoveSpec {
    MoveSpec {
        priority: 2,
        recoil_num: 1,
        recoil_den: 3,
        ..strike()
    }
}

#[test]
fn last_respects_checks_both_damage_tables_before_direct_play() {
    let mut user = poke(vec![MoveSpec {
        id_hash: fnv1a_id(b"lastrespects"),
        special_kind: Kind::LastRespects,
        move_type: TypeId::Ghost,
        target: Target::Normal,
        base_power: 50,
        pp: 12,
        max_pp: 12,
        ..strike()
    }]);
    let mut other = poke(vec![strike()]);
    other.base_types = [TypeId::Fighting, TypeId::None];

    // Synthetic neutral hits at level 50. With 44 Def the two base damages
    // are floor(Atk / 2) + 2 and Atk + 2. With 22 Def the ratios double.
    // Only the critical at 100% reaches exactly 65_536 in the first two
    // cases, first alone and then paired. In the last case 65_537 maps to
    // 1 under Dex truncation, so every nonimmune roll is still positive.
    for (atk, def, paired, alone, admit_bits) in [
        (43_689, 44, [21_846, 32_769], [43_691, u16::MAX], false),
        (43_689, 22, [43_691, u16::MAX], [u16::MAX; 2], false),
        (65_535, 44, [32_769, 49_153], [u16::MAX; 2], true),
    ] {
        user.stats.atk = atk;
        other.stats.def = def;
        let mut ctx = make_ctx(
            GameType::Doubles,
            vec![user.clone(), other.clone()],
            vec![other.clone(), other.clone()],
        );
        let state = make_state(&ctx);
        ctx.trunc_bits = false;
        assert!(super::admission::supported(&ctx, &state));
        let g = Game::compile_with_resources(&ctx, &state, 4);
        let mut b = g.root;
        for expected in [paired, alone] {
            let d = g.damage(&g.turns[0], &b, Cmd(2));
            assert_eq!([d.normal[15], d.crit[15]], expected);
            b.hp[1] = Default::default();
        }
        ctx.trunc_bits = true;
        assert_eq!(super::admission::supported(&ctx, &state), admit_bits);
    }
}

#[test]
fn empty_ally_avoids_recoil_after_a_trade_in_either_orientation() {
    // One partner KOs the other at priority +2 and faints on recoil.
    // The faster surviving foe can aim into its own empty slot every
    // turn. Hitting the bulky lead instead would cost its last HP.
    let mut bulky = poke(vec![MoveSpec {
        move_type: TypeId::Dark,
        accuracy: 20,
        ..strike()
    }]);
    bulky.stats.spe = 90;
    let mut ghost = poke(vec![MoveSpec {
        priority: 0,
        target: Target::Normal,
        ..trade()
    }]);
    ghost.base_types[0] = TypeId::Ghost;
    let mut ctx = make_ctx(
        GameType::Doubles,
        vec![bulky, poke(vec![trade()])],
        vec![
            ghost,
            poke(vec![MoveSpec {
                priority: 1,
                base_power: 250,
                ..strike()
            }]),
        ],
    );
    ctx.type_chart[TypeId::Normal as usize * 18 + TypeId::Ghost as usize] = -99;
    let mut state = make_state(&ctx);
    state.sides[0].pokemon[1].hp = 1;
    for p in &mut state.sides[1].pokemon {
        p.hp = 1;
    }
    audit(&ctx, &state, 2, "trade", &[(0, 0)]);
    for depth in [3, 4] {
        let settings = [(0, 0), (16, 7), (31, u32::MAX)];
        let before = audit(&ctx, &state, depth, "trade", &settings);
        let mut mirrored = ctx.clone();
        mirrored.sides.swap(0, 1);
        let mut swapped = state.clone();
        swapped.sides.swap(0, 1);
        let after = audit(&mirrored, &swapped, depth, "mirrored trade", &settings);
        for side in 0..2 {
            assert_eq!(before.size[side], after.size[side ^ 1]);
            for (a, b) in before.cells[side].iter().zip(&after.cells[side ^ 1]) {
                assert!((a - b).abs() < EPS, "mirrored native cells {a} vs {b}");
            }
        }
        // Locate the counter by its target, regardless of native ordering.
        // The same row wins outright when the opponent pays recoil.
        let replies = legal_side_actions(&ctx, &state, 1);
        let empty = replies
            .iter()
            .position(|pair| {
                matches!(
                    pair[0],
                    SlotAction::Move {
                        target_side: Some(1),
                        target_slot: Some(1),
                        ..
                    }
                )
            })
            .unwrap();
        let c = run(&ctx, &state, 0, depth, BUDGET, Instant::now(), 8, 37).unwrap();
        before.audit(&c, 0, "trade counter");
        assert!(c.scores.iter().any(|row| {
            row[empty] > 0. && row[empty] < 1. && row.iter().any(|&v| v > row[empty] + EPS)
        }));
    }
}

#[test]
fn favorable_material_and_an_expired_budget_cannot_earn_terminal_credit() {
    // Even a critical hit does one damage after double resistance.
    // The HP imbalance makes the sampled leaf reward nonzero.
    let team = || {
        let mut p = poke(vec![MoveSpec {
            base_power: 1,
            ..strike()
        }]);
        p.base_types = [TypeId::Rock, TypeId::Steel];
        vec![p; 2]
    };
    let mut ctx = make_ctx(GameType::Doubles, team(), team());
    for ty in [TypeId::Rock, TypeId::Steel] {
        ctx.type_chart[TypeId::Normal as usize * 18 + ty as usize] = -1;
    }
    let mut state = make_state(&ctx);
    for (i, p) in state
        .sides
        .iter_mut()
        .flat_map(|s| &mut s.pokemon)
        .enumerate()
    {
        p.hp = if i < 2 { 200 } else { 20 };
        ctx.sides[i / 2].team[i % 2].stats.spe += i as u16;
    }
    let g = Game::compile(&ctx, &state, 3);
    let deadline = Instant::now() + BUDGET;
    let mut guide = Guide::train(&g, 1, 32, deadline);
    assert!(guide.surface(&g, 0, deadline).iter().any(|&v| v > 0.5));
    let tables = audit(&ctx, &state, 3, "material", &[(0, 0), (32, 1), (32, 731)]);
    assert!(tables.cells.iter().flatten().all(|&v| v == 0.));
    for side in 0..2 {
        let c = run(&ctx, &state, side, 3, Duration::ZERO, Instant::now(), 16, 1).unwrap();
        assert_eq!(c.stats.stop, Some("time"));
        assert!(c.scores.iter().flatten().all(|&v| v == 0.));
    }
}

#[test]
fn repeated_guards_and_conditional_priority_survive_move_permutations() {
    for (pp, streak, speed, tailwind) in [(1, 0, 120, 2), (2, 1, 100, 0), (16, 2, 90, 1)] {
        let mut original = None;
        for reversed in [false, true] {
            let mut a = vec![strike(), sucker()];
            let mut b = vec![
                MoveSpec {
                    priority: 1,
                    ..strike()
                },
                guard(),
                boost(),
            ];
            if reversed {
                a.reverse();
                b.reverse();
            }
            let mut ctx = make_ctx(
                GameType::Doubles,
                vec![poke(a), poke(vec![trade()])],
                vec![poke(b), poke(vec![strike()])],
            );
            ctx.sides[0].team[0].stats.spe = speed;
            ctx.sides[1].team[1].stats.spe = 80;
            let mut state = make_state(&ctx);
            for p in state.sides.iter_mut().flat_map(|s| &mut s.pokemon) {
                p.hp = 1;
            }
            state.sides[1].tailwind_turns = tailwind;
            state.sides[1].pokemon[0].pp[1] = pp;
            state.sides[1].pokemon[0].protect_streak = streak;
            let label = format!("guard PP {pp}, streak {streak}, reversed {reversed}");
            let t = audit(&ctx, &state, 3, &label, &[(0, 0), (24, 19)]);
            let value = t.ceilings(&mut MatrixScratch::new());
            let first = *original.get_or_insert(value);
            for s in 0..2 {
                assert!((first[s] - value[s]).abs() < EPS, "{label}, side {s}");
            }
        }
    }
}

fn fake_out() -> MoveSpec {
    MoveSpec {
        id_hash: fnv1a_id(b"fakeout"),
        special_kind: Kind::FakeOut,
        target: Target::Normal,
        priority: 3,
        base_power: 40,
        secondaries: vec![MoveSecondarySpec {
            chance: 100,
            status: StatusId::None,
            volatile_status: 1,
            has_boosts: false,
            boosts: [0; 7],
            has_self_boosts: false,
            self_boosts: [0; 7],
        }],
        ..strike()
    }
}

// Independent draws for each member. Only one member starts near a
// damage threshold to keep exhaustive enumeration affordable.
fn generated(seed: u64) -> (StaticContext, State) {
    let mut rng = crate::state::SplitMix64(seed);
    let mut draw = |n: usize| (rng.unit() * n as f64) as usize;
    let bulky = draw(4);
    let inaccurate = draw(4);
    let ally = draw(4);
    let mut team = |side: usize| {
        (0..2)
            .map(|slot| {
                let i = 2 * side + slot;
                let mut m = strike();
                m.base_power = [40, 50, 60][draw(3)];
                m.priority = draw(2) as i8;
                if i == inaccurate {
                    m.accuracy = [70, 90][draw(2)];
                }
                if i == ally {
                    m.target = Target::Normal;
                }
                match draw(5) {
                    0 => (m.recoil_num, m.recoil_den) = (1, 3),
                    1 => (m.drain_num, m.drain_den) = (1, 2),
                    2 => {
                        m.special_kind = Kind::LastRespects;
                        m.move_type = TypeId::Ghost;
                        m.id_hash = fnv1a_id(b"lastrespects");
                    }
                    3 => {
                        m.special_kind = Kind::GrassyGlide;
                        m.move_type = TypeId::Grass;
                        m.id_hash = fnv1a_id(b"grassyglide");
                    }
                    _ => {}
                }
                let mut moves = vec![m];
                if slot == 0 {
                    moves.push(match draw(4) {
                        0 => guard(),
                        1 => boost(),
                        2 => sucker(),
                        _ => fake_out(),
                    });
                    if draw(2) == 1 {
                        moves.reverse();
                    }
                }
                let mut p = poke(moves);
                p.stats.spe = [80, 90, 100, 110, 120][draw(5)];
                p.base_types[0] = TypeId::Water;
                if draw(5) == 0 {
                    p.item_spec.archetype = ItemArchetype::LifeOrb;
                    p.item_spec.id_hash = fnv1a_id(b"lifeorb");
                }
                p
            })
            .collect::<Vec<_>>()
    };
    let ctx = make_ctx(GameType::Doubles, team(0), team(1));
    let mut s = make_state(&ctx);
    s.field.terrain_turns = draw(4) as u8;
    if s.field.terrain_turns != 0 {
        s.field.terrain = TerrainId::Grassy;
    }
    for (side, team) in s.sides.iter_mut().enumerate() {
        team.tailwind_turns = draw(3) as u8;
        for (slot, p) in team.pokemon.iter_mut().enumerate() {
            let mon = &ctx.sides[side].team[slot];
            p.item_active = mon.item_spec.id_hash != 0;
            p.hp = if 2 * side + slot == bulky {
                26 + draw(18) as u16
            } else {
                1 + draw(8) as u16
            };
            p.boosts[0] = draw(3) as i8 - 1;
            if let Some(k) = mon
                .moves
                .iter()
                .position(|m| m.special_kind == Kind::Protect)
            {
                p.pp[k] = [1, 2, 16][draw(3)];
                p.protect_streak = draw(3) as u8;
            }
        }
    }
    (ctx, s)
}

#[test]
#[ignore = "full native trees for 24 independent doubles positions, including 4 turns"]
fn seeded_native_matrices_bound_every_certificate() {
    for seed in 0..24 {
        let (ctx, state) = generated(seed);
        let depth = 3 + (seed % 2) as u8;
        eprintln!("auditing generated seed {seed}, depth {depth}");
        audit(
            &ctx,
            &state,
            depth,
            &format!("generated {seed}"),
            &[(0, 0), (32, 7), (32, 97)],
        );
    }
}

#[test]
fn direct_admission_checks_history_against_what_the_context_observes() {
    use crate::context::feature_bit;
    let (mut ctx, mut state) = generated(1);
    state.field.last_move_id_hash = 1;
    let p = &mut state.sides[0].pokemon[0];
    p.last_move_idx = 0;
    p.last_move_id_hash = 2;
    p.last_move_failed = true;
    p.times_attacked = 1;
    p.used_moves_mask = 1;
    let history = [
        feature_bit::FIELD_LAST_MOVE,
        feature_bit::SIDE0_LAST_MOVE_IDX,
        feature_bit::LAST_MOVE_ID,
        feature_bit::LAST_MOVE_FAILED,
        feature_bit::TIMES_ATTACKED,
    ];
    assert!(super::admission::supported(&ctx, &state));
    for bit in history {
        ctx.feature_mask |= bit;
        assert!(!super::admission::supported(&ctx, &state));
        ctx.feature_mask &= !bit;
    }
    // Keep rejecting real effects even if a context cannot create them.
    state.sides[0].pokemon[0].must_recharge = true;
    assert!(!super::admission::supported(&ctx, &state));
}
