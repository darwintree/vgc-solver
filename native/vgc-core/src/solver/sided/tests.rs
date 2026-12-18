use super::*;
use crate::context::{fnv1a_id, GameType, MoveSpec, MoveTargetType, StaticPokemonData};
use crate::solver::protect::tests_support::{make_ctx, make_state, poke, tackle};

fn hit(name: &[u8], damage: u16, pp: u8) -> MoveSpec {
    MoveSpec {
        id_hash: fnv1a_id(name),
        target: MoveTargetType::AllAdjacentFoes,
        fixed_damage_kind: 2,
        fixed_damage_value: damage,
        pp,
        ..tackle()
    }
}

fn mon(hp: u16, speed: u16, moves: Vec<MoveSpec>) -> StaticPokemonData {
    let mut p = poke(moves);
    p.max_hp = hp;
    p.stats.spe = speed;
    p
}

fn check_cells(
    ctx: &StaticContext,
    depth: u8,
    factored: bool,
    continuation: impl Fn(&State) -> Option<f64>,
) {
    let s = make_state(ctx);
    let mut scratch = TurnScratch::new();
    for side in 0..2 {
        let sign = if side == 0 { 1.0 } else { -1.0 };
        let own = legal_side_actions(ctx, &s, side);
        let replies = legal_side_actions(ctx, &s, 1 - side);
        let cert = certify(ctx, &s, side, depth, Duration::from_secs(10)).unwrap();
        assert_eq!(cert.stats.stop, None);
        assert_eq!(cert.stats.factored, factored);
        assert!(!cert.rows.is_empty());
        assert_eq!(cert.rows.len(), cert.scores.len());
        if depth > 1 {
            let mut rows = cert.rows.clone();
            rows.sort_unstable();
            assert_eq!(rows, [0, 1]);
        }
        let mut positive = false;
        for (&i, scores) in cert.rows.iter().zip(&cert.scores) {
            assert_eq!(scores.len(), replies.len());
            for (j, reply) in replies.iter().enumerate() {
                let (a, b) = if side == 0 {
                    (&own[i], reply)
                } else {
                    (reply, &own[i])
                };
                let step = step_battle(ctx, &s, a, b, &mut scratch);
                assert_eq!(step.remaining_mass, 0.0);
                let mut expected = 0.0;
                for o in step.outcomes {
                    if let Some(v) = o.terminal.or_else(|| continuation(&o.state)) {
                        expected += o.prob * (1.0 + sign * v) / 2.0;
                    }
                }
                positive |= expected > 0.0;
                let score = scores[j];
                assert!(
                    (0.0..=expected).contains(&score) && expected - score < 1e-9,
                    "side {side}, depth {depth}, cell ({i}, {j}): {score} vs {expected}"
                );
            }
        }
        assert!(positive);
    }
}

#[test]
fn adaptive_certificates_enclose_each_two_turn_native_cell() {
    // Each member can aim at a foe or an ally. A miss preserves both
    // commands, while an early KO can redirect the partner's attack.
    let mut attack = hit(b"aim", 12, 2);
    attack.target = MoveTargetType::Normal;
    attack.accuracy = 80;
    let attacker = |speed| mon(12, speed, vec![attack.clone()]);
    let ctx = make_ctx(
        GameType::Doubles,
        vec![attacker(140), attacker(110)],
        vec![attacker(130), attacker(120)],
    );
    let s = make_state(&ctx);
    let mut scratch = TurnScratch::new();
    let mut lp = MatrixScratch::default();
    for side in 0..2 {
        let own = legal_side_actions(&ctx, &s, side);
        let replies = legal_side_actions(&ctx, &s, 1 - side);
        let cert = general::run(
            &ctx,
            &s,
            side,
            2,
            Duration::from_secs(10),
            Instant::now(),
            true,
            Schedule::Adaptive,
        );
        assert_eq!(cert.stats.finished_depth, 2);
        assert!(cert.stats.values > 0);
        let mut positive = false;
        for (&i, scores) in cert.rows.iter().zip(&cert.scores) {
            assert_eq!(scores.len(), replies.len());
            for (reply, &score) in replies.iter().zip(scores) {
                let (a, b) = if side == 0 {
                    (&own[i], reply)
                } else {
                    (reply, &own[i])
                };
                let step = step_battle(&ctx, &s, a, b, &mut scratch);
                let mut expected = 0.;
                let gain = |u: f64| {
                    if side == 0 {
                        (1. + u) * 0.5
                    } else {
                        (1. - u) * 0.5
                    }
                };
                for o in step.outcomes {
                    if let Some(u) = o.terminal {
                        expected += gain(u) * o.prob;
                        continue;
                    }
                    let rows = legal_side_actions(&ctx, &o.state, side);
                    let cols = legal_side_actions(&ctx, &o.state, 1 - side);
                    let mut payoffs = Vec::new();
                    for x in &rows {
                        for y in &cols {
                            let (u, v) = if side == 0 { (x, y) } else { (y, x) };
                            let turn = step_battle(&ctx, &o.state, u, v, &mut scratch);
                            payoffs.push(
                                turn.outcomes
                                    .iter()
                                    .map(|e| e.prob * e.terminal.map(gain).unwrap_or(0.))
                                    .sum::<f64>(),
                            );
                        }
                    }
                    expected += o.prob
                        * solve_zero_sum_matrix(&payoffs, rows.len(), cols.len(), &mut lp)
                            .unwrap()
                            .value;
                }
                assert!(
                    score >= 0. && score <= expected + 1e-12,
                    "{side} {i}: {score} > {expected}"
                );
                positive |= score > 0.;
            }
        }
        assert!(positive);
    }
    let empty = certify(&ctx, &s, 0, 4, Duration::ZERO).unwrap();
    assert!(empty.stats.adaptive);
    assert_eq!(empty.stats.stop, Some("time"));
    assert_eq!(empty.stats.transitions, 0);
    assert!(empty.scores.iter().flatten().all(|x| *x == 0.));
}

#[test]
fn focus_fire_charges_the_unfinished_protect_chain_to_the_proposer() {
    use crate::solver::protect::tests_support::protect;

    let strike = |damage, priority| {
        let mut m = hit(b"aim", damage, 16);
        m.target = MoveTargetType::Normal;
        m.flags |= crate::context::move_flag::PROTECTABLE;
        m.priority = priority;
        m
    };
    let mut guard = protect();
    guard.priority = 4;
    guard.target = MoveTargetType::SelfTarget;
    let weak = strike(1, 0);
    let ctx = make_ctx(
        GameType::Doubles,
        vec![
            mon(10, 140, vec![strike(10, 1)]),
            mon(10, 130, vec![weak.clone()]),
        ],
        vec![
            mon(10, 120, vec![weak.clone()]),
            mon(10, 110, vec![weak, guard]),
        ],
    );
    let s = make_state(&ctx);
    let own = legal_side_actions(&ctx, &s, 0);
    let replies = legal_side_actions(&ctx, &s, 1);
    let cert = general::run(
        &ctx,
        &s,
        0,
        4,
        Duration::from_secs(10),
        Instant::now(),
        true,
        Schedule::Adaptive,
    );
    assert!(cert.stats.finishing_calls > 0);
    let focus = cert
        .rows
        .iter()
        .position(|&i| {
            own[i].iter().all(|a| {
                matches!(
                    a,
                    SlotAction::Move {
                        target_side: Some(1),
                        target_slot: Some(0),
                        ..
                    }
                )
            })
        })
        .unwrap();
    let guard = replies
        .iter()
        .position(|r| matches!(r[1], SlotAction::Move { move_index: 1, .. }))
        .unwrap();
    // The unprotected foe is knocked out. The survivor can only delay
    // the priority KO by guarding on all three remaining turns.
    let expected = 1. - 1. / (3. * 9. * 27.);
    let score = cert.scores[focus][guard];
    assert!(
        score <= expected && expected - score < 1e-8,
        "{score} vs {expected}"
    );
}

#[test]
fn depth_one_counts_only_terminal_mass_against_every_native_reply() {
    // Both enemy slots and the ally are legal targets. Misses leave unresolved mass.
    let mut attack = hit(b"strike", 10, 2);
    attack.target = MoveTargetType::Normal;
    attack.accuracy = 50;
    let attacker = |speed| mon(10, speed, vec![attack.clone()]);
    let ctx = make_ctx(
        GameType::Doubles,
        vec![attacker(140), attacker(110)],
        vec![attacker(130), attacker(120)],
    );
    check_cells(&ctx, 1, true, |_| None);
}

fn two_turn_game() -> StaticContext {
    // Each side deals 10 + 2 + 6 + 6 to both foes over two turns. Spending
    // the fast hit first leaves only the negative-priority finisher on turn two.
    let team = |speed| {
        let mut slow = hit(b"slow", 2, 1);
        slow.priority = -1;
        vec![
            mon(23, speed, vec![hit(b"fast", 10, 1), slow]),
            mon(23, speed - 1, vec![hit(b"steady", 6, 2)]),
        ]
    };
    let mut other = team(120);
    other.reverse(); // The exhausted move belongs to a different slot on each side.
    make_ctx(GameType::Doubles, team(140), other)
}

#[test]
fn last_pp_forces_the_native_finish_with_and_without_templates() {
    let ctx = two_turn_game();
    // At depth three the two available PP cannot rule out Struggle, even
    // though the full native game always ends on turn two.
    for (depth, factored) in [(2, true), (3, false)] {
        check_cells(&ctx, depth, factored, |s| {
            let a = legal_side_actions(&ctx, s, 0);
            let b = legal_side_actions(&ctx, s, 1);
            assert_eq!((a.len(), b.len()), (1, 1));
            let step = step_battle(&ctx, s, &a[0], &b[0], &mut TurnScratch::new());
            assert_eq!(step.outcomes.len(), 1);
            assert_eq!(step.outcomes[0].prob, 1.0);
            Some(step.outcomes[0].terminal.expect("forced finish"))
        });
    }
}

#[test]
fn zero_budget_keeps_every_reply_at_zero() {
    let ctx = two_turn_game();
    let s = make_state(&ctx);
    let cert = certify(&ctx, &s, 0, 2, Duration::ZERO).unwrap();
    assert_eq!(cert.stats.stop, Some("time"));
    assert_eq!(cert.stats.transitions, 0);
    assert_eq!(cert.scores, vec![vec![0.0; 2]; 2]);
}

#[test]
fn guarantee_checks_the_worst_column_after_mixing() {
    let mut lp = MatrixScratch::new();
    assert_eq!(guarantee(&[0.75, 0.25, 1.0], 3, &mut lp), 0.25);
    // The first two columns cap the payoff at min(p, (1-p)/2).
    let score = guarantee(&[1.0, 0.0, 1.0, 0.0, 0.5, 1.0], 3, &mut lp);
    let exact = 1.0 / 3.0;
    assert!(score <= exact && exact - score < 1e-9, "{score}");
}

// The same position can be encoded with either side as the slower player.
// All four have the same species. The priority hit covers just one foe.
#[test]
fn recognizes_threats_under_side_slot_and_move_permutations() {
    use crate::solver::protect::tests_support::protect;
    for permutation in 0..16 {
        let side = permutation & 1;
        let priority = (permutation >> 1) & 1;
        let exposed = (permutation >> 2) & 1;
        let reverse = permutation & 8 != 0;
        let combatant = |hp, speed, quick| {
            let mut attack = if quick {
                hit(b"fast", 10, 8)
            } else {
                hit(b"normal", 22, 8)
            };
            attack.priority = i8::from(quick);
            attack.target = MoveTargetType::Normal;
            let mut moves = vec![attack, protect()];
            if reverse {
                moves.reverse()
            }
            mon(hp, speed, moves)
        };
        let mut slow = vec![combatant(12, 70, true), combatant(12, 60, false)];
        let mut fast = vec![combatant(9, 130, false), combatant(20, 140, false)];
        slow.swap(0, priority);
        fast.swap(0, exposed);
        if side == 1 {
            std::mem::swap(&mut slow, &mut fast)
        }
        let ctx = make_ctx(GameType::Doubles, slow, fast);
        let s = make_state(&ctx);
        let policy = Policy::new(&ctx, &s, side);
        assert!(policy.is_race());
        let actions = legal_side_actions(&ctx, &s, side);
        let selected = policy.candidates(&s, &actions, true);
        assert!(selected.iter().any(|&k|{
            let a=&actions[k];
            matches!(a[priority],SlotAction::Move{move_index,target_side:Some(t),target_slot:Some(j),..}
                if move_index==i8::from(reverse) && t as usize==1-side && j as usize==exposed)
            && matches!(a[1-priority],SlotAction::Move{move_index,..} if move_index==i8::from(!reverse))
        }));
        // A weakened survivor now also falls to priority. Protect it,
        // and remove the priority attacker with its faster partner.
        let mut after = s.clone();
        after.sides[1 - side].pokemon[1 - exposed].hp = 8;
        let policy = Policy::new(&ctx, &s, 1 - side);
        let actions = legal_side_actions(&ctx, &after, 1 - side);
        let selected = policy.candidates(&after, &actions, false);
        assert!(selected.iter().any(|&k|{
            let a=&actions[k];
            matches!(a[exposed],SlotAction::Move{move_index,target_side:Some(t),target_slot:Some(i),..}
                if move_index==i8::from(reverse) && t as usize==side && i as usize==priority)
            && matches!(a[1-exposed],SlotAction::Move{move_index,..} if move_index==i8::from(!reverse))
        }));
    }
}

// Exercise both players' two slots, including simultaneous and repeated
// protection. Compare actual PP, probability and the whole successor state.
#[test]
fn cached_turn_keys_preserve_native_distributions() {
    use crate::solver::protect::tests_support::protect;
    let actor = |speed| {
        let mut guard = protect();
        guard.priority = 4;
        guard.target = MoveTargetType::SelfTarget;
        mon(50, speed, vec![hit(b"wave", 9, 8), guard])
    };
    let ctx = make_ctx(
        GameType::Doubles,
        vec![actor(120), actor(100)],
        vec![actor(110), actor(90)],
    );
    let mut s = make_state(&ctx);
    assert!(admission::can_factor(&ctx, &s, 4) && TurnCache::supported(&ctx));
    let mut cache = TurnCache::default();
    let mut seen = FxHashMap::default();
    let mut scratch = TurnScratch::new();
    let mut reused = 0;
    for mask in 0u8..16 {
        for (i, p) in s.sides.iter_mut().flat_map(|t| &mut t.pokemon).enumerate() {
            p.protect_streak = if mask & (1 << i) == 0 { 0 } else { i as u8 + 1 };
        }
        let a = legal_side_actions(&ctx, &s, 0);
        let b = legal_side_actions(&ctx, &s, 1);
        let keys = cache.keys(&ctx, &s, 0, &a, &b).unwrap();
        for (i, own) in a.iter().enumerate() {
            for (j, reply) in b.iter().enumerate() {
                let result = step_battle(&ctx, &s, own, reply, &mut scratch);
                assert_eq!(result.remaining_mass, 0.);
                let mut distribution = FxHashMap::default();
                for o in result.outcomes {
                    let mut successor = o.state;
                    successor.canonicalize_in_place(&ctx);
                    *distribution.entry(successor).or_insert(0.) += o.prob;
                }
                if let Some(previous) = seen.insert(keys.key(i, j), distribution.clone()) {
                    assert_eq!(previous, distribution);
                    reused += 1;
                }
            }
        }
    }
    assert!(reused > 0);
    // One attack option and two distinct histories for guarding in each slot.
    assert_eq!(seen.len(), 3usize.pow(4));
}

#[test]
fn turn_cache_distinguishes_hp_and_rejects_indirect_moves() {
    let mut ctx = two_turn_game();
    let mut s = make_state(&ctx);
    let a = legal_side_actions(&ctx, &s, 0);
    let b = legal_side_actions(&ctx, &s, 1);
    let mut cache = TurnCache::default();
    let key = cache.keys(&ctx, &s, 0, &a, &b).unwrap().key(0, 0);
    cache.insert(key, Span { start: 3, len: 4 });
    assert_eq!(cache.get(key).unwrap().start, 3);
    s.sides[1].pokemon[0].hp -= 1;
    let other = cache.keys(&ctx, &s, 0, &a, &b).unwrap().key(0, 0);
    assert!(cache.get(other).is_none());
    ctx.sides[0].team[0].moves[0].special_kind = crate::context::MoveSpecialKind::Instruct;
    assert!(!TurnCache::supported(&ctx));
}

#[test]
fn response_envelope_preserves_all_worst_scores_with_pp_costs() {
    // Build an envelope incrementally. Each row can spend a different
    // amount on the way to the same successor, so compare both costs.
    let edges = [
        Edge {
            next: WIN,
            spent: 0,
            prob: 0.5,
        },
        Edge {
            next: FIRST,
            spent: 0,
            prob: 0.5,
        },
        Edge {
            next: FIRST,
            spent: 1,
            prob: 0.5,
        },
        Edge {
            next: FIRST,
            spent: 0,
            prob: 0.25,
        },
    ];
    let variants = [
        (0, [0, 0]),
        (1, [3, 2]),
        (0, [1, 0]),
        (0, [3, 1]),
        (0, [1, 2]),
        (1, [2, 3]),
    ];
    let mut table = Table {
        rows: vec![0, 1],
        own: vec![0, 0],
        replies: vec![],
        cells: vec![],
    };
    for (mask, pair) in variants {
        table.cells.extend(pair.map(|i| Span { start: i, len: 1 }));
        table.reduce_reply(&edges, mask);
    }
    for mask in [0, 1] {
        for x in [0., 0.25, 0.75, 1.] {
            for y in [0., 0.5, 1.] {
                let value = |i: usize| {
                    let e = edges[i];
                    if e.next == WIN {
                        e.prob
                    } else {
                        e.prob * [x, y][e.spent as usize]
                    }
                };
                for p in [0., 0.125, 0.5, 1.] {
                    let score =
                        |i: u32, j: u32| p * value(i as usize) + (1. - p) * value(j as usize);
                    let expected = variants
                        .iter()
                        .filter(|(m, _)| *m == mask)
                        .map(|(_, v)| score(v[0], v[1]))
                        .fold(1., f64::min);
                    let actual = table
                        .replies
                        .iter()
                        .zip(table.cells.chunks_exact(2))
                        .filter(|(&m, _)| m == mask)
                        .map(|(_, v)| score(v[0].start, v[1].start))
                        .fold(1., f64::min);
                    assert_eq!(actual, expected);
                }
            }
        }
    }
}
