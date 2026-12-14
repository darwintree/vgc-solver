//! Upper-bound stall-row inspection for one P1 stall row (single / double slot).

use crate::context::StaticContext;
use crate::solver::arena::{BoundedOutcome, ChunkedArena, DEFAULT_LOWER, DEFAULT_UPPER};
use crate::solver::pp_domain::Requirements;
use crate::solver::signatures::ProtectContractionInfo;

use super::markov::streak_success_prob;
use super::{outcome_state, upper_stats, CellView};

pub(crate) enum RowScan {
    Single(SingleRow),
    Double(DoubleRow),
}

impl RowScan {
    pub(crate) fn parts(&self) -> (bool, u16, u16, bool, Requirements) {
        match self {
            RowScan::Single(r) => (r.feasible, r.depth, r.faint, r.drain, r.proof),
            RowScan::Double(r) => (r.feasible, r.depth, r.faint, r.drain, r.proof),
        }
    }
}

pub(crate) struct SingleRow {
    pub(crate) feasible: bool,
    pub(crate) succ_prob: f64,
    pub(crate) succ_count: u8,
    pub(crate) succ_is_exact_self: bool,
    pub(crate) u_fail: f64,
    pub(crate) depth: u16,
    pub(crate) faint: u16,
    pub(crate) drain: bool,
    pub(crate) proof: Requirements,
}

pub(crate) fn fold_cell_upper(
    cell: &CellView<'_>,
    max_depth: &mut u16,
    faint: &mut u16,
    drain: &mut bool,
) {
    if cell.upper < DEFAULT_UPPER {
        *max_depth = (*max_depth).max(cell.upper_depth.max(1));
        *faint |= cell.upper_faint_mask;
        *drain |= cell.upper_used_drain;
    }
}

pub(crate) fn single_row(
    ctx: &StaticContext,
    arena: &ChunkedArena,
    info: &ProtectContractionInfo,
    outcomes: &[BoundedOutcome],
    sm: u8,
) -> SingleRow {
    let (p_slot, q_slot) = if sm == 1 {
        let p = streak_success_prob(info.streaks[0]);
        (p, 1.0 - p)
    } else {
        let p = streak_success_prob(info.streaks[1]);
        (p, 1.0 - p)
    };
    let mut succ_prob = 0.0;
    let mut succ_count: u8 = 0;
    let mut succ_is_exact_self = false;
    let mut fail_upper_sum = 0.0;
    let mut fail_prob = 0.0;
    let mut tail_prob = 0.0;
    let mut depth: u16 = 1;
    let mut faint = 0u16;
    let mut drain = false;
    let mut proof = Requirements::default();
    for outcome in outcomes {
        if let Some(utility) = outcome.utility {
            fail_prob += outcome.probability;
            fail_upper_sum += outcome.probability * utility;
            if utility < DEFAULT_UPPER {
                faint |= outcome.faint_mask;
            }
            continue;
        }
        let Some(snap) = outcome_state(ctx, arena, outcome, false) else {
            if outcome.box_data.is_some() {
                tail_prob += outcome.probability;
                continue;
            }
            return infeasible_single();
        };
        let Some(insp) = info.inspect_outcome(ctx, &snap) else {
            return infeasible_single();
        };
        if !insp.valid {
            return infeasible_single();
        }
        if insp.succ_count == 1 && (insp.succ_mask == 0 || insp.succ_mask == sm) {
            succ_prob += outcome.probability;
            succ_count = succ_count.saturating_add(1);
            succ_is_exact_self = outcome.box_data.is_none()
                && succ_count == 1
                && insp.base_key.as_ref() == Some(&info.base_key);
        } else if insp.succ_count == 0 {
            fail_prob += outcome.probability;
            let st = upper_stats(arena, outcome);
            fail_upper_sum += outcome.probability * st.value;
            if st.value < DEFAULT_UPPER {
                depth = depth.max(st.depth.saturating_add(1));
                faint |= outcome.faint_mask | st.faint_mask;
                drain |= st.used_drain;
                proof.child(&arena.domains, st.domain, Some(&snap));
            }
        } else {
            return infeasible_single();
        }
    }
    if succ_prob > p_slot + 1e-7
        || fail_prob > q_slot + 1e-7
        || (succ_prob + fail_prob + tail_prob - 1.0).abs() > 1e-6
        || fail_prob <= 1e-9
    {
        return infeasible_single();
    }
    let missing = (q_slot - fail_prob).max(0.0);
    let u_fail =
        ((fail_upper_sum + missing * DEFAULT_UPPER) / q_slot).clamp(DEFAULT_LOWER, DEFAULT_UPPER);
    SingleRow {
        feasible: true,
        succ_prob,
        succ_count,
        succ_is_exact_self,
        u_fail,
        depth,
        faint,
        drain,
        proof,
    }
}

fn infeasible_single() -> SingleRow {
    SingleRow {
        feasible: false,
        succ_prob: 0.0,
        succ_count: 0,
        succ_is_exact_self: false,
        u_fail: DEFAULT_LOWER,
        depth: 1,
        faint: 0,
        drain: false,
        proof: Requirements::default(),
    }
}

pub(crate) struct DoubleRow {
    pub(crate) feasible: bool,
    pub(crate) both_succ_prob: f64,
    pub(crate) both_succ_count: u8,
    pub(crate) both_succ_exact_self: bool,
    pub(crate) u_both_fail: f64,
    pub(crate) at_k_base: f64,
    pub(crate) depth: u16,
    pub(crate) faint: u16,
    pub(crate) drain: bool,
    pub(crate) proof: Requirements,
}

pub(crate) fn double_row(
    ctx: &StaticContext,
    arena: &ChunkedArena,
    info: &ProtectContractionInfo,
    outcomes: &[BoundedOutcome],
    p_both0: f64,
    p_one0: f64,
    p_none0: f64,
) -> DoubleRow {
    let mut both_succ_prob = 0.0;
    let mut both_succ_count: u8 = 0;
    let mut both_succ_exact_self = false;
    let mut one_succ_prob = 0.0;
    let mut one_succ_upper_sum = 0.0;
    let mut both_fail_prob = 0.0;
    let mut both_fail_upper_sum = 0.0;
    let mut tail_prob = 0.0;
    let mut depth: u16 = 1;
    let mut faint = 0u16;
    let mut drain = false;
    let mut proof = Requirements::default();
    for outcome in outcomes {
        if let Some(utility) = outcome.utility {
            both_fail_prob += outcome.probability;
            both_fail_upper_sum += outcome.probability * utility;
            if utility < DEFAULT_UPPER {
                faint |= outcome.faint_mask;
            }
            continue;
        }
        let Some(snap) = outcome_state(ctx, arena, outcome, false) else {
            if outcome.box_data.is_some() {
                tail_prob += outcome.probability;
                continue;
            }
            return infeasible_double();
        };
        let Some(insp) = info.inspect_outcome(ctx, &snap) else {
            return infeasible_double();
        };
        if !insp.valid {
            return infeasible_double();
        }
        if insp.succ_count == 2 {
            both_succ_prob += outcome.probability;
            both_succ_count = both_succ_count.saturating_add(1);
            both_succ_exact_self = outcome.box_data.is_none()
                && both_succ_count == 1
                && insp.base_key.as_ref() == Some(&info.base_key);
            continue;
        }
        let st = upper_stats(arena, outcome);
        if insp.succ_count == 1 {
            one_succ_prob += outcome.probability;
            one_succ_upper_sum += outcome.probability * st.value;
        } else {
            both_fail_prob += outcome.probability;
            both_fail_upper_sum += outcome.probability * st.value;
        }
        if st.value < DEFAULT_UPPER {
            depth = depth.max(st.depth.saturating_add(1));
            faint |= outcome.faint_mask | st.faint_mask;
            drain |= st.used_drain;
            proof.child(&arena.domains, st.domain, Some(&snap));
        }
    }
    if both_succ_prob > p_both0 + 1e-7
        || one_succ_prob > p_one0 + 1e-7
        || both_fail_prob > p_none0 + 1e-7
        || (both_succ_prob + one_succ_prob + both_fail_prob + tail_prob - 1.0).abs() > 1e-6
        || both_fail_prob <= 1e-9
    {
        return infeasible_double();
    }
    let missing = (p_none0 - both_fail_prob).max(0.0);
    let u_both_fail = ((both_fail_upper_sum + missing * DEFAULT_UPPER) / p_none0)
        .clamp(DEFAULT_LOWER, DEFAULT_UPPER);
    let at_k_base = both_fail_upper_sum + one_succ_upper_sum + tail_prob * DEFAULT_UPPER;
    DoubleRow {
        feasible: true,
        both_succ_prob,
        both_succ_count,
        both_succ_exact_self,
        u_both_fail,
        at_k_base,
        depth,
        faint,
        drain,
        proof,
    }
}

fn infeasible_double() -> DoubleRow {
    DoubleRow {
        feasible: false,
        both_succ_prob: 0.0,
        both_succ_count: 0,
        both_succ_exact_self: false,
        u_both_fail: DEFAULT_LOWER,
        at_k_base: 0.0,
        depth: 1,
        faint: 0,
        drain: false,
        proof: Requirements::default(),
    }
}
