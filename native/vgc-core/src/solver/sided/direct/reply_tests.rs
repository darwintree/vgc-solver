//! Compare each shared reply with its representative in the full reduced matrix.
use super::{
    model::{Action, Band, Board, Cmd, Game, PASS},
    replies::Tables,
};
use crate::{
    context::{move_flag, GameType, MoveSpec, MoveSpecialKind, MoveTargetType, TerrainId, TypeId},
    solver::protect::tests_support::{make_ctx, make_state, poke, protect, tackle},
};

fn strike() -> MoveSpec {
    MoveSpec {
        flags: move_flag::PROTECTABLE,
        ..tackle()
    }
}

fn guard() -> MoveSpec {
    MoveSpec {
        priority: 4,
        target: MoveTargetType::SelfTarget,
        ..protect()
    }
}

// Check both orientations of the table. Return a lookup by action so the
// witnesses below do not depend on which column represents a class.
fn checked<'a>(
    tables: &mut Tables,
    g: &'a Game,
    b: Board,
    ply: usize,
    group: u16,
) -> impl Fn(usize, Action, Action) -> u8 + 'a {
    let trace = |pair, view, credit: f64| {
        let mut visits = Vec::new();
        let score = g.evaluate(view, b, ply, pair, group, |child, p| {
            visits.push((child, p.to_bits()));
            p * credit
        });
        (score.to_bits(), visits)
    };
    let actions = &g.reduced[b.mask() as usize];
    let maps = [0, 1].map(|s| {
        let (rows, cols) = (&actions[s], &actions[s ^ 1]);
        let n = cols.len();
        assert!(!rows.is_empty() && n > 0);
        let table = tables.get(g, b, ply, s, group);
        assert_eq!(table.len(), rows.len() * n);
        for (i, &row) in rows.iter().enumerate() {
            for (j, &reply) in cols.iter().enumerate() {
                let jj = usize::from(table[i * n + j]);
                assert!(jj < n);
                if j == jj {
                    continue;
                }
                let pair = |col| if s == 0 { [row, col] } else { [col, row] };
                for view in 0..2 {
                    // Zero isolates terminal credit. Positive continuation
                    // also visits survivors after ambiguous KO branches.
                    for credit in [0., 0.5] {
                        assert_eq!(
                            trace(pair(reply), view, credit),
                            trace(pair(cols[jj]), view, credit),
                            "ply {ply}, group {group}, side {s}, view {view}, row {i}, \
                             replies {j} and {jj}, credit {credit}, {b:?}"
                        );
                    }
                }
            }
        }
        table
    });
    move |s, row, reply| {
        let index = |side: usize, a| actions[side].iter().position(|&x| x == a).unwrap();
        maps[s][index(s, row) * actions[s ^ 1].len() + index(s ^ 1, reply)]
    }
}

fn recoil_game() -> Game {
    let mut ghost = poke(vec![MoveSpec {
        move_type: TypeId::Grass,
        base_power: 120,
        recoil_num: 1,
        recoil_den: 3,
        ..strike()
    }]);
    ghost.base_types = [TypeId::Ghost, TypeId::Grass];
    ghost.stats.spe = 120;
    let mut partner = poke(vec![strike(), guard()]);
    partner.stats.spe = 90;
    let mut ctx = make_ctx(
        GameType::Doubles,
        vec![ghost, partner],
        vec![poke(vec![strike(), guard()]), poke(vec![strike(), guard()])],
    );
    ctx.type_chart[TypeId::Normal as usize * 18 + TypeId::Ghost as usize] = -99;
    Game::compile(&ctx, &make_state(&ctx), 4)
}

#[test]
fn protected_and_empty_targets_share_a_price_but_pending_hits_can_change_roll_groups() {
    let g = recoil_game();
    let mut tables = Tables::default();
    let row = [Cmd(2), Cmd(21)]; // Recoil attack and Protect.
    let [immune, blocked, empty] = [32, 33, 35].map(|c| [Cmd(c), PASS]);
    let mut b = g.root;
    b.hp[3] = Band::default();
    for group in [u16::MAX, 3, 0] {
        let price = checked(&mut tables, &g, b, 1, group);
        assert_eq!(price(0, row, blocked), price(0, row, empty));
        if group == 3 {
            // The pending Normal hit counts towards the partition budget
            // before its immunity is resolved. An empty ally aim is skipped.
            let count = |reply| {
                let mut visits = 0;
                g.evaluate(0, b, 1, [row, reply], group, |_, p| {
                    visits += 1;
                    p
                });
                visits
            };
            assert_ne!(count(immune), count(empty));
            assert_ne!(price(0, row, immune), price(0, row, empty));
        } else {
            assert_eq!(price(0, row, immune), price(0, row, empty));
        }
    }

    // With all slots live, compare a guarded foe and a guarded ally,
    // then switch the proving side and aim at either protected foe.
    b.hp = [Band::point(1); 4];
    let price = checked(&mut tables, &g, b, 1, 3);
    assert_eq!(
        price(0, row, [Cmd(33), Cmd(55)]),
        price(0, row, [Cmd(35), Cmd(55)])
    );
    let both = [Cmd(38), Cmd(55)];
    assert_eq!(price(1, both, row), price(1, both, [Cmd(3), Cmd(21)]));
}

#[test]
fn recoil_redirects_an_immune_hit_and_repeated_protect_can_fail() {
    let g = recoil_game();
    let mut tables = Tables::default();
    let defend = [Cmd(2), Cmd(21)];
    let attack = [Cmd(2), Cmd(18)];
    let [redirect, blocked, empty] = [32, 33, 35].map(|c| [Cmd(c), PASS]);
    let mut b = g.root;
    b.hp = [1, 1, 200, 0].map(Band::point);
    for group in [0, 3, u16::MAX] {
        let price = checked(&mut tables, &g, b, 1, group);
        assert_eq!(price(0, defend, blocked), price(0, defend, empty));
        assert_ne!(price(0, attack, redirect), price(0, attack, empty));
        // The Ghost faints on recoil. Its partner is now the sole target.
        let win = |row, reply| g.evaluate(1, b, 1, [row, reply], group, |_, _| 0.);
        assert!((win(attack, redirect) - 1.).abs() < 1e-12);
        assert_eq!(win(attack, empty), 0.);

        let mut repeat = b;
        repeat.guard[1] = 1;
        let price = checked(&mut tables, &g, repeat, 1, group);
        assert_ne!(price(0, defend, blocked), price(0, defend, empty));
        assert_ne!(price(0, defend, redirect), price(0, defend, empty));
        let score = g.evaluate(1, repeat, 1, [defend, blocked], group, |_, _| 0.);
        assert!((score - 2. / 3.).abs() < 1e-12);
    }

    // Reuse the fresh table with an HP band spanning the normal rolls.
    // Critical hits now earn terminal credit even with an inert reply.
    let d = g.damage(&g.turns[2], &b, defend[0]);
    b.hp[2] = Band {
        lo: d.normal[0],
        hi: d.normal[15] + 1,
    };
    let price = checked(&mut tables, &g, b, 2, u16::MAX);
    assert_eq!(price(0, defend, redirect), price(0, defend, empty));
    let score = g.evaluate(0, b, 2, [defend, empty], u16::MAX, |_, _| 0.);
    assert!((score - 1. / 24.).abs() < 1e-12);
}

#[test]
fn sucker_punch_races_change_as_tailwind_and_grassy_terrain_expire() {
    let sucker = MoveSpec {
        priority: 1,
        special_kind: MoveSpecialKind::SuckerPunch,
        flags: move_flag::SUCKER_PUNCH | move_flag::PROTECTABLE,
        ..strike()
    };
    let glide = MoveSpec {
        special_kind: MoveSpecialKind::GrassyGlide,
        move_type: TypeId::Grass,
        ..strike()
    };
    let mut fast = poke(vec![glide.clone(), guard()]);
    fast.stats.spe = 120;
    let ctx = make_ctx(
        GameType::Doubles,
        vec![poke(vec![strike(), sucker.clone()]), poke(vec![strike()])],
        vec![poke(vec![glide, guard(), sucker]), fast],
    );
    let mut state = make_state(&ctx);
    state.sides[1].tailwind_turns = 2;
    state.field.terrain = TerrainId::Grassy;
    state.field.terrain_turns = 3;
    let g = Game::compile(&ctx, &state, 5);
    let mut tables = Tables::default();
    let mut b = g.root;
    b.hp = [1, 0, 1, 1].map(Band::point);
    let [empty, left, right] = [5, 6, 7].map(|c| [Cmd(c), PASS]);
    let tied_glide = [Cmd(32), Cmd(55)];
    let fast_glide = [Cmd(38), Cmd(48)];
    for ply in 1..=4 {
        for group in [u16::MAX, 3, 0] {
            let price = checked(&mut tables, &g, b, ply, group);
            let win = |row, reply| g.evaluate(1, b, ply, [reply, row], group, |_, _| 0.);
            assert_eq!(price(1, tied_glide, right), price(1, tied_glide, empty));
            // First both Glides win. Then one ties. Once terrain ends,
            // Sucker Punch beats either Glide, even against the faster user.
            for (row, reply, expected) in [
                (tied_glide, left, [1., 0.5, 0., 0.][ply - 1]),
                (fast_glide, right, [1., 1., 0., 0.][ply - 1]),
            ] {
                assert!((win(row, reply) - expected).abs() < 1e-12);
                if expected < 1. {
                    assert_ne!(price(1, row, reply), price(1, row, empty));
                } else if group != 3 {
                    assert_eq!(price(1, row, reply), price(1, row, empty));
                }
            }
            if ply == 2 {
                // Two empty ally aims still race an opposing Sucker Punch
                // differently. Only the priority attack can win the tie.
                let row = [Cmd(40), Cmd(55)];
                let slow = [Cmd(1), PASS];
                assert!((win(row, empty) - 0.5).abs() < 1e-12);
                assert_eq!(win(row, slow), 1.);
                assert_ne!(price(1, row, slow), price(1, row, empty));
            }
        }
    }
}
