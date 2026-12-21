//! Replay a fixed pair of attacks against an adaptive opponent. Only wins
//! reached by the ungrouped turn evaluator earn credit at the horizon.
use super::super::model::{Action, Band, Board, Game, PASS};
use super::Race;
use crate::{
    context::{move_flag, GameType, MoveSpec, MoveSpecialKind, MoveTargetType},
    solver::protect::tests_support::{make_ctx, make_state, poke, protect, tackle},
};
use rustc_hash::FxHashMap;

const EPS: f64 = 1e-11;

// With the shared level-50 stats, power 3 rolls 3..4 (crit 4..6),
// power 5 rolls 6..7 (crit 9..10). Small tables keep full backups cheap.
fn hit(base_power: u16, priority: i8) -> MoveSpec {
    MoveSpec {
        base_power,
        priority,
        flags: move_flag::PROTECTABLE,
        ..tackle()
    }
}

fn guard(pp: u8) -> MoveSpec {
    MoveSpec {
        priority: 4,
        target: MoveTargetType::SelfTarget,
        pp,
        ..protect()
    }
}

fn game([a, b, c, d]: [Vec<MoveSpec>; 4], depth: u8) -> Game {
    let ctx = make_ctx(
        GameType::Doubles,
        vec![poke(a), poke(b)],
        vec![poke(c), poke(d)],
    );
    Game::compile(&ctx, &make_state(&ctx), depth)
}

fn point(hp: [u16; 4]) -> Board {
    Board {
        hp: hp.map(Band::point),
        ..Default::default()
    }
}

struct Replay<'a> {
    g: &'a Game,
    side: usize,
    row: Action,
    replies: &'a [(Action, bool)],
    memo: FxHashMap<(Board, usize, u8), f64>,
}

impl Replay<'_> {
    fn value(&mut self, b: Board, ply: usize, guards: u8) -> f64 {
        if ply == self.g.turns.len() {
            return 0.;
        }
        if let Some(&v) = self.memo.get(&(b, ply, guards)) {
            return v;
        }
        let g = self.g;
        let row = self.row.map(|a| {
            if a != PASS && b.hp[a.user()].hi == 0 {
                PASS
            } else {
                a
            }
        });
        assert!(g.reduced[b.mask() as usize][self.side].contains(&row));
        // Replay the history where the same attacks were spent at every
        // earlier ply, including turns blocked by Protect.
        if row
            .iter()
            .any(|&a| a != PASS && usize::from(g.moves[a.index()].initial_pp) <= ply)
        {
            return 0.;
        }
        let mut worst = f64::INFINITY;
        for &(reply, protect) in self.replies {
            let Some(left) = guards.checked_sub(u8::from(protect)) else {
                continue;
            };
            let pair = if self.side == 0 {
                [row, reply]
            } else {
                [reply, row]
            };
            let v = g.evaluate(self.side, b, ply, pair, 0, |child, p| {
                p * self.value(child, ply + 1, left)
            });
            assert!(v.is_finite());
            worst = worst.min(v);
        }
        assert!((0.0..=1.).contains(&worst));
        self.memo.insert((b, ply, guards), worst);
        worst
    }
}

// Choose one row for the entire box, before seeing the hidden HP or any
// replies. The lone opponent stays in its slot until the game ends.
fn check(g: &Game, side: usize, b: Board, ply: usize) -> (f64, f64) {
    let enemies = b.mask() & (3 << (2 * (side ^ 1)));
    assert!(enemies.is_power_of_two());
    let foe = enemies.trailing_zeros() as usize;
    // Project the original legal list onto the surviving slot. Keep all
    // aims, including the empty ally and redirected attacks after a KO.
    let mut replies = Vec::new();
    let mut guards = 0;
    for pair in &g.legal[side ^ 1] {
        let mut reply = [PASS; 2];
        let a = pair[foe % 2];
        reply[foe % 2] = a;
        let m = g.moves[a.index()];
        if replies.contains(&(reply, m.guard)) {
            continue;
        }
        // Only Protect can run out in these reply sets. Grant its full
        // initial budget here, then debit each attempt, even on failure.
        if m.guard {
            assert_eq!(guards, 0);
            guards = m.initial_pp;
        } else {
            assert!(!m.fake && usize::from(m.initial_pp) >= g.turns.len());
        }
        replies.push((reply, m.guard));
    }
    let mut points = vec![b];
    for (i, band) in b.hp.iter().enumerate() {
        points = points
            .into_iter()
            .flat_map(|p| {
                (band.lo..=band.hi).map(move |hp| {
                    let mut q = p;
                    q.hp[i] = Band::point(hp);
                    q
                })
            })
            .collect();
    }
    let mut best = None::<f64>;
    for &row in &g.reduced[b.mask() as usize][side] {
        if row.iter().any(|&a| a != PASS && a.target() != foe) {
            continue;
        }
        let mut replay = Replay {
            g,
            side,
            row,
            replies: &replies,
            memo: FxHashMap::default(),
        };
        let value = points
            .iter()
            .map(|&p| replay.value(p, ply, guards))
            .reduce(f64::min)
            .unwrap();
        best = Some(best.map_or(value, |old| old.max(value)));
    }
    let exact = best.expect("no legal attacking row");
    let lower = Race::new(g, side).score(b, ply);
    assert!(
        (0.0..=1.).contains(&lower) && lower <= exact + EPS,
        "side {side}, ply {ply}, {b:?}, race {lower}, fixed attacks {exact}"
    );
    (lower, exact)
}

#[test]
fn duel_bounds_every_hp_point_in_both_orientations() {
    let g = game(
        [
            vec![hit(5, 1)],
            vec![hit(3, 0)],
            vec![hit(3, 0)],
            vec![hit(5, 1)],
        ],
        3,
    );
    for side in 0..2 {
        let mut b = Board::default();
        b.hp[3 * side] = Band { lo: 4, hi: 6 };
        b.hp[2 - side] = Band { lo: 12, hi: 14 };
        let (lower, exact) = check(&g, side, b, 1);
        assert!(lower > 0. && lower < 1. && exact - lower < 1e-8);
    }
}

#[test]
fn two_open_turns_require_two_protect_failures_or_exhaustion() {
    for (pp, streak, ply, expected) in [
        (16, 0, 2, 0.),
        (16, 0, 1, 4. / 9.),
        (16, 1, 2, 4. / 9.),
        (16, 6, 2, 728. / 729. * 2. / 3.),
        (2, 0, 1, 1.),
    ] {
        let g = game(
            [
                vec![hit(5, 1)],
                vec![hit(3, 0)],
                vec![hit(3, 0), guard(pp)],
                vec![hit(3, 0)],
            ],
            5,
        );
        let mut b = point([30, 0, 12, 0]);
        b.guard[2] = streak;
        let (lower, exact) = check(&g, 0, b, ply);
        assert!(
            (exact - expected).abs() < EPS && (lower - expected).abs() < 1e-8,
            "pp {pp}, streak {streak}, ply {ply}, race {lower}, replay {exact}"
        );
    }
}

#[test]
fn five_attacks_and_random_protect_delays_share_the_horizon() {
    let g = game(
        [
            vec![hit(5, 1)],
            vec![hit(3, 0)],
            vec![hit(3, 0), guard(16)],
            vec![hit(3, 0)],
        ],
        11,
    );
    // We survive every reply. Three or four hits can KO on high rolls,
    // five always do. The opponent can stall for all ten turns.
    let (lower, exact) = check(&g, 0, point([80, 0, 30, 0]), 1);
    assert!(lower > 0. && lower < 1. && exact - lower < 1e-8);
}

#[test]
fn strong_first_reply_then_priority_finisher_and_speed_tie() {
    let g = game(
        [
            vec![hit(5, 1)],
            vec![hit(3, 0)],
            vec![hit(5, 0), hit(3, 2)],
            vec![hit(3, 0)],
        ],
        3,
    );
    // Only the minimum 6 + 3 leaves us alive to make the second attack.
    let (lower, exact) = check(&g, 0, point([10, 0, 12, 0]), 1);
    assert!(lower > 0. && lower < 1. && exact - lower < 1e-8);
    assert_eq!(check(&g, 0, point([9, 0, 12, 0]), 1).0, 0.);
    let tied = game(std::array::from_fn(|_| vec![hit(5, 1)]), 3);
    let (lower, exact) = check(&tied, 0, point([1, 0, 1, 0]), 1);
    assert_eq!(lower, 0.);
    assert!((exact - 0.5).abs() < EPS);
}

#[test]
fn recoil_and_orb_are_charged_before_the_next_attack() {
    let mut strike = hit(5, 1);
    strike.recoil_num = 1;
    strike.recoil_den = 3;
    let mut g = game(
        [
            vec![strike],
            vec![hit(3, 0)],
            vec![hit(3, 0)],
            vec![hit(3, 0)],
        ],
        3,
    );
    g.orb[0] = 2;
    // Worst recoil 3 plus orb 2 plus minimum reply 3.
    let (lower, exact) = check(&g, 0, point([8, 0, 12, 0]), 1);
    assert_eq!(lower, 0.);
    assert!(exact > 0.);
    let (lower, exact) = check(&g, 0, point([9, 0, 12, 0]), 1);
    assert!(lower > 0. && lower < exact);
    // Simultaneous last KOs are awarded to the attacker.
    assert_eq!(check(&g, 0, point([1, 0, 1, 0]), 1).0, 1.);
}

#[test]
fn duo_survives_adaptive_targeting_across_a_partner_ko() {
    let mut b = point([0, 18, 4, 4]);
    b.hp[1].lo = 17;
    b.hp[2].hi = 5;
    b.hp[3].hi = 5;
    for (replies, depth) in [(vec![hit(3, 2)], 3), (vec![hit(3, 2), guard(16)], 5)] {
        let g = game(
            [vec![hit(3, 0)], replies, vec![hit(5, 1)], vec![hit(5, 1)]],
            depth,
        );
        let (lower, exact) = check(&g, 1, b, 1);
        assert!(lower > 0. && lower < exact && exact < 1.);
    }
}

#[test]
fn either_slot_can_be_the_only_threat_worth_targeting() {
    for strong in 0..2 {
        let mut moves = [
            vec![hit(5, 1)],
            vec![hit(1, 1)],
            vec![hit(3, 2)],
            vec![hit(3, 0)],
        ];
        moves.swap(0, strong);
        let g = game(moves, 3);
        let mut b = point([20, 20, 12, 0]);
        // The weak attack alone cannot KO in two turns. A priority hit
        // on its partner prevents both heavy attacks.
        b.hp[strong] = Band::point(3);
        assert_eq!(check(&g, 0, b, 1), (0., 0.));
        b.hp[strong] = Band::point(13);
        assert_eq!(check(&g, 0, b, 1).0, 1.);
    }
}

#[test]
fn last_respects_may_stay_weak_if_the_foe_spares_the_partner() {
    let mut respects = hit(50, 0);
    respects.special_kind = MoveSpecialKind::LastRespects;
    let g = game(
        [
            vec![hit(1, 1)],
            vec![respects],
            vec![hit(3, 2)],
            vec![hit(3, 0)],
        ],
        3,
    );
    // KOing slot 0 before Last Respects doubles its power. Attacking
    // slot 1 instead leaves two weaker attacks and a possible survivor.
    let (lower, exact) = check(&g, 0, point([1, 20, 94, 0]), 1);
    assert!(lower > 0. && exact < 1.);
    assert_eq!(check(&g, 0, point([0, 20, 94, 0]), 1).0, 1.);
}

#[test]
fn elapsed_turns_and_blocked_shots_spend_attack_pp() {
    for (pp, expected) in [(1, 0.), (2, 0.), (3, 0.), (4, 1.)] {
        let mut strike = hit(5, 1);
        strike.pp = pp;
        let g = game(
            [
                vec![strike, hit(1, 1)],
                vec![hit(3, 0)],
                vec![hit(3, 0), guard(1)],
                vec![hit(3, 0)],
            ],
            4,
        );
        let (lower, exact) = check(&g, 0, point([30, 0, 12, 0]), 1);
        assert_eq!(lower, expected, "attack PP {pp}");
        assert!((exact - expected).abs() < EPS);
    }
}

#[test]
fn conditional_or_inaccurate_attacks_cannot_promise_two_hits() {
    let mut conditional = hit(5, 1);
    conditional.special_kind = MoveSpecialKind::SuckerPunch;
    conditional.flags |= move_flag::SUCKER_PUNCH;
    let mut inaccurate = hit(5, 1);
    inaccurate.accuracy = 80;
    for (strike, expected) in [(conditional, 0.), (inaccurate, 0.64)] {
        // The foe acts before Sucker Punch. The ordinary fallback cannot
        // reach 12 HP in two hits, even with two criticals.
        let g = game(
            [
                vec![strike, hit(1, 0)],
                vec![hit(3, 0)],
                vec![hit(3, 2)],
                vec![hit(3, 0)],
            ],
            3,
        );
        let (lower, exact) = check(&g, 0, point([30, 0, 12, 0]), 1);
        assert_eq!(lower, 0.);
        assert!((exact - expected).abs() < EPS);
    }
}

#[test]
fn static_guarantee_skips_changing_turn_tables_boosts_and_drain() {
    let g = game(std::array::from_fn(|_| vec![hit(5, 1)]), 3);
    let b = point([30, 0, 12, 0]);
    assert_eq!(check(&g, 0, b, 1).0, 1.);
    let skipped = |edit: fn(&mut Game)| {
        let mut dynamic = g.clone();
        edit(&mut dynamic);
        assert_eq!(Race::new(&dynamic, 0).score(b, 1), 0.);
    };
    skipped(|g| g.turns[2].rank[8] += 1);
    skipped(|g| g.turns[2].grassy = 1);
    skipped(|g| g.turns[1].heal[2] = 1);
    skipped(|g| g.moves[8].boost = 1);
    skipped(|g| {
        g.moves[8].num = 1;
        g.moves[8].den = 2;
    });
}
