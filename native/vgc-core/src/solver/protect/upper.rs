//! Upper-bound contraction: P1 (side 0) is stalling and proves `node.upper`.

use super::proof::StallProof;
use crate::context::StaticContext;
use crate::solver::arena::{
    BoundSnapshot, ChunkedArena, NodeMatrix, SearchNode, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON,
    TW_P2_BIT,
};
use crate::solver::pp_domain::PpDomainId;
use crate::solver::signatures::ProtectContractionInfo;
use crate::state::SideAction;

use super::markov::{contract_streak_upper, streak_success_prob, StreakContract};
use super::upper_rows::{double_row, fold_cell_upper, single_row, RowScan};
use super::{action_flag, cell_view};

/// Per-column accumulation over the stall rows of one opponent column.
struct StallTotals {
    has_self_stall: bool,
    self_fail: f64,
    self_at_k_base: f64,
    shift_actions: Vec<SideAction>,
    has_single0: bool,
    single0_fail: f64,
    single0_at_k: f64,
    has_single1: bool,
    single1_fail: f64,
    single1_at_k: f64,
    has_mix: bool,
    mix_fail: f64,
    mix_at_k: f64,
}

impl StallTotals {
    fn new() -> Self {
        Self {
            has_self_stall: false,
            self_fail: DEFAULT_LOWER,
            self_at_k_base: DEFAULT_LOWER,
            shift_actions: Vec::new(),
            has_single0: false,
            single0_fail: DEFAULT_LOWER,
            single0_at_k: DEFAULT_LOWER,
            has_single1: false,
            single1_fail: DEFAULT_LOWER,
            single1_at_k: DEFAULT_LOWER,
            has_mix: false,
            mix_fail: DEFAULT_LOWER,
            mix_at_k: DEFAULT_LOWER,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn contract_upper(
    ctx: &StaticContext,
    arena: &ChunkedArena,
    node: &SearchNode,
    matrix: &NodeMatrix,
    info: &ProtectContractionInfo,
    actions1: &[SideAction],
    actions2: &[SideAction],
    flags2: Option<&Vec<(bool, u16)>>,
) -> Option<BoundSnapshot> {
    let start = node.bound.read();
    let node_lower = start.lower;
    let node_upper = start.upper;
    let one_slot = info.stall_slots_count == 1;
    let full_mask = if one_slot { 1 } else { 3 };
    let s0 = info.streaks[0];
    let s1 = if one_slot { s0 } else { info.streaks[1] };
    let p0 = streak_success_prob(s0);
    let p1 = streak_success_prob(s1);
    let q0 = 1.0 - p0;
    let q1 = 1.0 - p1;
    let p_both0 = p0 * p1;
    let p_one0 = p0 * q1 + q0 * p1;
    let p_none0 = q0 * q1;
    let m = actions1.len().min(matrix.m);
    let n = actions2.len().min(matrix.n);

    let mut row_stall = vec![0u8; m];
    let mut any_full = false;
    for i in 0..m {
        let mask = info
            .stall_action_mask(ctx, &node.state, &actions1[i])
            .min(3);
        row_stall[i] = mask;
        if mask == full_mask {
            any_full = true;
        }
    }
    if !any_full {
        return None;
    }

    let mut best_upper = node_upper;
    let mut best_domain = PpDomainId::SOURCE_ONLY;
    let mut best_depth = start.upper_depth;
    let mut best_faint = start.upper_faint_mask;
    let mut best_drain = start.upper_used_drain;

    for (j, action2) in actions2.iter().enumerate().take(n) {
        if !info.is_opponent_action_eligible(ctx, &node.state, action2) {
            continue;
        }
        let (flag_drain, mut col_faint) = action_flag(flags2, j);
        let mut col_drain = flag_drain;
        let mut non_stall_max = DEFAULT_LOWER;
        let mut proof = StallProof::new(node);
        let mut max_proof_depth: u16 = 1;
        let mut feasible = true;

        // Every non-stall row must be strictly below the incumbent upper bound.
        for (i, &stall) in row_stall.iter().enumerate().take(m) {
            if stall > 0 {
                continue;
            }
            let cell = cell_view(matrix, i, j);
            if cell.upper >= best_upper - EPSILON {
                feasible = false;
                break;
            }
            non_stall_max = non_stall_max.max(cell.upper);
            proof.cell(&cell, false);
            fold_cell_upper(&cell, &mut max_proof_depth, &mut col_faint, &mut col_drain);
        }
        if !feasible {
            continue;
        }

        let mut totals = StallTotals::new();
        for i in 0..m {
            let sm = row_stall[i];
            if sm == 0 {
                continue;
            }
            let cell = cell_view(matrix, i, j);
            let Some(group) = cell.group else {
                feasible = false;
                break;
            };
            let Some(outcomes) = group.outcomes.as_ref() else {
                feasible = false;
                break;
            };
            if group.remaining_probability > EPSILON {
                feasible = false;
                break;
            }
            let scan = if sm == 3 {
                RowScan::Double(double_row(
                    ctx, arena, info, outcomes, p_both0, p_one0, p_none0,
                ))
            } else {
                RowScan::Single(single_row(ctx, arena, info, outcomes, sm))
            };
            let (row_ok, depth, faint, drain, mut exits) = scan.parts();
            if !row_ok {
                feasible = false;
                break;
            }
            exits.charge(&crate::solver::pp_domain::debit(
                ctx,
                &node.state,
                [&actions1[i], &actions2[j]],
                info.move_loss,
            ));
            proof.exits.join(&exits);
            max_proof_depth = max_proof_depth.max(depth);
            col_faint |= faint;
            col_drain |= drain;

            let cell_upper = cell.upper;
            match scan {
                RowScan::Single(r) => {
                    let p_slot = if sm == 1 { p0 } else { p1 };
                    let self_exact = one_slot
                        && (r.succ_prob - p_slot).abs() <= 1e-7
                        && r.succ_count == 1
                        && r.succ_is_exact_self;
                    if self_exact {
                        totals.has_self_stall = true;
                        totals.self_fail = totals.self_fail.max(r.u_fail);
                        totals.shift_actions.push(actions1[i].clone());
                    } else if !one_slot {
                        if sm == 1 {
                            totals.has_single0 = true;
                            totals.single0_fail = totals.single0_fail.max(r.u_fail);
                            totals.single0_at_k = totals.single0_at_k.max(cell_upper);
                        } else {
                            totals.has_single1 = true;
                            totals.single1_fail = totals.single1_fail.max(r.u_fail);
                            totals.single1_at_k = totals.single1_at_k.max(cell_upper);
                        }
                        proof.cell(&cell, false);
                        fold_cell_upper(
                            &cell,
                            &mut max_proof_depth,
                            &mut col_faint,
                            &mut col_drain,
                        );
                    } else {
                        totals.has_mix = true;
                        totals.mix_fail = totals.mix_fail.max(r.u_fail);
                        totals.mix_at_k = totals.mix_at_k.max(cell_upper);
                        proof.cell(&cell, false);
                        fold_cell_upper(
                            &cell,
                            &mut max_proof_depth,
                            &mut col_faint,
                            &mut col_drain,
                        );
                    }
                }
                RowScan::Double(r) => {
                    let self_exact = (r.both_succ_prob - p_both0).abs() <= 1e-7
                        && r.both_succ_count == 1
                        && r.both_succ_exact_self;
                    if self_exact {
                        totals.has_self_stall = true;
                        totals.self_fail = totals.self_fail.max(r.u_both_fail);
                        totals.self_at_k_base = totals.self_at_k_base.max(r.at_k_base);
                        totals.shift_actions.push(actions1[i].clone());
                    } else {
                        totals.has_mix = true;
                        totals.mix_fail = totals.mix_fail.max(r.u_both_fail);
                        totals.mix_at_k = totals.mix_at_k.max(cell_upper);
                        proof.cell(&cell, false);
                        fold_cell_upper(
                            &cell,
                            &mut max_proof_depth,
                            &mut col_faint,
                            &mut col_drain,
                        );
                    }
                }
            }
        }
        if !feasible || !totals.has_self_stall {
            continue;
        }
        if info.equal_tailwind && col_faint & TW_P2_BIT != 0 {
            continue;
        }
        if totals.has_single0 && totals.single0_at_k >= best_upper - EPSILON {
            continue;
        }
        if totals.has_single1 && totals.single1_at_k >= best_upper - EPSILON {
            continue;
        }
        if totals.has_mix && totals.mix_at_k >= best_upper - EPSILON {
            continue;
        }

        let shift_refs: Vec<&SideAction> = totals.shift_actions.iter().collect();
        let steps = proof.steps(
            info,
            ctx,
            &node.state,
            &actions2[j],
            &shift_refs,
            max_proof_depth,
        );
        if steps == 0 {
            continue;
        }
        let contract = StreakContract {
            s0,
            s1,
            one_slot,
            steps,
            non_stall: non_stall_max,
            self_fail: totals.self_fail,
            self_at_k_base: totals.self_at_k_base,
            has_single0: totals.has_single0,
            single0_fail: totals.single0_fail,
            single0_at_k: totals.single0_at_k,
            has_single1: totals.has_single1,
            single1_fail: totals.single1_fail,
            single1_at_k: totals.single1_at_k,
            has_mix: totals.has_mix,
            mix_fail: totals.mix_fail,
            mix_at_k: totals.mix_at_k,
        };
        let u_next = contract_streak_upper(&contract);
        let cand_upper = DEFAULT_UPPER.min(node_lower.max(u_next + 1e-10));
        if cand_upper < best_upper - EPSILON {
            best_upper = cand_upper;
            best_domain = proof.publish(arena);
            best_depth = max_proof_depth.saturating_add(steps as u16);
            best_faint = col_faint;
            best_drain = col_drain;
        }
    }

    if best_upper < node_upper - EPSILON {
        let result = node.bound.publish(
            &arena.domains,
            false,
            (best_upper, best_depth, best_faint, best_drain, best_domain),
        );
        return result.changed.then_some(result.snapshot);
    }
    None
}
