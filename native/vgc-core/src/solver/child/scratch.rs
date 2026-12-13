//! Reusable scratch buffers for hot-loop child selection.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::solver::arena::NodeId;
use crate::solver::signatures::{MonotoneKind, MonotoneSignature};

/// Flattened monotone-group member with its outcome probability.
#[derive(Debug, Clone, Copy)]
pub struct GroupMember {
    pub child: NodeId,
    pub prob: f64,
}

/// One monotone group accumulated during a cell scan.
#[derive(Debug, Clone)]
pub struct GroupEntry {
    pub kind: MonotoneKind,
    pub score: f64,
    pub start: usize,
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
    pub members: Vec<GroupMember>,
    pub groups: Vec<GroupEntry>,
    pub(crate) group_index: FxHashMap<MonotoneSignature, usize>,
}

impl ChildSelectScratch {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn reset(&mut self) {
        self.members.clear();
        self.groups.clear();
        self.group_index.clear();
    }
}

/// Finds or creates the group for `sig` across disjoint scratch fields.
pub(crate) fn group_for(
    groups: &mut Vec<GroupEntry>,
    members: &[GroupMember],
    group_index: &mut FxHashMap<MonotoneSignature, usize>,
    sig: &MonotoneSignature,
) -> usize {
    if let Some(&idx) = group_index.get(sig) {
        return idx;
    }
    let idx = groups.len();
    groups.push(GroupEntry {
        kind: sig.kind,
        score: 0.0,
        start: members.len(),
    });
    group_index.insert(sig.clone(), idx);
    idx
}

pub(crate) fn group_members<'a>(
    groups: &'a [GroupEntry],
    members: &'a [GroupMember],
    idx: usize,
) -> &'a [GroupMember] {
    let start = groups[idx].start;
    let end = groups.get(idx + 1).map_or(members.len(), |g| g.start);
    &members[start..end]
}
