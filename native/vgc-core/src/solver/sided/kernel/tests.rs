use super::*;
use crate::context::{move_flag, GameType, MoveCategory, MoveTargetType};
use crate::solver::protect::tests_support::{make_ctx, make_state, mv, poke, protect, tackle};
use std::cell::Cell;

thread_local! {static CHECKS:Cell<usize> = const {Cell::new(0)};}

// Compare each retained branch to a native transition *before* the
// heuristic HP projections. The only free coordinate is the last
// attacker's healing. Even there we check every HP tail inequality.
pub(super) fn compare(
    c: &StaticContext,
    s: &State,
    act: [&SideAction; 2],
    k: &Kernel,
    out: &[Part],
) {
    let (slot, cap) = k.chip;
    let chip_hp = s.sides[slot / 2].pokemon[slot % 2].hp;
    let drain = c
        .sides
        .iter()
        .flat_map(|t| &t.team)
        .position(|sp| sp.moves.iter().any(|m| m.drain_num != 0));
    let key = |mut st: State| {
        st.canonicalize_in_place(c);
        let mut rank = 0;
        if matches!(st.phase, BattlePhase::Turn) {
            if chip_hp == cap {
                let p = &mut st.sides[slot / 2].pokemon[slot % 2];
                if !p.fainted {
                    assert!(p.hp <= cap);
                    p.hp = cap;
                }
            }
            if let Some(i) = drain {
                let p = &mut st.sides[i / 2].pokemon[i % 2];
                if !p.fainted {
                    rank = if i / 2 == k.side {
                        p.hp
                    } else {
                        u16::MAX - p.hp
                    };
                    p.hp = 1;
                }
            }
        }
        (st, rank)
    };
    let mut proof = FxHashMap::<State, Vec<(u16, f64)>>::default();
    for e in out {
        let mut st = e.b.state(s);
        crate::engine::actions::check_ended(&mut st, None);
        for (i, p) in st.sides.iter_mut().flat_map(|t| &mut t.pokemon).enumerate() {
            let m = (e.spent >> (4 * i)) & 15;
            assert!(m.count_ones() <= 1);
            if m != 0 {
                p.pp[m.trailing_zeros() as usize] -= 1;
            }
        }
        let (st, r) = key(st);
        proof.entry(st).or_default().push((r, e.prob));
    }
    let mut scratch = TurnScratch::new();
    let mut input = s.clone();
    let n = if chip_hp == cap { cap } else { 1 };
    for h in 1..=n {
        if chip_hp == cap {
            input.sides[slot / 2].pokemon[slot % 2].hp = h;
        }
        let native = step_battle(c, &input, act[0], act[1], &mut scratch);
        CHECKS.set(CHECKS.get() + 1);
        let mut reference = FxHashMap::<State, Vec<(u16, f64)>>::default();
        for o in native.outcomes {
            let (st, r) = key(o.state);
            reference.entry(st).or_default().push((r, o.prob));
        }
        let mut excess = 0.;
        for (st, v) in &proof {
            let tail = |list: &[(u16, f64)], r: u16| {
                list.iter().filter(|x| x.0 >= r).map(|x| x.1).sum::<f64>()
            };
            let w = reference.get(st).map(Vec::as_slice).unwrap_or(&[]);
            let delta = v
                .iter()
                .map(|x| tail(v, x.0) - tail(w, x.0))
                .fold(0f64, f64::max);
            excess += delta;
        }
        assert!(
            excess < 1e-10,
            "unmatched mass {excess} at HP {h} side {} action {act:?}, board {:?}",
            k.side,
            Board::read(s)
        );
    }
}

fn example() -> StaticContext {
    let mut guard = protect();
    guard.priority = 4;
    guard.target = MoveTargetType::SelfTarget;
    let mut fast = mv(b"priority", MoveCategory::Physical, Kind::SuckerPunch);
    fast.priority = 1;
    fast.flags = move_flag::SUCKER_PUNCH | move_flag::PROTECTABLE;
    let mut drain = tackle();
    drain.drain_num = 1;
    drain.drain_den = 2;
    drain.opt_flags = 3;
    drain.flags = move_flag::PROTECTABLE;
    let mut charge = mv(b"charge", MoveCategory::Special, Kind::ElectroShot);
    charge.flags = move_flag::PROTECTABLE;
    let mut spread = mv(b"spread", MoveCategory::Special, Kind::Standard);
    spread.target = MoveTargetType::AllAdjacentFoes;
    spread.flags = move_flag::PROTECTABLE;
    spread.accuracy = 85;
    let actor = |speed, moves| {
        let mut p = poke(moves);
        p.stats.spe = speed;
        p
    };
    make_ctx(
        GameType::Doubles,
        vec![
            actor(90, vec![spread, guard.clone()]),
            actor(60, vec![drain, fast, guard.clone()]),
        ],
        vec![
            actor(130, vec![tackle(), guard.clone()]),
            actor(120, vec![charge, guard]),
        ],
    )
}

#[test]
fn independent_moves_cover_redirection_charge_guard_and_drain() {
    let ctx = example();
    let mut s = make_state(&ctx);
    s.sides[0].pokemon[1].hp = 152;
    s.sides[1].pokemon[0].hp = 42;
    s.sides[1].pokemon[1].hp = 4;
    assert!(independent::supported(&ctx, &s));
    let mut k = Kernel::new(&ctx, &s, 0, (3, 4));
    let mut scratch = TurnScratch::new();
    for pass in 0..4 {
        for (i, p) in s.sides.iter_mut().flat_map(|t| &mut t.pokemon).enumerate() {
            p.protect_streak = [0, 1, 5, 6][(pass + i) % 4];
        }
        if pass == 2 {
            let y = &mut s.sides[1].pokemon[1];
            y.charging_move_idx = 0;
            y.pp[0] = 0;
            y.boosts[2] = 1;
        }
        if pass == 3 {
            let x = &mut s.sides[1].pokemon[0];
            x.hp = 0;
            x.fainted = true;
        }
        k.side = pass % 2;
        let a = legal_side_actions(&ctx, &s, 0);
        let b = legal_side_actions(&ctx, &s, 1);
        for u in &a {
            for v in &b {
                let mut out = vec![];
                k.step(&ctx, &s, [u, v], &mut scratch, &mut out);
                assert!(!out.is_empty());
                compare(&ctx, &s, [u, v], &k, &out);
            }
        }
    }
    assert!(k.calls > k.compiled());
}

#[test]
fn independent_admission_requires_fixed_order_and_local_effects() {
    let mut c = example();
    let s = make_state(&c);
    assert!(independent::supported(&c, &s));
    c.sides[0].team[0].stats.spe = 120;
    assert!(!independent::supported(&c, &s));
    c.sides[0].team[0].stats.spe = 90;
    c.sides[0].team[0].moves[0].target_boosts[4] = -1;
    c.sides[0].team[0].moves[0].has_target_boosts = true;
    assert!(!independent::supported(&c, &s));
    let mut timed = s.clone();
    timed.sides[1].tailwind_turns = 1;
    assert!(!independent::supported(&example(), &timed));
}

// Optional replay sweep. Pass one or more ABI directories from the proof
// input script (PATH separator). This also runs the normal proof search,
// with compare() enabled on every kernel cache miss in a test build.
#[test]
fn compare_replay_turns() {
    let Some(paths) = std::env::var_os("VGC_SIDED_AUDIT") else {
        return;
    };
    for dir in std::env::split_paths(&paths) {
        let c = crate::abi::decode_static_context(&std::fs::read(dir.join("ctx.bin")).unwrap())
            .unwrap();
        let s = crate::abi::decode_persistent_state(&std::fs::read(dir.join("state.bin")).unwrap())
            .unwrap();
        let chip = Policy::new(&c, &s, 0).chip().unwrap();
        assert!(independent::supported(&c, &s));
        let mut k = Kernel::new(&c, &s, 0, chip);
        let mut scratch = TurnScratch::new();
        let mut n = 0;
        CHECKS.set(0);
        let a = legal_side_actions(&c, &s, 0);
        let b = legal_side_actions(&c, &s, 1);
        for u in &a {
            for v in &b {
                let mut out = vec![];
                k.step(&c, &s, [u, v], &mut scratch, &mut out);
                compare(&c, &s, [u, v], &k, &out);
                n += 1;
            }
        }
        for side in 0..2 {
            let result = certify(&c, &s, side, 10, Duration::from_secs(300)).unwrap();
            assert!(result.stats.compact);
            assert_eq!(result.stats.finished_depth, 10);
            assert!(result.scores.iter().flatten().any(|&v| v > 0.));
        }
        eprintln!(
            "{}: {n} root cells, {} native comparisons including subgames",
            dir.display(),
            CHECKS.get()
        );
    }
}
