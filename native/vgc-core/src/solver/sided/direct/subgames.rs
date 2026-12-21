//! Direct continuations exported by scripts/vgc-sided-bench/subgames.mjs.
use super::super::*;
use super::{decode_persistent_state, decode_static_context, point};
use crate::solver::sided::{read_pp, upper_and_width, validate_root};
use std::{fs, path::PathBuf};

#[test]
#[ignore = "requires the full-PP 13-bulk root and six exported checkpoints"]
fn benchmark_subgames() {
    let dir = |key, fallback: &str| {
        env::var_os(key).map_or_else(|| PathBuf::from(fallback), PathBuf::from)
    };
    let root_dir = dir(
        "VGC_SUBGAMES_ROOT",
        "/tmp/pokemon-13bulk-inputs/dev/13-bulk",
    );
    let dev = dir("VGC_SUBGAMES_DIR", "/tmp/pokemon-13bulk-subgames/dev");
    let ms = env::var("VGC_SUBGAMES_SIDE_MS").map_or(500, |s| s.parse().unwrap());
    let budget = Duration::from_millis(ms);
    let context = fs::read(root_dir.join("ctx.bin")).unwrap();
    let initial = fs::read(root_dir.join("state.bin")).unwrap();
    for id in [
        "13-1v1-aggron-protect",
        "13-1v1-trade",
        "13-1v1-low-pp",
        "13-1v2-bulk",
        "13-1v2-focus",
        "13-1v2-protect",
    ] {
        let path = dev.join(id);
        assert_eq!(fs::read(path.join("ctx.bin")).unwrap(), context, "{id}");
        let snapshot = fs::read(path.join("state.bin")).unwrap();
        let start = Instant::now();
        let ctx = decode_static_context(&context).unwrap();
        let root = decode_persistent_state(&initial).unwrap();
        validate_root(&ctx, &root, 16).unwrap();
        let max_pp = ctx
            .sides
            .iter()
            .flat_map(|s| &s.team)
            .flat_map(|p| &p.moves);
        assert!(read_pp(&root).into_iter().eq(max_pp.map(|m| m.max_pp)));
        let limit = horizon(&ctx, &root, 16).expect("direct admission");
        let g = Game::compile_with_resources(&ctx, &root, limit);
        let state = decode_persistent_state(&snapshot).unwrap();
        measure(id, &g, &state, start, budget);
    }
}

fn measure(id: &str, g: &Game, state: &State, start: Instant, budget: Duration) {
    let mut b = point(state);
    assert!(matches!(b.mask(), 0b1010 | 0b1110), "{id}");
    // No switches. Keep absolute ply for timers and guaranteed own PP
    // (root PP minus ply). Replies retain all initially available moves.
    let ply = state.sides[0].pokemon[1].active_turns;
    assert!(ply > 0);
    let actual = read_pp(state);
    b.critical_move = g.root.critical_move;
    for (i, p) in state.sides.iter().flat_map(|s| &s.pokemon).enumerate() {
        if !p.fainted {
            assert_eq!(p.active_turns, ply);
            for (m, &left) in p.pp.iter().enumerate() {
                let full = g.moves[4 * i + m].initial_pp;
                assert!((full.saturating_sub(ply)..=full).contains(&left), "{id}");
            }
            if let Some(k) = b.critical_index(i) {
                b.critical_pp[i] = actual[k];
            }
        }
    }
    let ply = usize::from(ply);
    let depth = g.turns.len();
    let mut pp = g.moves.map(|m| m.initial_pp);
    pp[16] = u8::MAX; // PASS
    let deep_three = env::var_os("VGC_DIRECT_DEEP_3").is_some();
    let races = [0, 1].map(|side| race::Race::new(g, side));
    let mut solvers = [0, 1].map(|side| Solver {
        g,
        side,
        race: &races[side],
        solo: solo::Solo::new(g, side),
        duo: duo::Duo::new(g, side),
        guide: Default::default(),
        replies: Default::default(),
        hints: false,
        finisher: finish::Finish::new(g),
        lp: Default::default(),
        stats: Default::default(),
        deadline: start,
        probe: Arc::new(trial::Probe::new()),
        root_cache: Default::default(),
        target: None,
        last_check: start,
        ended: false,
        memo: Default::default(),
        learned: Default::default(),
        depth,
        pp,
        duel: duel::Duel::new(g, side, &pp, 4, depth),
        broad: false,
        deep_three,
        full_limit: if deep_three { depth } else { 3 },
        reduced_limit: if deep_three { depth } else { 5 },
        reply_group: u16::MAX,
    });
    let search = Instant::now();
    let [a, z] = races.each_ref().map(|race| race.checkpoint(g, b, &actual));
    let (ceil, gap) = upper_and_width(a, z).unwrap();
    let race_time = search.elapsed();
    let [lower, opponent] = solvers.each_mut().map(|solver| {
        solver.deadline = Instant::now() + budget;
        solver.value(b, ply, 1.)
    });
    let (upper, width) = upper_and_width(lower, opponent).unwrap();
    let end = Instant::now();
    let ms = |t: Duration| t.as_secs_f64() * 1000.;
    eprintln!(
        "{id} attack_race pp_mode=checkpoint p1_score=[{a},{ceil}] width={gap} converged_0.10={} \
         prepare_ms={:.3} search_ms={:.3} total_ms={:.3}",
        gap <= 0.10,
        ms(search - start),
        ms(race_time),
        ms(search - start + race_time),
    );
    // The 16-turn low-PP line reaches the root horizon. Its [0, 1] is
    // a cutoff, not a fresh duel with replenished PP.
    eprintln!(
        "{id} direct ply={ply}/{depth} horizon_cutoff={} hp={:?} guard={:?} live_pp={actual:?} \
         pp_mode=root_minus_ply relaxed_replies=true deep_three={deep_three} \
         p1_score=[{lower},{upper}] width={width} converged_0.10={} side_ms={} stopped={:?} \
         prepare_ms={:.3} search_ms={:.3} total_ms={:.3}",
        ply >= depth,
        b.hp.map(|h| h.lo),
        b.guard,
        width <= 0.10,
        budget.as_millis(),
        solvers.each_ref().map(|s| s.ended),
        ms(search - start),
        ms(end - search),
        ms(end - start),
    );
}
