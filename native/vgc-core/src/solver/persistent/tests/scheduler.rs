use super::*;

struct Branches {
    // One deterministic continuation per root pair, followed by single
    // action descendants. Terminal IDs are 1, 2 and 3 (win, loss and draw).
    rows: Vec<Vec<u32>>,
    order: Vec<usize>,
}

impl Game for Branches {
    fn action_order(&self, r: &Region, side: usize, count: usize) -> Result<Vec<usize>> {
        Ok(if number(r) == 0 && side == 0 {
            self.order.clone()
        } else {
            (0..count).collect()
        })
    }
    fn expand(&self, r: &Region) -> Result<Expansion> {
        Ok(match number(r) {
            0 => Expansion::Sparse {
                n_rows: self.rows.len(),
                n_cols: self.rows[0].len(),
            },
            1 => Expansion::Terminal(Score::ONE),
            2 => Expansion::Terminal(Score::ZERO),
            3 => Expansion::Terminal(half()),
            _ => Expansion::Sparse {
                n_rows: 1,
                n_cols: 1,
            },
        })
    }
    fn open_cell(&self, r: &Region, row: usize, col: usize) -> Result<Chance> {
        let child = match number(r) {
            0 => self.rows[row][col],
            n => n - 3,
        };
        Ok(Chance {
            rows: vec![row],
            cols: vec![col],
            total: 1,
            data: child.to_le_bytes().into(),
        })
    }
    fn materialize(&self, _: &Region, data: &[u8], _: u64, count: usize) -> Result<Vec<Outcome>> {
        assert_eq!(count, 1);
        Ok(vec![edge(
            u32::from_le_bytes(data.try_into().unwrap()),
            Score::ONE,
        )])
    }
}

#[test]
fn tactical_stall_is_preempted_and_grandchildren_are_charged_to_its_reply() -> Result<()> {
    let game = Branches {
        rows: vec![vec![19], vec![30002]],
        order: vec![1, 0],
    };
    let dir = Temp::new();
    let mut g = dir.open();
    g.set_target(half())?;
    g.advance(&game, 2)?;
    assert!(g.cell_info(ROOT, 1, 0)?.is_some());
    assert!(g.cell_info(ROOT, 0, 0)?.is_none());
    let mut parked = false;
    for _ in 0..160 {
        g.advance(&game, 1)?;
        let a = g.obligation(1, 0)?;
        if a.until > g.generation().0 && a.parks > 0 && a.deep >= 5 {
            parked = true;
        }
        if g.summary(ROOT)?.bounds.lower == Score::ONE {
            break;
        }
    }
    assert!(parked);
    assert!(g.obligation(0, 0)?.deep > 0);
    let p = g.progress()?;
    assert_eq!(p.root.bounds, point(Score::ONE));
    assert_eq!(p.weights, vec![1, 0]);
    assert!(p.max_depth >= 7);
    assert_eq!(
        g.obligation(0, 0)?.units + g.obligation(1, 0)?.units,
        p.generation.0 - 1
    );
    assert!(p.charged.iter().all(|&n| n > 0), "{p:?}");
    g.checkpoint()?;
    drop(g);
    assert_eq!(dir.audit()?.bounds, point(Score::ONE));
    Ok(())
}

#[test]
fn binding_replies_require_iterative_three_row_repair_with_distractors() -> Result<()> {
    let game = Branches {
        rows: vec![
            vec![1, 2, 2],
            vec![2, 1, 2],
            vec![2, 2, 1],
            vec![2; 3],
            vec![2; 3],
        ],
        order: vec![0, 3, 1, 4, 2],
    };
    let dir = Temp::new();
    let mut g = dir.open();
    let target = Score::ratio_down(3, 10)?;
    g.set_target(target)?;
    let mut sizes = vec![];
    let mut last = u128::MAX;
    for _ in 0..100 {
        if g.advance(&game, 1)? == 0 {
            break;
        }
        let p = g.progress()?;
        sizes.push(p.weights.iter().filter(|&&w| w > 0).count());
        assert!(p.coverage.deficit <= last);
        last = p.coverage.deficit;
    }
    assert!(sizes.contains(&2) && sizes.contains(&3), "{sizes:?}");
    let p = g.progress()?;
    assert_eq!(p.weights, vec![1, 1, 1, 0, 0]);
    assert_eq!(p.coverage.reached, 3);
    assert_eq!(p.coverage.deficit, 0);
    assert_eq!(p.root.bounds.lower, Score::ratio_down(1, 3)?);
    assert_eq!(g.refuted_rows()?, vec![0, 1, 2, 3, 4]);
    g.checkpoint()?;
    drop(g);
    let report = dir.audit()?;
    assert_eq!(report.anomalies, 0);
    assert_eq!(report.bounds, p.root.bounds);
    Ok(())
}

#[test]
fn upper_refutation_redirects_lower_without_removing_the_refuted_action() -> Result<()> {
    let game = Branches {
        rows: vec![vec![30001, 2], vec![3, 3]],
        order: vec![0, 1],
    };
    let dir = Temp::new();
    let mut g = dir.open();
    g.set_target(half())?;
    for _ in 0..50 {
        g.advance(&game, 1)?;
        if g.refuted_rows()?.contains(&0) {
            break;
        }
    }
    assert_eq!(g.refuted_rows()?, vec![0]);
    let evidence = g.cell_info(ROOT, 0, 1)?.unwrap();
    assert!(g.obligation(0, 1)?.by_class[schedule::Class::Upper as usize] > 0);
    let lower_at_refutation = g.obligation(0, 0)?.by_class[schedule::Class::Lower as usize];
    g.advance(&game, 40)?;
    assert_eq!(g.cell_info(ROOT, 0, 1)?, Some(evidence));
    assert_eq!(
        g.obligation(0, 0)?.by_class[schedule::Class::Lower as usize],
        lower_at_refutation
    );
    let p = g.progress()?;
    assert_eq!(p.root.bounds, point(half()));
    assert_eq!(p.root.n_rows, 2);
    assert_eq!(p.weights, vec![0, 1]);
    g.checkpoint()?;
    drop(g);
    assert_eq!(dir.audit()?.bounds, p.root.bounds);
    Ok(())
}

#[test]
fn deep_spill_and_split_checkpoints_preserve_accounts_and_fixed_deficit() -> Result<()> {
    let game = Branches {
        rows: vec![vec![3301]],
        order: vec![0],
    };
    let full = Temp::new();
    let split = Temp::new();
    let t = Score::ratio_down(2, 5)?;
    let mut a = full.open();
    a.set_target(t)?;
    let worked = a.advance(&game, 4000)?;
    let expected = a.progress()?;
    assert!(expected.max_depth > 1000 && expected.evictions > 0 && a.cache_stats().disk_runs > 0);
    assert_eq!(expected.root.bounds, point(Score::ONE));
    let account = a.obligation(0, 0)?;
    a.checkpoint()?;
    drop(a);
    let mut used = 0;
    let mut previous = u128::MAX;
    for n in [13, 1180, 1100, 1707] {
        let mut b = split.open();
        if used == 0 {
            b.set_target(t)?;
        }
        used += b.advance(&game, n)?;
        let current = b.coverage(&[1], t)?.deficit;
        assert!(current <= previous);
        previous = current;
        assert_eq!(b.progress()?.target, t);
        b.checkpoint()?;
    }
    assert_eq!(worked, used);
    assert_eq!(previous, 0);
    let mut b = split.open();
    let actual = b.progress()?;
    assert_eq!(actual.charged, expected.charged);
    assert_eq!(actual.root, expected.root);
    assert_eq!(actual.max_depth, expected.max_depth);
    assert_eq!(b.obligation(0, 0)?, account);
    drop(b);
    for name in ["facts.seg", "proofs.seg", "queue"] {
        assert_eq!(fs::read(full.0.join(name))?, fs::read(split.0.join(name))?);
    }
    assert_eq!(full.audit()?, split.audit()?);
    Ok(())
}

struct Skew;
impl Game for Skew {
    fn expand(&self, r: &Region) -> Result<Expansion> {
        match number(r) {
            1 => Ok(Expansion::Terminal(Score::ONE)),
            _ => Ok(Expansion::Sparse {
                n_rows: 1,
                n_cols: 1,
            }),
        }
    }
    fn open_cell(&self, r: &Region, _: usize, _: usize) -> Result<Chance> {
        Ok(Chance {
            rows: vec![0],
            cols: vec![0],
            total: if number(r) == 0 { 2 } else { 1 },
            data: vec![],
        })
    }
    fn materialize(&self, r: &Region, _: &[u8], _: u64, _: usize) -> Result<Vec<Outcome>> {
        if number(r) == 0 {
            Ok(vec![
                edge(2, Score::ratio_down(3, 4)?),
                edge(1, Score::ratio_down(1, 4)?),
            ])
        } else {
            Ok(vec![edge(number(r) + 1, Score::ONE)])
        }
    }
}

#[test]
fn smaller_chance_sibling_is_not_starved_by_an_infinite_descent() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.set_target(half())?;
    g.advance(&Skew, 120)?;
    let p = g.progress()?;
    assert!(p.max_depth > 10);
    assert_eq!(p.root.bounds.lower, Score::ratio_down(1, 4)?);
    assert_eq!(p.coverage.deficit, (S / 4) as u128);
    assert!(p.line(&dir.0)?.contains("completion=50.0000%"));
    assert!(g.hypothesis(0).unwrap().parks > 0);
    g.checkpoint()?;
    drop(g);
    assert_eq!(dir.audit()?.bounds, p.root.bounds);
    Ok(())
}

#[test]
fn dashboard_and_periodic_checkpoints_keep_a_decimal_target_on_resume() -> Result<()> {
    use crate::{
        abi::{encode_persistent_state, encode_static_context},
        solver::search::tests::deterministic_ko,
    };
    let (ctx, state) = deterministic_ko();
    let dir = Temp::new();
    let store = dir.0.join("proof");
    let context = dir.0.join("game.ctx");
    let root = dir.0.join("game.state");
    fs::write(&context, encode_static_context(&ctx))?;
    fs::write(&root, encode_persistent_state(&state))?;
    let run = |cmd: &str| {
        let mut args: Vec<_> = cmd.split_whitespace().map(String::from).collect();
        args.extend(["--store".into(), store.to_string_lossy().into_owned()]);
        if args[0] == "start" {
            args.extend([
                "--context".into(),
                context.to_string_lossy().into_owned(),
                "--state".into(),
                root.to_string_lossy().into_owned(),
            ]);
        }
        cli::run(args.into_iter(), &false.into())
    };
    let start=run("start --units 1 --target-score 0.005 --report-every-seconds 0.000000001 --checkpoint-every-seconds 0.000000001")?;
    assert!(start.contains("full=[0.0000%, 100.0000%] target=0.5000%"));
    let before = run("inspect")?;
    assert!(before.contains("completion=0.0000%"));
    let end=run("resume --units 5 --report-every-seconds 0.000000001 --checkpoint-every-seconds 0.000000001")?;
    assert!(
        end.contains("positive_replies=1/1 target_replies=1/1 completion=100.0000% best_deficit=0")
    );
    let after = run("inspect")?;
    assert!(after.contains("full=[100.0000%, 100.0000%] target=0.5000%"));
    assert!(after.contains("proofs_checked=2 anomalies=0"));
    for key in ["cache_evictions=", "cache_misses="] {
        let field = |line: &str| {
            line.split_whitespace()
                .find(|x| x.starts_with(key))
                .unwrap()
                .to_owned()
        };
        assert_eq!(field(&after), field(&end));
    }
    assert!(run("resume --units 0 --target-score 0.25")?.contains("target=25.0000%"));
    Ok(())
}

#[test]
fn torn_schedule_tail_recovers_graph_and_obligation_at_the_same_fence() -> Result<()> {
    let dir = Temp::new();
    let mut graph = dir.open();
    graph.set_target(half())?;
    graph.advance(&Skew, 24)?;
    graph.checkpoint()?;
    let earlier = graph.obligation(0, 0)?;
    let root = graph.summary(ROOT)?;
    graph.set_target(Score::ONE)?;
    graph.advance(&Skew, 21)?;
    graph.checkpoint()?;
    drop(graph);
    let f = File::options()
        .write(true)
        .open(dir.0.join("schedule.seg"))?;
    f.set_len(f.metadata()?.len() - 1)?;
    let mut resumed = dir.open();
    assert_eq!(resumed.generation(), Generation(24));
    assert_eq!(resumed.summary(ROOT)?, root);
    assert_eq!(resumed.obligation(0, 0)?, earlier);
    assert_eq!(resumed.progress()?.target, half());
    assert_eq!(resumed.advance(&Skew, 7)?, 7);
    resumed.checkpoint()?;
    drop(resumed);
    assert_eq!(dir.audit()?.anomalies, 0);
    Ok(())
}

#[test]
fn a_thousand_open_groups_use_compact_deltas_and_local_reads() -> Result<()> {
    let game = Branches {
        rows: (0..62)
            .map(|r| (0..80).map(|c| 30001 + 100 * r + c).collect())
            .collect(),
        order: (0..62).collect(),
    };
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&game, 1)?;
    for i in 0..1024 {
        g.open_cell(&game, ROOT, i / 80, i % 80, 1)?;
    }
    // Includes the canonical 128-byte state, cursor, reverse link,
    // batch and revision for every group, with no root proof yet.
    assert!(fs::metadata(dir.0.join("facts.seg"))?.len() < 512 * 1024);
    let start = g.cache_stats();
    assert_eq!(g.advance(&game, 16)?, 16);
    assert!(g.cache_stats().payload_misses - start.payload_misses < 128);
    g.checkpoint()?;
    drop(g);
    let mut resumed = dir.open();
    assert_eq!(resumed.cell_info(ROOT, 12, 63)?.unwrap().materialized, 1);
    assert_eq!(resumed.advance(&game, 16)?, 16);
    assert!(resumed.progress()?.max_depth >= 6);
    Ok(())
}

struct Wide;
impl Game for Wide {
    fn expand(&self, r: &Region) -> Result<Expansion> {
        Ok(if number(r) == 10 {
            Expansion::Terminal(Score::ONE)
        } else {
            Expansion::Sparse {
                n_rows: 62,
                n_cols: 80,
            }
        })
    }
    fn action_order(&self, _: &Region, _: usize, count: usize) -> Result<Vec<usize>> {
        Ok((0..count).rev().collect())
    }
    fn open_cell(&self, r: &Region, row: usize, col: usize) -> Result<Chance> {
        let to = if (row, col) == (61, 79) {
            number(r) + 1
        } else {
            100 + number(r)
        };
        Ok(Chance {
            rows: vec![row],
            cols: vec![col],
            total: 1,
            data: to.to_le_bytes().to_vec(),
        })
    }
    fn materialize(&self, _: &Region, data: &[u8], _: u64, _: usize) -> Result<Vec<Outcome>> {
        Ok(vec![edge(
            u32::from_le_bytes(data.try_into().unwrap()),
            Score::ONE,
        )])
    }
}

#[test]
fn wide_decisions_reach_tactical_terminal_in_a_burst_across_restart() -> Result<()> {
    let full = Temp::new();
    let split = Temp::new();
    for (dir, parts) in [(&full, &[96][..]), (&split, &[11, 17, 23, 45][..])] {
        for &n in parts {
            let mut g = dir.open();
            assert_eq!(g.advance(&Wide, n)?, n);
            g.checkpoint()?;
        }
        let groups = PersistentGraph::inspect(&dir.0, CACHE)?.3;
        assert!(groups <= 8, "opened {groups} root groups");
        let mut g = dir.open();
        let mut terminal = false;
        for i in 1..=g.node_count() {
            if number(&g.region(NodeId(i))?) == 10 {
                terminal = g.summary(NodeId(i))?.bounds == point(Score::ONE);
            }
        }
        assert!(terminal);
        assert!(g.progress()?.max_depth >= 10);
        for c in 0..77 {
            assert_eq!(
                g.obligation(61, c)?.by_class[schedule::Class::Upper as usize],
                0
            );
        }
    }
    for name in ["facts.seg", "proofs.seg", "queue"] {
        assert_eq!(fs::read(full.0.join(name))?, fs::read(split.0.join(name))?);
    }
    assert_eq!(full.audit()?, split.audit()?);
    Ok(())
}

// A root with one move hands the proof to a wide decision one ply down.
// Its first reply has a large tail after a single decisive high-mass term.
// Its second reply needs another decision before it pays off.
struct InternalReplies {
    upper: bool,
}

impl Game for InternalReplies {
    fn expand(&self, r: &Region) -> Result<Expansion> {
        Ok(match number(r) {
            1 | 2 => Expansion::Terminal(if self.upper { Score::ZERO } else { Score::ONE }),
            10 if self.upper => Expansion::Sparse {
                n_rows: 2,
                n_cols: 1,
            },
            10 => Expansion::Sparse {
                n_rows: 1,
                n_cols: 2,
            },
            _ => Expansion::Sparse {
                n_rows: 1,
                n_cols: 1,
            },
        })
    }
    fn open_cell(&self, r: &Region, row: usize, col: usize) -> Result<Chance> {
        let (total, to) = match (number(r), row + col) {
            (0, _) => (1, 10),
            (10, 0) => (38850, 1),
            (10, 1) => (1, 11),
            (11, _) => (1, 2),
            _ => unreachable!(),
        };
        Ok(Chance {
            rows: vec![row],
            cols: vec![col],
            total,
            data: vec![to],
        })
    }
    fn materialize(
        &self,
        r: &Region,
        data: &[u8],
        start: u64,
        count: usize,
    ) -> Result<Vec<Outcome>> {
        let wide = number(r) == 10 && data[0] == 1;
        let tail = Score::ratio_down(1, 2 * 38849)?;
        Ok((start..start + count as u64)
            .map(|i| {
                let p = if !wide {
                    Score::ONE
                } else if i == 0 {
                    half()
                } else {
                    tail
                };
                edge(data[0] as u32, p)
            })
            .collect())
    }
}

fn cover_internal_replies(upper: bool) -> Result<()> {
    let game = InternalReplies { upper };
    let dir = Temp::new();
    let mut g = dir.open();
    g.set_target(Score::ratio_down(1, 4)?)?;
    let decision = NodeId(2);
    for _ in 0..60 {
        g.advance(&game, 1)?;
        let b = g.summary(ROOT)?.bounds;
        if (upper && b.upper < Score::ONE) || (!upper && b.lower > Score::ZERO) {
            break;
        }
    }
    let b = g.summary(ROOT)?.bounds;
    if upper {
        assert!(b.upper <= half());
    } else {
        assert!(b.lower >= half());
    }
    let first = g.cell_info(decision, 0, 0)?.unwrap();
    assert!(first.mass >= half() && first.materialized < first.total);
    assert_eq!(
        g.cell_info(decision, usize::from(upper), usize::from(!upper))?
            .unwrap()
            .materialized,
        1
    );
    assert!(g.progress()?.max_depth >= 3);
    g.checkpoint()?;
    drop(g);
    let audit = dir.audit()?;
    assert_eq!(audit.bounds, b);
    assert_eq!(audit.anomalies, 0);
    Ok(())
}

#[test]
fn partial_lower_gain_moves_to_second_column_and_reaches_root() -> Result<()> {
    cover_internal_replies(false)
}

#[test]
fn partial_upper_gain_moves_to_second_row_and_reaches_root() -> Result<()> {
    cover_internal_replies(true)
}

struct LoopWithExit;
impl Game for LoopWithExit {
    fn expand(&self, r: &Region) -> Result<Expansion> {
        Ok(match number(r) {
            3 => Expansion::Terminal(Score::ONE),
            _ => Expansion::Sparse {
                n_rows: 1,
                n_cols: 1,
            },
        })
    }
    fn open_cell(&self, r: &Region, _: usize, _: usize) -> Result<Chance> {
        Ok(Chance {
            rows: vec![0],
            cols: vec![0],
            data: vec![],
            total: if number(r) == 2 { 2 } else { 1 },
        })
    }
    fn materialize(&self, r: &Region, _: &[u8], _: u64, _: usize) -> Result<Vec<Outcome>> {
        Ok(if number(r) == 2 {
            vec![
                edge(1, Score::ratio_down(255, 256)?),
                edge(3, Score::ratio_down(1, 256)?),
            ]
        } else {
            vec![edge(number(r) + 1, Score::ONE)]
        })
    }
}

#[test]
fn expensive_back_edge_cannot_hide_a_shallow_exit_after_restart() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&LoopWithExit, 6)?;
    g.checkpoint()?;
    drop(g);
    let mut g = dir.open();
    // The very next descent must choose the rare exit. Once its proof
    // propagates, the same node may legitimately be visited on a new path.
    g.advance(&LoopWithExit, 1)?;
    assert_eq!(g.summary(NodeId(2))?.visits, 1);
    assert_eq!(g.summary(NodeId(4))?.bounds, point(Score::ONE));
    g.advance(&LoopWithExit, 7)?;
    let p = g.progress()?;
    assert!(p.root.bounds.lower >= Score::ratio_down(1, 256)?);
    assert_eq!(p.max_depth, 3);
    g.checkpoint()?;
    drop(g);
    assert_eq!(dir.audit()?.anomalies, 0);
    Ok(())
}

#[test]
fn first_horizon_checks_an_alternate_reply_before_extending_the_line() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    for _ in 0..20 {
        g.advance(&Wide, 1)?;
        if g.progress()?.max_depth == 3 {
            break;
        }
    }
    assert_eq!(g.progress()?.max_depth, 3);
    g.checkpoint()?;
    drop(g);
    let mut g = dir.open();
    let parent = (1..=g.node_count())
        .map(NodeId)
        .find(|&id| number(&g.region(id).unwrap()) == 2)
        .unwrap();
    for _ in 0..10 {
        g.advance(&Wide, 1)?;
        let extra_reply =
            g.cell_info(parent, 61, 78)?.is_some() || g.cell_info(parent, 60, 79)?.is_some();
        if extra_reply {
            assert_eq!(g.progress()?.max_depth, 3);
            return Ok(());
        }
    }
    panic!("the depth-two decision received no sibling probe");
}

#[test]
fn upper_prefers_one_successor_that_covers_two_unanswered_rows() -> Result<()> {
    let game = Branches {
        rows: vec![vec![5], vec![2], vec![2]],
        order: vec![0, 1, 2],
    };
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&game, 1)?;
    for r in 0..3 {
        g.open_cell(&game, ROOT, r, 0, 1)?;
    }
    assert_eq!(g.progress()?.upper_covered, 0);
    g.advance(&game, 2)?;
    let upper = schedule::Class::Upper as usize;
    assert_eq!(g.obligation(0, 0)?.by_class[upper], 0);
    assert_eq!(
        g.obligation(1, 0)?.by_class[upper] + g.obligation(2, 0)?.by_class[upper],
        1
    );
    assert_eq!(g.progress()?.upper_covered, 2);
    g.advance(&game, 8)?;
    g.checkpoint()?;
    drop(g);
    assert_eq!(dir.audit()?.bounds, point(Score::ZERO));
    Ok(())
}

#[test]
fn fractional_completion_runs_once_per_lower_view_across_restarts() -> Result<()> {
    // With T=.42 the ideal share of row zero is .42. Two greedy
    // additions reach .4, and restarting from that mixture would keep
    // refining it despite the unchanged diagonal evidence.
    let game = Branches {
        rows: vec![vec![1, 30001], vec![60001, 3]],
        order: vec![0, 1],
    };
    let full = Temp::new();
    let split = Temp::new();
    for (dir, parts) in [(&full, &[128][..]), (&split, &[1, 11, 27, 89][..])] {
        let mut g = dir.open();
        g.set_target(Score::ratio_down(42, 100)?)?;
        g.advance(&game, 1)?;
        for (r, terminal) in [(0, 1), (1, 3)] {
            let child = g.store.intern(&state(terminal))?;
            g.store.tick();
            graph::expand(&mut g.store, child, game.expand(&state(terminal))?)?;
            graph::backup(&mut g.store, child)?;
            g.open_cell(&game, ROOT, r, r, 1)?;
        }
        for (i, &units) in parts.iter().enumerate() {
            if i != 0 {
                drop(g);
                g = dir.open();
            }
            for _ in 0..units {
                assert_eq!(g.advance(&game, 1)?, 1);
                assert_eq!(g.scheduler.best, [2, 3]);
            }
            for _ in 0..3 {
                assert_eq!(g.progress()?.weights, [2, 3]);
            }
            assert_eq!(g.root.as_ref().unwrap().repair_passes, 1);
            g.checkpoint()?;
        }
        drop(g);
        let audit = dir.audit()?;
        assert_eq!(audit.bounds.lower, Score::ratio_down(1, 3)?);
        assert_eq!(audit.anomalies, 0);
    }
    for file in ["facts.seg", "proofs.seg", "queue", "summary.pages"] {
        assert!(
            fs::read(full.0.join(file))? == fs::read(split.0.join(file))?,
            "{file}"
        );
    }
    Ok(())
}

#[test]
fn upper_escapes_a_parked_counter_and_widens_past_three_columns() -> Result<()> {
    // Only col 0 covers row 0. On row 1 the first three columns lead
    // into long unproductive chains, while col 3 immediately covers it.
    let game = Branches {
        rows: vec![vec![2, 1, 1, 1], vec![30001, 60001, 90001, 2]],
        order: vec![0, 1],
    };
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&game, 1)?;
    let child = g.store.intern(&state(2))?;
    g.store.tick();
    graph::expand(&mut g.store, child, game.expand(&state(2))?)?;
    graph::backup(&mut g.store, child)?;
    g.open_cell(&game, ROOT, 0, 0, 1)?;
    assert_eq!(g.progress()?.upper_covered, 1);
    assert_eq!(g.summary(ROOT)?.bounds.upper, Score::ONE);
    let upper = schedule::Class::Upper as usize;
    let mut switched_during_cooldown = false;
    for _ in 0..1000 {
        let counter = g.obligation(1, 0)?;
        let parked = counter.until > g.scheduler.round;
        let charged = g.scheduler.charged[upper];
        g.advance(&game, 1)?;
        if parked && g.scheduler.charged[upper] > charged {
            assert_eq!(g.obligation(1, 0)?.by_class[upper], counter.by_class[upper]);
            switched_during_cooldown = true;
        }
        if g.summary(ROOT)?.bounds.upper < Score::ONE {
            break;
        }
    }
    assert!(switched_during_cooldown);
    for c in 0..3 {
        let a = g.obligation(1, c)?;
        assert!(a.parks > 0, "col {c}: {a:?}");
    }
    assert!(g.obligation(1, 3)?.by_class[upper] > 0);
    let summary = g.summary(ROOT)?;
    assert_eq!(summary.bounds.upper, half());
    let rev = sparse::Revision::load(&mut g.store, summary)?;
    let y = rev.weights().1;
    assert!(y[0] > 0 && y[0] == y[3] && y[1] == 0 && y[2] == 0);
    g.checkpoint()?;
    drop(g);
    let audit = dir.audit()?;
    assert_eq!(audit.bounds, summary.bounds);
    assert_eq!(audit.anomalies, 0);
    Ok(())
}

// One exact successor, then a 64-reply decision. The first pair leads
// to twenty layers of forks: deferring at the nearest fork alone never
// comes back to the wide decision in time. The other action covers
// reply zero, while only the tactical action covers replies 1..63.
struct Tunnel {
    upper: bool,
    refuted: bool,
}

impl Tunnel {
    fn pair(&self, action: usize, reply: usize) -> (usize, usize) {
        if self.upper {
            (reply, action)
        } else {
            (action, reply)
        }
    }
}

impl Game for Tunnel {
    fn expand(&self, r: &Region) -> Result<Expansion> {
        let (n_rows, n_cols) = self.pair(2, 64);
        let good = if self.upper { Score::ZERO } else { Score::ONE };
        let bad = if self.upper { Score::ONE } else { Score::ZERO };
        Ok(match number(r) {
            0 => Expansion::Sparse {
                n_rows: 1,
                n_cols: 1,
            },
            1 => Expansion::Sparse { n_rows, n_cols },
            2 => Expansion::Terminal(good),
            3 | 84.. => Expansion::Terminal(bad),
            _ => Expansion::Sparse {
                n_rows: 2,
                n_cols: 2,
            },
        })
    }

    fn open_cell(&self, r: &Region, row: usize, col: usize) -> Result<Chance> {
        let (action, reply) = self.pair(row, col);
        let child = match number(r) {
            0 => 1,
            1 if self.refuted => {
                if action == 0 {
                    3
                } else {
                    2
                }
            }
            1 => match (action, reply) {
                (0, 0) => 4,
                (0, _) | (1, 0) => 2,
                _ => 3,
            },
            n => (n / 4 + 1) * 4 + (2 * row + col) as u32,
        };
        Ok(Chance {
            rows: vec![row],
            cols: vec![col],
            data: child.to_le_bytes().to_vec(),
            total: 1,
        })
    }

    fn materialize(&self, _: &Region, data: &[u8], _: u64, count: usize) -> Result<Vec<Outcome>> {
        assert_eq!(count, 1);
        Ok(vec![edge(
            u32::from_le_bytes(data.try_into().unwrap()),
            Score::ONE,
        )])
    }
}

fn preempt_tunnel(upper: bool) -> Result<()> {
    let game = Tunnel {
        upper,
        refuted: false,
    };
    let full = Temp::new();
    let split = Temp::new();
    let decision = NodeId(2);
    for (dir, parts) in [(&full, &[128][..]), (&split, &[17, 16, 3, 47, 45][..])] {
        for &units in parts {
            let mut g = dir.open();
            assert_eq!(g.advance(&game, units)?, units);
            if g.generation().0 == 33 {
                assert!(g.progress()?.max_depth >= 5);
                assert!(g.cell_info(decision, 0, 0)?.is_some());
            }
            if g.generation().0 == 36 {
                let summary = g.summary(decision)?;
                assert!(sparse::Revision::load(&mut g.store, summary)?.group_count() >= 2);
            }
            g.checkpoint()?;
        }
        let mut g = dir.open();
        assert_eq!(g.cell_info(ROOT, 0, 0)?.unwrap().total, 1);
        let b = g.summary(ROOT)?.bounds;
        assert!(g.progress()?.max_depth < 20);
        let internal = g.summary(decision)?.bounds;
        assert!(
            if upper {
                b.upper <= half() && internal.upper <= half()
            } else {
                b.lower >= half() && internal.lower >= half()
            },
            "{:?}",
            g.progress()?
        );
        for y in 0..64 {
            let (r, c) = game.pair(usize::from(y == 0), y);
            assert!(g.cell_info(decision, r, c)?.is_some(), "reply {y}");
        }
        drop(g);
        let report = dir.audit()?;
        assert_eq!(report.anomalies, 0);
        assert_eq!(report.bounds, b);
    }
    assert_eq!(full.audit()?, split.audit()?);
    for file in ["facts.seg", "proofs.seg", "summary.pages", "queue"] {
        assert!(
            fs::read(full.0.join(file))? == fs::read(split.0.join(file))?,
            "{file}"
        );
    }
    Ok(())
}

#[test]
fn deterministic_child_preempts_upper_tunnel_and_covers_every_row() -> Result<()> {
    preempt_tunnel(true)
}

#[test]
fn deterministic_child_preempts_lower_tunnel_and_covers_every_column() -> Result<()> {
    preempt_tunnel(false)
}

#[test]
fn internal_lower_switches_to_a_pure_row_after_refutation() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(
        &Tunnel {
            upper: false,
            refuted: true,
        },
        256,
    )?;
    assert!(g.cell_info(NodeId(2), 0, 0)?.is_some());
    assert_eq!(g.summary(NodeId(2))?.bounds, point(Score::ONE));
    g.checkpoint()?;
    drop(g);
    let audit = dir.audit()?;
    assert_eq!(audit.bounds, point(Score::ONE));
    assert_eq!(audit.anomalies, 0);
    Ok(())
}
