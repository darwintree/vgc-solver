//! Full finite-horizon games on the original point transitions.
use super::super::model::PASS;
use super::*;
use crate::{
    context::{move_flag, GameType, MoveSpec, MoveSpecialKind, MoveTargetType, TypeId},
    solver::{
        matrix::solve_zero_sum_matrix,
        protect::tests_support::{make_ctx, make_state, poke, protect, tackle},
    },
};
use std::time::Duration;

const EPS: f64 = 1e-9;

fn hit(base_power: u16, priority: i8) -> MoveSpec {
    MoveSpec {
        base_power,
        priority,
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

// Project the original commands onto living slots. Keep ally fire, double
// Protect, repeated Protect and every aim (even at vacant positions).
fn actions(g: &Game, b: Board, side: usize, pp: &[u8; 17]) -> Vec<Action> {
    let mut out = Vec::new();
    for pair in &g.legal[side] {
        let pair = pair.map(|a| if b.hp[a.user()].hi == 0 { PASS } else { a });
        if pair.iter().all(|&a| a == PASS || pp[a.index()] > 0) && !out.contains(&pair) {
            out.push(pair);
        }
    }
    assert!(!out.is_empty());
    out
}

struct Reference<'a> {
    g: &'a Game,
    side: usize,
    memo: FxHashMap<(Board, usize, [u8; 17]), f64>,
}

impl Reference<'_> {
    fn value(&mut self, b: Board, ply: usize, pp: [u8; 17]) -> f64 {
        let g = self.g;
        assert!(b.hp.iter().all(|h| h.lo == h.hi));
        if ply == g.turns.len() {
            return 0.;
        }
        let key = (b, ply, pp);
        if let Some(&v) = self.memo.get(&key) {
            return v;
        }
        let [rows, cols] = [self.side, self.side ^ 1].map(|s| actions(g, b, s, &pp));
        let mut cells = Vec::new();
        for &row in &rows {
            for &col in &cols {
                let pair = if self.side == 0 {
                    [row, col]
                } else {
                    [col, row]
                };
                // Every survivor acts once in these fixtures. A fainted
                // slot's remaining PP cannot affect future choices.
                let mut next = pp;
                for a in pair.into_iter().flatten().filter(|&a| a != PASS) {
                    next[a.index()] -= 1;
                }
                cells.push(g.evaluate(self.side, b, ply, pair, 0, |child, p| {
                    p * self.value(child, ply + 1, next)
                }));
            }
        }
        // The opponent observes our distribution, not the sampled row.
        let sol = solve_zero_sum_matrix(&cells, rows.len(), cols.len(), &mut MatrixScratch::new())
            .unwrap();
        let worst = (0..cols.len())
            .map(|j| {
                sol.p1
                    .iter()
                    .enumerate()
                    .map(|(i, p)| p * cells[i * cols.len() + j])
                    .sum::<f64>()
            })
            .reduce(f64::min)
            .unwrap();
        assert!((worst - sol.value).abs() < EPS);
        self.memo.insert(key, worst);
        worst
    }
}

fn score(g: &Game, side: usize, b: Board, ply: usize) -> f64 {
    Duo::new(g, side).score(
        b,
        ply,
        &Race::new(g, side),
        &mut MatrixScratch::new(),
        Instant::now() + Duration::from_secs(10),
    )
}

// A box certificate must hold simultaneously at every integer HP point.
fn check(g: &Game, side: usize, b: Board, ply: usize) -> (f64, f64) {
    // No opening-only moves or short Protect PP in these fixtures:
    // evaluate itself tests the proving side's Protect PP against ply.
    assert!(g
        .moves
        .iter()
        .all(|m| !m.fake && (!m.guard || usize::from(m.initial_pp) >= g.turns.len())));
    let lower = score(g, side, b, ply);
    let mut reference = Reference {
        g,
        side,
        memo: FxHashMap::default(),
    };
    let mut points = vec![b];
    for (i, band) in b.hp.into_iter().enumerate() {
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
    let mut least = f64::INFINITY;
    for p in points {
        let v = reference.value(p, ply, g.moves.map(|m| m.initial_pp));
        assert!(
            (0.0..=1.).contains(&lower) && lower <= v + EPS,
            "side {side}, ply {ply}, {b:?}, point {p:?}, duo {lower}, original {v}"
        );
        least = least.min(v);
    }
    (lower, least)
}

#[test]
fn both_allies_round_down_and_either_lone_foe_rounds_up() {
    // Power 5 hits for 6..7 (9..10 on crit). At 12 HP both hits
    // must land. The faster power 3 reply rolls 3..4 or 4..6.
    for side in 0..2 {
        let g = game(
            std::array::from_fn(|i| {
                if i / 2 == side {
                    vec![hit(5, 0)]
                } else {
                    vec![hit(3, 1)]
                }
            }),
            3,
        );
        for slot in 0..2 {
            let weak = 2 * side + slot;
            let foe = 2 * (side ^ 1) + slot;
            let mut b = Board::default();
            b.hp[weak] = Band { lo: 5, hi: 8 };
            b.hp[weak ^ 1] = Band::point(8);
            b.hp[foe] = Band { lo: 7, hi: 9 };
            let (lower, least) = check(&g, side, b, 2);
            b.hp[weak] = Band::point(4);
            b.hp[foe] = Band::point(12);
            let (_, adverse) = check(&g, side, b, 2);
            assert!(lower > 0. && lower < least && least < 1.);
            assert!((lower - adverse).abs() < EPS);
        }
    }
}

#[test]
fn protecting_the_target_requires_a_mix_and_the_reply_can_repeat_at_one_pp() {
    // One priority KO per turn. To land two hits we must Protect the
    // targeted slot on turn one, then attack with both on turn two.
    let mut strong = hit(30, 1);
    strong.pp = 1;
    let mut g = game(
        [
            vec![hit(13, 0), guard()],
            vec![hit(13, 0), guard()],
            vec![strong, hit(1, 1)],
            vec![hit(1, 0)],
        ],
        3,
    );
    let mut b = point([8, 8, 24, 0]);
    let (lower, finite) = check(&g, 0, b, 1);
    assert!(
        (lower - 0.5).abs() < EPS && (finite - 1.).abs() < EPS,
        "{lower}, {finite}"
    );
    g.moves[8].initial_pp = 16;
    let (again, unlimited) = check(&g, 0, b, 1);
    assert_eq!(lower, again);
    assert!((unlimited - 0.5).abs() < EPS);
    b.guard[0] = 1;
    let (blocked, repeated) = check(&g, 0, b, 1);
    assert_eq!(blocked, 0.);
    assert!((repeated - 0.25).abs() < EPS);
}

#[test]
fn three_turns_of_protect_keep_the_full_streak_in_the_reference() {
    let g = game(
        [
            vec![hit(3, 0)],
            vec![hit(3, 0), guard()],
            vec![hit(5, 1)],
            vec![hit(5, 1)],
        ],
        4,
    );
    let mut b = point([0, 4, 8, 8]);
    // One unblocked turn wins. The opponent can also attack its empty
    // partner to reset the streak, but then both attacks go through.
    for (streak, relaxed_den, exact_den) in
        [(0, 9., 27.), (1, 27., 729.), (6, 27., 729_f64.powi(3))]
    {
        b.guard[1] = streak;
        let (lower, full) = check(&g, 1, b, 1);
        assert!((lower - (1. - 1. / relaxed_den)).abs() < EPS, "{lower}");
        assert!((full - (1. - 1. / exact_den)).abs() < EPS, "{full}");
    }
}

#[test]
fn after_a_partner_ko_the_remaining_attack_still_counts() {
    // Both partners move before the KO. Only one can take the third shot.
    // The first two rolls produce a band at the handoff to Race.
    let g = game(
        [
            vec![hit(13, 2)],
            vec![hit(13, 2)],
            vec![hit(30, 1)],
            vec![hit(1, 0)],
        ],
        3,
    );
    let mut b = point([1, 1, 40, 0]);
    b.hp[2].lo = 37;
    let (lower, least) = check(&g, 0, b, 1);
    assert!(
        0. < lower && lower < least && least < 1.,
        "{lower}, {least}"
    );
}

#[test]
fn own_recoil_redirects_the_reply_but_the_vacant_ally_is_idle() {
    let mut charge = hit(13, 2);
    charge.recoil_num = 1;
    charge.recoil_den = 3;
    let mut counter = hit(30, 1);
    counter.accuracy = 75;
    counter.recoil_num = 1;
    counter.recoil_den = 2;
    let mut g = game(
        [
            vec![charge, hit(3, 2)],
            vec![hit(13, 0)],
            vec![counter],
            vec![hit(1, 0)],
        ],
        3,
    );
    g.orb[2] = 20;
    let b = point([1, 4, 24, 0]);
    let duo = Duo::new(&g, 0);
    let relaxed = duo.game.as_ref().unwrap();
    let plan = duo.plans[0].as_ref().unwrap();
    let row = *plan.attacks.iter().find(|r| r[0].index() == 0).unwrap();
    let price = |model: &Game, target| {
        let reply = *plan
            .replies
            .iter()
            .find(|r| r[0].target() == target)
            .unwrap();
        model.evaluate(0, b, 2, [row, reply], 0, |_, _| 0.)
    };
    // A faints from its own recoil before the reply. Either opposing
    // aim now hits B. An aim at the vacant partner never redirects.
    for model in [&g, relaxed] {
        for target in 0..2 {
            assert!((price(model, target) - 0.25).abs() < EPS);
        }
        assert!((price(model, 3) - 1.).abs() < EPS);
    }
    // A weaker attack leaves A alive and deals at least 3. A successful
    // reply then costs the foe at least 21 (recoil + orb), so mixing helps.
    let (lower, full) = check(&g, 0, b, 2);
    assert!(
        (lower - 0.25).abs() < EPS && full > lower && full < 1.,
        "{lower}, {full}"
    );
    assert!((check(relaxed, 0, b, 2).1 - lower).abs() < EPS);
}

#[test]
fn recoil_splits_survival_before_rounding_and_changes_which_reply_is_stronger() {
    let charge = MoveSpec {
        recoil_num: 1,
        recoil_den: 3,
        ..hit(13, 2)
    };
    let fire = MoveSpec {
        move_type: TypeId::Fire,
        ..hit(13, 1)
    };
    let mut ghost = poke(vec![hit(13, 0)]);
    ghost.base_types = [TypeId::Ghost, TypeId::None];
    let mut ctx = make_ctx(
        GameType::Doubles,
        vec![poke(vec![charge, hit(3, 2)]), ghost],
        vec![poke(vec![hit(30, 1), fire]), poke(vec![hit(1, 0)])],
    );
    ctx.type_chart[TypeId::Normal as usize * 18 + TypeId::Ghost as usize] = -99;
    let g = Game::compile(&ctx, &make_state(&ctx), 3);
    let b = point([5, 16, 28, 0]);
    let p = plan(&g, 0, 2).unwrap();
    // Normal is stronger on the requested target but cannot touch the
    // redirected Ghost. Both replies must be represented across rows.
    for index in [8, 9] {
        assert!(p
            .replies
            .iter()
            .any(|r| r[0].index() == index && r[0].target() == 0));
    }

    // A normal hit deals 12..15, costing 4..5 HP. The grouped evaluator
    // must resolve fainting before Duo rounds a positive band up to 1.
    let row = *p.attacks.iter().find(|r| r[0].index() == 0).unwrap();
    let idle = *p.replies.iter().find(|r| r[0].target() == 3).unwrap();
    let mut seen = [false; 2];
    g.evaluate(0, b, 1, [row, idle], u16::MAX, |child, mass| {
        let hp = child.hp[0];
        assert!(hp == Band::point(0) || hp == Band::point(1), "{child:?}");
        seen[usize::from(hp.hi)] = true;
        mass
    });
    assert_eq!(seen, [true, true]);
    let (lower, full) = check(&g, 0, b, 1);
    assert!(lower > 0. && lower < full, "{lower}, {full}");
}

#[test]
fn last_respects_is_priced_with_the_enemy_partner_down() {
    let lr = MoveSpec {
        special_kind: MoveSpecialKind::LastRespects,
        ..hit(50, 1)
    };
    // Power 75 beats paired Last Respects but loses to its solo power 100.
    let g = game(
        [
            vec![hit(75, 1)],
            vec![hit(75, 1), lr],
            vec![hit(13, 0)],
            vec![hit(13, 0)],
        ],
        3,
    );
    let mut duo = Duo::new(&g, 1);
    let race = Race::new(&g, 1);
    let mut lp = MatrixScratch::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut values = [0.; 2];
    for slot in 0..2 {
        let mut b = point([0, 0, 92, 92]);
        b.hp[slot] = Band::point(24);
        let (lower, full) = check(&g, 1, b, 2);
        assert!((lower - full).abs() < EPS);
        assert_eq!(duo.score(b, 2, &race, &mut lp, deadline), lower);
        values[slot] = lower;
    }
    assert!(
        0. < values[1] && values[1] < values[0] && values[0] < 1.,
        "{values:?}"
    );
}

#[test]
fn missing_idle_or_a_cost_free_attack_and_dynamic_effects_decline_the_proof() {
    let mut foe_only = hit(1, 0);
    foe_only.target = MoveTargetType::AdjacentFoe;
    let g = game(
        [
            vec![hit(13, 2)],
            vec![hit(13, 2)],
            vec![hit(1, 0)],
            vec![foe_only],
        ],
        3,
    );
    let b = point([1, 1, 24, 0]);
    assert!(score(&g, 0, b, 1) > 0.99);
    let mut uncertain = b;
    uncertain.hp[0].lo = 0;
    assert_eq!(score(&g, 0, uncertain, 1), 0.);
    let mut changed = b;
    changed.attack[1] = -2;
    assert_eq!(score(&g, 0, changed, 1), 0.);
    assert_eq!(score(&g, 0, point([1, 1, 0, 24]), 1), 0.);
    assert_eq!(score(&g, 0, g.root, 1), 0.);
    assert_eq!(score(&g, 0, point([1, 0, 24, 0]), 1), 0.);
    assert_eq!(score(&g, 1, b, 1), 0.);
    assert_eq!(score(&g, 0, b, 0), 0.);
    assert_eq!(score(&g, 0, b, 3), 0.);
    for change in 0..9 {
        let mut bad = g.clone();
        match change {
            0 => bad.moves[0].respects = true,
            1 => bad.orb[1] = 1,
            2 => bad.moves[4].initial_pp = 2,
            3 => {
                bad.moves[4].recoil = true;
                bad.moves[4].num = 1;
                bad.moves[4].den = 3;
            }
            4 => bad.moves[8].conditional = true,
            5 => bad.moves[8].boost = 1,
            6 => bad.turns[2].heal[0] = 1,
            7 => bad.turns[2].rank[8] += 1,
            _ => {
                bad.moves[8].num = 1;
                bad.moves[8].den = 2;
            }
        }
        assert_eq!(score(&bad, 0, b, 1), 0., "change {change}");
    }
}
