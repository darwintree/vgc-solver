//! Binary ABI codec for the bounded solver options (payload 5) and result (payload 6).

use crate::abi::{
    read_side_action_body, write_side_action_body, AbiError, BinaryReader, BinaryWriter,
};
use crate::solver::frontier::SelectionPolicy;
use crate::solver::search::{BoundedSolveOptions, BoundedSolveResult, SnapshotStats};
use crate::state::SideAction;

pub const PAYLOAD_SOLVE_OPTIONS: u8 = 5;
pub const PAYLOAD_SOLVE_RESULT: u8 = 6;

const OPT_FLAG_WARM_START_ROOT: u8 = 1 << 0;
const OPT_FLAG_LAZY_CELLS: u8 = 1 << 1;
const OPT_FLAG_DISABLE_PRIOR: u8 = 1 << 2;
const RESULT_FLAG_CONVERGED: u8 = 1 << 0;
const RESULT_FLAG_EXACT: u8 = 1 << 1;

const MAX_ROOT_ACTIONS: usize = 1024;
const MAX_MATRIX_ENTRIES: usize = 1 << 20;

// shortcut: the encoder truncates oversized strings and lists at the wire limits

fn policy_to_u8(policy: SelectionPolicy) -> u8 {
    policy as u8 // declaration order: Auto=0, Security=1, Joint=2
}

fn policy_from_u8(value: u8) -> Result<SelectionPolicy, AbiError> {
    [
        SelectionPolicy::Auto,
        SelectionPolicy::Security,
        SelectionPolicy::Joint,
    ]
    .get(value as usize)
    .copied()
    .ok_or(AbiError::InvalidEnum {
        field: "solve_options.selection_policy",
        value: value as u32,
    })
}

pub fn encode_solve_options(opts: &BoundedSolveOptions) -> Vec<u8> {
    let mut w = BinaryWriter::with_capacity(8 + 24);
    w.write_header(PAYLOAD_SOLVE_OPTIONS);
    w.write_f64(opts.tolerance);
    w.write_u64(opts.max_search_ms);
    w.write_u32(opts.max_nodes.min(u32::MAX as usize) as u32);
    let mut flags = 0u8;
    if opts.warm_start_root {
        flags |= OPT_FLAG_WARM_START_ROOT;
    }
    if opts.lazy_cells {
        flags |= OPT_FLAG_LAZY_CELLS;
    }
    if !opts.enable_prior {
        flags |= OPT_FLAG_DISABLE_PRIOR;
    }
    w.write_u8(flags);
    w.write_u8(policy_to_u8(opts.selection_policy));
    w.write_u16(opts.threads.min(u16::MAX as usize) as u16);
    w.into_vec()
}

pub fn decode_solve_options(bytes: &[u8]) -> Result<BoundedSolveOptions, AbiError> {
    let mut r = BinaryReader::new(bytes);
    r.read_header(PAYLOAD_SOLVE_OPTIONS)?;
    let tolerance = r.read_f64()?;
    let max_search_ms = r.read_u64()?;
    let max_nodes = r.read_u32()? as usize;
    let flags = r.read_u8()?;
    let selection_policy = policy_from_u8(r.read_u8()?)?;
    let threads = r.read_u16()? as usize;
    r.ensure_eof()?;
    Ok(BoundedSolveOptions {
        tolerance,
        max_search_ms,
        max_nodes,
        warm_start_root: flags & OPT_FLAG_WARM_START_ROOT != 0,
        lazy_cells: flags & OPT_FLAG_LAZY_CELLS != 0,
        enable_prior: flags & OPT_FLAG_DISABLE_PRIOR == 0,
        selection_policy,
        threads,
    })
}

fn write_string(w: &mut BinaryWriter, value: Option<&str>) {
    let bytes = value.unwrap_or("").as_bytes();
    let len = bytes.len().min(u16::MAX as usize);
    w.write_u16(len as u16);
    w.write_bytes(&bytes[..len]);
}

fn read_string(r: &mut BinaryReader) -> Result<Option<String>, AbiError> {
    let len = r.read_u16()? as usize;
    if len == 0 {
        return Ok(None);
    }
    let raw = r.read_bytes(len)?;
    let text = std::str::from_utf8(raw).map_err(|_| AbiError::InvalidEnum {
        field: "solve_result.stop_reason",
        value: 0,
    })?;
    Ok(Some(text.to_string()))
}

fn write_actions(w: &mut BinaryWriter, actions: &[SideAction]) {
    let count = actions.len().min(MAX_ROOT_ACTIONS);
    w.write_u16(count as u16);
    for action in &actions[..count] {
        write_side_action_body(w, action);
    }
}

fn read_actions(r: &mut BinaryReader) -> Result<Vec<SideAction>, AbiError> {
    let count = r.read_u16()? as usize;
    if count > MAX_ROOT_ACTIONS {
        return Err(AbiError::LimitExceeded {
            field: "solve_result.root_actions",
            value: count,
            max: MAX_ROOT_ACTIONS,
        });
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(read_side_action_body(r)?);
    }
    Ok(out)
}

fn write_list_u16(w: &mut BinaryWriter, values: &[f64]) {
    let count = values.len().min(u16::MAX as usize);
    w.write_u16(count as u16);
    for value in &values[..count] {
        w.write_f64(*value);
    }
}

fn read_list_u16(r: &mut BinaryReader) -> Result<Vec<f64>, AbiError> {
    let count = r.read_u16()? as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.read_f64()?);
    }
    Ok(out)
}

fn write_list_u32(w: &mut BinaryWriter, values: &[f64]) {
    let count = values.len().min(MAX_MATRIX_ENTRIES);
    w.write_u32(count as u32);
    for value in &values[..count] {
        w.write_f64(*value);
    }
}

fn read_list_u32(r: &mut BinaryReader, field: &'static str) -> Result<Vec<f64>, AbiError> {
    let count = r.read_u32()? as usize;
    if count > MAX_MATRIX_ENTRIES {
        return Err(AbiError::LimitExceeded {
            field,
            value: count,
            max: MAX_MATRIX_ENTRIES,
        });
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.read_f64()?);
    }
    Ok(out)
}

fn write_stats(w: &mut BinaryWriter, s: &SnapshotStats) {
    w.write_u64(s.nodes as u64);
    w.write_u64(s.expanded_states);
    w.write_u64(s.solved_states);
    w.write_u64(s.discovered_states);
    w.write_u64(s.transition_calls);
    w.write_u64(s.simulator_runs);
    w.write_u64(s.memo_hits);
    w.write_u64(s.pp_cache_hits);
    w.write_u64(s.backup_updates);
    w.write_u64(s.expanded_cells);
    w.write_u64(s.matrix_solves);
    w.write_f64(s.search_ms);
    w.write_f64(s.prepare_ms);
    w.write_u64(s.terminal_envelopes);
    w.write_u64(s.monotone_updates);
    w.write_u64(s.pp_bound_updates);
    w.write_u64(s.box_splits);
    w.write_u64(s.equiv_cells_filled);
    w.write_u64(s.protect_contractions);
    w.write_u64(s.gpu_prior_calls);
    w.write_f64(s.gpu_prior_ms);
}

fn read_stats(r: &mut BinaryReader) -> Result<SnapshotStats, AbiError> {
    Ok(SnapshotStats {
        retained_bytes: 0, // Payload 6 omits session memory.
        nodes: r.read_u64()? as usize,
        expanded_states: r.read_u64()?,
        solved_states: r.read_u64()?,
        discovered_states: r.read_u64()?,
        transition_calls: r.read_u64()?,
        simulator_runs: r.read_u64()?,
        memo_hits: r.read_u64()?,
        pp_cache_hits: r.read_u64()?,
        backup_updates: r.read_u64()?,
        expanded_cells: r.read_u64()?,
        matrix_solves: r.read_u64()?,
        search_ms: r.read_f64()?,
        prepare_ms: r.read_f64()?,
        terminal_envelopes: r.read_u64()?,
        monotone_updates: r.read_u64()?,
        pp_bound_updates: r.read_u64()?,
        box_splits: r.read_u64()?,
        equiv_cells_filled: r.read_u64()?,
        protect_contractions: r.read_u64()?,
        gpu_prior_calls: r.read_u64()?,
        gpu_prior_ms: r.read_f64()?,
    })
}

pub fn encode_solve_result(res: &BoundedSolveResult) -> Vec<u8> {
    let mut w = BinaryWriter::with_capacity(256 + res.payoff_matrix.len() * 24);
    w.write_header(PAYLOAD_SOLVE_RESULT);
    w.write_f64(res.value);
    w.write_f64(res.lower_bound);
    w.write_f64(res.upper_bound);
    w.write_f64(res.value_error_bound);
    let mut flags = 0u8;
    if res.converged {
        flags |= RESULT_FLAG_CONVERGED;
    }
    if res.exact {
        flags |= RESULT_FLAG_EXACT;
    }
    w.write_u8(flags);
    write_string(&mut w, res.stop_reason.as_deref());
    write_actions(&mut w, &res.root_actions1);
    write_actions(&mut w, &res.root_actions2);
    write_list_u16(&mut w, &res.p1_strategy);
    write_list_u16(&mut w, &res.p2_strategy);
    write_list_u32(&mut w, &res.payoff_matrix);
    write_list_u32(&mut w, &res.payoff_matrix_lower);
    write_list_u32(&mut w, &res.payoff_matrix_upper);
    write_stats(&mut w, &res.stats);
    w.into_vec()
}

pub fn decode_solve_result(bytes: &[u8]) -> Result<BoundedSolveResult, AbiError> {
    let mut r = BinaryReader::new(bytes);
    r.read_header(PAYLOAD_SOLVE_RESULT)?;
    let value = r.read_f64()?;
    let lower_bound = r.read_f64()?;
    let upper_bound = r.read_f64()?;
    let value_error_bound = r.read_f64()?;
    let flags = r.read_u8()?;
    let stop_reason = read_string(&mut r)?;
    let root_actions1 = read_actions(&mut r)?;
    let root_actions2 = read_actions(&mut r)?;
    let p1_strategy = read_list_u16(&mut r)?;
    let p2_strategy = read_list_u16(&mut r)?;
    let payoff_matrix = read_list_u32(&mut r, "solve_result.payoff_matrix")?;
    let payoff_matrix_lower = read_list_u32(&mut r, "solve_result.payoff_matrix_lower")?;
    let payoff_matrix_upper = read_list_u32(&mut r, "solve_result.payoff_matrix_upper")?;
    let stats = read_stats(&mut r)?;
    r.ensure_eof()?;
    Ok(BoundedSolveResult {
        value,
        lower_bound,
        upper_bound,
        value_error_bound,
        converged: flags & RESULT_FLAG_CONVERGED != 0,
        exact: flags & RESULT_FLAG_EXACT != 0,
        stop_reason,
        root_actions1,
        root_actions2,
        p1_strategy,
        p2_strategy,
        payoff_matrix,
        payoff_matrix_lower,
        payoff_matrix_upper,
        stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::SlotAction;

    fn action(move_index: i8, mega: bool) -> SideAction {
        let mut a = SideAction::new();
        a.push(SlotAction::Move {
            slot: 0,
            move_index,
            mega,
            target_side: Some(1),
            target_slot: None,
        });
        a
    }

    fn sample_stats() -> SnapshotStats {
        SnapshotStats {
            retained_bytes: 0,
            nodes: 11,
            expanded_states: 12,
            solved_states: 13,
            discovered_states: 14,
            transition_calls: 15,
            simulator_runs: 16,
            memo_hits: 17,
            pp_cache_hits: 18,
            backup_updates: 19,
            expanded_cells: 20,
            matrix_solves: 21,
            search_ms: 22.5,
            prepare_ms: 23.5,
            terminal_envelopes: 24,
            monotone_updates: 25,
            pp_bound_updates: 26,
            box_splits: 27,
            equiv_cells_filled: 28,
            protect_contractions: 29,
            gpu_prior_calls: 30,
            gpu_prior_ms: 31.25,
        }
    }

    fn sample_result(stop_reason: Option<&str>) -> BoundedSolveResult {
        BoundedSolveResult {
            value: 0.25,
            lower_bound: 0.2,
            upper_bound: 0.3,
            value_error_bound: 0.05,
            converged: true,
            exact: false,
            stop_reason: stop_reason.map(str::to_string),
            root_actions1: vec![action(1, true), action(0, false)],
            root_actions2: vec![action(2, false)],
            p1_strategy: vec![0.5, 0.5],
            p2_strategy: vec![1.0],
            payoff_matrix: vec![0.1, 0.2],
            payoff_matrix_lower: vec![0.0, 0.1],
            payoff_matrix_upper: vec![0.2, 0.3],
            stats: sample_stats(),
        }
    }

    #[test]
    fn solve_options_round_trip_all_policies_and_flags() {
        let cases = [
            (SelectionPolicy::Auto, false, false),
            (SelectionPolicy::Security, true, false),
            (SelectionPolicy::Joint, false, true),
            (SelectionPolicy::Auto, true, true),
        ];
        for (policy, warm_start_root, lazy_cells) in cases {
            let opts = BoundedSolveOptions {
                tolerance: 1e-4,
                max_search_ms: 250,
                max_nodes: 123_456,
                warm_start_root,
                lazy_cells,
                enable_prior: !warm_start_root,
                selection_policy: policy,
                threads: 4,
            };
            let decoded = decode_solve_options(&encode_solve_options(&opts)).expect("decode");
            assert_eq!(decoded, opts);
        }
    }

    #[test]
    fn solve_result_round_trip_with_and_without_stop_reason() {
        for stop in [Some("time"), None] {
            let result = sample_result(stop);
            let decoded = decode_solve_result(&encode_solve_result(&result)).expect("decode");
            assert_eq!(decoded, result);
        }
    }

    #[test]
    fn malformed_inputs_error_without_panicking() {
        let opts = encode_solve_options(&BoundedSolveOptions::default());
        let result = encode_solve_result(&sample_result(Some("max_nodes")));
        let opts_prefixes = (0..opts.len()).map(|len| decode_solve_options(&opts[..len]));
        assert!(opts_prefixes.into_iter().all(|r| r.is_err()));
        let result_prefixes = (0..result.len()).map(|len| decode_solve_result(&result[..len]));
        assert!(result_prefixes.into_iter().all(|r| r.is_err()));
        assert!(matches!(
            decode_solve_result(&opts),
            Err(AbiError::WrongPayloadKind {
                expected: PAYLOAD_SOLVE_RESULT,
                got: PAYLOAD_SOLVE_OPTIONS
            })
        ));
        // Header is 8 bytes: tolerance 8, max_search_ms 8, max_nodes 4, flags 1.
        let mut bad_policy = opts.clone();
        bad_policy[8 + 8 + 8 + 4 + 1] = 9;
        assert!(matches!(
            decode_solve_options(&bad_policy),
            Err(AbiError::InvalidEnum { value: 9, .. })
        ));
        let mut extra = opts;
        extra.push(0);
        assert!(matches!(
            decode_solve_options(&extra),
            Err(AbiError::TrailingBytes(1))
        ));
    }
}
