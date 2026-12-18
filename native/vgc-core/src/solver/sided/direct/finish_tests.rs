//! Check the same attacking row against every native reply. Only successful
//! Protects can carry a nonterminal score into the next turn.
use super::{
    finish::{finish, Finish},
    model::*,
};
use crate::{
    abi::{decode_persistent_state, decode_static_context},
    context::{move_flag, GameType, MoveSpec, MoveSpecialKind, MoveTargetType, StaticContext},
    engine::legal_side_actions,
    solver::protect::tests_support::{make_ctx, make_state, poke, protect, tackle},
    state::{PersistentState, SlotAction},
};

const DEPTH: u8 = 7;
const LAST: usize = DEPTH as usize - 1;
const EPS: f64 = 1e-11;

struct Replay {
    ctx: StaticContext,
    root: PersistentState,
    g: Game,
    finish: Finish,
}

fn board(hp: [u16; 4]) -> Board {
    Board {
        hp: hp.map(Band::point),
        ..Board::default()
    }
}

impl Replay {
    fn new(edit: impl FnOnce(&mut StaticContext)) -> Self {
        let mut ctx = decode_static_context(include_bytes!(
            "../../../../tests/fixtures/2699726408_r2/ctx.bin"
        ))
        .unwrap();
        let root = decode_persistent_state(include_bytes!(
            "../../../../tests/fixtures/2699726408_r2/state.bin"
        ))
        .unwrap();
        // Even spending the same move every turn leaves it selectable at LAST.
        for p in root.sides.iter().flat_map(|s| &s.pokemon) {
            assert!(p.pp[..p.pp_len as usize].iter().all(|&pp| pp >= DEPTH));
        }
        edit(&mut ctx);
        Self::compile(ctx, root)
    }

    fn compile(ctx: StaticContext, root: PersistentState) -> Self {
        let g = Game::compile(&ctx, &root, DEPTH);
        let finish = Finish::new(&g);
        Self {
            ctx,
            root,
            g,
            finish,
        }
    }

    fn custom(ctx: StaticContext) -> Self {
        let root = make_state(&ctx);
        Self::compile(ctx, root)
    }

    // Generate the actual choices independently of Game::reduced. In particular,
    // retain both the attempted empty ally target and the empty foe target.
    fn legal(&self, b: Board, ply: usize) -> [Vec<Action>; 2] {
        let mut s = self.root.clone();
        for (i, p) in s.sides.iter_mut().flat_map(|s| &mut s.pokemon).enumerate() {
            p.hp = b.hp[i].hi;
            p.fainted = p.hp == 0;
            p.active_turns = p.active_turns.saturating_add(ply as u8);
            p.protect_streak = b.guard[i];
            p.boosts[0] = b.attack[i];
        }
        std::array::from_fn(|side| {
            legal_side_actions(&self.ctx, &s, side)
                .into_iter()
                .map(|commands| {
                    let mut row = [PASS; 2];
                    for cmd in commands {
                        match cmd {
                            SlotAction::Pass { .. } => {}
                            SlotAction::Move {
                                slot,
                                move_index,
                                target_side,
                                target_slot,
                                mega: false,
                            } if move_index >= 0 => {
                                let user = 2 * side as u8 + slot;
                                let target = target_side
                                    .zip(target_slot)
                                    .map_or(user, |(s, k)| 2 * s + k);
                                row[slot as usize] = Cmd(16 * user + 4 * move_index as u8 + target);
                            }
                            _ => panic!("unexpected command {cmd:?}"),
                        }
                    }
                    row
                })
                .collect()
        })
    }

    fn check(&self, b: Board, ply: usize, side: usize) -> f64 {
        let bound = self.finish.score(&self.g, b, ply, side);
        assert!((0.0..=1.0).contains(&bound));
        let enemies = b.mask() & (3 << (2 * (side ^ 1)));
        assert!(enemies.is_power_of_two());
        let foe = enemies.trailing_zeros() as usize;
        let legal = self.legal(b, ply);
        let replies = &legal[side ^ 1];
        assert!(!replies.is_empty());
        let mut next = None;
        let mut failures = Vec::new();
        'rows: for &row in &legal[side] {
            if row.iter().any(|&c| c != PASS && c.target() != foe) {
                continue;
            }
            for &reply in replies {
                let pair = if side == 0 {
                    [row, reply]
                } else {
                    [reply, row]
                };
                let score = self.g.evaluate(side, b, ply, pair, 0, |child, p| {
                    if child.guard[foe] == 0 || ply == LAST {
                        return 0.;
                    }
                    // All attacks were blocked. Check this common continuation
                    // once, recursively, using the board produced by the turn.
                    let (after, value) =
                        *next.get_or_insert_with(|| (child, self.check(child, ply + 1, side)));
                    assert_eq!(after, child);
                    p * value
                });
                assert!(score.is_finite());
                if score + EPS < bound {
                    failures.push((row, reply, score));
                    continue 'rows;
                }
            }
            return bound;
        }
        panic!("side {side}, ply {ply}, {b:?}, bound {bound}, refutations {failures:?}");
    }
}

#[test]
fn protect_success_spends_a_turn_and_only_failure_scores_at_the_horizon() {
    let r = Replay::new(|_| {});
    // Aqua Jet KOs even after terrain healing. Shadow Sneak cannot KO the fish.
    let mut b = board([0, r.g.max[1], 0, 1]);
    for (ply, streak, expected) in [
        (LAST, 0, 0.),
        (LAST, 1, 2. / 3.),
        (LAST, 6, 728. / 729.),
        (LAST - 1, 0, 2. / 3.),
        (LAST - 2, 0, 26. / 27.),
    ] {
        b.guard[3] = streak;
        let score = r.check(b, ply, 0);
        assert!(
            (score - expected).abs() < EPS,
            "ply {ply}, streak {streak}, {score}"
        );
    }
    assert_eq!(finish(&r.g, b, LAST + 1, 0), 0.);
}

#[test]
fn sucker_punch_and_an_ordinary_hit_must_not_trade_replies() {
    let r = Replay::new(|ctx| {
        ctx.sides[0].team[0].stats.spe = ctx.sides[1].team[1].stats.spe + 1;
    });
    let mut b = board([1, 0, 0, 1]);
    b.guard[3] = 1;
    // Sucker Punch beats Shadow Sneak, but fails against Swords Dance
    // and even a failed Protect. An ordinary attack loses to Shadow Sneak.
    let [ours, replies] = r.legal(b, LAST);
    let score = |row, reply| r.g.evaluate(0, b, LAST, [row, reply], 0, |_, _| 0.);
    for &reply in &replies {
        assert!(ours.iter().any(|&row| score(row, reply) >= 2. / 3. - EPS));
    }
    for row in ours {
        assert!(replies.iter().any(|&reply| score(row, reply) == 0.));
    }
    assert_eq!(r.check(b, LAST, 0), 0.);
}

#[test]
fn two_attackers_cover_a_lost_partner_and_combine_sublethal_hits() {
    let r = Replay::new(|_| {});
    // With Grassy Glide still fast, either attacker may be knocked out first.
    assert_eq!(r.check(board([1, 0, 1, 0]), 4, 0), 0.);
    assert_eq!(r.check(board([0, 1, 1, 0]), 4, 0), 0.);
    assert_eq!(r.check(board([1, 1, 1, 0]), 4, 0), 1.);

    // After terrain expires both priority moves precede all replies, including
    // attacks aimed at the empty ally. Straddle the guaranteed combined KO.
    let mut b = board([1, 1, 1, 0]);
    let minimum = |slot: u8, move_index: u8| {
        let cmd = Cmd(16 * slot + 4 * move_index + 2);
        let d = r.g.damage(&r.g.turns[LAST], &b, cmd);
        d.normal[0].min(d.crit[0])
    };
    let hp = minimum(0, 1) + minimum(1, 2); // Sucker Punch + Aqua Jet
    b.hp[2] = Band::point(hp);
    assert_eq!(r.check(b, LAST, 0), 1.);
    b.hp[2] = Band::point(hp + 1);
    let partial = r.check(b, LAST, 0);
    assert!(partial > 0. && partial < 1.);
}

#[test]
fn last_respects_uses_the_partner_state_at_the_time_of_the_hit() {
    let r = Replay::new(|ctx| {
        // The fish moves before Rillaboom. Keep the partner's damage small
        // enough that a normal hit from each attacker can still fall short.
        ctx.sides[0].team[1].stats.spe = ctx.sides[1].team[0].stats.spe + 1;
        ctx.sides[0].team[0].stats.atk /= 4;
    });
    let mut b = board([0, 1, 95, 0]);
    assert_eq!(r.check(b, LAST, 0), 1.);
    b.hp[0] = Band::point(r.g.orb[0] + 1);
    let paired = r.check(b, LAST, 0);
    assert!(paired > 0. && paired < 1., "{paired}");
}

#[test]
fn tied_priority_attacks_and_three_way_speed_ties() {
    let r = Replay::new(|ctx| {
        let speed = ctx.sides[1].team[0].stats.spe;
        for mon in &mut ctx.sides[0].team {
            mon.stats.spe = speed;
        }
    });
    for hp in [[1, 0, 1, 0], [0, 1, 1, 0]] {
        assert!((r.check(board(hp), 4, 0) - 0.5).abs() < EPS);
    }
    let mut b = board([0, 1, 1, 1]);
    b.guard[1] = 2;
    assert!(r.check(b, 4, 1) > 0.);
}

#[test]
fn accuracy_and_protect_failure_both_limit_the_same_hit() {
    let r = Replay::new(|_| {});
    let mut b = board([75, 0, r.g.max[2], 0]);
    b.hp[0].lo = 70;
    b.hp[2].lo -= 10;
    b.guard[0] = 2;
    // Only High Horsepower KOs on every normal roll. It can still miss.
    let score = r.check(b, LAST, 1);
    assert!((score - 0.95 * 8. / 9.).abs() < EPS, "{score}");

    // One extra turn with Grassy Terrain lets the first Protect heal
    // Kingambit above the minimum High Horsepower roll.
    let high_horsepower = Cmd(2 * 16 + 2 * 4);
    let d = r.g.damage(&r.g.turns[LAST], &b, high_horsepower);
    b.hp[0] = Band::point(d.normal[0]);
    b.guard[0] = 0;
    let dry = r.check(b, LAST - 1, 1);
    let grassy = r.check(b, LAST - 2, 1);
    assert!(grassy > 0. && grassy < dry, "{grassy} vs {dry}");
}

#[test]
fn bitter_blade_can_heal_out_of_normal_ko_range() {
    // Raise physical defense so a successful drain changes the KO threshold.
    // Kingambit can survive a normal Bitter Blade but risks a critical hit.
    let r = Replay::new(|ctx| ctx.sides[1].team[1].stats.def = 225);
    let mut b = board([r.g.max[0], 0, 0, 80]);
    b.hp[0].lo -= 10;
    b.hp[3].lo = 70;
    b.guard[3] = 2;
    let score = r.check(b, LAST, 0);
    assert!(score > 0. && score <= 1. / 24. + EPS, "{score}");
}

#[test]
fn hp_bands_have_a_common_attacking_row_for_each_lone_opponent() {
    let r = Replay::new(|_| {});
    // The wide bands cross the Life Orb, Wave Crash and Wood Hammer recoil
    // thresholds. In the last case the fish always survives Shadow Sneak.
    for (foe, lo, hi) in [
        (0, [115, 0, 1, 1], [125, 0, 88, 29]),
        (1, [0, 105, 1, 1], [0, 117, 175, 20]),
        (2, [1, 1, 85, 0], [158, 117, 95, 0]),
        (3, [1, 165, 0, 20], [158, 195, 0, 29]),
    ] {
        let mut b = board(hi);
        for (band, low) in b.hp.iter_mut().zip(lo) {
            band.lo = low;
        }
        for ply in [1, 4, LAST] {
            if foe != 2 {
                b.guard[foe] = u8::from(ply != 1);
            }
            if foe < 2 {
                b.attack[3] = (2 * ply).min(6) as i8;
            }
            let score = r.check(b, ply, 1 - foe / 2);
            assert!(score > 0., "foe {foe}, ply {ply}, {b:?}");
        }
    }
}

fn strike(priority: i8, accuracy: u8) -> MoveSpec {
    MoveSpec {
        priority,
        accuracy,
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

fn position(a: Vec<MoveSpec>, b: Vec<MoveSpec>, foe: Vec<MoveSpec>) -> StaticContext {
    make_ctx(
        GameType::Doubles,
        vec![poke(a), poke(b)],
        vec![poke(foe), poke(vec![strike(0, 100)])],
    )
}

#[test]
fn one_reply_must_choose_its_target_before_both_accuracy_rolls() {
    let ctx = position(
        vec![strike(0, 70)],
        vec![strike(0, 80)],
        vec![strike(1, 60)],
    );
    let r = Replay::custom(ctx);
    // Hit the more accurate attacker: if that fails, both get to try.
    let score = r.check(board([1, 1, 1, 0]), LAST, 0);
    let expected = 0.6 * 0.7 + 0.4 * (1. - 0.3 * 0.2);
    assert!((score - expected).abs() < EPS, "{score}");
}

#[test]
fn two_fast_attacks_count_only_the_roll_pairs_that_reach_the_threshold() {
    let ctx = position(
        vec![strike(2, 80)],
        vec![strike(1, 90)],
        vec![strike(0, 100)],
    );
    let r = Replay::custom(ctx);
    let mut b = board([1, 1, 1, 0]);
    let row = [Cmd(2), Cmd(18)];
    let d = r.g.damage(&r.g.turns[LAST], &b, row[0]);
    let hp = 2 * d.normal[0] + 1;
    assert!(d.crit[15] < hp && hp <= r.g.max[2]);
    b.hp[2] = Band::point(hp);
    let score = r.check(b, LAST, 0);
    let exact =
        r.g.evaluate(0, b, LAST, [row, [Cmd(32), PASS]], 0, |_, _| 0.);
    assert!(score > 0. && score < 0.8 * 0.9);
    assert!((score - exact).abs() < EPS, "{score} vs {exact}");
}

#[test]
fn a_drain_between_hits_can_restore_hp_even_from_a_full_start() {
    let drain = MoveSpec {
        drain_num: 1,
        drain_den: 2,
        ..strike(1, 100)
    };
    let mut ctx = position(vec![strike(2, 100)], vec![strike(0, 100)], vec![drain]);
    ctx.sides[1].team[0].max_hp = 100;
    let r = Replay::custom(ctx);
    let b = board([200, 200, 100, 0]);
    let d = r.g.damage(&r.g.turns[LAST], &b, Cmd(2));
    assert!(2 * d.normal[0] >= b.hp[2].hi && d.crit[15] < b.hp[2].hi);
    let score = r.check(b, LAST, 0);
    assert!(score > 0. && score < 1., "{score}");
}

#[test]
fn either_side_can_drain_from_a_partner_that_has_just_healed() {
    use crate::context::{fnv1a_id, ItemArchetype};
    let drain = MoveSpec {
        drain_num: 1,
        drain_den: 2,
        ..strike(0, 100)
    };
    for tied in [false, true] {
        for side in 0..2 {
            let mut ctx = position(
                vec![drain.clone()],
                vec![strike(0, 100)],
                vec![drain.clone()],
            );
            let [a, b] = &mut ctx.sides[0].team[..] else {
                unreachable!()
            };
            a.stats.def = 40;
            a.stats.spe = if tied { 100 } else { 110 };
            b.stats.def = 240;
            b.stats.spe = 90;
            b.item_spec.id_hash = fnv1a_id(b"lifeorb");
            b.item_spec.archetype = ItemArchetype::LifeOrb;
            ctx.sides[1].team[0].stats.atk = 60;
            ctx.sides.swap(0, side);
            let mut root = make_state(&ctx);
            root.sides[side].pokemon[1].item_active = true;
            for (s, hp) in [(side, [1, 39]), (side ^ 1, [174, 1])] {
                for (p, h) in root.sides[s].pokemon.iter_mut().zip(hp) {
                    p.hp = h;
                }
            }
            let r = Replay::compile(ctx, root);
            let mut hp = [2, 19, 108, 0];
            hp.rotate_left(2 * side);
            // The fast partner can drain from 2 to 28. The reply can
            // recover 14, surviving two ordinary minimum damage rolls.
            let score = r.check(board(hp), 1, side);
            assert!(score < 1., "{score}");
            if side == 0 && !tied {
                use crate::{engine::step_battle, state::TurnScratch};
                let mut scratch = TurnScratch::new();
                let step = |state: &PersistentState,
                            ply: usize,
                            pair: [Action; 2],
                            scratch: &mut TurnScratch| {
                    let legal = r.legal(Board::read(state), ply);
                    let [a, b] = std::array::from_fn(|s| {
                        let idx = legal[s].iter().position(|a| *a == pair[s]).unwrap();
                        legal_side_actions(&r.ctx, state, s)[idx].clone()
                    });
                    step_battle(&r.ctx, state, &a, &b, scratch)
                };
                let open = step(
                    &r.root,
                    0,
                    [[Cmd(3), Cmd(18)], [Cmd(35), Cmd(48)]],
                    &mut scratch,
                );
                let first = open
                    .outcomes
                    .iter()
                    .find(|o| Board::read(&o.state) == board(hp))
                    .unwrap();
                let reply = step(
                    &first.state,
                    1,
                    [[Cmd(2), Cmd(18)], [Cmd(32), PASS]],
                    &mut scratch,
                );
                assert!(reply
                    .outcomes
                    .iter()
                    .any(|o| o.terminal == Some(-1.) && o.prob > 0.));
            }
        }
    }
}

#[test]
fn conditional_attack_and_partner_share_the_failed_protect_row() {
    let conditional = MoveSpec {
        special_kind: MoveSpecialKind::SuckerPunch,
        flags: move_flag::SUCKER_PUNCH | move_flag::PROTECTABLE,
        ..strike(2, 100)
    };
    let ctx = position(
        vec![conditional],
        vec![strike(0, 80)],
        vec![strike(1, 100), guard()],
    );
    let r = Replay::custom(ctx);
    let mut b = board([1, 1, 1, 0]);
    b.guard[2] = 1;
    // Against an attack, the priority user always wins. Only its partner
    // can hit after a failed Protect, and a successful one spends the horizon.
    let score = r.check(b, LAST, 0);
    assert!((score - 0.8 * 2. / 3.).abs() < EPS, "{score}");
}

#[test]
fn attack_and_protect_options_follow_the_initial_pp() {
    let ctx = position(
        vec![strike(2, 100), strike(0, 100)],
        vec![strike(0, 100)],
        vec![strike(1, 100), guard()],
    );
    let mut root = make_state(&ctx);
    let b = board([1, 0, 1, 0]);
    // Even one initial PP opens the opponent's Protect as a possible reply.
    for (attack_pp, guard_pp, expected) in [(DEPTH, 0, 1.), (0, 0, 0.), (DEPTH, 1, 0.)] {
        root.sides[0].pokemon[0].pp[0] = attack_pp;
        root.sides[1].pokemon[0].pp[1] = guard_pp;
        let r = Replay::compile(ctx.clone(), root.clone());
        assert_eq!(r.check(b, LAST, 0), expected);
    }
}

#[test]
fn a_recoil_ko_can_redirect_the_reply_in_a_three_way_tie() {
    let recoil = MoveSpec {
        recoil_num: 1,
        recoil_den: 3,
        ..strike(0, 100)
    };
    let r = Replay::custom(position(
        vec![recoil],
        vec![strike(0, 100)],
        vec![strike(0, 60)],
    ));
    let b = board([1, 1, 100, 0]);
    let d = r.g.damage(&r.g.turns[LAST], &b, Cmd(2));
    assert!(d.crit[15] < b.hp[2].hi && 2 * d.normal[0] >= b.hp[2].hi);
    // Both hits are needed. A reply aimed at the recoil user hits its
    // partner after a self-KO. Only a miss or acting last saves both hits.
    let pair = [[Cmd(2), Cmd(18)], [Cmd(32), PASS]];
    let actual = r.g.evaluate(0, b, LAST, pair, 0, |_, _| 0.);
    assert!((actual - (0.4 + 0.6 / 3.)).abs() < EPS);
    let score = r.check(b, LAST, 0);
    assert!(score > 0. && score <= actual + EPS, "{score} vs {actual}");
}

#[test]
fn an_empty_ally_aim_still_races_sucker_punch() {
    let sucker = MoveSpec {
        special_kind: MoveSpecialKind::SuckerPunch,
        flags: move_flag::SUCKER_PUNCH | move_flag::PROTECTABLE,
        ..strike(1, 100)
    };
    let r = Replay::custom(position(
        vec![sucker],
        vec![strike(0, 100)],
        vec![strike(1, 100)],
    ));
    let b = board([200, 0, 1, 0]);
    let empty = [Cmd(35), PASS];
    assert!(r.legal(b, LAST)[1].contains(&empty));
    let actual =
        r.g.evaluate(0, b, LAST, [[Cmd(2), PASS], empty], 0, |_, _| 0.);
    assert!((actual - 0.5).abs() < EPS);
    assert!((r.check(b, LAST, 0) - actual).abs() < EPS);
}
