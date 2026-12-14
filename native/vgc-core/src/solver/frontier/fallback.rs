use super::scan::{box_live_gap, with_scan, Scan};
use super::{FocusTarget, FrontierAction, FrontierConfig};
use crate::solver::arena::{
    storage::CellRead, ChunkedArena, NodeId, NodeMatrix, DEFAULT_LOWER, DEFAULT_UPPER,
};
use crate::solver::signatures::SplitTarget;
use rustc_hash::FxHashSet;

/// Conservative graph scan used when both selectors stall.
pub(crate) fn find_any_frontier(
    arena: &ChunkedArena,
    root_id: NodeId,
    config: &FrontierConfig,
    path: &mut Vec<(NodeId, usize, usize)>,
) -> Option<FrontierAction> {
    path.clear();
    let min_gap = config.min_gap;
    let mut stack = vec![root_id];
    let mut seen: FxHashSet<NodeId> = FxHashSet::default();
    let mut deferred_split: Option<DeferredSplit> = None;
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        let node = arena.get(id);
        if node.terminal.is_some() {
            continue;
        }
        let bound = node.bound.read();
        let focus = if id == root_id {
            config.focus
        } else {
            FocusTarget::Root
        };
        if focus == FocusTarget::Root && bound.width() <= min_gap {
            continue;
        }
        if !node.is_initialized() {
            return Some(FrontierAction::Initialize { node: id });
        }
        let guard = node.matrix.get_or_init(|| {
            std::sync::RwLock::new(NodeMatrix::for_node(
                node.actions1.get().map_or(0, |a| a.len()),
                node.actions2.get().map_or(0, |a| a.len()),
                id == root_id,
            ))
        });
        let matrix = guard.read().unwrap_or_else(|e| e.into_inner());
        if let Some(action) = with_scan!(&matrix, |scan| scan_node(
            &scan,
            arena,
            id,
            (focus, min_gap),
            path,
            &mut stack,
            &mut deferred_split
        )) {
            return Some(action);
        }
    }
    if let Some((id, i, j, gid, k, outcome_uid)) = deferred_split {
        path.push((id, i, j));
        return Some(FrontierAction::SplitOutcome {
            node: id,
            group_id: gid,
            outcome_idx: k,
            outcome_uid,
            target: SplitTarget::Any,
        });
    }
    None
}

type DeferredSplit = (
    NodeId,
    usize,
    usize,
    crate::solver::arena::CellGroupId,
    usize,
    u32,
);

fn scan_node(
    scan: &Scan<impl CellRead>,
    arena: &ChunkedArena,
    id: NodeId,
    (focus, min_gap): (FocusTarget, f64),
    path: &mut Vec<(NodeId, usize, usize)>,
    stack: &mut Vec<NodeId>,
    deferred_split: &mut Option<DeferredSplit>,
) -> Option<FrontierAction> {
    let matrix = scan.matrix;
    let (rows, cols) = focus.ranges(matrix);
    for i in rows {
        for j in cols.clone() {
            let (lo, hi) = scan.bounds(i, j);
            if hi - lo <= min_gap {
                continue;
            }
            let Some(gid) = scan.group_id(i, j) else {
                path.push((id, i, j));
                return Some(FrontierAction::ExpandCell {
                    node: id,
                    i,
                    j,
                    group_id: None,
                });
            };
            let group = matrix.group(gid);
            let Some(outcomes) = group.outcomes.as_ref() else {
                path.push((id, i, j));
                return Some(FrontierAction::ExpandCell {
                    node: id,
                    i,
                    j,
                    group_id: Some(gid),
                });
            };
            for (k, outcome) in outcomes.iter().enumerate() {
                if outcome.utility.is_some() {
                    continue;
                }
                if outcome.box_data.is_some() {
                    if box_live_gap(arena, outcome) <= min_gap {
                        continue;
                    }
                    if outcome.has_lazy_corner(true) {
                        path.push((id, i, j));
                        return Some(FrontierAction::MaterializeLazy {
                            node: id,
                            group_id: gid,
                            outcome_idx: k,
                            outcome_uid: outcome.uid,
                            kind: 1,
                        });
                    }
                    if outcome.has_lazy_corner(false) {
                        path.push((id, i, j));
                        return Some(FrontierAction::MaterializeLazy {
                            node: id,
                            group_id: gid,
                            outcome_idx: k,
                            outcome_uid: outcome.uid,
                            kind: 2,
                        });
                    }
                    if let Some(child) = outcome.child {
                        if arena.get(child).bound.read().width() > min_gap {
                            stack.push(child);
                        }
                    }
                    if let Some(upper) = outcome.upper_child {
                        if arena.get(upper).bound.read().width() > min_gap {
                            stack.push(upper);
                        }
                    }
                    if deferred_split.is_none()
                        && outcome.box_data.as_ref().is_some_and(|b| {
                            b.tail.is_some() || b.axes.iter().any(|a| a.entries().len() > 1)
                        })
                    {
                        *deferred_split = Some((id, i, j, gid, k, outcome.uid));
                    }
                    continue;
                }
                if outcome.child.is_none() && outcome.lazy_snapshot.is_some() {
                    let gap = outcome.lazy_upper.unwrap_or(DEFAULT_UPPER)
                        - outcome.lazy_lower.unwrap_or(DEFAULT_LOWER);
                    if gap <= min_gap {
                        continue;
                    }
                    path.push((id, i, j));
                    return Some(FrontierAction::MaterializeLazy {
                        node: id,
                        group_id: gid,
                        outcome_idx: k,
                        outcome_uid: outcome.uid,
                        kind: 0,
                    });
                }
                if let Some(child) = outcome.child {
                    stack.push(child);
                }
            }
        }
    }
    None
}
