use super::*;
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
        assert!(
            fs::read(full.0.join(name))? == fs::read(split.0.join(name))?,
            "{name}"
        );
    }
    Ok(())
}
