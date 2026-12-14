use super::inherit::{apply_inherited_bounds, corner_state_full, validated_box_bound};
use super::{
    assign_uids, finish_publication,
    intern::{intern_outcome, LazyWatch},
};
use crate::solver::arena::{BoundedOutcome, NodeId, PROBABILITY_SUM_TOLERANCE};
use crate::solver::arena::{CellGroupId, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON};
use crate::solver::backup::BackupScratch;
use crate::solver::search::Advance;
use crate::solver::signatures::{SplitTarget, ViolationInfo};
use smallvec::SmallVec;
use std::sync::atomic::Ordering;

/// Splits one monotone box outcome in place, peeling axes blocking `target` first
/// and inheriting any validated parent box bounds (with provenance) into subsets.
pub fn split_outcome(
    solver: &Advance,
    node_id: NodeId,
    group_id: CellGroupId,
    outcome_idx: usize,
    expected_uid: u32,
    target: SplitTarget,
    backup_scratch: &mut BackupScratch,
) -> bool {
    let node = solver.arena.get(node_id);
    if node.terminal.is_some() || !node.is_initialized() {
        return false;
    }
    let Some(lock) = node.matrix.get() else {
        return false;
    };
    let use_lazy = solver.options.lazy_cells && solver.root_is_large_matrix.load(Ordering::Relaxed);
    let (data, violated, target_uid, inherit_lo, inherit_hi) = {
        let matrix = lock.read().unwrap_or_else(|e| e.into_inner());
        let Some(outcome) = matrix.outcome(group_id, outcome_idx) else {
            return false;
        };
        if outcome.uid != expected_uid {
            return false;
        }
        let Some(data) = outcome.box_data.as_ref() else {
            return false;
        };
        let (ilo, ihi) = if data.tail.is_none() {
            (
                validated_box_bound(&solver.arena, outcome, true),
                validated_box_bound(&solver.arena, outcome, false),
            )
        } else {
            (None, None)
        };
        (
            data.clone(),
            violation_info(solver, outcome),
            outcome.uid,
            ilo,
            ihi,
        )
    };

    let replacements = data.split_with_violation(&solver.ctx, violated, target);
    if replacements.is_empty() {
        return false;
    }
    let mut watches: Vec<LazyWatch> = Vec::new();
    let mut linked: SmallVec<[NodeId; 8]> = SmallVec::new();
    let mut bounded: Vec<BoundedOutcome> = Vec::with_capacity(replacements.len());
    let mut deferred = 0.0;
    for r in replacements {
        if r.defer_subnormal(&mut deferred) {
            continue;
        }
        let local_idx = bounded.len();
        let Ok(mut bo) =
            intern_outcome(solver, r, use_lazy, local_idx, &mut watches, backup_scratch)
        else {
            // Nothing has been published. Keep the original box and its bounds.
            return false;
        };
        if solver.node_limit_reached.load(Ordering::Acquire) || !solver.check_memory() {
            return false;
        }
        apply_inherited_bounds(&mut bo, inherit_lo, inherit_hi);
        bounded.push(bo);
    }
    let mass = deferred + bounded.iter().map(|o| o.probability).sum::<f64>();
    if !mass.is_finite() || (mass - data.prob).abs() > PROBABILITY_SUM_TOLERANCE {
        return false;
    }
    for outcome in &bounded {
        linked.extend(outcome.child);
        linked.extend(outcome.upper_child);
    }

    {
        let mut matrix = lock.write().unwrap_or_else(|e| e.into_inner());
        let Some(group) = matrix.groups.get_mut(group_id as usize) else {
            return false;
        };
        let splice_idx = {
            let Some(outcomes) = group.outcomes.as_ref() else {
                return false;
            };
            let idx = if target_uid != 0 {
                let Some(pos) = outcomes.iter().position(|o| o.uid == target_uid) else {
                    return false;
                };
                pos
            } else if outcome_idx < outcomes.len() {
                outcome_idx
            } else {
                return false;
            };
            if !outcomes[idx]
                .box_data
                .as_ref()
                .is_some_and(|b| std::sync::Arc::ptr_eq(b, &data))
            {
                return false;
            }
            // Check the whole group under the publication lock so small errors
            // from successive or concurrent splits cannot accumulate.
            let total = group.remaining_probability
                + deferred
                + outcomes[..idx]
                    .iter()
                    .chain(&bounded)
                    .chain(&outcomes[idx + 1..])
                    .map(|o| o.probability)
                    .sum::<f64>();
            if !total.is_finite() || (total - 1.0).abs() > PROBABILITY_SUM_TOLERANCE {
                return false;
            }
            idx
        };
        // A failed admission cannot consume UIDs, move the cursor or change
        // the original Vec. Reserve the exact additional capacity on success.
        let old = group.outcomes.as_ref().unwrap();
        if bounded.len() > (u32::MAX - group.next_outcome_uid) as usize {
            return false;
        }
        let new_len = old.len() - 1 + bounded.len();
        let growth = new_len.saturating_sub(old.capacity()) * size_of::<BoundedOutcome>();
        let backing = crate::solver::memory_budget::backing_bytes(
            old[..splice_idx]
                .iter()
                .chain(&bounded)
                .chain(&old[splice_idx + 1..]),
        );
        let before = group.backing_bytes;
        let after = growth + backing;
        if after > before && !solver.admit(after - before) {
            return false;
        }
        if after < before {
            solver.memory.resize(before, after);
        }
        group.backing_bytes = backing;
        assign_uids(group, &mut bounded, &mut watches);
        let Some(outcomes) = group.outcomes.as_mut() else {
            return false;
        };
        let before = outcomes.capacity();
        outcomes.reserve_exact(new_len.saturating_sub(outcomes.len()));
        solver.memory.resize(
            growth,
            (outcomes.capacity() - before) * size_of::<BoundedOutcome>(),
        );
        outcomes.splice(splice_idx..=splice_idx, bounded);
        crate::engine::branch::add_unknown_mass(&mut group.remaining_probability, deferred);
        matrix.mark_group_dirty(group_id);
    }
    finish_publication(solver, node, group_id, &linked, watches, backup_scratch);
    solver.stats.box_splits.fetch_add(1, Ordering::Relaxed);
    true
}

fn violation_info(solver: &Advance, outcome: &BoundedOutcome) -> ViolationInfo {
    let arena = &solver.arena;
    let mut info = ViolationInfo::default();
    if let Some((value, _, faint, drain, _)) = corner_state_full(arena, outcome, true) {
        if value > DEFAULT_LOWER + EPSILON {
            info.lo_faint = crate::solver::arena::faint_req_violation_bits(
                true,
                faint,
                outcome.lower_req_no_faint_mask,
            );
            info.lo_drain = outcome.lower_req_no_drain && drain;
        }
    }
    if let Some((value, _, faint, drain, _)) = corner_state_full(arena, outcome, false) {
        if value < DEFAULT_UPPER - EPSILON {
            info.hi_faint = crate::solver::arena::faint_req_violation_bits(
                false,
                faint,
                outcome.upper_req_no_faint_mask,
            );
            info.hi_drain = outcome.upper_req_no_drain && drain;
        }
    }
    info
}
