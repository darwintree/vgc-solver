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

// Seed transpositions with independently certified terminal scores.
fn close_terminal(g: &mut PersistentGraph, state_id: u32, value: Score) -> Result<()> {
    let child = g.store.intern(&state(state_id))?;
    g.store.tick();
    graph::expand(&mut g.store, child, Expansion::Terminal(value))?;
    graph::backup(&mut g.store, child)?;
    assert_eq!(g.summary(child)?.bounds, point(value));
    Ok(())
}

fn facts(dir: &Temp, mut visit: impl FnMut(u32, &[u8])) -> Result<()> {
    let file = fs::read(dir.0.join("facts.seg"))?;
    let mut bytes = file.as_slice();
    while !bytes.is_empty() {
        let mut d = codec::Decoder(bytes);
        let tag = d.tag()?;
        let len = d.u32()? as usize;
        let (frame, rest) = bytes.split_at(len);
        codec::Decoder::checked(frame)?;
        visit(tag, &frame[12..len - 4]);
        bytes = rest;
    }
    Ok(())
}

struct WideChild;
impl Game for WideChild {
    fn expand(&self, r: &Region) -> Result<Expansion> {
        Ok(match number(r) {
            0 => Expansion::Sparse {
                n_rows: 1,
                n_cols: 1,
            },
            1 => Expansion::Sparse {
                n_rows: 62,
                n_cols: 80,
            },
            _ => Expansion::Terminal(Score::ONE),
        })
    }
    fn open_cell(&self, r: &Region, row: usize, col: usize) -> Result<Chance> {
        let root = number(r) == 0;
        Ok(Chance {
            rows: vec![row],
            // Exactly 64 independent groups cover the first internal row.
            cols: if !root && col < 17 {
                (0..17).collect()
            } else {
                vec![col]
            },
            data: vec![],
            total: if root { 1 } else { 3 },
        })
    }
    fn materialize(&self, r: &Region, _: &[u8], _: u64, count: usize) -> Result<Vec<Outcome>> {
        assert_eq!(count, 1);
        Ok(vec![if number(r) == 0 {
            edge(1, Score::ONE)
        } else {
            edge(2, Score::ratio_down(1, 3)?)
        }])
    }
}

#[test]
fn compact_internal_deltas_preserve_historical_proofs_across_compaction() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&WideChild, 3)?;
    let child = NodeId(2);
    let initial = g.summary(child)?;
    assert_eq!((initial.n_rows, initial.n_cols), (62, 80));
    // Frame, kind and owner, two dimensions with one mode byte each, group count.
    assert_eq!(initial.model.len, 16 + 12 + 2 * 5 + 4);
    close_terminal(&mut g, 2, Score::ONE)?;
    let mut history = vec![];
    for pass in 1..=2 {
        for col in 16..80 {
            let info = g.open_cell(&WideChild, child, 0, col, 1)?;
            assert_eq!(info.materialized, pass);
            if col == 47 {
                g.checkpoint()?;
                drop(g);
                g = dir.open();
                assert_eq!(g.cell_info(child, 0, col)?, Some(info));
            }
        }
        g.advance(&WideChild, 1)?;
        let root = g.summary(ROOT)?;
        assert_eq!(root.bounds.lower.ticks(), pass * (S / 3));
        history.push(root);
        g.checkpoint()?;
        drop(g);
        let audit = dir.audit()?;
        assert_eq!(audit.anomalies, 0);
        assert_eq!(audit.bounds, root.bounds);
        assert!(audit.proofs_checked >= 3);
        g = dir.open();
    }
    drop(g);
    for root in history {
        let audit = verify_proof(&dir.0, ROOT, root.proof, CACHE)?;
        assert_eq!(audit.bounds, root.bounds);
        assert_eq!(audit.anomalies, 0);
    }
    let mut kinds = vec![];
    let mut bytes = 0;
    facts(&dir, |tag, payload| {
        if tag == store::MODEL && payload[4..12] == child.0.to_le_bytes() {
            bytes += payload.len() + 16;
            kinds.push(u32::from_le_bytes(payload[..4].try_into().unwrap()));
        }
    })?;
    assert_eq!(kinds.len(), 129);
    for (i, &kind) in kinds.iter().enumerate() {
        assert_eq!(kind, if i % 65 == 0 { 4 } else { 3 });
    }
    assert!(bytes < 21 * 1024, "{bytes} MODEL bytes for 128 edits");
    Ok(())
}

#[test]
fn closed_transpositions_need_no_reverse_links() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    let game = Matrix(2, 2);
    g.advance(&game, 1)?;
    for (id, value) in [(1, Score::ONE), (2, Score::ZERO), (3, half())] {
        close_terminal(&mut g, id, value)?;
    }
    for r in 0..2 {
        for c in 0..2 {
            g.open_cell(&game, ROOT, r, c, 1)?;
        }
    }
    g.checkpoint()?;
    drop(g);
    let (mut links, mut batches) = (0, 0);
    facts(&dir, |tag, _| {
        links += usize::from(tag == store::LINK);
        batches += usize::from(tag == store::BATCH);
    })?;
    assert_eq!((links, batches), (0, 4));
    let audit = dir.audit()?;
    assert_eq!(audit.bounds, Interval::new(Score::new(S / 4)?, half())?);
    assert_eq!(audit.anomalies, 0);
    Ok(())
}

#[test]
fn inspect_actions_uses_all_replies_and_rounds_outward() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    let game = Matrix(2, 3);
    g.advance(&game, 1)?;
    close_terminal(&mut g, 1, Score::ONE)?;
    close_terminal(&mut g, 2, Score::ratio_down(1, 3)?)?;
    close_terminal(&mut g, 3, Score::ZERO)?;
    for c in 0..3 {
        g.open_cell(&game, ROOT, 0, c, 1)?;
    }
    assert_eq!(g.progress()?.upper_covered, 1);
    g.open_cell(&game, ROOT, 1, 1, 1)?;
    assert_eq!(g.progress()?.upper_covered, 2);
    g.checkpoint()?;
    drop(g);
    let report = cli::run(
        [
            "inspect",
            "--store",
            dir.0.to_str().unwrap(),
            "--ram-mib",
            "1",
            "--actions",
        ]
        .into_iter()
        .map(str::to_owned),
        &std::sync::atomic::AtomicBool::new(false),
    )?;
    let mut lines = report.lines();
    let summary = lines.next().unwrap();
    assert!(summary.contains("upper_covered=2/2"));
    assert!(summary.contains("anomalies=0"));
    assert_eq!(
        lines.collect::<Vec<_>>(),
        [
            "P1 row=0 minL=33.3333% minU=33.3334% pos_cols=3/3 open_cols=3",
            "P1 row=1 minL=0.0000% minU=0.0000% pos_cols=0/3 open_cols=1",
            "P2 col=1 maxU=33.3334% lt100_rows=2/2 open_rows=2",
            "P2 col=2 maxU=100.0000% lt100_rows=1/2 open_rows=1",
            "P2 col=0 maxU=100.0000% lt100_rows=0/2 open_rows=1",
        ]
    );
    Ok(())
}

#[test]
fn legacy_snapshot_accepts_deltas_and_compact_reweighting() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    let game = Matrix(62, 80);
    g.advance(&game, 1)?;
    let mut node = g.summary(ROOT)?;
    let mut old = codec::Encoder::default();
    old.u32(2);
    old.u64(ROOT.0);
    for n in [62, 80] {
        old.u32(n);
        for _ in 0..n {
            old.u64(1);
        }
    }
    old.u32(0);
    node.model = g.store.append(store::MODEL, &old.0)?;
    g.store.save(node)?;
    g.checkpoint()?;
    drop(g);

    let mut g = dir.open();
    close_terminal(&mut g, 1, Score::ONE)?;
    g.open_cell(&game, ROOT, 0, 0, 1)?;
    let mut rows = vec![0; 62];
    rows[9] = 2;
    rows[61] = 7;
    let cols = vec![3; 80];
    g.update_witness(ROOT, rows.clone(), cols.clone())?;
    let node = g.summary(ROOT)?;
    // Two sparse weights, one dense axis, and one group.
    assert_eq!(node.model.len, 42 + 4 + 2 * 12 + 80 * 8 + 68);
    g.checkpoint()?;
    drop(g);
    let mut g = dir.open();
    let node = g.summary(ROOT)?;
    let rev = sparse::Revision::load(&mut g.store, node)?;
    assert_eq!(rev.weights(), (rows.as_slice(), cols.as_slice()));
    assert_eq!(rev.info(0, 0)?.unwrap().mass, Score::ONE);

    // A correctly framed record must also obey sparse index order.
    let mut malformed = g.store.payload(store::MODEL, node.model)?;
    let first = 12 + 4 + 1 + 4;
    malformed.copy_within(first..first + 4, first + 12);
    let mut bad = node;
    bad.model = g.store.append(store::MODEL, &malformed)?;
    assert!(matches!(
        sparse::Revision::load(&mut g.store, bad),
        Err(Error::Corrupt(_))
    ));
    Ok(())
}
