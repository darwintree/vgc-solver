use super::*;
use std::cell::RefCell;

// Either row gives the same distribution, but the two enumerate the
// disjoint outcomes in opposite orders. Rebuilding via the sorted first
// alias would mix two prefixes instead of continuing the original one.
#[derive(Default)]
struct Fanout {
    opens: RefCell<Vec<(usize, usize)>>,
    batches: RefCell<Vec<(u8, u64, usize)>>,
    change_total: bool,
    change_data: bool,
}

impl Game for Fanout {
    fn expand(&self, r: &Region) -> Result<Expansion> {
        Ok(match number(r) {
            0 => Expansion::Sparse {
                n_rows: 2,
                n_cols: 2,
            },
            1 => Expansion::Terminal(Score::ONE),
            _ => Expansion::Terminal(Score::ZERO),
        })
    }
    fn open_cell(&self, _: &Region, row: usize, col: usize) -> Result<Chance> {
        self.opens.borrow_mut().push((row, col));
        let mut data = vec![0xa5; 4096];
        data[0] = row as u8;
        data[1] = col as u8;
        data[2] = u8::from(self.change_data);
        Ok(Chance {
            rows: vec![0, 1],
            cols: vec![col],
            total: 4096 + u64::from(self.change_total),
            data,
        })
    }
    fn materialize(
        &self,
        _: &Region,
        data: &[u8],
        start: u64,
        count: usize,
    ) -> Result<Vec<Outcome>> {
        self.batches.borrow_mut().push((data[1], start, count));
        let p = Score::ratio_down(1, 4096)?;
        Ok((start..start + count as u64)
            .map(|i| {
                let win = (i < 2048) == (data[0] == 1);
                edge(if win { 1 } else { 2 }, p)
            })
            .collect())
    }
}

fn check_facts(mut bytes: &[u8]) -> Result<()> {
    let mut cursor_bytes = 0;
    let mut batches = 0;
    while !bytes.is_empty() {
        let mut header = codec::Decoder(bytes);
        let tag = header.tag()?;
        let len = header.u32()? as usize;
        let (frame, tail) = bytes.split_at(len);
        codec::Decoder::checked(frame)?;
        if tag == store::LEGACY_CURSOR {
            cursor_bytes += len;
        }
        if tag == store::BATCH {
            batches += 1;
        }
        bytes = tail;
    }
    assert_eq!(cursor_bytes, 0);
    assert_eq!(batches, 6);
    Ok(())
}

#[test]
fn cursor_eviction_and_restart_replay_the_same_fact_and_proof_bytes() -> Result<()> {
    let full = Temp::new();
    let split = Temp::new();
    for (dir, restart) in [(&full, false), (&split, true)] {
        let game = Fanout::default();
        let budget = if restart { CACHE } else { 1 << 20 };
        let mut g = PersistentGraph::open(&dir.0, state(0), budget)?;
        g.advance(&game, 1)?;
        let a = g.open_cell(&game, ROOT, 1, 0, 16)?;
        assert_eq!(a.cursor_bytes, 4096);
        assert_eq!(g.open_cell(&game, ROOT, 0, 0, 8)?.id, a.id);
        assert_eq!(*game.opens.borrow(), [(1, 0)]);
        // Two 4 KiB cursors fit in the large pool, only one in the small pool.
        let b = g.open_cell(&game, ROOT, 0, 1, 4)?;
        let part = g.open_cell(&game, ROOT, 0, 0, 32)?;
        assert_eq!(part.materialized, 56);
        let stats = g.cache_stats();
        assert!(
            stats.summary_bytes + stats.payload_bytes + stats.index_bytes + stats.buffer_bytes
                <= budget
        );
        if restart {
            assert_eq!(*game.opens.borrow(), [(1, 0), (0, 1), (1, 0)]);
            g.checkpoint()?;
            drop(g);
            g = dir.open();
            assert_eq!(g.cell_info(ROOT, 0, 0)?, Some(part));
        }
        for (col, expected) in [(0, a), (1, b)] {
            let complete = g.open_cell(&game, ROOT, 0, col, 4096)?;
            assert_eq!(complete.id, expected.id);
            assert_eq!(complete.materialized, 4096);
            assert_eq!(complete.mass, Score::ONE);
        }
        assert_eq!(
            *game.batches.borrow(),
            [
                (0, 0, 16),
                (0, 16, 8),
                (1, 0, 4),
                (0, 24, 32),
                (0, 56, 4040),
                (1, 4, 4092)
            ]
        );
        if restart {
            assert_eq!(
                *game.opens.borrow(),
                [(1, 0), (0, 1), (1, 0), (1, 0), (0, 1)]
            );
        } else {
            assert_eq!(*game.opens.borrow(), [(1, 0), (0, 1)]);
        }
        g.advance(&game, 12)?;
        g.checkpoint()?;
        drop(g);
        check_facts(&fs::read(dir.0.join("facts.seg"))?)?;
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

#[test]
fn inconsistent_rebuild_cannot_extend_a_committed_prefix() -> Result<()> {
    let dir = Temp::new();
    let game = Fanout::default();
    let mut g = dir.open();
    g.advance(&game, 1)?;
    let first = g.open_cell(&game, ROOT, 1, 0, 16)?;
    g.checkpoint()?;
    drop(g);
    for change_total in [true, false] {
        let changed = Fanout {
            change_total,
            change_data: !change_total,
            ..Fanout::default()
        };
        let mut g = dir.open();
        assert!(matches!(
            g.open_cell(&changed, ROOT, 0, 0, 4),
            Err(Error::Invalid(_))
        ));
        assert!(changed.batches.borrow().is_empty());
        assert!(g.checkpoint().is_err());
    }
    let mut g = dir.open();
    assert_eq!(g.cell_info(ROOT, 0, 0)?, Some(first));
    assert_eq!(g.open_cell(&game, ROOT, 0, 0, 4)?.materialized, 20);
    Ok(())
}
