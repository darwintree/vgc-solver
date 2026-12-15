//! Frontier selection: root policy, security/joint descent and any-frontier scan.
//!
//! Mirrors `selectionPolicyForRoot`, `selectFrontier` and `findAnyFrontier`
//! in `src/bounded/frontier-selector.ts`.
//!
//! The caller owns one worker's traversal. Each node matrix lock is released
//! before moving to the next node, so no two matrix locks are ever nested.

mod descend;
mod fallback;
mod focus;
pub use focus::{FocusGoal, FocusTarget};
pub mod joint;
mod policy;
mod residual;
mod scan;
pub mod security;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_descend;
#[cfg(test)]
mod tests_focus;
#[cfg(test)]
mod tests_residual;

use crate::solver::arena::{CellGroupId, ChunkedArena, NodeId};
use crate::solver::child::ChildSelectScratch;
use crate::solver::residual::ResidualGoal;
use crate::solver::signatures::SplitTarget;

#[cfg(test)]
pub(crate) use policy::refresh_axis_stats;
pub use policy::selection_policy_for_root;

/// Frontier family requested by the solver options or inferred at the root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionPolicy {
    Auto,
    Security,
    Joint,
}

/// Scheduling precision is independent of the caller's convergence target.
pub const DEFAULT_SCHEDULER_WIDTH: f64 = 0.04;

/// A scheduling cutoff must not hide a gap larger than the requested tolerance.
pub(crate) fn min_gap(tolerance: f64) -> f64 {
    (tolerance * 0.25).clamp(0.0, crate::solver::child::GAP_EPS)
}

/// Static configuration for one frontier pass.
#[derive(Debug, Clone, Copy)]
pub struct FrontierConfig {
    pub focus: FocusTarget,
    pub focus_goal: Option<FocusGoal>,
    pub max_nodes: usize,
    pub scheduler_width: f64,
    pub min_gap: f64,
    pub selection_policy: SelectionPolicy,
    pub root_is_large_matrix: bool,
    pub virtual_loss: bool,
    pub worker_id: usize,
}

impl Default for FrontierConfig {
    fn default() -> Self {
        Self {
            focus: FocusTarget::Root,
            focus_goal: None,
            max_nodes: usize::MAX,
            scheduler_width: DEFAULT_SCHEDULER_WIDTH,
            min_gap: min_gap(DEFAULT_SCHEDULER_WIDTH),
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
        outcome_uid: u32,
        target: SplitTarget,
    },
    MaterializeLazy {
        node: NodeId,
        group_id: CellGroupId,
        outcome_idx: usize,
        outcome_uid: u32,
        kind: u8,
    },
    RefreshOnly {
        node: NodeId,
    },
    RefreshCell {
        node: NodeId,
        i: usize,
        j: usize,
    },
}

/// Caller-owned scratch for repeated frontier passes.
#[derive(Debug, Default)]
pub struct FrontierScratch {
    pub child_scratch: ChildSelectScratch,
    /// Monotone turn counter mirroring `host.proofTurn`.
    pub focus_turn: u32,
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
    let turn = scratch.focus_turn.wrapping_add(config.worker_id as u32);
    // Root bypasses focus::choose. Consume its turn before the checkpoint
    // so retry keeps it, while a pair replays the same focus::choose turn.
    if config.focus == FocusTarget::Root && config.focus_goal.is_some() {
        scratch.focus_turn = scratch.focus_turn.wrapping_add(1);
    }
    // Reserve one ordinary pass for counterevidence. On the other seven,
    // the direction survives loss of the numeric residual, including retries.
    let ordinary;
    let config = if config.lower_target().is_some() && turn & 7 == 7 {
        ordinary = FrontierConfig {
            focus_goal: None,
            ..*config
        };
        &ordinary
    } else {
        config
    };
    let guided = match config.focus_goal {
        Some(FocusGoal::LowerAtLeast(_)) => true,
        Some(FocusGoal::UpperAtMost(_)) => turn & 2 == 0,
        None => false,
    };
    if guided && matches!(config.focus, FocusTarget::Root | FocusTarget::Pair(..)) {
        let checkpoint = (
            scratch.focus_turn,
            scratch.proof_turn,
            scratch.auto_joint,
            scratch.auto_joint_root_width,
            scratch.mono_corner_turn,
            scratch.child_scratch.limit_reached,
        );
        let goal = config.focus_goal.map(ResidualGoal);
        if let Some(action) = traverse(arena, root_id, config, scratch, path_out, goal) {
            return Some(action);
        }
        (
            scratch.focus_turn,
            scratch.proof_turn,
            scratch.auto_joint,
            scratch.auto_joint_root_width,
            scratch.mono_corner_turn,
            scratch.child_scratch.limit_reached,
        ) = checkpoint;
        scratch.child_scratch.groups.clear();
    }
    let action = traverse(arena, root_id, config, scratch, path_out, None);
    if action.is_none()
        && config.focus == FocusTarget::Root
        && config.selection_policy != SelectionPolicy::Joint
        && !(config.selection_policy == SelectionPolicy::Auto && scratch.auto_joint)
    {
        let joint = FrontierConfig {
            selection_policy: SelectionPolicy::Joint,
            ..*config
        };
        return traverse(arena, root_id, &joint, scratch, path_out, None);
    }
    action
}

fn traverse(
    arena: &ChunkedArena,
    root_id: NodeId,
    config: &FrontierConfig,
    scratch: &mut FrontierScratch,
    path_out: &mut Vec<(NodeId, usize, usize)>,
    residual: Option<ResidualGoal>,
) -> Option<FrontierAction> {
    scratch.child_scratch.path.clear();
    path_out.clear();
    let root_bound = arena.get(root_id).bound.read();
    let mut cur_id = root_id;
    let mut proof = descend::Proof::new(residual);

    let action = loop {
        let cur = arena.get(cur_id);
        if cur.terminal.is_some() {
            return None;
        }
        if cur_id != root_id && cur.bound.read().width() <= config.min_gap {
            if let Some(&(parent, pi, pj)) = path_out.last() {
                break FrontierAction::RefreshCell {
                    node: parent,
                    i: pi,
                    j: pj,
                };
            }
            return None;
        }
        if !cur.is_initialized() {
            break FrontierAction::Initialize { node: cur_id };
        }
        if !scratch.child_scratch.path.insert(cur_id) {
            return None;
        }

        let action = descend::plan_node(
            arena, cur, cur_id, root_id, root_bound, config, scratch, &mut proof, path_out,
        );
        match action {
            Some(Next::Descend(child, goal)) => {
                cur_id = child;
                proof.residual = goal;
            }
            Some(Next::Action(action)) => break action,
            None => {
                path_out.clear();
                return None;
            }
        }
    };
    proof.commit(arena);
    Some(action)
}

/// Result of planning one node within the descent loop.
enum Next {
    Descend(NodeId, Option<ResidualGoal>),
    Action(FrontierAction),
}

/// Conservative scan used when both security and joint selectors stall.
pub fn find_any_frontier(
    arena: &ChunkedArena,
    root_id: NodeId,
    config: &FrontierConfig,
    _scratch: &mut FrontierScratch,
) -> Option<FrontierAction> {
    fallback::find_any_frontier(arena, root_id, config, &mut Vec::new())
}

pub(crate) use fallback::find_any_frontier as scan_with_path;
