//! Materialize concrete outcomes and HP box corners outside the parent lock.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::solver::arena::{BoundedOutcome, CellGroupId, NodeId, DEFAULT_LOWER, DEFAULT_UPPER};
use crate::solver::backup::BackupScratch;
use crate::solver::search::Advance;
use crate::solver::signatures::{JointMonoPpSignature, MonotoneBoxData, SolverTransitionOutcome};
use crate::state::PersistentState;

use super::{intern_canonical, intern_state, InternResult};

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
    pub(super) fn register(
        self,
        solver: &Advance,
        parent: NodeId,
        group_id: CellGroupId,
        scratch: &mut BackupScratch,
    ) {
        solver.dominance.register_lazy_watchers(
            &solver.arena,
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
        // Close the gap between the initial TT miss and subscription.
        if let Some(child) = solver.tt.get(&self.state) {
            let mut wakes = Vec::new();
            solver
                .dominance
                .on_node_interned(&self.state, child, &mut wakes);
            solver.apply_interned_wakes(&wakes, scratch);
        }
    }
}

/// Interns or lazily records one concrete child.
#[allow(clippy::too_many_arguments)]
fn concrete_outcome(
    solver: &Advance,
    prob: f64,
    state: Arc<PersistentState>,
    faint_mask: u16,
    use_lazy: bool,
    local_idx: usize,
    watches: &mut Vec<LazyWatch>,
    scratch: &mut BackupScratch,
) -> InternResult<BoundedOutcome> {
    if !use_lazy {
        return intern_state(solver, Arc::unwrap_or_clone(state), scratch)
            .map(|id| BoundedOutcome::concrete_interned(prob, id, faint_mask));
    }
    let query = solver.query_lazy(&state, (0, false, 0, false));
    if let Some(id) = query.node {
        solver.stats.memo_hits.fetch_add(1, Ordering::Relaxed);
        return Ok(BoundedOutcome::concrete_interned(prob, id, faint_mask));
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
    Ok(outcome)
}

/// Resolves one box corner into the outcome's child slot or a lazy watcher.
#[allow(clippy::too_many_arguments)]
fn resolve_corner(
    solver: &Advance,
    outcome: &mut BoundedOutcome,
    is_lower: bool,
    state: Option<PersistentState>,
    req_faint: u16,
    req_drain: bool,
    local_idx: usize,
    watches: &mut Vec<LazyWatch>,
    scratch: &mut BackupScratch,
) -> InternResult<()> {
    let Some(state) = state else {
        return Ok(());
    };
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
        return Ok(());
    }
    if crate::engine::terminal_utility(&state).is_some() {
        let id = intern_canonical(solver, state, scratch)?;
        if is_lower {
            outcome.child = Some(id);
        } else {
            outcome.upper_child = Some(id);
        }
        return Ok(());
    }
    if is_lower {
        outcome.write_lazy_lower(&query);
    } else {
        outcome.write_lazy_upper(&query);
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
            state: Arc::new(state),
            joint_sig: query.joint_sig,
            kind: if is_lower { 1 } else { 2 },
            req_faint,
            req_drain,
            lower: query.lower,
            upper: query.upper,
        });
    }
    Ok(())
}
/// Turns a monotone box into a bounded outcome with interned or lazy corners.
fn box_outcome(
    solver: &Advance,
    data: Arc<MonotoneBoxData>,
    use_lazy: bool,
    local_idx: usize,
    watches: &mut Vec<LazyWatch>,
    scratch: &mut BackupScratch,
) -> InternResult<BoundedOutcome> {
    let (prob, faint_mask) = (data.prob, data.faint_mask);
    let lo_req = (data.lower_req_no_faint_mask, data.lower_req_no_drain);
    let hi_req = (data.upper_req_no_faint_mask, data.upper_req_no_drain);
    let has_cond = lo_req != (0, false) || hi_req != (0, false);
    let lower_state = data.canonical_corner(&solver.ctx, true);
    let upper_state = data.canonical_corner(&solver.ctx, false);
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
            )?;
        }
    } else {
        outcome.child = lower_state
            .map(|state| intern_canonical(solver, state, scratch))
            .transpose()?;
        outcome.upper_child = upper_state
            .map(|state| intern_canonical(solver, state, scratch))
            .transpose()?;
    }
    Ok(match outcome.child {
        Some(child) if !has_cond && outcome.child == outcome.upper_child => {
            BoundedOutcome::concrete_interned(prob, child, faint_mask)
        }
        _ => outcome,
    })
}

pub(super) fn intern_outcome(
    solver: &Advance,
    outcome: SolverTransitionOutcome,
    use_lazy: bool,
    local_idx: usize,
    watches: &mut Vec<LazyWatch>,
    scratch: &mut BackupScratch,
) -> InternResult<BoundedOutcome> {
    Ok(match outcome {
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
            box_outcome(solver, data, use_lazy, local_idx, watches, scratch)?
        }
    })
}
