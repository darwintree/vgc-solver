//! Profile one native bounded solve using ABI-encoded inputs.
use std::{env, error::Error, fs};
use vgc_core::abi::{decode_persistent_state, decode_static_context};
use vgc_core::engine::check_admission;
use vgc_core::solver::memory_report::solve_bounded_with_memory_report;
use vgc_core::solver::search::BoundedSolveOptions;

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    if !(2..=6).contains(&args.len()) {
        return Err("usage: mem_profile <ctx.bin> <state.bin> [max_ms=3000] [threads=8] [max_nodes=1000000] [tol=0.04]".into());
    }
    let options = BoundedSolveOptions {
        max_search_ms: args.get(2).map_or(Ok(3000), |s| s.parse())?,
        threads: args.get(3).map_or(Ok(8), |s| s.parse())?,
        max_nodes: args.get(4).map_or(Ok(1_000_000), |s| s.parse())?,
        tolerance: args.get(5).map_or(Ok(0.04), |s| s.parse())?,
        ..Default::default()
    };
    if !options.tolerance.is_finite() || options.tolerance < 0.0 || options.threads == 0 {
        return Err("expected positive threads and a finite, nonnegative tolerance".into());
    }
    let ctx = decode_static_context(&fs::read(&args[0])?)?;
    let state = decode_persistent_state(&fs::read(&args[1])?)?;
    let admission = check_admission(&ctx);
    if !admission.supported {
        return Err(admission.reason.into());
    }
    let (result, report) = solve_bounded_with_memory_report(ctx, state, options);
    let (lo, hi) = (result.lower_bound, result.upper_bound);
    println!(
        "root [{lo:.8}, {hi:.8}] width={:.8} nodes={} converged={}",
        hi - lo,
        result.stats.nodes,
        result.converged
    );
    let total = report.total_accounted_bytes;
    println!(
        "{:<28} {:>14} {:>12} {:>8}",
        "Category", "Bytes", "MiB", "% total"
    );
    for (name, bytes) in report
        .categories()
        .into_iter()
        .chain([("total_accounted_bytes", total)])
    {
        let mib = bytes as f64 / 1_048_576.0;
        let pct = 100.0 * bytes as f64 / total as f64;
        println!("{name:<28} {bytes:>14} {mib:>12.4} {pct:>7.2}%");
    }
    let c = report.counts;
    println!(
        "total_nodes={} initialized_matrix_nodes={} total_matrix_coords={}",
        c.total_nodes, c.initialized_matrix_nodes, c.total_matrix_coords
    );
    println!(
        "total_equiv_groups={} total_outcomes={} total_lazy_snapshots={}",
        c.total_equiv_groups, c.total_outcomes, c.total_lazy_snapshots
    );
    println!(
        "total_boxes={} total_box_corners={} pp_domains={}",
        c.total_boxes, c.total_box_corners, c.pp_domains
    );
    println!(
        "pp_cache_entries={} pp_cache_outcomes={}",
        c.pp_cache_entries, c.pp_cache_outcomes
    );
    println!(
        "joint_groups={} joint_watchers={} exact_watchers={}",
        c.joint_groups, c.joint_watchers, c.exact_watchers
    );
    Ok(())
}
