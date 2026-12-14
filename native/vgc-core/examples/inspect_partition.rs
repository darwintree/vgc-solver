#![forbid(unsafe_code)]
//! Emit one JSON object per pair or state, in argument order.
use std::{env, error::Error, fmt::Write, fs};
use vgc_core::abi::{decode_persistent_state, decode_static_context};
use vgc_core::engine::check_admission;
use vgc_core::solver::search::{
    diagnostics::{
        canonicalize, inspect_pair, validate_structure, CanonicalState, Partition, Tally,
    },
    SolverSession,
};

const USAGE: &str = "usage:
  inspect_partition inspect <ctx.bin> <state.bin> <row,col> [<row,col> ...]
  inspect_partition canonicalize <ctx.bin> <state.bin> [<state.bin> ...]";

fn parse_pair(input: &str) -> Result<(usize, usize), String> {
    let error = || format!("expected zero-based row,col, got {input:?}");
    let (row, col) = input.split_once(',').ok_or_else(error)?;
    Ok((
        row.parse().map_err(|_| error())?,
        col.parse().map_err(|_| error())?,
    ))
}

fn partition_json(row: usize, col: usize, p: &Partition) -> String {
    let mut json = format!(
        concat!(
            r#"{{"row":{},"col":{},"rawOutcomes":{},"postSwitchOutcomes":{},"#,
            r#""formattedBeforeTail":{},"formattedAfterTail":{},"deferredItems":{},"#,
            r#""remainingMass":{},"distinctUpperStates":{}"#,
        ),
        row,
        col,
        p.raw_outcomes,
        p.post_switch_outcomes,
        p.formatted_before_tail,
        p.formatted_after_tail,
        p.deferred_items,
        p.remaining_mass,
        p.distinct_upper_states,
    );
    for (key, Tally { count, mass }) in [
        ("terminals", &p.terminals),
        ("concrete", &p.concrete),
        ("unconditionalUpper", &p.unconditional_upper),
        ("conditionalUpper", &p.conditional_upper),
        ("noUpperOpaque", &p.no_upper_opaque),
        ("noUpperOther", &p.no_upper_other),
        ("deferredTail", &p.deferred_tail),
    ] {
        write!(json, r#","{key}":{{"count":{count},"mass":{mass}}}"#).unwrap();
    }
    json.push('}');
    json
}

fn canonical_json(index: usize, state: CanonicalState) -> String {
    let mut json = format!(
        r#"{{"index":{index},"canonicalHash":"{:016x}","canonicalHex":""#,
        state.hash
    );
    json.reserve(state.bytes.len() * 2 + 2);
    for byte in state.bytes {
        write!(json, "{byte:02x}").unwrap();
    }
    json.push_str("\"}");
    json
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [mode, context, first, rest @ ..] = args.as_slice() else {
        return Err(USAGE.into());
    };
    let ctx = decode_static_context(&fs::read(context)?)?;
    match mode.as_str() {
        "inspect" if !rest.is_empty() => {
            let admission = check_admission(&ctx);
            if !admission.supported {
                return Err(admission.reason.into());
            }
            let state = decode_persistent_state(&fs::read(first)?)?;
            validate_structure(&ctx, &state)?;
            let mut session = SolverSession::new(ctx, state, Default::default());
            for pair in rest {
                let (row, col) = parse_pair(pair)?;
                let report =
                    inspect_pair(&session, row, col).map_err(|e| format!("{pair}: {e}"))?;
                println!("{}", partition_json(row, col, &report));
            }
            session.close_sync();
        }
        "canonicalize" => {
            for (index, path) in args[2..].iter().enumerate() {
                let state = canonicalize(&ctx, &fs::read(path)?)?;
                println!("{}", canonical_json(index, state));
            }
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
