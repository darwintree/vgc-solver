//! Per-node frontier planning inside the descent loop.

use rustc_hash::FxHashSet;

use crate::solver::arena::{
    BoundSnapshot, ChunkedArena, NodeId, NodeMatrix, SearchNode, DEFAULT_LOWER, DEFAULT_UPPER,
    EPSILON,
};
use crate::solver::child::{select_cell_child, ChildSelection};

use super::joint;
use super::policy::{choose_direction, refresh_axis_stats};
use super::scan::{box_live_gap, cell_bounds, is_unexpanded};
use super::security;
use super::{Candidate, FrontierAction, FrontierConfig, FrontierScratch, Next, SelectionPolicy};

/// Plans the next step for one initialized node. The matrix lock is dropped
/// before returning, so the caller may safely move to another node.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_node(
    arena: &ChunkedArena,
    cur: &SearchNode,
    cur_id: NodeId,
    root_id: NodeId,
    root_bound: BoundSnapshot,
    config: &FrontierConfig,
    scratch: &mut FrontierScratch,
    lower_proof: &mut bool,
    direction_chosen: &mut bool,
    path_out: &mut Vec<(NodeId, usize, usize)>,
) -> Option<Next> {
    let guard = cur.matrix.get_or_init(|| {
        std::sync::Mutex::new(NodeMatrix::new(
            cur.actions1.get().map_or(0, |a| a.len()),
            cur.actions2.get().map_or(0, |a| a.len()),
        ))
    });
    let mut matrix = guard.lock().unwrap_or_else(|e| e.into_inner());
    if cur.is_dirty() {
        if !matrix.dirty_groups.is_empty() || matrix.full_refresh_needed {
            return Some(Next::Action(FrontierAction::RefreshOnly { node: cur_id }));
        }
        if cur.take_dirty() {
            refresh_axis_stats(&mut matrix);
        }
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
    let node_policy = if config.selection_policy == SelectionPolicy::Auto {
        if cur_id == root_id {
            super::selection_policy_for_root(config, &matrix, root_bound, scratch)
        } else {
            local_policy(&matrix, is_large)
        }
    } else {
        config.selection_policy
    };
    if node_policy == SelectionPolicy::Security && !*direction_chosen {
        *lower_proof = choose_direction(config, &matrix, root_id, cur_id, root_bound, scratch);
        *direction_chosen = true;
    }
    let step_lower = *lower_proof;
    let mut chosen = if node_policy == SelectionPolicy::Security {
        security::choose(arena, config, &matrix, conc, step_lower, scratch)
    } else {
        joint::choose(arena, config, &matrix, conc, scratch)
    };
    if chosen.is_none() {
        chosen = joint::choose(arena, config, &matrix, conc, scratch);
    }
    let cand = chosen?;
    if cand.gap <= 1e-9 {
        return None;
    }

    let Some(gid) = matrix.group_id(cand.i, cand.j) else {
        if is_large {
            security::note_probe(&mut matrix, cand.i, cand.j, step_lower);
        }
        path_out.push((cur_id, cand.i, cand.j));
        return Some(Next::Action(FrontierAction::ExpandCell {
            node: cur_id,
            i: cand.i,
            j: cand.j,
            group_id: None,
        }));
    };

    if is_large && node_policy == SelectionPolicy::Security {
        security::note_stall(&mut matrix, cand.i, cand.j, step_lower);
    }
    let fully_unknown = {
        let (lo, hi) = cell_bounds(&matrix, cand.i, cand.j);
        lo <= DEFAULT_LOWER + EPSILON && hi >= DEFAULT_UPPER - EPSILON
    };
    if fully_unknown {
        if is_large {
            security::note_probe(&mut matrix, cand.i, cand.j, step_lower);
        } else {
            let (row_strat, col_strat) = joint::node_strategies(config, &matrix, scratch);
            if let Some(sibling) =
                small_matrix_sibling(&matrix, cand, node_policy, step_lower, row_strat, col_strat)
            {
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
        turn & 1 == 0
    };
    scratch.child_scratch.path = scratch.visited.clone();
    let need_lower = node_policy != SelectionPolicy::Security || step_lower;
    let need_upper = node_policy != SelectionPolicy::Security || !step_lower;
    let selection = select_cell_child(
        arena,
        cur,
        &matrix,
        gid,
        need_lower,
        need_upper,
        config.tolerance,
        prefer_lower,
        &mut scratch.child_scratch,
    );
    match selection {
        ChildSelection::RefreshOnly { .. } => {
            Some(Next::Action(FrontierAction::RefreshOnly { node: cur_id }))
        }
        ChildSelection::Split {
            outcome_idx,
            max_single_score,
        } => {
            let group = matrix.group(gid);
            if group.remaining_probability > 0.0
                && 2.0 * group.remaining_probability >= max_single_score
            {
                return Some(Next::Action(FrontierAction::ExpandCell {
                    node: cur_id,
                    i: cand.i,
                    j: cand.j,
                    group_id: Some(gid),
                }));
            }
            Some(Next::Action(FrontierAction::SplitOutcome {
                node: cur_id,
                group_id: gid,
                outcome_idx,
            }))
        }
        ChildSelection::MaterializeLazy {
            outcome_idx, kind, ..
        } => Some(Next::Action(FrontierAction::MaterializeLazy {
            node: cur_id,
            group_id: gid,
            outcome_idx,
            kind,
        })),
        ChildSelection::Child { node_id, .. } => {
            if matrix.group(gid).remaining_probability > 0.0 {
                return Some(Next::Action(FrontierAction::ExpandCell {
                    node: cur_id,
                    i: cand.i,
                    j: cand.j,
                    group_id: Some(gid),
                }));
            }
            path_out.push((cur_id, cand.i, cand.j));
            Some(Next::Descend(node_id))
        }
        ChildSelection::None { .. } => None,
    }
}

fn local_policy(matrix: &NodeMatrix, is_large: bool) -> SelectionPolicy {
    let mixed_eps = if is_large { 1e-3 } else { 1e-9 };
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
    matrix: &NodeMatrix,
    chosen: Candidate,
    policy: SelectionPolicy,
    step_lower: bool,
    row_strategy: Option<&[f64]>,
    col_strategy: Option<&[f64]>,
) -> Option<Candidate> {
    let prefer_row = policy == SelectionPolicy::Security && step_lower;
    let mut best: Option<(Candidate, u8, f64)> = None;
    for i in 0..matrix.m {
        let rw = row_strategy.and_then(|s| s.get(i)).copied().unwrap_or(0.0);
        for j in 0..matrix.n {
            if !is_unexpanded(matrix, i, j) {
                continue;
            }
            let (lo, hi) = cell_bounds(matrix, i, j);
            let gap = hi - lo;
            if gap <= 1e-9 {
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
    _config: &FrontierConfig,
    _scratch: &mut FrontierScratch,
) -> Option<FrontierAction> {
    let mut stack = vec![root_id];
    let mut seen: FxHashSet<NodeId> = FxHashSet::default();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        let node = arena.get(id);
        if node.terminal.is_some() {
            continue;
        }
        let bound = node.bound.read();
        if bound.upper - bound.lower <= 1e-9 {
            continue;
        }
        if !node.is_initialized() {
            return Some(FrontierAction::Initialize { node: id });
        }
        let guard = node.matrix.get_or_init(|| {
            std::sync::Mutex::new(NodeMatrix::new(
                node.actions1.get().map_or(0, |a| a.len()),
                node.actions2.get().map_or(0, |a| a.len()),
            ))
        });
        let matrix = guard.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..matrix.m {
            for j in 0..matrix.n {
                let (lo, hi) = cell_bounds(&matrix, i, j);
                if hi - lo <= 1e-9 {
                    continue;
                }
                let Some(gid) = matrix.group_id(i, j) else {
                    return Some(FrontierAction::ExpandCell {
                        node: id,
                        i,
                        j,
                        group_id: None,
                    });
                };
                let group = matrix.group(gid);
                let Some(outcomes) = group.outcomes.as_ref() else {
                    return Some(FrontierAction::ExpandCell {
                        node: id,
                        i,
                        j,
                        group_id: Some(gid),
                    });
                };
                if group.remaining_probability > 0.0 {
                    return Some(FrontierAction::ExpandCell {
                        node: id,
                        i,
                        j,
                        group_id: Some(gid),
                    });
                }
                for (k, outcome) in outcomes.iter().enumerate() {
                    if outcome.utility.is_some() {
                        continue;
                    }
                    if outcome.box_data.is_some() {
                        if box_live_gap(arena, outcome) <= 1e-9 {
                            continue;
                        }
                        if outcome.child.is_none() && outcome.lazy_lower_snapshot.is_some() {
                            return Some(FrontierAction::MaterializeLazy {
                                node: id,
                                group_id: gid,
                                outcome_idx: k,
                                kind: 1,
                            });
                        }
                        if outcome.upper_child.is_none() && outcome.lazy_upper_snapshot.is_some() {
                            return Some(FrontierAction::MaterializeLazy {
                                node: id,
                                group_id: gid,
                                outcome_idx: k,
                                kind: 2,
                            });
                        }
                        if outcome.box_data.as_ref().is_some_and(|b| {
                            b.tail.is_some() || b.axes.iter().any(|a| a.entries.len() > 1)
                        }) {
                            return Some(FrontierAction::SplitOutcome {
                                node: id,
                                group_id: gid,
                                outcome_idx: k,
                            });
                        }
                        if let Some(child) = outcome.child {
                            stack.push(child);
                        }
                        if let Some(upper) = outcome.upper_child {
                            stack.push(upper);
                        }
                        continue;
                    }
                    if outcome.child.is_none() && outcome.lazy_snapshot.is_some() {
                        let gap = outcome.lazy_upper.unwrap_or(DEFAULT_UPPER)
                            - outcome.lazy_lower.unwrap_or(DEFAULT_LOWER);
                        if gap <= 1e-9 {
                            continue;
                        }
                        return Some(FrontierAction::MaterializeLazy {
                            node: id,
                            group_id: gid,
                            outcome_idx: k,
                            kind: 0,
                        });
                    }
                    if let Some(child) = outcome.child {
                        stack.push(child);
                    }
                }
            }
        }
    }
    None
}
