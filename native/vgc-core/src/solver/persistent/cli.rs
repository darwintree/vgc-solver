//! Command implementation shared by the binary and its in-process smoke test.
use super::*;
use plan::{Direction, Plan, Sweep};
use schedule::Progress;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const USAGE:&str = "vgc-proof start --context CTX --state STATE --store DIR [--ram-mib N] (--units N | --budget-seconds T)
vgc-proof resume --store DIR [--ram-mib N] [--state FILE] (--units N | --budget-seconds T)
vgc-proof inspect --store DIR [--ram-mib N] [--actions] [--cells]
vgc-proof inspect --store DIR [--ram-mib N] --quick-status [--cells] [--path R,C,E,S[:r,c,e,s...]] [--events R,C,S]
vgc-proof verify --store DIR [--ram-mib N] [--context FILE --state FILE]
start/resume accept [--upper-column INDEX] [--upper-mix] [--quick-status] [--short-lines] [--target-score 0.05] [--report-every-seconds 10] [--checkpoint-every-seconds 180] [--max-disk-mib N]
--upper-column concentrates scheduled work on proving an upper bound for one P2 action.
--upper-mix prioritizes the weakest responses to the incumbent P2 strategy.
Combine both to probe one candidate column against those same responses.
--quick-status reports the stored interval without replaying the proof graph. Use verify separately.
On inspect, omit --path for the root. Each hop selects row R, column C, stored event E
(zero-based, including zero mass), and corner S (0 lower, 1 upper). Child work counters are zero.
--events lists the first 4096 stored events for that cell and corner at the selected node.
--short-lines enables compact one-sided strategy trees on newly visited small nodes.
--upper-plan R,C,M,N,J first tries column J against all M replies in M by N successors of (R,C).
--lower-plan R,C,M,N,I first tries row I against all N replies in M by N successors of (R,C).
Choose one plan with at most 128 replies per action. Append up to 16 :m,n,j (upper) or :m,n,i
(lower) hints to try additional actions at matching third-turn states. Indices are zero-based.
--refine-plan P deepens the first P events per final decision cell (1..1024) for either plan.
On resume, --path R,C,E,S[:r,c,e,s...] starts a plan at a stored decision.
At most 16 distinct descendants, with all corners on the side of the plan.
With hints this applies only to the third turn. The root prefix stays at 256 events.
--upper-sweep C,P[:r,r,...] deepens upper corners in root column C for all or listed rows.
--lower-sweep R,P[:c,c,...] deepens lower corners in root row R for all or listed columns.
A sweep uses the first P events per cell (1..4096, at most 524288 requested events total).
Choose at most one plan or sweep. A completed sweep stops without entering normal search.
--cells prints weights then opened cells (row col lower upper opened total mass units upper_units group).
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

fn inspect_path(value: &str) -> Result<Vec<(usize, usize, u64, usize)>> {
    let bad = || Error::Invalid("--path R,C,E,S[:r,c,e,s...]");
    value
        .split(':')
        .map(|step| {
            let [r, c, event, side]: [&str; 4] = step
                .split(',')
                .collect::<Vec<_>>()
                .try_into()
                .map_err(|_| bad())?;
            Ok((
                r.parse().map_err(|_| bad())?,
                c.parse().map_err(|_| bad())?,
                event.parse().map_err(|_| bad())?,
                side.parse().map_err(|_| bad())?,
            ))
        })
        .collect()
}

pub fn run(mut args: impl Iterator<Item = String>, stop: &AtomicBool) -> Result<String> {
    let command = args.next().ok_or(Error::Invalid("missing command"))?;
    if matches!(command.as_str(), "-h" | "--help") {
        return Ok(USAGE.into());
    }
    let mut opts = BTreeMap::new();
    let mut flags = BTreeSet::new();
    while let Some(k) = args.next() {
        let is_flag = match k.as_str() {
            "--actions" | "--cells" => command == "inspect",
            "--quick-status" => matches!(command.as_str(), "start" | "resume" | "inspect"),
            "--short-lines" | "--upper-mix" => matches!(command.as_str(), "start" | "resume"),
            _ => false,
        };
        if is_flag {
            if !flags.insert(k) {
                return Err(Error::Invalid("duplicate flag"));
            }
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
        "inspect" => {
            let route = opts.remove("--path");
            let events = opts.remove("--events");
            if !opts.is_empty() {
                return Err(Error::Invalid("unexpected flag"));
            }
            if flags.contains("--quick-status") {
                if flags.contains("--actions") {
                    return Err(Error::Invalid("choose either --quick-status or --actions"));
                }
                let steps = route
                    .as_deref()
                    .map(inspect_path)
                    .transpose()?
                    .unwrap_or_default();
                let cell = events
                    .as_deref()
                    .map(|text| {
                        let bad = || Error::Invalid("--events R,C,S");
                        let [r, c, side]: [&str; 3] = text
                            .split(',')
                            .collect::<Vec<_>>()
                            .try_into()
                            .map_err(|_| bad())?;
                        Ok::<_, Error>((
                            r.parse().map_err(|_| bad())?,
                            c.parse().map_err(|_| bad())?,
                            side.parse().map_err(|_| bad())?,
                        ))
                    })
                    .transpose()?;
                return Progress::inspect_quick(
                    &path,
                    bytes,
                    &steps,
                    flags.contains("--cells"),
                    cell,
                );
            }
            if events.is_some() {
                return Err(Error::Invalid("--events requires --quick-status"));
            }
            if route.is_some() {
                return Err(Error::Invalid("--path requires --quick-status"));
            }
            let progress = Progress::inspect(&path, bytes)?;
            let mut report = progress.line(&path)?;
            if flags.contains("--actions") && progress.root.n_rows != 0 {
                report.push('\n');
                report.push_str(&progress.action_lines());
            }
            if flags.contains("--cells") && progress.root.n_rows != 0 {
                report.push('\n');
                report.push_str(&Progress::cell_lines(&path, bytes)?);
            }
            Ok(report)
        }
        "verify" => {
            let ctx = opts.remove("--context");
            let state = opts.remove("--state");
            if !opts.is_empty() {
                return Err(Error::Invalid("unexpected flag"));
            }
            let a = match (ctx, state) {
                (None, None) => verify_root_proof(path, root, bytes)?,
                (Some(ctx), Some(state)) => verify::verify_native(
                    std::path::Path::new(&path),
                    bytes,
                    &fs::read(ctx)?,
                    &fs::read(state)?,
                )?,
                _ => return Err(Error::Invalid("provide both --context and --state")),
            };
            let width = a.bounds.upper.ticks() - a.bounds.lower.ticks();
            Ok(format!(
                "proofs_checked={} anomalies={} lower={} upper={} scale={} width_ticks={} width_lt_20pct={} strategy_trees={}",
                a.proofs_checked,
                a.anomalies,
                a.bounds.lower.ticks(),
                a.bounds.upper.ticks(),
                S, width, u128::from(width) * 5 < u128::from(S), a.strategy_trees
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
            let upper_column = opts
                .remove("--upper-column")
                .map(|s| s.parse().map_err(|_| Error::Invalid("upper column")))
                .transpose()?;
            let expected_state = opts.remove("--state");
            let mut plan = match (opts.remove("--upper-plan"), opts.remove("--lower-plan")) {
                (Some(value), None) => Some(Plan::parse(Direction::Upper, &value)?),
                (None, Some(value)) => Some(Plan::parse(Direction::Lower, &value)?),
                (None, None) => None,
                (Some(_), Some(_)) => {
                    return Err(Error::Invalid("choose either --upper-plan or --lower-plan"))
                }
            };
            if command == "resume" {
                if let Some(value) = opts.remove("--path") {
                    plan.as_mut()
                        .ok_or(Error::Invalid("--path requires a plan on resume"))?
                        .set_route(inspect_path(&value)?)?;
                }
            }
            if let Some(value) = opts.remove("--refine-plan") {
                let plan = plan.as_mut().ok_or(Error::Invalid(
                    "--refine-plan requires --upper-plan or --lower-plan",
                ))?;
                plan.refine(value.parse().map_err(|_| Error::Invalid("--refine-plan"))?)?;
            }
            let mut sweep = match (opts.remove("--upper-sweep"), opts.remove("--lower-sweep")) {
                (None, None) => None,
                (Some(value), None) if plan.is_none() => {
                    Some(Sweep::parse(Direction::Upper, &value)?)
                }
                (None, Some(value)) if plan.is_none() => {
                    Some(Sweep::parse(Direction::Lower, &value)?)
                }
                _ => return Err(Error::Invalid("choose at most one plan or sweep")),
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
            if let Some(state) = expected_state {
                verify::check_root(&game, &graph.region(root)?, &fs::read(state)?)?;
            }
            graph.scheduler.upper_column = upper_column;
            graph.scheduler.upper_mix = flags.contains("--upper-mix");
            graph.scheduler.short_lines = flags.contains("--short-lines");
            if let Some(t) = target {
                graph.set_target(t)?;
            }
            let report_line = |graph: &mut PersistentGraph| -> Result<String> {
                if flags.contains("--quick-status") {
                    graph.quick_status()
                } else {
                    graph.progress()?.line(&path)
                }
            };
            let save = |graph: &mut PersistentGraph,
                        plan: Option<&Plan>,
                        sweep: Option<&Sweep>|
             -> Result<()> {
                // Flush the active path on a signal too. Only replay work
                // already completed, without starting another tactical tree.
                if let Some(p) = plan {
                    if !at_limit(graph) {
                        p.publish_pending(graph)?;
                    }
                }
                if let Some(s) = sweep {
                    if !at_limit(graph) && !stop.load(Ordering::Relaxed) {
                        s.publish_pending(graph)?;
                    }
                }
                graph.checkpoint()
            };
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
                    save(&mut graph, plan.as_ref(), sweep.as_ref())?;
                    if at_limit(&graph) {
                        checkpoint_hit_limit = true;
                        break "disk_limit";
                    }
                    last_checkpoint = Instant::now();
                }
                if last_report.elapsed() >= report {
                    println!("progress {}", report_line(&mut graph)?);
                    last_report = Instant::now();
                }
                let b = graph.summary(root)?.bounds;
                if b.lower == b.upper {
                    break "closed";
                }
                if graph.store.directed {
                    if let Some(s) = &mut sweep {
                        if !s.step(&mut graph, &game)? {
                            break "sweep_complete";
                        }
                        worked += 1;
                        continue;
                    }
                    if let Some(p) = &mut plan {
                        if p.step(&mut graph, &game)? {
                            worked += 1;
                            continue;
                        }
                        plan = None;
                    }
                }
                if graph.advance(&game, 1)? == 0 {
                    break "idle";
                }
                worked += 1;
            };
            if !checkpoint_hit_limit {
                save(&mut graph, plan.as_ref(), sweep.as_ref())?;
            }
            if at_limit(&graph) && reason != "signal" {
                reason = "disk_limit";
            }
            Ok(format!(
                "stop={reason} worked={worked} {}",
                report_line(&mut graph)?
            ))
        }
        _ => Err(Error::Invalid("unknown command or flag")),
    }
}
