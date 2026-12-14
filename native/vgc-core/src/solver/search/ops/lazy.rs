//! Recheck selected leaves outside the matrix lock. Stable outcome IDs survive
//! concurrent splits, and the same wake handlers validate guards and ownership.

use std::sync::{atomic::Ordering, Arc};

use crate::solver::arena::{BoundedOutcome, CellGroupId, NodeId};
use crate::solver::backup::BackupScratch;
use crate::solver::dominance::{apply_lazy_wakes, ExactWakeEvent, LazyWakeEvent};
use crate::solver::search::Advance;
use crate::solver::signatures::MonotoneBoxData;
use crate::state::PersistentState;
use std::borrow::Cow;

enum LeafState {
    Concrete(Arc<PersistentState>),
    Corner(Arc<MonotoneBoxData>, bool),
}

impl LeafState {
    fn resolve(&self, solver: &Advance) -> Option<Cow<'_, PersistentState>> {
        match self {
            Self::Concrete(state) => Some(Cow::Borrowed(state)),
            Self::Corner(data, lower) => data.canonical_corner(&solver.ctx, *lower).map(Cow::Owned),
        }
    }
}

struct Leaf {
    uid: u32,
    kind: u8,
    state: LeafState,
    req: (u16, bool, u16, bool),
}

impl Leaf {
    fn read(o: &BoundedOutcome, idx: usize, kind: u8) -> Option<Self> {
        let (state, req) = match kind {
            0 if o.child.is_none() => (
                LeafState::Concrete(o.lazy_snapshot.clone()?),
                (0, false, 0, false),
            ),
            1 if o.has_lazy_corner(true) => (
                LeafState::Corner(o.box_data.clone()?, true),
                (o.lower_req_no_faint_mask, o.lower_req_no_drain, 0, false),
            ),
            2 if o.has_lazy_corner(false) => (
                LeafState::Corner(o.box_data.clone()?, false),
                (0, false, o.upper_req_no_faint_mask, o.upper_req_no_drain),
            ),
            _ => return None,
        };
        Some(Self {
            uid: if o.uid == 0 { idx as u32 } else { o.uid },
            kind,
            state,
            req,
        })
    }

    fn attach(
        &self,
        solver: &Advance,
        parent: NodeId,
        group_id: CellGroupId,
        target: NodeId,
        scratch: &mut BackupScratch,
    ) -> bool {
        let wake = ExactWakeEvent {
            parent,
            group_id,
            outcome_idx: self.uid,
            kind: self.kind,
            target,
        };
        solver.apply_interned_wakes(&[wake], scratch) != 0
    }

    fn requery(
        &self,
        state: &PersistentState,
        solver: &Advance,
        parent: NodeId,
        group_id: CellGroupId,
        scratch: &mut BackupScratch,
    ) -> Resolution {
        let q = solver.query_lazy(state, self.req);
        if let Some(id) = q.node {
            if self.attach(solver, parent, group_id, id, scratch) {
                solver.stats.memo_hits.fetch_add(1, Ordering::Relaxed);
            }
            return Resolution::Existing;
        }
        let wake = LazyWakeEvent {
            parent,
            group_id,
            outcome_idx: self.uid,
            kind: self.kind,
            lower: (self.kind != 2).then_some((
                q.lower,
                q.lower_depth,
                q.lower_faint_mask,
                q.lower_used_drain,
                q.lower_pp_domain,
            )),
            upper: (self.kind != 1).then_some((
                q.upper,
                q.upper_depth,
                q.upper_faint_mask,
                q.upper_used_drain,
                q.upper_pp_domain,
            )),
        };
        if apply_lazy_wakes(&solver.arena, &[wake], &mut scratch.dirty_parents) > 0 {
            Resolution::Tightened
        } else {
            Resolution::Pending
        }
    }
}

enum Resolution {
    Existing,
    Tightened,
    Pending,
}

pub fn materialize_lazy(
    solver: &Advance,
    node_id: NodeId,
    group_id: CellGroupId,
    outcome_idx: usize,
    expected_uid: u32,
    kind: u8,
    scratch: &mut BackupScratch,
) -> bool {
    let Some(lock) = solver.arena.get(node_id).matrix.get() else {
        return false;
    };
    let selected = {
        let matrix = lock.read().unwrap_or_else(|e| e.into_inner());
        matrix
            .outcome(group_id, outcome_idx)
            .filter(|o| o.uid == expected_uid)
            .and_then(|o| Leaf::read(o, outcome_idx, kind))
    };
    let Some(leaf) = selected else { return false };
    let Some(state) = leaf.state.resolve(solver) else {
        return false;
    };
    match leaf.requery(&state, solver, node_id, group_id, scratch) {
        Resolution::Existing => return true,
        Resolution::Tightened => {
            let siblings = {
                let matrix = lock.read().unwrap_or_else(|e| e.into_inner());
                let mut siblings = Vec::new();
                if let Some(outcomes) = &matrix.group(group_id).outcomes {
                    for (idx, o) in outcomes.iter().enumerate() {
                        for k in 0..=2 {
                            if let Some(other) = Leaf::read(o, idx, k) {
                                if (other.uid, k) != (leaf.uid, kind) {
                                    siblings.push(other);
                                }
                            }
                        }
                    }
                }
                siblings
            };
            for sibling in siblings {
                if let Some(state) = sibling.state.resolve(solver) {
                    sibling.requery(&state, solver, node_id, group_id, scratch);
                }
            }
            return true;
        }
        Resolution::Pending => {}
    }
    let Ok(child) = super::intern_state(solver, state.into_owned(), scratch) else {
        return false;
    };
    // Registration may already have attached this leaf through its exact
    // watcher. Either way, take the new child's Initialize step this turn.
    leaf.attach(solver, node_id, group_id, child, scratch);
    let node = solver.arena.get(child);
    if !node.is_initialized()
        && node.bound.read().width() > crate::solver::frontier::min_gap(solver.tolerance())
    {
        super::initialize_node(solver, child);
        scratch.dirty_parents.push(child);
    }
    true
}
