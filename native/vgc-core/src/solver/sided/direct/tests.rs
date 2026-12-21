//! Differential tests against discrete native turns. The two ABI files are
//! the decoded context and state of 2699726408_r2 in the 2026-12-17 adaptive
//! replay archive. No solver output or precomputed successors are needed.
use super::model::{Action, Band, Board, Game, PASS};
use crate::{
    abi::{decode_persistent_state, decode_static_context},
    context::StaticContext,
    engine::{legal_side_actions, step_battle, StepOutcome},
    state::{BattlePhase, PersistentState as State, SideAction, SlotAction, TurnScratch},
};
use rustc_hash::FxHashMap;

const EPS: f64 = 1e-10;

#[test]
fn approximate_validation_budget_is_derived_from_epsilon_and_delta() {
    let samples = super::required_validation_samples(0.02, 0.001, 2);
    assert!(samples >= 10_000);
    assert!(super::approx::hoeffding_radius(samples, 0.0005).unwrap() <= 0.02);
}

struct Replay {
    ctx: StaticContext,
    game: Game,
    actions: [Vec<SideAction>; 2],
    scratch: TurnScratch,
}

fn replay() -> (Replay, State) {
    let ctx = decode_static_context(include_bytes!(
        "../../../../tests/fixtures/2699726408_r2/ctx.bin"
    ))
    .unwrap();
    let s = decode_persistent_state(include_bytes!(
        "../../../../tests/fixtures/2699726408_r2/state.bin"
    ))
    .unwrap();
    let actions = std::array::from_fn(|side| legal_side_actions(&ctx, &s, side));
    let game = Game::compile(&ctx, &s, 6);
    assert_eq!(actions.each_ref().map(Vec::len), [100, 96]);
    assert_eq!(game.legal.each_ref().map(Vec::len), [100, 96]);
    assert_eq!(game.root, point(&s));
    let replay = Replay {
        ctx,
        game,
        actions,
        scratch: TurnScratch::new(),
    };
    (replay, s)
}

// Native turns preserve some history on fainted members. Only live slots
// contribute stages and Protect streaks to the direct model.
fn point(s: &State) -> Board {
    assert_eq!(s.phase, BattlePhase::Turn);
    let mut b = Board::default();
    for (i, p) in s.sides.iter().flat_map(|side| &side.pokemon).enumerate() {
        assert!(p.hp_dist.is_none());
        if !p.fainted {
            b.hp[i] = Band::point(p.hp);
            b.guard[i] = p.protect_streak;
            b.attack[i] = p.boosts[0];
        }
    }
    b
}

#[test]
fn tracked_critical_move_consumes_pp_when_both_opponent_targets_are_empty() {
    let (replay, _) = replay();
    let action = replay.game.legal[0][0]
        .into_iter()
        .find(|&action| replay.game.moves[action.index()].attack())
        .expect("fixture should have an attack");
    let user = action.user();
    let mut board = point(
        &decode_persistent_state(include_bytes!(
            "../../../../tests/fixtures/2699726408_r2/state.bin"
        ))
        .unwrap(),
    );
    board.hp[2] = Band::point(0);
    board.hp[3] = Band::point(0);
    board.critical_move[user] = (action.index() + 1) as u8;
    board.critical_pp[user] = 1;

    assert!(replay.game.is_tracked_critical(&board, action));
    assert!(!replay.game.is_critical_use(&board, action, 0));
}

// A test payoff, not an estimate of the game value. The two scores sum to
// one at a point. On a box take the minimum separately for each player.
fn continuation(game: &Game, b: Board, side: usize) -> f64 {
    let mut sum = 0.;
    for (i, h) in b.hp.iter().enumerate() {
        let max = game.max[i];
        assert!(h.lo <= h.hi && h.hi <= max);
        let hp = if i / 2 == side { h.lo } else { max - h.hi };
        sum += f64::from(hp) / f64::from(max);
    }
    sum / 4.
}

fn grouped(game: &Game, b: Board, ply: usize, pair: [Action; 2], group: u16) -> [f64; 2] {
    let lower = |side| {
        game.evaluate(side, b, ply, pair, group, |child, p| {
            p * continuation(game, child, side)
        })
    };
    [lower(0), 1. - lower(1)]
}

impl Replay {
    // Keep the original row/column numbers at later plies. Native commands
    // still name empty targets. Only the compiled opponent target redirects.
    fn pair(&self, s: &State, ply: usize, cell: [usize; 2]) -> ([SideAction; 2], [Action; 2]) {
        let mut native = std::array::from_fn(|i| self.actions[i][cell[i]].clone());
        let mut direct = std::array::from_fn(|i| self.game.legal[i][cell[i]]);
        if ply == 0 {
            return (native, direct);
        }
        let b = point(s);
        for side in 0..2 {
            for slot in 0..2 {
                let cmd = &mut direct[side][slot];
                if s.sides[side].pokemon[slot].fainted {
                    native[side][slot] = SlotAction::Pass { slot: slot as u8 };
                    *cmd = PASS;
                } else {
                    let target = cmd.target();
                    if target / 2 != side && b.hp[target].hi == 0 {
                        *cmd = cmd.aim(target ^ 1);
                    }
                }
            }
            assert!(
                legal_side_actions(&self.ctx, s, side).contains(&native[side]),
                "ply {ply}, cell {cell:?}: illegal {:?}",
                native[side]
            );
            assert!(
                self.game.reduced[b.mask() as usize][side].contains(&direct[side]),
                "ply {ply}, cell {cell:?}: missing {:?} on {b:?}",
                direct[side]
            );
        }
        (native, direct)
    }

    fn check(&mut self, s: &State, ply: usize, cell: [usize; 2]) -> (Vec<StepOutcome>, f64) {
        let game = &self.game;
        let b = point(s);
        let (native, pair) = self.pair(s, ply, cell);
        let step = step_battle(&self.ctx, s, &native[0], &native[1], &mut self.scratch);
        assert_eq!(step.remaining_mass, 0., "ply {ply}, cell {cell:?}");
        let total: f64 = step.outcomes.iter().map(|o| o.prob).sum();
        assert!(
            (total - 1.).abs() < EPS,
            "ply {ply}, cell {cell:?}: {total}"
        );

        // Accumulate by the joint board, not HP marginals. In particular the
        // target's HP and the attacker's recoil or drain can be correlated.
        let mut mass = FxHashMap::<Board, [f64; 3]>::default();
        let mut terminal = [0.; 2];
        let mut expected = 0.;
        for o in &step.outcomes {
            if let Some(u) = o.terminal {
                terminal[0] += o.prob * (1. + u) * 0.5;
                terminal[1] += o.prob * (1. - u) * 0.5;
            } else {
                let child = point(&o.state);
                mass.entry(child).or_default()[2] += o.prob;
                expected += o.prob * continuation(game, child, 0);
            }
        }
        expected += terminal[0];

        for (side, target) in terminal.into_iter().enumerate() {
            let score = game.evaluate(side, b, ply, pair, 0, |child, p| {
                assert!(p > 0. && p.is_finite());
                mass.entry(child).or_default()[side] += p;
                0.
            });
            assert!(
                (score - target).abs() < EPS,
                "ply {ply}, cell {cell:?}, side {side}: terminal {score} vs {target}"
            );
            let error = |p: &[f64; 3]| (p[side] - p[2]).abs();
            let mut l1 = 0.;
            for (child, p) in &mass {
                // A missing atom is a mismatch even below the rounding tolerance.
                assert!(
                    p[side] > 0. && p[2] > 0.,
                    "ply {ply}, cell {cell:?}, side {side}: {child:?}, masses {p:?}"
                );
                l1 += error(p);
            }
            assert!(
                l1 < EPS,
                "ply {ply}, cell {cell:?}, side {side}: L1 {l1}, largest mismatch {:?}",
                mass.iter().max_by(|a, b| error(a.1).total_cmp(&error(b.1)))
            );
        }
        for group in [u16::MAX, 8, 4, 3, 2, 1] {
            let [lo, hi] = grouped(game, b, ply, pair, group);
            assert!(
                0. <= lo
                    && lo <= hi + EPS
                    && lo <= expected + EPS
                    && expected <= hi + EPS
                    && hi <= 1.,
                "ply {ply}, cell {cell:?}, group {group}: native {expected} outside [{lo}, {hi}]"
            );
        }
        (step.outcomes, expected)
    }

    fn successor(&mut self, s: &State, ply: usize, cell: [usize; 2], mask: u8) -> State {
        self.check(s, ply, cell)
            .0
            .into_iter()
            .filter(|o| o.terminal.is_none() && point(&o.state).mask() == mask)
            .max_by_key(|o| point(&o.state).hp.map(|h| h.lo))
            .unwrap_or_else(|| {
                panic!("ply {ply}, cell {cell:?} has no successor with mask {mask:04b}")
            })
            .state
    }
}

#[test]
fn root_priority_speed_ties_drain_and_recoil() {
    let (mut r, s) = replay();
    // Fake Out, Sucker Punch, a High Horsepower / Bitter Blade speed
    // tie, and both Wave Crash and Wood Hammer damaging their users.
    for cell in [[7, 0], [39, 39], [49, 39], [9, 35], [9, 48], [90, 83]] {
        r.check(&s, 0, cell);
    }
}

#[test]
fn consecutive_protect_through_tailwind_and_terrain_expiry() {
    let (mut r, mut s) = replay();
    for ply in 0..=5 {
        // The same Aqua Jet and Grassy Glide race before and after both timers.
        r.check(&s, ply, [97, 39]);
        if ply == 1 {
            r.check(&s, ply, [99, 25]); // Boosted Bitter Blade into repeated Protect.
        }
        if ply == 5 {
            break;
        }
        // Follow the branch where both Protects succeeded against Glide
        // and Swords Dance, including turns after the attack stage caps.
        let (outcomes, _) = r.check(&s, ply, [99, 39]);
        s = outcomes
            .into_iter()
            .find(|o| o.terminal.is_none() && point(&o.state).guard[..2] == [ply as u8 + 1; 2])
            .unwrap()
            .state;
    }
}

#[test]
fn empty_targets_last_respects_and_repeated_protect() {
    let (mut r, root) = replay();
    let king = r.successor(&root, 0, [7, 35], 0b1101);
    r.check(&king, 1, [29, 35]); // Empty ally and redirected enemy, second Protect.
    r.check(&king, 1, [39, 32]); // Sucker Punch after Glide, then Bitter Blade.
    let duel = r.successor(&king, 1, [29, 26], 0b1001);
    r.check(&duel, 2, [99, 35]); // Both remaining members Protect, the last one fails.
    let fish = r.successor(&root, 0, [9, 48], 0b1110);
    r.check(&fish, 1, [93, 47]); // Last Respects with a fainted partner.
    let ape = r.successor(&root, 0, [97, 24], 0b0111);
    r.check(&ape, 1, [19, 43]); // Empty foe redirects, empty ally fails.
}

#[test]
fn grouped_drain_and_recoil_cover_every_hp_in_the_native_distribution() {
    let (mut r, root) = replay();
    let (children, _) = r.check(&root, 0, [7, 35]);
    // These successors differ only in Rillaboom's HP. The range crosses
    // the threshold where Wood Hammer's recoil knocks it out.
    let first = &children[0].state;
    let mut b = point(first);
    for child in &children {
        let mut p = point(&child.state);
        let hp = std::mem::replace(&mut p.hp[2], b.hp[2]);
        assert_eq!(p, b);
        b.hp[2].lo = b.hp[2].lo.min(hp.lo);
        b.hp[2].hi = b.hp[2].hi.max(hp.hi);
    }
    assert!(b.hp[2].lo < b.hp[2].hi);
    // Bitter Blade targets the ally in the band. Wood Hammer hits Kingambit.
    for cell in [[29, 26], [29, 75]] {
        let (_, pair) = r.pair(first, 1, cell);
        let [lo, hi] = grouped(&r.game, b, 1, pair, u16::MAX);
        assert!(0. < lo && lo < hi && hi < 1.);
        for child in &children {
            let (_, value) = r.check(&child.state, 1, cell);
            assert!(
                lo <= value + EPS && value <= hi + EPS,
                "cell {cell:?}, HP {}: {value} outside [{lo}, {hi}]",
                child.state.sides[1].pokemon[0].hp
            );
        }
    }
}

#[test]
fn final_knockout_with_life_orb_or_move_recoil() {
    let (mut r, root) = replay();
    let mut duel = r.successor(&root, 0, [7, 39], 0b0101);
    r.check(&duel, 1, [19, 83]);
    // At one HP the first hit also KOs its user. Sucker Punch changes
    // which side acts first against Wood Hammer.
    for side in &mut duel.sides {
        side.pokemon[0].hp = 1;
    }
    for cell in [[19, 83], [39, 83]] {
        r.check(&duel, 1, cell);
    }
}

#[test]
#[ignore = "all 9,600 native action pairs, exact and grouped, both sides"]
fn all_root_pairs() {
    let (mut r, root) = replay();
    for i in 0..r.actions[0].len() {
        for j in 0..r.actions[1].len() {
            r.check(&root, 0, [i, j]);
        }
    }
}

#[path = "subgames.rs"]
mod subgames;

#[path = "checkpoint_tests.rs"]
mod checkpoint_tests;

#[path = "manual_trio.rs"]
mod manual_trio;
