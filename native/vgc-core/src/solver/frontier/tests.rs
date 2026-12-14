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
        focus: FocusTarget::Root,
        focus_goal: None,
        max_nodes: usize::MAX,
        scheduler_width: DEFAULT_SCHEDULER_WIDTH,
        min_gap: min_gap(DEFAULT_SCHEDULER_WIDTH),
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
        let matrix = NodeMatrix::for_node(m, n, true);
        let _ = node.matrix.set(std::sync::RwLock::new(matrix));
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
    matrix.set_test_bounds(idx, [lower, upper]);
}

#[test]
fn unexpanded_best_cell_requests_expand() {
    let arena = ChunkedArena::new();
    let root = root_with_actions(&arena, 2, 2, true);
    {
        let node = arena.get(root);
        let matrix = node.matrix.get().unwrap();
        let mut matrix = matrix.write().unwrap();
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
        let _ = c.matrix.set(std::sync::RwLock::new(matrix));
    }
    {
        let node = arena.get(root);
        let matrix = node.matrix.get().unwrap();
        let mut matrix = matrix.write().unwrap();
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
        let mut matrix = matrix.write().unwrap();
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
        let mut matrix = matrix.write().unwrap();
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
        let mut matrix = matrix.write().unwrap();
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
        let mut matrix = matrix.write().unwrap();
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
        let mut matrix = matrix.write().unwrap();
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

#[test]
fn blocker_priority_is_symmetric_and_only_changes_scheduling() {
    let arena = ChunkedArena::new();
    for lower in [true, false] {
        let mut matrix = NodeMatrix::new(6, 6);
        for (a, count, value) in [(0, 4, 0.9), (1, 5, -0.9)] {
            for b in 0..count {
                if lower {
                    set_cell(&mut matrix, a, b, value, 1.0);
                } else {
                    set_cell(&mut matrix, b, a, -1.0, -value);
                }
            }
        }
        policy::refresh_axis_stats(&mut matrix);
        let selected = security::choose(
            &arena,
            &config(SelectionPolicy::Security, false, 0),
            &matrix,
            None,
            lower,
            &mut FrontierScratch::new(),
            crate::solver::arena::BoundSnapshot::default_unbounded(),
            true,
        )
        .unwrap();
        assert_eq!(
            (selected.i, selected.j),
            if lower { (1, 5) } else { (5, 1) }
        );
        assert_eq!(
            scan::cell_bounds(&matrix, selected.i, selected.j),
            (-1.0, 1.0)
        );
    }
}

#[test]
fn opaque_probes_follow_the_generated_coordinate_and_guard_lazy_work() {
    let arena = ChunkedArena::new();
    let root = root_with_actions(&arena, 1, 32, true);
    let lock = arena.get(root).matrix.get().unwrap();
    let mut scratch = FrontierScratch::new();
    let mut path = Vec::new();
    let cfg = config(SelectionPolicy::Security, false, 0);
    let action = select_frontier_with_path(&arena, root, &cfg, &mut scratch, &mut path);
    assert!(matches!(
        action,
        Some(FrontierAction::ExpandCell { i: 0, j: 0, .. })
    ));
    {
        let mut m = lock.write().unwrap();
        assert_eq!(
            m.row_opaque_probes[0].load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![BoundedOutcome::concrete_lazy(1.0, state(42), 0)]);
    }
    let action = select_frontier_with_path(&arena, root, &cfg, &mut scratch, &mut path);
    assert!(matches!(
        action,
        Some(FrontierAction::MaterializeLazy { .. })
    ));
    assert_eq!(path, vec![(root, 0, 0)]);
    let m = lock.read().unwrap();
    assert_eq!(
        (
            m.row_opaque_probes[0].load(std::sync::atomic::Ordering::Relaxed),
            m.col_opaque_probes[0].load(std::sync::atomic::Ordering::Relaxed)
        ),
        (1, 1)
    );
    assert_eq!(
        m.group(0).coords[0]
            .probes
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

#[test]
fn security_workers_prefer_idle_responses_on_equal_endpoints() {
    let arena = ChunkedArena::new();
    let matrix = NodeMatrix::new(1, 2);
    let conc = crate::solver::arena::CellConcurrency::new(1, 2);
    let _guard = conc.enter_in_flight(0, 0);
    for (worker, expected) in [(0, 0), (1, 1)] {
        let cfg = config(SelectionPolicy::Security, worker > 0, worker);
        let c = security::choose(
            &arena,
            &cfg,
            &matrix,
            Some(&conc),
            true,
            &mut FrontierScratch::new(),
            crate::solver::arena::BoundSnapshot::default_unbounded(),
            true,
        )
        .unwrap();
        assert_eq!(c.j, expected);
    }
}

#[test]
fn joint_prefers_an_unexpanded_supported_cell_over_a_larger_support_weight() {
    let arena = ChunkedArena::new();
    let mut matrix = NodeMatrix::new(1, 2);
    let gid = matrix.get_or_create_group(0, 0).0;
    matrix.group_mut(gid).outcomes = Some(vec![BoundedOutcome::concrete_lazy(1.0, state(42), 0)]);
    let mut scratch = FrontierScratch::new();
    scratch.set_strategies(vec![1.0], vec![0.99, 0.01]);
    let c = joint::choose(
        &arena,
        &config(SelectionPolicy::Joint, false, 0),
        &matrix,
        None,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(c.j, 1);
}

#[test]
fn deep_opaque_path_probes_an_unexpanded_same_axis_sibling() {
    let arena = ChunkedArena::new();
    let nodes = (0..6)
        .map(|depth| root_with_actions(&arena, 1, if depth == 5 { 32 } else { 1 }, true))
        .collect::<Vec<_>>();
    for (depth, &id) in nodes.iter().enumerate() {
        let mut m = arena.get(id).matrix.get().unwrap().write().unwrap();
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![if depth == 5 {
            BoundedOutcome::concrete_lazy(1.0, state(42), 0)
        } else {
            BoundedOutcome::concrete_interned(1.0, nodes[depth + 1], 0)
        }]);
    }
    let mut scratch = FrontierScratch::new();
    let mut path = Vec::new();
    let cfg = config(SelectionPolicy::Security, false, 0);
    // A wide child gives one of four visits to the lower proof.
    arena
        .get(nodes[5])
        .matrix
        .get()
        .unwrap()
        .read()
        .unwrap()
        .local_visit_turn
        .store(3, std::sync::atomic::Ordering::Relaxed);
    let action = select_frontier_with_path(&arena, nodes[0], &cfg, &mut scratch, &mut path);
    assert!(
        matches!(action,Some(FrontierAction::ExpandCell {node,i:0,j:1,..}) if node == nodes[5])
    );
    assert_eq!(path.last(), Some(&(nodes[5], 0, 1)));
}

#[test]
fn local_direction_uses_certified_child_progress() {
    let matrix = NodeMatrix::new(6, 6);
    let mut bound = crate::solver::arena::BoundSnapshot::default_unbounded();
    bound.upper = 0.25;
    let turns = [1, 2, 3, 4].map(|turn| policy::local_direction(&matrix, bound, true, turn));
    assert_eq!(turns, [false, false, false, true]);
    bound.lower = -0.5;
    bound.upper = 1.0;
    assert!(policy::local_direction(&matrix, bound, false, 5));
}

#[test]
fn virtual_loss_outweighs_a_busy_responses_raw_gap() {
    let arena = ChunkedArena::new();
    let mut matrix = NodeMatrix::new(1, 2);
    set_cell(&mut matrix, 0, 1, -1.0, 0.5);
    policy::refresh_axis_stats(&mut matrix);
    let conc = crate::solver::arena::CellConcurrency::new(1, 2);
    let _guard = conc.enter_in_flight(0, 0);
    let cfg = config(SelectionPolicy::Security, true, 1);
    let c = security::choose(
        &arena,
        &cfg,
        &matrix,
        Some(&conc),
        true,
        &mut FrontierScratch::new(),
        crate::solver::arena::BoundSnapshot::default_unbounded(),
        true,
    )
    .unwrap();
    assert_eq!((c.j, c.score), (1, 1.5));
}

#[test]
fn one_sided_auto_search_shares_work_between_pure_and_mixed_certificates() {
    use crate::solver::matrix::MatrixSolution;

    let arena = ChunkedArena::new();
    let id = root_with_actions(&arena, 6, 6, true);
    let node = arena.get(id);
    node.bound.update_lower(0.0, 1, 0, false);
    {
        let mut m = node.matrix.get().unwrap().write().unwrap();
        // The first two rows mix to guarantee zero. The third has the
        // highest pure floor and a single response pinning it below zero.
        for i in 0..3 {
            for j in 0..6 {
                let lo = match (i, j) {
                    (0, 1) | (1, 0) => -1.0,
                    (2, 0) => -0.2,
                    _ => 1.0,
                };
                set_cell(&mut m, i, j, lo, 1.0);
            }
        }
        let weights = vec![0.5, 0.5, 0., 0., 0., 0.];
        m.lower_solution = Some(MatrixSolution {
            value: 0.0,
            p1: weights.clone(),
            p2: weights.clone(),
        });
        m.upper_solution = Some(MatrixSolution {
            value: 1.0,
            p1: weights.clone(),
            p2: weights,
        });
    }
    for worker in 0..4 {
        let mut cfg = config(SelectionPolicy::Auto, worker != 0, worker);
        cfg.root_is_large_matrix = true;
        let action = select_frontier(&arena, id, &cfg, &mut FrontierScratch::new());
        let Some(FrontierAction::ExpandCell { i, j, .. }) = action else {
            panic!("expected expansion, got {action:?}");
        };
        if worker % 2 == 0 {
            assert_eq!((i, j), (2, 0));
        } else {
            assert!(i < 2 && j < 2);
        }
    }
}

#[test]
fn prior_orders_security_replies_rotates_and_breaks_joint_ties() {
    let arena = ChunkedArena::new();
    let root = root_with_actions(&arena, 6, 6, true);
    let node = arena.get(root);
    {
        let mut matrix = node.matrix.get().unwrap().write().unwrap();
        let mut cells = vec![0.9; 36];
        cells[matrix.idx(2, 1)] = -0.9;
        cells[matrix.idx(3, 4)] = 1.;
        matrix.prior = Some(Box::new(crate::solver::prior::Prior {
            guide_axes: true,
            row: vec![0., 0., 1., 0., 0., 0.],
            col: vec![0., 0., 0., 0., 1., 0.],
            value: 0.8,
            cells,
        }));
    }
    let mut scratch = FrontierScratch::new();
    let mut choose = |policy| {
        let mut cfg = config(policy, false, 0);
        cfg.root_is_large_matrix = true;
        let action = select_frontier(&arena, root, &cfg, &mut scratch);
        let Some(FrontierAction::ExpandCell { i, j, .. }) = action else {
            panic!("expected expansion, got {action:?}");
        };
        (i, j)
    };
    for _ in 0..3 {
        assert_eq!(choose(SelectionPolicy::Security), (2, 1));
    }
    assert_eq!(choose(SelectionPolicy::Security), (3, 4));
    assert_eq!(choose(SelectionPolicy::Joint), (2, 4));
    let matrix = node.matrix.get().unwrap().read().unwrap();
    assert_eq!(matrix.cells.dense().lower_matrix, vec![-1.; 36]);
    assert_eq!(matrix.cells.dense().upper_matrix, vec![1.; 36]);
}
