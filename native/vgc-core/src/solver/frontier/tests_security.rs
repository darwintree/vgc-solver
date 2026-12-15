use super::*;
use crate::solver::frontier::policy::{choose_direction, refresh_axis_stats};
use crate::solver::matrix::MatrixSolution;

fn set_endpoint(matrix: &mut NodeMatrix, idx: usize, side: usize, value: f64) {
    let mut bounds = matrix.cells.bounds(idx);
    bounds[side] = value;
    matrix.set_test_bounds(idx, bounds);
}

fn lower_pick(matrix: &NodeMatrix, worker_id: usize, target: f64) -> usize {
    let cfg = FrontierConfig {
        focus_goal: Some(crate::solver::frontier::FocusGoal::LowerAtLeast(target)),
        selection_policy: SelectionPolicy::Security,
        worker_id,
        ..Default::default()
    };
    choose(
        &ChunkedArena::new(),
        &cfg,
        matrix,
        None,
        true,
        &mut FrontierScratch::new(),
        BoundSnapshot::default_unbounded(),
        true,
    )
    .unwrap()
    .i
}

#[test]
fn lower_row_counts_fractional_progress_and_keeps_probe_pressure_after_tiny_ticks() {
    let mut matrix = NodeMatrix::new(6, 6);
    for j in 0..5 {
        set_endpoint(&mut matrix, j, 0, -0.9998);
    }
    set_endpoint(&mut matrix, 6, 0, -0.95);
    refresh_axis_stats(&mut matrix);
    assert_eq!(lower_pick(&matrix, 0, -0.9), 1);
    matrix.row_opaque_probes[0].store(128, Ordering::Relaxed);
    assert_eq!(lower_pick(&matrix, 0, -0.9), 1);

    // Even against a fresh row, a tiny lead need not justify more probes.
    set_endpoint(&mut matrix, 6, 0, -1.);
    refresh_axis_stats(&mut matrix);
    assert_eq!(lower_pick(&matrix, 0, -0.9), 1);
    matrix.row_opaque_probes[0].store(0, Ordering::Relaxed);
    matrix.row_stall_probes[0].store(128, Ordering::Relaxed);
    assert_eq!(lower_pick(&matrix, 0, -0.9), 1);
}

#[test]
fn lower_progress_caps_surplus_and_prefers_more_replies_at_threshold_on_a_tie() {
    let mut matrix = NodeMatrix::new(6, 6);
    set_endpoint(&mut matrix, 0, 0, 1.);
    set_endpoint(&mut matrix, 6, 0, -0.625);
    set_endpoint(&mut matrix, 7, 0, -0.625);
    refresh_axis_stats(&mut matrix);
    assert_eq!(lower_pick(&matrix, 0, -0.5), 1);
    set_endpoint(&mut matrix, 7, 0, -0.875);
    refresh_axis_stats(&mut matrix);
    assert_eq!(lower_pick(&matrix, 1, -0.5), 0);
}

#[test]
fn lower_goal_spreads_tied_rows_across_odd_workers_and_discounts_observed_work() {
    use crate::solver::arena::BoundedOutcome;
    use crate::solver::signatures::{box_format::lazy_tail_bucket, SolverTransitionOutcome};
    let mut matrix = NodeMatrix::new(2, 16);
    assert_ne!(lower_pick(&matrix, 1, 0.), lower_pick(&matrix, 3, 0.));
    let gid = matrix.get_or_create_group(0, 0).0;
    let item = SolverTransitionOutcome::Concrete {
        prob: 1. / 64.,
        state: Default::default(),
        faint_mask: 0,
    };
    let SolverTransitionOutcome::MonotoneBox(tail) = lazy_tail_bucket(vec![item; 64]).unwrap()
    else {
        unreachable!()
    };
    matrix.group_mut(gid).outcomes = Some(vec![BoundedOutcome::monotone_box(tail)]);
    assert_eq!(lower_pick(&matrix, 0, 0.), 1);
    let leaf = BoundedOutcome::concrete_lazy(1. / 64., crate::state::PersistentState::default(), 0);
    matrix.group_mut(gid).outcomes = Some(vec![leaf; 64]);
    assert_eq!(lower_pick(&matrix, 0, 0.), 1);
    matrix.group_mut(gid).outcomes = Some(vec![BoundedOutcome::concrete_lazy(
        1.,
        crate::state::PersistentState::default(),
        0,
    )]);
    matrix.group_mut(gid).next_outcome_uid = 65;
    assert_eq!(lower_pick(&matrix, 0, 0.), 1);
}

#[test]
fn alternative_requires_a_majority_against_the_current_incumbent() {
    for lower in [true, false] {
        let mut matrix = NodeMatrix::new(7, 7);
        // The first line has a higher sum but only three useful replies.
        for (a, values) in [(1, &[1., 1., 1.][..]), (2, &[-0.2; 4]), (3, &[0.1; 4])] {
            for (b, &v) in values.iter().enumerate() {
                if lower {
                    set_endpoint(&mut matrix, a * 7 + b, 0, v);
                } else {
                    set_endpoint(&mut matrix, b * 7 + a, 1, -v);
                }
            }
        }
        refresh_axis_stats(&mut matrix);
        let mut bound = BoundSnapshot::default_unbounded();
        let pick = |b| Axis::new(&matrix, b, lower, None).alternative(0, 0.04);
        assert_eq!(pick(bound), Some(3));
        if lower {
            bound.lower = 0.2;
        } else {
            bound.upper = -0.2;
        }
        assert_eq!(pick(bound), None);
    }
}

#[test]
fn one_sided_focus_preserves_counter_probes() {
    for lower in [true, false] {
        let mut matrix = NodeMatrix::new(6, 6);
        matrix.prior = Some(Box::new(crate::solver::prior::Prior {
            guide_axes: true,
            row: vec![1. / 6.; 6],
            col: vec![1. / 6.; 6],
            value: if lower { 0.9 } else { -0.9 },
            cells: vec![0.; 36],
        }));
        let mut bound = BoundSnapshot::default_unbounded();
        assert!(!Axis::new(&matrix, bound, lower, None).focused);
        if lower {
            bound.lower = 0.1;
        } else {
            bound.upper = -0.1;
        }
        assert!(!Axis::new(&matrix, bound, lower, None).focused);
        let prior = matrix.prior.as_mut().unwrap();
        let weights = if lower {
            &mut prior.row
        } else {
            &mut prior.col
        };
        weights.fill(0.08);
        weights[0] = 0.6;
        let mut scratch = FrontierScratch::new();
        let cfg = FrontierConfig::default();
        for t in 1..=16 {
            scratch.begin_turn();
            assert_eq!(
                choose_direction(&cfg, &matrix, bound, &mut scratch),
                lower ^ (t == 16)
            );
        }
        assert!(Axis::new(&matrix, bound, lower, None).focused);
        assert!(!Axis::new(&matrix, bound, !lower, None).focused);
        if lower {
            bound.lower = -0.1;
        } else {
            bound.upper = 0.1;
        }
        assert!(!Axis::new(&matrix, bound, lower, None).focused);
    }
}

#[test]
fn large_matrix_virtual_loss_prefers_idle_refutation_and_diversifies_busy_cells() {
    for lower in [true, false] {
        let arena = ChunkedArena::new();
        let mut matrix = NodeMatrix::new(6, 6);
        if lower {
            // Row 0 has a narrow refutation reply at col 1 ([-1.0, -0.84], gap = 0.16).
            set_endpoint(&mut matrix, 1, 1, -0.84);
        } else {
            // Col 0 has a narrow refutation reply at row 1 ([0.84, 1.0], gap = 0.16).
            set_endpoint(&mut matrix, 6, 0, 0.84);
        }
        refresh_axis_stats(&mut matrix);
        let bound = BoundSnapshot::default_unbounded();
        let axis = Axis::new(&matrix, bound, lower, None);
        let conc = CellConcurrency::new(6, 6);
        let cfg = FrontierConfig {
            virtual_loss: true,
            worker_id: 1,
            ..FrontierConfig::default()
        };

        let empty = FxHashSet::default();
        let target = if lower { (0, 1) } else { (1, 0) };
        let idle = axis
            .response(&arena, &cfg, Some(&conc), 0, cfg.scheduler_width, &empty)
            .unwrap();
        assert_eq!((idle.i, idle.j), target);

        {
            let _busy = conc.enter_in_flight(target.0, target.1);
            let diverted = axis
                .response(&arena, &cfg, Some(&conc), 0, cfg.scheduler_width, &empty)
                .unwrap();
            assert_ne!((diverted.i, diverted.j), target);
        }

        assert!(conc.try_claim_expand(target.0, target.1));
        let diverted_expand = axis
            .response(&arena, &cfg, Some(&conc), 0, cfg.scheduler_width, &empty)
            .unwrap();
        assert_ne!((diverted_expand.i, diverted_expand.j), target);
    }
}

#[test]
fn capped_incumbent_on_flat_opposite_bound_reserves_counter_probes() {
    for lower in [true, false] {
        let mut matrix = NodeMatrix::new(6, 6);
        if lower {
            // Row 0 is the incumbent with floor -0.3 and optimistic cap -0.1 (< +1.0).
            for j in 0..6 {
                set_endpoint(&mut matrix, j, 0, -0.3);
            }
            set_endpoint(&mut matrix, 0, 1, -0.1);
        } else {
            // Col 0 is the incumbent with ceil 0.3 and optimistic cap 0.1 (> -1.0).
            for i in 0..6 {
                set_endpoint(&mut matrix, i * 6, 1, 0.3);
            }
            set_endpoint(&mut matrix, 0, 0, 0.1);
        }
        refresh_axis_stats(&mut matrix);
        let mut bound = BoundSnapshot::default_unbounded();
        if lower {
            bound.lower = -0.3;
        } else {
            bound.upper = 0.3;
        }
        let cfg = FrontierConfig {
            scheduler_width: 0.04,
            ..FrontierConfig::default()
        };
        let mut scratch = FrontierScratch::new();
        for t in 1..=24 {
            scratch.begin_turn();
            let expected = if t <= 16 { lower } else { lower ^ (t & 3 == 0) };
            assert_eq!(
                choose_direction(&cfg, &matrix, bound, &mut scratch),
                expected
            );
        }
    }
}

#[test]
fn small_matrix_breaks_flat_ties_by_optimistic_cap() {
    // Upper proof on a 2x4 matrix: all columns have flat ceil=1.0, but col 1 has a lower optimistic cap.
    let mut matrix = NodeMatrix::new(2, 4);
    set_endpoint(&mut matrix, 0, 0, 0.94);
    set_endpoint(&mut matrix, 1, 0, 0.90);
    set_endpoint(&mut matrix, 2, 0, 0.94);
    set_endpoint(&mut matrix, 3, 0, 0.94);
    refresh_axis_stats(&mut matrix);
    let mut bound = BoundSnapshot::default_unbounded();
    bound.lower = 0.90;
    let axis = Axis::new(&matrix, bound, false, None);
    assert_eq!(axis.select(0.04, Some(1)), 1);

    // Lower proof mirror on a 4x2 matrix: all rows have flat floor=-1.0, row 1 has higher optimistic cap.
    let mut matrix = NodeMatrix::new(4, 2);
    set_endpoint(&mut matrix, 0, 1, -0.94);
    set_endpoint(&mut matrix, 2, 1, -0.90);
    set_endpoint(&mut matrix, 4, 1, -0.94);
    set_endpoint(&mut matrix, 6, 1, -0.94);
    refresh_axis_stats(&mut matrix);
    let mut bound = BoundSnapshot::default_unbounded();
    bound.upper = -0.90;
    let axis = Axis::new(&matrix, bound, true, None);
    assert_eq!(axis.select(0.04, Some(1)), 1);
}

#[test]
fn one_sided_pure_on_wide_root_keeps_even_workers_probing_pure_side() {
    for pure_is_upper in [true, false] {
        let mut matrix = NodeMatrix::new(6, 6);
        let uniform = vec![1. / 6.; 6];
        let mut pure = vec![0.; 6];
        pure[0] = 1.0;
        let mut bound = BoundSnapshot::default_unbounded();
        if pure_is_upper {
            // Lower is mixed (-0.70 > pure -1.00), upper is still pure (+0.85 == pure +0.85).
            for i in 0..6 {
                set_endpoint(&mut matrix, i * 6, 1, 0.85);
            }
            refresh_axis_stats(&mut matrix);
            matrix.lower_solution = Some(MatrixSolution {
                value: -0.70,
                p1: uniform.clone(),
                p2: uniform.clone(),
            });
            matrix.upper_solution = Some(MatrixSolution {
                value: 0.85,
                p1: pure.clone(),
                p2: pure.clone(),
            });
            bound.lower = -0.70;
            bound.upper = 0.85;
        } else {
            // Upper is mixed (+0.70 < pure +1.00), lower is still pure (-0.85 == pure -0.85).
            for j in 0..6 {
                set_endpoint(&mut matrix, j, 0, -0.85);
            }
            refresh_axis_stats(&mut matrix);
            matrix.lower_solution = Some(MatrixSolution {
                value: -0.85,
                p1: pure.clone(),
                p2: pure.clone(),
            });
            matrix.upper_solution = Some(MatrixSolution {
                value: 0.70,
                p1: uniform.clone(),
                p2: uniform.clone(),
            });
            bound.lower = -0.85;
            bound.upper = 0.70;
        }
        let even_cfg = FrontierConfig {
            worker_id: 0,
            ..FrontierConfig::default()
        };
        let odd_cfg = FrontierConfig {
            worker_id: 1,
            ..FrontierConfig::default()
        };
        assert!(probe_pure(&even_cfg, &matrix, bound, true));
        assert!(!probe_pure(&odd_cfg, &matrix, bound, true));

        let mut scratch = FrontierScratch::new();
        let mut toward_pure = 0usize;
        for _ in 0..8 {
            scratch.begin_turn();
            let dir_lower = choose_direction(&even_cfg, &matrix, bound, &mut scratch);
            if dir_lower != pure_is_upper {
                toward_pure += 1;
            }
        }
        assert_eq!(toward_pure, 6);

        // Once width narrows to <= 1.0, both endpoints are tight enough for Joint.
        if pure_is_upper {
            bound.lower = -0.10;
        } else {
            bound.upper = 0.10;
        }
        assert!(!probe_pure(&even_cfg, &matrix, bound, true));
    }
}

#[test]
fn near_closed_pure_incumbent_extends_stall_budget_before_rotating() {
    let mut matrix = NodeMatrix::new(6, 6);
    for j in 0..6 {
        set_endpoint(&mut matrix, j, 0, 0.90);
    }
    refresh_axis_stats(&mut matrix);
    let mut bound = BoundSnapshot::default_unbounded();
    bound.lower = 0.90;
    // Past the normal 8x proven step (6 * 8 = 48 -> min 64), but well inside 64x (384).
    matrix.row_stall_probes[0].store(200, Ordering::Relaxed);
    let axis = Axis::new(&matrix, bound, true, None);
    assert_eq!(axis.select(0.04, Some(19)), 0);
}

#[test]
fn prior_guided_wide_root_requires_warmup_before_blocker_hijack() {
    let mut matrix = NodeMatrix::for_node(20, 20, true);
    let mut row_prior = vec![0.0; 20];
    row_prior[5] = 0.8;
    matrix.prior = Some(Box::new(crate::solver::prior::Prior {
        guide_axes: true,
        row: row_prior,
        col: vec![0.05; 20],
        value: 0.8,
        cells: vec![0.0; 400],
    }));
    // Row 5 clears 1 reply first; odd hedging worker (no prior) should stay on row 0
    // while row 5 has fewer than 8 cleared replies, then join row 5 once it clears 8.
    set_endpoint(&mut matrix, 5 * 20, 0, 0.5);
    refresh_axis_stats(&mut matrix);
    let bound = BoundSnapshot::default_unbounded();
    let odd_axis = Axis::new(&matrix, bound, true, None);
    assert_eq!(odd_axis.select(0.04, Some(1)), 0);
    let even_axis = Axis::new(&matrix, bound, true, matrix.prior.as_deref());
    assert_eq!(even_axis.select(0.04, Some(1)), 5);

    for j in 0..8 {
        set_endpoint(&mut matrix, 5 * 20 + j, 0, 0.5);
    }
    refresh_axis_stats(&mut matrix);
    let odd_after = Axis::new(&matrix, bound, true, None);
    assert_eq!(odd_after.select(0.04, Some(1)), 5);
}

#[test]
fn near_closed_one_sided_root_focuses_15_of_16_turns_on_proven_side() {
    for lower_proven in [true, false] {
        let mut matrix = NodeMatrix::new(6, 6);
        let mut bound = BoundSnapshot::default_unbounded();
        if lower_proven {
            for j in 0..6 {
                set_endpoint(&mut matrix, j, 0, 0.90);
                set_endpoint(&mut matrix, j, 1, 0.99);
            }
            bound.lower = 0.90;
        } else {
            for i in 0..6 {
                set_endpoint(&mut matrix, i * 6, 1, -0.90);
                set_endpoint(&mut matrix, i * 6, 0, -0.99);
            }
            bound.upper = -0.90;
        }
        refresh_axis_stats(&mut matrix);
        let cfg = FrontierConfig {
            scheduler_width: 0.04,
            ..FrontierConfig::default()
        };
        let mut scratch = FrontierScratch::new();
        let mut toward_proven = 0usize;
        for _ in 0..16 {
            scratch.begin_turn();
            if choose_direction(&cfg, &matrix, bound, &mut scratch) == lower_proven {
                toward_proven += 1;
            }
        }
        assert_eq!(toward_proven, 15);
    }
}

#[test]
fn capped_virtual_loss_spreads_near_tied_binding_replies_without_spilling_past_close_line() {
    let arena = ChunkedArena::new();
    let mut matrix = NodeMatrix::new(6, 6);
    // Row 0 proving lower toward +1.0 with tol=0.04 (close_line = 0.96).
    // Col 0 = 0.940 (worst), Col 1 = 0.941 (near-tied binding), Col 2 = 0.980 (already closed).
    set_endpoint(&mut matrix, 0, 0, 0.940);
    set_endpoint(&mut matrix, 1, 0, 0.941);
    for j in 2..6 {
        set_endpoint(&mut matrix, j, 0, 0.980);
    }
    refresh_axis_stats(&mut matrix);
    let mut bound = BoundSnapshot::default_unbounded();
    bound.lower = 0.940;
    let conc = CellConcurrency::new(6, 6);
    let axis = Axis::new(&matrix, bound, true, None);
    let cfg = FrontierConfig {
        virtual_loss: true,
        scheduler_width: 0.04,
        worker_id: 0,
        ..FrontierConfig::default()
    };
    let empty = FxHashSet::default();

    // Idle: picks worst reply (0, 0).
    let idle = axis
        .response(&arena, &cfg, Some(&conc), 0, cfg.scheduler_width, &empty)
        .unwrap();
    assert_eq!((idle.i, idle.j), (0, 0));

    // With 1 worker in flight on (0, 0), eff_endpoint becomes 0.942 > 0.941 -> spreads to (0, 1).
    let _g0 = conc.enter_in_flight(0, 0);
    let spread = axis
        .response(&arena, &cfg, Some(&conc), 0, cfg.scheduler_width, &empty)
        .unwrap();
    assert_eq!((spread.i, spread.j), (0, 1));

    // Even with multiple workers on both (0, 0) and (0, 1), never spills onto already-closed col 2 (0.980).
    let _g0b = conc.enter_in_flight(0, 0);
    let _g1 = conc.enter_in_flight(0, 1);
    let _g1b = conc.enter_in_flight(0, 1);
    let bounded = axis
        .response(&arena, &cfg, Some(&conc), 0, cfg.scheduler_width, &empty)
        .unwrap();
    assert!(
        bounded.j <= 1,
        "must stay on unclosed replies, got col {}",
        bounded.j
    );
}
