use super::*;
use std::{
    fs::{self, File},
    io::Write,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

const CACHE: usize = 64 << 10;
const ROOT: NodeId = PersistentGraph::ROOT;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vgc-proof-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn open(&self) -> PersistentGraph {
        PersistentGraph::open(&self.0, state(0), CACHE).unwrap()
    }

    fn tail(&self, name: &str, staged: bool) -> Result<PathBuf> {
        let slot = fs::read(self.0.join("manifest.0"))?[7] - 1;
        Ok(self
            .0
            .join(format!("{name}.tail.{}", (slot + u8::from(staged)) % 3)))
    }

    // Compare the complete physical image, including the active tail
    // even when checkpoints rotated it into a different slot.
    fn image(&self, file: &str) -> Result<Vec<Vec<u8>>> {
        let mut parts = vec![fs::read(self.0.join(file))?];
        if let Some(name) = file.strip_suffix(".seg") {
            parts.push(fs::read(self.0.join(format!("{name}.blocks")))?);
            parts.push(fs::read(self.tail(name, false)?)?);
        }
        Ok(parts)
    }

    fn logical(&self, i: usize) -> Result<Vec<u8>> {
        store::Store::snapshot(&self.0, CACHE)?.logical(i)
    }

    fn audit(&self) -> Result<Audit> {
        verify_root_proof(&self.0, ROOT, CACHE)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn point(x: Score) -> Interval {
    Interval::new(x, x).unwrap()
}
fn half() -> Score {
    Score::ratio_down(1, 2).unwrap()
}

#[test]
fn grid_extremes_rounding_and_complementary_mass() -> Result<()> {
    assert!(Score::new(S + 1).is_err());
    assert!(Score::ratio_down(0, 0).is_err());
    assert!(Score::ratio_down(2, 1).is_err());
    assert_eq!(Score::ratio_down(u64::MAX, u64::MAX)?, Score::ONE);
    assert_eq!(Score::ONE.mul_down(Score::ONE), Score::ONE);
    assert_eq!(
        Score::new(S - 1)?.mul_down(Score::new(S - 1)?).ticks(),
        S - 2
    );
    assert_eq!(Score::ratio_down(1, u64::MAX)?, Score::ZERO);
    assert_eq!(Score::from_f64_down(f64::from_bits(1))?, Score::ZERO);
    assert_eq!(Score::from_f64_down(0.0)?, Score::ZERO);
    assert!(Score::from_f64_down(f64::NAN).is_err());
    assert!(Score::from_f64_down(0.1)? <= Score::ratio_down(1, 10)?);
    let tiny = Score::new(1)?;
    assert_eq!(half().mul_down(tiny), Score::ZERO);
    assert_eq!(cell_backup([(half(), point(tiny)); 2])?, point(tiny));
    assert_eq!(
        cell_backup([(half(), point(half()))])?,
        Interval::new(Score::new(S / 4)?, Score::new(3 * (S / 4))?)?
    );
    assert_eq!(cell_backup([])?, Interval::UNKNOWN);
    assert!(cell_backup([(Score::ONE, Interval::UNKNOWN); 2]).is_err());
    assert!(matches!(
        point(Score::ZERO).intersect(point(Score::ONE)),
        Err(Error::Contradiction { .. })
    ));
    Ok(())
}

#[test]
fn witnesses_cover_even_zero_weight_opposing_replies() -> Result<()> {
    let (w, l) = (point(Score::ONE), point(Score::ZERO));
    let matrix = [w, l, l, w];
    assert_eq!(verify_strategy(&matrix, &[1, 1], &[1, 1])?, point(half()));
    assert_eq!(
        verify_strategy(&matrix, &[1, 0], &[1, 0])?,
        Interval::UNKNOWN
    );
    assert_eq!(
        verify_strategy(&matrix, &[2, 1], &[1, 2])?,
        Interval::new(Score::new(S / 3)?, Score::new(S - S / 3)?)?
    );
    assert!(verify_strategy(&matrix, &[0, 0], &[1, 2]).is_err());
    assert!(verify_strategy(&matrix, &[u64::MAX, 1], &[1, 2]).is_err());
    assert!(verify_strategy(&matrix, &[1], &[1, 2]).is_err());
    Ok(())
}

fn state(i: u32) -> Region {
    let mut bytes = vec![0; 128];
    bytes[..4].copy_from_slice(&i.to_le_bytes());
    Region::exact(bytes)
}

fn number(region: &Region) -> u32 {
    u32::from_le_bytes(region.canonical[..4].try_into().unwrap())
}

fn edge(to: u32, p: Score) -> Outcome {
    Outcome {
        probability_lower: p,
        successor: state(to),
        upper_successor: None,
    }
}

fn chance(outcomes: Vec<Outcome>) -> Expansion {
    Expansion::Matrix {
        rows: vec![1],
        cols: vec![1],
        cells: vec![outcomes],
    }
}

struct Chain(u32);
impl Game for Chain {
    fn expand(&self, region: &Region) -> Result<Expansion> {
        let i = number(region);
        Ok(if i == self.0 {
            Expansion::Terminal(half())
        } else {
            chance(vec![edge(i + 1, Score::ONE)])
        })
    }
}

#[test]
fn evicted_parent_chain_reloads_and_audits_with_tiny_caches() -> Result<()> {
    let dir = Temp::new();
    let game = Chain(1100);
    let mut g = dir.open();
    assert_eq!(g.advance(&game, 1100)?, 1100);
    let stats = g.cache_stats();
    assert!(stats.disk_runs >= 1 && stats.summary_evictions > 0 && stats.payload_evictions > 0);
    assert!(stats.summary_bytes + stats.payload_bytes + stats.index_bytes <= CACHE);
    assert_eq!(g.region(ROOT)?, state(0));
    assert!(g.cache_stats().summary_misses > stats.summary_misses);
    assert_eq!(g.summary(ROOT)?.bounds, Interval::UNKNOWN);
    g.checkpoint()?;
    drop(g);

    let mut g = dir.open();
    assert_eq!(g.advance(&game, 2000)?, 1101);
    assert_eq!(g.summary(ROOT)?.bounds, point(half()));
    assert!(g.cache_stats().summary_evictions > 0);
    g.checkpoint()?;
    drop(g);
    assert_eq!(
        dir.audit()?,
        Audit {
            bounds: point(half()),
            proofs_checked: 1101,
            strategy_trees: 0,
            anomalies: 0
        }
    );
    Ok(())
}

struct Loop;
impl Game for Loop {
    fn expand(&self, region: &Region) -> Result<Expansion> {
        Ok(if number(region) == 0 {
            chance(vec![edge(0, half()), edge(1, half())])
        } else {
            Expansion::Terminal(Score::ONE)
        })
    }
}

#[test]
fn cyclic_states_use_older_versions_and_reject_circular_certificates() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&Loop, 1)?;
    assert_eq!(g.summary(ROOT)?.bounds, Interval::UNKNOWN);
    g.advance(&Loop, 3)?;
    let s = g.summary(ROOT)?;
    assert_eq!(s.bounds.lower.ticks(), 3 * (S / 4));
    assert_eq!(s.bounds.upper, Score::ONE);
    g.checkpoint()?;
    drop(g);
    assert_eq!(dir.audit()?.proofs_checked, 3);

    // Forge a valid-CRC dependency on this very proof, bypassing the producer.
    let file = dir.tail("proofs", false)?;
    let mut bytes = dir.logical(1)?;
    let start = (s.proof.0 - 1) as usize;
    let mut frame = codec::Encoder(codec::Decoder::checked(&bytes[start..])?.0.to_vec());
    let first_child = 12 + 5 * 8;
    frame.0[first_child..first_child + 8].copy_from_slice(&s.proof.0.to_le_bytes());
    bytes[start..].copy_from_slice(&frame.finish());
    fs::write(file, codec::Encoder(bytes).finish())?;
    assert!(matches!(dir.audit(),Err(Error::CircularProof(id)) if id == s.proof));
    Ok(())
}

#[test]
fn torn_uncommitted_streams_and_damaged_latest_manifest_recover() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&Loop, 5)?;
    let expected = g.summary(ROOT)?;
    g.checkpoint()?;
    g.advance(&Loop, 4)?;
    // Simulate a spill without a fence so both streams have real tails
    // to tear, even when every mutation would still fit in RAM.
    g.store.flush_streams()?;
    drop(g);
    for path in [dir.0.join("wal"), dir.tail("proofs", true)?] {
        let file = File::options().write(true).open(path)?;
        file.set_len(file.metadata()?.len() - 5)?;
    }
    File::options()
        .append(true)
        .open(dir.0.join("facts.seg"))?
        .write_all(b"VPG")?;
    fs::write(dir.0.join("manifest.0"), [0; 128])?;
    let mut g = dir.open();
    assert_eq!(g.generation(), Generation(5));
    assert_eq!(g.summary(ROOT)?, expected);
    assert_eq!(g.advance(&Loop, 1)?, 1);
    let updated = g.summary(ROOT)?.bounds;
    assert!(updated.lower > expected.bounds.lower);
    g.checkpoint()?;
    drop(g);
    assert_eq!(dir.audit()?.bounds, updated);
    Ok(())
}

#[test]
fn incomplete_segment_falls_back_to_previous_fence() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&Loop, 3)?;
    let first = g.summary(ROOT)?;
    g.checkpoint()?;
    g.advance(&Loop, 2)?;
    g.checkpoint()?;
    drop(g);
    let file = File::options()
        .write(true)
        .open(dir.tail("proofs", false)?)?;
    file.set_len(file.metadata()?.len() - 1)?;
    let mut g = dir.open();
    assert_eq!(g.generation(), Generation(3));
    assert_eq!(g.summary(ROOT)?, first);
    Ok(())
}

struct Diamond;
impl Game for Diamond {
    fn expand(&self, region: &Region) -> Result<Expansion> {
        Ok(match number(region) {
            0 => Expansion::Matrix {
                rows: vec![1, 1],
                cols: vec![1, 1],
                cells: [1, 2, 2, 1].map(|i| vec![edge(i, Score::ONE)]).into(),
            },
            1 | 2 => chance(vec![edge(number(region) + 2, half()), edge(5, half())]),
            3 => Expansion::Terminal(Score::ONE),
            4 => Expansion::Terminal(Score::ZERO),
            5 => Expansion::Terminal(half()),
            _ => unreachable!(),
        })
    }
}

#[test]
fn deterministic_units_resume_across_spills_and_shared_successors() -> Result<()> {
    let full = Temp::new();
    let split = Temp::new();
    for (dir, chunks) in [(&full, &[9][..]), (&split, &[2, 1, 3, 3][..])] {
        for &units in chunks {
            let mut g = dir.open();
            assert_eq!(g.advance(&Diamond, units)?, units);
            g.checkpoint()?;
        }
    }
    let mut a = full.open();
    let mut b = split.open();
    assert_eq!(a.node_count(), 6);
    assert_eq!(a.node_count(), b.node_count());
    assert_eq!(a.generation(), b.generation());
    for n in 1..=6 {
        assert_eq!(a.summary(NodeId(n))?, b.summary(NodeId(n))?);
    }
    assert_eq!(a.summary(ROOT)?.bounds, point(half()));
    drop((a, b));
    for name in ["facts.seg", "proofs.seg", "queue"] {
        assert_eq!(full.image(name)?, split.image(name)?);
    }
    assert_eq!(full.audit()?, split.audit()?);
    assert_eq!(full.audit()?.proofs_checked, 6);
    Ok(())
}

#[test]
fn matching_disk_fingerprint_still_requires_full_region_equality() -> Result<()> {
    let dir = Temp::new();
    drop(dir.open());
    let other = state(1);
    // Model a real collision by replacing only the accelerator key.
    let mut entry = codec::Encoder::default();
    entry.u64(other.fingerprint());
    entry.u64(ROOT.0);
    let mut index = File::options().write(true).open(dir.0.join("index"))?;
    index.write_all(&entry.finish())?;
    let mut g = dir.open();
    g.advance(&Chain(1), 1)?;
    assert_eq!(g.node_count(), 2);
    assert_eq!(g.region(NodeId(2))?, other);
    Ok(())
}

#[test]
fn audit_reads_committed_snapshot_without_changing_tails_and_checks_crc() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&Loop, 4)?;
    g.checkpoint()?;
    let certified = g.summary(ROOT)?;
    g.advance(&Loop, 2)?;
    drop(g);
    let files = ["proofs.seg", "wal", "summary.pages"];
    let image = dir.image("proofs.seg")?;
    let before = files.map(|name| fs::read(dir.0.join(name)).unwrap());
    assert_eq!(dir.audit()?.bounds, certified.bounds);
    for (name, original) in files.iter().zip(before) {
        assert_eq!(fs::read(dir.0.join(name))?, original);
    }
    assert_eq!(dir.image("proofs.seg")?, image);
    let mut proofs = File::options()
        .write(true)
        .open(dir.tail("proofs", false)?)?;
    codec::write_at(&mut proofs, certified.proof.0 - 1, b"BAD")?;
    assert!(matches!(dir.audit(), Err(Error::Corrupt("CRC"))));
    Ok(())
}

#[test]
fn manifest_restores_torn_wal_fence_and_bad_expansion_cannot_commit() -> Result<()> {
    struct Excess;
    impl Game for Excess {
        fn expand(&self, _: &Region) -> Result<Expansion> {
            Ok(chance(vec![edge(1, Score::ONE), edge(2, half())]))
        }
    }
    let dir = Temp::new();
    let mut g = dir.open();
    // Interrupt after manifest sync but before the normal WAL reset.
    g.store.seal()?;
    g.store.apply_pages()?;
    g.store.publish()?;
    drop(g);
    let wal = File::options().write(true).open(dir.0.join("wal"))?;
    wal.set_len(wal.metadata()?.len() - 3)?;
    let mut g = dir.open();
    assert!(matches!(
        g.advance(&Excess, 1),
        Err(Error::Invalid("excess mass"))
    ));
    assert!(g.checkpoint().is_err());
    drop(g);
    let mut g = dir.open();
    assert_eq!(g.node_count(), 1);
    assert_eq!(g.generation(), Generation(0));
    assert_eq!(g.advance(&Chain(0), 1)?, 1);
    assert_eq!(g.summary(ROOT)?.bounds, point(half()));
    Ok(())
}

mod native;
mod revisions;

mod closure;

#[test]
fn tactical_sweeps_choose_a_reply_safe_action_and_intersect_both_proofs() -> Result<()> {
    // The second action secures exactly half for either player. Each reply
    // needs a separate continuation, with 16 equiprobable terminal events.
    struct Fork;
    impl Game for Fork {
        fn expand(&self, r: &Region) -> Result<Expansion> {
            Ok(match number(r) {
                0 => Expansion::Sparse {
                    n_rows: 8,
                    n_cols: 8,
                },
                1..=3 => Expansion::Sparse {
                    n_rows: 1,
                    n_cols: 1,
                },
                4 => Expansion::Terminal(Score::ZERO),
                5 => Expansion::Terminal(half()),
                _ => Expansion::Terminal(Score::ONE),
            })
        }
        fn open_cell(&self, region: &Region, r: usize, c: usize) -> Result<Chance> {
            let root = number(region) == 0;
            let next = if root {
                2 + u8::from(r == 1) - u8::from(c == 1)
            } else {
                number(region) as u8 + 3
            };
            Ok(Chance {
                rows: vec![r],
                cols: vec![c],
                total: if root { 1 } else { 16 },
                data: vec![next],
            })
        }
        fn materialize(
            &self,
            region: &Region,
            data: &[u8],
            _: u64,
            n: usize,
        ) -> Result<Vec<Outcome>> {
            let p = if number(region) == 0 {
                Score::ONE
            } else {
                Score::ratio_down(1, 16)?
            };
            Ok((0..n).map(|_| edge(u32::from(data[0]), p)).collect())
        }
    }
    let dir = Temp::new();
    let mut graph = dir.open();
    graph.advance(&Fork, 1)?;
    for side in [0, 1] {
        let node = graph.summary(ROOT)?;
        graph.store.tick();
        assert!(tactics::deepen(&mut graph.store, &Fork, node, side)?);
        graph.checkpoint()?;
        drop(graph);
        let audit = dir.audit()?;
        assert_eq!(
            audit.bounds,
            Interval::new(half(), if side == 0 { Score::ONE } else { half() })?
        );
        assert_eq!(audit.strategy_trees, side as u64 + 1);
        graph = PersistentGraph::resume(&dir.0, CACHE)?;
    }
    Ok(())
}
mod corners;
mod cursors;
mod scheduler;
mod storage;
