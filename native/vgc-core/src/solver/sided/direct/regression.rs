use super::{
    admission,
    model::{Action, Board, Cmd, Game, PASS},
};
use crate::{
    context::{
        fnv1a_id, move_flag, GameType, MoveSecondarySpec, MoveSpec, MoveSpecialKind as Kind,
        MoveTargetType, StaticContext, StatusId, TerrainId, TypeId,
    },
    engine::{legal_side_actions, step_battle},
    solver::protect::tests_support::{make_ctx, make_state, poke, protect, tackle},
    state::{PersistentState, SideAction, TurnScratch},
};

fn strike() -> MoveSpec {
    MoveSpec {
        flags: move_flag::PROTECTABLE,
        ..tackle()
    }
}

fn guard() -> MoveSpec {
    MoveSpec {
        target: MoveTargetType::SelfTarget,
        priority: 4,
        ..protect()
    }
}

fn compile(ctx: &StaticContext, state: &PersistentState, depth: u8) -> Game {
    assert!(super::super::admission::can_factor(ctx, state, depth));
    assert!(admission::supported(ctx, state));
    Game::compile(ctx, state, depth)
}

fn cmd(user: u8, index: u8, target: u8) -> Cmd {
    Cmd(16 * user + 4 * index + target)
}

fn native_pair(
    ctx: &StaticContext,
    state: &PersistentState,
    game: &Game,
    pair: [Action; 2],
) -> [SideAction; 2] {
    std::array::from_fn(|side| {
        let idx = game.legal[side]
            .iter()
            .position(|a| *a == pair[side])
            .unwrap();
        legal_side_actions(ctx, state, side)[idx].clone()
    })
}

#[test]
fn a_random_status_hit_requires_the_full_turn_model() {
    let claw = MoveSpec {
        id_hash: crate::context::id_hash::DIRE_CLAW,
        base_power: 80,
        move_type: TypeId::Poison,
        ..strike()
    };
    let ctx = make_ctx(
        GameType::Doubles,
        vec![poke(vec![claw]), poke(vec![strike()])],
        vec![poke(vec![strike()]), poke(vec![strike()])],
    );
    let state = make_state(&ctx);
    super::super::validate_root(&ctx, &state, 3).unwrap();
    assert!(!admission::supported(&ctx, &state));
    assert!(!super::super::independent::supported(&ctx, &state));
    let analyzer = crate::solver::signatures::MonotoneAnalyzer::new(&ctx);
    assert!(!analyzer.is_poke_hp_monotone(&ctx, &state, 1, 0, 1));
}

#[test]
fn waiting_out_tailwind_requires_enough_protect_pp() {
    // All four are at one HP. The partners trade via recoil while the
    // faster lead guards. The other lead outspeeds it for one more turn.
    let mut lead = poke(vec![strike(), guard()]);
    lead.stats.spe = 120;
    let trade = MoveSpec {
        recoil_num: 1,
        recoil_den: 3,
        priority: 1,
        ..strike()
    };
    let ctx = make_ctx(
        GameType::Doubles,
        vec![lead, poke(vec![trade])],
        vec![poke(vec![strike()]), poke(vec![strike()])],
    );
    let first = [[cmd(0, 1, 0), cmd(1, 0, 3)], [cmd(2, 0, 0), cmd(3, 0, 1)]];
    let reply = [cmd(2, 0, 0), PASS];
    let last = [[cmd(0, 0, 2), PASS], reply];
    let mut scratch = TurnScratch::new();
    for pp in [1, 2] {
        let mut s = make_state(&ctx);
        for p in s.sides.iter_mut().flat_map(|t| &mut t.pokemon) {
            p.hp = 1;
        }
        s.sides[0].pokemon[0].pp[1] = pp;
        s.sides[1].tailwind_turns = 2;
        let game = compile(&ctx, &s, 3);
        let [a, b] = native_pair(&ctx, &s, &game, first);
        let step = step_battle(&ctx, &s, &a, &b, &mut scratch);
        assert_eq!(step.remaining_mass, 0.);
        assert_eq!(step.outcomes.len(), 1);
        let duel = &step.outcomes[0].state;
        assert_eq!(duel.sides[0].pokemon[0].pp[1], pp - 1);
        assert_eq!(duel.sides[0].pokemon[0].protect_streak, 1);
        assert_eq!(duel.sides[1].tailwind_turns, 1);

        // Against the first opponent command (attack the remaining foe),
        // even assigning a win to every survivor bounds every native row.
        let attack = &legal_side_actions(&ctx, duel, 1)[0];
        let mut ceiling = 0_f64;
        for row in legal_side_actions(&ctx, duel, 0) {
            let turn = step_battle(&ctx, duel, &row, attack, &mut scratch);
            assert_eq!(turn.remaining_mass, 0.);
            let value = turn
                .outcomes
                .iter()
                .map(|o| o.prob * o.terminal.map_or(1., |u| (1. + u) / 2.))
                .sum::<f64>();
            ceiling = ceiling.max(value);
        }
        let board = Board::read(duel);
        assert_eq!(board.mask(), 0b0101);
        let value = |row: Action| {
            game.evaluate(0, board, 1, [row, reply], 0, |b, p| {
                p * game.evaluate(0, b, 2, last, 0, |_, _| 0.)
            })
        };
        let proven = game.reduced[board.mask() as usize][0]
            .iter()
            .copied()
            .map(value)
            .fold(0_f64, f64::max);
        assert!((ceiling - if pp == 1 { 0. } else { 1. / 3. }).abs() < 1e-12);
        assert!(proven <= ceiling && ceiling - proven < 1e-12);
    }
}

#[test]
fn the_last_of_four_tied_guards_fails_and_still_spends_pp() {
    let team = || vec![poke(vec![strike(), guard()]); 2];
    let ctx = make_ctx(GameType::Doubles, team(), team());
    let mut s = make_state(&ctx);
    for p in s.sides.iter_mut().flat_map(|t| &mut t.pokemon) {
        p.pp[1] = 1;
    }
    let game = compile(&ctx, &s, 2);
    let pair = [[cmd(0, 1, 0), cmd(1, 1, 1)], [cmd(2, 1, 2), cmd(3, 1, 3)]];
    let [a, b] = native_pair(&ctx, &s, &game, pair);
    let step = step_battle(&ctx, &s, &a, &b, &mut TurnScratch::new());
    assert_eq!(step.remaining_mass, 0.);
    let mut mass = [0.; 4];
    game.evaluate(1, game.root, 0, pair, 0, |board, p| {
        let last = board.guard.iter().position(|&streak| streak == 0).unwrap();
        assert_eq!(board.guard.iter().sum::<u8>(), 3);
        mass[last] += p;
        0.
    });
    for o in step.outcomes {
        let board = Board::read(&o.state);
        let last = board.guard.iter().position(|&streak| streak == 0).unwrap();
        assert!(o
            .state
            .sides
            .iter()
            .flat_map(|t| &t.pokemon)
            .all(|p| p.pp[1] == 0));
        mass[last] -= o.prob;
        // Only the actor with a reset streak tries to guard again. Everyone
        // else aims at it. The extra guard is allowed only as an adversary.
        let retry = std::array::from_fn(|side| {
            std::array::from_fn(|slot| {
                let i = 2 * side + slot;
                cmd(i as u8, u8::from(i == last), last as u8)
            })
        });
        let score = |side| game.evaluate(side, board, 1, retry, 0, |_, p| p);
        assert_eq!(score(last / 2), 0.);
        assert!((score(1 - last / 2) - 1.).abs() < 1e-12);
    }
    assert!(mass.iter().all(|x| x.abs() < 1e-12));
}

#[test]
fn friendly_fake_out_leaves_the_attack_pending_until_its_speed_tie() {
    let glide = MoveSpec {
        id_hash: fnv1a_id(b"grassyglide"),
        special_kind: Kind::GrassyGlide,
        move_type: TypeId::Grass,
        base_power: 55,
        ..strike()
    };
    let fake = MoveSpec {
        id_hash: fnv1a_id(b"fakeout"),
        special_kind: Kind::FakeOut,
        base_power: 40,
        priority: 3,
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
    };
    let sucker = MoveSpec {
        id_hash: fnv1a_id(b"suckerpunch"),
        special_kind: Kind::SuckerPunch,
        move_type: TypeId::Dark,
        base_power: 70,
        priority: 1,
        flags: move_flag::PROTECTABLE | move_flag::SUCKER_PUNCH,
        ..strike()
    };
    let ctx = make_ctx(
        GameType::Doubles,
        vec![poke(vec![glide]), poke(vec![strike(), fake])],
        vec![poke(vec![strike(), sucker]), poke(vec![strike(), guard()])],
    );
    let mut s = make_state(&ctx);
    s.field.terrain = TerrainId::Grassy;
    s.field.terrain_turns = 1;
    s.sides[0].pokemon[0].hp = 150;
    s.sides[0].pokemon[0].boosts[1] = 6;
    s.sides[0].pokemon[1].boosts[0] = -6;
    let game = compile(&ctx, &s, 2);
    let pair = [[cmd(0, 0, 2), cmd(1, 1, 0)], [cmd(2, 1, 0), cmd(3, 1, 3)]];
    let [a, b] = native_pair(&ctx, &s, &game, pair);
    let step = step_battle(&ctx, &s, &a, &b, &mut TurnScratch::new());
    assert_eq!(step.remaining_mass, 0.);
    // Glide and Sucker Punch tie only on the grassy turn. If Glide's
    // flinch resolves first, Sucker Punch has no pending attack to hit.
    // A critical hit bypasses both the attack drop and the defense boost.
    let mut native = [0.; 201];
    let mut direct = [0.; 201];
    for o in &step.outcomes {
        assert!(o.terminal.is_none());
        let p = &o.state.sides[0].pokemon;
        assert_eq!(p[0].pp[0], s.sides[0].pokemon[0].pp[0]);
        assert_eq!(o.state.field.terrain, TerrainId::None);
        native[p[0].hp as usize] += o.prob;
    }
    game.evaluate(0, game.root, 0, pair, 0, |b, p| {
        assert_eq!(b.hp[0].lo, b.hp[0].hi);
        direct[b.hp[0].lo as usize] += p;
        0.
    });
    assert!((native.iter().sum::<f64>() - 1.).abs() < 1e-12);
    assert!(native[..120].iter().sum::<f64>() > 0.);
    for (p, q) in native.into_iter().zip(direct) {
        assert!((p - q).abs() < 1e-12, "{p} vs {q}");
    }
    let child = &step.outcomes[0].state;
    assert!(child.sides[0].pokemon[1].pp[1] > 0);
    let next = legal_side_actions(&ctx, child, 0);
    let reduced = &game.reduced[15][0];
    assert_eq!(reduced.len(), next.len());
    let root = legal_side_actions(&ctx, &s, 0);
    for row in next {
        let idx = root.iter().position(|a| *a == row).unwrap();
        assert!(reduced.contains(&game.legal[0][idx]));
    }
    assert_eq!(game.turns[0].rank[0], game.turns[0].rank[9]);
    assert!(game.turns[1].rank[0] < game.turns[1].rank[9]);
}
