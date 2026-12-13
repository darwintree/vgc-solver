//! Frontier action implementations: interning, initialization, cell expansion,
//! box splitting and lazy materialization.
//!
//! Mirrors _intern, _initializeNode, _acceptTransition, _splitOutcome and the
//! lazy parts of _internOutcome in src/bounded-solver.ts.
//!
//! Lock discipline: a node matrix lock never nests another matrix lock, the
//! transposition table or the dominance index. Parent links are only written
//! after the matrix lock is released.

use std::sync::atomic::Ordering;

use smallvec::SmallVec;

use crate::engine::{
    compute_equivalent_actions, legal_side_actions, sort_legal_actions, step_battle_dist,
};
use crate::solver::arena::{
    BoundedOutcome, CellConcurrency, CellGroupId, NodeId, NodeMatrix, PpTemplateKey, SearchNode,
    DEFAULT_LOWER, DEFAULT_UPPER, EPSILON,
};
use crate::solver::backup::{backup_from, BackupScratch};
use crate::solver::dominance::ExactWakeEvent;
use crate::solver::search::SharedSolver;
use crate::solver::signatures::{
    format_step_outcomes, protect_contraction_info, JointMonoPpSignature, MonotoneAnalyzer,
    MonotoneBoxData, SolverTransitionOutcome, ViolatedSide,
};
use crate::state::{PersistentState, TurnScratch};

/// A lazy outcome that must be subscribed to dominance wakeups.
struct LazyWatch {
    local_idx: usize,
    outcome_uid: u32,
    state: PersistentState,
    joint_sig: Option<JointMonoPpSignature>,
    kind: u8,
    req_faint: u16,
    req_drain: bool,
    lower: f64,
    upper: f64,
}

impl LazyWatch {
    /// Registers the watcher. Must run after the parent matrix lock is dropped.
    fn register(&self, solver: &SharedSolver, parent: NodeId, group_id: CellGroupId) {
        solver.dominance.register_lazy_watchers(
            self.state.clone(),
            self.joint_sig.as_ref(),
            parent,
            group_id,
            self.outcome_uid,
            self.kind,
            self.req_faint,
            self.req_drain,
            self.lower,
            self.upper,
        );
    }
}

/// Interns a canonical state, returning the existing or freshly allocated node.
pub fn intern_state(
    solver: &SharedSolver,
    state: PersistentState,
    scratch: &mut BackupScratch,
) -> Option<NodeId> {
    let mut canonical = state;
    canonical.canonicalize_in_place(&solver.ctx);
    let terminal = crate::engine::terminal_utility(&canonical);
    let Some((node_id, created)) = solver.tt.get_or_intern(
        canonical.clone(),
        terminal,
        &solver.arena,
        solver.options.max_nodes,
    ) else {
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
        .on_node_interned(&canonical, node_id, &mut wakes);
    solver.dominance.register_node(
        &solver.ctx,
        &solver.analyzer,
        &solver.arena,
        node_id,
        Some(solver.root_id),
        &mut scratch.prop_out,
    );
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

/// Initializes action dimensions and the flat matrix for one node.
pub fn initialize_node(solver: &SharedSolver, node_id: NodeId) {
    let node = solver.arena.get(node_id);
    let _guard = node.init_guard();
    if node.is_initialized() || node.terminal.is_some() {
        return;
    }
    let mut actions1 = legal_side_actions(&solver.ctx, &node.state, 0);
    let mut actions2 = legal_side_actions(&solver.ctx, &node.state, 1);
    sort_legal_actions(&solver.ctx, &node.state, 0, &mut actions1);
    sort_legal_actions(&solver.ctx, &node.state, 1, &mut actions2);
    assert!(
        !actions1.is_empty() && !actions2.is_empty(),
        "bounded solver requires at least one legal action per player"
    );

    let flags1: Vec<(bool, bool)> = actions1
        .iter()
        .map(|action| MonotoneAnalyzer::action_flags(&solver.ctx, &node.state, 0, action))
        .collect();
    let flags2: Vec<(bool, bool)> = actions2
        .iter()
        .map(|action| MonotoneAnalyzer::action_flags(&solver.ctx, &node.state, 1, action))
        .collect();
    let protect = protect_contraction_info(&solver.ctx, &solver.analyzer, &node.state);

    let (m, n) = (actions1.len(), actions2.len());
    let _ = node.actions1.set(actions1);
    let _ = node.actions2.set(actions2);
    let _ = node.action_flags1.set(flags1);
    let _ = node.action_flags2.set(flags2);
    let _ = node.protect_info.set(protect);
    let _ = node.concurrency.set(CellConcurrency::new(m, n));
    let _ = node
        .matrix
        .set(std::sync::Mutex::new(NodeMatrix::new(m, n)));
    node.take_dirty();
    node.publish_initialized_locked();
    solver.stats.expanded_states.fetch_add(1, Ordering::Relaxed);
}

/// Interns or lazily records one concrete child.
#[allow(clippy::too_many_arguments)]
fn concrete_outcome(
    solver: &SharedSolver,
    prob: f64,
    mut state: PersistentState,
    faint_mask: u16,
    use_lazy: bool,
    local_idx: usize,
    watches: &mut Vec<LazyWatch>,
    scratch: &mut BackupScratch,
) -> Option<BoundedOutcome> {
    state.canonicalize_in_place(&solver.ctx);
    if let Some(existing) = solver.tt.get(&state) {
        solver.stats.memo_hits.fetch_add(1, Ordering::Relaxed);
        return Some(BoundedOutcome::concrete_interned(
            prob, existing, faint_mask,
        ));
    }
    if !use_lazy || crate::engine::terminal_utility(&state).is_some() {
        return intern_state(solver, state, scratch)
            .map(|id| BoundedOutcome::concrete_interned(prob, id, faint_mask));
    }
    let query = solver.query_lazy(&state, (0, false, 0, false));
    let mut outcome = BoundedOutcome::concrete_lazy(prob, state.clone(), faint_mask);
    outcome.write_lazy_both(&query);
    if query.upper - query.lower > 1e-9 {
        watches.push(LazyWatch {
            local_idx,
            outcome_uid: 0,
            state,
            joint_sig: query.joint_sig,
            kind: 0,
            req_faint: 0,
            req_drain: false,
            lower: query.lower,
            upper: query.upper,
        });
    }
    Some(outcome)
}

/// Resolves one box corner into the outcome's child slot or a lazy watcher.
#[allow(clippy::too_many_arguments)]
fn resolve_corner(
    solver: &SharedSolver,
    outcome: &mut BoundedOutcome,
    is_lower: bool,
    state: Option<PersistentState>,
    req_faint: u16,
    req_drain: bool,
    local_idx: usize,
    watches: &mut Vec<LazyWatch>,
    scratch: &mut BackupScratch,
) {
    let Some(mut state) = state else {
        return;
    };
    state.canonicalize_in_place(&solver.ctx);
    let req = if is_lower {
        (req_faint, req_drain, 0, false)
    } else {
        (0, false, req_faint, req_drain)
    };
    let query = solver.query_lazy(&state, req);
    if let Some(id) = query.node {
        solver.stats.memo_hits.fetch_add(1, Ordering::Relaxed);
        if is_lower {
            outcome.child = Some(id);
        } else {
            outcome.upper_child = Some(id);
        }
        return;
    }
    if crate::engine::terminal_utility(&state).is_some() {
        if let Some(id) = intern_state(solver, state, scratch) {
            if is_lower {
                outcome.child = Some(id);
            } else {
                outcome.upper_child = Some(id);
            }
        }
        return;
    }
    if is_lower {
        outcome.write_lazy_lower(&query);
        outcome.lazy_lower_snapshot = Some(Box::new(state.clone()));
    } else {
        outcome.write_lazy_upper(&query);
        outcome.lazy_upper_snapshot = Some(Box::new(state.clone()));
    }
    let relevant = if is_lower {
        query.lower < DEFAULT_UPPER - 1e-9
    } else {
        query.upper > DEFAULT_LOWER + 1e-9
    };
    if relevant {
        watches.push(LazyWatch {
            local_idx,
            outcome_uid: 0,
            state,
            joint_sig: query.joint_sig,
            kind: if is_lower { 1 } else { 2 },
            req_faint,
            req_drain,
            lower: query.lower,
            upper: query.upper,
        });
    }
}

/// Turns a monotone box into a bounded outcome with interned or lazy corners.
fn box_outcome(
    solver: &SharedSolver,
    data: Box<MonotoneBoxData>,
    use_lazy: bool,
    local_idx: usize,
    watches: &mut Vec<LazyWatch>,
    scratch: &mut BackupScratch,
) -> BoundedOutcome {
    let (prob, faint_mask) = (data.prob, data.faint_mask);
    let lo_req = (data.lower_req_no_faint_mask, data.lower_req_no_drain);
    let hi_req = (data.upper_req_no_faint_mask, data.upper_req_no_drain);
    let has_cond = lo_req != (0, false) || hi_req != (0, false);
    let lower_state = data.lower_state.clone();
    let upper_state = data.upper_state.clone();
    let mut outcome = BoundedOutcome::monotone_box(data);

    if use_lazy {
        for (lower, state, req) in [(true, lower_state, lo_req), (false, upper_state, hi_req)] {
            resolve_corner(
                solver,
                &mut outcome,
                lower,
                state,
                req.0,
                req.1,
                local_idx,
                watches,
                scratch,
            );
        }
    } else {
        outcome.child = lower_state.and_then(|state| intern_state(solver, state, scratch));
        outcome.upper_child = upper_state.and_then(|state| intern_state(solver, state, scratch));
    }
    match outcome.child {
        Some(child) if !has_cond && outcome.child == outcome.upper_child => {
            BoundedOutcome::concrete_interned(prob, child, faint_mask)
        }
        _ => outcome,
    }
}

fn intern_outcome(
    solver: &SharedSolver,
    outcome: SolverTransitionOutcome,
    use_lazy: bool,
    local_idx: usize,
    watches: &mut Vec<LazyWatch>,
    scratch: &mut BackupScratch,
) -> Option<BoundedOutcome> {
    Some(match outcome {
        SolverTransitionOutcome::Terminal {
            prob,
            utility,
            faint_mask,
        } => BoundedOutcome::terminal(prob, utility, faint_mask),
        SolverTransitionOutcome::Concrete {
            prob,
            state,
            faint_mask,
        } => concrete_outcome(
            solver, prob, state, faint_mask, use_lazy, local_idx, watches, scratch,
        )?,
        SolverTransitionOutcome::MonotoneBox(data) => {
            box_outcome(solver, data, use_lazy, local_idx, watches, scratch)
        }
    })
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
    let key = solver
        .analyzer
        .can_use_pp_template_cache
        .then(|| PpTemplateKey::new(&solver.ctx, &node.state, action1, action2));
    let step = match key.as_ref() {
        Some(key) => match solver.pp_cache.lookup_and_instantiate(key, &node.state) {
            Some(cached) => {
                solver.stats.pp_cache_hits.fetch_add(1, Ordering::Relaxed);
                cached
            }
            None => step_battle_dist(&solver.ctx, &node.state, action1, action2, turn_scratch),
        },
        None => step_battle_dist(&solver.ctx, &node.state, action1, action2, turn_scratch),
    };
    if let Some(key) = key {
        solver.pp_cache.store(key, &node.state, &step, true);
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
    let use_lazy = solver.options.lazy_cells && actions1.len() * actions2.len() > 25;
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
    let formatted = format_step_outcomes(
        &solver.ctx,
        &solver.analyzer,
        &node.state,
        &step.outcomes,
        true,
    );

    let group_id = {
        let Some(lock) = node.matrix.get() else {
            return false;
        };
        let mut matrix = lock.lock().unwrap_or_else(|e| e.into_inner());
        matrix.get_or_create_group(i, j).0
    };

    let mut watches: Vec<LazyWatch> = Vec::new();
    let mut linked: SmallVec<[NodeId; 8]> = SmallVec::new();
    let mut interned: Vec<BoundedOutcome> = Vec::with_capacity(formatted.len());
    for o in formatted {
        let local_idx = interned.len();
        if let Some(bo) =
            intern_outcome(solver, o, use_lazy, local_idx, &mut watches, backup_scratch)
        {
            interned.push(bo);
        }
    }
    for outcome in &interned {
        linked.extend(outcome.child);
        linked.extend(outcome.upper_child);
    }

    {
        let Some(lock) = node.matrix.get() else {
            return false;
        };
        let mut matrix = lock.lock().unwrap_or_else(|e| e.into_inner());
        let already_populated = matrix.group(group_id).outcomes.is_some();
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
        group.remaining_probability = step.remaining_mass;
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
        if !already_populated {
            solver.stats.expanded_cells.fetch_add(1, Ordering::Relaxed);
        }
    }

    claim.commit();
    for &child in linked.iter() {
        solver.link_child(node_id, group_id, child);
    }
    for watch in &watches {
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

/// Splits one monotone box outcome in place.
pub fn split_outcome(
    solver: &SharedSolver,
    node_id: NodeId,
    group_id: CellGroupId,
    outcome_idx: usize,
    backup_scratch: &mut BackupScratch,
) -> bool {
    let node = solver.arena.get(node_id);
    if node.terminal.is_some() || !node.is_initialized() {
        return false;
    }
    let Some(lock) = node.matrix.get() else {
        return false;
    };
    let (data, violated, target_uid, use_lazy) = {
        let matrix = lock.lock().unwrap_or_else(|e| e.into_inner());
        let use_lazy = solver.options.lazy_cells && matrix.m * matrix.n > 25;
        let Some(outcome) = matrix.outcome(group_id, outcome_idx) else {
            return false;
        };
        let Some(data) = outcome.box_data.as_ref() else {
            return false;
        };
        (
            (**data).clone(),
            violated_side(solver, outcome),
            outcome.uid,
            use_lazy,
        )
    };

    let replacements = data.split(&solver.ctx, violated);
    if replacements.is_empty() {
        return false;
    }
    let mut watches: Vec<LazyWatch> = Vec::new();
    let mut linked: SmallVec<[NodeId; 8]> = SmallVec::new();
    let mut bounded: Vec<BoundedOutcome> = Vec::with_capacity(replacements.len());
    for r in replacements {
        let local_idx = bounded.len();
        if let Some(bo) =
            intern_outcome(solver, r, use_lazy, local_idx, &mut watches, backup_scratch)
        {
            bounded.push(bo);
        }
    }
    if bounded.is_empty() {
        return false;
    }
    for outcome in &bounded {
        linked.extend(outcome.child);
        linked.extend(outcome.upper_child);
    }

    {
        let mut matrix = lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(group) = matrix.groups.get_mut(group_id as usize) else {
            return false;
        };
        let splice_idx = {
            let Some(outcomes) = group.outcomes.as_ref() else {
                return false;
            };
            if target_uid != 0 {
                let Some(pos) = outcomes.iter().position(|o| o.uid == target_uid) else {
                    return false;
                };
                pos
            } else if outcome_idx < outcomes.len() {
                outcome_idx
            } else {
                return false;
            }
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
        matrix.mark_group_dirty(group_id);
    }
    for &child in linked.iter() {
        solver.link_child(node_id, group_id, child);
    }
    for watch in &watches {
        watch.register(solver, node_id, group_id);
    }
    node.mark_dirty();
    solver.stats.box_splits.fetch_add(1, Ordering::Relaxed);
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

fn violated_side(solver: &SharedSolver, outcome: &BoundedOutcome) -> ViolatedSide {
    let arena = &solver.arena;
    let lo = corner_state(arena, outcome, true);
    let violated = |side: Option<(f64, u16, bool)>, k: usize| {
        side.is_some_and(|(value, faint, drain)| {
            let (req_faint, req_drain) = if k == 0 {
                (outcome.lower_req_no_faint_mask, outcome.lower_req_no_drain)
            } else {
                (outcome.upper_req_no_faint_mask, outcome.upper_req_no_drain)
            };
            (if k == 0 {
                value > DEFAULT_LOWER + EPSILON
            } else {
                value < DEFAULT_UPPER - EPSILON
            }) && ((req_faint != 0 && faint & req_faint != 0) || (req_drain && drain))
        })
    };
    let lo_violated = violated(lo, 0);

    let hi = corner_state(arena, outcome, false);
    let hi_violated = violated(hi, 1);

    match (lo_violated, hi_violated) {
        (true, true) => ViolatedSide::Both,
        (true, false) => ViolatedSide::Lower,
        (false, true) => ViolatedSide::Upper,
        (false, false) => ViolatedSide::None,
    }
}

/// Materializes a lazy snapshot into an interned child.
pub fn materialize_lazy(
    solver: &SharedSolver,
    node_id: NodeId,
    group_id: CellGroupId,
    outcome_idx: usize,
    kind: u8,
    backup_scratch: &mut BackupScratch,
) -> bool {
    let node = solver.arena.get(node_id);
    let Some(lock) = node.matrix.get() else {
        return false;
    };
    let (snapshot, target_uid) = {
        let matrix = lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(outcome) = matrix.outcome(group_id, outcome_idx) else {
            return false;
        };
        let snap = match kind {
            0 => outcome.lazy_snapshot.as_deref().cloned(),
            1 => outcome.lazy_lower_snapshot.as_deref().cloned(),
            2 => outcome.lazy_upper_snapshot.as_deref().cloned(),
            _ => None,
        };
        (snap, outcome.uid)
    };
    let Some(snapshot) = snapshot else {
        return false;
    };
    let Some(child) = intern_state(solver, snapshot, backup_scratch) else {
        return false;
    };

    let attached = {
        let mut matrix = lock.lock().unwrap_or_else(|e| e.into_inner());
        let outcome = matrix
            .groups
            .get_mut(group_id as usize)
            .and_then(|g| g.outcomes.as_mut())
            .and_then(|outs| {
                if target_uid != 0 {
                    outs.iter_mut().find(|o| o.uid == target_uid)
                } else {
                    outs.get_mut(outcome_idx)
                }
            });
        let Some(outcome) = outcome else {
            return false;
        };
        // A racing worker may have attached the same lazy outcome first.
        let pending = match kind {
            0 => outcome.child.is_none() && outcome.lazy_snapshot.is_some(),
            1 => outcome.child.is_none() && outcome.lazy_lower_snapshot.is_some(),
            _ => outcome.upper_child.is_none() && outcome.lazy_upper_snapshot.is_some(),
        };
        if !pending {
            false
        } else {
            match kind {
                0 => {
                    outcome.child = Some(child);
                    outcome.lazy_snapshot = None;
                }
                1 => {
                    outcome.child = Some(child);
                    outcome.lazy_lower_snapshot = None;
                }
                _ => {
                    outcome.upper_child = Some(child);
                    outcome.lazy_upper_snapshot = None;
                }
            }
            matrix.mark_group_dirty(group_id);
            true
        }
    };
    if !attached {
        return false;
    }
    solver.link_child(node_id, group_id, child);
    node.mark_dirty();
    true
}
