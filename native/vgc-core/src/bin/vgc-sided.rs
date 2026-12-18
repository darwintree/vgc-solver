use std::{
    env, fs,
    time::{Duration, Instant},
};
use vgc_core::{
    abi::{decode_persistent_state, decode_static_context, encode_side_action_list},
    engine::legal_side_actions,
    solver::sided::{
        certify_both_until, certify_with_schedule, upper_and_width, validate_root, verify_pair,
        Certificate, Schedule, Witness, WEIGHT_SCALE,
    },
};

type Error = Box<dyn std::error::Error>;

fn schedule(args: &[String]) -> Result<Schedule, Error> {
    let direct = |rollouts, seed, parallel| Schedule::Direct {
        rollouts,
        seed,
        parallel,
    };
    Ok(match args {
        [] => Schedule::Adaptive,
        [flag] if flag == "--full" => Schedule::Full,
        [flag] if flag == "--sensitivity" => Schedule::Sensitivity,
        [flag] if flag == "--direct" => direct(512, 0, false),
        [flag, n, s, rest @ ..]
            if flag == "--direct" && (rest.is_empty() || rest == ["--parallel"]) =>
        {
            direct(n.parse()?, s.parse()?, !rest.is_empty())
        }
        _ => {
            return Err(
                "expected --full, --sensitivity, or --direct [ROLLOUTS SEED [--parallel]]".into(),
            )
        }
    })
}

fn report(r: &Certificate, side: usize, action_bytes: &[Vec<u8>; 2], prep: f64) -> String {
    let t = &r.stats;
    format!(
        r#"{{"actionBytes":{action_bytes:?},"side":{side},"rows":{:?},"scores":{:?},"stopReason":"{}","stats":{{"direct":{},"horizon":{},"rollouts":{},"policySamples":{},"duels":{},"refinements":{},"sharedPrices":{},"adaptive":{},"compact":{},"moveCalls":{},"moveKernels":{},"priorityRace":{},"relaxedReplyPp":{},"finishedDepth":{},"factored":{},"states":{},"values":{},"transitions":{},"turnCacheHits":{},"cacheHits":{},"hpProjections":{},"solves":{},"policyCalls":{},"policyMs":{},"finishingCalls":{},"finishingMs":{},"sensitivityCalls":{},"sensitivityMs":{},"prepareMs":{prep},"searchMs":{}}}}}"#,
        r.rows,
        r.scores,
        t.stop.unwrap_or("completed"),
        t.direct,
        t.horizon,
        t.rollouts,
        t.policy_samples,
        t.duels,
        t.refinements,
        t.shared_prices,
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
        t.finishing_calls,
        t.finishing_time.as_secs_f64() * 1000.,
        t.sensitivity_calls,
        t.sensitivity_time.as_secs_f64() * 1000.,
        t.search_time.as_secs_f64() * 1000.
    )
}

fn witness(w: &Witness) -> String {
    format!(
        r#"{{"weightUnits":{:?},"replyScores":{:?},"guarantee":{:?}}}"#,
        w.weights, w.reply_scores, w.guarantee
    )
}

fn main() -> Result<(), Error> {
    let start = Instant::now();
    let args = env::args().collect::<Vec<_>>();
    if args.len() < 6 {
        return Err("vgc-sided CTX STATE 0|1|both DEPTH MILLISECONDS [--full|--sensitivity|--direct [ROLLOUTS SEED [--parallel]]] [--target-pp N]".into());
    }
    let (schedule, target_pp) = match &args[6..] {
        [flags @ .., key, value] if key == "--target-pp" => {
            if args[3] != "both" {
                return Err("--target-pp requires a paired direct proof".into());
            }
            (schedule(flags)?, Some(value.parse::<u8>()?))
        }
        flags => (schedule(flags)?, None),
    };
    let ctx_bytes = fs::read(&args[1])?;
    let state_bytes = fs::read(&args[2])?;
    let c = decode_static_context(&ctx_bytes).map_err(|_| "invalid context")?;
    let s = decode_persistent_state(&state_bytes).map_err(|_| "invalid state")?;
    let depth = args[4].parse()?;
    let ms = args[5].parse()?;
    validate_root(&c, &s, depth)?;
    let solve =
        |side| certify_with_schedule(&c, &s, side, depth, Duration::from_millis(ms), schedule);
    let legal = [0, 1].map(|side| legal_side_actions(&c, &s, side));
    let action_bytes = legal.each_ref().map(|a| encode_side_action_list(a));
    let prep = start.elapsed().as_secs_f64() * 1000.;
    if args[3] != "both" {
        let side = args[3].parse()?;
        let cert = solve(side)?;
        println!("{}", report(&cert, side, &action_bytes, prep));
        return Ok(());
    }
    let search_start = Instant::now();
    let mut sides = certify_both_until(
        &c,
        &s,
        depth,
        Duration::from_millis(ms),
        schedule,
        target_pp,
    )?;
    let search = search_start.elapsed().as_secs_f64() * 1000.;
    let verify = Instant::now();
    let proof = verify_pair(&mut sides, legal.each_ref().map(|a| a.len()))?;
    let lower = proof[0].guarantee;
    let (upper, width) = upper_and_width(lower, proof[1].guarantee)?;
    let verify_ms = verify.elapsed().as_secs_f64() * 1000.;
    // Include the exact input bytes so a consumer can verify the binding
    // without access to the original file names or any previous search.
    let first = report(&sides[0], 0, &action_bytes, prep);
    let second = report(&sides[1], 1, &action_bytes, prep);
    let a = witness(&proof[0]);
    let b = witness(&proof[1]);
    let threads = if matches!(schedule, Schedule::Direct { parallel: true, .. })
        && sides.iter().all(|r| r.stats.direct)
    {
        4
    } else {
        2
    };
    let target = target_pp.map_or("null".to_owned(), |pp| pp.to_string());
    let total = start.elapsed().as_secs_f64() * 1000.;
    println!(
        r#"{{"input":{{"context":{ctx_bytes:?},"state":{state_bytes:?}}},"threads":{threads},"targetPp":{target},"sides":[{first},{second}],"weightScale":{WEIGHT_SCALE},"witnesses":[{a},{b}],"root":{{"lower":{lower:?},"upper":{upper:?},"width":{width:?},"widthPp":{:?},"under10pp":{}}},"timing":{{"prepareMs":{prep},"searchMs":{search},"sidedVerifyMs":{verify_ms},"totalMs":{total}}}}}"#,
        width * 100.,
        width < 0.1
    );
    Ok(())
}
