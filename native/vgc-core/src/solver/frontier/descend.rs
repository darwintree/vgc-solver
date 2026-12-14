//! Per-node frontier planning inside the descent loop.

use rustc_hash::FxHashSet;

use crate::solver::arena::{
    BoundSnapshot, ChunkedArena, NodeId, NodeMatrix, SearchNode, DEFAULT_LOWER, DEFAULT_UPPER,
    EPSILON,
};
use crate::solver::child::{select_for_proof, ChildSelection};
use crate::solver::signatures::SplitTarget;

use super::joint;
use super::policy::{choose_direction, refresh_axis_stats};
use super::scan::{box_live_gap, can_expand_cell, cell_bounds, is_unexpanded, with_scan, Scan};
use super::security;
use super::{Candidate, FrontierAction, FrontierConfig, FrontierScratch, Next, SelectionPolicy};
use crate::solver::arena::storage::CellRead;

#[derive(Default)]
pub(super) struct Proof {
    lower: bool,
    prefer_knockouts: bool,
}

/// Plans the next step for one initialized node. The matrix lock is dropped
/// before returning, so the caller may safely move to another node.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_node(
    arena: &ChunkedArena,
    cur: &SearchNode,
    cur_id: NodeId,
    root_id: NodeId,
    root_bound: BoundSnapshot,
    config: &FrontierConfig,
    scratch: &mut FrontierScratch,
    proof: &mut Proof,
    path_out: &mut Vec<(NodeId, usize, usize)>,
) -> Option<Next> {
    let min_gap = config.min_gap;
    let guard = cur.matrix.get_or_init(|| {
        std::sync::RwLock::new(NodeMatrix::for_node(
            cur.actions1.get().map_or(0, |a| a.len()),
            cur.actions2.get().map_or(0, |a| a.len()),
            cur_id == root_id,
        ))
    });
    let mut matrix = guard.read().unwrap_or_else(|e| e.into_inner());
    if cur.is_dirty() {
        if !matrix.dirty_groups.is_empty() || matrix.full_refresh_needed {
            return Some(Next::Action(FrontierAction::RefreshOnly { node: cur_id }));
        }
        drop(matrix);
        {
            let mut w = guard.write().unwrap_or_else(|e| e.into_inner());
            if !w.dirty_groups.is_empty() || w.full_refresh_needed {
                return Some(Next::Action(FrontierAction::RefreshOnly { node: cur_id }));
            }
            if cur.take_dirty() {
                refresh_axis_stats(&mut w);
            }
        }
        matrix = guard.read().unwrap_or_else(|e| e.into_inner());
    }
    if matrix.m == 0 || matrix.n == 0 {
        return None;
    }

    let is_large = matrix.m * matrix.n > 25;
    let conc = if config.virtual_loss {
        cur.concurrency.get()
    } else {
        None
    };
    let at_root = cur_id == root_id;
    if at_root {
        // With reserves on both sides, a greedy rollout is a poor axis
        // selector. Unless it already points to an extreme, try to simplify
        // the next turn before refining a large HP distribution.
        proof.prefer_knockouts = matrix.m * matrix.n >= 4096
            && matrix
                .prior
                .as_ref()
                .is_none_or(|p| !p.guide_axes && p.value.abs() < 0.75);
    }
    let bound = cur.bound.read();
    let node_policy = match config.selection_policy {
        SelectionPolicy::Auto if security::probe_pure(config, &matrix, bound, is_large) => {
            if at_root {
                scratch.auto_joint = false;
            }
            SelectionPolicy::Security
        }
        SelectionPolicy::Auto if at_root => {
            super::selection_policy_for_root(config, &matrix, root_bound, scratch)
        }
        SelectionPolicy::Auto
            if is_large || (scratch.auto_joint && !config.root_is_large_matrix) =>
        {
            local_policy(&matrix)
        }
        SelectionPolicy::Auto if scratch.auto_joint => SelectionPolicy::Joint,
        SelectionPolicy::Auto => SelectionPolicy::Security,
        explicit => explicit,
    };
    if at_root
        && (node_policy == SelectionPolicy::Security
            || config.selection_policy == SelectionPolicy::Auto)
    {
        scratch.begin_turn();
        proof.lower = choose_direction(config, &matrix, bound, scratch);
    }
    let step_lower = if !at_root && is_large && node_policy == SelectionPolicy::Security {
        super::policy::local_direction(&matrix, bound, proof.lower)
    } else {
        proof.lower
    };
    let cand = if node_policy == SelectionPolicy::Security {
        security::choose(
            arena, config, &matrix, conc, step_lower, scratch, bound, at_root,
        )
        .or_else(|| joint::choose(arena, config, &matrix, conc, scratch))
    } else {
        joint::choose(arena, config, &matrix, conc, scratch)
    };
    let Some(cand) = cand else {
        if bound.width() > min_gap {
            // Every cell returned `can_expand_cell == false` while this node's
            // bound is still wide: check for stale cached groups whose children
            // were already solved concurrently, and refresh them directly.
            let empty = FxHashSet::default();
            let stale: smallvec::SmallVec<[crate::solver::arena::CellGroupId; 8]> = matrix
                .groups
                .iter()
                .enumerate()
                .filter_map(|(gid, g)| {
                    let outcomes = g.outcomes.as_ref()?;
                    let threshold = (outcomes.len() as f64 + 1.0) * 1e-8;
                    let c = g.coords.first()?;
                    (g.upper - g.lower > threshold
                        && !can_expand_cell(
                            arena,
                            &matrix,
                            c.i as usize,
                            c.j as usize,
                            &empty,
                            min_gap,
                        ))
                    .then_some(gid as crate::solver::arena::CellGroupId)
                })
                .collect();
            if !stale.is_empty() {
                drop(matrix);
                let mut w = guard.write().unwrap_or_else(|e| e.into_inner());
                for gid in stale {
                    w.mark_group_dirty(gid);
                }
                cur.mark_dirty();
                return Some(Next::Action(FrontierAction::RefreshOnly { node: cur_id }));
            }
        }
        if !at_root {
            if let Some(&(parent, pi, pj)) = path_out.last() {
                if cur.bound.read().width() <= min_gap || arena.get(parent).is_dirty() {
                    return Some(Next::Action(FrontierAction::RefreshCell {
                        node: parent,
                        i: pi,
                        j: pj,
                    }));
                }
            }
        }
        return None;
    };
    if cand.gap <= min_gap {
        return None;
    }

    let gid = matrix.group_id(cand.i, cand.j);
    if is_unexpanded(&matrix, cand.i, cand.j) {
        path_out.push((cur_id, cand.i, cand.j));
        return Some(Next::Action(FrontierAction::ExpandCell {
            node: cur_id,
            i: cand.i,
            j: cand.j,
            group_id: gid,
        }));
    }
    let gid = gid?;

    if is_large && node_policy == SelectionPolicy::Security {
        security::note_stall(&matrix, cand.i, cand.j, step_lower);
    }
    let fully_unknown = {
        let (lo, hi) = cell_bounds(&matrix, cand.i, cand.j);
        lo <= DEFAULT_LOWER + EPSILON && hi >= DEFAULT_UPPER - EPSILON
    };
    if fully_unknown {
        if is_large {
            security::note_probe(&matrix, cand.i, cand.j);
            if scratch.child_scratch.path.len() >= 6 {
                let row = node_policy == SelectionPolicy::Security && step_lower;
                let count = if row { matrix.n } else { matrix.m };
                let sibling = with_scan!(&matrix, |scan| (0..count).find_map(|k| {
                    let (i, j) = if row { (cand.i, k) } else { (k, cand.j) };
                    if !scan.is_unexpanded(i, j) {
                        return None;
                    }
                    let (lo, hi) = scan.bounds(i, j);
                    (hi - lo > min_gap).then_some((i, j))
                }));
                if let Some((i, j)) = sibling {
                    path_out.push((cur_id, i, j));
                    return Some(Next::Action(FrontierAction::ExpandCell {
                        node: cur_id,
                        i,
                        j,
                        group_id: matrix.group_id(i, j),
                    }));
                }
            }
        } else {
            let (row_strat, col_strat) = joint::node_strategies(config, &matrix, scratch);
            if let Some(sibling) = with_scan!(&matrix, |scan| small_matrix_sibling(
                &scan,
                cand,
                node_policy,
                step_lower,
                row_strat,
                col_strat,
                min_gap,
            )) {
                path_out.push((cur_id, sibling.i, sibling.j));
                return Some(Next::Action(FrontierAction::ExpandCell {
                    node: cur_id,
                    i: sibling.i,
                    j: sibling.j,
                    group_id: None,
                }));
            }
        }
    }

    let prefer_lower = if node_policy == SelectionPolicy::Security {
        step_lower
    } else {
        let turn = scratch.mono_corner_turn;
        scratch.mono_corner_turn = turn.wrapping_add(1);
        let at_upper = bound.upper >= DEFAULT_UPPER - EPSILON;
        let at_lower = bound.lower <= DEFAULT_LOWER + EPSILON;
        let near_closed = bound.width() <= 0.25;
        if at_upper && !at_lower {
            if near_closed {
                turn & 15 != 0
            } else {
                turn & 3 != 0
            }
        } else if at_lower && !at_upper {
            if near_closed {
                turn & 15 == 0
            } else {
                turn & 3 == 0
            }
        } else {
            turn & 1 == 0
        }
    };
    scratch.child_scratch.limit_reached = arena.len() >= config.max_nodes;
    let selection = select_for_proof(
        arena,
        cur,
        &matrix,
        gid,
        prefer_lower,
        proof.prefer_knockouts,
        min_gap,
        &mut scratch.child_scratch,
    );
    path_out.push((cur_id, cand.i, cand.j));
    match selection {
        ChildSelection::RefreshOnly { .. } => {
            Some(Next::Action(FrontierAction::RefreshOnly { node: cur_id }))
        }
        ChildSelection::Split { outcome_idx, .. } => {
            let split_target = if prefer_lower {
                SplitTarget::Lower
            } else {
                SplitTarget::Upper
            };
            Some(Next::Action(FrontierAction::SplitOutcome {
                node: cur_id,
                group_id: gid,
                outcome_idx,
                outcome_uid: matrix.outcome(gid, outcome_idx)?.uid,
                target: split_target,
            }))
        }
        ChildSelection::MaterializeLazy {
            outcome_idx, kind, ..
        } => Some(Next::Action(FrontierAction::MaterializeLazy {
            node: cur_id,
            group_id: gid,
            outcome_idx,
            outcome_uid: matrix.outcome(gid, outcome_idx)?.uid,
            kind,
        })),
        ChildSelection::Child { node_id, .. } => Some(Next::Descend(node_id)),
        ChildSelection::None { .. } => {
            let empty = FxHashSet::default();
            if !scratch.child_scratch.limit_reached
                && !can_expand_cell(arena, &matrix, cand.i, cand.j, &empty, min_gap)
            {
                return Some(Next::Action(FrontierAction::RefreshCell {
                    node: cur_id,
                    i: cand.i,
                    j: cand.j,
                }));
            }
            None
        }
    }
}

fn local_policy(matrix: &NodeMatrix) -> SelectionPolicy {
    let mixed_eps = 1e-3;
    let (Some(lower), Some(upper)) = (&matrix.lower_solution, &matrix.upper_solution) else {
        return SelectionPolicy::Security;
    };
    if lower.value > matrix.best_pure_row_floor + mixed_eps
        || upper.value < matrix.best_pure_col_ceil - mixed_eps
    {
        SelectionPolicy::Joint
    } else {
        SelectionPolicy::Security
    }
}

fn small_matrix_sibling(
    scan: &Scan<impl CellRead>,
    chosen: Candidate,
    policy: SelectionPolicy,
    step_lower: bool,
    row_strategy: Option<&[f64]>,
    col_strategy: Option<&[f64]>,
    min_gap: f64,
) -> Option<Candidate> {
    let matrix = scan.matrix;
    let prefer_row = policy == SelectionPolicy::Security && step_lower;
    let mut best: Option<(Candidate, u8, f64)> = None;
    for i in 0..matrix.m {
        let rw = row_strategy.and_then(|s| s.get(i)).copied().unwrap_or(0.0);
        for j in 0..matrix.n {
            if !scan.is_unexpanded(i, j) {
                continue;
            }
            let (lo, hi) = scan.bounds(i, j);
            let gap = hi - lo;
            if gap <= min_gap {
                continue;
            }
            let priority = if prefer_row {
                if i == chosen.i {
                    0
                } else if j == chosen.j {
                    1
                } else {
                    2
                }
            } else if j == chosen.j {
                0
            } else if i == chosen.i {
                1
            } else {
                2
            };
            let cw = col_strategy.and_then(|s| s.get(j)).copied().unwrap_or(0.0);
            let score = rw * cw;
            let candidate = Candidate { i, j, score, gap };
            let better = match best {
                None => true,
                Some((ref cur, cur_priority, cur_score)) => {
                    priority < cur_priority
                        || (priority == cur_priority
                            && (score > cur_score + EPSILON
                                || ((score - cur_score).abs() <= EPSILON
                                    && gap > cur.gap + EPSILON)))
                }
            };
            if better {
                best = Some((candidate, priority, score));
            }
        }
    }
    best.map(|(c, _, _)| c)
}

/// Conservative graph scan used when both selectors stall.
pub(crate) fn find_any_frontier(
    arena: &ChunkedArena,
    root_id: NodeId,
    min_gap: f64,
    path: &mut Vec<(NodeId, usize, usize)>,
) -> Option<FrontierAction> {
    path.clear();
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
        if bound.upper - bound.lower <= min_gap {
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
            min_gap,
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
    min_gap: f64,
    path: &mut Vec<(NodeId, usize, usize)>,
    stack: &mut Vec<NodeId>,
    deferred_split: &mut Option<DeferredSplit>,
) -> Option<FrontierAction> {
    let matrix = scan.matrix;
    for i in 0..matrix.m {
        for j in 0..matrix.n {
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
