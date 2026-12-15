use super::*;

struct Matrix(usize, usize);

impl Game for Matrix {
    fn expand(&self, region: &Region) -> Result<Expansion> {
        Ok(match number(region) {
            0 => Expansion::Sparse {
                n_rows: self.0,
                n_cols: self.1,
            },
            1 => Expansion::Terminal(Score::ONE),
            2 => Expansion::Terminal(Score::ZERO),
            _ => Expansion::Terminal(half()),
        })
    }

    fn open_cell(&self, _: &Region, row: usize, col: usize) -> Result<Chance> {
        let value = match (row, col) {
            (0, 0) => 1,
            (1, 1) => 3,
            _ => 2,
        };
        Ok(Chance {
            rows: vec![row],
            cols: vec![col],
            data: vec![value],
            total: 1,
        })
    }

    fn materialize(
        &self,
        _: &Region,
        data: &[u8],
        start: u64,
        count: usize,
    ) -> Result<Vec<Outcome>> {
        assert_eq!((start, count), (0, 1));
        Ok(vec![edge(data[0] as u32, Score::ONE)])
    }
}

#[test]
fn one_open_cell_does_not_certify_missing_replies_on_either_axis() -> Result<()> {
    let dir = Temp::new();
    let game = Matrix(62, 80);
    let mut g = dir.open();
    g.advance(&game, 1)?;
    let s = g.summary(ROOT)?;
    assert_eq!((s.n_rows, s.n_cols), (62, 80));
    assert_eq!(g.node_count(), 1);
    assert!(g.cell_info(ROOT, 61, 79)?.is_none());
    g.open_cell(&game, ROOT, 61, 79, 1)?;
    assert_eq!(g.node_count(), 2);
    assert!(g.cell_info(ROOT, 61, 78)?.is_none());
    g.checkpoint()?;
    drop(g);
    assert_eq!(PersistentGraph::inspect(&dir.0, CACHE)?.3, 1);
    let mut g = dir.open();
    g.advance(&game, 3)?;
    assert_eq!(g.summary(ROOT)?.bounds, Interval::UNKNOWN);
    Ok(())
}

#[test]
fn independent_replay_after_opposite_witness_improvements() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&Matrix(2, 2), 32)?;
    let first = g.summary(ROOT)?;
    assert_eq!(first.bounds, Interval::new(Score::new(S / 4)?, half())?);
    assert!(g.update_witness(ROOT, vec![1], vec![1, 2]).is_err());
    g.update_witness(ROOT, vec![1, 2], vec![1, 0])?;
    let second = g.summary(ROOT)?;
    assert_eq!(second.bounds, Interval::new(Score::new(S / 3)?, half())?);
    g.checkpoint()?;
    drop(g);
    let mut g = dir.open();
    g.update_witness(ROOT, vec![1, 0], vec![1, 2])?;
    let third = g.summary(ROOT)?;
    assert_eq!(
        third.bounds,
        Interval::new(Score::new(S / 3)?, Score::new(S / 3 + 1)?)?
    );
    assert!(first.proof < second.proof && second.proof < third.proof);
    // Changing just the proposed weights need not improve either endpoint.
    g.update_witness(ROOT, vec![1, 1], vec![1, 1])?;
    g.checkpoint()?;
    drop(g);
    for s in [first, second, third] {
        let report = verify_proof(&dir.0, ROOT, s.proof, CACHE)?;
        assert_eq!(report.bounds, s.bounds);
        assert_eq!(report.anomalies, 0);
    }
    assert_eq!(dir.audit()?.bounds, third.bounds);
    Ok(())
}

struct Partial(u64);
impl Game for Partial {
    fn expand(&self, region: &Region) -> Result<Expansion> {
        Matrix(1, 1).expand(region)
    }

    fn open_cell(&self, _: &Region, _: usize, _: usize) -> Result<Chance> {
        Ok(Chance {
            rows: vec![0],
            cols: vec![0],
            data: vec![],
            total: self.0,
        })
    }

    fn materialize(&self, _: &Region, _: &[u8], start: u64, count: usize) -> Result<Vec<Outcome>> {
        let p = Score::ratio_down(1, self.0)?;
        Ok((start..start + count as u64)
            .map(|i| edge(1 + (i % 2) as u32, p))
            .collect())
    }
}

#[test]
fn earlier_partial_cell_proof_keeps_its_batch_prefix_after_completion() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&Partial(64), 5)?;
    let early = g.summary(ROOT)?;
    let part = g.cell_info(ROOT, 0, 0)?.unwrap();
    assert_eq!(part.materialized, 32);
    assert_eq!(part.mass, half());
    assert_eq!(
        early.bounds,
        Interval::new(Score::new(S / 4)?, Score::new(3 * (S / 4))?)?
    );
    g.checkpoint()?;
    drop(g);
    let mut g = dir.open();
    g.advance(&Partial(64), 4)?;
    assert_eq!(g.cell_info(ROOT, 0, 0)?.unwrap().mass, Score::ONE);
    assert_eq!(g.summary(ROOT)?.bounds, point(half()));
    g.checkpoint()?;
    drop(g);
    assert_eq!(
        verify_proof(&dir.0, ROOT, early.proof, CACHE)?.bounds,
        early.bounds
    );
    assert_eq!(dir.audit()?.bounds, point(half()));
    Ok(())
}

#[test]
fn multi_block_successor_evidence_streams_across_page_boundaries() -> Result<()> {
    let dir = Temp::new();
    let game = Partial(4096);
    let mut g = dir.open();
    g.advance(&game, 1)?;
    let info = g.open_cell(&game, ROOT, 0, 0, 4096)?;
    assert_eq!(info.mass, Score::ONE);
    g.advance(&game, 8)?;
    g.checkpoint()?;
    drop(g);
    let report = dir.audit()?;
    assert_eq!(report.bounds, point(half()));
    assert_eq!(report.proofs_checked, 3);
    Ok(())
}
