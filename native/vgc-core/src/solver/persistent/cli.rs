//! Command implementation shared by the binary and its in-process smoke test.
use super::*;
use schedule::Progress;
use std::{
    collections::BTreeMap,
    fs,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const USAGE:&str = "vgc-proof start --context CTX --state STATE --store DIR [--ram-mib N] (--units N | --budget-seconds T)
vgc-proof resume --store DIR [--ram-mib N] (--units N | --budget-seconds T)
vgc-proof inspect --store DIR [--ram-mib N] [--actions]
vgc-proof verify --store DIR [--ram-mib N]
start/resume accept [--target-score 0.05] [--report-every-seconds 10] [--checkpoint-every-seconds 180] [--max-disk-mib N]
--actions lists up to ten P1 rows and P2 columns by pure guarantee, then coverage (zero-based indices).
Default RAM budget is 1024 MiB. The disk limit is checked between work units.
A final work unit and atomic checkpoint can exceed the limit.
disk_written_mib counts store file writes, including overwritten and compacted bytes.
Targets are fractions in (0,1]. Omit to continue the saved target or milestone ladder.
best_deficit is the sum of per-reply shortfalls in score ticks (scale = 2^63).";

fn period(v: Option<String>, seconds: u64) -> Result<Duration> {
    let Some(v) = v else {
        return Ok(Duration::from_secs(seconds));
    };
    v.parse::<f64>()
        .ok()
        .and_then(|s| Duration::try_from_secs_f64(s).ok())
        .filter(|d| !d.is_zero())
        .ok_or(Error::Invalid(
            "positive reporting/checkpoint interval required",
        ))
}

// A decimal threshold is rounded up, so meeting it is never overstated.
fn target(v: String) -> Result<Score> {
    let bad = || Error::Invalid("--target-score");
    let (whole, frac) = v.split_once('.').unwrap_or((&v, ""));
    if !matches!(whole, "0" | "1" | "")
        || frac.len() > 18
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let d = 10u128.pow(frac.len() as u32);
    let n = u128::from(whole == "1") * d + frac.parse::<u128>().unwrap_or(0);
    if n == 0 || n > d {
        return Err(bad());
    }
    Score::new((n * S as u128).div_ceil(d) as u64)
}

pub fn run(mut args: impl Iterator<Item = String>, stop: &AtomicBool) -> Result<String> {
    let command = args.next().ok_or(Error::Invalid("missing command"))?;
    if matches!(command.as_str(), "-h" | "--help") {
        return Ok(USAGE.into());
    }
    let mut opts = BTreeMap::new();
    let mut actions = false;
    while let Some(k) = args.next() {
        if k == "--actions" {
            if command != "inspect" || actions {
                return Err(Error::Invalid("--actions"));
            }
            actions = true;
            continue;
        }
        let v = args.next().ok_or(Error::Invalid("missing flag value"))?;
        if opts.insert(k, v).is_some() {
            return Err(Error::Invalid("duplicate flag"));
        }
    }
    let path = opts.remove("--store").ok_or(Error::Invalid("--store"))?;
    let mib = opts.remove("--ram-mib").unwrap_or_else(|| "1024".into());
    let bytes = mib
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_mul(1 << 20))
        .filter(|n| *n > 0 && *n <= isize::MAX as usize)
        .ok_or(Error::Invalid("--ram-mib"))?;
    let root = PersistentGraph::ROOT;
    match command.as_str() {
        "inspect" if opts.is_empty() => {
            let progress = Progress::inspect(&path, bytes)?;
            let mut report = progress.line(path)?;
            if actions && progress.root.n_rows != 0 {
                report.push('\n');
                report.push_str(&progress.action_lines());
            }
            Ok(report)
        }
        "verify" if opts.is_empty() => {
            let a = verify_root_proof(path, root, bytes)?;
            Ok(format!(
                "proofs_checked={} anomalies={} lower={} upper={} scale={}",
                a.proofs_checked,
                a.anomalies,
                a.bounds.lower.ticks(),
                a.bounds.upper.ticks(),
                S
            ))
        }
        "start" | "resume" => {
            let (units, duration) = match (opts.remove("--units"), opts.remove("--budget-seconds"))
            {
                (Some(n), None) => (
                    n.parse::<u64>().map_err(|_| Error::Invalid("--units"))?,
                    Duration::MAX,
                ),
                (None, Some(t)) => (
                    u64::MAX,
                    t.parse::<f64>()
                        .ok()
                        .and_then(|s| Duration::try_from_secs_f64(s).ok())
                        .ok_or(Error::Invalid("--budget-seconds"))?,
                ),
                _ => return Err(Error::Invalid("specify exactly one work budget")),
            };
            let target = opts.remove("--target-score").map(target).transpose()?;
            let report = period(opts.remove("--report-every-seconds"), 10)?;
            let checkpoint = period(opts.remove("--checkpoint-every-seconds"), 180)?;
            let limit = opts
                .remove("--max-disk-mib")
                .map(|v| {
                    v.parse::<f64>()
                        .ok()
                        .filter(|x| x.is_finite() && *x >= 0. && *x < (1u64 << 44) as f64)
                        .map(|x| (x * 1048576.).ceil() as u64)
                        .ok_or(Error::Invalid("--max-disk-mib"))
                })
                .transpose()?;
            let at_limit = |graph: &PersistentGraph| {
                limit.is_some_and(|bytes| graph.store.disk_bytes() >= bytes)
            };
            let input = if command == "start" {
                Some((
                    opts.remove("--context")
                        .ok_or(Error::Invalid("--context"))?,
                    opts.remove("--state").ok_or(Error::Invalid("--state"))?,
                ))
            } else {
                None
            };
            if !opts.is_empty() {
                return Err(Error::Invalid("unexpected flag"));
            }
            let (game, mut graph) = match input {
                Some((ctx, state)) => {
                    NativeGame::start(&path, &fs::read(ctx)?, &fs::read(state)?, bytes)?
                }
                None => NativeGame::resume(&path, bytes)?,
            };
            if let Some(t) = target {
                graph.set_target(t)?;
            }
            let elapsed = graph.scheduler.elapsed_ms;
            let start = Instant::now();
            let mut last_report = start;
            let mut last_checkpoint = start;
            let mut worked = 0;
            let mut checkpoint_hit_limit = false;
            let mut reason = loop {
                graph.scheduler.elapsed_ms =
                    elapsed.saturating_add(start.elapsed().as_millis() as u64);
                if stop.load(Ordering::Relaxed) {
                    break "signal";
                }
                if at_limit(&graph) {
                    break "disk_limit";
                }
                if worked == units || start.elapsed() >= duration {
                    break "budget";
                }
                if last_checkpoint.elapsed() >= checkpoint {
                    graph.checkpoint()?;
                    if at_limit(&graph) {
                        checkpoint_hit_limit = true;
                        break "disk_limit";
                    }
                    last_checkpoint = Instant::now();
                }
                if last_report.elapsed() >= report {
                    println!("progress {}", graph.progress()?.line(&path)?);
                    last_report = Instant::now();
                }
                let b = graph.summary(root)?.bounds;
                if b.lower == b.upper {
                    break "closed";
                }
                if graph.advance(&game, 1)? == 0 {
                    break "idle";
                }
                worked += 1;
            };
            if !checkpoint_hit_limit {
                graph.checkpoint()?;
            }
            if at_limit(&graph) && reason != "signal" {
                reason = "disk_limit";
            }
            Ok(format!(
                "stop={reason} worked={worked} {}",
                graph.progress()?.line(&path)?
            ))
        }
        _ => Err(Error::Invalid("unknown command or flag")),
    }
}
