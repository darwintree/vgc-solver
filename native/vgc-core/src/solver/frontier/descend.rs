//! Per-node frontier planning inside the descent loop.

use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use std::sync::atomic::Ordering;

use crate::solver::arena::{
    BoundSnapshot, ChunkedArena, NodeId, NodeMatrix, SearchNode, DEFAULT_LOWER, DEFAULT_UPPER,
    EPSILON,
};
use crate::solver::child::{select_with_residual, ChildSelection};
use crate::solver::residual::ResidualGoal;
use crate::solver::signatures::SplitTarget;

use super::joint;
use super::policy::{choose_direction, refresh_axis_stats};
use super::scan::{can_expand_cell, cell_bounds, is_unexpanded, with_scan, Scan};
use super::security;
use super::{Candidate, FrontierAction, FrontierConfig, FrontierScratch, Next, SelectionPolicy};
use crate::solver::arena::storage::CellRead;

// A path visits each node at most once. Stage its scheduling charges
// until the whole descent succeeds, including any ordinary suffix.
struct Visit {
    node: NodeId,
    i: usize,
    j: usize,
    local_turn: bool,
    stall_lower: Option<bool>,
    probe: bool,
}

#[derive(Default)]
pub(super) struct Proof {
    pub(super) residual: Option<ResidualGoal>,
    lower: bool,
    prefer_knockouts: bool,
    visits: SmallVec<[Visit; 4]>,
}

impl Proof {
    pub(super) fn new(residual: Option<ResidualGoal>) -> Self {
        Self {
            residual,
            ..Self::default()
        }
    }

    pub(super) fn commit(self, arena: &ChunkedArena) {
        for visit in self.visits {
            let lock = arena.get(visit.node).matrix.get().unwrap();
            let matrix = lock.read().unwrap_or_else(|e| e.into_inner());
            if visit.local_turn {
                matrix.local_visit_turn.fetch_add(1, Ordering::Relaxed);
            }
            if let Some(lower) = visit.stall_lower {
                security::note_stall(&matrix, visit.i, visit.j, lower);
            }
            if visit.probe {
                security::note_probe(&matrix, visit.i, visit.j);
            }
        }
    }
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
    let focused = at_root && config.focus != super::FocusTarget::Root;
    let node_policy = match config.selection_policy {
        _ if focused => SelectionPolicy::Security,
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
    let selected = if focused {
        let (candidate, lower) = super::focus::choose(arena, cur, &matrix, config, scratch)?;
        proof.lower = lower;
        Some(candidate)
    } else {
        None
    };
    // Only a fixed pair already has a cell target. A root goal needs
    // the same full-reply witness allocation as a descendant matrix.
    let guided = proof.residual.take().and_then(|goal| {
        if let Some(pair) = selected {
            return Some((pair, goal));
        }
        if !goal.pending(bound.lower, bound.upper) {
            return None;
        }
        with_scan!(&matrix, |scan| super::residual::choose(
            arena, cur, &scan, config, scratch, goal,
        ))
    });
    let cell_goal = guided.map(|(_, goal)| goal);
    let guided_root = at_root && !focused && cell_goal.is_some();
    let goal_lower = config.lower_target().is_some();
    if at_root && !focused {
        // Only ordinary choices advance the direction counters. Otherwise
        // sampling every eighth turn can always hit the same prior override.
        if goal_lower {
            proof.lower = true;
        } else if let Some(goal) = cell_goal {
            proof.lower = goal.lower();
        } else if node_policy == SelectionPolicy::Security
            || config.selection_policy == SelectionPolicy::Auto
        {
            scratch.begin_turn();
            proof.lower = choose_direction(config, &matrix, bound, scratch);
        }
    }
    let local_turn =
        !goal_lower && !at_root && is_large && node_policy == SelectionPolicy::Security;
    let step_lower = if local_turn {
        let turn = matrix
            .local_visit_turn
            .load(Ordering::Relaxed)
            .wrapping_add(1);
        super::policy::local_direction(&matrix, bound, proof.lower, turn)
    } else {
        proof.lower
    };
    let cand = guided
        .map(|(candidate, _)| candidate)
        .or(selected)
        .or_else(|| {
            if node_policy == SelectionPolicy::Security {
                security::choose(
                    arena, config, &matrix, conc, step_lower, scratch, bound, at_root,
                )
                .or_else(|| joint::choose(arena, config, &matrix, conc, scratch))
            } else {
                joint::choose(arena, config, &matrix, conc, scratch)
            }
        });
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
                    // With a reserve, a wide interval can persist after every
                    // retained leaf closes. Rely on the dirty notifications
                    // handled above for these groups, never width alone.
                    if g.remaining_probability > 0. {
                        return None;
                    }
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
    let unexpanded = is_unexpanded(&matrix, cand.i, cand.j);
    let probe = !focused && !unexpanded && cell_goal.is_none() && {
        let (lo, hi) = cell_bounds(&matrix, cand.i, cand.j);
        lo <= DEFAULT_LOWER + EPSILON && hi >= DEFAULT_UPPER - EPSILON
    };
    if is_large && !focused {
        let stall_lower =
            (!unexpanded && node_policy == SelectionPolicy::Security).then_some(step_lower);
        if local_turn || stall_lower.is_some() || probe {
            proof.visits.push(Visit {
                node: cur_id,
                i: cand.i,
                j: cand.j,
                local_turn,
                stall_lower,
                probe,
            });
        }
    }
    if unexpanded {
        path_out.push((cur_id, cand.i, cand.j));
        return Some(Next::Action(FrontierAction::ExpandCell {
            node: cur_id,
            i: cand.i,
            j: cand.j,
            group_id: gid,
        }));
    }
    let gid = gid?;

    if probe {
        let prefer_row = goal_lower || (node_policy == SelectionPolicy::Security && step_lower);
        if is_large {
            if scratch.child_scratch.path.len() >= 6 {
                let count = if prefer_row { matrix.n } else { matrix.m };
                let sibling = with_scan!(&matrix, |scan| (0..count).find_map(|k| {
                    let (i, j) = if prefer_row { (cand.i, k) } else { (k, cand.j) };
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
                &scan, cand, prefer_row, row_strat, col_strat, min_gap,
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

    let prefer_lower = if goal_lower || guided_root || node_policy == SelectionPolicy::Security {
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
    let (selection, outgoing) = select_with_residual(
        arena,
        cur,
        &matrix,
        gid,
        prefer_lower,
        proof.prefer_knockouts,
        min_gap,
        cell_goal,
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
        ChildSelection::Child { node_id, .. } => Some(Next::Descend(node_id, outgoing)),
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
    prefer_row: bool,
    row_strategy: Option<&[f64]>,
    col_strategy: Option<&[f64]>,
    min_gap: f64,
) -> Option<Candidate> {
    let matrix = scan.matrix;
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
