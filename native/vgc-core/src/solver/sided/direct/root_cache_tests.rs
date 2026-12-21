use super::super::{
    model::{Band, Cmd},
    turn::test_game::{game, PAIR},
};
use super::*;

fn check_ko(g: &Game, side: usize, target: usize, exact: f64, groups: &[u16]) {
    let cache = Mutex::default();
    let payoff = |b: Board, p| if b.hp[target].hi == 0 { p } else { 0. };
    let point = g.root_transition_for(&cache, side, 0, 0, 0);
    assert!(matches!(point, RootTurn::Additive(_)));
    assert!((point.price(1., payoff) - exact).abs() < 1e-12);
    for &group in groups {
        let expected = g.evaluate(side, g.root, 0, PAIR, group, payoff);
        assert!(
            expected > 0. && expected < exact,
            "group {group}, {expected}"
        );
        for _ in 0..2 {
            let turn = g.root_transition_for(&cache, side, 0, 0, group);
            assert_eq!(turn.terminal(), 0.);
            assert_eq!(turn.price(1., payoff), expected, "group {group}");
        }
    }
}

#[test]
fn focus_fire_prices_the_worst_survival_pattern_of_each_bucket() {
    // Only two normal hits with roll indices summing to <14 can leave
    // the target alive. There are 1 + ... + 14 such pairs.
    let exact = 1. - 105. * 23. * 23. / (384. * 384.);
    let mut g = game();
    g.root.hp[2] = Band::point(46);
    check_ko(&g, 0, 2, exact, &[1, 4, u16::MAX]);
}

#[test]
fn recoil_prices_the_attacker_surviving_the_same_hit() {
    let mut g = game();
    g.moves[4].accuracy = 0;
    g.moves[4].boost = 1;
    g.moves[0].recoil = true;
    g.moves[0].num = 1;
    g.moves[0].den = 3;
    g.root.hp[0] = Band::point(8);
    // Rounded recoil kills at damage >=23. Only the crit table guarantees
    // this for an entire table, despite a zero collector visiting KO first.
    check_ko(&g, 1, 0, 1. - 7. * 23. / 384., &[u16::MAX]);
}

#[test]
fn replay_includes_terminal_wins_once_and_respects_the_cell_ceiling() {
    let mut g = game();
    g.root.hp[2] = Band::point(46);
    g.root.hp[3] = Band::point(1);
    // Slot 3 hits its ally before slot 0 hits the same target. Slot 1
    // then removes slot 3, so the ambiguous KO can decide the whole game.
    g.moves[12] = g.moves[0];
    g.turns[0].rank[12] = 5;
    g.legal[1][0][1] = Cmd(50);
    g.legal[0][0][1] = Cmd(19);
    let cache = Mutex::default();
    let turn = || g.root_transition_for(&cache, 0, 0, 0, u16::MAX);
    let floor = turn().terminal();
    assert!(floor > 0. && floor < 1.);
    let expected = floor + (1. - floor) * 0.25;
    assert!((turn().price(1., |_, p| p * 0.25) - expected).abs() < 1e-12);
    assert_eq!(turn().price(expected, |_, p| p), expected);
}

#[test]
fn disjoint_grouped_hits_share_boards_but_reprice_continuations() {
    let g = game();
    let cache = Mutex::default();
    let get = || match g.root_transition_for(&cache, 0, 0, 0, u16::MAX) {
        RootTurn::Additive(t) => t,
        _ => panic!("both hits always leave the target alive"),
    };
    let first = get();
    let second = get();
    assert!(Arc::ptr_eq(&first, &second));
    // Normal + crit and crit + normal produce the same HP band.
    assert_eq!(first.children.len(), 3);
    for (t, unit) in [(first, 0.25), (second, 0.75)] {
        let price = RootTurn::Additive(t).price(1., |_, p| p * unit);
        assert!((price - unit).abs() < 1e-12);
    }
}
