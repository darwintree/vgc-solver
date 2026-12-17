use super::*;
use crate::{
    abi::{encode_persistent_state, encode_static_context},
    context::{GameType, StaticContext},
    engine::{legal_side_actions, step_battle, step_battle_dist},
    solver::search::tests::{deterministic_ko, make_state},
    state::{BattlePhase, SlotAction, TurnScratch},
};

fn play(ctx: StaticContext) -> Result<Interval> {
    let dir = Temp::new();
    let st = make_state(&ctx);
    let game = NativeGame::new(ctx)?;
    let mut g = PersistentGraph::open(&dir.0, game.region(st)?, CACHE)?;
    let mut bounds = Interval::UNKNOWN;
    for _ in 0..24 {
        if g.advance(&game, 1)? == 0 {
            break;
        }
        let next = g.summary(ROOT)?.bounds;
        assert_eq!(bounds.intersect(next)?, next);
        bounds = next;
    }
    g.checkpoint()?;
    drop(g);
    let audit = dir.audit()?;
    assert_eq!(audit.bounds, bounds);
    assert!(audit.proofs_checked >= 2);
    assert_eq!(audit.anomalies, 0);
    Ok(bounds)
}

#[test]
fn deterministic_and_stochastic_ko_agree_with_native_turn() -> Result<()> {
    let (mut ctx, _) = deterministic_ko();
    assert_eq!(play(ctx.clone())?, point(Score::ONE));
    ctx.sides[0].team[0].moves[0].accuracy = 75;
    ctx.sides[1].team[0].stats.atk = 200;
    let st = make_state(&ctx);
    let step = step_battle(
        &ctx,
        &st,
        &legal_side_actions(&ctx, &st, 0)[0],
        &legal_side_actions(&ctx, &st, 1)[0],
        &mut TurnScratch::new(),
    );
    let win: f64 = step
        .outcomes
        .iter()
        .filter(|o| o.terminal == Some(1.))
        .map(|o| o.prob)
        .sum();
    assert!((win - 0.75).abs() < 1e-12);
    let b = play(ctx)?;
    let target = Score::ratio_down(3, 4)?;
    assert!(b.lower <= target && target <= b.upper && b.upper.ticks() - b.lower.ticks() < 100_000);
    Ok(())
}

#[test]
fn forced_replacements_chain_and_multi_choice_switches_stay_decisions() -> Result<()> {
    for benches in [1, 2] {
        let (mut ctx, _) = deterministic_ko();
        let bench = ctx.sides[1].team[0].clone();
        ctx.sides[1].team.extend(vec![bench; benches]);
        let st = make_state(&ctx);
        let a = legal_side_actions(&ctx, &st, 0);
        let b = legal_side_actions(&ctx, &st, 1);
        let j = b
            .iter()
            .position(|act| matches!(act[0], SlotAction::Move { .. }))
            .unwrap();
        let raw = step_battle_dist(&ctx, &st, &a[0], &b[j], &mut TurnScratch::new());
        assert!(matches!(
            raw.outcomes[0].state.phase,
            BattlePhase::Switch { .. }
        ));
        let game = NativeGame::new(ctx.clone())?;
        let dir = Temp::new();
        let mut graph = PersistentGraph::open(&dir.0, game.region(st)?, CACHE)?;
        graph.advance(&game, 1)?;
        graph.open_cell(&game, ROOT, 0, j, 1)?;
        let child = graph.region(NodeId(2))?;
        let st = game.decode(&child)?;
        if benches == 1 {
            assert_eq!(st.phase, BattlePhase::Turn);
            assert_eq!(st.sides[1].active[0], 1);
            assert_eq!(play(ctx)?, point(Score::ONE));
        } else {
            assert!(matches!(st.phase, BattlePhase::Switch { .. }));
            assert!(matches!(
                game.expand(&child)?,
                Expansion::Sparse {
                    n_rows: 1,
                    n_cols: 2
                }
            ));
        }
    }
    Ok(())
}

#[test]
fn exact_unacted_equivalence_shares_only_matching_rows_or_columns() -> Result<()> {
    for slow in [0, 1] {
        let (mut ctx, _) = deterministic_ko();
        if slow == 0 {
            ctx.sides.swap(0, 1);
        }
        let p = &mut ctx.sides[slow].team[0];
        let mut other = p.moves[0].clone();
        other.base_power = 20;
        p.moves.push(other.clone());
        other.priority = 1;
        p.moves.push(other);
        let st = make_state(&ctx);
        let mut winners = vec![];
        for k in 0..2 {
            let a = legal_side_actions(&ctx, &st, 0);
            let b = legal_side_actions(&ctx, &st, 1);
            let step = step_battle(
                &ctx,
                &st,
                &a[if slow == 0 { k } else { 0 }],
                &b[if slow == 1 { k } else { 0 }],
                &mut TurnScratch::new(),
            );
            winners.push(step.outcomes[0].terminal);
        }
        assert_eq!(winners[0], winners[1]);
        let dir = Temp::new();
        let game = NativeGame::new(ctx)?;
        let mut g = PersistentGraph::open(&dir.0, game.region(st)?, CACHE)?;
        g.advance(&game, 1)?;
        let cell = g.open_cell(&game, ROOT, 0, 0, 1)?;
        assert_eq!(g.cell_info(ROOT, 1 - slow, slow)?, Some(cell));
        assert_eq!(g.cell_info(ROOT, 2 * (1 - slow), 2 * slow)?, None);
        g.advance(&game, 12)?;
        g.checkpoint()?;
        drop(g);
        let at =
            |r, c| schedule::Progress::inspect_quick(&dir.0, CACHE, &[(r, c, 0, 0)], false, None);
        assert_eq!(at(0, 0)?, at(1 - slow, slow)?);
        assert_eq!(dir.audit()?.anomalies, 0);
    }
    Ok(())
}

#[test]
fn doubles_cartesian_hp_cursor_widens_in_batches_across_restart() -> Result<()> {
    let (mut ctx, _) = deterministic_ko();
    ctx.game_type = GameType::Doubles;
    ctx.active_count = 2;
    for (s, side) in ctx.sides.iter_mut().enumerate() {
        let p = &mut side.team[0];
        p.max_hp = 600;
        p.stats.spe = 150 - 30 * s as u16;
        p.stats.atk = 150;
        p.moves[0].base_power = 120;
        // Exercise the fully opaque high-fanout fallback.
        p.moves[0].opt_hp_monotone = 3;
        let mut partner = p.clone();
        partner.stats.spe -= 10;
        side.team.push(partner);
    }
    let st = make_state(&ctx);
    let action = |side| {
        legal_side_actions(&ctx,&st,side).iter().position(|a|a.iter().all(|slot|
        matches!(*slot,SlotAction::Move{slot,target_side:Some(s),target_slot:Some(t),..} if s as usize!=side && slot==t))).unwrap()
    };
    let (r, c) = (action(0), action(1));
    let dir = Temp::new();
    let (game, mut g) = NativeGame::start(
        &dir.0,
        &encode_static_context(&ctx),
        &encode_persistent_state(&st),
        CACHE,
    )?;
    g.advance(&game, 1)?;
    assert_eq!(g.node_count(), 1);
    assert!(g.cell_info(ROOT, r, c)?.is_none());
    let one = g.open_cell(&game, ROOT, r, c, 5)?;
    assert!(one.total >= 38_850, "{one:?}");
    assert_eq!(one.materialized, 5);
    assert!(one.cursor_bytes < 128 * 1024);
    assert_eq!(g.node_count(), 6);
    assert!(one.mass > Score::ZERO && one.mass < Score::ONE);
    let first = g.region(NodeId(2))?;
    g.checkpoint()?;
    drop(g);
    let (game, mut g) = NativeGame::resume(&dir.0, CACHE)?;
    assert_eq!(g.cell_info(ROOT, r, c)?, Some(one));
    let two = g.open_cell(&game, ROOT, r, c, 7)?;
    assert_eq!(two.materialized, 12);
    assert_eq!(two.id, one.id);
    assert!(two.mass > one.mass && two.mass <= Score::ONE);
    assert_eq!(g.region(NodeId(2))?, first);
    assert_eq!(g.node_count(), 13);
    assert_eq!(g.summary(ROOT)?.bounds, Interval::UNKNOWN);
    g.checkpoint()?;
    drop(g);
    // These opaque events all intern distinct, unsplit children. The first
    // five precede the restart and the next seven form a newer batch.
    for event in [0, 4, 5, 11] {
        for side in [0, 1] {
            let dump = schedule::Progress::inspect_quick(
                &dir.0,
                CACHE,
                &[(r, c, event, side)],
                true,
                None,
            )?;
            assert!(dump.starts_with(&format!("node={} ", event + 2)));
        }
    }
    assert!(
        schedule::Progress::inspect_quick(&dir.0, CACHE, &[(r, c, 12, 0)], true, None).is_err()
    );
    assert_eq!(dir.audit()?.anomalies, 0);
    Ok(())
}

#[test]
fn cli_checkpoints_resumes_inspects_and_verifies_context_bound_store() -> Result<()> {
    let dir = Temp::new();
    let (mut ctx, st) = deterministic_ko();
    fs::write(dir.0.join("input.ctx"), encode_static_context(&ctx))?;
    fs::write(dir.0.join("input.state"), encode_persistent_state(&st))?;
    let run = |cmd: &str| {
        let mut args = cmd.split_whitespace().map(String::from).collect::<Vec<_>>();
        args.extend([
            "--store".into(),
            dir.0.to_string_lossy().into_owned(),
            "--ram-mib".into(),
            "1".into(),
        ]);
        if matches!(args[0].as_str(), "start" | "verify") {
            for (flag, name) in [("--context", "input.ctx"), ("--state", "input.state")] {
                args.extend([flag.into(), dir.0.join(name).to_string_lossy().into_owned()]);
            }
        }
        cli::run(args.into_iter(), &false.into())
    };
    assert!(run("start --units 1")?.contains("units=1"));
    assert!(run("inspect")?.contains("opened_groups=0"));
    assert!(
        run("resume --units 0 --quick-status --upper-mix --short-lines --upper-column 0")?
            .contains("audit=pending")
    );
    assert!(run("resume --budget-seconds 0")?.contains("worked=0"));
    assert!(run("resume --units 10 --upper-column 0")?.contains("stop=closed"));
    let audited = run("inspect --cells")?;
    assert!(audited.contains("proofs_checked=2 anomalies=0"));
    assert!(audited.contains("cell 0 0 "));
    let quick = run("inspect --quick-status --cells")?;
    assert!(quick.starts_with("node=1 "));
    assert!(quick.contains("audit=pending"));
    assert!(quick.lines().skip(1).eq(audited.lines().skip(1)));
    assert_eq!(
        run("inspect --quick-status")?,
        quick.lines().next().unwrap()
    );
    assert!(run("inspect --quick-status --actions").is_err());
    assert!(run("inspect --path 0,0,0,0").is_err());
    assert!(run("verify")?.contains("proofs_checked=2 anomalies=0"));
    assert!(run("verify")?.contains("width_lt_20pct=true"));
    let mut different = st.clone();
    different.sides[0].pokemon[0].pp[0] = 0;
    fs::write(
        dir.0.join("input.state"),
        encode_persistent_state(&different),
    )?;
    assert!(matches!(
        run("verify"),
        Err(Error::Invalid("input state mismatch"))
    ));
    ctx.sides[0].team[0].stats.atk -= 1;
    fs::write(dir.0.join("ctx.bin"), encode_static_context(&ctx))?;
    assert!(matches!(
        run("resume --units 1"),
        Err(Error::Invalid("context or engine mismatch"))
    ));
    Ok(())
}

#[test]
fn full_cursor_distribution_matches_concrete_native_damage_rolls() -> Result<()> {
    use std::collections::BTreeMap;
    let (mut ctx, _) = deterministic_ko();
    for side in &mut ctx.sides {
        let mon = &mut side.team[0];
        mon.max_hp = 400;
        mon.stats.atk = 140;
        mon.moves[0].base_power = 85;
        mon.moves[0].opt_hp_monotone = 3;
    }
    let state = make_state(&ctx);
    let game = NativeGame::new(ctx.clone())?;
    let root = game.region(state.clone())?;
    let mut native = BTreeMap::<Vec<u8>, f64>::new();
    let step = step_battle(
        &ctx,
        &state,
        &legal_side_actions(&ctx, &state, 0)[0],
        &legal_side_actions(&ctx, &state, 1)[0],
        &mut TurnScratch::new(),
    );
    for o in step.outcomes {
        *native.entry(game.region(o.state)?.canonical).or_default() += o.prob;
    }
    let chance = game.open_cell(&root, 0, 0)?;
    assert!(chance.total > 100);
    let mut cursor = BTreeMap::<Vec<u8>, u64>::new();
    for i in (0..chance.total).step_by(13) {
        let n = (chance.total - i).min(13);
        for o in game.materialize(&root, &chance.data, i, n as usize)? {
            *cursor.entry(o.successor.canonical).or_default() += o.probability_lower.ticks();
        }
    }
    assert_eq!(native.len(), cursor.len());
    let mass = cursor.values().sum::<u64>();
    assert!(mass <= S && S - mass < 1_000_000);
    for (key, prob) in native {
        let p = cursor[&key] as f64 / S as f64;
        assert!(
            p <= prob && prob - p < 1e-12,
            "certified={p}, native={prob}"
        );
    }
    Ok(())
}

#[test]
fn inline_strategies_replay_both_sides_against_all_opposing_moves() -> Result<()> {
    for side in 0..2 {
        let (mut ctx, _) = deterministic_ko();
        let other = &mut ctx.sides[1].team[0];
        other.moves.push(other.moves[0].clone());
        other.stats.atk = 200;
        ctx.sides[0].team[0].moves[0].accuracy = 75;
        ctx.sides.swap(0, side);
        let dir = Temp::new();
        let context = encode_static_context(&ctx);
        let state = encode_persistent_state(&make_state(&ctx));
        let (game, mut graph) = NativeGame::start(&dir.0, &context, &state, CACHE)?;
        graph.advance(&game, 1)?;
        let root = graph.summary(ROOT)?;
        assert!(tactics::try_publish(&mut graph.store, &game, root, side)?);
        let claim = graph.summary(ROOT)?.bounds;
        let gain = if side == 0 {
            claim.lower.ticks()
        } else {
            S - claim.upper.ticks()
        };
        assert!(gain <= S / 4 * 3 && gain > S / 4 * 3 - 100_000);
        graph.checkpoint()?;
        drop(graph);
        assert_eq!(dir.audit()?.bounds, claim);
        assert_eq!(
            verify::verify_native(&dir.0, CACHE, &context, &state)?.bounds,
            claim
        );
        let (game, mut graph) = NativeGame::resume(&dir.0, CACHE)?;
        graph.advance(&game, 30)?;
        graph.checkpoint()?;
        drop(graph);
        let next = verify::verify_native(&dir.0, CACHE, &context, &state)?.bounds;
        assert_eq!(claim.intersect(next)?, next);
        assert!(next.upper.ticks() - next.lower.ticks() < 100_000);
    }
    Ok(())
}
