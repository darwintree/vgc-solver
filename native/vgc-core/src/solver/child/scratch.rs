//! Reusable scratch buffers for hot-loop child selection.

use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::solver::arena::NodeId;
use crate::solver::signatures::MonotoneKind;

/// Monotone-group member with its outcome probability.
#[derive(Debug, Clone, Copy)]
pub struct GroupMember {
    pub outcome_idx: usize,
    pub child: NodeId,
    pub prob: f64,
}

/// One monotone group accumulated during a cell scan.
#[derive(Debug, Clone)]
pub struct GroupEntry {
    pub hash: u64,
    pub kind: MonotoneKind,
    pub score: f64,
    pub members: SmallVec<[GroupMember; 4]>,
}

/// Caller-owned scratch so repeated selections avoid heap churn.
#[derive(Debug, Default)]
pub struct ChildSelectScratch {
    /// Toggles the preferred corner for joint (non-security) proofs.
    pub mono_corner_turn: u32,
    /// Descendant ids already on the caller's strategy path (cycle guard).
    pub path: FxHashSet<NodeId>,
    /// Mirrors the TS `host.limitReached`: stop materialising new nodes.
    pub limit_reached: bool,
    pub groups: Vec<GroupEntry>,
}

impl ChildSelectScratch {
    pub fn new() -> Self {
        Self::default()
    }
}
