//! Lower-bound contraction: P2 (side 1) is stalling and proves `node.lower`.

use super::proof::StallProof;
use crate::context::StaticContext;
use crate::solver::arena::{
    BoundSnapshot, ChunkedArena, NodeMatrix, SearchNode, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON,
    TW_P1_BIT,
};
use crate::solver::pp_domain::PpDomainId;
use crate::solver::signatures::ProtectContractionInfo;
use crate::state::SideAction;

use super::lower_cols::{double_col, fold_cell_lower, single_col, ColScan};
use super::markov::{contract_streak_lower, streak_success_prob, StreakContract};
use super::{action_flag, cell_view};

/// Per-row accumulation over the stall columns of one P1 action row.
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
            self_fail: DEFAULT_UPPER,
            self_at_k_base: DEFAULT_UPPER,
            shift_actions: Vec::new(),
            has_single0: false,
            single0_fail: DEFAULT_UPPER,
            single0_at_k: DEFAULT_UPPER,
            has_single1: false,
            single1_fail: DEFAULT_UPPER,
            single1_at_k: DEFAULT_UPPER,
            has_mix: false,
            mix_fail: DEFAULT_UPPER,
            mix_at_k: DEFAULT_UPPER,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn contract_lower(
    ctx: &StaticContext,
    arena: &ChunkedArena,
    node: &SearchNode,
    matrix: &NodeMatrix,
    info: &ProtectContractionInfo,
    actions1: &[SideAction],
    actions2: &[SideAction],
    flags1: Option<&Vec<(bool, u16)>>,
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

    let mut col_stall = vec![0u8; n];
    let mut any_full = false;
    for j in 0..n {
        let mask = info
            .stall_action_mask(ctx, &node.state, &actions2[j])
            .min(3);
        col_stall[j] = mask;
        if mask == full_mask {
            any_full = true;
        }
    }
    if !any_full {
        return None;
    }

    let mut best_lower = node_lower;
    let mut best_domain = PpDomainId::SOURCE_ONLY;
    let mut best_depth = start.lower_depth;
    let mut best_faint = start.lower_faint_mask;
    let mut best_drain = start.lower_used_drain;

    for (i, action1) in actions1.iter().enumerate().take(m) {
        if !info.is_opponent_action_eligible(ctx, &node.state, action1) {
            continue;
        }
        let (flag_drain, mut row_faint) = action_flag(flags1, i);
        let mut row_drain = flag_drain;
        let mut non_stall_min = DEFAULT_UPPER;
        let mut proof = StallProof::new(node);
        let mut max_proof_depth: u16 = 1;
        let mut feasible = true;

        for (j, &stall) in col_stall.iter().enumerate().take(n) {
            if stall > 0 {
                continue;
            }
            let cell = cell_view(matrix, i, j);
            if cell.lower <= best_lower + EPSILON {
                feasible = false;
                break;
            }
            non_stall_min = non_stall_min.min(cell.lower);
            proof.cell(&cell, true);
            fold_cell_lower(&cell, &mut max_proof_depth, &mut row_faint, &mut row_drain);
        }
        if !feasible {
            continue;
        }

        let mut totals = StallTotals::new();
        for j in 0..n {
            let sm = col_stall[j];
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
                ColScan::Double(double_col(
                    ctx, arena, info, outcomes, p_both0, p_one0, p_none0,
                ))
            } else {
                ColScan::Single(single_col(ctx, arena, info, outcomes, sm))
            };
            let (col_ok, depth, faint, drain, mut exits) = scan.parts();
            if !col_ok {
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
            row_faint |= faint;
            row_drain |= drain;

            let cell_lower = cell.lower;
            match scan {
                ColScan::Single(r) => {
                    let p_slot = if sm == 1 { p0 } else { p1 };
                    let self_exact = one_slot
                        && (r.succ_prob - p_slot).abs() <= 1e-7
                        && r.succ_count == 1
                        && r.succ_is_exact_self;
                    if self_exact {
                        totals.has_self_stall = true;
                        totals.self_fail = totals.self_fail.min(r.l_fail);
                        totals.shift_actions.push(actions2[j].clone());
                    } else if !one_slot {
                        if sm == 1 {
                            totals.has_single0 = true;
                            totals.single0_fail = totals.single0_fail.min(r.l_fail);
                            totals.single0_at_k = totals.single0_at_k.min(cell_lower);
                        } else {
                            totals.has_single1 = true;
                            totals.single1_fail = totals.single1_fail.min(r.l_fail);
                            totals.single1_at_k = totals.single1_at_k.min(cell_lower);
                        }
                        proof.cell(&cell, true);
                        fold_cell_lower(
                            &cell,
                            &mut max_proof_depth,
                            &mut row_faint,
                            &mut row_drain,
                        );
                    } else {
                        totals.has_mix = true;
                        totals.mix_fail = totals.mix_fail.min(r.l_fail);
                        totals.mix_at_k = totals.mix_at_k.min(cell_lower);
                        proof.cell(&cell, true);
                        fold_cell_lower(
                            &cell,
                            &mut max_proof_depth,
                            &mut row_faint,
                            &mut row_drain,
                        );
                    }
                }
                ColScan::Double(r) => {
                    let self_exact = (r.both_succ_prob - p_both0).abs() <= 1e-7
                        && r.both_succ_count == 1
                        && r.both_succ_exact_self;
                    if self_exact {
                        totals.has_self_stall = true;
                        totals.self_fail = totals.self_fail.min(r.l_both_fail);
                        totals.self_at_k_base = totals.self_at_k_base.min(r.at_k_base);
                        totals.shift_actions.push(actions2[j].clone());
                    } else {
                        totals.has_mix = true;
                        totals.mix_fail = totals.mix_fail.min(r.l_both_fail);
                        totals.mix_at_k = totals.mix_at_k.min(cell_lower);
                        proof.cell(&cell, true);
                        fold_cell_lower(
                            &cell,
                            &mut max_proof_depth,
                            &mut row_faint,
                            &mut row_drain,
                        );
                    }
                }
            }
        }
        if !feasible || !totals.has_self_stall {
            continue;
        }
        if info.equal_tailwind && row_faint & TW_P1_BIT != 0 {
            continue;
        }
        if totals.has_single0 && totals.single0_at_k <= best_lower + EPSILON {
            continue;
        }
        if totals.has_single1 && totals.single1_at_k <= best_lower + EPSILON {
            continue;
        }
        if totals.has_mix && totals.mix_at_k <= best_lower + EPSILON {
            continue;
        }

        let shift_refs: Vec<&SideAction> = totals.shift_actions.iter().collect();
        let steps = proof.steps(
            info,
            ctx,
            &node.state,
            &actions1[i],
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
            non_stall: non_stall_min,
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
        let l_next = contract_streak_lower(&contract);
        let cand_lower = DEFAULT_LOWER.max(node_upper.min(l_next - 1e-10));
        if cand_lower > best_lower + EPSILON {
            best_lower = cand_lower;
            best_domain = proof.publish(arena);
            best_depth = max_proof_depth.saturating_add(steps as u16);
            best_faint = row_faint;
            best_drain = row_drain;
        }
    }

    if best_lower > node_lower + EPSILON {
        let result = node.bound.publish(
            &arena.domains,
            true,
            (best_lower, best_depth, best_faint, best_drain, best_domain),
        );
        return result.changed.then_some(result.snapshot);
    }
    None
}
