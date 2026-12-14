//! Cell child selection mirroring `selectCellChild` in
//! `src/bounded/child-selector.ts`.
//!
//! Never touches the transposition table or dominance index. Lazy snapshots
//! that TS would intern are reported as `MaterializeLazy` so the caller can
//! release the parent matrix lock before interning.

mod corner;
mod groups;
mod residual;
mod scratch;
mod selector;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_residual;

use crate::solver::residual::ResidualGoal;

use crate::solver::arena::{CellGroupId, ChunkedArena, NodeId, NodeMatrix, SearchNode};

pub use scratch::ChildSelectScratch;

/// What the caller should do with the chosen cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ChildSelection {
    /// Descend into an interned child node.
    Child {
        node_id: NodeId,
        max_single_score: f64,
    },
    /// Split the outcome box at `outcome_idx`.
    Split {
        outcome_idx: usize,
        max_single_score: f64,
    },
    /// Release the matrix lock, then intern the lazy snapshot (`kind` 0/1/2).
    MaterializeLazy {
        outcome_idx: usize,
        kind: u8,
        max_single_score: f64,
    },
    /// A sibling refresh already tightened something. Re-run the node refresh.
    RefreshOnly { max_single_score: f64 },
    /// Nothing selectable.
    None { max_single_score: f64 },
}

/// Lazy snapshot kind for `MaterializeLazy`.
pub const KIND_SNAPSHOT: u8 = 0;
pub const KIND_LOWER_SNAPSHOT: u8 = 1;
pub const KIND_UPPER_SNAPSHOT: u8 = 2;

pub(crate) const GAP_EPS: f64 = 1e-9;
pub(crate) const FULL_SPREAD: f64 = 1.99;

/// Selects the child (or split/materialize action) for one matrix cell group.
#[allow(clippy::too_many_arguments)]
pub fn select_cell_child(
    arena: &ChunkedArena,
    node: &SearchNode,
    matrix: &NodeMatrix,
    group_id: CellGroupId,
    need_lower: bool,
    need_upper: bool,
    prefer_monotone: bool,
    scratch: &mut ChildSelectScratch,
) -> ChildSelection {
    let prefer_lower = match (need_lower, need_upper) {
        (true, false) => true,
        (false, true) => false,
        _ => prefer_monotone,
    };
    select_for_proof(
        arena,
        node,
        matrix,
        group_id,
        prefer_lower,
        false,
        GAP_EPS,
        scratch,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn select_for_proof(
    arena: &ChunkedArena,
    node: &SearchNode,
    matrix: &NodeMatrix,
    group_id: CellGroupId,
    prefer_lower: bool,
    prefer_knockouts: bool,
    min_gap: f64,
    scratch: &mut ChildSelectScratch,
) -> ChildSelection {
    select_with_residual(
        arena,
        node,
        matrix,
        group_id,
        prefer_lower,
        prefer_knockouts,
        min_gap,
        None,
        scratch,
    )
    .0
}

#[allow(clippy::too_many_arguments)]
pub(super) fn select_with_residual(
    arena: &ChunkedArena,
    node: &SearchNode,
    matrix: &NodeMatrix,
    group_id: CellGroupId,
    prefer_lower: bool,
    prefer_knockouts: bool,
    min_gap: f64,
    goal: Option<ResidualGoal>,
    scratch: &mut ChildSelectScratch,
) -> (ChildSelection, Option<ResidualGoal>) {
    let group = matrix.group(group_id);
    let Some(outcomes) = group.outcomes.as_deref() else {
        return (
            ChildSelection::None {
                max_single_score: -1.0,
            },
            None,
        );
    };
    let allocation = goal
        .and_then(|goal| residual::allocate(arena, outcomes, group.remaining_probability, goal));
    let mut select = |allocation| {
        selector::select(
            arena,
            node,
            matrix,
            outcomes,
            prefer_lower,
            prefer_knockouts,
            min_gap,
            allocation,
            scratch,
        )
    };
    let (choice, index) = select(allocation);
    if allocation.is_some() && matches!(choice, ChildSelection::None { .. }) {
        return (select(None).0, None);
    }
    let outgoing = match (choice, index, allocation) {
        (ChildSelection::Child { node_id, .. }, Some(idx), Some(plan)) => {
            residual::inherit(arena, &outcomes[idx], node_id, plan)
        }
        _ => None,
    };
    (choice, outgoing)
}
