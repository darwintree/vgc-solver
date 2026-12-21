//! Price *one fixed joint action*, retaining each successor's probability.
//! A checkpoint only supplies the rules and the PP class for the trio cache.
use super::*;
use crate::{context::StaticContext, engine::StepResult, solver::sided::verify_pair};

struct Trio<'a> {
    state: &'a crate::state::PersistentState,
    board: Board,
    legal: [Vec<[Cmd; 2]>; 2],
    units: u64,
}

pub(super) fn backup(
    ctx: &StaticContext,
    g: &Game,
    step: &StepResult,
    base: Board,
    pp: [u8; 16],
    first: usize,
    start: Instant,
) {
    // The first turn has at most four accurate, untied, one-hit attacks.
    // Pad missing rolls with probability one. Recover each native mass on
    // this grid before multiplying by downward-rounded score guarantees.
    const SCALE: u64 = 384u64.pow(4);
    assert!(matches!(first, 40 | 49));
    assert_eq!(step.remaining_mass, 0.);
    let mut total = 0;
    let mut trios = Vec::new();
    let mut duels = Vec::new();
    for o in &step.outcomes {
        assert!(o.terminal.is_none() && o.prob > 0.);
        let scaled = o.prob * SCALE as f64;
        let units = scaled.round() as u64;
        assert!(units > 0 && (scaled - units as f64).abs() < 0.001);
        total += units;
        let board = point(&o.state);
        let actual = read_pp(&o.state);
        if board.mask() == 0b1010 {
            duels.push((board, actual, units));
            continue;
        }
        check_game(g, board, actual);
        assert_eq!(actual, pp);
        assert_eq!(board.guard, base.guard);
        assert!(board.hp[2].hi <= 73);
        let legal = [0, 1].map(|s| {
            legal_side_actions(ctx, &o.state, s)
                .iter()
                .map(|a| commands(s, a))
                .collect::<Vec<_>>()
        });
        assert_eq!(legal.each_ref().map(Vec::len), [10, 100]);
        trios.push(Trio {
            state: &o.state,
            board,
            legal,
            units,
        });
    }
    assert_eq!(total, SCALE);
    let search = Instant::now();
    let solve = |side| {
        let mut proof = Proof::new(g, base, pp, side);
        let actions = root_actions(base);
        let certs: Vec<_> = trios
            .iter()
            .map(|t| price(&mut proof, t.board, &t.legal, &actions[side]))
            .collect();
        let singles: Vec<_> = duels
            .iter()
            .map(|&(b, resources, _)| proof.race.checkpoint(g, b, &resources))
            .collect();
        (certs, singles)
    };
    let [(a, x), (b, y)] = std::thread::scope(|scope| {
        let task = scope.spawn(|| solve(0));
        let right = solve(1);
        [task.join().unwrap(), right]
    });
    if env::var_os("VGC_SUBGAMES_AUDIT").is_some() {
        let mut prices = 0;
        for (side, certs) in [(0, &a), (1, &b)] {
            let mut proof = Proof::new(g, base, pp, side);
            for (t, cert) in trios.iter().zip(certs) {
                let actions = [0, 1].map(|s| legal_side_actions(ctx, t.state, s));
                prices += audit::check_rows(ctx, t.state, &actions, &mut proof, cert);
            }
        }
        eprintln!("parent_cell=({first},37) native prices={prices}");
    }
    let mut sum = [0f64; 2];
    let mut add = |units: u64, scores: [f64; 2]| {
        upper_and_width(scores[0], scores[1]).unwrap();
        let p = (units as f64 / SCALE as f64).next_down();
        for i in 0..2 {
            sum[i] = (sum[i] + (p * scores[i]).next_down()).next_down().max(0.);
        }
    };
    for ((t, left), right) in trios.iter().zip(a).zip(b) {
        let w = verify_pair(&mut [left, right], t.legal.each_ref().map(Vec::len)).unwrap();
        add(t.units, w.map(|s| s.guarantee));
    }
    for ((&(_, _, units), left), right) in duels.iter().zip(x).zip(y) {
        add(units, [left, right]);
    }
    let lower = sum[0];
    let (upper, width) = upper_and_width(lower, sum[1]).unwrap();
    let end = Instant::now();
    assert!(width <= 0.10, "cell ({first},37) width {width}");
    eprintln!("parent_cell=({first},37) trios={} duels={} p1_score=[{lower},{upper}] width={width} prepare_ms={:.3} search_ms={:.3} total_ms={:.3}",
        trios.len(), duels.len(), (search-start).as_secs_f64()*1000., (end-search).as_secs_f64()*1000., (end-start).as_secs_f64()*1000.);
}
