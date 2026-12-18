//! Differential checks on synthetic duels using point keys and compressed HP classes.
use super::{
    duel,
    model::{Band, Board, Cmd, Game},
};
use crate::{
    context::{
        fnv1a_id, move_flag, GameType, ItemArchetype, MoveCategory, MoveSpec,
        MoveSpecialKind as Kind, MoveTargetType as Target, StaticPokemonData, TerrainId,
    },
    solver::{
        matrix::MatrixScratch,
        protect::tests_support::{make_ctx, make_state, mv, poke, protect},
    },
    state::PersistentState,
};
use std::time::{Duration, Instant};

const WIN: u64 = 1 << 31;

fn hit(power: u8, accuracy: u8) -> MoveSpec {
    MoveSpec {
        base_power: power.into(),
        accuracy,
        target: Target::AdjacentFoe,
        flags: move_flag::PROTECTABLE,
        ..mv(
            &[b'g', power, accuracy],
            MoveCategory::Physical,
            Kind::Standard,
        )
    }
}

fn guard() -> MoveSpec {
    MoveSpec {
        priority: 4,
        target: Target::SelfTarget,
        ..protect()
    }
}

fn conditional(accuracy: u8) -> MoveSpec {
    MoveSpec {
        special_kind: Kind::SuckerPunch,
        priority: 1,
        flags: move_flag::PROTECTABLE | move_flag::SUCKER_PUNCH,
        ..hit(41, accuracy)
    }
}

fn boost() -> MoveSpec {
    MoveSpec {
        has_self_boosts: true,
        self_boosts: [2, 0, 0, 0, 0, 0, 0],
        target: Target::SelfTarget,
        ..mv(b"raiseattack", MoveCategory::Status, Kind::Standard)
    }
}

fn member(max: u16, speed: u16, moves: Vec<MoveSpec>) -> StaticPokemonData {
    let mut p = poke(moves);
    p.max_hp = max;
    p.stats.spe = speed;
    p
}

fn game(
    [a, b, c, d]: [StaticPokemonData; 4],
    depth: u8,
    setup: impl FnOnce(&mut PersistentState),
) -> Game {
    let ctx = make_ctx(GameType::Doubles, vec![a, b], vec![c, d]);
    let mut state = make_state(&ctx);
    setup(&mut state);
    assert_eq!(super::horizon(&ctx, &state, depth), Some(depth));
    Game::compile(&ctx, &state, depth)
}

fn point(i: usize, a: u16, j: usize, b: u16) -> Board {
    let mut x = Board::default();
    x.hp[i] = Band::point(a);
    x.hp[j] = Band::point(b);
    x
}

struct Compare {
    reference: duel::Duel,
    fast: duel::Duel,
    lp: [MatrixScratch; 2],
    side: usize,
    group: u16,
}

impl Compare {
    fn new(g: &Game, side: usize, group: u16) -> Self {
        let pp = g.moves.map(|m| m.initial_pp);
        let depth = g.turns.len();
        Self {
            reference: duel::Duel::new(g, side, &pp, group, depth).with_point_keys(),
            fast: duel::Duel::new(g, side, &pp, group, depth),
            lp: Default::default(),
            side,
            group,
        }
    }

    fn ticks(&mut self, x: Board, ply: usize) -> [u64; 2] {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut ended = false;
        let a = self
            .reference
            .score(x, ply, &mut self.lp[0], deadline, &mut ended);
        assert!(!ended, "point-key solver timed out at ply {ply}, {x:?}");
        let b = self
            .fast
            .score(x, ply, &mut self.lp[1], deadline, &mut ended);
        assert!(!ended, "duel timed out at ply {ply}, {x:?}");
        [a, b].map(|v| {
            assert!((0.0..=1.0).contains(&v), "ply {ply}, {x:?}, score {v}");
            let scaled = v * WIN as f64;
            assert_eq!(scaled.fract(), 0.);
            scaled as u64
        })
    }

    fn same(&mut self, x: Board, ply: usize) -> u64 {
        let [a, b] = self.ticks(x, ply);
        assert_eq!(
            a, b,
            "side {}, group {}, ply {ply}, {x:?}",
            self.side, self.group
        );
        b
    }
}

// Mass out of 100 * 24 * 16. Read the raw rolls independently of Shot.
fn lethal(g: &Game, x: &Board, ply: usize, i: u8, j: u8) -> u64 {
    let cmd = Cmd(16 * i + j);
    let rolls = g.damage(&g.turns[ply], x, cmd);
    let count = |r: &[u16]| r.iter().filter(|&&d| d >= x.hp[j as usize].hi).count() as u64;
    u64::from(g.moves[cmd.index()].accuracy) * (23 * count(&rolls.normal) + count(&rolls.crit))
}

#[test]
fn tied_hits_keep_both_order_floors_and_all_surviving_pairs() {
    let team = [
        member(37, 101, vec![hit(21, 83)]),
        member(512, 101, vec![hit(29, 79)]),
        member(43, 101, vec![hit(24, 91)]),
        member(513, 101, vec![hit(33, 71)]),
    ];
    let g = game(team, 3, |_| {});
    let unit = 100 * 24 * 16_u64;
    for side in 0..2 {
        for group in [0, 4, u16::MAX] {
            let mut cmp = Compare::new(&g, side, group);
            // Distinct points below both minimum rolls share one grid cell.
            let v = cmp.same(point(0, 1, 2, 1), 2);
            let hits = cmp.fast.hits;
            assert_eq!(cmp.same(point(0, 2, 2, 2), 2), v);
            assert_eq!(cmp.fast.hits, hits + 1);
            let mut distinct_floors = false;
            for a in 1..=g.max[0] {
                for b in 1..=g.max[2] {
                    let x = point(0, a, 2, b);
                    let ko = [lethal(&g, &x, 2, 0, 2), lethal(&g, &x, 2, 2, 0)];
                    let first = ko[side] * WIN / unit;
                    let second = (unit - ko[side ^ 1]) * ko[side] * WIN / (unit * unit);
                    let earned = (first + second) / 2;
                    let pooled = (2 * unit - ko[side ^ 1]) * ko[side] * WIN / (2 * unit * unit);
                    distinct_floors |= earned != pooled;
                    assert_eq!(cmp.same(x, 2), earned, "side {side}, {x:?}");
                    if (3 * a + 5 * b) % 31 == 0 {
                        cmp.same(x, 1);
                    }
                }
            }
            assert!(
                distinct_floors,
                "need an observable per-order rounding case"
            );

            // 512 is still eligible for compression. 513 forces raw indexing
            // and the pair with both large maxima needs the sparse fallback.
            for (i, j) in [(1, 2), (0, 3), (1, 3)] {
                for (a, b) in [(1, 3), (37, 41), (g.max[i], g.max[j]), (37, 41)] {
                    cmp.same(point(i, a, j, b), 1);
                }
            }
        }
    }
}

#[test]
fn a_missed_tied_attack_still_disables_a_later_conditional_hit() {
    let priority = MoveSpec {
        priority: 1,
        ..hit(37, 61)
    };
    let team = [
        member(53, 97, vec![hit(23, 91)]),
        member(59, 113, vec![conditional(83), hit(31, 47)]),
        member(67, 113, vec![priority]),
        member(71, 99, vec![hit(29, 89)]),
    ];
    let g = game(team, 3, |_| {});
    let x = point(1, 9, 2, 11);
    // Conditional priority only scores in the order in which it goes
    // first. The slower ordinary hit can score after the opponent misses.
    let ours = (83 * WIN / 100 / 2).max(39 * 47 * WIN / 10000);
    let theirs = ((61 * WIN / 100 + 17 * 61 * WIN / 10000) / 2).min(61 * WIN / 100);
    for (side, expected) in [ours, theirs].into_iter().enumerate() {
        assert_eq!(Compare::new(&g, side, 4).same(x, 2), expected);
    }
}

#[test]
fn colliding_raw_cells_reprice_open_attacks_across_guard_histories() {
    let team = [
        member(513, 127, vec![hit(110, 79), guard()]),
        member(71, 99, vec![hit(27, 89)]),
        member(137, 101, vec![hit(39, 53)]),
        member(79, 97, vec![hit(33, 93)]),
    ];
    let g = game(team, 3, |_| {});
    let mut cmp = Compare::new(&g, 0, 4);
    // Raw cells 2470 and 48838 have the same shared slot (1798).
    // At streak 1 their full pages also collide in sparse slot 57723.
    // After our miss, only the second HP pair survives a connecting reply.
    let mut low = point(0, 19, 2, 5);
    let mut high = point(0, 357, 2, 67);
    for streak in [1, 3, 6, 1] {
        low.guard[0] = streak;
        high.guard[0] = streak;
        let a = cmp.same(low, 1);
        let b = cmp.same(high, 1);
        assert!(a < b);
        assert_eq!(cmp.same(low, 1), a);
        assert_eq!(cmp.same(high, 1), b);
    }
}

#[test]
fn hp_effects_and_guards_survive_reordered_queries_on_the_same_book() {
    let drain = MoveSpec {
        drain_num: 1,
        drain_den: 2,
        ..hit(23, 89)
    };
    let mut left = member(49, 109, vec![drain, guard()]);
    left.item_spec.archetype = ItemArchetype::LifeOrb;
    left.item_spec.id_hash = fnv1a_id(b"lifeorb");
    let recoil = MoveSpec {
        target: Target::Normal, // The empty ally avoids paying recoil.
        recoil_num: 2,
        recoil_den: 5,
        ..hit(26, 91)
    };
    let team = [
        left,
        member(53, 113, vec![hit(18, 99), boost()]),
        member(47, 109, vec![recoil, guard()]),
        member(59, 117, vec![hit(25, 100), guard()]),
    ];
    let g = game(team, 4, |s| {
        s.sides[0].pokemon[0].item_active = true;
        s.sides[0].pokemon[1].boosts[0] = -2;
        s.sides[1].pokemon[0].pp[1] = 2;
        s.field.terrain = TerrainId::Grassy;
        s.field.terrain_turns = 2;
    });
    assert_ne!(g.orb[0], 0);
    assert!(g.turns[1].heal[0] > 0 && g.turns[2].heal[0] == 0);
    let mut probes = Vec::new();
    for (i, j) in [(0, 2), (1, 3), (0, 3), (1, 2)] {
        for (a, b) in [
            (4, 9),
            (5, 10),
            (21, 26),
            (22, 27),
            (36, 39),
            (g.max[i], g.max[j]),
        ] {
            for (s, t) in [(0, 0), (1, 0), (0, 1), (2, 6), (6, 2), (1, 1)] {
                let mut x = point(i, a, j, b);
                if i == 0 {
                    x.guard[i] = s;
                } else {
                    x.attack[i] = match s {
                        0 => -2,
                        1 => 0,
                        2 => 2,
                        _ => 6,
                    };
                }
                x.guard[j] = t;
                for ply in [2, 1, 3] {
                    probes.push((x, ply));
                }
            }
        }
    }
    for side in 0..2 {
        for group in [0, 4, u16::MAX] {
            let mut cmp = Compare::new(&g, side, group);
            for &(x, ply) in probes.iter().chain(probes.iter().rev()) {
                let expected = cmp.same(x, ply);
                let mut band = x;
                for (k, h) in band.hp.iter_mut().enumerate().filter(|(_, h)| h.hi > 0) {
                    if k / 2 == side {
                        h.hi = (h.hi + 2).min(g.max[k]);
                    } else {
                        h.lo = h.lo.saturating_sub(2).max(1);
                    }
                }
                assert_eq!(cmp.same(band, ply), expected);
            }
        }
    }
}

#[test]
fn conditional_priority_prices_the_whole_matrix_after_a_best_reply_cycle() {
    // All attacks KO on hit. The first two rows are conditional priority
    // and a slower ordinary hit. The columns are fast hit, boost and either
    // a slower hit or Protect. The third row goes first against all attacks.
    for (extra, protect) in [
        (None, false),
        (Some(13), false),
        (Some(49), false),
        (Some(13), true),
    ] {
        let mut rows = vec![conditional(73), hit(43, 97)];
        let mut cols = vec![
            MoveSpec {
                priority: 1,
                ..hit(47, 100)
            },
            boost(),
        ];
        if let Some(rate) = extra {
            rows.push(MoveSpec {
                priority: 2,
                ..hit(53, rate)
            });
            cols.push(if protect { guard() } else { hit(57, 100) });
        }
        let partner = || member(67, 83, vec![hit(31, 93)]);
        let g = game(
            [
                member(61, 127, rows),
                partner(),
                member(71, 103, cols),
                partner(),
            ],
            3,
            |_| {},
        );
        let mut cmp = Compare::new(&g, 0, 4);
        let histories: &[u32] = if protect { &[1, 2, 6, 0, 1] } else { &[0] };
        for &streak in histories {
            let a = 73 * WIN / 100;
            let b = 97 * WIN / 100;
            let n = 3_u64.pow(streak);
            let c = if protect { b * (n - 1) / n } else { b };
            // Against fast hit and the tighter status column we have
            // [a,0; 0,c]. Equalizing them caps the first two rows at ac/(a+c).
            // A 13% third row lies below this cap for any nonzero streak.
            // A 49% third row against attacks/boost instead wins outright.
            let cap = if extra == Some(49) {
                49 * WIN / 100
            } else {
                a * c / (a + c)
            };
            for stage in [0, 2, 4] {
                let mut x = point(0, 7, 2, 5);
                x.attack[2] = stage;
                x.guard[2] = streak as u8;
                let [reference, fast] = cmp.ticks(x, 2);
                for v in [reference, fast] {
                    // The fallback LP may lose one tick when it quantizes
                    // the witness. There is no allowance above the upper cap.
                    assert!(
                        v <= cap && cap - v <= 1,
                        "extra {extra:?}, {x:?}, {v} vs {cap}"
                    );
                }
                if !protect {
                    assert_eq!(fast, cap);
                } else {
                    assert_eq!(fast, reference);
                }
            }
        }
    }
}

#[test]
fn a_dyadic_witness_must_actually_attain_the_claimed_floor() {
    let fast = MoveSpec {
        priority: 1,
        ..hit(47, 100)
    };
    let team = [
        member(73, 131, vec![conditional(87), hit(43, 97)]),
        member(79, 101, vec![hit(17, 89)]),
        member(83, 107, vec![fast, guard()]),
        member(89, 109, vec![hit(23, 83)]),
    ];
    let g = game(team, 3, |_| {});
    let mut x = point(0, 5, 2, 9);
    x.guard[2] = 6;
    let mut cmp = Compare::new(&g, 0, 4);
    // The diagonal is conditional hit vs fast attack, ordinary hit vs
    // failed Protect. The best dyadic mixture is adjacent to the crossing.
    let a = 87 * WIN / 100;
    let b = (97 * WIN / 100) * (3_u64.pow(6) - 1) / 3_u64.pow(6);
    let scale = 1_u64 << 32;
    let left = b * scale / (a + b);
    let payoff = |w: u64| (w * a).min((scale - w) * b) / scale;
    let attainable = payoff(left).max(payoff(left + 1));
    assert!(attainable < a * b / (a + b));
    assert_eq!(cmp.same(x, 2), attainable);
}
