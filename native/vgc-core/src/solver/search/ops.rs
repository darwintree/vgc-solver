//! Frontier action implementations: interning, initialization, cell expansion,
//! box splitting and lazy materialization.
//!
//! Mirrors _intern, _initializeNode, _acceptTransition, _splitOutcome and the
//! lazy parts of _internOutcome in src/bounded-solver.ts.
//!
//! Lock discipline: a node matrix lock never nests another matrix lock, the
//! transposition table or the dominance index. Parent links are only written
//! after the matrix lock is released.

mod inherit;
mod intern;
mod lazy;
pub use lazy::materialize_lazy;

use std::sync::atomic::Ordering;

use inherit::{apply_inherited_bounds, validated_box_bound};
use intern::{intern_outcome, LazyWatch};

use smallvec::SmallVec;

use crate::engine::{
    compute_equivalent_actions, legal_side_actions, sort_legal_actions, step_battle_dist,
};
use crate::solver::arena::{
    BoundedOutcome, CellConcurrency, CellGroupId, NodeId, NodeMatrix, PpTemplateKey, SearchNode,
    DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, PROBABILITY_SUM_TOLERANCE,
};
use crate::solver::backup::{backup_from, BackupScratch};
use crate::solver::dominance::ExactWakeEvent;
use crate::solver::search::SharedSolver;
use crate::solver::signatures::{
    format_step_outcomes_owned, protect_contraction_info, MonotoneAnalyzer, SplitTarget,
    ViolationInfo,
};
use crate::state::{PersistentState, SideAction, SlotAction, TurnScratch};

/// Interns a canonical state, returning the existing or freshly allocated node.
pub fn intern_state(
    solver: &SharedSolver,
    state: PersistentState,
    scratch: &mut BackupScratch,
) -> Option<NodeId> {
    let mut canonical = state;
    canonical.canonicalize_in_place(&solver.ctx);
    let terminal = crate::engine::terminal_utility(&canonical);
    let Some((node_id, created)) =
        solver
            .tt
            .get_or_intern(canonical, terminal, &solver.arena, solver.options.max_nodes)
    else {
        solver.limit_reached.store(true, Ordering::Release);
        solver.set_stop_reason("max_nodes");
        return None;
    };
    if !created {
        solver.stats.memo_hits.fetch_add(1, Ordering::Relaxed);
        return Some(node_id);
    }

    solver
        .stats
        .discovered_states
        .fetch_add(1, Ordering::Relaxed);
    solver.stats.solved_states.fetch_add(1, Ordering::Relaxed);

    let mut wakes: Vec<ExactWakeEvent> = Vec::new();
    solver
        .dominance
        .on_node_interned(&solver.arena.get(node_id).state, node_id, &mut wakes);
    solver.dominance.register_node(
        &solver.ctx,
        &solver.analyzer,
        &solver.arena,
        node_id,
        Some(solver.root_id),
        &mut scratch.prop_out,
    );
    solver.drain_propagation(scratch);
    let attached = solver.apply_interned_wakes(&wakes, scratch);
    if attached > 0 {
        solver
            .stats
            .memo_hits
            .fetch_add(attached, Ordering::Relaxed);
    }
    if !scratch.dirty_parents.is_empty() {
        backup_from(solver, &[], scratch, true);
    }
    Some(node_id)
}

/// A critically weakened attacker may get only one chance to act. Try
/// unconditional priority damage first, retaining the engine's order within
/// each class. Both strategies and the full payoff matrices use this order.
fn order_actions(
    solver: &SharedSolver,
    state: &PersistentState,
    side: usize,
    actions: &mut [SideAction],
) {
    use crate::context::{MoveCategory, MoveSpecialKind};
    sort_legal_actions(&solver.ctx, state, side, actions);
    let team = &solver.ctx.sides[side].team;
    let current = &state.sides[side];
    actions.sort_by_key(|action| {
        !action.iter().any(|slot_action| {
            let SlotAction::Move {
                slot,
                move_index,
                target_side,
                ..
            } = *slot_action
            else {
                return false;
            };
            let idx = current.active[slot as usize] as usize;
            let Some(pokemon) = team.get(idx) else {
                return false;
            };
            let Some(mv) = pokemon.moves.get(move_index as usize) else {
                return false;
            };
            current.pokemon[idx].hp.saturating_mul(4) <= pokemon.max_hp
                && mv.priority > 0
                && mv.category != MoveCategory::Status
                && mv.special_kind == MoveSpecialKind::Standard
                && target_side == Some((1 - side) as u8)
        })
    });
}

/// Initializes action dimensions and the flat matrix for one node.
pub fn initialize_node(solver: &SharedSolver, node_id: NodeId) {
    let node = solver.arena.get(node_id);
    let _guard = node.init_guard();
    if node.is_initialized() || node.terminal.is_some() {
        return;
    }
    let mut actions1 = legal_side_actions(&solver.ctx, &node.state, 0);
    let mut actions2 = legal_side_actions(&solver.ctx, &node.state, 1);
    order_actions(solver, &node.state, 0, &mut actions1);
    order_actions(solver, &node.state, 1, &mut actions2);
    assert!(
        !actions1.is_empty() && !actions2.is_empty(),
        "bounded solver requires at least one legal action per player"
    );

    let [flags1, flags2] =
        MonotoneAnalyzer::action_flags(&solver.ctx, &node.state, [&actions1, &actions2]);
    let protect = protect_contraction_info(&solver.ctx, &solver.analyzer, &node.state);

    let (m, n) = (actions1.len(), actions2.len());
    let mut matrix = NodeMatrix::new(m, n);
    if node_id == solver.root_id {
        if solver.options.enable_prior && m * n > 25 {
            matrix.prior = crate::solver::prior::build(solver, &node.state, &actions1, &actions2);
        }
        solver
            .root_is_large_matrix
            .store(m * n > 25, Ordering::Relaxed);
    }
    let _ = node.actions1.set(actions1);
    let _ = node.actions2.set(actions2);
    let _ = node.action_flags1.set(flags1);
    let _ = node.action_flags2.set(flags2);
    let _ = node.protect_info.set(protect);
    let _ = node.concurrency.set(CellConcurrency::new(m, n));
    let _ = node.matrix.set(std::sync::RwLock::new(matrix));
    node.take_dirty();
    node.publish_initialized_locked();
    solver.stats.expanded_states.fetch_add(1, Ordering::Relaxed);
}

/// Runs the turn transition, using the PP template cache when available.
fn run_transition(
    solver: &SharedSolver,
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
    super::forced_switch::resolve_forced_switches(&solver.ctx, &mut step, turn_scratch);
    if use_cache {
        if let Some(masked) = cached_masked {
            solver.pp_cache.store_by_ref(
                masked,
                action1,
                action2,
                &node.state,
                &step,
                step.remaining_mass == 0.0,
            );
        } else {
            let key = PpTemplateKey::new(&solver.ctx, &node.state, action1, action2);
            solver
                .pp_cache
                .store(key, &node.state, &step, step.remaining_mass == 0.0);
        }
    }
    Some(step)
}

/// Expands one matrix cell with a lock-free transition.
pub fn expand_cell(
    solver: &SharedSolver,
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
    if !concurrency.try_claim_expand(i, j) {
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
        let prob = o.prob();
        let local_idx = interned.len();
        if let Some(bo) =
            intern_outcome(solver, o, use_lazy, local_idx, &mut watches, backup_scratch)
        {
            interned.push(bo);
        } else {
            // Unallocated successors still contribute [-prob, prob] during backup.
            crate::engine::branch::add_unknown_mass(&mut remaining, prob);
        }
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

    // Install the group and its outcomes in one critical section. Another
    // worker may have folded this coordinate while we were interning its
    // children. Keep the published group's proofs and watcher IDs intact.
    let group_id = {
        let Some(lock) = node.matrix.get() else {
            return false;
        };
        let mut matrix = lock.write().unwrap_or_else(|e| e.into_inner());
        let (group_id, _) = matrix.get_or_create_group(i, j);
        if matrix.group(group_id).outcomes.is_some() {
            claim.commit();
            return true;
        }
        let group = matrix.group_mut(group_id);
        for outcome in &mut interned {
            outcome.uid = group.alloc_outcome_uid();
        }
        for watch in &mut watches {
            if let Some(outcome) = interned.get(watch.local_idx) {
                watch.outcome_uid = outcome.uid;
            }
        }
        group.outcomes = Some(interned);
        group.remaining_probability = remaining;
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
        if rows.len() > 1 || cols.len() > 1 {
            for &row in rows.iter() {
                for &col in cols.iter() {
                    if row == i && col == j {
                        continue;
                    }
                    if matrix.fold_equivalent_cell(group_id, row, col) {
                        concurrency.mark_expanded(row, col);
                        solver
                            .stats
                            .equiv_cells_filled
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        matrix.mark_group_dirty(group_id);
        solver.stats.expanded_cells.fetch_add(1, Ordering::Relaxed);
        group_id
    };

    claim.commit();
    for &child in linked.iter() {
        solver.link_child(node_id, group_id, child);
    }
    for watch in watches {
        watch.register(solver, node_id, group_id);
    }
    node.mark_dirty();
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

/// Splits one monotone box outcome in place, peeling axes blocking `target` first
/// and inheriting any validated parent box bounds (with provenance) into subsets.
pub fn split_outcome(
    solver: &SharedSolver,
    node_id: NodeId,
    group_id: CellGroupId,
    outcome_idx: usize,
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
        let Some(mut bo) =
            intern_outcome(solver, r, use_lazy, local_idx, &mut watches, backup_scratch)
        else {
            // Nothing has been published. Keep the original box and its bounds.
            return false;
        };
        if solver.limit_reached.load(Ordering::Acquire) {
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
        for outcome in &mut bounded {
            outcome.uid = group.alloc_outcome_uid();
        }
        for watch in &mut watches {
            if let Some(outcome) = bounded.get(watch.local_idx) {
                watch.outcome_uid = outcome.uid;
            }
        }
        let Some(outcomes) = group.outcomes.as_mut() else {
            return false;
        };
        outcomes.splice(splice_idx..=splice_idx, bounded);
        crate::engine::branch::add_unknown_mass(&mut group.remaining_probability, deferred);
        matrix.mark_group_dirty(group_id);
    }
    for &child in linked.iter() {
        solver.link_child(node_id, group_id, child);
    }
    for watch in watches {
        watch.register(solver, node_id, group_id);
    }
    node.mark_dirty();
    solver.stats.box_splits.fetch_add(1, Ordering::Relaxed);
    true
}

/// Marks one cell's group dirty so backup refreshes stale concurrent child bounds.
pub fn mark_cell_dirty(solver: &SharedSolver, node_id: NodeId, i: usize, j: usize) -> bool {
    let node = solver.arena.get(node_id);
    let Some(lock) = node.matrix.get() else {
        return false;
    };
    let mut matrix = lock.write().unwrap_or_else(|e| e.into_inner());
    let Some(gid) = matrix.group_id(i, j) else {
        return false;
    };
    matrix.mark_group_dirty(gid);
    node.mark_dirty();
    true
}

/// Bounds of a box corner: (value, faint_mask, used_drain), if present.
fn corner_state(
    arena: &crate::solver::arena::ChunkedArena,
    outcome: &BoundedOutcome,
    lower: bool,
) -> Option<(f64, u16, bool)> {
    let child = if lower {
        outcome.child
    } else {
        outcome.upper_child
    };
    if let Some(id) = child {
        let s = arena.get(id).bound.read();
        return Some(if lower {
            (s.lower, s.lower_faint_mask, s.lower_used_drain)
        } else {
            (s.upper, s.upper_faint_mask, s.upper_used_drain)
        });
    }
    let lazy_present = if lower {
        outcome.lazy_lower_snapshot.is_some()
    } else {
        outcome.lazy_upper_snapshot.is_some()
    };
    lazy_present.then(|| {
        if lower {
            (
                outcome.lazy_lower.unwrap_or(DEFAULT_LOWER),
                outcome.lazy_lower_faint_mask,
                outcome.lazy_lower_used_drain,
            )
        } else {
            (
                outcome.lazy_upper.unwrap_or(DEFAULT_UPPER),
                outcome.lazy_upper_faint_mask,
                outcome.lazy_upper_used_drain,
            )
        }
    })
}

fn violation_info(solver: &SharedSolver, outcome: &BoundedOutcome) -> ViolationInfo {
    let arena = &solver.arena;
    let mut info = ViolationInfo::default();
    if let Some((value, faint, drain)) = corner_state(arena, outcome, true) {
        if value > DEFAULT_LOWER + EPSILON {
            info.lo_faint = crate::solver::arena::faint_req_violation_bits(
                true,
                faint,
                outcome.lower_req_no_faint_mask,
            );
            info.lo_drain = outcome.lower_req_no_drain && drain;
        }
    }
    if let Some((value, faint, drain)) = corner_state(arena, outcome, false) {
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
