//! Native boundary checks for the focus checkpoint.
use super::super::super::model::PASS;
use super::*;
use crate::{context::StaticContext, state::PersistentState};

fn with_hp(state: &PersistentState, [h, s, a]: [u8; 3]) -> PersistentState {
    let mut st = state.clone();
    st.sides[0].pokemon[1].hp = h.into();
    st.sides[1].pokemon[0].hp = s.into();
    st.sides[1].pokemon[1].hp = a.into();
    st
}

pub(super) fn check(ctx: &StaticContext, state: &PersistentState, g: &Game) {
    let play = |st: &PersistentState, h, s, a| {
        let [left, right] = [0, 1].map(|side| {
            let wanted = [[PASS, h], [s, a]][side];
            legal_side_actions(ctx, st, side)
                .into_iter()
                .find(|row| commands(side, row) == wanted)
                .unwrap_or_else(|| panic!("illegal action {wanted:?}"))
        });
        let r = step_battle(ctx, st, &left, &right, &mut TurnScratch::new());
        assert_eq!(r.remaining_mass, 0.);
        assert!((r.outcomes.iter().map(|o| o.prob).sum::<f64>() - 1.).abs() < 1e-10);
        r.outcomes
    };
    let attacks = |st: &PersistentState| {
        legal_side_actions(ctx, st, 0)
            .iter()
            .map(|row| commands(0, row)[1])
            .filter(|&h| h != Cmd(29))
            .collect::<Vec<_>>()
    };

    // Brave Bird + Smart Strike must beat every non-Protect command.
    for hp @ [h, s, a] in [[29, 1, 86], [38, 46, 1]] {
        assert!(lethal(h, s, a));
        let st = with_hp(state, hp);
        let replies = attacks(&st);
        assert_eq!(replies.len(), 9);
        for reply in replies {
            let outcomes = play(&st, reply, Cmd(37), Cmd(61));
            assert!(
                outcomes.iter().all(|o| o.terminal == Some(-1.)),
                "{hp:?} {reply:?}"
            );
        }
    }

    // H survival on the adjacent rolls. Have S Protect to isolate the
    // 85-damage Last Respects roll before A can use Smart Strike.
    for (hp @ [h, s, a], solo, bird, survival) in [
        ([29, 1, 85], 19, 42, 1. / 384.),
        ([29, 1, 86], 19, 42, 0.),
        ([30, 1, 86], 26, 37, 23. / 384.),
        ([38, 45, 1], 26, 37, 23. / (384. * 24.)),
        ([39, 46, 1], 19, 37, 46. / 384.),
    ] {
        assert_eq!(lethal(h, s, a), survival == 0., "{hp:?}");
        let outcomes = play(&with_hp(state, hp), Cmd(solo), Cmd(bird), Cmd(61));
        let alive: f64 = outcomes
            .iter()
            .filter(|o| o.terminal.is_none())
            .map(|o| o.prob)
            .sum();
        assert!((alive - survival).abs() < 1e-10, "{hp:?} survival {alive}");
    }

    // Replay Last Respects into A vs Aerial Ace + Smart Strike twice.
    // The same 84 damage removes A only on the unrounded path.
    let follow = |st: &PersistentState, hp: [u16; 4]| {
        play(st, Cmd(19), Cmd(33), Cmd(61))
            .into_iter()
            .find(|o| o.prob > 0. && o.terminal.is_none() && point(&o.state).hp.map(|b| b.hi) == hp)
            .unwrap_or_else(|| panic!("missing successor {hp:?}"))
            .state
    };
    let proof = Proof::new(g, point(state), read_pp(state), 0);
    let rounded = |st: &PersistentState, d| {
        let [_, h, s, a] = point(st).hp.map(|b| b.hi as u8);
        let x = proof.bucket_allies(Position { h, s, a, d });
        with_hp(st, [h, x.s, x.a])
    };
    let first = follow(state, [0, 109, 35, 84]);
    let duel = follow(&first, [0, 90, 35, 0]);
    let trio = follow(&rounded(&first, 1), [0, 61, 37, 1]);

    // Both opponents may Protect against the P1 proof. H acts last in
    // the duel, A in the trio. H can attack next in both.
    for (st, a, guard, bits) in [
        (duel, PASS, [0, 0, 1, 0], 0b010),
        (rounded(&trio, 2), Cmd(51), [0, 1, 1, 0], 0b011),
    ] {
        for o in play(&st, Cmd(29), Cmd(42), a) {
            assert_eq!(o.terminal, None);
            let b = point(&o.state);
            assert_eq!(b.guard, guard);
            assert_eq!(mask(b, 0), bits);
            let legal = attacks(&o.state);
            assert!([18, 19, 26].iter().all(|&h| legal.contains(&Cmd(h))));
        }
    }
}
