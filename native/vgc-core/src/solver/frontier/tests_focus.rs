use super::tests_descend::node_with_matrix;
use super::*;
use crate::solver::arena::BoundedOutcome;
use crate::solver::matrix::MatrixSolution;
use crate::solver::search::{
    tests::{deterministic_ko, make_state},
    AdvanceOptions, SessionOptions, SolverSession,
};

fn game(threads: usize, tolerance: f64) -> SolverSession {
    let (mut ctx, _) = deterministic_ko();
    for side in &mut ctx.sides {
        let moves = &mut side.team[0].moves;
        let mut other = moves[0].clone();
        other.id_hash += 1;
        other.base_power += 1;
        moves.push(other);
    }
    // Both replies act before the KO so their distinct choices are observed.
    for mv in &mut ctx.sides[1].team[0].moves {
        mv.priority = 1;
        mv.base_power = 10;
    }
    let state = make_state(&ctx);
    SolverSession::new(
        ctx,
        state,
        SessionOptions {
            threads,
            tolerance,
            ..Default::default()
        },
    )
}

fn request(focus: FocusTarget) -> AdvanceOptions {
    AdvanceOptions {
        focus,
        focus_tolerance: Some(1e-8),
        ..Default::default()
    }
}

#[test]
fn targeted_proofs_stop_on_the_requested_interval() {
    for threads in [1, 8] {
        for focus in [
            FocusTarget::Pair(1, 1),
            FocusTarget::Row(1),
            FocusTarget::Col(1),
            FocusTarget::Root,
        ] {
            let mut session = game(threads, 2.);
            assert!(session.snapshot().root_converged);
            let opts = request(focus);
            let stopped = session
                .advance(AdvanceOptions {
                    max_bytes: 1,
                    ..opts
                })
                .unwrap();
            assert!(stopped.root_converged && !stopped.focus_satisfied && !stopped.result.exact);
            assert_eq!(stopped.result.stop_reason.as_deref(), Some("memory_limit"));
            let read = session.snapshot();
            assert_eq!(read.advance_search_ms, 0.);
            assert_eq!(read.result, stopped.result);
            assert!(!read.focus_satisfied);
            let after = session.advance(opts).unwrap();
            assert!(after.focus_satisfied && after.root_converged);
            assert!(session.snapshot().focus_satisfied);
            let lo = &after.result.payoff_matrix_lower;
            match focus {
                FocusTarget::Pair(..) => assert_eq!(lo, &[-1., -1., -1., 1.]),
                FocusTarget::Row(_) => assert_eq!(lo, &[-1., -1., 1., 1.]),
                FocusTarget::Col(_) => {
                    assert_eq!((lo[0], lo[2]), (-1., -1.));
                    assert_eq!(lo[1].max(lo[3]), 1.);
                }
                FocusTarget::Root => assert_eq!(after.result.lower_bound, 1.),
            }
        }
    }
}

#[test]
fn converged_win_still_allows_a_second_row_and_invalid_requests_are_atomic() {
    let mut session = game(1, 1e-6);
    let first = session.advance(request(FocusTarget::Pair(0, 0))).unwrap();
    assert!(!first.root_converged && first.focus_satisfied);
    let win = session.advance(request(FocusTarget::Row(0))).unwrap();
    assert!(win.root_converged && !win.result.exact);
    let before = session.snapshot();
    for focus in [
        FocusTarget::Row(2),
        FocusTarget::Col(2),
        FocusTarget::Pair(0, 2),
        FocusTarget::Pair(2, 1),
    ] {
        assert!(session
            .advance(request(focus))
            .unwrap_err()
            .contains("out of range"));
        assert_eq!(session.snapshot(), before);
    }
    let after = session.advance(request(FocusTarget::Row(1))).unwrap();
    assert!(after.result.exact && after.focus_satisfied);
}

#[test]
fn rotating_priorities_are_negative_transposes() {
    let arena = ChunkedArena::new();
    let id = node_with_matrix(&arena, 3, 3, 100);
    let root = arena.get(id);
    let mut matrix = root.matrix.get().unwrap().write().unwrap();
    for col in [false, true] {
        let target = if col {
            FocusTarget::Col(0)
        } else {
            FocusTarget::Row(0)
        };
        let pos = |k| if col { (k, 0) } else { (0, k) };
        for (k, [lo, hi]) in [[-0.9, 0.5], [-0.5, 0.1], [-0.2, 0.8]]
            .into_iter()
            .enumerate()
        {
            let (i, j) = pos(k);
            let idx = matrix.idx(i, j);
            matrix.set_test_bounds(idx, if col { [-hi, -lo] } else { [lo, hi] });
        }
        let witness = MatrixSolution {
            value: 0.,
            p1: vec![0., 0., 1.],
            p2: vec![0., 0., 1.],
        };
        if col {
            matrix.lower_solution = Some(witness);
        } else {
            matrix.upper_solution = Some(witness);
        }
        for worker_id in 0..3 {
            let cfg = FrontierConfig {
                focus: target,
                worker_id,
                ..Default::default()
            };
            let mut scratch = FrontierScratch::new();
            for turn in 0..3 {
                let k = (turn + worker_id) % 3;
                let (c, lower) = focus::choose(&arena, root, &matrix, &cfg, &mut scratch).unwrap();
                assert_eq!((c.i, c.j), pos(k));
                assert_eq!(lower, (k == 0) != col);
            }
        }
    }
}

#[test]
fn pair_proof_alternates_from_each_workers_starting_direction() {
    let arena = ChunkedArena::new();
    let id = node_with_matrix(&arena, 2, 2, 100);
    let root = arena.get(id);
    let matrix = root.matrix.get().unwrap().read().unwrap();
    for worker_id in 0..2 {
        let config = FrontierConfig {
            focus: FocusTarget::Pair(1, 0),
            worker_id,
            ..Default::default()
        };
        let mut scratch = FrontierScratch::new();
        for turn in 0..4 {
            let (c, lower) = focus::choose(&arena, root, &matrix, &config, &mut scratch).unwrap();
            assert_eq!((c.i, c.j), (1, 0));
            assert_eq!(lower, (turn + worker_id).is_multiple_of(2));
        }
    }
}

fn security_branch(arena: &ChunkedArena) -> (NodeId, NodeId) {
    let root = node_with_matrix(arena, 1, 1, 100);
    let child = node_with_matrix(arena, 6, 6, 90);
    {
        let mut m = arena.get(root).matrix.get().unwrap().write().unwrap();
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![BoundedOutcome::concrete_interned(1., child, 0)]);
    }
    {
        let mut m = arena.get(child).matrix.get().unwrap().write().unwrap();
        // The weakest reply in the best row is (0,1). The strongest
        // response to the best column is (1,0).
        m.set_test_bounds(0, [-0.1, 0.1]);
        for k in 1..6 {
            let endpoint = if k == 1 { 0.4 } else { 0.2 };
            m.set_test_bounds(k, [-endpoint, 0.9]);
            m.set_test_bounds(k * 6, [-0.9, endpoint]);
        }
        refresh_axis_stats(&mut m);
    }
    (root, child)
}

#[test]
fn large_security_descendant_selects_its_local_direction() {
    let arena = ChunkedArena::new();
    let (root, child) = security_branch(&arena);
    let config = FrontierConfig {
        focus: FocusTarget::Pair(0, 0),
        selection_policy: SelectionPolicy::Security,
        ..Default::default()
    };
    // At a square, fully open descendant, odd visits flip the inherited
    // direction. Both visits therefore target the best column.
    let mut scratch = FrontierScratch::new();
    for _ in 0..2 {
        assert!(matches!(
            select_frontier(&arena, root, &config, &mut scratch),
            Some(FrontierAction::ExpandCell { node, i: 1, j: 0, .. }) if node == child
        ));
    }
}

#[test]
fn lower_goal_keeps_the_row_without_a_witness_despite_negative_prior_and_local_turns() {
    let arena = ChunkedArena::new();
    let (root, child) = security_branch(&arena);
    let lock = arena.get(child).matrix.get().unwrap();
    lock.write().unwrap().prior = Some(Box::new(crate::solver::prior::Prior {
        guide_axes: true,
        value: -0.9,
        row: vec![1. / 6.; 6],
        col: vec![1. / 6.; 6],
        cells: vec![0.; 36],
    }));
    for (start, focus) in [(child, FocusTarget::Root), (root, FocusTarget::Pair(0, 0))] {
        let config = FrontierConfig {
            focus,
            focus_goal: Some(FocusGoal::LowerAtLeast(0.)),
            selection_policy: SelectionPolicy::Security,
            ..Default::default()
        };
        let mut scratch = FrontierScratch::new();
        for _ in 0..7 {
            assert!(matches!(
                select_frontier(&arena, start, &config, &mut scratch),
                Some(FrontierAction::ExpandCell { node, i: 0, j: 1, .. }) if node == child
            ));
        }
        if start == child {
            assert!(matches!(
                select_frontier(&arena, start, &config, &mut scratch),
                Some(FrontierAction::ExpandCell { node, i: 1, j: 0, .. }) if node == child
            ));
        }
    }
}

fn joint_branch(arena: &ChunkedArena) -> (NodeId, NodeId, NodeId) {
    use crate::solver::signatures::MonotoneBoxData;
    let root = node_with_matrix(arena, 1, 1, 100);
    let child = node_with_matrix(arena, 1, 1, 90);
    let lo = node_with_matrix(arena, 1, 1, 70);
    let hi = node_with_matrix(arena, 1, 1, 80);
    let mut outcome = BoundedOutcome::monotone_box(
        MonotoneBoxData {
            prob: 1.,
            faint_mask: 0,
            lower_req_no_faint_mask: 0,
            lower_req_no_drain: false,
            upper_req_no_faint_mask: 0,
            upper_req_no_drain: false,
            base_state: arena.get(child).state.clone().into(),
            parent_fainted_mask: 0,
            axes: vec![],
            can_lower: true,
            can_upper: true,
            tail: None,
        }
        .into(),
    );
    outcome.child = Some(lo);
    outcome.upper_child = Some(hi);
    for (id, edge) in [
        (root, BoundedOutcome::concrete_interned(1., child, 0)),
        (child, outcome),
    ] {
        let mut m = arena.get(id).matrix.get().unwrap().write().unwrap();
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![edge]);
    }
    (root, lo, hi)
}

#[test]
fn lower_goal_keeps_joint_descendants_on_the_lower_corner_except_on_ordinary_passes() {
    let arena = ChunkedArena::new();
    let (root, lo, hi) = joint_branch(&arena);
    for focus in [FocusTarget::Root, FocusTarget::Pair(0, 0)] {
        let config = FrontierConfig {
            focus,
            focus_goal: Some(FocusGoal::LowerAtLeast(0.)),
            selection_policy: SelectionPolicy::Joint,
            ..Default::default()
        };
        let mut scratch = FrontierScratch::new();
        // An unfocused joint root consumes a corner turn before the child.
        scratch.mono_corner_turn = u32::from(focus != FocusTarget::Root);
        for turn in 0..8 {
            let expected = if turn == 7 { hi } else { lo };
            assert!(matches!(
                select_frontier(&arena, root, &config, &mut scratch),
                Some(FrontierAction::ExpandCell { node, .. }) if node == expected
            ));
        }
    }
}

#[test]
fn impossible_lower_goal_stops_on_a_strict_upper_certificate() {
    for focus in [FocusTarget::Root, FocusTarget::Pair(0, 0)] {
        let (mut ctx, _) = deterministic_ko();
        ctx.sides.swap(0, 1);
        let state = make_state(&ctx);
        let mut session = SolverSession::new(ctx, state, Default::default());
        let report = session
            .advance(AdvanceOptions {
                focus,
                focus_goal: Some(FocusGoal::LowerAtLeast(0.)),
                ..Default::default()
            })
            .unwrap();
        assert!(!report.focus_satisfied);
        assert_eq!(report.result.stop_reason.as_deref(), Some("stalled"));
        assert!(report.result.upper_bound < 0.);
        assert!(report.result.payoff_matrix_upper[0] < 0.);
    }
}

#[test]
fn joint_descendant_rotates_hp_corners_and_skips_closed_ones() {
    let arena = ChunkedArena::new();
    let (root, lo, hi) = joint_branch(&arena);
    let config = FrontierConfig {
        focus: FocusTarget::Pair(0, 0),
        worker_id: 1,
        selection_policy: SelectionPolicy::Joint,
        ..Default::default()
    };
    let mut scratch = FrontierScratch::new();
    let mut select = || match select_frontier(&arena, root, &config, &mut scratch) {
        Some(FrontierAction::ExpandCell { node, .. }) => node,
        other => panic!("unexpected box action {other:?}"),
    };
    assert_eq!(select(), lo);
    assert_eq!(select(), hi);
    arena.get(lo).bound.update_upper(-1., 1, 0, false);
    assert_eq!(select(), hi);
}

#[test]
fn unknown_pair_descends_and_fallback_stays_in_its_subtree() {
    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 2, 2, 100);
    let child = node_with_matrix(&arena, 1, 1, 90);
    let node = arena.get(root);
    node.bound.update_lower(1., 1, 0, false);
    {
        let mut matrix = node.matrix.get().unwrap().write().unwrap();
        let gid = matrix.get_or_create_group(1, 1).0;
        matrix.group_mut(gid).outcomes =
            Some(vec![BoundedOutcome::concrete_interned(1., child, 0)]);
    }
    let cfg = FrontierConfig {
        focus: FocusTarget::Pair(1, 1),
        ..Default::default()
    };
    let mut scratch = FrontierScratch::new();
    let expected = Some(FrontierAction::ExpandCell {
        node: child,
        i: 0,
        j: 0,
        group_id: None,
    });
    assert_eq!(select_frontier(&arena, root, &cfg, &mut scratch), expected);
    assert_eq!(
        find_any_frontier(&arena, root, &cfg, &mut scratch),
        expected
    );
}
