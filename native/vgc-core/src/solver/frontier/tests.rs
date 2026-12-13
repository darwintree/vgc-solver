//! Frontier-selection tests.

use smallvec::SmallVec;

use crate::solver::arena::{
    BoundedOutcome, ChunkedArena, NodeId, NodeMatrix, SearchNode, CELL_EXPANDING, DEFAULT_LOWER,
    DEFAULT_UPPER,
};
use crate::state::PersistentState;

use super::*;

fn state(tag: u16) -> PersistentState {
    let mut st = PersistentState::default();
    st.sides[0].pokemon = vec![crate::state::PokemonState {
        hp: tag,
        ..crate::state::PokemonState::default()
    }];
    st
}

fn config(policy: SelectionPolicy, virtual_loss: bool, worker_id: usize) -> FrontierConfig {
    FrontierConfig {
        tolerance: 1e-3,
        selection_policy: policy,
        root_is_large_matrix: false,
        virtual_loss,
        worker_id,
    }
}

fn root_with_actions(arena: &ChunkedArena, m: usize, n: usize, initialized: bool) -> NodeId {
    let id = arena.alloc(state(100), None).expect("alloc");
    let node = arena.get(id);
    let _ = node
        .actions1
        .set((0..m).map(|_| crate::state::SideAction::new()).collect());
    let _ = node
        .actions2
        .set((0..n).map(|_| crate::state::SideAction::new()).collect());
    if initialized {
        node.publish_initialized();
        let matrix = NodeMatrix::new(m, n);
        let _ = node.matrix.set(std::sync::Mutex::new(matrix));
    }
    id
}

#[test]
fn uninitialized_root_requests_initialize() {
    let arena = ChunkedArena::new();
    let root = root_with_actions(&arena, 2, 2, false);
    let mut scratch = FrontierScratch::new();
    let action = select_frontier(
        &arena,
        root,
        &config(SelectionPolicy::Security, false, 0),
        &mut scratch,
    );
    assert_eq!(action, Some(FrontierAction::Initialize { node: root }));
}

fn set_cell(matrix: &mut NodeMatrix, i: usize, j: usize, lower: f64, upper: f64) {
    let idx = matrix.idx(i, j);
    matrix.lower_matrix[idx] = lower;
    matrix.upper_matrix[idx] = upper;
}

#[test]
fn unexpanded_best_cell_requests_expand() {
    let arena = ChunkedArena::new();
    let root = root_with_actions(&arena, 2, 2, true);
    {
        let node = arena.get(root);
        let matrix = node.matrix.get().unwrap();
        let mut matrix = matrix.lock().unwrap();
        set_cell(&mut matrix, 0, 0, -1.0, 1.0);
        set_cell(&mut matrix, 1, 1, -0.2, 0.2);
    }
    let mut scratch = FrontierScratch::new();
    let action = select_frontier(
        &arena,
        root,
        &config(SelectionPolicy::Joint, false, 0),
        &mut scratch,
    );
    match action {
        Some(FrontierAction::ExpandCell {
            node,
            i,
            j,
            group_id,
            ..
        }) => {
            assert_eq!(node, root);
            assert_eq!((i, j), (0, 0));
            assert_eq!(group_id, None);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn expanded_cell_descends_to_child_and_releases_matrix_lock() {
    let arena = ChunkedArena::new();
    let root = root_with_actions(&arena, 1, 1, true);
    let child = arena.alloc(state(50), None).expect("child");
    {
        let c = arena.get(child);
        c.publish_initialized();
        let _ = c.actions1.set(vec![]);
        let _ = c.actions2.set(vec![]);
        let mut matrix = NodeMatrix::new(1, 1);
        set_cell(&mut matrix, 0, 0, -1.0, 0.5);
        c.bound.update_lower(-1.0, 1, 0, false);
        c.bound.update_upper(0.5, 1, 0, false);
        let _ = c.matrix.set(std::sync::Mutex::new(matrix));
    }
    {
        let node = arena.get(root);
        let matrix = node.matrix.get().unwrap();
        let mut matrix = matrix.lock().unwrap();
        let (gid, _) = matrix.get_or_create_group(0, 0);
        let group = matrix.group_mut(gid);
        group.lower = -1.0;
        group.upper = -0.5;
        group.outcomes = Some(vec![BoundedOutcome::concrete_interned(1.0, child, 0)]);
        group.remaining_probability = 0.0;
        set_cell(&mut matrix, 0, 0, -1.0, -0.5);
    }
    let mut scratch = FrontierScratch::new();
    let mut path = Vec::new();
    let action = select_frontier_with_path(
        &arena,
        root,
        &config(SelectionPolicy::Joint, false, 0),
        &mut scratch,
        &mut path,
    );
    // The walk descends into the child and expands its only cell; a nested
    // root matrix lock would deadlock here.
    match action {
        Some(FrontierAction::ExpandCell { node, i, j, .. }) => {
            assert_eq!((node, i, j), (child, 0, 0));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(path, vec![(root, 0, 0), (child, 0, 0)]);
}

#[test]
fn cycle_guard_terminates_on_revisited_node() {
    let arena = ChunkedArena::new();
    let root = root_with_actions(&arena, 1, 1, true);
    {
        let node = arena.get(root);
        let matrix = node.matrix.get().unwrap();
        let mut matrix = matrix.lock().unwrap();
        let (gid, _) = matrix.get_or_create_group(0, 0);
        let group = matrix.group_mut(gid);
        group.lower = -1.0;
        group.upper = -0.5;
        group.outcomes = Some(vec![BoundedOutcome::concrete_interned(1.0, root, 0)]);
        group.remaining_probability = 0.0;
        set_cell(&mut matrix, 0, 0, -1.0, -0.5);
    }
    let mut scratch = FrontierScratch::new();
    assert_eq!(
        select_frontier(
            &arena,
            root,
            &config(SelectionPolicy::Joint, false, 0),
            &mut scratch
        ),
        None
    );
}

fn policy_matrix_lower() -> NodeMatrix {
    NodeMatrix::new(2, 2)
}

#[test]
fn policy_selection_respects_explicit_and_auto_modes() {
    let mut scratch = FrontierScratch::new();
    let matrix = policy_matrix_lower();
    let bound = crate::solver::arena::BoundSnapshot::default_unbounded();
    let security = selection_policy_for_root(
        &config(SelectionPolicy::Security, false, 0),
        &matrix,
        bound,
        &mut scratch,
    );
    assert_eq!(security, SelectionPolicy::Security);
    let joint = selection_policy_for_root(
        &config(SelectionPolicy::Joint, false, 0),
        &matrix,
        bound,
        &mut scratch,
    );
    assert_eq!(joint, SelectionPolicy::Joint);
    let auto = selection_policy_for_root(
        &config(SelectionPolicy::Auto, false, 0),
        &matrix,
        bound,
        &mut scratch,
    );
    assert_eq!(auto, SelectionPolicy::Security);

    let mut solved = policy_matrix_lower();
    solved.best_pure_row_floor = -0.5;
    solved.best_pure_col_ceil = 0.5;
    solved.lower_solution = Some(crate::solver::matrix::MatrixSolution {
        value: 0.4,
        p1: vec![0.5, 0.5],
        p2: vec![0.5, 0.5],
    });
    solved.upper_solution = Some(crate::solver::matrix::MatrixSolution {
        value: 0.45,
        p1: vec![0.5, 0.5],
        p2: vec![0.5, 0.5],
    });
    let auto_mixed = selection_policy_for_root(
        &config(SelectionPolicy::Auto, false, 0),
        &solved,
        bound,
        &mut scratch,
    );
    assert_eq!(auto_mixed, SelectionPolicy::Joint);
    assert!(scratch.auto_joint);
}

#[test]
fn find_any_frontier_recovers_uninitialized_node() {
    let arena = ChunkedArena::new();
    let root = root_with_actions(&arena, 1, 1, true);
    let child = arena.alloc(state(40), None).expect("child");
    {
        let node = arena.get(root);
        let matrix = node.matrix.get().unwrap();
        let mut matrix = matrix.lock().unwrap();
        let (gid, _) = matrix.get_or_create_group(0, 0);
        let group = matrix.group_mut(gid);
        group.lower = -1.0;
        group.upper = 0.5;
        group.outcomes = Some(vec![BoundedOutcome::concrete_interned(1.0, child, 0)]);
        group.remaining_probability = 0.0;
        set_cell(&mut matrix, 0, 0, -1.0, 0.5);
    }
    let mut scratch = FrontierScratch::new();
    let action = find_any_frontier(
        &arena,
        root,
        &config(SelectionPolicy::Security, false, 0),
        &mut scratch,
    );
    assert_eq!(action, Some(FrontierAction::Initialize { node: child }));
}

#[test]
fn virtual_loss_avoids_expanding_cell() {
    let arena = ChunkedArena::new();
    let root = root_with_actions(&arena, 1, 2, true);
    {
        let node = arena.get(root);
        let matrix = node.matrix.get().unwrap();
        let mut matrix = matrix.lock().unwrap();
        set_cell(&mut matrix, 0, 0, -1.0, 1.0);
        set_cell(&mut matrix, 0, 1, -1.0, 1.0);
    }
    let concurrency = crate::solver::arena::CellConcurrency::new(1, 2);
    concurrency.try_claim_expand(0, 0);
    arena.get(root).concurrency.set(concurrency).ok();

    let mut scratch = FrontierScratch::new();
    let action = select_frontier(
        &arena,
        root,
        &config(SelectionPolicy::Joint, true, 3),
        &mut scratch,
    );
    match action {
        Some(FrontierAction::ExpandCell { i, j, .. }) => assert_eq!((i, j), (0, 1)),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn virtual_loss_disabled_uses_deterministic_best_cell() {
    let arena = ChunkedArena::new();
    let root = root_with_actions(&arena, 1, 2, true);
    {
        let node = arena.get(root);
        let matrix = node.matrix.get().unwrap();
        let mut matrix = matrix.lock().unwrap();
        set_cell(&mut matrix, 0, 0, -1.0, 1.0);
        set_cell(&mut matrix, 0, 1, -1.0, 1.0);
    }
    let concurrency = crate::solver::arena::CellConcurrency::new(1, 2);
    concurrency.try_claim_expand(0, 0);
    arena.get(root).concurrency.set(concurrency).ok();

    let mut scratch = FrontierScratch::new();
    let action = select_frontier(
        &arena,
        root,
        &config(SelectionPolicy::Joint, false, 0),
        &mut scratch,
    );
    match action {
        Some(FrontierAction::ExpandCell { i, j, .. }) => assert_eq!((i, j), (0, 0)),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn path_output_records_resolution_steps() {
    let arena = ChunkedArena::new();
    let root = root_with_actions(&arena, 1, 1, true);
    {
        let node = arena.get(root);
        let matrix = node.matrix.get().unwrap();
        let mut matrix = matrix.lock().unwrap();
        set_cell(&mut matrix, 0, 0, -1.0, 1.0);
    }
    let mut scratch = FrontierScratch::new();
    let mut path = Vec::new();
    let action = select_frontier_with_path(
        &arena,
        root,
        &config(SelectionPolicy::Joint, false, 0),
        &mut scratch,
        &mut path,
    );
    assert!(matches!(action, Some(FrontierAction::ExpandCell { .. })));
    assert_eq!(path.len(), 1);
    assert_eq!(path[0], (root, 0, 0));
    let _ = CELL_EXPANDING;
    let _ = DEFAULT_LOWER;
    let _ = DEFAULT_UPPER;
    let _: SmallVec<[u8; 1]> = SmallVec::new();
}

#[test]
fn virtual_loss_in_flight_divides_score() {
    let conc = crate::solver::arena::CellConcurrency::new(1, 1);
    let cfg = config(SelectionPolicy::Joint, true, 1);
    let plain = scan::adjust_score(&cfg, Some(&conc), 0, 0, 1.0);
    assert!((plain - 1.0).abs() < 1e-12);
    let _guard = conc.enter_in_flight(0, 0);
    let damped = scan::adjust_score(&cfg, Some(&conc), 0, 0, 1.0);
    assert!((damped - 0.5).abs() < 1e-12);
    let _ = SearchNode::new(NodeId(0), state(1), None);
}
