//! Frontier action implementations: interning, initialization, cell expansion,
//! box splitting and lazy materialization.
//!
//! Mirrors _intern, _initializeNode, _acceptTransition, _splitOutcome and the
//! lazy parts of _internOutcome in src/bounded-solver.ts.
//!
//! Lock discipline: a node matrix lock never nests another matrix lock, the
//! transposition table or the dominance index. Parent links are only written
//! after the matrix lock is released.

mod expand;
mod inherit;
mod intern;
mod lazy;
mod split;
pub use expand::expand_cell;
pub use lazy::materialize_lazy;
pub use split::split_outcome;

use std::sync::atomic::Ordering;

use intern::LazyWatch;

use crate::engine::{legal_side_actions, sort_legal_actions};
use crate::solver::arena::{
    BoundedOutcome, CellConcurrency, CellEquivClass, CellGroupId, NodeId, NodeMatrix, SearchNode,
};
use crate::solver::backup::{backup_from, BackupScratch};
use crate::solver::dominance::ExactWakeEvent;
use crate::solver::search::Advance;
use crate::solver::signatures::{protect_contraction_info, MonotoneAnalyzer};
use crate::state::{PersistentState, SideAction, SlotAction};

pub use crate::solver::memory_budget::{AllocationStop, InternResult};

/// Interns a canonical state, returning the existing or freshly allocated node.
pub fn intern_state(
    solver: &Advance,
    state: PersistentState,
    scratch: &mut BackupScratch,
) -> InternResult<NodeId> {
    let mut canonical = state;
    canonical.canonicalize_in_place(&solver.ctx);
    intern_canonical(solver, canonical, scratch)
}

fn intern_canonical(
    solver: &Advance,
    canonical: PersistentState,
    scratch: &mut BackupScratch,
) -> InternResult<NodeId> {
    if !solver.check_memory() {
        return Err(AllocationStop::Memory);
    }
    let terminal = crate::engine::terminal_utility(&canonical);
    let (node_id, created) = solver
        .tt
        .intern_budgeted(
            canonical,
            terminal,
            &solver.arena,
            solver.limits.max_nodes,
            solver.limits.max_bytes,
        )
        .inspect_err(|stop| match stop {
            AllocationStop::Nodes => solver.node_limit_reached.store(true, Ordering::Release),
            AllocationStop::Memory => solver.memory_limit_reached.store(true, Ordering::Release),
        })?;
    if !created {
        solver.stats.memo_hits.fetch_add(1, Ordering::Relaxed);
        return Ok(node_id);
    }

    solver
        .stats
        .discovered_states
        .fetch_add(1, Ordering::Relaxed);
    solver.stats.solved_states.fetch_add(1, Ordering::Relaxed);

    let mut wakes: Vec<ExactWakeEvent> = Vec::new();
    solver
        .dominance
        .on_node_interned(&solver.arena.get(node_id).state, node_id, &mut wakes);
    solver.dominance.register_node(
        &solver.ctx,
        &solver.analyzer,
        &solver.arena,
        node_id,
        Some(solver.root_id),
        &mut scratch.prop_out,
    );
    solver.drain_propagation(scratch);
    let attached = solver.apply_interned_wakes(&wakes, scratch);
    if attached > 0 {
        solver
            .stats
            .memo_hits
            .fetch_add(attached, Ordering::Relaxed);
    }
    if !scratch.dirty_parents.is_empty() {
        backup_from(solver, &[], scratch, true);
    }
    // Registration is part of the published TT node. Its wakes are valid
    // even when mandatory index growth stops further allocations.
    solver.check_memory();
    Ok(node_id)
}

/// A critically weakened attacker may get only one chance to act. Try
/// unconditional priority damage first, retaining the engine's order within
/// each class. Both strategies and the full payoff matrices use this order.
fn order_actions(
    solver: &Advance,
    state: &PersistentState,
    side: usize,
    actions: &mut [SideAction],
) {
    use crate::context::{MoveCategory, MoveSpecialKind};
    sort_legal_actions(&solver.ctx, state, side, actions);
    let team = &solver.ctx.sides[side].team;
    let current = &state.sides[side];
    actions.sort_by_key(|action| {
        !action.iter().any(|slot_action| {
            let SlotAction::Move {
                slot,
                move_index,
                target_side,
                ..
            } = *slot_action
            else {
                return false;
            };
            let idx = current.active[slot as usize] as usize;
            let Some(pokemon) = team.get(idx) else {
                return false;
            };
            let Some(mv) = pokemon.moves.get(move_index as usize) else {
                return false;
            };
            current.pokemon[idx].hp.saturating_mul(4) <= pokemon.max_hp
                && mv.priority > 0
                && mv.category != MoveCategory::Status
                && mv.special_kind == MoveSpecialKind::Standard
                && target_side == Some((1 - side) as u8)
        })
    });
}

/// Initializes action dimensions and coordinate storage for one node.
pub fn initialize_node(solver: &Advance, node_id: NodeId) {
    let node = solver.arena.get(node_id);
    let _guard = node.init_guard();
    if node.is_initialized() || node.terminal.is_some() {
        return;
    }
    let mut actions1 = legal_side_actions(&solver.ctx, &node.state, 0);
    let mut actions2 = legal_side_actions(&solver.ctx, &node.state, 1);
    order_actions(solver, &node.state, 0, &mut actions1);
    order_actions(solver, &node.state, 1, &mut actions2);
    assert!(
        !actions1.is_empty() && !actions2.is_empty(),
        "bounded solver requires at least one legal action per player"
    );

    let [flags1, flags2] =
        MonotoneAnalyzer::action_flags(&solver.ctx, &node.state, [&actions1, &actions2]);
    let protect = protect_contraction_info(&solver.ctx, &solver.analyzer, &node.state);

    let (m, n) = (actions1.len(), actions2.len());
    let root = node_id == solver.root_id;
    let mut matrix = NodeMatrix::for_node(m, n, root);
    if root {
        solver
            .root_is_large_matrix
            .store(m * n > 25, Ordering::Relaxed);
    }
    use crate::solver::memory_report::{spill, state_bytes, vec_bytes};
    let mut concurrency = CellConcurrency::for_node(m, n, root);
    matrix.memory = Some(solver.memory.clone());
    concurrency.memory = Some(solver.memory.clone());
    let bytes = matrix.cells.heap_bytes()
        + matrix.axis_bytes()
        + concurrency.heap_bytes()
        + vec_bytes(&actions1)
        + vec_bytes(&actions2)
        + vec_bytes(&flags1)
        + vec_bytes(&flags2)
        + actions1.iter().chain(&actions2).map(spill).sum::<usize>()
        + protect
            .as_ref()
            .map_or(0, |info| state_bytes(&info.base_key));
    if !solver.admit(bytes) {
        return;
    }
    let _ = node.actions1.set(actions1);
    let _ = node.actions2.set(actions2);
    let _ = node.action_flags1.set(flags1);
    let _ = node.action_flags2.set(flags2);
    let _ = node.protect_info.set(protect);
    let _ = node.concurrency.set(concurrency);
    let _ = node.matrix.set(std::sync::RwLock::new(matrix));
    node.take_dirty();
    node.publish_initialized_locked();
    solver.stats.expanded_states.fetch_add(1, Ordering::Relaxed);
}

/// Marks one cell's group dirty so backup refreshes stale concurrent child bounds.
pub fn mark_cell_dirty(solver: &Advance, node_id: NodeId, i: usize, j: usize) -> bool {
    let node = solver.arena.get(node_id);
    let Some(lock) = node.matrix.get() else {
        return false;
    };
    let mut matrix = lock.write().unwrap_or_else(|e| e.into_inner());
    let Some(gid) = matrix.group_id(i, j) else {
        return false;
    };
    matrix.mark_group_dirty(gid);
    node.mark_dirty();
    true
}

/// Only called under the installation lock after admission and validation.
fn assign_uids(
    group: &mut CellEquivClass,
    outcomes: &mut [BoundedOutcome],
    watches: &mut [LazyWatch],
) {
    for o in outcomes.iter_mut() {
        o.uid = group.alloc_outcome_uid();
    }
    for watch in watches {
        watch.outcome_uid = outcomes[watch.local_idx].uid;
    }
}

/// Never hold a matrix lock across a parent link or a subscription. A
/// racing backup can consume the initial dirty bit before all links exist.
fn finish_publication(
    solver: &Advance,
    node: &SearchNode,
    gid: CellGroupId,
    children: &[NodeId],
    watches: Vec<LazyWatch>,
    scratch: &mut BackupScratch,
) {
    for &child in children {
        solver.link_child(node.id, gid, child);
    }
    for watch in watches {
        if !solver.check_memory() {
            break;
        }
        watch.register(solver, node.id, gid, scratch);
    }
    if !children.is_empty() {
        node.matrix
            .get()
            .unwrap()
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .mark_group_dirty(gid);
    }
    node.mark_dirty();
    solver.check_memory();
}
