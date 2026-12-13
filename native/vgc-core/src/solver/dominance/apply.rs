//! Post-lock application of dominance wake events.
//!
//! These helpers run after every dominance shard lock is released. Each one
//! takes `SearchNode.matrix` once per event, never `SearchNode.parents` while
//! that lock is held, and links a materialized child only after dropping the
//! matrix lock.

use crate::solver::arena::{
    cell::BoundedOutcome, ChunkedArena, NodeId, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON,
};

use super::{ExactWakeEvent, LazyWakeEvent};

fn apply_lower(
    outcome: &mut BoundedOutcome,
    (val, depth, mask, drain): (f64, u16, u16, bool),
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
    true
}

fn apply_upper(
    outcome: &mut BoundedOutcome,
    (val, depth, mask, drain): (f64, u16, u16, bool),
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
    true
}

fn lower_clean(outcome: &BoundedOutcome, mask: u16, drain: bool) -> bool {
    let req = outcome.lower_req_no_faint_mask;
    (req == 0 || (mask & req) == 0) && (!outcome.lower_req_no_drain || !drain)
}

fn upper_clean(outcome: &BoundedOutcome, mask: u16, drain: bool) -> bool {
    let req = outcome.upper_req_no_faint_mask;
    (req == 0 || (mask & req) == 0) && (!outcome.upper_req_no_drain || !drain)
}

fn find_outcome_mut(
    outcomes: &mut [BoundedOutcome],
    outcome_id: u32,
) -> Option<&mut BoundedOutcome> {
    if outcomes.iter().any(|o| o.uid != 0) {
        outcomes.iter_mut().find(|o| o.uid == outcome_id)
    } else {
        outcomes.get_mut(outcome_id as usize)
    }
}

/// Applies lazy bound updates to parent matrices. Returns the applied count.
pub fn apply_lazy_wakes(
    arena: &ChunkedArena,
    wakes: &[LazyWakeEvent],
    dirty_parents: &mut Vec<NodeId>,
) -> u64 {
    let mut applied = 0u64;
    for wake in wakes {
        let Some(parent) = arena.try_get(wake.parent) else {
            continue;
        };
        let Some(lock) = parent.matrix.get() else {
            continue;
        };
        let hit = {
            let mut matrix = lock.write().unwrap_or_else(|e| e.into_inner());
            let Some(outcome) = matrix
                .groups
                .get_mut(wake.group_id as usize)
                .and_then(|group| group.outcomes.as_mut())
                .and_then(|outs| find_outcome_mut(outs, wake.outcome_idx))
            else {
                continue;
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
                    let owns = outcome.child.is_none() && outcome.lazy_lower_snapshot.is_some();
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
                                true
                            } else {
                                false
                            }
                        }
                        _ => false,
                    }
                }
                _ => {
                    let owns =
                        outcome.upper_child.is_none() && outcome.lazy_upper_snapshot.is_some();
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
        };
        if hit {
            applied += 1;
            parent.mark_dirty();
            dirty_parents.push(wake.parent);
        }
    }
    applied
}

/// Attaches interned nodes to lazy outcomes. Returns the attached count.
pub fn apply_exact_wakes(
    arena: &ChunkedArena,
    wakes: &[ExactWakeEvent],
    dirty_parents: &mut Vec<NodeId>,
) -> u64 {
    let mut applied = 0u64;
    for wake in wakes {
        let Some(parent) = arena.try_get(wake.parent) else {
            continue;
        };
        let Some(lock) = parent.matrix.get() else {
            continue;
        };
        let Some(target_node) = arena.try_get(wake.target) else {
            continue;
        };
        let attached = {
            let mut matrix = lock.write().unwrap_or_else(|e| e.into_inner());
            let Some(outcome) = matrix
                .groups
                .get_mut(wake.group_id as usize)
                .and_then(|group| group.outcomes.as_mut())
                .and_then(|outs| find_outcome_mut(outs, wake.outcome_idx))
            else {
                continue;
            };
            let attached = match wake.kind {
                0 if outcome.child.is_none()
                    && outcome
                        .lazy_snapshot
                        .as_deref()
                        .is_some_and(|st| *st == target_node.state) =>
                {
                    outcome.child = Some(wake.target);
                    outcome.lazy_snapshot = None;
                    true
                }
                1 if outcome.child.is_none()
                    && outcome
                        .lazy_lower_snapshot
                        .as_deref()
                        .is_some_and(|st| *st == target_node.state) =>
                {
                    crate::solver::backup::box_side(arena, outcome, 0);
                    outcome.child = Some(wake.target);
                    outcome.lazy_lower_snapshot = None;
                    true
                }
                2 if outcome.upper_child.is_none()
                    && outcome
                        .lazy_upper_snapshot
                        .as_deref()
                        .is_some_and(|st| *st == target_node.state) =>
                {
                    crate::solver::backup::box_side(arena, outcome, 1);
                    outcome.upper_child = Some(wake.target);
                    outcome.lazy_upper_snapshot = None;
                    true
                }
                _ => false,
            };
            if attached {
                matrix.mark_group_dirty(wake.group_id);
            }
            attached
        };
        if attached {
            // Matrix lock dropped: linking now avoids nesting matrix and parents locks.
            if let Some(target) = arena.try_get(wake.target) {
                target.link_parent(wake.parent, wake.group_id);
            }
            applied += 1;
            parent.mark_dirty();
            dirty_parents.push(wake.parent);
        }
    }
    applied
}
