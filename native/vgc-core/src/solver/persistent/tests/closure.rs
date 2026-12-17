use super::*;
use plan::{Direction, Plan, Sweep};
use schedule::Class;
use std::cell::RefCell;

// Three live prefixes. Reply 2 has no evidence yet, then jumps past
// reply 1 in the first widening. Reply 0 stays comfortably ahead.
struct Prefixes(bool);

impl Game for Prefixes {
    fn expand(&self, region: &Region) -> Result<Expansion> {
        Ok(if number(region) != 0 {
            Expansion::Terminal(if self.0 { Score::ZERO } else { Score::ONE })
        } else {
            Expansion::Sparse {
                n_rows: if self.0 { 3 } else { 1 },
                n_cols: if self.0 { 1 } else { 3 },
            }
        })
    }
    fn open_cell(&self, _: &Region, row: usize, col: usize) -> Result<Chance> {
        Ok(Chance {
            rows: vec![row],
            cols: vec![col],
            total: 1024,
            data: vec![(row + col) as u8],
        })
    }
    fn materialize(
        &self,
        _: &Region,
        data: &[u8],
        start: u64,
        count: usize,
    ) -> Result<Vec<Outcome>> {
        (start..start + count as u64)
            .map(|i| {
                let p = match (data[0], i) {
                    (0, 0) => Score::ratio_down(1, 4)?,
                    (1, 0) => Score::ratio_down(1, 128)?,
                    (2, 0) => Score::ZERO,
                    (2, 1) => Score::ratio_down(1, 16)?,
                    _ => Score::ratio_down(1, 1 << 20)?,
                };
                Ok(edge(1, p))
            })
            .collect()
    }
}

fn prefixes(dir: &Temp, game: &Prefixes) -> Result<PersistentGraph> {
    let mut g = dir.open();
    g.set_target(half())?;
    g.advance(game, 1)?;
    let terminal = g.store.intern(&state(1))?;
    g.store.tick();
    graph::expand(&mut g.store, terminal, game.expand(&state(1))?)?;
    graph::backup(&mut g.store, terminal)?;
    for i in 0..3 {
        let (r, c) = if game.0 { (i, 0) } else { (0, i) };
        g.open_cell(game, ROOT, r, c, 1)?;
    }
    Ok(g)
}

#[test]
fn upper_covers_the_missing_row_before_the_smallest_positive_gain() -> Result<()> {
    let dir = Temp::new();
    let game = Prefixes(true);
    let mut g = prefixes(&dir, &game)?;
    assert_eq!(g.progress()?.upper_covered, 2);
    assert_eq!(g.summary(ROOT)?.bounds.upper, Score::ONE);
    for _ in 0..12 {
        g.advance(&game, 1)?;
        if g.obligation(2, 0)?.by_class[Class::Upper as usize] > 0 {
            break;
        }
    }
    let upper = Class::Upper as usize;
    assert_eq!(g.obligation(2, 0)?.by_class[upper], 1);
    assert_eq!(g.obligation(0, 0)?.by_class[upper], 0);
    assert_eq!(g.obligation(1, 0)?.by_class[upper], 0);
    assert_eq!(g.progress()?.upper_covered, 3);
    assert!(g.summary(ROOT)?.bounds.upper < Score::ONE);
    g.advance(&game, 12)?;
    assert!(g.obligation(1, 0)?.by_class[upper] > 0);
    assert_eq!(g.obligation(0, 0)?.by_class[upper], 0);
    g.checkpoint()?;
    drop(g);
    assert_eq!(dir.audit()?.anomalies, 0);
    Ok(())
}

#[test]
fn lower_and_repair_follow_the_new_binding_reply() -> Result<()> {
    let dir = Temp::new();
    let game = Prefixes(false);
    let mut g = prefixes(&dir, &game)?;
    g.advance(&game, 1)?;
    assert_eq!(g.obligation(0, 2)?.by_class[Class::Lower as usize], 1);
    g.advance(&game, 12)?;
    for class in [Class::Lower, Class::Repair] {
        assert!(g.obligation(0, 1)?.by_class[class as usize] > 0);
        assert_eq!(g.obligation(0, 0)?.by_class[class as usize], 0);
    }
    g.checkpoint()?;
    drop(g);
    assert_eq!(dir.audit()?.anomalies, 0);
    Ok(())
}

// The deficit-minimizing mix at T=1/2 assigns half to the first
// row. The maximin strategy instead needs a 1:1024 ratio on both axes.
struct Asymmetric;
impl Game for Asymmetric {
    fn expand(&self, r: &Region) -> Result<Expansion> {
        Ok(match number(r) {
            0 => Expansion::Sparse {
                n_rows: 2,
                n_cols: 2,
            },
            1 => Expansion::Terminal(Score::ONE),
            2 => Expansion::Terminal(Score::ratio_down(1, 1024)?),
            _ => Expansion::Terminal(Score::ZERO),
        })
    }
    fn open_cell(&self, _: &Region, row: usize, col: usize) -> Result<Chance> {
        Ok(Chance {
            rows: vec![row],
            cols: vec![col],
            total: 1,
            data: vec![if row == col { 1 + row as u8 } else { 3 }],
        })
    }
    fn materialize(&self, _: &Region, data: &[u8], _: u64, _: usize) -> Result<Vec<Outcome>> {
        Ok(vec![edge(data[0] as u32, Score::ONE)])
    }
}

#[test]
fn mixed_security_witnesses_beat_the_completion_floor_and_replay() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.set_target(half())?;
    g.advance(&Asymmetric, 64)?;
    let p = g.progress()?;
    let value = Score::ratio_down(1, 1025)?;
    assert_eq!(
        p.root.bounds,
        Interval::new(value, Score::new(value.ticks() + 1)?)?
    );
    assert_eq!(p.coverage.replies[1], Score::ratio_down(1, 2048)?);
    assert!(p.root.bounds.lower > p.coverage.replies[1]);
    g.checkpoint()?;
    drop(g);
    let mut g = dir.open();
    let rev = sparse::Revision::load(&mut g.store, p.root)?;
    for w in [rev.weights().0, rev.weights().1] {
        assert!(w[0] > 0);
        assert_eq!(w[1], 1024 * w[0]);
    }
    drop(g);
    let audit = dir.audit()?;
    assert_eq!(audit.bounds, p.root.bounds);
    assert_eq!(audit.anomalies, 0);
    Ok(())
}

#[derive(Default)]
struct Fanout(RefCell<Vec<(u64, usize)>>);
impl Game for Fanout {
    fn expand(&self, r: &Region) -> Result<Expansion> {
        Ok(if number(r) == 0 {
            Expansion::Sparse {
                n_rows: 1,
                n_cols: 1,
            }
        } else {
            Expansion::Terminal(half())
        })
    }
    fn open_cell(&self, _: &Region, _: usize, _: usize) -> Result<Chance> {
        Ok(Chance {
            rows: vec![0],
            cols: vec![0],
            total: 128,
            data: vec![],
        })
    }
    fn materialize(&self, _: &Region, _: &[u8], start: u64, count: usize) -> Result<Vec<Outcome>> {
        self.0.borrow_mut().push((start, count));
        let p = Score::ratio_down(1, 128)?;
        Ok((start..start + count as u64)
            .map(|i| edge(1 + i as u32, p))
            .collect())
    }
}

#[test]
fn geometric_batches_follow_demand_and_resume_byte_identically() -> Result<()> {
    let full = Temp::new();
    let split = Temp::new();
    for (dir, restart) in [(&full, false), (&split, true)] {
        let game = Fanout::default();
        let mut g = dir.open();
        g.advance(&game, 2)?;
        assert_eq!(g.cell_info(ROOT, 0, 0)?.unwrap().materialized, 2);
        assert_eq!(g.node_count(), 3);
        for step in 0..300 {
            if restart && matches!(step, 0 | 8 | 26 | 57) {
                g.checkpoint()?;
                drop(g);
                g = dir.open();
            }
            let old = g.node_count();
            if g.advance(&game, 1)? == 0 {
                break;
            }
            if old != g.node_count() {
                for i in 2..=old {
                    assert!(g.summary(NodeId(i))?.visits > 0);
                }
                assert!(g.node_count() - old <= 16);
            }
        }
        assert_eq!(&game.0.borrow()[..4], &[(0, 2), (2, 4), (6, 8), (14, 16)]);
        assert_eq!(g.node_count(), 129);
        g.checkpoint()?;
        drop(g);
        let audit = dir.audit()?;
        assert_eq!(audit.bounds, point(half()));
        assert_eq!(audit.anomalies, 0);
    }
    for name in ["facts.seg", "proofs.seg", "queue", "summary.pages"] {
        assert!(full.image(name)? == split.image(name)?, "{name}");
    }
    Ok(())
}

#[test]
fn upper_mixture_serves_the_weakest_reply_after_a_resume() -> Result<()> {
    let dir = Temp::new();
    let game = Prefixes(true);
    let mut graph = prefixes(&dir, &game)?;
    graph.open_cell(&game, ROOT, 2, 0, 1)?;
    graph.checkpoint()?;
    drop(graph);
    let mut graph = PersistentGraph::resume(&dir.0, CACHE)?;
    graph.scheduler.upper_mix = true;
    let upper = Class::Upper as usize;
    graph.advance(&game, 7)?;
    assert!(graph.obligation(1, 0)?.by_class[upper] > 0);
    assert_eq!(graph.obligation(0, 0)?.by_class[upper], 0);
    graph.checkpoint()?;
    drop(graph);
    assert!(dir.audit()?.bounds.upper < Score::ONE);
    Ok(())
}

// One root event has two corners. The lower corner has long split
// prefixes. At the upper corner a proposed column wins once and draws once.
struct SecondTurn;

impl Game for SecondTurn {
    fn expand(&self, region: &Region) -> Result<Expansion> {
        Ok(match number(region) {
            0 => Expansion::Sparse {
                n_rows: 1,
                n_cols: 1,
            },
            1 | 2 => Expansion::Sparse {
                n_rows: 2,
                n_cols: 2,
            },
            3 => Expansion::Terminal(Score::ZERO),
            4 => Expansion::Terminal(half()),
            _ => Expansion::Terminal(Score::ONE),
        })
    }

    fn open_cell(&self, region: &Region, r: usize, c: usize) -> Result<Chance> {
        Ok(Chance {
            rows: vec![r],
            cols: vec![c],
            total: if number(region) == 1 { 64 } else { 1 },
            data: vec![if number(region) == 0 {
                0
            } else if c == 1 {
                3 + r as u8
            } else {
                5
            }],
        })
    }
    fn materialize(
        &self,
        region: &Region,
        data: &[u8],
        start: u64,
        count: usize,
    ) -> Result<Vec<Outcome>> {
        if number(region) == 1 {
            let p = Score::ratio_down(1, 64)?;
            return Ok((0..count)
                .map(|_| Outcome {
                    successor: state(data[0] as u32),
                    upper_successor: Some(state(6)),
                    probability_lower: p,
                })
                .collect());
        }
        assert_eq!((start, count), (0, 1));
        Ok(vec![if data[0] == 0 {
            Outcome {
                successor: state(1),
                upper_successor: Some(state(2)),
                probability_lower: Score::ONE,
            }
        } else {
            edge(data[0] as u32, Score::ONE)
        }])
    }
}

#[test]
fn upper_plan_preserves_both_replies_and_the_directional_corner_across_resume() -> Result<()> {
    let dir = Temp::new();
    let mut graph = dir.open();
    graph.advance(&SecondTurn, 1)?;
    for expected in [Score::ONE, half(), half()] {
        let mut plan = Plan::parse(Direction::Upper, "0,0,2,2,1")?;
        assert!(plan.step(&mut graph, &SecondTurn)?);
        if expected == half() {
            while plan.step(&mut graph, &SecondTurn)? {}
            graph.advance(&SecondTurn, 1)?;
        }
        graph.checkpoint()?;
        drop(graph);
        assert_eq!(dir.audit()?.bounds.upper, expected);
        graph = PersistentGraph::resume(&dir.0, CACHE)?;
    }
    Ok(())
}

#[test]
fn lower_plan_resumes_both_columns_and_uses_lower_corners_at_both_depths() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&SecondTurn, 1)?;
    g.open_cell(&SecondTurn, ROOT, 0, 0, 1)?;
    let lower = g.store.intern(&state(1))?;
    g.store.tick();
    graph::expand(&mut g.store, lower, SecondTurn.expand(&state(1))?)?;
    g.open_cell(&SecondTurn, lower, 1, 0, 5)?;
    g.open_cell(&SecondTurn, lower, 1, 1, 11)?;
    g.checkpoint()?;
    drop(g);

    // Row 1 earns 1 and 1/2 at the lower corners. Only 34/64 of each
    // reply is covered, including the two unequal saved prefixes.
    for _ in 0..2 {
        let mut g = PersistentGraph::resume(&dir.0, CACHE)?;
        let mut plan = Plan::parse(Direction::Lower, "0,0,2,2,1")?;
        while plan.step(&mut g, &SecondTurn)? {}
        for col in 0..2 {
            assert_eq!(g.cell_info(lower, 1, col)?.unwrap().materialized, 34);
        }
        g.checkpoint()?;
        drop(g);
        let audit = dir.audit()?;
        assert_eq!(
            audit.bounds,
            Interval::new(Score::ratio_down(17, 64)?, Score::ONE)?
        );
        assert_eq!(audit.anomalies, 0);
    }
    Ok(())
}

struct ThirdTurn(usize, usize);
impl Game for ThirdTurn {
    fn expand(&self, region: &Region) -> Result<Expansion> {
        Ok(match number(region) {
            0 | 1 => Expansion::Sparse {
                n_rows: 1,
                n_cols: 1,
            },
            2 => Expansion::Sparse {
                n_rows: self.0,
                n_cols: self.1,
            },
            3 => Expansion::Terminal(Score::ZERO),
            _ => Expansion::Terminal(Score::ONE),
        })
    }
    fn open_cell(&self, region: &Region, r: usize, c: usize) -> Result<Chance> {
        let next = match number(region) {
            0 => 1,
            1 => 2,
            _ if r % 2 == c % 2 => 4,
            _ => 3,
        };
        Ok(Chance {
            rows: vec![r],
            cols: vec![c],
            total: 1,
            data: vec![next],
        })
    }
    fn materialize(&self, _: &Region, data: &[u8], _: u64, _: usize) -> Result<Vec<Outcome>> {
        Ok(vec![edge(data[0] as u32, Score::ONE)])
    }
}

#[test]
fn upper_plan_mixes_complementary_third_turn_replies() -> Result<()> {
    for m in [2, 64] {
        let game = ThirdTurn(m, 2);
        let dir = Temp::new();
        let mut g = dir.open();
        g.advance(&game, 1)?;
        let mut plan = Plan::parse(Direction::Upper, &format!("0,0,1,1,0:{m},2,0:{m},2,1"))?;
        while plan.step(&mut g, &game)? {}
        g.checkpoint()?;
        drop(g);
        let audit = dir.audit()?;
        assert_eq!(audit.bounds.upper, half());
        assert_eq!(audit.anomalies, 0);
    }
    Ok(())
}

#[test]
fn lower_plan_uses_a_short_line_when_only_the_reply_axis_is_small() -> Result<()> {
    // The first row beats the only column. No third-turn hint is supplied.
    let game = ThirdTurn(64, 1);
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&game, 1)?;
    let mut plan = Plan::parse(Direction::Lower, "0,0,1,1,0")?;
    while plan.step(&mut g, &game)? {}
    g.checkpoint()?;
    drop(g);
    let audit = dir.audit()?;
    assert_eq!(audit.bounds.lower, Score::ONE);
    assert_eq!(audit.strategy_trees, 1);
    Ok(())
}

#[test]
fn lower_plan_mixes_complementary_third_turn_rows_against_every_column() -> Result<()> {
    // Either row alone loses to one parity. Uniform weights over the
    // full axis dilute the two opened rows, so a new witness is required.
    for (m, n) in [(3, 16), (129, 2)] {
        let game = ThirdTurn(m, n);
        let dir = Temp::new();
        let mut g = dir.open();
        g.advance(&game, 1)?;
        let spec = format!("0,0,1,1,0:{m},{n},2:{m},{n},1");
        let mut plan = Plan::parse(Direction::Lower, &spec)?;
        while plan.step(&mut g, &game)? {}
        g.checkpoint()?;
        drop(g);
        let audit = dir.audit()?;
        assert_eq!(audit.bounds.lower, half());
        assert_eq!(audit.anomalies, 0);
    }
    Ok(())
}

#[test]
fn plan_limits_apply_to_the_opposing_axis_and_choices_to_the_own_axis() {
    assert!(Plan::parse(Direction::Lower, "0,0,129,128,128:3,1,2").is_ok());
    assert!(Plan::parse(Direction::Upper, "0,0,128,129,128:1,3,2").is_ok());
    for bad in ["0,0,2,3,2", "0,0,2,0,1", "0,0,2,129,1", "0,0,2,3,1:2,3,2"] {
        assert!(Plan::parse(Direction::Lower, bad).is_err());
    }
    let mut spec = format!("0,0,2,3,1{}", ":2,3,0".repeat(16));
    assert!(Plan::parse(Direction::Lower, &spec).is_ok());
    spec.push_str(":2,3,1");
    assert!(Plan::parse(Direction::Lower, &spec).is_err());
}

#[test]
fn cli_requires_a_single_plan_direction() {
    let dir = Temp::new();
    let args = [
        "resume",
        "--store",
        dir.0.to_str().unwrap(),
        "--units",
        "1",
        "--upper-plan",
        "0,0,2,3,1",
        "--lower-plan",
        "0,0,2,3,1",
    ];
    assert!(matches!(
        cli::run(args.into_iter().map(String::from), &false.into()),
        Err(Error::Invalid("choose either --upper-plan or --lower-plan"))
    ));
}

#[test]
fn sweep_resumes_a_partial_root_prefix_and_backs_up_terminals() -> Result<()> {
    let dir = Temp::new();
    let game = Fanout::default();
    let mut g = dir.open();
    g.advance(&game, 1)?;
    g.open_cell(&game, ROOT, 0, 0, 3)?;
    let mut sweep = Sweep::parse(Direction::Lower, "0,100")?;
    assert!(sweep.step(&mut g, &game)?);
    let opened = g.cell_info(ROOT, 0, 0)?.unwrap().materialized;
    assert!((4..100).contains(&opened));
    g.checkpoint()?;
    drop(g);

    let mut g = PersistentGraph::resume(&dir.0, CACHE)?;
    let mut sweep = Sweep::parse(Direction::Lower, "0,100:0")?;
    // Pause after the first terminal. A checkpoint can already cite its mass.
    while g.summary(ROOT)?.bounds.lower == Score::ZERO {
        assert!(sweep.step(&mut g, &game)?);
        sweep.publish_pending(&mut g)?;
    }
    assert_eq!(g.summary(ROOT)?.bounds.lower, Score::ratio_down(1, 256)?);
    while sweep.step(&mut g, &game)? {}
    let mut cursor = 0;
    for &(start, count) in game.0.borrow().iter() {
        assert_eq!(start, cursor);
        cursor += count as u64;
    }
    assert_eq!(cursor, 100);
    g.checkpoint()?;
    drop(g);
    // 100 events each carry mass 1/128 and terminate at 1/2.
    assert_eq!(dir.audit()?.bounds.lower, Score::ratio_down(100, 256)?);
    Ok(())
}

// The split event has a small opposing axis at each corresponding corner.
// (1,2) reaches a shared node that must retain evidence from both sweeps.
struct SweepCorners;

impl Game for SweepCorners {
    fn expand(&self, region: &Region) -> Result<Expansion> {
        let large = tactics::REPLIES + 1;
        let (n_rows, n_cols) = match number(region) {
            0 => (2, 3),
            1 => (large, 1),
            2 => (1, large),
            4 => (large, large),
            5 => (1, 1),
            _ => return Ok(Expansion::Terminal(half())),
        };
        Ok(Expansion::Sparse { n_rows, n_cols })
    }

    fn open_cell(&self, region: &Region, r: usize, c: usize) -> Result<Chance> {
        let next = match (number(region), r, c) {
            (0, 0, 0) => 4,
            (0, 1, 2) => 5,
            (0, _, _) => 1,
            _ => 3,
        };
        Ok(Chance {
            rows: vec![r],
            cols: vec![c],
            total: 1,
            data: vec![next],
        })
    }

    fn materialize(&self, _: &Region, data: &[u8], _: u64, _: usize) -> Result<Vec<Outcome>> {
        let mut out = edge(data[0] as u32, Score::ONE);
        if data[0] == 1 {
            out.upper_successor = Some(state(2));
        }
        Ok(vec![out])
    }
}

#[test]
fn sweeps_follow_the_requested_corners_and_revisit_shared_proofs() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&SweepCorners, 1)?;
    let mut subset = Sweep::parse(Direction::Lower, "0,1:0")?;
    while subset.step(&mut g, &SweepCorners)? {}
    let large = g.store.intern(&state(4))?;
    assert_eq!(g.summary(large)?.model.len, 0);
    assert!(g.cell_info(ROOT, 0, 1)?.is_none());

    let mut upper = Sweep::parse(Direction::Upper, "2,1:1,0")?;
    assert!(upper.step(&mut g, &SweepCorners)?);
    assert_eq!(g.cell_info(ROOT, 1, 2)?.unwrap().materialized, 1);
    assert!(g.cell_info(ROOT, 0, 2)?.is_none());
    while upper.step(&mut g, &SweepCorners)? {}
    let shared = g.store.intern(&state(5))?;
    assert_eq!(
        g.summary(shared)?.bounds,
        Interval::new(Score::ZERO, half())?
    );
    g.checkpoint()?;
    drop(g);
    assert_eq!(dir.audit()?.bounds.upper, half());

    let mut g = PersistentGraph::resume(&dir.0, CACHE)?;
    let mut lower = Sweep::parse(Direction::Lower, "1,1")?;
    while lower.step(&mut g, &SweepCorners)? {}
    assert_eq!(g.summary(shared)?.bounds, point(half()));
    g.checkpoint()?;
    drop(g);
    let audit = dir.audit()?;
    assert_eq!(audit.bounds, point(half()));
    assert_eq!(audit.anomalies, 0);
    Ok(())
}

#[test]
fn sweeps_validate_the_entire_selection_before_opening_cells() -> Result<()> {
    for bad in ["2,0", "2,4097", "2,1:", "2,1:0,", "2,1:0:1"] {
        assert!(Sweep::parse(Direction::Upper, bad).is_err());
    }
    assert!(Sweep::parse(Direction::Upper, "2,4096").is_ok());
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&SweepCorners, 1)?;
    let mut sweep = Sweep::parse(Direction::Lower, "1,1:0,3")?;
    assert!(sweep.step(&mut g, &SweepCorners).is_err());
    assert!(g.cell_info(ROOT, 1, 0)?.is_none());
    Ok(())
}

#[test]
fn cli_accepts_only_one_sweep_or_plan() {
    let dir = Temp::new();
    for (flag, spec) in [
        ("--upper-sweep", "0,1"),
        ("--upper-plan", "0,0,2,3,1"),
        ("--lower-plan", "0,0,2,3,1"),
    ] {
        let args = [
            "resume",
            "--store",
            dir.0.to_str().unwrap(),
            "--units",
            "1",
            "--lower-sweep",
            "0,1",
            flag,
            spec,
        ];
        assert!(matches!(
            cli::run(args.into_iter().map(String::from), &false.into()),
            Err(Error::Invalid("choose at most one plan or sweep"))
        ));
    }
}

fn inspect_cells_at(dir: &Temp, route: &str) -> Result<String> {
    let args = [
        "inspect",
        "--store",
        dir.0.to_str().unwrap(),
        "--ram-mib",
        "1",
        "--quick-status",
        "--cells",
        "--path",
        route,
    ];
    cli::run(args.into_iter().map(String::from), &false.into())
}

#[test]
fn quick_inspect_reads_each_corner_and_the_selected_nodes_matrix() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&SecondTurn, 1)?;
    for direction in [Direction::Lower, Direction::Upper] {
        let mut plan = Plan::parse(direction, "0,0,2,2,1")?;
        while plan.step(&mut g, &SecondTurn)? {}
    }
    let lo = g.store.intern(&state(1))?;
    let hi = g.store.intern(&state(2))?;
    let terminal = g.store.intern(&state(4))?;
    let other = g.store.intern(&state(6))?;
    g.update_witness(lo, vec![2, 3], vec![5, 7])?;
    let lower = g.summary(lo)?;
    let cell = g.cell_info(lo, 1, 1)?.unwrap();
    g.checkpoint()?;
    drop(g);

    let dump = inspect_cells_at(&dir, "0,0,0,0")?;
    let mut lines = dump.lines();
    let header = lines.next().unwrap();
    assert!(header.contains(&format!("node={} rows=2 cols=2", lo.0)));
    assert!(header.contains(&format!(
        "lower={} upper={} scale={} proof={} audit=pending",
        lower.bounds.lower.ticks(),
        lower.bounds.upper.ticks(),
        S,
        lower.proof.0
    )));
    assert_eq!(lines.next(), Some("rows=[2, 3]"));
    assert_eq!(lines.next(), Some("cols=[5, 7]"));
    assert_eq!(
        lines.last().unwrap(),
        format!(
            "cell 1 1 {} {} 34 64 {} 0 0 {}",
            Score::ratio_down(17, 64)?.ticks(),
            S,
            cell.mass.ticks(),
            cell.id.0
        )
    );
    let upper = inspect_cells_at(&dir, "0,0,0,1")?;
    assert!(upper.contains(&format!("node={} rows=2 cols=2", hi.0)));
    assert!(upper.contains(&format!("upper={} scale={S}", half().ticks())));
    assert!(upper.contains("cell 0 1 0 0 1 1 "));

    let leaf = inspect_cells_at(&dir, "0,0,0,0:1,1,33,0")?;
    assert!(leaf.contains(&format!("node={} rows=0 cols=0", terminal.0)));
    assert!(leaf.contains(&format!(
        "lower={} upper={}",
        half().ticks(),
        half().ticks()
    )));
    let pending = inspect_cells_at(&dir, "0,0,0,0:1,1,33,1")?;
    assert!(pending.contains(&format!("node={} rows=0 cols=0", other.0)));
    assert!(pending.contains("proof=0 audit=pending"));
    for (side, id) in [(0, terminal), (1, other)] {
        let spec = format!("1,1,{side}");
        let args = [
            "inspect",
            "--store",
            dir.0.to_str().unwrap(),
            "--ram-mib",
            "1",
            "--quick-status",
            "--path",
            "0,0,0,0",
            "--events",
            &spec,
        ];
        let events = cli::run(args.into_iter().map(String::from), &false.into())?;
        assert_eq!(events.lines().count(), 35);
        assert!(events.lines().last().unwrap().starts_with(&format!(
            "event 33 {} {} ",
            Score::ratio_down(1, 64)?.ticks(),
            id.0
        )));
    }
    assert!(inspect_cells_at(&dir, "0,0,0,0:0,1,0,0").is_err());
    assert!(inspect_cells_at(&dir, "0,0,0,0:1,1,34,0").is_err());
    Ok(())
}

#[test]
fn quick_inspect_addresses_zero_mass_events_and_rejects_invalid_hops() -> Result<()> {
    let dir = Temp::new();
    let mut g = prefixes(&dir, &Prefixes(false))?;
    assert_eq!(g.cell_info(ROOT, 0, 2)?.unwrap().mass, Score::ZERO);
    g.checkpoint()?;
    drop(g);
    let leaf = inspect_cells_at(&dir, "0,2,0,0")?;
    let events = schedule::Progress::inspect_quick(&dir.0, CACHE, &[], false, Some((0, 2, 0)))?;
    assert!(events.lines().nth(1).unwrap().starts_with("event 0 0 "));
    assert_eq!(leaf, inspect_cells_at(&dir, "0,2,0,1")?);
    assert!(leaf.contains(&format!("lower={S} upper={S}")));
    for bad in [
        "",
        "0,2,0",
        "0,2,0,0:",
        "0,2,0,2",
        "1,2,0,0",
        "0,3,0,0",
        "0,2,1,0",
        "0,2,0,0:0,0,0,0",
    ] {
        assert!(
            matches!(inspect_cells_at(&dir, bad), Err(Error::Invalid(_))),
            "{bad}"
        );
    }
    Ok(())
}

// The final decision has two alternating split events, shared across all
// cells. A one-action tree earns 1/4 on either side, a deeper one earns 1/2.
struct RefineTree {
    extra_turn: bool,
}

impl Game for RefineTree {
    fn expand(&self, region: &Region) -> Result<Expansion> {
        let (n_rows, n_cols) = match number(region) {
            0 | 1 => (1, 1),
            2 => (2, 2),
            3 | 8 => (2, 1),
            4 | 9 => (1, 2),
            5 => return Ok(Expansion::Terminal(Score::ratio_down(1, 4)?)),
            6 => return Ok(Expansion::Terminal(half())),
            7 => return Ok(Expansion::Terminal(Score::ratio_down(3, 4)?)),
            _ => unreachable!(),
        };
        Ok(Expansion::Sparse { n_rows, n_cols })
    }

    fn open_cell(&self, region: &Region, r: usize, c: usize) -> Result<Chance> {
        let (total, next) = match number(region) {
            0 => (512, if self.extra_turn { 1 } else { 2 }),
            1 => (64, 2),
            2 => (1024, 3),
            3 | 8 => (1, if r == 0 { 5 } else { 6 }),
            4 | 9 => (1, if c == 0 { 7 } else { 6 }),
            _ => unreachable!(),
        };
        Ok(Chance {
            rows: vec![r],
            cols: vec![c],
            total,
            data: vec![next],
        })
    }

    fn materialize(
        &self,
        region: &Region,
        data: &[u8],
        start: u64,
        count: usize,
    ) -> Result<Vec<Outcome>> {
        let total = self.open_cell(region, 0, 0)?.total;
        let p = Score::ratio_down(1, total)?;
        Ok((start..start + count as u64)
            .map(|index| {
                if data[0] == 3 {
                    let lower = if index % 2 == 0 { 3 } else { 8 };
                    Outcome {
                        probability_lower: p,
                        successor: state(lower),
                        upper_successor: Some(state(lower + 1)),
                    }
                } else {
                    edge(data[0] as u32, p)
                }
            })
            .collect())
    }
}

#[test]
fn refinement_uses_late_decisions_from_the_saved_prefix_at_their_actual_mass() -> Result<()> {
    struct LateDecision;
    const BASE: RefineTree = RefineTree { extra_turn: false };
    impl Game for LateDecision {
        fn expand(&self, region: &Region) -> Result<Expansion> {
            BASE.expand(region)
        }
        fn open_cell(&self, region: &Region, r: usize, c: usize) -> Result<Chance> {
            BASE.open_cell(region, r, c)
        }
        fn materialize(
            &self,
            region: &Region,
            data: &[u8],
            start: u64,
            count: usize,
        ) -> Result<Vec<Outcome>> {
            if number(region) != 0 {
                return BASE.materialize(region, data, start, count);
            }
            let p = Score::ratio_down(1, 512)?;
            Ok((start..start + count as u64)
                .map(|i| edge(if i < 256 { 1 } else { 2 }, p))
                .collect())
        }
    }

    for direction in [Direction::Lower, Direction::Upper] {
        let dir = Temp::new();
        let mut graph = dir.open();
        graph.advance(&LateDecision, 1)?;
        graph.open_cell(&LateDecision, ROOT, 0, 0, 384)?;
        graph.checkpoint()?;
        drop(graph);
        let mut graph = PersistentGraph::resume(&dir.0, CACHE)?;
        let mut plan = Plan::parse(direction, "0,0,2,2,1")?;
        plan.refine(10)?;
        while plan.step(&mut graph, &LateDecision)? {}
        assert_eq!(graph.cell_info(ROOT, 0, 0)?.unwrap().materialized, 384);
        graph.checkpoint()?;
        drop(graph);
        let b = dir.audit()?.bounds;
        let gain = match direction {
            Direction::Lower => b.lower.ticks(),
            Direction::Upper => S - b.upper.ticks(),
        };
        // 128 matching draws out of 512, then 10/1024 of a half-point tree.
        assert_eq!(gain, Score::ratio_down(5, 4096)?.ticks());
    }
    Ok(())
}

#[test]
fn subgame_plan_preserves_the_ancestors_partial_event_mass() -> Result<()> {
    let game = RefineTree { extra_turn: true };
    for (side, direction) in [(0, Direction::Lower), (1, Direction::Upper)] {
        let dir = Temp::new();
        let mut graph = dir.open();
        graph.advance(&game, 1)?;
        graph.open_cell(&game, ROOT, 0, 0, 128)?;
        let base = graph.store.intern(&state(1))?;
        graph.store.tick();
        graph::expand(&mut graph.store, base, game.expand(&state(1))?)?;
        graph.checkpoint()?;
        drop(graph);

        let mut graph = PersistentGraph::resume(&dir.0, CACHE)?;
        let mut plan = Plan::parse(direction, "0,0,2,2,1")?;
        plan.set_route(vec![(0, 0, 127, side)])?;
        plan.refine(10)?;
        while plan.step(&mut graph, &game)? {}
        assert_eq!(graph.cell_info(ROOT, 0, 0)?.unwrap().materialized, 128);
        assert_eq!(graph.cell_info(base, 0, 0)?.unwrap().materialized, 64);
        graph.checkpoint()?;
        drop(graph);
        let b = dir.audit()?.bounds;
        let gain = if side == 0 {
            b.lower.ticks()
        } else {
            S - b.upper.ticks()
        };
        // 128/512 at the root, then 64/64, 10/1024 and a half-point leaf.
        assert_eq!(gain, Score::ratio_down(5, 4096)?.ticks());
    }
    Ok(())
}

#[test]
fn refinement_credits_shared_mass_first_and_replays_the_original_events() -> Result<()> {
    struct SharedDraw;
    const BASE: RefineTree = RefineTree { extra_turn: false };
    impl Game for SharedDraw {
        fn expand(&self, region: &Region) -> Result<Expansion> {
            BASE.expand(region)
        }

        fn open_cell(&self, region: &Region, r: usize, c: usize) -> Result<Chance> {
            let mut law = BASE.open_cell(region, r, c)?;
            if number(region) == 2 {
                law.total = 3;
            }
            Ok(law)
        }

        fn materialize(
            &self,
            region: &Region,
            data: &[u8],
            start: u64,
            count: usize,
        ) -> Result<Vec<Outcome>> {
            if number(region) != 2 {
                return BASE.materialize(region, data, start, count);
            }
            (start..start + count as u64)
                .map(|i| {
                    let (weight, id) = if i == 0 { (6, 3) } else { (5, 8) };
                    Ok(Outcome {
                        probability_lower: Score::ratio_down(weight, 16)?,
                        successor: state(id),
                        upper_successor: Some(state(id + 1)),
                    })
                })
                .collect()
        }
    }

    for (direction, side) in [(Direction::Lower, 0), (Direction::Upper, 1)] {
        let dir = Temp::new();
        let mut graph = dir.open();
        graph.advance(&SharedDraw, 1)?;
        let mut plan = Plan::parse(direction, "0,0,2,2,1")?;
        plan.refine(3)?;
        let first = graph.store.intern(&state(8 + side))?;
        while graph.summary(first)?.visits == 0 {
            assert!(plan.step(&mut graph, &SharedDraw)?);
        }
        plan.publish_pending(&mut graph)?;
        graph.checkpoint()?;
        drop(graph);
        let bounds = dir.audit()?.bounds;
        let gain = if side == 0 {
            bounds.lower.ticks()
        } else {
            S - bounds.upper.ticks()
        };
        // Half the root mass, two draws of 5/16, and a half-point tree.
        assert_eq!(gain, Score::ratio_down(5, 32)?.ticks());
        let mut graph = PersistentGraph::resume(&dir.0, CACHE)?;
        let mut plan = Plan::parse(direction, "0,0,2,2,1")?;
        plan.refine(3)?;
        while plan.step(&mut graph, &SharedDraw)? {}
        graph.checkpoint()?;
        drop(graph);
        let bounds = dir.audit()?.bounds;
        assert_eq!(
            if side == 0 {
                bounds.lower.ticks()
            } else {
                S - bounds.upper.ticks()
            },
            S / 4
        );
    }
    Ok(())
}

#[test]
fn refinement_strengthens_existing_trees_once_per_corner_across_reply_batches() -> Result<()> {
    let game = RefineTree { extra_turn: false };
    for direction in [Direction::Lower, Direction::Upper] {
        let dir = Temp::new();
        let mut g = dir.open();
        g.advance(&game, 1)?;
        let mut initial = Plan::parse(direction, "0,0,2,2,1")?;
        while initial.step(&mut g, &game)? {}
        let decision = g.store.intern(&state(2))?;
        let leaf = g
            .store
            .intern(&state(if direction == Direction::Upper { 4 } else { 3 }))?;
        let gain = |b: Interval| match direction {
            Direction::Upper => S - b.upper.ticks(),
            Direction::Lower => b.lower.ticks(),
        };
        assert_eq!(gain(g.summary(leaf)?.bounds), S / 4);
        let mut plan = Plan::parse(direction, "0,0,2,2,1")?;
        plan.refine(640)?;
        let mut opened = 34;
        while plan.step(&mut g, &game)? {
            let now = g.cell_info(decision, 1, 1)?.unwrap().materialized;
            assert!(now >= opened && now - opened <= 64);
            opened = now;
        }
        assert_eq!(opened, 640);
        assert_eq!(g.cell_info(ROOT, 0, 0)?.unwrap().materialized, 256);
        assert_eq!(g.summary(leaf)?.visits, 1);
        assert_eq!(gain(g.summary(leaf)?.bounds), S / 2);
        g.checkpoint()?;
        drop(g);
        // Root 256/512, final cell 640/1024, tree 1/2.
        assert_eq!(gain(dir.audit()?.bounds), Score::ratio_down(5, 32)?.ticks());
    }
    Ok(())
}

#[test]
fn refinement_flushes_the_active_path_and_prioritizes_fresh_leaves_on_resume() -> Result<()> {
    let game = RefineTree { extra_turn: true };
    let make_plan = || -> Result<Plan> {
        let mut plan = Plan::parse(Direction::Upper, "0,0,1,1,0:2,2,0:2,2,1")?;
        plan.refine(7)?;
        Ok(plan)
    };
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&game, 1)?;
    let mut plan = make_plan()?;
    let first = g.store.intern(&state(4))?;
    let second = g.store.intern(&state(9))?;
    while g.summary(first)?.bounds.upper == Score::ONE {
        assert!(plan.step(&mut g, &game)?);
    }
    plan.publish_pending(&mut g)?;
    assert_eq!(g.summary(second)?.visits, 0);
    g.checkpoint()?;
    drop(g);
    // Four even events have evidence, out of seven materialized events.
    let gain = |n: u64| Score::ratio_down(34 * n, 2 * 64 * 1024 * 2);
    assert_eq!(S - dir.audit()?.bounds.upper.ticks(), gain(4)?.ticks());

    let mut g = PersistentGraph::resume(&dir.0, CACHE)?;
    let mut plan = make_plan()?;
    while g.summary(second)?.bounds.upper == Score::ONE {
        assert!(plan.step(&mut g, &game)?);
    }
    assert_eq!(g.summary(first)?.visits, 1);
    while plan.step(&mut g, &game)? {}
    assert_eq!(g.summary(second)?.visits, 1);
    let parent = g.store.intern(&state(1))?;
    let child = g.store.intern(&state(2))?;
    assert_eq!(g.cell_info(ROOT, 0, 0)?.unwrap().materialized, 256);
    assert_eq!(g.cell_info(parent, 0, 0)?.unwrap().materialized, 34);
    for r in 0..2 {
        for c in 0..2 {
            assert_eq!(g.cell_info(child, r, c)?.unwrap().materialized, 7);
        }
    }
    g.checkpoint()?;
    drop(g);
    assert_eq!(S - dir.audit()?.bounds.upper.ticks(), gain(7)?.ticks());
    Ok(())
}

#[test]
fn refine_plan_requires_a_plan_and_a_bounded_positive_prefix() -> Result<()> {
    let mut plan = Plan::parse(Direction::Upper, "0,0,1,1,0")?;
    for n in [1, 1024] {
        plan.refine(n)?;
    }
    for n in [0, 1025] {
        assert!(plan.refine(n).is_err());
    }
    let dir = Temp::new();
    let args = [
        "resume",
        "--store",
        dir.0.to_str().unwrap(),
        "--units",
        "1",
        "--refine-plan",
        "10",
    ];
    assert!(matches!(
        cli::run(args.into_iter().map(String::from), &false.into()),
        Err(Error::Invalid(
            "--refine-plan requires --upper-plan or --lower-plan"
        ))
    ));
    Ok(())
}
