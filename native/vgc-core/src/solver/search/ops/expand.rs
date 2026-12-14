use super::{
    assign_uids, finish_publication,
    intern::{intern_outcome, LazyWatch},
};
use crate::engine::{compute_equivalent_actions, step_battle_dist};
use crate::solver::arena::{BoundedOutcome, NodeId, PROBABILITY_SUM_TOLERANCE};
use crate::solver::arena::{
    CellConcurrency, CellEquivClass, CellGroupId, NodeMatrix, PpTemplateKey, SearchNode,
};
use crate::solver::backup::BackupScratch;
use crate::solver::search::Advance;
use crate::solver::signatures::format_step_outcomes_owned;
use crate::state::TurnScratch;
use smallvec::SmallVec;
use std::sync::atomic::Ordering;

/// Runs the turn transition, using the PP template cache when available.
fn run_transition(
    solver: &Advance,
    node: &SearchNode,
    i: usize,
    j: usize,
    turn_scratch: &mut TurnScratch,
) -> Option<crate::engine::StepResult> {
    let (actions1, actions2) = (node.actions1.get()?, node.actions2.get()?);
    let (action1, action2) = (actions1.get(i)?, actions2.get(j)?);
    let use_cache = solver.analyzer.can_use_pp_template_cache;
    // Template replay distinguishes 1/2 PP. Reuse the dominance key only
    // when it agrees with the template key on every live coordinate.
    let cached_masked = use_cache
        .then(|| {
            node.pp_sig
                .get()
                .and_then(|s| s.as_ref())
                .filter(|s| s.template_compatible)
                .map(|s| &s.group_key)
        })
        .flatten();
    if use_cache {
        let hit = if let Some(masked) = cached_masked {
            solver
                .pp_cache
                .lookup_by_ref(masked, action1, action2, &node.state)
        } else {
            crate::solver::signatures::canonical_masked_state_into(
                &solver.ctx,
                &node.state,
                &mut turn_scratch.mid_turn_state,
                true,
                0,
                0,
                false,
                false,
            );
            solver.pp_cache.lookup_by_ref(
                &turn_scratch.mid_turn_state,
                action1,
                action2,
                &node.state,
            )
        };
        if let Some(cached) = hit {
            solver.stats.pp_cache_hits.fetch_add(1, Ordering::Relaxed);
            return Some(cached);
        }
    }

    let mut step = step_battle_dist(&solver.ctx, &node.state, action1, action2, turn_scratch);
    super::super::forced_switch::resolve_forced_switches(&solver.ctx, &mut step, turn_scratch);
    if use_cache {
        // Leave room for the cell itself before reserving a duplicate
        // transition. Publication rechecks the final folded distribution.
        let mut cache_cap = solver.limits.max_bytes;
        if cache_cap != 0 {
            let matrix = node.matrix.get()?.read().unwrap_or_else(|e| e.into_inner());
            let publication = matrix.publication_bytes(i, j, &[i], &[j])
                + step.outcomes.len() * size_of::<BoundedOutcome>();
            cache_cap = cache_cap.saturating_sub(publication);
            if cache_cap <= solver.memory.bytes() {
                return Some(step);
            }
        }
        let key = if let Some(masked) = cached_masked {
            PpTemplateKey {
                masked_state: masked.clone(),
                p1: action1.clone(),
                p2: action2.clone(),
            }
        } else {
            PpTemplateKey::new(&solver.ctx, &node.state, action1, action2)
        };
        solver.pp_cache.store_limited(
            key,
            &node.state,
            &step,
            step.remaining_mass == 0.,
            cache_cap,
        );
    }
    Some(step)
}

/// Expands one matrix cell with a lock-free transition.
pub fn expand_cell(
    solver: &Advance,
    node_id: NodeId,
    i: usize,
    j: usize,
    turn_scratch: &mut TurnScratch,
    backup_scratch: &mut BackupScratch,
) -> bool {
    let node = solver.arena.get(node_id);
    let Some(concurrency) = node.concurrency.get() else {
        return false;
    };
    if !concurrency.ensure_page(i, j, solver) || !concurrency.try_claim_expand(i, j) {
        return false;
    }
    let claim = ClaimGuard {
        concurrency,
        i,
        j,
        committed: false,
    };
    let (Some(actions1), Some(actions2)) = (node.actions1.get(), node.actions2.get()) else {
        return false;
    };
    let (Some(action1), Some(action2)) = (actions1.get(i), actions2.get(j)) else {
        return false;
    };
    let use_lazy = solver.options.lazy_cells && solver.root_is_large_matrix.load(Ordering::Relaxed);
    let Some(step) = run_transition(solver, node, i, j, turn_scratch) else {
        return false;
    };
    solver
        .stats
        .transition_calls
        .fetch_add(1, Ordering::Relaxed);
    solver
        .stats
        .simulator_runs
        .fetch_add(u64::from(step.branches_evaluated), Ordering::Relaxed);

    if !solver.check_memory() {
        return false;
    }
    let eq_rows =
        compute_equivalent_actions(&solver.ctx, &node.state, 0, action1, actions1, &step.obs);
    let eq_cols =
        compute_equivalent_actions(&solver.ctx, &node.state, 1, action2, actions2, &step.obs);
    let formatted = format_step_outcomes_owned(
        &solver.ctx,
        &solver.analyzer,
        &node.state,
        step.outcomes,
        true,
        true,
    );

    let mut watches: Vec<LazyWatch> = Vec::new();
    let mut linked: SmallVec<[NodeId; 8]> = SmallVec::new();
    let mut interned: Vec<BoundedOutcome> = Vec::with_capacity(formatted.len());
    let mut remaining = step.remaining_mass;
    for o in formatted {
        if o.defer_subnormal(&mut remaining) {
            continue;
        }
        let Ok(bo) = intern_outcome(
            solver,
            o,
            use_lazy,
            interned.len(),
            &mut watches,
            backup_scratch,
        ) else {
            return false;
        };
        interned.push(bo);
    }
    let total = remaining + interned.iter().map(|o| o.probability).sum::<f64>();
    if !total.is_finite() || (total - 1.0).abs() > PROBABILITY_SUM_TOLERANCE {
        // Fail closed if the engine supplied an incomplete distribution.
        remaining = 1.0;
        interned.clear();
        watches.clear();
    }
    for outcome in &interned {
        linked.extend(outcome.child);
        linked.extend(outcome.upper_child);
    }

    let rows: &[usize] = if eq_rows.is_empty() {
        &[i][..]
    } else {
        &eq_rows
    };
    let cols: &[usize] = if eq_cols.is_empty() {
        &[j][..]
    } else {
        &eq_cols
    };

    let Some(lock) = node.matrix.get() else {
        return false;
    };
    if !solver.check_memory() || solver.node_limit_reached.load(Ordering::Relaxed) {
        return false;
    }
    let backing = crate::solver::memory_budget::backing_bytes(&interned);
    let payload = crate::solver::memory_report::vec_bytes(&interned) + backing;

    if solver.limits.max_bytes != 0 {
        for &r in rows {
            for &c in cols {
                if !concurrency.ensure_page(r, c, solver) {
                    return false;
                }
            }
        }
    }
    // Reserve before taking the installation lock. While capped, re-plan
    // if a sibling changed the matrix after we sized this publication.
    let group_id = loop {
        let (stamp, extra) = if solver.limits.max_bytes == 0 {
            (0, 0)
        } else {
            let matrix = lock.read().unwrap_or_else(|e| e.into_inner());
            if matrix.group_id(i, j).is_some() {
                claim.commit();
                return true;
            }
            (
                matrix.populated_coords.len(),
                matrix.publication_bytes(i, j, rows, cols),
            )
        };
        if !solver.admit(payload + extra) {
            return false;
        }
        let mut matrix = lock.write().unwrap_or_else(|e| e.into_inner());
        if matrix.group_id(i, j).is_some() {
            solver.memory.resize(payload + extra, 0);
            claim.commit();
            return true;
        }
        if solver.limits.max_bytes != 0 && stamp != matrix.populated_coords.len() {
            solver.memory.resize(payload + extra, 0);
            continue;
        }
        let group_id = matrix.groups.len() as CellGroupId;
        let mut group = CellEquivClass::new(group_id, i as u16, j as u16);
        group.backing_bytes = backing;
        assign_uids(&mut group, &mut interned, &mut watches);
        group.outcomes = Some(interned);
        group.remaining_probability = remaining;
        let mut count = 0;
        matrix.install_group(group, rows, cols, extra, |row, col| {
            concurrency.mark_expanded(row, col);
            count += 1;
        });
        if count > 0 {
            solver
                .stats
                .equiv_cells_filled
                .fetch_add(count, Ordering::Relaxed);
        }
        solver.stats.expanded_cells.fetch_add(1, Ordering::Relaxed);
        let NodeMatrix {
            cells,
            populated_coords,
            ..
        } = &mut *matrix;
        cells.promote(populated_coords, Some(solver));
        break group_id;
    };

    claim.commit();
    finish_publication(solver, node, group_id, &linked, watches, backup_scratch);
    true
}

/// Releases the expand claim unless the caller commits.
struct ClaimGuard<'a> {
    concurrency: &'a CellConcurrency,
    i: usize,
    j: usize,
    committed: bool,
}

impl ClaimGuard<'_> {
    fn commit(mut self) {
        self.concurrency.mark_expanded(self.i, self.j);
        self.committed = true;
    }
}

impl Drop for ClaimGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.concurrency.release_expand_claim(self.i, self.j);
        }
    }
}
