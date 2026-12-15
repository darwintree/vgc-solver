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
    // Hold the initial uniform witness fixed while recording the matrix.
    // Scheduled play can now find both improvements in one publication.
    open_uniform_matrix(&mut g)?;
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
    assert_eq!(g.cell_info(ROOT, 0, 0)?.unwrap().materialized, 2);
    // Freeze the same half-mass prefix before continuing scheduled play.
    g.open_cell(&Partial(64), ROOT, 0, 0, 30)?;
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

pub(super) fn facts(dir: &Temp, mut visit: impl FnMut(u32, &[u8])) -> Result<()> {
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

fn open_uniform_matrix(g: &mut PersistentGraph) -> Result<()> {
    let game = Matrix(2, 2);
    g.advance(&game, 1)?;
    for (id, value) in [(1, Score::ONE), (2, Score::ZERO), (3, half())] {
        close_terminal(g, id, value)?;
    }
    for r in 0..2 {
        for c in 0..2 {
            g.open_cell(&game, ROOT, r, c, 1)?;
        }
    }
    Ok(())
}

#[test]
fn closed_transpositions_need_no_reverse_links() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    open_uniform_matrix(&mut g)?;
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
    // Frame, kind and owner, predecessor, two axis headers and weights.
    assert_eq!(node.model.len, 16 + 12 + 16 + 10 + 4 + 2 * 12 + 80 * 8);
    g.checkpoint()?;
    drop(g);
    let mut g = dir.open();
    let node = g.summary(ROOT)?;
    let rev = sparse::Revision::load(&mut g.store, node)?;
    assert_eq!(rev.weights(), (rows.as_slice(), cols.as_slice()));
    assert_eq!(rev.info(0, 0)?.unwrap().mass, Score::ONE);

    // A correctly framed record must also obey sparse index order.
    let mut malformed = g.store.payload(store::MODEL, node.model)?;
    let first = 12 + 16 + 4 + 1 + 4;
    malformed.copy_within(first..first + 4, first + 12);
    let mut bad = node;
    bad.model = g.store.append(store::MODEL, &malformed)?;
    assert!(matches!(
        sparse::Revision::load(&mut g.store, bad),
        Err(Error::Corrupt(_))
    ));

    // Make a correctly checksummed self-reference. Reject the chain
    // before following a predecessor that overlaps the current frame.
    let mut cyclic = g.store.payload(store::MODEL, node.model)?;
    let offset = bad.model.offset + u64::from(bad.model.len);
    cyclic[16..24].copy_from_slice(&offset.to_le_bytes());
    bad.model = g.store.append(store::MODEL, &cyclic)?;
    assert_eq!(bad.model.offset, offset);
    assert!(matches!(
        sparse::Revision::load(&mut g.store, bad),
        Err(Error::Corrupt("model delta chain"))
    ));
    Ok(())
}

fn root_models(dir: &Temp) -> Result<Vec<(u32, usize)>> {
    let mut records = Vec::new();
    facts(dir, |tag, payload| {
        if tag == store::MODEL && payload[4..12] == ROOT.0.to_le_bytes() {
            records.push((
                u32::from_le_bytes(payload[..4].try_into().unwrap()),
                payload.len() + 16,
            ));
        }
    })?;
    Ok(records)
}

// On Matrix(65, 2) only the top-left two diagonal cells are nonzero.
// These strategies approach the saddle point from opposite sides.
fn strategies(n: u64) -> (Vec<u64>, Vec<u64>) {
    let mut x = vec![0; 65];
    x[0] = n;
    x[1] = 2 * n + 1;
    (x, vec![n + 1, 2 * n])
}

#[test]
fn interleaved_weight_and_group_deltas_compact_and_resume_identically() -> Result<()> {
    let full = Temp::new();
    let split = Temp::new();
    for (dir, restart) in [(&full, false), (&split, true)] {
        let game = Matrix(65, 2);
        let mut g = dir.open();
        g.advance(&game, 1)?;
        for (id, value) in [(1, Score::ONE), (2, Score::ZERO), (3, half())] {
            close_terminal(&mut g, id, value)?;
        }
        let mut history = vec![];
        let (mut groups, mut updates) = (0, 0);
        // 128 pairs, a weight change at compaction, then two more pairs.
        for edit in 1..=261 {
            let weight_edit = if edit <= 256 {
                edit % 2 == 0
            } else {
                edit % 2 == 1
            };
            if weight_edit {
                updates += 1;
                let (x, y) = strategies(updates);
                g.update_witness(ROOT, x, y)?;
            } else {
                g.open_cell(&game, ROOT, groups / 2, groups % 2, 1)?;
                groups += 1;
            }
            if matches!(edit, 128 | 255..=261) {
                let node = g.summary(ROOT)?;
                if restart {
                    g.checkpoint()?;
                    drop(g);
                    assert_eq!(dir.audit()?.bounds, node.bounds);
                    g = dir.open();
                }
                assert_eq!(g.summary(ROOT)?, node);
                let rev = sparse::Revision::load(&mut g.store, node)?;
                let (x, y) = strategies(updates);
                assert_eq!(rev.weights(), (x.as_slice(), y.as_slice()));
                assert_eq!(rev.group_count(), groups);
                assert_eq!(rev.info(0, 0)?.unwrap().mass, Score::ONE);
                assert_eq!(
                    node.bounds.lower,
                    Score::ratio_down(updates, 3 * updates + 1)?
                );
                history.push(node);
            }
        }
        g.checkpoint()?;
        drop(g);
        let audit = dir.audit()?;
        assert_eq!(audit.anomalies, 0);
        assert_eq!(audit.bounds, history.last().unwrap().bounds);
        assert_eq!(
            audit.bounds.upper.ticks(),
            S - Score::ratio_down(2 * updates, 3 * updates + 1)?.ticks()
        );
        for node in history {
            let proof = verify_proof(&dir.0, ROOT, node.proof, CACHE)?;
            assert_eq!(proof.bounds, node.bounds);
            assert_eq!(proof.anomalies, 0);
        }
    }

    let records = root_models(&full)?;
    assert_eq!(records.len(), 262);
    assert_eq!(records[0], (4, 42));
    assert_eq!(records[257], (4, 86 + 128 * 68));
    for run in [&records[1..257], &records[258..]] {
        for pair in run.chunks(2) {
            assert_eq!(pair, [(3, 116), (5, 98)]);
        }
    }
    assert!(fs::metadata(full.0.join("facts.seg"))?.len() < 50 * 1024);
    for file in ["facts.seg", "proofs.seg", "summary.pages", "queue"] {
        assert!(
            fs::read(full.0.join(file))? == fs::read(split.0.join(file))?,
            "{file}"
        );
    }
    Ok(())
}

#[test]
fn scheduled_mixed_certification_writes_a_weight_delta() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&Matrix(2, 2), 32)?;
    g.checkpoint()?;
    drop(g);
    let records = root_models(&dir)?;
    assert_eq!(records.iter().filter(|&&(kind, _)| kind == 4).count(), 1);
    assert!(records.iter().any(|&(kind, _)| kind == 5));
    let audit = dir.audit()?;
    assert_eq!(
        audit.bounds,
        Interval::new(Score::new(S / 3)?, Score::new(S / 3 + 1)?)?
    );
    assert_eq!(audit.anomalies, 0);
    Ok(())
}

// The large group is outside both supports. The group at (0,1) also
// appears outside them until its alias on row 2 is taken into account.
struct SupportCross;
impl Game for SupportCross {
    fn expand(&self, r: &Region) -> Result<Expansion> {
        if number(r) == 4 {
            Ok(Expansion::Terminal(Score::ratio_down(3, 4)?))
        } else {
            Matrix(3, 3).expand(r)
        }
    }

    fn open_cell(&self, _: &Region, row: usize, col: usize) -> Result<Chance> {
        let (child, total) = match (row, col) {
            (0, 2) => (1, 4096),
            (1, _) => (3, 1),
            (2, 2) => (4, 1),
            _ => (1, 1),
        };
        Ok(Chance {
            rows: if col == 1 && row != 1 {
                vec![0, 2]
            } else {
                vec![row]
            },
            cols: vec![col],
            total,
            data: vec![child, u8::from(total == 4096)],
        })
    }
    fn materialize(&self, _: &Region, data: &[u8], _: u64, count: usize) -> Result<Vec<Outcome>> {
        let p = if data[1] == 1 {
            Score::ratio_down(1, 4096)?
        } else {
            Score::ONE
        };
        Ok((0..count).map(|_| edge(data[0] as u32, p)).collect())
    }
}

#[test]
fn support_proof_keeps_shared_aliases_and_replays_legacy_full_evidence() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&SupportCross, 1)?;
    for (id, score) in [(1, Score::ONE), (3, half()), (4, Score::ratio_down(3, 4)?)] {
        close_terminal(&mut g, id, score)?;
    }
    g.update_witness(ROOT, vec![0, 0, 1], vec![1, 0, 0])?;
    g.open_cell(&SupportCross, ROOT, 0, 2, 4096)?;
    for col in 0..3 {
        g.open_cell(&SupportCross, ROOT, 1, col, 1)?;
    }
    // The zero-weight pure row secures 1/2. Its proof needs the legacy
    // full traversal and spills four complete blocks of references.
    let full = g.summary(ROOT)?;
    assert_eq!(full.bounds.lower, half());
    let length_word = |g: &mut PersistentGraph, proof| -> Result<u64> {
        let b = g.store.proof_bytes(proof)?;
        // Owner, generation, witness, lower, upper, prior.
        codec::Decoder(&b[6 * 8..]).u64()
    };
    assert_eq!(length_word(&mut g, full.proof)?, 4099 * 8);
    g.checkpoint()?;
    drop(g);
    let mut g = dir.open();
    g.open_cell(&SupportCross, ROOT, 2, 0, 1)?;
    g.open_cell(&SupportCross, ROOT, 2, 2, 1)?;
    g.open_cell(&SupportCross, ROOT, 0, 1, 1)?;
    let compact = g.summary(ROOT)?;
    assert_eq!(compact.bounds.lower, Score::ratio_down(3, 4)?);
    // Three row-2 replies and (1,0) for the opposing strategy.
    assert_eq!(length_word(&mut g, compact.proof)?, 4 * 8 + 1);
    g.checkpoint()?;
    drop(g);
    let mut blocks = 0;
    facts(&dir, |tag, _| {
        blocks += usize::from(tag == evidence::EVIDENCE)
    })?;
    assert_eq!(blocks, 4);
    let old = verify_proof(&dir.0, ROOT, full.proof, CACHE)?;
    assert_eq!(old.bounds, full.bounds);
    assert_eq!(old.anomalies, 0);
    let audit = dir.audit()?;
    assert_eq!(audit.bounds, compact.bounds);
    assert_eq!(audit.anomalies, 0);
    Ok(())
}

// Only row zero remains live. Its geometric batches straddle each
// publication threshold, ending with a single tick of uncredited mass.
struct TickBatches(usize);
const BASE: u64 = 1 << 48;
const RELATIVE: u64 = BASE >> 6;
const ABSOLUTE: u64 = S / 10_000;

impl Game for TickBatches {
    fn expand(&self, r: &Region) -> Result<Expansion> {
        Matrix(self.0, 1).expand(r)
    }
    fn open_cell(&self, _: &Region, row: usize, col: usize) -> Result<Chance> {
        Ok(Chance {
            rows: vec![row],
            cols: vec![col],
            total: if row == 0 { 79 } else { 1 },
            data: vec![u8::from(row == 0)],
        })
    }
    fn materialize(
        &self,
        _: &Region,
        data: &[u8],
        start: u64,
        count: usize,
    ) -> Result<Vec<Outcome>> {
        if data[0] == 0 {
            return Ok(vec![edge(2, Score::ONE)]);
        }
        (start..start + count as u64)
            .map(|i| {
                let (child, ticks) = match i {
                    0 => (1, BASE),
                    1 => (2, S / 4),
                    2 => (1, 1),
                    3 => (2, 1),
                    6 => (1, RELATIVE - 2),
                    7 => (2, ABSOLUTE - 2),
                    14 => (1, 1),
                    30 => (2, 1),
                    46 => (2, ABSOLUTE - 1),
                    62 => (1, S - (BASE + RELATIVE) - (S / 4 + 2 * ABSOLUTE)),
                    78 => (2, 1),
                    _ => (1, 0),
                };
                Ok(edge(child, Score::new(ticks)?))
            })
            .collect()
    }
}

fn ticking_root(dir: &Temp, game: &TickBatches) -> Result<PersistentGraph> {
    let mut g = dir.open();
    g.advance(game, 1)?;
    close_terminal(&mut g, 1, Score::ONE)?;
    close_terminal(&mut g, 2, Score::ZERO)?;
    for r in 1..game.0 {
        g.open_cell(game, ROOT, r, 0, 1)?;
    }
    Ok(g)
}

#[test]
fn wide_root_publication_accumulates_ticks_across_arbitrary_restarts() -> Result<()> {
    let full = Temp::new();
    let split = Temp::new();
    let game = TickBatches(65);
    let lo = BASE + RELATIVE;
    let hi = S / 4 + ABSOLUTE - 1;
    let final_gain = hi + ABSOLUTE;
    let exact = S - final_gain - 1;
    let expected = [
        (2, BASE, S / 4),
        (6, BASE, S / 4),
        (14, BASE, S / 4),
        (30, lo, hi),
        (46, lo, hi),
        (62, lo, final_gain),
        (78, exact, final_gain),
        (79, exact, final_gain + 1),
    ];
    for (dir, restart) in [(&full, false), (&split, true)] {
        let mut g = ticking_root(dir, &game)?;
        for (prefix, lower, upper_gain) in expected {
            let before = g.summary(ROOT)?;
            assert_eq!(g.advance(&game, 1)?, 1);
            // No empty certification unit is allowed between batches.
            assert_eq!(g.cell_info(ROOT, 0, 0)?.unwrap().materialized, prefix);
            let now = g.summary(ROOT)?;
            assert_eq!(
                now.bounds,
                Interval::new(Score::new(lower)?, Score::new(S - upper_gain)?)?
            );
            assert_eq!(now.proof == before.proof, now.bounds == before.bounds);
            if restart {
                g.checkpoint()?;
                drop(g);
                assert_eq!(dir.audit()?.bounds, now.bounds);
                g = dir.open();
            }
        }
        g.checkpoint()?;
        drop(g);
        let audit = dir.audit()?;
        assert_eq!(audit.bounds, point(Score::new(exact)?));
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

#[test]
fn small_roots_and_manual_openings_publish_even_a_single_tick() -> Result<()> {
    for rows in [64, 65] {
        let dir = Temp::new();
        let game = TickBatches(rows);
        let mut g = ticking_root(&dir, &game)?;
        g.advance(&game, 1)?;
        if rows == 64 {
            g.advance(&game, 1)?;
        } else {
            g.open_cell(&game, ROOT, 0, 0, 4)?;
        }
        g.checkpoint()?;
        drop(g);
        let audit = dir.audit()?;
        assert_eq!(audit.bounds.lower.ticks(), BASE + 1);
        assert_eq!(S - audit.bounds.upper.ticks(), S / 4 + 1);
        assert_eq!(audit.anomalies, 0);
    }
    Ok(())
}
