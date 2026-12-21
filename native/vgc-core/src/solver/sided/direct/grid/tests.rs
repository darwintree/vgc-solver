use super::*;
use crate::{
    abi::{decode_persistent_state, decode_static_context},
    context::{move_flag, GameType, MoveSpec, MoveTargetType},
    engine::{legal_side_actions, step_battle},
    solver::{
        matrix::MatrixScratch,
        protect::tests_support::{make_ctx, make_state, poke, protect, tackle},
    },
    state::TurnScratch,
};
use std::time::Duration;

pub(super) fn model() -> Game {
    let mon = |speed, priority, recoil| {
        let mut member = poke(vec![
            MoveSpec {
                base_power: 125,
                priority,
                flags: move_flag::PROTECTABLE,
                recoil_num: if recoil { 33 } else { 0 },
                recoil_den: if recoil { 100 } else { 0 },
                ..tackle()
            },
            MoveSpec {
                priority: 4,
                target: MoveTargetType::SelfTarget,
                ..protect()
            },
        ]);
        member.stats.spe = speed;
        member
    };
    let ctx = make_ctx(
        GameType::Doubles,
        vec![mon(145, 0, true), mon(110, 1, false)],
        vec![mon(130, 0, false), mon(90, 0, true)],
    );
    let mut state = make_state(&ctx);
    for (p, hp) in state
        .sides
        .iter_mut()
        .flat_map(|s| &mut s.pokemon)
        .zip([52, 81, 103, 71])
    {
        p.hp = hp;
    }
    Game::compile(&ctx, &state, 6)
}

pub(super) fn tape(e: &Env, seed: u32) -> Vec<u32> {
    let mut v: Vec<_> = (0..(2 + 16 * e.ax.size) as u32)
        .map(|i| i.wrapping_mul(0x9e3779b1).rotate_left(seed) & (ONE - 1))
        .collect();
    v[0] = 0;
    v[1] = ONE;
    v
}

// Give each disjoint elementary cell an arbitrary, nonmonotone point
// payoff. Minimize independently over the elementary cells of each
// covering box. The reference transition still uses the point payoffs.
pub(super) fn box_minima(e: &Env, point: &[u32]) -> Vec<u32> {
    let mut vals = point.to_vec();
    for i in 0..4 {
        let prev = vals.clone();
        for ix in 0..e.ax.size {
            let mut h = e.ax.decode(ix);
            let band = e.ax.spans[i][h[i] as usize];
            for cell in e.ax.id[i][band.lo as usize]..=e.ax.id[i][band.hi as usize] {
                h[i] = cell;
                let k = e.ax.key(h);
                for guard in 2..18 {
                    let x = &mut vals[16 * ix + guard];
                    *x = (*x).min(prev[16 * k + guard]);
                }
            }
        }
    }
    vals
}

fn guard_mask(streaks: [u8; 4]) -> u8 {
    streaks
        .into_iter()
        .enumerate()
        .fold(0, |m, (i, n)| m | ((n != 0) as u8) << i)
}

#[test]
fn partitions_cover_recoil_knockout_and_all_damage_rolls() {
    let mut g = model();
    // A single roll can leave both, either, or neither member alive.
    for d in &mut g.damage {
        d.normal = std::array::from_fn(|k| 17 + k as u16);
        d.crit = std::array::from_fn(|k| 28 + k as u16);
    }
    for m in &mut g.moves {
        if m.attack() {
            m.accuracy = 75;
        }
    }
    let mut all_four = false;
    for side in 0..=1 {
        let e = Env::new(&g, side, 6, 1, false).unwrap();
        let hits = Hits::compile(&g, &e.ax, side, 0);
        for a in g
            .legal
            .iter()
            .flatten()
            .flatten()
            .copied()
            .filter(|a| g.moves[a.index()].attack())
        {
            let (i, j) = (a.user(), a.target());
            let table = &hits.tables[a.0 as usize];
            let damage = g.damage(&g.turns[0], &g.root, a);
            let mv = g.moves[a.index()];
            for (ci, c) in e.ax.spans[i].iter().enumerate().skip(1) {
                for (ti, t) in e.ax.spans[j].iter().enumerate().skip(1) {
                    let mut initial = [0; 4];
                    initial[i] = ci as u8;
                    initial[j] = ti as u8;
                    let mut actual = std::collections::BTreeMap::new();
                    for (w, _, outcomes) in table.outcomes(initial[i], initial[j]) {
                        let mut pairs = vec![];
                        for &(sub, dead) in outcomes {
                            let after = (u32::from_le_bytes(initial) - sub).to_le_bytes();
                            assert_eq!(dead, 2 * u8::from(after[i] == 0) + u8::from(after[j] == 0));
                            pairs.push((dead, after[i], after[j]));
                        }
                        pairs.sort_unstable();
                        *actual.entry(pairs).or_insert(0u16) += w;
                    }

                    // Enumerate the Cartesian product, including all the HP
                    // values shared by two or more covering intervals.
                    let mut expected = std::collections::BTreeMap::new();
                    expected.insert(vec![(0, ci as u8, ti as u8)], 25 * 384);
                    for (arr, w) in [(&damage.normal, 23 * 75), (&damage.crit, 75)] {
                        for &z in arr {
                            let mut pairs = [None; 4];
                            for h in c.lo..=c.hi {
                                for x in t.lo..=t.hi {
                                    let cost = if mv.recoil && z != 0 {
                                        ((x.min(z) * 33 + 50) / 100).max(1)
                                    } else {
                                        0
                                    };
                                    let hp = h.saturating_sub(cost);
                                    let target = x.saturating_sub(z);
                                    let dead = 2 * u8::from(hp == 0) + u8::from(target == 0);
                                    let wider = |actor: usize, a: u8, b: u8| {
                                        if actor / 2 == side {
                                            a.min(b)
                                        } else {
                                            a.max(b)
                                        }
                                    };
                                    let a = e.ax.id[i][hp as usize];
                                    let b = e.ax.id[j][target as usize];
                                    let pair = &mut pairs[dead as usize];
                                    *pair = Some(match *pair {
                                        None => (dead, a, b),
                                        Some((_, p, q)) => (dead, wider(i, p, a), wider(j, q, b)),
                                    });
                                }
                            }
                            let set = pairs.into_iter().flatten().collect::<Vec<_>>();
                            all_four |= set.len() == 4;
                            *expected.entry(set).or_insert(0u16) += w;
                        }
                    }
                    assert_eq!(actual, expected);
                    assert_eq!(actual.values().sum::<u16>(), 38400);
                }
            }
        }
    }
    assert!(all_four);
}

#[test]
fn consecutive_hits_keep_the_friendly_lower_endpoint_until_the_grid_lookup() {
    let mut g = model();
    for d in &mut g.damage {
        d.normal.fill(7);
        d.crit.fill(7);
    }
    let e = Env::new(&g, 1, 6, 1, false).unwrap();
    let target = 2;
    assert_eq!(e.hits.refined, 1 << target);
    let mut h = e.hits.enter(e.ax.decode(e.ax.size - 1));
    // Use a lower endpoint strictly inside a coarse bin. The attacker
    // may itself faint from recoil, since its span includes one HP.
    let start = (16..g.root.hp[target].hi as u8)
        .find(|&x| {
            let bin = e.ax.id[target][(x - 7) as usize];
            e.ax.spans[target][bin as usize].lo < u16::from(x - 7)
        })
        .unwrap();
    h[target] = start;
    for i in 0..2 {
        let a = Cmd((16 * i + target) as u8);
        let table = &e.hits.tables[128 + a.0 as usize];
        let mut rolls = table.outcomes(h[i], h[target]);
        let (mass, _, outcomes) = rolls.next().unwrap();
        assert_eq!(mass, 38400);
        assert!(rolls.next().is_none());
        for &(sub, _) in outcomes {
            let next = (u32::from_le_bytes(h) - sub).to_le_bytes();
            assert_eq!(next[target], start - 7 * (i as u8 + 1));
        }
        h = (u32::from_le_bytes(h) - outcomes[0].0).to_le_bytes();
    }
    assert_eq!(
        e.hits.leave(h)[target],
        e.ax.id[target][usize::from(start - 14)]
    );
}

#[test]
fn grouped_turns_match_each_separate_graph_for_arbitrary_continuations() {
    let g = model();
    for side in 0..2 {
        let e = Env::new(&g, side, 6, 1, false).unwrap();
        let layout = Program::new(&e);
        let mut builder = Builder::new(&e, &layout);
        let mut scratch = Scratch::default();
        let mut groups = Vec::new();
        // Cross a large stride, include KO states, then price the root last.
        let keys = (0..15).map(|i| i * (e.ax.size - 1) / 14);
        builder.build_group(keys, &mut groups);
        for seed in [7, 12] {
            let prev = tape(&e, seed);
            for group in &groups {
                let mut out = group.indices().map(|ix| (ix, [0; 16])).collect::<Vec<_>>();
                let n = group.evaluate(side, &prev, &mut out, &mut scratch, |_, _, _| {});
                assert_eq!(n, out.len());
                for (ix, values) in out {
                    let mut expected = [0; 16];
                    let graph = builder.build(e.ax.decode(ix));
                    graph.evaluate(side, &prev, &mut expected, &mut scratch);
                    assert_eq!(values, expected);
                }
            }
            let (ix, root) = groups.last().unwrap().last();
            assert_eq!(ix, e.ax.size - 1);
            let standalone = builder.build(e.ax.decode(ix));
            for prior in 0..=15 {
                assert_eq!(
                    root.prices(side, &prev, prior),
                    standalone.prices(side, &prev, prior)
                );
            }
        }
    }
}

#[test]
fn guard_history_reuses_only_available_rows_and_prices_failures() {
    let g = model();
    for s in 0..2 {
        let e = Env::new(&g, s, 6, 1, false).unwrap();
        let layout = Program::new(&e);
        let mut builder = Builder::new(&e, &layout);
        let points = tape(&e, 11);
        let prev = box_minima(&e, &points);
        let mut scratch = Scratch::default();
        for m in [5, 6, 9, 10, 7, 11, 13, 14, 15] {
            let hp = std::array::from_fn(|i| {
                if m & (1 << i) != 0 {
                    g.root.hp[i].hi
                } else {
                    0
                }
            });
            let h = std::array::from_fn(|i| e.ax.id[i][hp[i] as usize]);
            let graph = builder.build(h);
            let mut result = [0; 16];
            graph.evaluate(s, &prev, &mut result, &mut scratch);
            let cols = &g.reduced[m][s ^ 1];
            for prior in 0..=15 {
                if prior & m != prior {
                    continue;
                }
                let values = graph.prices(s, &prev, prior as u8);
                let exact = crate::solver::matrix::solve_zero_sum_matrix(
                    &values,
                    values.len() / cols.len(),
                    cols.len(),
                    &mut MatrixScratch::default(),
                )
                .unwrap();
                assert!(f64::from(result[prior]) / f64::from(ONE) <= exact.value + 1e-9);
                let mut b = g.root;
                b.hp = hp.map(Band::point);
                for streak in [1, 3, 6] {
                    b.guard =
                        std::array::from_fn(|i| if prior & (1 << i) != 0 { streak } else { 0 });
                    let rows = e.rows[m]
                        .iter()
                        .filter(|&&row| e.guards(row) & prior as u8 == 0);
                    for (r, prices) in rows.zip(values.chunks_exact(cols.len())) {
                        for (&col, &score) in cols.iter().zip(prices) {
                            let pair = if s == 0 { [*r, col] } else { [col, *r] };
                            let point = g.evaluate(s, b, 0, pair, 0, |child, p| {
                                let bins =
                                    std::array::from_fn(|i| e.ax.id[i][child.hp[i].lo as usize]);
                                let history = guard_mask(child.guard) | e.guards(*r);
                                let k = e.ax.key(bins) * 16 + history as usize + 2;
                                p * f64::from(points[k]) / f64::from(ONE)
                            });
                            assert!(
                                score <= point + 1e-10,
                                "{s} {m} {prior} {streak} {pair:?} {score} {point}"
                            );
                        }
                    }
                }
            }
        }
        assert!(scratch.hits > 0);
    }
}

#[test]
fn repeated_guard_prefix_reserves_the_suffix_even_after_failures() {
    const H: usize = 6;
    for pp in 3..=6 {
        let mut g = model();
        g.moves[1].initial_pp = pp;
        let e = Env::new(&g, 0, H as u8, 1, false).unwrap();
        let row = *e.rows[15].iter().find(|r| r[0].index() == 1).unwrap();
        assert_eq!(e.allowed(row, 1, 1), pp >= 4);
        assert_eq!(e.allowed(row, 1, 3), pp >= 5);
        // The prefix may be followed by the grid on any turn. In the
        // suffix we can only guard on a fresh streak. Enumerate either
        // success or failure for every repeat in the concrete prefix.
        for prefix in 0..=H {
            let mut states = vec![(false, 0), (true, 0)];
            for ply in 0..H {
                let mut next = vec![];
                for (prior, used) in states {
                    next.push((false, used));
                    if !prior || (ply < prefix && e.allowed(row, 1, ply)) {
                        assert!(used < pp);
                        next.push((true, used + 1));
                        if prior {
                            next.push((false, used + 1));
                        }
                    }
                }
                states = next;
            }
        }
    }
}

#[test]
fn last_protect_pays_even_on_failure_at_every_prefix_boundary() {
    const H: usize = 6;
    for pp in 3..=6 {
        let mut g = model();
        g.moves[13].initial_pp = pp;
        let e = Env::new(&g, 1, H as u8, 1, false).unwrap();
        let rows = &e.rows[15];
        let all = rows.iter().copied().find(|&r| e.guards(r) == 12);
        assert_eq!(all.is_some(), pp >= 4);
        let solo = e.rows[11]
            .iter()
            .copied()
            .find(|&r| e.guards(r) == 8)
            .unwrap();
        assert_eq!(e.allowed(solo, 0, 1), pp >= 4);
        assert_eq!(e.allowed(solo, 0, 2), pp >= 5);
        for prefix in 0..=H {
            // Start with a fresh streak or a previous success. Once the
            // grid takes over, the bit means an attempt, even if it failed.
            let mut states = vec![(0, 0), (8, 0)];
            for ply in 0..H {
                let mut next = vec![];
                for (prior, used) in states {
                    next.push((0, used));
                    for &r in rows.iter().filter(|&&r| e.guards(r) & 8 != 0) {
                        let concrete = ply < prefix;
                        let allowed = if concrete {
                            e.allowed(r, prior, ply)
                        } else {
                            prior == 0
                        };
                        if !allowed {
                            continue;
                        }
                        assert!(used < pp);
                        next.push((8, used + 1));
                        if concrete && (prior != 0 || Some(r) == all) {
                            next.push((0, used + 1));
                        }
                    }
                }
                next.sort_unstable();
                next.dedup();
                states = next;
            }
        }
    }
}

#[test]
fn repeated_proofs_obey_move_budgets_and_state_admission() {
    let mut g = model();
    g.moves[1].initial_pp = 2;
    g.moves[0].initial_pp = 5;
    let covered = candidates(&g, 0, 15, 5, false);
    assert!(!covered.is_empty() && covered.iter().all(|r| r[0].index() == 0));
    assert!(candidates(&g, 0, 15, 6, false).is_empty());
    g.moves[1].initial_pp = 3;
    let rows = candidates(&g, 0, 15, 6, false);
    assert!(rows.iter().all(|r| r[0].index() == 1));
    // A slower opponent lets this side guard with exactly three PP.
    g.moves[5].initial_pp = 3;
    g.moves[13].initial_pp = 4;
    let all_guard = |r: &Action| r.iter().all(|a| g.moves[a.index()].guard);
    assert!(candidates(&g, 0, 15, 6, false).iter().any(all_guard));
    assert!(candidates(&g, 1, 15, 6, false).iter().any(all_guard));
    let mut mismatch = g.clone();
    mismatch.turns[1].rank[0] += 1;
    assert!(!supported(&mismatch));
    let mut tie = g.clone();
    for t in &mut tie.turns {
        t.rank[0] = t.rank[8];
    }
    assert!(!supported(&tie));
    g.moves[0].conditional = true;
    assert!(!supported(&g));
}

#[test]
fn prefix_attacks_respect_elapsed_turns_and_reserve_the_guard_suffix() {
    let mut g = model();
    g.moves[0].initial_pp = 3;
    g.moves[1].initial_pp = 3;
    g.moves[4].initial_pp = 6;
    g.moves[5].initial_pp = 2;
    let mut e = Env::new(&g, 0, 6, 1, false).unwrap();
    let suffix = e.rows[15].clone();
    assert!(!suffix.is_empty());
    assert!(suffix.iter().all(|r| r[0].index() == 1));
    e.extend_prefix();
    let short = e.rows[15]
        .iter()
        .find(|r| r[0].index() == 0)
        .copied()
        .unwrap();
    assert!(e.rows[15].iter().all(|r| r[1].index() == 4));
    for ply in 0..6 {
        assert_eq!(e.allowed(short, 0, ply), ply < 3);
    }
    assert!(!e.allowed(suffix[0], 1, 0));
    assert!(e.allowed(suffix[0], 0, 0));
    let mut seen = Vec::new();
    for &r in &e.rows[15] {
        assert!(g.legal[0].contains(&r) && !seen.contains(&r));
        seen.push(r);
    }
}

#[test]
fn full_and_short_sweeps_export_only_certified_legal_rows() {
    let mut g = model();
    g.root.guard = [1, 0, 0, 2];
    let now = Instant::now();
    let solve = |s, n, end| run(&g, s, n, 1, end, now).unwrap();
    let stop = solve(0, 2, now);
    assert_eq!(stop.stats.stop, Some("time"));
    assert!(stop.scores.iter().flatten().all(|&x| x == 0.));
    let mut certs = [0, 1].map(|s| {
        let a = solve(s, 1, now + Duration::from_secs(20));
        let b = solve(s, 3, now + Duration::from_secs(20));
        assert_eq!(a.stats.finished_depth, 6);
        assert_eq!(a.scores, b.scores);
        assert!(a.stats.transitions >= a.scores.len() * g.legal[s ^ 1].len());
        let refined = run(&g, s, 2, 3, now + Duration::from_secs(20), now).unwrap();
        assert_eq!(refined.stats.refinements, 2);
        for (i, row) in a.rows.iter().enumerate() {
            let j = refined.rows.iter().position(|r| r == row).unwrap();
            assert!(a.scores[i]
                .iter()
                .zip(&refined.scores[j])
                .all(|(x, y)| x <= y));
        }
        assert!(a.scores.iter().flatten().any(|&x| x > 0.));
        for &i in &a.rows {
            for &cmd in &g.legal[s][i] {
                if g.moves[cmd.index()].guard {
                    assert_eq!(g.root.guard[cmd.user()], 0)
                }
            }
        }
        a
    });
    crate::solver::sided::verify_pair(&mut certs, g.legal.each_ref().map(|rows| rows.len()))
        .unwrap();
}

// Run against the binary case, including immunity, Last Respects, misses,
// priority and friendly fire. The continuation values deliberately have no
// monotone relationship with HP, turn order, or ally survival.
#[test]
#[ignore = "requires VGC_SUBGAMES_ROOT containing the prepared native input"]
fn native_root_prices_cover_all_replies() {
    let root = std::path::PathBuf::from(std::env::var_os("VGC_SUBGAMES_ROOT").unwrap());
    let ctx = decode_static_context(&std::fs::read(root.join("ctx.bin")).unwrap()).unwrap();
    let state = decode_persistent_state(&std::fs::read(root.join("state.bin")).unwrap()).unwrap();
    let depth = super::super::horizon(&ctx, &state, 16).unwrap();
    let g = Game::compile_with_resources(&ctx, &state, depth);
    let native = [0, 1].map(|s| legal_side_actions(&ctx, &state, s));
    let mut scratch = TurnScratch::new();
    let mut checked = 0;
    for (level, side) in (1..=3).flat_map(|level| [(level, 0), (level, 1)]) {
        let mut e = Env::new(&g, side, 12, level, level > 1).unwrap();
        // This is a single-turn comparison, so all opening actions are eligible.
        e.extend_prefix();
        let program = Program::new(&e);
        let graph = Builder::new(&e, &program).build(e.ax.decode(e.ax.size - 1));
        let prior = guard_mask(g.root.guard);
        let tables = [3, 9, 19].map(|seed| {
            let prev = tape(&e, seed);
            let prices = graph.prices(side, &box_minima(&e, &prev), prior);
            (prev, prices)
        });
        let cols = native[side ^ 1].len();
        let point = tables
            .iter()
            .map(|(prev, _)| {
                reprice::opening_prices(
                    &e,
                    g.root,
                    0,
                    prev,
                    &mut [Default::default()],
                    Instant::now() + Duration::from_secs(10),
                )
            })
            .collect::<Vec<_>>();
        let rows = e.rows[15].iter().filter(|&&r| e.guards(r) & prior == 0);
        for (r, row) in rows.enumerate() {
            let i = g.legal[side].iter().position(|p| p == row).unwrap();
            for j in 0..cols {
                let [a, b] = if side == 0 { [i, j] } else { [j, i] };
                let step = step_battle(&ctx, &state, &native[0][a], &native[1][b], &mut scratch);
                assert_eq!(step.remaining_mass, 0.);
                assert!((step.outcomes.iter().map(|o| o.prob).sum::<f64>() - 1.).abs() < 1e-9);
                for ((prev, prices), corrected) in tables.iter().zip(&point) {
                    let mut expected = 0.;
                    let mut grid_expected = 0.;
                    for o in &step.outcomes {
                        let (v, grid_v) = if let Some(u) = o.terminal {
                            let payoff = 0.5 * (1. + if side == 0 { u } else { -u });
                            (payoff, payoff)
                        } else {
                            let p = |i: usize| &o.state.sides[i / 2].pokemon[i % 2];
                            let h = std::array::from_fn(|i| {
                                assert!(p(i).hp_dist.is_none());
                                e.ax.id[i][p(i).hp as usize]
                            });
                            let streaks = std::array::from_fn(|i| {
                                if h[i] == 0 {
                                    0
                                } else {
                                    p(i).protect_streak
                                }
                            });
                            let value = |history: u8| {
                                let k = e.ax.key(h) * 16 + history as usize + 2;
                                f64::from(prev[k]) / f64::from(ONE)
                            };
                            let observed = guard_mask(streaks);
                            (value(observed), value(observed | e.guards(*row)))
                        };
                        expected += o.prob * v;
                        grid_expected += o.prob * grid_v;
                    }
                    assert!(
                        (corrected[r * cols + j] - expected).abs() <= 1e-9,
                        "level {level} {side} {a} {b} {} vs {expected}",
                        corrected[r * cols + j]
                    );
                    assert!(
                        prices[r * cols + j] <= grid_expected + 1e-9,
                        "level {level} {side} {a} {b} {} > {grid_expected}",
                        prices[r * cols + j]
                    );
                }
                checked += 1;
            }
        }
    }
    assert!(checked > 0);
    eprintln!("checked {checked} candidate / native response pairs");
}

#[test]
fn combine_certificates_by_legal_action_and_reply() {
    let mut cert = Certificate {
        rows: vec![7, 3],
        scores: vec![vec![0.2, 0.9], vec![0.4, 0.6]],
        stats: Stats::default(),
    };
    merge(
        &mut cert,
        vec![3, 9, 7],
        vec![vec![0.3, 0.8], vec![0.9, 0.1], vec![0.3, 0.5]],
    );
    assert_eq!(cert.rows, vec![7, 3, 9]);
    assert_eq!(
        cert.scores,
        vec![vec![0.3, 0.9], vec![0.4, 0.8], vec![0.9, 0.1]]
    );
}

#[test]
fn delayed_two_hits_price_the_actual_compiled_cell_on_both_sides() {
    for side in 0usize..2 {
        let target = 2 * side;
        let second = target ^ 2;
        let first = second ^ 1;
        for follow_up in [11u16, 12] {
            let mut g = model();
            g.root.hp[target] = Band::point(103);
            for mv in &mut g.moves {
                mv.recoil = false;
                mv.num = 0;
                mv.den = 0;
            }
            for t in &mut g.turns {
                for (i, rank) in [
                    (first, 400),
                    (second, 300),
                    (target, 200),
                    (target ^ 1, 100),
                ] {
                    t.rank[4 * i] = rank;
                }
            }
            // Game::address has 13 attack stages and two partner states per command.
            for (k, d) in g.damage.iter_mut().enumerate() {
                let cmd = Cmd(((k / 26) % 64) as u8);
                *d = Default::default();
                if cmd.target() == target && cmd.user() == first {
                    d.normal = [4, 4, 4, 5, 5, 5, 5, 5, 5, 8, 8, 8, 8, 8, 8, 8];
                    d.crit = [8; 16];
                } else if cmd.target() == target && cmd.user() == second {
                    d.normal = [follow_up; 16];
                    d.crit = d.normal;
                }
            }
            let e = Env::new(&g, side, 6, 1, false).unwrap();
            assert_ne!(e.hits.refined & (1 << target), 0);
            let cols = &g.reduced[15][side ^ 1];
            let r = e.rows[15]
                .iter()
                .position(|a| {
                    a[0] == Cmd((16 * target + second) as u8) && g.moves[a[1].index()].guard
                })
                .unwrap();
            let c = cols
                .iter()
                .position(|a| {
                    *a == [
                        Cmd((16 * second + target) as u8),
                        Cmd((16 * first + target) as u8),
                    ]
                })
                .unwrap();
            let mut prev = vec![0; 16 * e.ax.size + 2];
            prev[1] = ONE;
            for ix in 0..e.ax.size {
                let h = e.ax.decode(ix);
                if e.ax.spans[target][usize::from(h[target])].lo >= 87 {
                    prev[16 * ix + 2..16 * ix + 18].fill(ONE);
                }
            }
            let program = Program::new(&e);
            let graph = Builder::new(&e, &program).build(e.ax.decode(e.ax.size - 1));
            let v = graph.prices(side, &prev, 0)[r * cols.len() + c];
            let expected = if follow_up == 11 {
                207 * u64::from(ONE) / 384
            } else {
                (u64::from(ONE) / 3) * 207 / 384
            };
            assert_eq!((v * f64::from(ONE)) as u64, expected);
        }
    }
}

#[test]
#[ignore = "requires VGC_SUBGAMES_ROOT containing the prepared native input"]
fn pressure_covers_an_entire_pair_of_ko_intervals() {
    let root = std::path::PathBuf::from(std::env::var_os("VGC_SUBGAMES_ROOT").unwrap());
    let ctx = decode_static_context(&std::fs::read(root.join("ctx.bin")).unwrap()).unwrap();
    let state = decode_persistent_state(&std::fs::read(root.join("state.bin")).unwrap()).unwrap();
    let depth = super::super::horizon(&ctx, &state, 16).unwrap();
    let mut g = Game::compile_with_resources(&ctx, &state, depth);
    assert!(supported(&g));
    let p = pressure::Pressure::new(&g, 0);
    let mut b = g.root;
    b.hp[0] = Band::default();
    b.hp[2] = Band { lo: 1, hi: 22 };
    b.hp[3] = Band { lo: 1, hi: 36 };
    // The same mix covers every streak and every HP point in the box.
    for (hp, count) in [(30, 23), (31, 115), (37, 368)] {
        b.hp[1].lo = hp;
        let witness = p.witness(b, 3).unwrap();
        let expected = f64::from(count) / f64::from(384 + count);
        b.guard = [0, 1, 0, 0];
        let bound = f64::from(p.score(b, 3)) / f64::from(ONE);
        assert!(
            bound <= expected && expected - bound < 4e-9,
            "{hp} {bound} {expected}"
        );
        assert_eq!(
            witness.commands(),
            [(Cmd(26), Cmd(19), 1), (Cmd(19), Cmd(26), 1)]
        );
        assert!((f64::from(witness.weight) / f64::from(ONE) - (1. - expected)).abs() < 4e-9);
        b.guard = [0; 4];
        let live = f64::from(p.score(b, 3)) / f64::from(ONE);
        let upper = match hp {
            30 => 0.056631625224,
            31 => 0.238920662331,
            _ => 3243. / 5569.,
        };
        eprintln!("H={hp} rule={live}, basic={bound}");
        assert!(live >= bound && live <= upper && upper - live < 1e-8);
        b.guard = [0, 1, 4, 6];
        assert_eq!(witness.weight, p.witness(b, 3).unwrap().weight);
    }
    // Eight remaining uses of Last Respects can all be blocked.
    // Shadow Sneak can still KO the 36 HP target on a critical roll.
    b.hp[1].lo = 30;
    g.moves[4].initial_pp = 11;
    let limited = pressure::Pressure::new(&g, 0);
    let v = limited.score(b, 3);
    assert!(0 < v && v < ONE / 384);
    let policy = limited.witness(b, 3).unwrap();
    assert!(policy
        .commands()
        .iter()
        .all(|(a, f, _)| a.index() == 6 && f.index() == 6));
}
