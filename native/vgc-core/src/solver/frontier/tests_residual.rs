use super::tests_descend::node_with_matrix;
use super::*;
use crate::solver::arena::{BoundedOutcome, CellConcurrency, NodeMatrix};
use crate::solver::matrix::MatrixSolution;
use FocusGoal::{LowerAtLeast, UpperAtMost};

fn config(goal: FocusGoal) -> FrontierConfig {
    FrontierConfig {
        focus: FocusTarget::Pair(0, 0),
        focus_goal: Some(goal),
        selection_policy: SelectionPolicy::Security,
        min_gap: 0.,
        ..Default::default()
    }
}

fn root_config(goal: FocusGoal) -> FrontierConfig {
    FrontierConfig {
        focus: FocusTarget::Root,
        ..config(goal)
    }
}

fn unit_solution() -> MatrixSolution {
    MatrixSolution {
        value: 0.,
        p1: vec![1.],
        p2: vec![1.],
    }
}

fn check_root_fallback(arena: &ChunkedArena, id: NodeId, goal: FocusGoal) {
    let cfg = root_config(goal);
    let ordinary = FrontierConfig {
        focus_goal: None,
        ..cfg
    };
    let mut scratch = FrontierScratch::new();
    let expected = select_frontier(arena, id, &ordinary, &mut FrontierScratch::new());
    assert!(expected.is_some());
    assert_eq!(select_frontier(arena, id, &cfg, &mut scratch), expected);
    assert_eq!(scratch.focus_turn, 1);
    // A lower-directed retry leaves the ordinary direction clock untouched.
    assert_eq!(
        scratch.proof_turn,
        u32::from(matches!(goal, UpperAtMost(_)))
    );
}

fn matrix(arena: &ChunkedArena, id: NodeId) -> std::sync::RwLockWriteGuard<'_, NodeMatrix> {
    arena.get(id).matrix.get().unwrap().write().unwrap()
}

fn edge(arena: &ChunkedArena, parent: NodeId, child: NodeId) {
    let mut m = matrix(arena, parent);
    let gid = m.get_or_create_group(0, 0).0;
    m.group_mut(gid).outcomes = Some(vec![BoundedOutcome::concrete_interned(1., child, 0)]);
}

fn pick(
    arena: &ChunkedArena,
    id: NodeId,
    config: &FrontierConfig,
) -> Option<(usize, usize, FocusGoal)> {
    let node = arena.get(id);
    let m = node.matrix.get().unwrap().read().unwrap();
    let goal = ResidualGoal(config.focus_goal?);
    let scratch = FrontierScratch::new();
    let (c, target) = scan::with_scan!(&m, |scan| residual::choose(
        arena, node, &scan, config, &scratch, goal,
    ))?;
    Some((c.i, c.j, target.0))
}

#[test]
fn mixed_witness_checks_off_support_replies_and_strict_refutation_in_both_orientations() {
    let arena = ChunkedArena::new();
    for lower in [false, true] {
        let id = if lower {
            node_with_matrix(&arena, 2, 3, 90)
        } else {
            node_with_matrix(&arena, 3, 2, 90)
        };
        let goal = if lower {
            LowerAtLeast(-0.25)
        } else {
            UpperAtMost(0.25)
        };
        let cfg = root_config(goal);
        let reply = |m: &mut NodeMatrix, r: usize, lo: f64, hi: f64| {
            for k in 0..2 {
                if lower {
                    m.set_test_bounds(k * 3 + r, [-hi, -lo]);
                } else {
                    m.set_test_bounds(r * 2 + k, [lo, hi]);
                }
            }
        };
        {
            let mut m = matrix(&arena, id);
            // The supported reply meets the goal exactly. Only reply 1
            // needs work, although it has zero weight in this solution.
            reply(&mut m, 0, -1., 0.25);
            reply(&mut m, 2, 0.25, 0.25);
            let mix = vec![0.25, 0.75];
            let pure = vec![1., 0., 0.];
            if lower {
                m.lower_solution = Some(MatrixSolution {
                    value: -1.,
                    p1: mix,
                    p2: pure,
                });
            } else {
                m.upper_solution = Some(MatrixSolution {
                    value: 1.,
                    p1: pure,
                    p2: mix,
                });
            }
        }
        let target = if lower {
            LowerAtLeast(0.)
        } else {
            UpperAtMost(0.)
        };
        assert_eq!(pick(&arena, id, &cfg), Some((1, 1, target)));
        assert!(
            matches!(select_frontier(&arena, id, &cfg, &mut FrontierScratch::new()),
            Some(FrontierAction::ExpandCell {node, i: 1, j: 1, ..}) if node == id)
        );
        // Equality on the opposite endpoint is still pending.
        reply(&mut matrix(&arena, id), 2, 0.25, 0.5);
        assert_eq!(pick(&arena, id, &cfg), Some((1, 1, target)));
        reply(&mut matrix(&arena, id), 2, 0.25_f64.next_up(), 0.5);
        assert_eq!(pick(&arena, id, &cfg), None);
        check_root_fallback(&arena, id, goal);
    }
}

#[test]
fn invalid_or_uninformative_witness_leaves_the_node_to_ordinary_selection() {
    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 1, 1, 100);
    let id = node_with_matrix(&arena, 1, 2, 90);
    edge(&arena, root, id);
    let cfg = config(UpperAtMost(0.));
    let witness = |p2| MatrixSolution {
        value: 1.,
        p1: vec![1.],
        p2,
    };
    check_root_fallback(&arena, id, UpperAtMost(0.));
    matrix(&arena, id).upper_solution = Some(witness(vec![0.5, 0.5]));
    check_root_fallback(&arena, id, UpperAtMost(0.));
    assert_eq!(pick(&arena, id, &cfg), None);
    matrix(&arena, id).set_test_bounds(1, [0.75, 0.75]);
    for weights in [
        vec![],
        vec![1.],
        vec![0.5, 0.],
        vec![f64::NAN, 1.],
        vec![-0.5, 1.5],
        vec![0., 1.],
    ] {
        matrix(&arena, id).upper_solution = Some(witness(weights));
        check_root_fallback(&arena, id, UpperAtMost(0.));
        assert_eq!(pick(&arena, id, &cfg), None);
        assert!(
            matches!(select_frontier(&arena, root, &cfg, &mut FrontierScratch::new()),
            Some(FrontierAction::ExpandCell {node, i: 0, j: 0, ..}) if node == id)
        );
    }
}

#[test]
fn sparse_positive_weights_respect_virtual_loss_and_worker_ties() {
    let arena = ChunkedArena::new();
    let id = node_with_matrix(&arena, 1, 160, 90);
    let mut weights = vec![0.; 160];
    weights[3] = 0.5;
    weights[159] = 0.5;
    {
        let mut m = matrix(&arena, id);
        m.set_test_bounds(0, [0., 0.]);
        m.upper_solution = Some(MatrixSolution {
            value: 1.,
            p1: vec![1.],
            p2: weights,
        });
    }
    let counters = arena
        .get(id)
        .concurrency
        .get_or_init(|| CellConcurrency::new(1, 160));
    let mut cfg = config(UpperAtMost(0.));
    cfg.virtual_loss = true;
    for worker in 1..=8 {
        cfg.worker_id = worker;
        let first = if scan::tie_break(&cfg, 0, 3) > scan::tie_break(&cfg, 0, 159) {
            3
        } else {
            159
        };
        assert_eq!(pick(&arena, id, &cfg), Some((0, first, UpperAtMost(-1.))));
        let _guard = counters.enter_in_flight(0, first);
        assert_eq!(
            pick(&arena, id, &cfg),
            Some((0, 162 - first, UpperAtMost(-1.)))
        );
    }
}

#[test]
fn paired_passes_stagger_guidance_and_only_the_winning_witness_bypasses_unknown_siblings() {
    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 1, 1, 100);
    let mid = node_with_matrix(&arena, 1, 2, 90);
    let leaf = node_with_matrix(&arena, 1, 1, 80);
    edge(&arena, root, mid);
    edge(&arena, mid, leaf);
    {
        let mut m = matrix(&arena, mid);
        m.set_test_bounds(1, [-0.25, 1.]);
        m.lower_solution = Some(MatrixSolution {
            value: -1.,
            p1: vec![1.],
            p2: vec![1., 0.],
        });
        m.upper_solution = Some(MatrixSolution {
            value: 1.,
            p1: vec![1.],
            p2: vec![1., 0.],
        });
    }
    for (start, mut cfg) in [
        (root, config(UpperAtMost(0.))),
        (mid, root_config(UpperAtMost(0.))),
        (root, config(LowerAtLeast(-0.25))),
        (mid, root_config(LowerAtLeast(-0.25))),
    ] {
        for worker_id in 0..4 {
            cfg.worker_id = worker_id;
            let mut scratch = FrontierScratch::new();
            scratch.focus_turn = u32::MAX - 2;
            for _ in 0..8 {
                let before = scratch.focus_turn;
                let turn = before.wrapping_add(worker_id as u32);
                let guided = match cfg.focus_goal.unwrap() {
                    LowerAtLeast(_) => turn % 8 < 7,
                    UpperAtMost(_) => turn % 4 < 2,
                };
                let action = select_frontier(&arena, start, &cfg, &mut scratch);
                let expected = if guided { leaf } else { mid };
                assert!(
                    matches!(action, Some(FrontierAction::ExpandCell { node, .. }) if node == expected)
                );
                assert_eq!(scratch.focus_turn, before.wrapping_add(1));
            }
        }
    }
}

#[test]
fn a_dead_end_through_a_cycle_replays_the_same_turn_with_a_clean_path() {
    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 1, 1, 100);
    let cycle = node_with_matrix(&arena, 1, 1, 90);
    let live = node_with_matrix(&arena, 1, 1, 80);
    edge(&arena, cycle, root);
    {
        let mut m = matrix(&arena, root);
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![
            BoundedOutcome::concrete_interned(0.25, cycle, 0),
            BoundedOutcome::concrete_interned(0.75, live, 0),
        ]);
    }
    // A deficit of 0.25 ties the two outcomes, sending the guided pass
    // down the first one. The ordinary retry prefers the larger mass.
    matrix(&arena, root).upper_solution = Some(unit_solution());
    for cfg in [config(UpperAtMost(0.75)), root_config(UpperAtMost(0.75))] {
        let mut scratch = FrontierScratch::new();
        let mut path = vec![];
        let action = select_frontier_with_path(&arena, root, &cfg, &mut scratch, &mut path);
        assert!(matches!(action, Some(FrontierAction::ExpandCell {node, ..}) if node == live));
        assert_eq!(scratch.focus_turn, 1);
        assert_eq!(path, [(root, 0, 0), (live, 0, 0)]);
        assert!(!arena.get(cycle).is_dirty());
        assert!(!scratch.child_scratch.path.contains(&cycle));
        assert_eq!(
            scratch.proof_turn,
            u32::from(cfg.focus == FocusTarget::Root)
        );
    }
}

#[test]
fn concurrent_leaf_publication_requests_a_refresh_of_the_stale_descendant() {
    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 1, 1, 100);
    let mid = node_with_matrix(&arena, 1, 2, 90);
    let leaf = node_with_matrix(&arena, 1, 1, 80);
    edge(&arena, root, mid);
    edge(&arena, mid, leaf);
    {
        let mut m = matrix(&arena, mid);
        m.set_test_bounds(1, [1., 1.]);
        m.upper_solution = Some(MatrixSolution {
            value: 1.,
            p1: vec![1.],
            p2: vec![1., 0.],
        });
    }
    let cfg = config(UpperAtMost(0.));
    std::thread::scope(|scope| {
        let guard = matrix(&arena, mid);
        let worker =
            scope.spawn(|| select_frontier(&arena, root, &cfg, &mut FrontierScratch::new()));
        arena.get(leaf).bound.update_lower(1., 1, 0, false);
        drop(guard);
        assert_eq!(
            worker.join().unwrap(),
            Some(FrontierAction::RefreshOnly { node: mid })
        );
    });
    assert!(arena.get(mid).is_dirty());
    assert_eq!(matrix(&arena, mid).dirty_groups, [0]);
}

#[test]
fn two_parents_propagate_conflicting_targets_through_the_same_descendant() {
    let arena = ChunkedArena::new();
    let shared = node_with_matrix(&arena, 2, 2, 70);
    let a = node_with_matrix(&arena, 1, 1, 90);
    let b = node_with_matrix(&arena, 1, 1, 80);
    edge(&arena, a, shared);
    edge(&arena, b, shared);
    matrix(&arena, a).upper_solution = Some(unit_solution());
    matrix(&arena, b).lower_solution = Some(unit_solution());
    {
        let mut m = matrix(&arena, shared);
        m.set_test_bounds(0, [-0.375, 0.375]);
        let solution = MatrixSolution {
            value: 0.,
            p1: vec![1., 0.],
            p2: vec![1., 0.],
        };
        m.upper_solution = Some(solution.clone());
        m.lower_solution = Some(solution);
    }
    std::thread::scope(|scope| {
        for (root, goal, expected) in [
            (a, UpperAtMost(-0.25), (1, 0)),
            (b, LowerAtLeast(0.25), (0, 1)),
        ] {
            let arena = &arena;
            scope.spawn(move || {
                for cfg in [config(goal), root_config(goal)]
                    .into_iter()
                    .cycle()
                    .take(16)
                {
                    let action = select_frontier(arena, root, &cfg, &mut FrontierScratch::new());
                    assert!(
                        matches!(action, Some(FrontierAction::ExpandCell {node, i, j, ..})
                        if node == shared && (i, j) == expected)
                    );
                }
            });
        }
    });
}

#[test]
fn ordinary_retry_uses_the_first_local_direction_and_charges_only_its_path() {
    use std::sync::atomic::Ordering::Relaxed;

    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 1, 1, 100);
    let mid = node_with_matrix(&arena, 6, 6, 90);
    let branch = node_with_matrix(&arena, 6, 6, 80);
    let cycle = node_with_matrix(&arena, 1, 1, 70);
    edge(&arena, root, mid);
    edge(&arena, branch, cycle);
    edge(&arena, cycle, root);
    {
        // Guidance ends here. The only open cell probes the cycle.
        let mut m = matrix(&arena, branch);
        for idx in 1..36 {
            m.set_test_bounds(idx, [0., 0.]);
        }
    }
    {
        let mut m = matrix(&arena, mid);
        // Ordinary upper and lower proofs choose (1,0) and (0,1).
        m.set_test_bounds(0, [-0.1, 0.1]);
        for k in 1..6 {
            let endpoint = if k == 1 { 0.4 } else { 0.2 };
            m.set_test_bounds(k, [-endpoint, 0.9]);
            m.set_test_bounds(k * 6, [-0.9, endpoint]);
        }
        // The witness instead needs (1,2) to reach its upper target.
        m.set_test_bounds(2, [-0.2, 0.75]);
        for k in 2..6 {
            m.set_test_bounds(k * 6 + 2, [-1., 0.75]);
        }
        let gid = m.get_or_create_group(1, 2).0;
        m.group_mut(gid).outcomes = Some(vec![BoundedOutcome::concrete_interned(1., branch, 0)]);
        m.upper_solution = Some(MatrixSolution {
            value: 1.,
            p1: vec![0., 1., 0., 0., 0., 0.],
            p2: vec![0., 0., 1., 0., 0., 0.],
        });
    }
    let cfg = config(UpperAtMost(0.75));
    let mut scratch = FrontierScratch::new();
    let mut path = Vec::new();
    let action = select_frontier_with_path(&arena, root, &cfg, &mut scratch, &mut path);
    assert!(
        matches!(action, Some(FrontierAction::ExpandCell { node, i: 1, j: 0, .. }) if node == mid)
    );
    assert_eq!(path, [(root, 0, 0), (mid, 1, 0)]);
    assert_eq!(scratch.focus_turn, 1);
    {
        let m = matrix(&arena, mid);
        assert_eq!(m.local_visit_turn.load(Relaxed), 1);
        assert_eq!(m.col_stall_probes[2].load(Relaxed), 0);
    }
    let m = matrix(&arena, branch);
    assert_eq!(m.local_visit_turn.load(Relaxed), 0);
    assert_eq!(m.col_stall_probes[0].load(Relaxed), 0);
    assert_eq!(m.group(0).probes.load(Relaxed), 0);
    assert_eq!(m.row_opaque_probes[0].load(Relaxed), 0);
    assert_eq!(m.col_opaque_probes[0].load(Relaxed), 0);
    drop(m);

    // Give the same witness a live path. Commit each visit exactly once.
    let live = node_with_matrix(&arena, 1, 1, 60);
    edge(&arena, branch, live);
    let action = select_frontier(&arena, root, &cfg, &mut FrontierScratch::new());
    assert!(matches!(action, Some(FrontierAction::ExpandCell { node, .. }) if node == live));
    let m = matrix(&arena, branch);
    assert_eq!(m.local_visit_turn.load(Relaxed), 1);
    assert_eq!(m.col_stall_probes[0].load(Relaxed), 1);
    assert_eq!(m.group(0).probes.load(Relaxed), 1);
    assert_eq!(m.row_opaque_probes[0].load(Relaxed), 1);
    assert_eq!(m.col_opaque_probes[0].load(Relaxed), 1);
}

#[test]
fn mixed_root_allocates_to_the_cell_then_the_matching_hp_corner() {
    use crate::solver::signatures::MonotoneBoxData;
    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 2, 2, 100);
    let lo = node_with_matrix(&arena, 1, 1, 80);
    let hi = node_with_matrix(&arena, 1, 1, 90);
    {
        let mut m = matrix(&arena, root);
        let mut outcome = BoundedOutcome::monotone_box(
            MonotoneBoxData {
                prob: 1.,
                faint_mask: 0,
                lower_req_no_faint_mask: 0,
                lower_req_no_drain: false,
                upper_req_no_faint_mask: 0,
                upper_req_no_drain: false,
                base_state: Default::default(),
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
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![outcome]);
        for idx in 1..4 {
            m.set_test_bounds(idx, [0., 0.]);
        }
        let mix = vec![0.5, 0.5];
        let pure = vec![0., 1.];
        m.lower_solution = Some(MatrixSolution {
            value: 0.,
            p1: mix.clone(),
            p2: pure.clone(),
        });
        m.upper_solution = Some(MatrixSolution {
            value: 0.,
            p1: pure,
            p2: mix,
        });
    }
    let node = arena.get(root);
    for (goal, child, expected) in [
        (UpperAtMost(0.25), hi, UpperAtMost(0.5)),
        (LowerAtLeast(-0.25), lo, LowerAtLeast(-0.5)),
    ] {
        for selection_policy in [
            SelectionPolicy::Joint,
            SelectionPolicy::Security,
            SelectionPolicy::Auto,
        ] {
            let cfg = FrontierConfig {
                selection_policy,
                ..root_config(goal)
            };
            let mut scratch = FrontierScratch::new();
            let mut proof = descend::Proof::new(Some(ResidualGoal(goal)));
            let mut path = vec![];
            let next = descend::plan_node(
                &arena,
                node,
                root,
                root,
                node.bound.read(),
                &cfg,
                &mut scratch,
                &mut proof,
                &mut path,
            );
            assert_eq!(path, [(root, 0, 0)]);
            assert!(
                matches!(next, Some(Next::Descend(id, Some(ResidualGoal(target))))
                if id == child && target == expected)
            );
        }
    }
}

#[test]
fn failed_guided_root_replays_ordinary_scheduling_without_charging_the_cycle() {
    use std::sync::atomic::Ordering::Relaxed;
    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 1, 2, 100);
    let cycle = node_with_matrix(&arena, 6, 6, 90);
    let back = node_with_matrix(&arena, 1, 1, 80);
    edge(&arena, root, cycle);
    edge(&arena, cycle, back);
    edge(&arena, back, root);
    for idx in 1..36 {
        matrix(&arena, cycle).set_test_bounds(idx, [0., 0.]);
    }
    {
        let mut m = matrix(&arena, root);
        m.set_test_bounds(1, [-0.5, 1.]);
        m.upper_solution = Some(MatrixSolution {
            value: 1.,
            p1: vec![1.],
            p2: vec![1., 0.],
        });
        m.lower_solution = Some(MatrixSolution {
            value: -1.,
            p1: vec![1.],
            p2: vec![0., 1.],
        });
        refresh_axis_stats(&mut m);
    }
    for selection_policy in [
        SelectionPolicy::Auto,
        SelectionPolicy::Security,
        SelectionPolicy::Joint,
    ] {
        let cfg = FrontierConfig {
            selection_policy,
            max_nodes: 1,
            ..root_config(UpperAtMost(0.))
        };
        let ordinary = FrontierConfig {
            focus_goal: None,
            ..cfg
        };
        let initial = || FrontierScratch {
            proof_turn: 7,
            auto_joint: true,
            auto_joint_root_width: 0.5,
            mono_corner_turn: 3,
            ..Default::default()
        };
        let mut expected = initial();
        let mut actual = initial();
        let mut path = vec![];
        let action = select_frontier(&arena, root, &ordinary, &mut expected);
        assert!(matches!(
            action,
            Some(FrontierAction::ExpandCell { j: 1, .. })
        ));
        assert_eq!(
            select_frontier_with_path(&arena, root, &cfg, &mut actual, &mut path),
            action
        );
        assert_eq!(path, [(root, 0, 1)]);
        assert_eq!(actual.focus_turn, 1);
        assert_eq!(actual.proof_turn, expected.proof_turn);
        assert_eq!(actual.auto_joint, expected.auto_joint);
        assert_eq!(actual.auto_joint_root_width, expected.auto_joint_root_width);
        assert_eq!(actual.mono_corner_turn, expected.mono_corner_turn);
        assert_eq!(actual.child_scratch.path, expected.child_scratch.path);
        assert_eq!(
            actual.child_scratch.limit_reached,
            expected.child_scratch.limit_reached
        );
        assert!(actual.child_scratch.groups.is_empty());
        let m = matrix(&arena, cycle);
        assert_eq!(m.local_visit_turn.load(Relaxed), 0);
        assert_eq!(m.group(0).probes.load(Relaxed), 0);
    }
}
