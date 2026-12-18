//! Full native matrices at the horizon, and exhaustive direct-model backups
//! on earlier turns. Both oracles retain empty targets on both sides.
use super::*;
use crate::{
    abi::{decode_persistent_state, decode_static_context},
    context::{
        fnv1a_id, move_flag, GameType, ItemArchetype, MoveSpec, MoveSpecialKind, MoveTargetType,
        StaticContext, TerrainId,
    },
    engine::{legal_side_actions, step_battle},
    solver::{
        matrix::solve_zero_sum_matrix,
        protect::tests_support::{make_ctx, make_state, poke, protect, tackle},
    },
    state::{PersistentState, TurnScratch},
};
use rustc_hash::FxHashMap;
use std::time::Duration;

const EPS: f64 = 1e-8;

fn point(hp: [u16; 4]) -> Board {
    Board {
        hp: hp.map(Band::point),
        ..Board::default()
    }
}

fn fixture() -> (StaticContext, PersistentState) {
    let ctx = decode_static_context(include_bytes!(
        "../../../../tests/fixtures/2699726408_r2/ctx.bin"
    ))
    .unwrap();
    let s = decode_persistent_state(include_bytes!(
        "../../../../tests/fixtures/2699726408_r2/state.bin"
    ))
    .unwrap();
    (ctx, s)
}

fn strike() -> MoveSpec {
    MoveSpec {
        flags: move_flag::PROTECTABLE,
        ..tackle()
    }
}

fn context(a: Vec<MoveSpec>, b: Vec<MoveSpec>) -> StaticContext {
    make_ctx(
        GameType::Doubles,
        vec![poke(a), poke(vec![strike()])],
        vec![poke(b), poke(vec![strike()])],
    )
}

fn solver(g: &Game, side: usize, group: u16) -> Duel {
    Duel::new(
        g,
        side,
        &g.moves.map(|m| m.initial_pp),
        group,
        g.turns.len(),
    )
}

fn score(d: &mut Duel, b: Board, ply: usize) -> f64 {
    let mut ended = false;
    let value = d.score(
        b,
        ply,
        &mut MatrixScratch::new(),
        Instant::now() + Duration::from_secs(30),
        &mut ended,
    );
    assert!(!ended && (0.0..=1.).contains(&value));
    value
}

// Generate both action sets afresh, including redirected foe aims and
// attempted empty-ally attacks. Only native terminal outcomes earn points.
fn native(
    ctx: &StaticContext,
    root: &PersistentState,
    b: Board,
    ply: usize,
    side: usize,
) -> (f64, f64) {
    let mut s = root.clone();
    if s.field.terrain_turns > 0 {
        s.field.terrain_turns = s.field.terrain_turns.saturating_sub(ply as u8);
        if s.field.terrain_turns == 0 {
            s.field.terrain = TerrainId::None;
        }
    }
    for team in &mut s.sides {
        team.tailwind_turns = team.tailwind_turns.saturating_sub(ply as u8);
    }
    for (i, p) in s.sides.iter_mut().flat_map(|s| &mut s.pokemon).enumerate() {
        p.hp = b.hp[i].hi;
        p.fainted = p.hp == 0;
        p.protect_streak = b.guard[i];
        p.boosts[0] = b.attack[i];
        p.active_turns = p.active_turns.saturating_add(ply as u8);
    }
    let rows = legal_side_actions(ctx, &s, side);
    let cols = legal_side_actions(ctx, &s, side ^ 1);
    let mut scratch = TurnScratch::new();
    let mut values = Vec::new();
    for row in &rows {
        for col in &cols {
            let (a, b) = if side == 0 { (row, col) } else { (col, row) };
            let step = step_battle(ctx, &s, a, b, &mut scratch);
            assert_eq!(step.remaining_mass, 0.);
            values.push(
                step.outcomes
                    .iter()
                    .filter_map(|o| {
                        o.terminal
                            .map(|u| o.prob * (1. + if side == 0 { u } else { -u }) * 0.5)
                    })
                    .sum::<f64>(),
            );
        }
    }
    let pure = values
        .chunks_exact(cols.len())
        .map(|row| row.iter().copied().fold(1., f64::min))
        .fold(0., f64::max);
    let solution =
        solve_zero_sum_matrix(&values, rows.len(), cols.len(), &mut MatrixScratch::new()).unwrap();
    (solution.value, pure)
}

#[test]
fn empty_ally_can_avoid_certain_recoil_or_orb_loss() {
    for orb in [false, true] {
        let mut hit = strike();
        hit.priority = 1;
        if !orb {
            hit.recoil_num = 1;
            hit.recoil_den = 3;
        }
        let mut ctx = context(
            vec![MoveSpec {
                accuracy: 50,
                ..strike()
            }],
            vec![hit],
        );
        if orb {
            let item = &mut ctx.sides[1].team[0].item_spec;
            item.archetype = ItemArchetype::LifeOrb;
            item.id_hash = fnv1a_id(b"lifeorb");
        }
        let mut s = make_state(&ctx);
        s.sides[1].pokemon[0].item_active = orb;
        let g = Game::compile(&ctx, &s, 2);
        assert_eq!(g.orb[2] != 0, orb);
        let b = point([200, 0, 1, 0]);
        // A hit on us makes the opponent faint before we act. Aiming at
        // the empty ally leaves us just our own 50% chance of connecting.
        let (full, _) = native(&ctx, &s, b, 1, 0);
        assert!((full - 0.5).abs() < EPS);
        assert_eq!(score(&mut solver(&g, 0, 0), b, 1), 0.5);
        let pp = g.moves.map(|m| m.initial_pp);
        let kept = commands(&g, &g.turns[1], 2, 0, false, &pp, 1);
        assert!(kept.contains(&Cmd(35)) && kept.contains(&Cmd(32)));
        // The other actor has the two aims of a cost-free attack.
        assert_eq!(commands(&g, &g.turns[1], 0, 2, true, &pp, 1), vec![Cmd(2)]);
    }
}

#[test]
fn stronger_rolls_do_not_compensate_for_misses_or_recoil() {
    let ctx = context(
        vec![
            strike(),
            MoveSpec {
                base_power: 70,
                ..strike()
            },
            MoveSpec {
                base_power: 80,
                accuracy: 90,
                ..strike()
            },
            MoveSpec {
                base_power: 90,
                recoil_num: 1,
                recoil_den: 3,
                ..strike()
            },
        ],
        vec![strike()],
    );
    let s = make_state(&ctx);
    let g = Game::compile(&ctx, &s, 2);
    let pp = g.moves.map(|m| m.initial_pp);
    let t = &g.turns[1];
    for ours in [true, false] {
        let kept = commands(&g, t, 0, 2, ours, &pp, 1);
        // Two equally accurate cost-free attacks share a rank. Their
        // stronger representative, both riskier moves and the empty aim
        // of the recoil move form four distinct options.
        assert_eq!(kept.len(), 4);
        for c in [Cmd(6), Cmd(10), Cmd(14), Cmd(13)] {
            assert!(kept.contains(&c));
        }
    }
    let b = point([1, 0, 64, 0]);
    for side in 0..2 {
        let (full, _) = native(&ctx, &s, b, 1, side);
        assert!((score(&mut solver(&g, side, 0), b, 1) - full).abs() < EPS);
    }
}

#[test]
fn empty_attacks_of_different_ranks_can_change_sucker_punch() {
    let sucker = MoveSpec {
        id_hash: fnv1a_id(b"suckerpunch"),
        priority: 1,
        special_kind: MoveSpecialKind::SuckerPunch,
        flags: move_flag::PROTECTABLE | move_flag::SUCKER_PUNCH,
        ..strike()
    };
    let recoil = MoveSpec {
        recoil_num: 1,
        recoil_den: 3,
        ..strike()
    };
    let mut fast = recoil.clone();
    fast.priority = 2;
    let ctx = context(vec![sucker], vec![recoil, fast]);
    for (fast_pp, expected) in [(0, 1.), (16, 0.)] {
        let mut s = make_state(&ctx);
        s.sides[1].pokemon[0].pp[1] = fast_pp;
        let g = Game::compile(&ctx, &s, 2);
        let b = point([200, 0, 1, 0]);
        // Pending empty attacks enable Sucker Punch. A faster empty attack
        // has already acted, and the foe survives without paying recoil.
        let (full, _) = native(&ctx, &s, b, 1, 0);
        assert!((full - expected).abs() < EPS);
        assert_eq!(score(&mut solver(&g, 0, 0), b, 1), expected);
    }
}

#[test]
fn mixed_attack_and_conditional_priority_cover_every_native_reply() {
    let (mut ctx, s) = fixture();
    ctx.sides[0].team[0].stats.spe = ctx.sides[1].team[1].stats.spe + 1;
    let g = Game::compile(&ctx, &s, 7);
    let mut b = point([1, 0, 0, 1]);
    b.guard[3] = 1;
    // Sucker Punch beats Shadow Sneak but fails against Swords Dance and
    // even a failed Protect. An ordinary attack loses to Shadow Sneak.
    let (mixed, pure) = native(&ctx, &s, b, 6, 0);
    assert!(mixed > pure + 0.1);
    let mut d = solver(&g, 0, 0);
    let value = score(&mut d, b, 6);
    assert!((mixed - value).abs() < EPS);
    let hits = d.hits;
    assert_eq!(score(&mut d, b, 6), value);
    assert_eq!(d.hits, hits + 1);
    b.guard[3] = 0;
    assert_eq!(score(&mut d, b, 6), 0.);
    b.guard[3] = 6;
    assert!((native(&ctx, &s, b, 6, 0).0 - score(&mut d, b, 6)).abs() < EPS);
}

fn exhaustive(
    g: &Game,
    side: usize,
    b: Board,
    ply: usize,
    memo: &mut FxHashMap<(Board, usize), f64>,
) -> f64 {
    if ply == g.turns.len() {
        return 0.;
    }
    if let Some(&v) = memo.get(&(b, ply)) {
        return v;
    }
    let hands = &g.reduced[b.mask() as usize];
    let rows = &hands[side];
    let cols = &hands[side ^ 1];
    let mut values = Vec::new();
    for &row in rows {
        for &col in cols {
            let pair = if side == 0 { [row, col] } else { [col, row] };
            values.push(g.evaluate(side, b, ply, pair, 0, |child, p| {
                p * exhaustive(g, side, child, ply + 1, memo)
            }));
        }
    }
    let v = solve_zero_sum_matrix(&values, rows.len(), cols.len(), &mut MatrixScratch::new())
        .unwrap()
        .value;
    memo.insert((b, ply), v);
    v
}

#[test]
fn both_orientations_match_full_backups_and_bound_all_hp_corners() {
    let (ctx, s) = fixture();
    let g = Game::compile(&ctx, &s, 6);
    // The first turn heals and has Grassy Glide priority. The second is dry.
    // Cover all four surviving pairs, recoil thresholds, Last Respects,
    // Bitter Blade, boosts, consecutive Protect and both-guard turns.
    for side in 0..2 {
        let mut exact_grid = solver(&g, side, 0);
        let mut grouped = solver(&g, side, u16::MAX);
        let mut memo = FxHashMap::default();
        for hp in [
            [89, 0, 87, 0],
            [0, 109, 106, 0],
            [119, 0, 0, 43],
            [0, 100, 0, 90],
        ] {
            let mut b = point(hp);
            b.guard = [1, 2, 0, 1];
            if hp[3] > 0 {
                b.attack[3] = 2;
            }
            let mut band = b;
            for h in &mut band.hp {
                h.lo = h.hi.saturating_sub(2);
            }
            let lower = score(&mut grouped, band, 4);
            for end in 0..4 {
                let mut p = b;
                for (i, h) in p.hp.iter_mut().enumerate() {
                    if end & (1 << (i / 2)) != 0 {
                        *h = Band::point(band.hp[i].lo);
                    }
                }
                let full = exhaustive(&g, side, p, 4, &mut memo);
                let actual = score(&mut exact_grid, p, 4);
                assert!(
                    (full - actual).abs() < EPS,
                    "side {side}, {p:?}: {full} vs {actual}"
                );
                assert!(lower <= full + EPS, "side {side}, {p:?}: {lower} > {full}");
            }
        }
    }
}

#[test]
fn protect_waits_for_tailwind_only_with_guaranteed_pp() {
    let mut ctx = context(
        vec![
            strike(),
            MoveSpec {
                priority: 4,
                target: MoveTargetType::SelfTarget,
                ..protect()
            },
        ],
        vec![strike()],
    );
    ctx.sides[0].team[0].stats.spe = 120;
    for (pp, expected) in [(1, 0.), (2, 1. / 3.)] {
        let mut s = make_state(&ctx);
        s.sides[0].pokemon[0].pp[1] = pp;
        s.sides[1].tailwind_turns = 2;
        let g = Game::compile(&ctx, &s, 3);
        let mut b = point([1, 0, 1, 0]);
        b.guard[0] = 1;
        let v = score(&mut solver(&g, 0, 0), b, 1);
        assert!((v - expected).abs() < EPS);
        // When proving the other side, even a potentially exhausted Protect
        // remains available to the adversary.
        let other = score(&mut solver(&g, 1, 0), b, 1);
        assert!((other - 2. / 3.).abs() < EPS);
    }
}

#[test]
fn speed_tie_and_immediate_deadline_do_not_share_incomplete_work() {
    let ctx = context(vec![strike()], vec![strike()]);
    let g = Game::compile(&ctx, &make_state(&ctx), 3);
    let mut d = solver(&g, 1, 0);
    let b = point([1, 0, 1, 0]);
    let mut ended = false;
    assert_eq!(
        d.score(b, 1, &mut MatrixScratch::new(), Instant::now(), &mut ended),
        0.
    );
    assert!(ended);
    assert_eq!(score(&mut d, b, 1), 0.5);
    assert_eq!(score(&mut d, b, 0), 0.);
    assert_eq!(score(&mut d, b, 3), 0.);
    assert_eq!(score(&mut d, g.root, 1), 0.);
}

#[test]
fn grouped_hits_keep_exact_ko_and_miss_mass_at_every_threshold() {
    let d = Damage {
        normal: std::array::from_fn(|k| 10 + (k / 2) as u16),
        crit: std::array::from_fn(|k| 15 + k as u16),
    };
    for recoil in [false, true] {
        let m = Move {
            accuracy: 95,
            num: 1,
            den: 2,
            recoil,
            ..Move::default()
        };
        for ours in [false, true] {
            for group in [0, 3, u16::MAX] {
                let shot = Shot::new(&d, m, ours, 5, 50, group);
                for hp in 1..=50 {
                    let (ko, hits) = shot.split(hp);
                    let count = |rolls: &[u16]| rolls.iter().filter(|&&v| v >= hp).count() as u64;
                    assert_eq!(ko, 95 * (23 * count(&d.normal) + count(&d.crit)));
                    assert_eq!(
                        ko + hits.iter().map(|h| u64::from(h.mass)).sum::<u64>(),
                        UNIT
                    );
                    let miss = hits[0];
                    assert_eq!(
                        (miss.damage, miss.cost, miss.heal, miss.mass),
                        (0, 0, 0, 5 * 384)
                    );
                    assert!(hits.iter().all(|h| h.damage < hp));
                    let mut pos = 1;
                    for (rolls, copies) in [(&d.normal, 23), (&d.crit, 1)] {
                        let mut spent = 0;
                        for &damage in rolls.iter().take_while(|&&v| v < hp) {
                            let h = hits[pos];
                            let amount = damage.div_ceil(2);
                            let cost = if recoil { 5 + amount } else { 5 };
                            let heal = if recoil { 0 } else { amount };
                            if ours {
                                assert!(h.damage <= damage && h.cost >= cost && h.heal <= heal);
                            } else {
                                assert!(h.damage >= damage && h.cost <= cost && h.heal >= heal);
                            }
                            spent += copies * 95;
                            if spent == h.mass {
                                spent = 0;
                                pos += 1;
                            }
                        }
                        assert_eq!(spent, 0);
                    }
                    assert_eq!(pos, hits.len());
                }
            }
        }
    }
}

#[test]
fn sparse_cache_verifies_the_entire_key_after_replacement() {
    let ctx = context(vec![strike()], vec![strike()]);
    let g = Game::compile(&ctx, &make_state(&ctx), 2);
    let mut d = solver(&g, 0, 0);
    let r = &d.book.rounds[1][0];
    let cache = &mut d.cache;
    cache.pages.bytes.store(0, Relaxed);
    // More distinct pages than slots guarantees a collision.
    let mut seen = vec![None; SPARSE_LEN];
    let (a, b) = (1..=SPARSE_LEN + 1)
        .find_map(|p| {
            let (slot, _) = Cache::slot(p, 0);
            seen[slot].replace(p).map(|old| (old, p))
        })
        .unwrap();
    cache.put(r, a, 0, 0);
    assert_eq!(cache.get(a, 0), 0);
    cache.put(r, b, 0, WIN);
    assert_eq!(cache.get(b, 0), WIN);
    assert_eq!(cache.get(a, 0), UNKNOWN);
    assert_eq!(cache.sparse.len(), SPARSE_LEN);
    assert!(cache.pages.ids[a].get().unwrap().is_empty());
}

// One child can finish before a later child times out. The caller
// must not read an incomplete parent when the same board is retried.
#[test]
fn interrupted_duel_reprices_parent() {
    let guard = MoveSpec {
        priority: 4,
        target: MoveTargetType::SelfTarget,
        ..protect()
    };
    let ctx = context(vec![strike(), guard], vec![strike()]);
    let mut s = make_state(&ctx);
    for team in &mut s.sides {
        team.pokemon[0].hp = 100;
        team.pokemon[1].hp = 1;
    }
    let g = Game::compile(&ctx, &s, 3);
    let b = point([100, 0, 100, 0]);
    let mut d = solver(&g, 0, 4);
    // Interrupt at the next recursive clock poll, after the first child.
    d.calls = 253;
    let mut ended = false;
    let mut lp = MatrixScratch::new();
    let x = Position {
        hp: [100; 2],
        stage: [6; 2],
        streak: [0; 2],
    };
    let v = Search {
        book: &d.book,
        pair: 0,
        cache: &mut d.cache,
        lp: &mut lp,
        calls: &mut d.calls,
        hits: &mut d.hits,
        moves: &mut d.moves,
        evals: &mut d.evals,
        pure: &mut d.pure,
        deadline: Instant::now(),
        ended: &mut ended,
    }
    .score(1, x);
    assert!(d.evals >= 2);
    assert_eq!((v, ended), (0, true));
    assert_eq!(score(&mut d, b, 1), 0.5);
}
