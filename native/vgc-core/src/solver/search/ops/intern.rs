//! Materialize concrete outcomes and HP box corners outside the parent lock.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::solver::arena::{BoundedOutcome, CellGroupId, NodeId, DEFAULT_LOWER, DEFAULT_UPPER};
use crate::solver::backup::BackupScratch;
use crate::solver::search::SharedSolver;
use crate::solver::signatures::{JointMonoPpSignature, MonotoneBoxData, SolverTransitionOutcome};
use crate::state::PersistentState;

use super::intern_state;

/// A lazy outcome that must be subscribed to dominance wakeups.
pub(super) struct LazyWatch {
    pub(super) local_idx: usize,
    pub(super) outcome_uid: u32,
    state: Arc<PersistentState>,
    joint_sig: Option<JointMonoPpSignature>,
    kind: u8,
    req_faint: u16,
    req_drain: bool,
    lower: f64,
    upper: f64,
}

impl LazyWatch {
    /// Registers the watcher. Must run after the parent matrix lock is dropped.
    pub(super) fn register(self, solver: &SharedSolver, parent: NodeId, group_id: CellGroupId) {
        solver.dominance.register_lazy_watchers(
            self.state,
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

/// Interns or lazily records one concrete child.
#[allow(clippy::too_many_arguments)]
fn concrete_outcome(
    solver: &SharedSolver,
    prob: f64,
    state: Arc<PersistentState>,
    faint_mask: u16,
    use_lazy: bool,
    local_idx: usize,
    watches: &mut Vec<LazyWatch>,
    scratch: &mut BackupScratch,
) -> Option<BoundedOutcome> {
    if !use_lazy {
        return intern_state(solver, Arc::unwrap_or_clone(state), scratch)
            .map(|id| BoundedOutcome::concrete_interned(prob, id, faint_mask));
    }
    let query = solver.query_lazy(&state, (0, false, 0, false));
    if let Some(id) = query.node {
        solver.stats.memo_hits.fetch_add(1, Ordering::Relaxed);
        return Some(BoundedOutcome::concrete_interned(prob, id, faint_mask));
    }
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
    let state = Arc::new(state);
    if is_lower {
        outcome.write_lazy_lower(&query);
        outcome.lazy_lower_snapshot = Some(state.clone());
    } else {
        outcome.write_lazy_upper(&query);
        outcome.lazy_upper_snapshot = Some(state.clone());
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
    data: Arc<MonotoneBoxData>,
    use_lazy: bool,
    local_idx: usize,
    watches: &mut Vec<LazyWatch>,
    scratch: &mut BackupScratch,
) -> BoundedOutcome {
    let (prob, faint_mask) = (data.prob, data.faint_mask);
    let lo_req = (data.lower_req_no_faint_mask, data.lower_req_no_drain);
    let hi_req = (data.upper_req_no_faint_mask, data.upper_req_no_drain);
    let has_cond = lo_req != (0, false) || hi_req != (0, false);
    let lower_state = data.lower_state();
    let upper_state = data.upper_state();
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

pub(super) fn intern_outcome(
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
