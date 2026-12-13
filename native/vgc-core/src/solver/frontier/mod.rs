//! Frontier selection: root policy, security/joint descent and any-frontier scan.
//!
//! Mirrors `selectionPolicyForRoot`, `selectFrontier` and `findAnyFrontier`
//! in `src/bounded/frontier-selector.ts`.
//!
//! The caller owns one worker's traversal. Each node matrix lock is released
//! before moving to the next node, so no two matrix locks are ever nested.

mod descend;
pub mod joint;
mod policy;
mod scan;
pub mod security;

#[cfg(test)]
mod tests;

use rustc_hash::FxHashSet;

use crate::solver::arena::{CellGroupId, ChunkedArena, NodeId};
use crate::solver::child::ChildSelectScratch;

pub use policy::selection_policy_for_root;

/// Frontier family requested by the solver options or inferred at the root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionPolicy {
    Auto,
    Security,
    Joint,
}

/// Static configuration for one frontier pass.
#[derive(Debug, Clone, Copy)]
pub struct FrontierConfig {
    pub tolerance: f64,
    pub selection_policy: SelectionPolicy,
    pub root_is_large_matrix: bool,
    pub virtual_loss: bool,
    pub worker_id: usize,
}

impl Default for FrontierConfig {
    fn default() -> Self {
        Self {
            tolerance: 1e-3,
            selection_policy: SelectionPolicy::Auto,
            root_is_large_matrix: false,
            virtual_loss: false,
            worker_id: 0,
        }
    }
}

/// One unit of work for the M3 worker loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontierAction {
    Initialize {
        node: NodeId,
    },
    ExpandCell {
        node: NodeId,
        i: usize,
        j: usize,
        group_id: Option<CellGroupId>,
    },
    SplitOutcome {
        node: NodeId,
        group_id: CellGroupId,
        outcome_idx: usize,
    },
    MaterializeLazy {
        node: NodeId,
        group_id: CellGroupId,
        outcome_idx: usize,
        kind: u8,
    },
    RefreshOnly {
        node: NodeId,
    },
}

/// Caller-owned scratch for repeated frontier passes.
#[derive(Debug, Default)]
pub struct FrontierScratch {
    pub visited: FxHashSet<NodeId>,
    pub child_scratch: ChildSelectScratch,
    /// Monotone turn counter mirroring `host.proofTurn`.
    pub proof_turn: u32,
    pub auto_joint: bool,
    pub auto_joint_root_width: f64,
    pub mono_corner_turn: u32,
    pub row_strategy: Option<Vec<f64>>,
    pub col_strategy: Option<Vec<f64>>,
}

impl FrontierScratch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_turn(&mut self) {
        self.proof_turn = self.proof_turn.wrapping_add(1);
    }

    pub fn set_strategies(&mut self, rows: Vec<f64>, cols: Vec<f64>) {
        self.row_strategy = Some(rows);
        self.col_strategy = Some(cols);
    }
}

/// Selected frontier cell with its score and gap.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Candidate {
    pub i: usize,
    pub j: usize,
    pub score: f64,
    pub gap: f64,
}

/// Mirrors `selectFrontier`, descending until a frontier action is decided.
pub fn select_frontier(
    arena: &ChunkedArena,
    root_id: NodeId,
    config: &FrontierConfig,
    scratch: &mut FrontierScratch,
) -> Option<FrontierAction> {
    let mut path = Vec::new();
    select_frontier_with_path(arena, root_id, config, scratch, &mut path)
}

/// Like `select_frontier`, but records every `(node, i, j)` resolution step so
/// the caller can hold `InFlightGuard`s along the chosen path.
pub fn select_frontier_with_path(
    arena: &ChunkedArena,
    root_id: NodeId,
    config: &FrontierConfig,
    scratch: &mut FrontierScratch,
    path_out: &mut Vec<(NodeId, usize, usize)>,
) -> Option<FrontierAction> {
    scratch.visited.clear();
    path_out.clear();
    let root_bound = arena.get(root_id).bound.read();
    let mut cur_id = root_id;
    let mut lower_proof = false;
    let mut direction_chosen = false;

    loop {
        let cur = arena.get(cur_id);
        if cur.terminal.is_some() {
            return None;
        }
        if !cur.is_initialized() {
            return Some(FrontierAction::Initialize { node: cur_id });
        }
        if !scratch.visited.insert(cur_id) {
            return None;
        }

        let action = descend::plan_node(
            arena,
            cur,
            cur_id,
            root_id,
            root_bound,
            config,
            scratch,
            &mut lower_proof,
            &mut direction_chosen,
            path_out,
        );
        match action {
            Some(Next::Descend(child)) => cur_id = child,
            Some(Next::Action(action)) => return Some(action),
            None => return None,
        }
    }
}

/// Result of planning one node within the descent loop.
pub(crate) enum Next {
    Descend(NodeId),
    Action(FrontierAction),
}

/// Conservative scan used when both security and joint selectors stall.
pub fn find_any_frontier(
    arena: &ChunkedArena,
    root_id: NodeId,
    config: &FrontierConfig,
    scratch: &mut FrontierScratch,
) -> Option<FrontierAction> {
    descend::find_any_frontier(arena, root_id, config, scratch)
}
