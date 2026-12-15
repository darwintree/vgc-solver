use super::*;

fn len(dir: &Temp, name: &str) -> u64 {
    fs::metadata(dir.0.join(name)).unwrap().len()
}

#[test]
fn a_thousand_visits_write_one_image_and_reset_the_log() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    let before = g.cache_stats();
    assert!(
        before.summary_bytes + before.payload_bytes + before.index_bytes + before.buffer_bytes
            <= CACHE
    );
    let pages = fs::read(dir.0.join("summary.pages"))?;
    for _ in 0..1000 {
        let s = g.summary(ROOT)?;
        g.store.visit(s)?;
    }
    assert_eq!(
        g.cache_stats().disk_written_bytes,
        before.disk_written_bytes
    );
    assert_eq!(len(&dir, "wal"), 0);
    assert_eq!(fs::read(dir.0.join("summary.pages"))?, pages);
    g.checkpoint()?;
    assert_eq!(len(&dir, "wal"), 0);
    let written = g.cache_stats().disk_written_bytes;
    // One summary, sorted-run footer, fence, previous head and image,
    // applied image and two compact manifests, plus scheduler metadata.
    assert_eq!(
        written - before.disk_written_bytes,
        8 * 128 + len(&dir, "schedule.seg")
    );
    drop(g);
    let mut g = dir.open();
    assert_eq!(g.cache_stats().disk_written_bytes, written);
    assert_eq!(g.summary(ROOT)?.visits, 1000);
    Ok(())
}

#[test]
fn repeated_spills_read_the_latest_image_without_installing_pages() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    let original = fs::read(dir.0.join("summary.pages"))?;
    for i in 1..400 {
        g.store.intern(&state(i))?;
    }
    for pass in 1..=3 {
        for i in 1..=400 {
            let s = g.summary(NodeId(i))?;
            assert_eq!(s.visits, pass - 1);
            g.store.visit(s)?;
        }
    }
    assert!(len(&dir, "wal") > 0);
    assert_eq!(fs::read(dir.0.join("summary.pages"))?, original);
    g.checkpoint()?;
    assert_eq!(len(&dir, "wal"), 0);
    drop(g);
    let mut g = dir.open();
    for i in 1..=400 {
        assert_eq!(g.summary(NodeId(i))?.visits, 3);
    }
    Ok(())
}

#[test]
fn interrupted_install_is_replayable_in_place_and_read_only() -> Result<()> {
    for phase in 0..4 {
        let dir = Temp::new();
        let mut g = dir.open();
        g.advance(&Loop, 3)?;
        g.checkpoint()?;
        let old = g.summary(ROOT)?;
        g.advance(&Loop, 3)?;
        let next = g.summary(ROOT)?;
        g.scheduler.save(&mut g.store)?;
        g.store.seal()?;
        drop(g);
        if phase == 0 {
            // The new fence never became durable.
            let f = File::options().write(true).open(dir.0.join("wal"))?;
            f.set_len(f.metadata()?.len() - 1)?;
        } else if phase == 2 {
            // Crash during a page write, after the redo fence synced.
            let mut f = File::options()
                .write(true)
                .open(dir.0.join("summary.pages"))?;
            codec::write_at(&mut f, 0, &[0; 63])?;
        } else if phase == 3 {
            // A committed append stream is shorter than the new fence.
            let f = File::options()
                .write(true)
                .open(dir.tail("proofs", true)?)?;
            f.set_len(f.metadata()?.len() - 1)?;
        }
        let expected = if phase == 0 || phase == 3 { old } else { next };
        let files = ["wal", "summary.pages", "manifest.0", "manifest.1"];
        let before = files.map(|name| fs::read(dir.0.join(name)).unwrap());
        assert_eq!(dir.audit()?.bounds, expected.bounds);
        for (name, bytes) in files.into_iter().zip(before) {
            assert_eq!(fs::read(dir.0.join(name))?, bytes);
        }
        let mut g = dir.open();
        assert_eq!(g.summary(ROOT)?, expected);
        assert_eq!(len(&dir, "wal"), 0);
        drop(g);
        assert_eq!(dir.audit()?.bounds, expected.bounds);
    }
    Ok(())
}

#[test]
fn disk_limit_stops_and_resumes_a_verified_native_store() -> Result<()> {
    use crate::{
        abi::{encode_persistent_state, encode_static_context},
        solver::search::tests::deterministic_ko,
    };
    let dir = Temp::new();
    let (ctx, st) = deterministic_ko();
    let path = dir.0.join("store");
    fs::write(dir.0.join("input.ctx"), encode_static_context(&ctx))?;
    fs::write(dir.0.join("input.state"), encode_persistent_state(&st))?;
    let run = |cmd: &str| {
        let mut args: Vec<_> = cmd.split_whitespace().map(String::from).collect();
        args.extend([
            "--store".into(),
            path.to_string_lossy().into_owned(),
            "--ram-mib".into(),
            "1".into(),
        ]);
        if args[0] == "start" {
            for (flag, name) in [("--context", "input.ctx"), ("--state", "input.state")] {
                args.extend([flag.into(), dir.0.join(name).to_string_lossy().into_owned()]);
            }
        }
        cli::run(args.into_iter(), &false.into())
    };
    let start = run("start --units 20 --max-disk-mib 0.0001")?;
    assert!(start.contains("stop=disk_limit worked=0"));
    let size = fs::read_dir(&path)?
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .sum::<u64>();
    let limit = (size + 1) as f64 / 1048576.;
    let stopped = run(&format!("resume --units 20 --max-disk-mib {limit}"))?;
    assert!(stopped.contains("stop=disk_limit worked=1"), "{stopped}");
    assert!(stopped.contains("disk_written_mib="));
    assert!(run("verify")?.contains("anomalies=0"));
    assert!(run("resume --units 10")?.contains("stop=closed"));
    assert!(run("verify")?.contains("proofs_checked=2 anomalies=0"));
    Ok(())
}

#[test]
fn full_history_log_migrates_once_without_mutating_a_read_only_audit() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&Loop, 4)?;
    g.checkpoint()?;
    let expected = g.summary(ROOT)?;
    drop(g);
    // Build the v1 commit layout, with plain segments and a full history WAL.
    for (i, name) in ["facts.seg", "proofs.seg"].into_iter().enumerate() {
        fs::write(dir.0.join(name), dir.logical(i)?)?;
    }
    let pages = fs::read(dir.0.join("summary.pages"))?;
    let mut bytes = fs::read(dir.0.join("manifest.0"))?;
    bytes.truncate(124);
    bytes[4..8].copy_from_slice(&2u32.to_le_bytes());
    bytes[16..24].copy_from_slice(&(pages.len() as u64 + 128).to_le_bytes());
    bytes[112..].fill(0);
    let fence = codec::Encoder(bytes).finish();
    let history = [pages, fence.clone()].concat();
    fs::write(dir.0.join("wal"), &history)?;
    fs::write(dir.0.join("manifest.0"), &fence)?;
    fs::write(dir.0.join("manifest.1"), [0; 128])?;
    fs::write(dir.0.join("summary.pages"), [0; 128])?;
    assert_eq!(dir.audit()?.bounds, expected.bounds);
    assert_eq!(fs::read(dir.0.join("wal"))?, history);
    let mut g = dir.open();
    assert_eq!(g.summary(ROOT)?, expected);
    assert_eq!(len(&dir, "wal"), 0);
    g.advance(&Loop, 1)?;
    g.checkpoint()?;
    drop(g);
    assert!(dir.audit()?.bounds.lower > expected.bounds.lower);
    Ok(())
}

fn physical(dir: &Temp) -> u64 {
    fs::read_dir(&dir.0)
        .unwrap()
        .map(|f| f.unwrap().metadata().unwrap().len())
        .sum()
}

#[test]
fn block_images_are_independent_of_checkpoint_boundaries_and_cache_size() -> Result<()> {
    let full = Temp::new();
    let split = Temp::new();
    for (dir, budget, parts) in [
        (&full, 4 << 20, &[2401][..]),
        (&split, CACHE, &[199, 311, 487, 505, 899][..]),
    ] {
        for &units in parts {
            let mut g = PersistentGraph::open(&dir.0, state(0), budget)?;
            assert_eq!(g.advance(&Chain(1200), units)?, units);
            g.checkpoint()?;
            let stats = g.cache_stats();
            assert!(
                stats.buffer_bytes + stats.payload_bytes + stats.index_bytes + stats.summary_bytes
                    <= budget
            );
            assert_eq!(g.store.disk_bytes(), physical(dir));
            assert!(stats.disk_written_bytes >= physical(dir));
        }
        let before = physical(dir);
        let audit = dir.audit()?;
        assert_eq!(audit.anomalies, 0);
        assert_eq!(audit.bounds, point(half()));
        assert_eq!(audit.proofs_checked, 1201);
        assert_eq!(physical(dir), before);
    }
    for name in ["facts.seg", "proofs.seg"] {
        let parts = full.image(name)?;
        assert!(
            parts.iter().all(|v| !v.is_empty()),
            "{name} lengths {:?}",
            parts.iter().map(Vec::len).collect::<Vec<_>>()
        );
        assert!(parts == split.image(name)?, "{name}");
    }
    Ok(())
}

#[test]
fn incomplete_block_or_index_rolls_back_and_discards_unfenced_suffix() -> Result<()> {
    for file in ["facts.seg", "facts.blocks"] {
        for committed in [false, true] {
            let dir = Temp::new();
            let mut g = dir.open();
            g.advance(&Loop, 5)?;
            g.checkpoint()?;
            let old = g.summary(ROOT)?;
            let first = g.store.logical(0)?;
            let record = g.store.append(store::MODEL, &vec![17; 3 * 65536 + 731])?;
            g.advance(&Loop, 2)?;
            assert_eq!(
                g.store.payload(store::MODEL, record)?.len(),
                3 * 65536 + 731
            );
            if committed {
                g.checkpoint()?;
            } else {
                g.store.flush_streams()?;
            }
            drop(g);
            let f = File::options().write(true).open(dir.0.join(file))?;
            f.set_len(f.metadata()?.len() - 1)?;
            let torn = physical(&dir);
            assert_eq!(dir.audit()?.bounds, old.bounds);
            assert_eq!(torn, physical(&dir));
            let mut g = dir.open();
            assert_eq!(g.summary(ROOT)?, old);
            assert_eq!(g.store.logical(0)?, first);
            assert_eq!(len(&dir, "facts.blocks"), 0);
            assert_eq!(len(&dir, "facts.seg"), 0);
            g.advance(&Loop, 3)?;
            g.checkpoint()?;
            drop(g);
            assert_eq!(dir.audit()?.anomalies, 0);
        }
    }
    Ok(())
}

#[test]
fn native_spread_states_compress_with_indices_and_tail_included() -> Result<()> {
    use crate::{
        context::GameType,
        engine::legal_side_actions,
        solver::search::tests::{deterministic_ko, make_state},
        state::SlotAction,
    };
    let (mut ctx, _) = deterministic_ko();
    ctx.game_type = GameType::Doubles;
    ctx.active_count = 2;
    for (s, side) in ctx.sides.iter_mut().enumerate() {
        let p = &mut side.team[0];
        p.max_hp = 600;
        p.stats.spe = 150 - 30 * s as u16;
        p.stats.atk = 150;
        p.moves[0].base_power = 120;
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
    let game = NativeGame::new(ctx)?;
    let dir = Temp::new();
    let mut g = PersistentGraph::open(&dir.0, game.region(st)?, 4 << 20)?;
    g.advance(&game, 1)?;
    g.open_cell(&game, ROOT, r, c, 2048)?;
    g.advance(&game, 48)?;
    g.checkpoint()?;
    let logical = g.store.logical(0)?.len() + g.store.logical(1)?.len();
    let disk = fs::read_dir(&dir.0)?
        .map(|f| f.unwrap())
        .filter(|f| {
            let name = f.file_name();
            let name = name.to_string_lossy();
            name.starts_with("facts.") || name.starts_with("proofs.")
        })
        .map(|f| f.metadata().unwrap().len())
        .sum::<u64>();
    assert!(logical > 8 * 65536);
    assert!(
        logical as u64 * 2 >= 5 * disk,
        "{logical} logical, {disk} physical"
    );
    assert_eq!(g.store.disk_bytes(), physical(&dir));
    drop(g);
    assert_eq!(dir.audit()?.anomalies, 0);
    Ok(())
}
