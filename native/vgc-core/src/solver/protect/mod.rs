//! Exact finite-horizon Protect/Endure streak contraction.
//!
//! Mirrors `tryProtectContraction` in `src/bounded/protect-contraction.ts`.
//!
//! `stalling_side == 0` tightens the node upper bound from a P1 proving row;
//! `stalling_side == 1` tightens the node lower bound from a P2 proving column.
//! The caller holds the node matrix lock. Child seqlock reads retry on interference.

pub mod lower;
mod lower_cols;
pub mod markov;
mod proof;
pub mod upper;
mod upper_rows;

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) mod tests_support;

use crate::context::StaticContext;
use crate::solver::arena::{
    faint_req_violated, BoundSnapshot, CellEquivClass, ChunkedArena, NodeMatrix, SearchNode,
    DEFAULT_LOWER, DEFAULT_UPPER, EPSILON,
};
use crate::solver::pp_domain::PpDomainId;
use crate::state::PersistentState;

pub use markov::{
    contract_streak_lower, contract_streak_upper, streak_success_prob, StreakContract,
};

/// Bounds and bookkeeping for one matrix cell (an equivalence group).
#[derive(Clone, Copy)]
pub(crate) struct CellView<'a> {
    pub lower: f64,
    pub upper: f64,
    pub lower_depth: u16,
    pub upper_depth: u16,
    pub lower_faint_mask: u16,
    pub upper_faint_mask: u16,
    pub lower_used_drain: bool,
    pub upper_used_drain: bool,
    pub group: Option<&'a CellEquivClass>,
}

pub(crate) fn cell_view(matrix: &NodeMatrix, i: usize, j: usize) -> CellView<'_> {
    let idx = matrix.idx(i, j);
    let lower = matrix.lower_matrix[idx];
    let upper = matrix.upper_matrix[idx];
    match matrix.group_id(i, j) {
        Some(gid) => {
            let group = matrix.group(gid);
            CellView {
                lower: group.lower,
                upper: group.upper,
                lower_depth: group.lower_depth,
                upper_depth: group.upper_depth,
                lower_faint_mask: group.lower_faint_mask,
                upper_faint_mask: group.upper_faint_mask,
                lower_used_drain: group.lower_used_drain,
                upper_used_drain: group.upper_used_drain,
                group: Some(group),
            }
        }
        None => CellView {
            lower,
            upper,
            lower_depth: 0,
            upper_depth: 0,
            lower_faint_mask: 0,
            upper_faint_mask: 0,
            lower_used_drain: false,
            upper_used_drain: false,
            group: None,
        },
    }
}

/// Bound statistics attached to one side of an outcome.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SideStats {
    pub value: f64,
    pub domain: PpDomainId,
    pub depth: u16,
    pub faint_mask: u16,
    pub used_drain: bool,
}

pub(crate) const UNBOUNDED_LOWER: SideStats = SideStats {
    domain: PpDomainId::UNIVERSAL,
    value: DEFAULT_LOWER,
    depth: 0,
    faint_mask: 0,
    used_drain: false,
};

pub(crate) const UNBOUNDED_UPPER: SideStats = SideStats {
    domain: PpDomainId::UNIVERSAL,
    value: DEFAULT_UPPER,
    depth: 0,
    faint_mask: 0,
    used_drain: false,
};

/// State referenced by the upper side of a box (or the plain child).
pub(crate) fn upper_state<'a>(
    arena: &'a ChunkedArena,
    outcome: &'a crate::solver::arena::BoundedOutcome,
) -> Option<&'a PersistentState> {
    if outcome.box_data.is_some() {
        if let Some(child) = outcome.upper_child {
            return Some(&arena.get(child).state);
        }
        return outcome.lazy_upper_snapshot.as_deref();
    }
    if let Some(child) = outcome.child {
        return Some(&arena.get(child).state);
    }
    outcome.lazy_snapshot.as_deref()
}

/// State referenced by the lower side of a box (or the plain child).
pub(crate) fn lower_state<'a>(
    arena: &'a ChunkedArena,
    outcome: &'a crate::solver::arena::BoundedOutcome,
) -> Option<&'a PersistentState> {
    if let Some(child) = outcome.child {
        return Some(&arena.get(child).state);
    }
    if outcome.box_data.is_some() {
        return outcome.lazy_lower_snapshot.as_deref();
    }
    outcome.lazy_snapshot.as_deref()
}

/// Upper bound statistics of an outcome, honouring split-box validity guards.
pub(crate) fn upper_stats(
    arena: &ChunkedArena,
    outcome: &crate::solver::arena::BoundedOutcome,
) -> SideStats {
    let split = outcome.box_data.is_some();
    let child = if split {
        outcome.upper_child
    } else {
        outcome.child
    };
    let (value, depth, faint, drain, domain) = match child {
        Some(id) => {
            let snap = arena.get(id).bound.read();
            (
                snap.upper,
                snap.upper_depth,
                snap.upper_faint_mask,
                snap.upper_used_drain,
                snap.upper_pp_domain,
            )
        }
        None => (
            outcome.lazy_upper.unwrap_or(DEFAULT_UPPER),
            outcome.lazy_upper_depth,
            outcome.lazy_upper_faint_mask,
            outcome.lazy_upper_used_drain,
            outcome.lazy_upper_pp_domain,
        ),
    };
    if !split {
        return SideStats {
            value,
            domain,
            depth,
            faint_mask: faint,
            used_drain: drain,
        };
    }

    // The matrix is read-only here, so the TS `validBoxUpper` cache cannot be
    // written. We still combine the freshly valid witness with any cached one.
    let req_faint = outcome.upper_req_no_faint_mask;
    let valid = value < DEFAULT_UPPER - EPSILON
        && !faint_req_violated(false, faint, req_faint)
        && (!outcome.upper_req_no_drain || !drain);
    let mut best: Option<SideStats> = if valid {
        Some(SideStats {
            value,
            domain,
            depth,
            faint_mask: faint,
            used_drain: drain,
        })
    } else {
        None
    };
    if let Some(stored) = outcome.valid_box_upper {
        if stored < DEFAULT_UPPER - EPSILON {
            let better = best.is_none_or(|b| stored < b.value - EPSILON);
            if better {
                best = Some(SideStats {
                    value: stored,
                    depth: outcome.valid_box_upper_depth,
                    domain: outcome.valid_box_upper_pp_domain,
                    faint_mask: outcome.valid_box_upper_faint_mask,
                    used_drain: outcome.valid_box_upper_used_drain,
                });
            }
        }
    }
    best.unwrap_or(UNBOUNDED_UPPER)
}

/// Lower bound statistics of an outcome, honouring split-box validity guards.
pub(crate) fn lower_stats(
    arena: &ChunkedArena,
    outcome: &crate::solver::arena::BoundedOutcome,
) -> SideStats {
    let split = outcome.box_data.is_some();
    let child = outcome.child;
    let (value, depth, faint, drain, domain) = match child {
        Some(id) => {
            let snap = arena.get(id).bound.read();
            (
                snap.lower,
                snap.lower_depth,
                snap.lower_faint_mask,
                snap.lower_used_drain,
                snap.lower_pp_domain,
            )
        }
        None => (
            outcome.lazy_lower.unwrap_or(DEFAULT_LOWER),
            outcome.lazy_lower_depth,
            outcome.lazy_lower_faint_mask,
            outcome.lazy_lower_used_drain,
            outcome.lazy_lower_pp_domain,
        ),
    };
    if !split {
        return SideStats {
            value,
            domain,
            depth,
            faint_mask: faint,
            used_drain: drain,
        };
    }
    let req_faint = outcome.lower_req_no_faint_mask;
    let valid = value > DEFAULT_LOWER + EPSILON
        && !faint_req_violated(true, faint, req_faint)
        && (!outcome.lower_req_no_drain || !drain);
    let mut best: Option<SideStats> = if valid {
        Some(SideStats {
            value,
            domain,
            depth,
            faint_mask: faint,
            used_drain: drain,
        })
    } else {
        None
    };
    if let Some(stored) = outcome.valid_box_lower {
        if stored > DEFAULT_LOWER + EPSILON {
            let better = best.is_none_or(|b| stored > b.value + EPSILON);
            if better {
                best = Some(SideStats {
                    value: stored,
                    depth: outcome.valid_box_lower_depth,
                    domain: outcome.valid_box_lower_pp_domain,
                    faint_mask: outcome.valid_box_lower_faint_mask,
                    used_drain: outcome.valid_box_lower_used_drain,
                });
            }
        }
    }
    best.unwrap_or(UNBOUNDED_LOWER)
}

/// Applies the whole contraction. Returns true iff the node bound improved.
pub fn try_protect_contraction(
    ctx: &StaticContext,
    arena: &ChunkedArena,
    node: &SearchNode,
    matrix: &NodeMatrix,
) -> bool {
    contract_snapshot(ctx, arena, node, matrix).is_some()
}

/// Return the accepted publication while it still identifies this contraction.
pub(crate) fn contract_snapshot(
    ctx: &StaticContext,
    arena: &ChunkedArena,
    node: &SearchNode,
    matrix: &NodeMatrix,
) -> Option<BoundSnapshot> {
    if node.terminal.is_some() {
        return None;
    }
    let info = node.protect_info.get()?.as_ref()?;
    let (Some(actions1), Some(actions2)) = (node.actions1.get(), node.actions2.get()) else {
        return None;
    };
    let s0 = info.streaks[0];
    let s1 = if info.stall_slots_count == 2 {
        info.streaks[1]
    } else {
        s0
    };
    let k = s0.min(s1);
    if !(1..6).contains(&k) || s0 > 6 || s1 > 6 {
        return None;
    }
    let flags1 = node.action_flags1.get();
    let flags2 = node.action_flags2.get();
    if info.stalling_side == 0 {
        upper::contract_upper(ctx, arena, node, matrix, info, actions1, actions2, flags2)
    } else {
        lower::contract_lower(ctx, arena, node, matrix, info, actions1, actions2, flags1)
    }
}

pub(crate) fn action_flag(flags: Option<&Vec<(bool, u16)>>, idx: usize) -> (bool, u16) {
    flags
        .and_then(|f| f.get(idx))
        .copied()
        .unwrap_or((false, 0))
}
