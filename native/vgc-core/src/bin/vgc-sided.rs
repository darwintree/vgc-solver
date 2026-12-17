use std::{
    env, fs,
    time::{Duration, Instant},
};
use vgc_core::{
    abi::{decode_persistent_state, decode_static_context, encode_side_action_list},
    solver::sided::certify_with_options,
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let start = Instant::now();
    let args = env::args().collect::<Vec<_>>();
    if args.len() != 6 && !(args.len() == 7 && args[6] == "--full") {
        return Err("vgc-sided CTX STATE SIDE DEPTH MILLISECONDS [--full]".into());
    }
    let c = decode_static_context(&fs::read(&args[1])?).map_err(|_| "invalid context")?;
    let s = decode_persistent_state(&fs::read(&args[2])?).map_err(|_| "invalid state")?;
    let side = args[3].parse()?;
    let depth = args[4].parse()?;
    let ms = args[5].parse()?;
    let prep = start.elapsed().as_secs_f64() * 1000.;
    let r = certify_with_options(
        &c,
        &s,
        side,
        depth,
        Duration::from_millis(ms),
        args.len() == 6,
    )?;
    let action_bytes = [0, 1]
        .map(|side| encode_side_action_list(&vgc_core::engine::legal_side_actions(&c, &s, side)));
    let t = &r.stats;
    println!(
        r#"{{"actionBytes":{action_bytes:?},"side":{side},"rows":{:?},"scores":{:?},"stopReason":"{}","stats":{{"adaptive":{},"compact":{},"moveCalls":{},"moveKernels":{},"priorityRace":{},"relaxedReplyPp":{},"finishedDepth":{},"factored":{},"states":{},"values":{},"transitions":{},"turnCacheHits":{},"cacheHits":{},"hpProjections":{},"solves":{},"policyCalls":{},"policyMs":{},"prepareMs":{prep},"searchMs":{}}}}}"#,
        r.rows,
        r.scores,
        t.stop.unwrap_or("completed"),
        t.adaptive,
        t.compact,
        t.move_calls,
        t.move_kernels,
        t.priority_race,
        t.relaxed_reply_pp,
        t.finished_depth,
        t.factored,
        t.states,
        t.values,
        t.transitions,
        t.turn_hits,
        t.hits,
        t.projections,
        t.solves,
        t.policy_calls,
        t.policy_time.as_secs_f64() * 1000.,
        t.search_time.as_secs_f64() * 1000.
    );
    Ok(())
}
