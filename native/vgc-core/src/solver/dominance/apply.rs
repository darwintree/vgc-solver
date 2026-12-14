//! Post-lock application of dominance wake events.
//!
//! These helpers run after every dominance shard lock is released. Events
//! targeting the same parent node are coalesced so `SearchNode.matrix` is
//! write-locked once per parent, never nesting `SearchNode.parents`.

use crate::context::StaticContext;
use crate::solver::signatures::MonotoneBoxData;
use smallvec::SmallVec;
use std::sync::Arc;

use crate::solver::arena::{
    cell::BoundedOutcome, ChunkedArena, NodeId, NodeMatrix, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON,
};

use super::{ExactWakeEvent, LazyWakeEvent};

fn apply_lower(
    outcome: &mut BoundedOutcome,
    (val, depth, mask, drain, domain): crate::solver::arena::seqlock::Endpoint,
    clamp_to_upper: bool,
) -> bool {
    let cur_lower = outcome.lazy_lower.unwrap_or(DEFAULT_LOWER);
    if val <= cur_lower + EPSILON {
        return false;
    }
    if clamp_to_upper {
        let cur_upper = outcome.lazy_upper.unwrap_or(DEFAULT_UPPER);
        if val > cur_upper {
            outcome.lazy_lower = Some(cur_upper);
            outcome.lazy_lower_depth = depth.max(outcome.lazy_upper_depth);
        } else {
            outcome.lazy_lower = Some(val);
            outcome.lazy_lower_depth = depth;
        }
    } else {
        outcome.lazy_lower = Some(val);
        outcome.lazy_lower_depth = depth;
    }
    outcome.lazy_lower_faint_mask = mask;
    outcome.lazy_lower_used_drain = drain;
    outcome.lazy_lower_pp_domain = domain;
    true
}

fn apply_upper(
    outcome: &mut BoundedOutcome,
    (val, depth, mask, drain, domain): crate::solver::arena::seqlock::Endpoint,
    clamp_to_lower: bool,
) -> bool {
    let cur_upper = outcome.lazy_upper.unwrap_or(DEFAULT_UPPER);
    if val >= cur_upper - EPSILON {
        return false;
    }
    if clamp_to_lower {
        let cur_lower = outcome.lazy_lower.unwrap_or(DEFAULT_LOWER);
        if val < cur_lower {
            outcome.lazy_upper = Some(cur_lower);
            outcome.lazy_upper_depth = depth.max(outcome.lazy_lower_depth);
        } else {
            outcome.lazy_upper = Some(val);
            outcome.lazy_upper_depth = depth;
        }
    } else {
        outcome.lazy_upper = Some(val);
        outcome.lazy_upper_depth = depth;
    }
    outcome.lazy_upper_faint_mask = mask;
    outcome.lazy_upper_used_drain = drain;
    outcome.lazy_upper_pp_domain = domain;
    true
}

fn lower_clean(outcome: &BoundedOutcome, mask: u16, drain: bool) -> bool {
    !crate::solver::arena::faint_req_violated(true, mask, outcome.lower_req_no_faint_mask)
        && (!outcome.lower_req_no_drain || !drain)
}

fn upper_clean(outcome: &BoundedOutcome, mask: u16, drain: bool) -> bool {
    !crate::solver::arena::faint_req_violated(false, mask, outcome.upper_req_no_faint_mask)
        && (!outcome.upper_req_no_drain || !drain)
}

pub(super) fn outcome_index(outcomes: &[BoundedOutcome], id: u32) -> Option<usize> {
    if outcomes.iter().any(|o| o.uid != 0) {
        outcomes.iter().position(|o| o.uid == id)
    } else {
        ((id as usize) < outcomes.len()).then_some(id as usize)
    }
}

fn find_outcome_mut(outcomes: &mut [BoundedOutcome], id: u32) -> Option<&mut BoundedOutcome> {
    let index = outcome_index(outcomes, id)?;
    outcomes.get_mut(index)
}

fn apply_one_lazy_locked(matrix: &mut NodeMatrix, wake: &LazyWakeEvent) -> bool {
    let Some(outcome) = matrix
        .groups
        .get_mut(wake.group_id as usize)
        .and_then(|group| group.outcomes.as_mut())
        .and_then(|outs| find_outcome_mut(outs, wake.outcome_idx))
    else {
        return false;
    };
    let hit = match wake.kind {
        0 => {
            if outcome.child.is_some() || outcome.lazy_snapshot.is_none() {
                false
            } else {
                let mut hit = false;
                if let Some(lower) = wake.lower {
                    hit |= apply_lower(outcome, lower, true);
                }
                if let Some(upper) = wake.upper {
                    hit |= apply_upper(outcome, upper, true);
                }
                hit
            }
        }
        1 => {
            let owns = outcome.has_lazy_corner(true);
            match wake.lower {
                Some(lower) if owns && lower_clean(outcome, lower.2, lower.3) => {
                    let cur_valid = outcome.lazy_lower.unwrap_or(DEFAULT_LOWER)
                        > DEFAULT_LOWER + EPSILON
                        && lower_clean(
                            outcome,
                            outcome.lazy_lower_faint_mask,
                            outcome.lazy_lower_used_drain,
                        );
                    let eff_cur = if cur_valid {
                        outcome.lazy_lower.unwrap_or(DEFAULT_LOWER)
                    } else {
                        DEFAULT_LOWER
                    };
                    if lower.0 > eff_cur + EPSILON {
                        outcome.lazy_lower = Some(lower.0);
                        outcome.lazy_lower_depth = lower.1;
                        outcome.lazy_lower_faint_mask = lower.2;
                        outcome.lazy_lower_used_drain = lower.3;
                        outcome.lazy_lower_pp_domain = lower.4;
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            }
        }
        _ => {
            let owns = outcome.has_lazy_corner(false);
            match wake.upper {
                Some(upper) if owns && upper_clean(outcome, upper.2, upper.3) => {
                    let cur_valid = outcome.lazy_upper.unwrap_or(DEFAULT_UPPER)
                        < DEFAULT_UPPER - EPSILON
                        && upper_clean(
                            outcome,
                            outcome.lazy_upper_faint_mask,
                            outcome.lazy_upper_used_drain,
                        );
                    let eff_cur = if cur_valid {
                        outcome.lazy_upper.unwrap_or(DEFAULT_UPPER)
                    } else {
                        DEFAULT_UPPER
                    };
                    if upper.0 < eff_cur - EPSILON {
                        outcome.lazy_upper = Some(upper.0);
                        outcome.lazy_upper_depth = upper.1;
                        outcome.lazy_upper_faint_mask = upper.2;
                        outcome.lazy_upper_used_drain = upper.3;
                        outcome.lazy_upper_pp_domain = upper.4;
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            }
        }
    };
    if hit {
        matrix.mark_group_dirty(wake.group_id);
    }
    hit
}

/// Applies lazy bound updates to parent matrices, coalescing by parent.
pub fn apply_lazy_wakes(
    arena: &ChunkedArena,
    wakes: &[LazyWakeEvent],
    dirty_parents: &mut Vec<NodeId>,
) -> u64 {
    if wakes.is_empty() {
        return 0;
    }
    if wakes.len() == 1 {
        let wake = &wakes[0];
        let Some(parent) = arena.try_get(wake.parent) else {
            return 0;
        };
        let Some(lock) = parent.matrix.get() else {
            return 0;
        };
        let hit = {
            let mut matrix = lock.write().unwrap_or_else(|e| e.into_inner());
            apply_one_lazy_locked(&mut matrix, wake)
        };
        if hit {
            parent.mark_dirty();
            dirty_parents.push(wake.parent);
            return 1;
        }
        return 0;
    }
    let mut order: SmallVec<[usize; 32]> = (0..wakes.len()).collect();
    if order.len() > 2 {
        order.sort_unstable_by_key(|&i| wakes[i].parent);
    }
    let mut applied = 0u64;
    let mut pos = 0;
    while pos < order.len() {
        let parent_id = wakes[order[pos]].parent;
        let mut end = pos + 1;
        while end < order.len() && wakes[order[end]].parent == parent_id {
            end += 1;
        }
        if let Some(parent) = arena.try_get(parent_id) {
            if let Some(lock) = parent.matrix.get() {
                let mut parent_hits = 0u64;
                {
                    let mut matrix = lock.write().unwrap_or_else(|e| e.into_inner());
                    for &idx in &order[pos..end] {
                        if apply_one_lazy_locked(&mut matrix, &wakes[idx]) {
                            parent_hits += 1;
                        }
                    }
                }
                if parent_hits > 0 {
                    applied += parent_hits;
                    parent.mark_dirty();
                    dirty_parents.push(parent_id);
                }
            }
        }
        pos = end;
    }
    applied
}

// Pin the box under a read lock, compare its canonical state with no matrix
// lock held, then require the same UID, box and unresolved side at publication.
struct Attachment {
    wake: ExactWakeEvent,
    corner: Option<(u32, Arc<MonotoneBoxData>)>,
}

impl Attachment {
    fn read(matrix: &NodeMatrix, wake: ExactWakeEvent) -> Option<Self> {
        let corner = match wake.kind {
            0 => None,
            1 | 2 => {
                let outs = matrix
                    .groups
                    .get(wake.group_id as usize)?
                    .outcomes
                    .as_ref()?;
                let outcome = &outs[outcome_index(outs, wake.outcome_idx)?];
                if !outcome.has_lazy_corner(wake.kind == 1) {
                    return None;
                }
                Some((outcome.uid, outcome.box_data.clone()?))
            }
            _ => return None,
        };
        Some(Self { wake, corner })
    }

    fn matches_target(&self, ctx: &StaticContext, arena: &ChunkedArena) -> bool {
        let Some((_, data)) = &self.corner else {
            return true;
        };
        let Some(target) = arena.try_get(self.wake.target) else {
            return false;
        };
        data.canonical_corner(ctx, self.wake.kind == 1)
            .is_some_and(|state| state == target.state)
    }
}

fn apply_one_exact_locked(
    arena: &ChunkedArena,
    matrix: &mut NodeMatrix,
    attachment: &Attachment,
) -> bool {
    let wake = &attachment.wake;
    let Some(outcome) = matrix
        .groups
        .get_mut(wake.group_id as usize)
        .and_then(|group| group.outcomes.as_mut())
        .and_then(|outs| find_outcome_mut(outs, wake.outcome_idx))
    else {
        return false;
    };
    if let Some((uid, data)) = &attachment.corner {
        let lower = wake.kind == 1;
        if outcome.uid != *uid
            || !outcome.has_lazy_corner(lower)
            || !outcome
                .box_data
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(data, current))
        {
            return false;
        }
        crate::solver::backup::box_side(arena, outcome, usize::from(!lower));
        if lower {
            outcome.child = Some(wake.target);
        } else {
            outcome.upper_child = Some(wake.target);
        }
    } else {
        let Some(target) = arena.try_get(wake.target) else {
            return false;
        };
        if outcome.child.is_some() || outcome.lazy_snapshot.as_deref() != Some(&target.state) {
            return false;
        }
        outcome.child = Some(wake.target);
        outcome.lazy_snapshot = None;
        let group = matrix.group_mut(wake.group_id);
        if group.backing_bytes != 0 {
            let bytes =
                crate::solver::memory_budget::backing_bytes(group.outcomes.as_ref().unwrap());
            arena.memory.resize(group.backing_bytes, bytes);
            group.backing_bytes = bytes;
        }
    }
    matrix.mark_group_dirty(wake.group_id);
    true
}

/// Attaches interned nodes to lazy outcomes, coalescing by parent.
pub fn apply_exact_wakes(
    ctx: &StaticContext,
    arena: &ChunkedArena,
    wakes: &[ExactWakeEvent],
    dirty_parents: &mut Vec<NodeId>,
) -> u64 {
    let mut order: SmallVec<[_; 16]> = wakes.iter().copied().collect();
    if order.len() > 2 {
        order.sort_unstable_by_key(|w| w.parent);
    }
    let mut applied = 0;
    for batch in order.chunk_by(|a, b| a.parent == b.parent) {
        let id = batch[0].parent;
        let Some(parent) = arena.try_get(id) else {
            continue;
        };
        let Some(lock) = parent.matrix.get() else {
            continue;
        };
        let mut pending: SmallVec<[Attachment; 8]> = if batch.iter().all(|w| w.kind == 0) {
            batch
                .iter()
                .map(|&wake| Attachment { wake, corner: None })
                .collect()
        } else {
            let matrix = lock.read().unwrap_or_else(|e| e.into_inner());
            batch
                .iter()
                .filter_map(|&wake| Attachment::read(&matrix, wake))
                .collect()
        };
        pending.retain(|a| a.matches_target(ctx, arena));
        if pending.is_empty() {
            continue;
        }
        {
            let mut matrix = lock.write().unwrap_or_else(|e| e.into_inner());
            pending.retain(|a| apply_one_exact_locked(arena, &mut matrix, a));
        }
        if !pending.is_empty() {
            for a in &pending {
                arena.get(a.wake.target).link_parent(id, a.wake.group_id);
            }
            // A backup between attachment and linking may have consumed
            // the dirty bit before an intervening child update became visible.
            let mut matrix = lock.write().unwrap_or_else(|e| e.into_inner());
            for a in &pending {
                matrix.mark_group_dirty(a.wake.group_id);
            }
            applied += pending.len() as u64;
            parent.mark_dirty();
            dirty_parents.push(id);
        }
    }
    applied
}

#[test]
fn pending_corner_requires_the_same_box_uid_and_open_side() {
    use super::tests::support::{arena_of, state, test_ctx};
    use crate::solver::signatures::{
        box_outcome::make_box_or_singleton, AxisMonoMode, MultiHpAxis, SolverTransitionOutcome,
    };
    use crate::state::HpEntry;
    let ctx = test_ctx();
    let target = state(90, [16; 4]);
    let arena = arena_of(&[state(100, [16; 4]), target.clone()]);
    let entries = [90, 95]
        .into_iter()
        .map(|hp| HpEntry { hp, prob: 0.5 })
        .collect();
    let axis = MultiHpAxis::new(0, 0, entries, AxisMonoMode::Unconditional, false, false);
    let SolverTransitionOutcome::MonotoneBox(data) =
        make_box_or_singleton(&ctx, 0, &target.into(), 1.0, vec![axis])
    else {
        unreachable!()
    };
    let mut o = BoundedOutcome::monotone_box(data.clone());
    o.uid = 17;
    assert!(!o.has_corner(true));
    o.lazy_lower = Some(-1.0);
    let mut matrix = NodeMatrix::new(1, 1);
    let group_id = matrix.get_or_create_group(0, 0).0;
    let wake = ExactWakeEvent {
        parent: NodeId(0),
        group_id,
        outcome_idx: o.uid,
        kind: 1,
        target: NodeId(1),
    };
    matrix.group_mut(group_id).outcomes = Some(vec![o.clone()]);
    let lock = std::sync::RwLock::new(matrix);
    let pending = Attachment::read(&lock.read().unwrap(), wake).unwrap();
    assert!(pending.matches_target(&ctx, &arena));
    // Force each possible write between validation and publication.
    let mut replacements = [o.clone(), o.clone(), o.clone(), o.clone()];
    replacements[0].uid += 1;
    replacements[1].box_data = Some(Arc::new((*data).clone()));
    replacements[2].lazy_lower = None;
    replacements[2].lazy_upper = Some(1.0);
    replacements[3].child = Some(NodeId(0));
    for replacement in replacements {
        std::thread::scope(|scope| {
            scope.spawn(|| {
                lock.write().unwrap().group_mut(group_id).outcomes = Some(vec![replacement])
            });
        });
        let mut matrix = lock.write().unwrap();
        assert!(!apply_one_exact_locked(&arena, &mut matrix, &pending));
    }
    let mut matrix = lock.write().unwrap();
    matrix.group_mut(group_id).outcomes = Some(vec![BoundedOutcome::terminal(0.0, 0.0, 0), o]);
    assert!(apply_one_exact_locked(&arena, &mut matrix, &pending));
    assert_eq!(matrix.outcome(group_id, 1).unwrap().child, Some(NodeId(1)));
}
