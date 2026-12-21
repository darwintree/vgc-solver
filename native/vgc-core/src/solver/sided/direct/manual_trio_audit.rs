//! Reprice the actual root moves with the native distribution. Exercise
//! the hand-written continuation kernel independently of the root backup.
use super::*;
use crate::{
    context::StaticContext,
    state::{PersistentState, SideAction},
};

fn native(
    ctx: &StaticContext,
    state: &PersistentState,
    pair: [&SideAction; 2],
    side: usize,
    mut use_child: impl FnMut(Board) -> f64,
) -> f64 {
    let result = step_battle(ctx, state, pair[0], pair[1], &mut TurnScratch::new());
    assert_eq!(result.remaining_mass, 0.);
    assert!((result.outcomes.iter().map(|x| x.prob).sum::<f64>() - 1.).abs() < 1e-10);
    result
        .outcomes
        .iter()
        .map(|o| {
            let v = match o.terminal {
                Some(u) => {
                    if side == 0 {
                        0.5 + 0.5 * u
                    } else {
                        0.5 - 0.5 * u
                    }
                }
                None => use_child(point(&o.state)),
            };
            o.prob * v
        })
        .sum()
}

fn moves(h: u8, s: u8, a: u8) -> [[Cmd; 2]; 2] {
    use super::super::super::model::PASS;
    [
        [PASS, Cmd([18, 19, 26, 29][h as usize])],
        [Cmd([37, 33, 42][s as usize]), Cmd([61, 51][a as usize])],
    ]
}

// Compare the exact native expectation to the directed-rounding kernel.
// An opponent's longer streak interpolates between the failure and 1/3
// columns. This checks all-Protect even when the first user fails.
fn mixed(proof: &mut Proof, x: Position, guard: [u8; 4], h: u8, s: u8, a: u8) -> f64 {
    let m = mask(
        Board {
            guard,
            ..Default::default()
        },
        proof.side,
    );
    let mut total = 0.;
    let mut options = vec![([h, s, a], 1.)];
    for (slot, attempt) in [(1, 3), (2, 2), (3, 1)] {
        if slot / 2 == proof.side || guard[slot] <= 1 || [h, s, a][slot - 1] != attempt {
            continue;
        }
        let p = 3f64.powi(1 - i32::from(guard[slot]));
        for idx in 0..options.len() {
            let (mut fail, w) = options[idx];
            fail[slot - 1] += 1;
            options[idx].1 = w * p;
            options.push((fail, w * (1. - p)));
        }
    }
    for ([i, j, k], w) in options {
        total += w * f64::from(proof.cell(x, m, i, j, k)) / f64::from(WIN);
    }
    total
}

pub(super) fn check_rows(
    ctx: &StaticContext,
    state: &PersistentState,
    actions: &[Vec<SideAction>; 2],
    proof: &mut Proof,
    cert: &super::super::super::Certificate,
) -> usize {
    let side = proof.side;
    let mut root = 0;
    for (&i, row) in cert.rows.iter().zip(&cert.scores) {
        for (j, &price) in row.iter().enumerate() {
            let pair = if side == 0 { [i, j] } else { [j, i] };
            let exact = native(
                ctx,
                state,
                [&actions[0][pair[0]], &actions[1][pair[1]]],
                side,
                |b| proof.next(b, 1),
            );
            assert!(
                (price - exact).abs() < 1e-10,
                "side {side} root {pair:?}: {price} vs {exact}"
            );
            root += 1;
        }
    }
    root
}

pub(super) fn check(
    ctx: &StaticContext,
    state: &PersistentState,
    g: &Game,
    actions: &[Vec<SideAction>; 2],
    legal: &[Vec<[Cmd; 2]>; 2],
    certs: &[super::super::super::Certificate; 2],
) {
    let mut root = 0;
    let mut deeper = 0;
    for side in 0..2 {
        let mut proof = Proof::new(g, point(state), read_pp(state), side);
        root += check_rows(ctx, state, actions, &mut proof, &certs[side]);
        for (hp, guard) in [
            ([0, 104, 2, 135], [0, 0, 0, 0]),
            ([0, 32, 17, 43], [0, 0, 1, 1]),
            ([0, 76, 35, 23], [0, 1, 0, 0]),
            ([0, 85, 18, 85], [0, 0, 2, 0]),
            ([0, 67, 28, 111], [0, 0, 2, 3]),
            ([0, 42, 11, 85], [0, 3, 1, 0]),
        ] {
            let mut child = state.clone();
            for i in 1..4 {
                let p = &mut child.sides[i / 2].pokemon[i % 2];
                p.hp = hp[i];
                p.protect_streak = guard[i];
            }
            let x = Position {
                h: hp[1] as u8,
                s: hp[2] as u8,
                a: hp[3] as u8,
                d: 2,
            };
            for h in 0..4 {
                if side == 0 && h == 3 && guard[1] > 0 {
                    continue;
                }
                for s in 0..3 {
                    if side == 1 && s == 2 && guard[2] >= 2 {
                        continue;
                    }
                    let can_block =
                        side == 0 || (proof.root.guard[1] == 0 && s != 2 && guard[3] == 0);
                    for a in 0..=u8::from(can_block) {
                        let cmd = moves(h, s, a);
                        let pair = [0, 1].map(|k| {
                            &actions[k][legal[k].iter().position(|&a| a == cmd[k]).unwrap()]
                        });
                        let expected = native(ctx, &child, pair, side, |b| proof.next(b, 3));
                        let score = mixed(&mut proof, x, guard, h, s, a);
                        assert!(score<=expected+1e-10 && expected-score<5./f64::from(WIN),
                            "side {side} at {hp:?} guard {guard:?} moves {cmd:?}: {score} vs {expected}");
                        deeper += 1;
                    }
                }
            }
        }
    }
    eprintln!("native root prices={root} internal prices={deeper}");
}
