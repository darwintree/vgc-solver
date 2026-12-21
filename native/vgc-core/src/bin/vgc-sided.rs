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
    let direct = |rollouts, seed, parallel, approximate| Schedule::Direct {
        rollouts,
        seed,
        parallel,
        approximate,
    };
    Ok(match args {
        [] => Schedule::Adaptive,
        [flag] if flag == "--full" => Schedule::Full,
        [flag] if flag == "--sensitivity" => Schedule::Sensitivity,
        [flag] if flag == "--direct" => direct(512, 0, false, false),
        [flag, n, s, rest @ ..] if flag == "--direct" => {
            let mut parallel = false;
            let mut approximate = false;
            for option in rest {
                match option.as_str() {
                    "--parallel" => parallel = true,
                    "--approx" => approximate = true,
                    _ => return Err("unknown direct option".into()),
                }
            }
            direct(n.parse()?, s.parse()?, parallel, approximate)
        }
        _ => return Err(
            "expected --full, --sensitivity, or --direct [ROLLOUTS SEED [--parallel] [--approx]]"
                .into(),
        ),
    })
}

fn report(r: &Certificate, side: usize, action_bytes: &[Vec<u8>; 2], prep: f64) -> String {
    let t = &r.stats;
    let approx_estimate = t
        .approx_estimate
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_lower = t.approx_lower.map_or("null".to_owned(), |v| v.to_string());
    let approx_upper = t.approx_upper.map_or("null".to_owned(), |v| v.to_string());
    let approx_width = t.approx_width.map_or("null".to_owned(), |v| v.to_string());
    let approx_epsilon = t
        .approx_epsilon
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_delta = t.approx_delta.map_or("null".to_owned(), |v| v.to_string());
    let approx_radius = t
        .approx_statistical_radius
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_base_lower = t
        .approx_base_lower
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_base_upper = t
        .approx_base_upper
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_residual = t
        .approx_model_residual
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_p1_response_lower = t
        .approx_p1_response_lower
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_p1_response_upper = t
        .approx_p1_response_upper
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_p2_response_lower = t
        .approx_p2_response_lower
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_p2_response_upper = t
        .approx_p2_response_upper
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_p1_restricted_response_lower = t
        .approx_p1_restricted_response_lower
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_p1_restricted_response_upper = t
        .approx_p1_restricted_response_upper
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_p2_restricted_response_lower = t
        .approx_p2_restricted_response_lower
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_p2_restricted_response_upper = t
        .approx_p2_restricted_response_upper
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_p1_response_complete = t.approx_p1_response_complete;
    let approx_p2_response_complete = t.approx_p2_response_complete;
    let approx_p1_response_unexpanded_continuations = t.approx_p1_response_unexpanded_continuations;
    let approx_p2_response_unexpanded_continuations = t.approx_p2_response_unexpanded_continuations;
    let approx_continuation_search = t.approx_continuation_search;
    let approx_continuation_phase_stride = t.approx_continuation_phase_stride;
    let approx_continuation_min_width = t.approx_continuation_min_width;
    let approx_continuation_max_width = t.approx_continuation_max_width;
    let approx_p1_exploitability_upper = t
        .approx_p1_exploitability_upper
        .map_or("null".to_owned(), |v| v.to_string());
    let approx_p2_exploitability_upper = t
        .approx_p2_exploitability_upper
        .map_or("null".to_owned(), |v| v.to_string());
    format!(
        r#"{{"actionBytes":{action_bytes:?},"side":{side},"rows":{:?},"scores":{:?},"stopReason":"{}","stats":{{"direct":{},"grid":{},"approximate":{},"approximateContract":{},"approxEstimate":{approx_estimate},"approxLower":{approx_lower},"approxUpper":{approx_upper},"approxWidth":{approx_width},"approxEpsilon":{approx_epsilon},"approxDelta":{approx_delta},"approxSamples":{},"approxAttemptedSamples":{},"approxStatisticalRadius":{approx_radius},"approxBaseLower":{approx_base_lower},"approxBaseUpper":{approx_base_upper},"approxObservedCells":{},"approxCensored":{},"approxModelResidual":{approx_residual},"approxP1ResponseLower":{approx_p1_response_lower},"approxP1ResponseUpper":{approx_p1_response_upper},"approxP2ResponseLower":{approx_p2_response_lower},"approxP2ResponseUpper":{approx_p2_response_upper},"approxP1RestrictedResponseLower":{approx_p1_restricted_response_lower},"approxP1RestrictedResponseUpper":{approx_p1_restricted_response_upper},"approxP2RestrictedResponseLower":{approx_p2_restricted_response_lower},"approxP2RestrictedResponseUpper":{approx_p2_restricted_response_upper},"approxP1ResponseComplete":{approx_p1_response_complete},"approxP2ResponseComplete":{approx_p2_response_complete},"approxP1ResponseUnexpandedContinuations":{approx_p1_response_unexpanded_continuations},"approxP2ResponseUnexpandedContinuations":{approx_p2_response_unexpanded_continuations},"approxContinuationSearch":{approx_continuation_search},"approxContinuationPhaseStride":{approx_continuation_phase_stride},"approxContinuationMinWidth":{approx_continuation_min_width},"approxContinuationMaxWidth":{approx_continuation_max_width},"approxP1ExploitabilityUpper":{approx_p1_exploitability_upper},"approxP2ExploitabilityUpper":{approx_p2_exploitability_upper},"directPool":{},"horizon":{},"rollouts":{},"policySamples":{},"duels":{},"refinements":{},"sharedPrices":{},"adaptive":{},"compact":{},"moveCalls":{},"moveKernels":{},"priorityRace":{},"relaxedReplyPp":{},"criticalResources":{},"finishedDepth":{},"factored":{},"states":{},"values":{},"transitions":{},"turnCacheHits":{},"cacheHits":{},"hpProjections":{},"solves":{},"policyCalls":{},"policyMs":{},"finishingCalls":{},"finishingMs":{},"sensitivityCalls":{},"sensitivityMs":{},"prepareMs":{prep},"searchMs":{}}}}}"#,
        r.rows,
        r.scores,
        t.stop.unwrap_or("completed"),
        t.direct,
        t.grid,
        t.approximate,
        t.approximate_contract,
        t.approx_samples,
        t.approx_attempted_samples,
        t.approx_observed_cells,
        t.approx_censored,
        t.direct_pool,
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
        t.critical_resources,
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
        return Err("vgc-sided CTX STATE 0|1|both DEPTH MILLISECONDS [--full|--sensitivity|--direct [ROLLOUTS SEED [--parallel] [--approx]]] [--target-pp N]".into());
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
    let exact_lower = proof[0].guarantee;
    let (exact_upper, exact_width) = upper_and_width(exact_lower, proof[1].guarantee)?;
    let approximate = sides.iter().all(|side| side.stats.approximate)
        && sides.iter().all(|side| {
            side.stats.approx_lower.is_some()
                && side.stats.approx_upper.is_some()
                && side.stats.approx_width.is_some()
        });
    let approx_root = if approximate {
        let lower = sides
            .iter()
            .filter_map(|side| side.stats.approx_lower)
            .fold(1., f64::min);
        let upper = sides
            .iter()
            .filter_map(|side| side.stats.approx_upper)
            .fold(0., f64::max);
        let (rounded_upper, rounded_width) = upper_and_width(lower, (1.0_f64 - upper).max(0.0))?;
        Some(format!(
            r#"{{"lower":{lower:?},"upper":{rounded_upper:?},"width":{rounded_width:?},"widthPp":{:?},"under10pp":{}}}"#,
            rounded_width * 100.,
            rounded_width < 0.1
        ))
    } else {
        None
    };
    let (lower, upper, width) = (exact_lower, exact_upper, exact_width);
    let verify_ms = verify.elapsed().as_secs_f64() * 1000.;
    // Include the exact input bytes so a consumer can verify the binding
    // without access to the original file names or any previous search.
    let first = report(&sides[0], 0, &action_bytes, prep);
    let second = report(&sides[1], 1, &action_bytes, prep);
    let a = witness(&proof[0]);
    let b = witness(&proof[1]);
    // Approximate pools count the caller as a sampling worker. A direct
    // proof has a coordinator in addition to its persistent helpers.
    let threads = sides
        .iter()
        .map(|side| {
            let t = &side.stats;
            if t.approximate {
                t.direct_pool
            } else {
                1 + t.direct_pool
            }
        })
        .sum::<usize>();
    let target = target_pp.map_or("null".to_owned(), |pp| pp.to_string());
    let total = start.elapsed().as_secs_f64() * 1000.;
    println!(
        r#"{{"input":{{"context":{ctx_bytes:?},"state":{state_bytes:?}}},"threads":{threads},"targetPp":{target},"approximate":{approximate},"approxRoot":{},"sides":[{first},{second}],"weightScale":{WEIGHT_SCALE},"witnesses":[{a},{b}],"root":{{"lower":{lower:?},"upper":{upper:?},"width":{width:?},"widthPp":{:?},"under10pp":{}}},"timing":{{"prepareMs":{prep},"searchMs":{search},"sidedVerifyMs":{verify_ms},"totalMs":{total}}}}}"#,
        approx_root.as_deref().unwrap_or("null"),
        width * 100.,
        width < 0.1
    );
    Ok(())
}
