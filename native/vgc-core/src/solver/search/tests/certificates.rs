use super::*;
use crate::solver::arena::{BoundedOutcome, NodeId};
use crate::solver::backup::BackupScratch;
use crate::solver::search::{ops, prepare, search};
use crate::solver::signatures::{box_format::lazy_tail_bucket, SolverTransitionOutcome};

fn damage_position() -> StaticContext {
    let mut hit = make_move(
        b"hit",
        TypeId::Normal,
        MoveCategory::Physical,
        20,
        100,
        MoveSpecialKind::Standard,
    );
    // Enumerate the damage rolls as concrete successors. Two hits always win.
    hit.opt_hp_monotone = 3;
    let mut weak = hit.clone();
    weak.base_power = 1;
    make_ctx(
        vec![poke(b"fast", 100, 120, 100, vec![hit])],
        vec![poke(b"slow", 22, 90, 10, vec![weak])],
    )
}

#[test]
fn capped_cell_and_root_intervals_share_the_forced_win() {
    let ctx = damage_position();
    let mut intervals = Vec::new();
    for cap in [2, 3, 4, 8, 50, 10_000] {
        let (mut solver, root, _) = prepare(ctx.clone(), make_state(&ctx), options(cap, 1e-6));
        search(&mut solver, root, |_| {});
        let result = solver.build_result(0.0, 0.0);
        let matrix = solver
            .arena
            .get(solver.root_id)
            .matrix
            .get()
            .unwrap()
            .lock()
            .unwrap();
        let group = matrix.group(matrix.group_id(0, 0).unwrap());
        let retained: f64 = group
            .outcomes
            .as_ref()
            .unwrap()
            .iter()
            .map(|o| o.probability)
            .sum();
        assert!(
            (retained + group.remaining_probability - 1.0).abs() <= 1e-9,
            "cap={cap}"
        );
        if cap == 2 {
            assert!(group.remaining_probability > 0.0 && retained > 0.0);
            assert!(!result.exact);
        }
        if cap == 10_000 {
            assert!(result.exact);
        }
        intervals.push((result.lower_bound, result.upper_bound));
        intervals.push((result.payoff_matrix_lower[0], result.payoff_matrix_upper[0]));
    }
    for &(lo, hi) in &intervals {
        assert!(lo <= hi && hi >= 1.0 - 1e-9, "{intervals:?}");
        assert!(intervals
            .iter()
            .all(|&(l, h)| lo <= h + 1e-9 && l <= hi + 1e-9));
    }
}

#[test]
fn partially_allocated_split_preserves_the_whole_box() {
    let ctx = damage_position();
    let (solver, root, _) = prepare(ctx.clone(), make_state(&ctx), options(2, 1e-6));
    let mut scratch = BackupScratch::new();
    let id = ops::intern_state(&solver, root.clone(), &mut scratch).unwrap();
    ops::initialize_node(&solver, id);
    let lock = solver.arena.get(id).matrix.get().unwrap();
    let pieces = [10, 12].map(|hp| {
        let mut state = root.clone();
        state.sides[1].pokemon[0].hp = hp;
        SolverTransitionOutcome::Concrete {
            prob: 0.5,
            state: state.into(),
            faint_mask: 0,
        }
    });
    let SolverTransitionOutcome::MonotoneBox(data) =
        lazy_tail_bucket(pieces.into(), 1.0, root.into())
    else {
        unreachable!()
    };
    let gid = {
        let mut matrix = lock.lock().unwrap();
        let gid = matrix.get_or_create_group(0, 0).0;
        matrix.group_mut(gid).outcomes = Some(vec![BoundedOutcome::monotone_box(data)]);
        gid
    };
    assert!(!ops::split_outcome(&solver, id, gid, 0, &mut scratch));
    assert_eq!(solver.stop_reason().as_deref(), Some("max_nodes"));
    let matrix = lock.lock().unwrap();
    let outcomes = matrix.group(gid).outcomes.as_ref().unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].probability, 1.0);
    assert_eq!(
        outcomes[0]
            .box_data
            .as_ref()
            .unwrap()
            .tail
            .as_ref()
            .unwrap()
            .len(),
        2
    );
}

fn large_position() -> StaticContext {
    let moves = [20, 25, 30, 35].map(|bp| {
        make_move(
            &[bp],
            TypeId::Normal,
            MoveCategory::Physical,
            bp.into(),
            85,
            MoveSpecialKind::Standard,
        )
    });
    let team = |speed| {
        (0..3)
            .map(|i| poke(&[i], 100, speed, 100, moves.to_vec()))
            .collect()
    };
    make_ctx(team(100), team(90))
}

#[test]
fn small_descendants_of_large_roots_keep_lazy_successors() {
    let ctx = large_position();
    let state = make_state(&ctx);
    let (solver, mut state, _) = prepare(ctx, state, options(100, 0.04));
    let mut scratch = BackupScratch::new();
    let root = ops::intern_state(&solver, state.clone(), &mut scratch).unwrap();
    ops::initialize_node(&solver, root);
    assert!(crate::solver::search::frontier_config(&solver).root_is_large_matrix);

    // Losing the benches shrinks the 6x6 matrix to 4x4.
    for side in &mut state.sides {
        for bench in &mut side.pokemon[1..] {
            bench.fainted = true;
            bench.hp = 0;
        }
    }
    let child = ops::intern_state(&solver, state, &mut scratch).unwrap();
    ops::initialize_node(&solver, child);
    assert!(ops::expand_cell(
        &solver,
        child,
        0,
        0,
        &mut crate::state::TurnScratch::new(),
        &mut scratch
    ));
    let matrix = solver
        .arena
        .get(child)
        .matrix
        .get()
        .unwrap()
        .lock()
        .unwrap();
    assert_eq!((matrix.m, matrix.n), (4, 4));
    let group = matrix.group(matrix.group_id(0, 0).unwrap());
    assert!(group
        .outcomes
        .as_ref()
        .unwrap()
        .iter()
        .any(|o| o.lazy_snapshot.is_some()));
    assert_eq!(solver.arena.len(), 2);
}

#[test]
fn single_threaded_search_prefix_is_independent_of_tolerance() {
    let ctx = large_position();
    let run = |tolerance| {
        let (mut solver, root, _) = prepare(ctx.clone(), make_state(&ctx), options(32, tolerance));
        let mut actions = Vec::new();
        search(&mut solver, root, |action| actions.push(action));
        let result = solver.build_result(0.0, 0.0);
        assert_eq!(result.stop_reason.as_deref(), Some("max_nodes"));
        assert!(!result.converged && result.stats.expanded_cells > 1);
        assert_eq!(result.stats.nodes, 32);
        let states: Vec<_> = (0..32)
            .map(|i| solver.arena.get(NodeId(i)).state.clone())
            .collect();
        (states, actions)
    };
    assert_eq!(run(0.04), run(0.50));
}

#[test]
fn lazy_requery_tightens_siblings_and_attaches_tt_hits_before_allocating() {
    let ctx = damage_position();
    let (solver, root, _) = prepare(ctx.clone(), make_state(&ctx), options(100, 0.04));
    let mut scratch = BackupScratch::new();
    let parent = ops::intern_state(&solver, root.clone(), &mut scratch).unwrap();
    ops::initialize_node(&solver, parent);
    let snapshot = |pp| {
        let mut s = root.clone();
        s.sides[0].pokemon[0].pp[0] = pp;
        s.canonicalize_in_place(&solver.ctx);
        s
    };
    let witness = ops::intern_state(&solver, snapshot(12), &mut scratch).unwrap();
    solver
        .arena
        .get(witness)
        .bound
        .update_lower(0.25, 2, 0, false);
    solver
        .arena
        .get(witness)
        .bound
        .update_upper(0.75, 2, 0, false);
    let lock = solver.arena.get(parent).matrix.get().unwrap();
    let gid = {
        let mut m = lock.lock().unwrap();
        let gid = m.get_or_create_group(0, 0).0;
        let mut corners = BoundedOutcome::concrete_lazy(0.5, snapshot(14), 0);
        corners.lazy_lower_snapshot = corners.lazy_snapshot.take();
        corners.lazy_upper_snapshot = Some(snapshot(15).into());
        m.group_mut(gid).outcomes = Some(vec![
            BoundedOutcome::concrete_lazy(0.25, snapshot(13), 0),
            corners,
            BoundedOutcome::concrete_lazy(0.25, snapshot(12), 0),
        ]);
        gid
    };
    assert!(ops::materialize_lazy(
        &solver,
        parent,
        gid,
        0,
        0,
        &mut scratch
    ));
    assert_eq!(solver.arena.len(), 2);
    {
        let m = lock.lock().unwrap();
        let o = m.outcome(gid, 0).unwrap();
        assert_eq!((o.lazy_lower, o.lazy_upper), (Some(0.25), Some(0.75)));
        let corners = m.outcome(gid, 1).unwrap();
        assert_eq!(
            (corners.lazy_lower, corners.lazy_upper),
            (Some(0.25), Some(0.75))
        );
        assert_eq!(m.outcome(gid, 2).unwrap().child, Some(witness));
        assert!(m.group(gid).dirty);
    }
    assert!(ops::materialize_lazy(
        &solver,
        parent,
        gid,
        0,
        0,
        &mut scratch
    ));
    let child = lock.lock().unwrap().outcome(gid, 0).unwrap().child.unwrap();
    assert!(solver.arena.get(child).is_initialized());
    assert_eq!(solver.arena.len(), 3);
}

#[test]
fn registration_backs_up_both_lazy_wakes_and_improved_peers() {
    let ctx = large_position();
    let (solver, root, _) = prepare(ctx.clone(), make_state(&ctx), options(100, 0.04));
    let mut scratch = BackupScratch::new();
    let parent = ops::intern_state(&solver, root.clone(), &mut scratch).unwrap();
    ops::initialize_node(&solver, parent);
    let snapshot = |hp, pp| {
        let mut s = root.clone();
        s.sides[0].pokemon[0].hp = hp;
        s.sides[0].pokemon[0].pp[0] = pp;
        s.canonicalize_in_place(&solver.ctx);
        s
    };
    let witness = ops::intern_state(&solver, snapshot(90, 12), &mut scratch).unwrap();
    let peer = ops::intern_state(&solver, snapshot(95, 14), &mut scratch).unwrap();
    let lazy = snapshot(96, 15);
    let sig = solver
        .analyzer
        .joint_mono_pp_signature(&solver.ctx, &lazy)
        .unwrap();
    let lock = solver.arena.get(parent).matrix.get().unwrap();
    let (direct, watched) = {
        let mut m = lock.lock().unwrap();
        let direct = m.get_or_create_group(0, 0).0;
        let watched = m.get_or_create_group(0, 1).0;
        m.group_mut(direct).outcomes = Some(vec![BoundedOutcome::concrete_interned(1.0, peer, 0)]);
        m.group_mut(watched).outcomes =
            Some(vec![BoundedOutcome::concrete_lazy(1.0, lazy.clone(), 0)]);
        (direct, watched)
    };
    solver.link_child(parent, direct, peer);
    solver.dominance.register_lazy_watchers(
        lazy,
        Some(&sig),
        parent,
        watched,
        0,
        0,
        0,
        false,
        -1.0,
        1.0,
    );
    solver
        .arena
        .get(witness)
        .bound
        .update_lower(0.25, 2, 0, false);
    // Registration pulls the PP-compatible bound and publishes it at higher HP.
    ops::intern_state(&solver, snapshot(90, 14), &mut scratch).unwrap();
    let m = lock.lock().unwrap();
    assert_eq!(m.group(direct).lower, 0.25);
    assert_eq!(m.group(watched).lower, 0.25);
}

#[test]
fn tightening_a_folded_group_reverses_each_coordinates_probes() {
    let ctx = large_position();
    let (solver, root, _) = prepare(ctx.clone(), make_state(&ctx), options(100, 0.04));
    let mut scratch = BackupScratch::new();
    let parent = ops::intern_state(&solver, root, &mut scratch).unwrap();
    ops::initialize_node(&solver, parent);
    let lock = solver.arena.get(parent).matrix.get().unwrap();
    let gid = {
        let mut m = lock.lock().unwrap();
        let gid = m.get_or_create_group(0, 0).0;
        m.fold_equivalent_cell(gid, 0, 1);
        m.group_mut(gid).outcomes = Some(vec![BoundedOutcome::terminal(1.0, 0.25, 0)]);
        for j in [0, 1, 1] {
            crate::solver::frontier::security::note_probe(&mut m, 0, j);
        }
        assert_eq!(m.row_opaque_probes[0], 3);
        assert_eq!(&m.col_opaque_probes[..2], &[1, 2]);
        gid
    };
    crate::solver::backup::backup_from(&solver, &[parent], &mut scratch, false);
    let m = lock.lock().unwrap();
    assert_eq!(m.row_opaque_probes[0], 0);
    assert_eq!(&m.col_opaque_probes[..2], &[0, 0]);
    assert_eq!(m.group(gid).probes, 0);
    assert_eq!(m.row_blockers[0], m.n - 2);
    assert_eq!(m.col_blockers[1], m.m - 1);
}

#[test]
fn concurrent_backups_reuse_a_saddle_and_publish_a_changed_floor_once() {
    use crate::solver::backup::backup_from;
    use std::sync::atomic::Ordering;

    let ctx = large_position();
    let (solver, root, _) = prepare(ctx.clone(), make_state(&ctx), options(100, 0.04));
    let mut scratch = BackupScratch::new();
    let id = ops::intern_state(&solver, root, &mut scratch).unwrap();
    ops::initialize_node(&solver, id);
    let node = solver.arena.get(id);
    let lock = node.matrix.get().unwrap();
    backup_from(&solver, &[id], &mut scratch, false);
    let before = solver.stats.matrix_solves.load(Ordering::Relaxed);
    for workers in [1, 4, 8] {
        let floor = workers as f64 / 10.0;
        {
            let mut m = lock.lock().unwrap();
            let gid = m.get_or_create_group(0, 0).0;
            for j in 1..m.n {
                m.fold_equivalent_cell(gid, 0, j);
            }
            m.group_mut(gid).lower = floor;
            m.mark_group_dirty(gid);
            node.mark_dirty();
        }
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| backup_from(&solver, &[id, id], &mut BackupScratch::new(), true));
            }
        });
        let m = lock.lock().unwrap();
        assert_eq!(m.row_floor[0], floor);
        assert_eq!(m.lower_solution.as_ref().unwrap().value, floor);
        assert!((node.bound.read().lower - floor).abs() < 1e-9);
        assert_eq!(solver.stats.matrix_solves.load(Ordering::Relaxed), before);
        assert!(m.dirty_groups.is_empty() && !node.is_dirty());
    }
}

#[test]
fn concurrent_workers_share_one_mixed_solve_per_dirty_batch() {
    use crate::solver::backup::backup_from;
    use std::sync::atomic::Ordering;

    let ctx = large_position();
    let (solver, root, _) = prepare(ctx.clone(), make_state(&ctx), options(100, 0.04));
    let id = ops::intern_state(&solver, root, &mut BackupScratch::new()).unwrap();
    ops::initialize_node(&solver, id);
    let node = solver.arena.get(id);
    let lock = node.matrix.get().unwrap();
    // Matching pennies in the first two rows, with every extra column
    // paying +1 against both. All other rows have floor -1.
    {
        let mut m = lock.lock().unwrap();
        for i in 0..2 {
            for j in 0..m.n {
                if j == i || j >= 2 {
                    let gid = m.get_or_create_group(i, j).0;
                    m.group_mut(gid).outcomes = Some(vec![BoundedOutcome::terminal(1.0, 1.0, 0)]);
                    m.mark_group_dirty(gid);
                }
            }
        }
        node.mark_dirty();
    }
    for workers in [8, 4, 1] {
        let barrier = std::sync::Barrier::new(workers);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    barrier.wait();
                    backup_from(&solver, &[id], &mut BackupScratch::new(), true);
                });
            }
        });
        assert_eq!(solver.stats.matrix_solves.load(Ordering::Relaxed), 1);
        assert!(node.bound.read().lower.abs() < 1e-9);
        assert!(!node.is_dirty());
        // Re-evaluating the same group also exercises the unchanged path.
        let mut m = lock.lock().unwrap();
        let gid = m.group_id(0, 0).unwrap();
        m.mark_group_dirty(gid);
        node.mark_dirty();
    }
}

#[test]
fn fragile_attackers_try_priority_damage_while_retaining_every_reply() {
    use crate::state::SlotAction;

    let mut ctx = large_position();
    for side in &mut ctx.sides {
        side.team[0].moves[2].priority = 1;
    }
    let mut state = make_state(&ctx);
    for side in &mut state.sides {
        side.pokemon[0].hp = 20;
    }
    let (solver, root, _) = prepare(ctx, state, options(100, 0.04));
    let id = ops::intern_state(&solver, root, &mut BackupScratch::new()).unwrap();
    ops::initialize_node(&solver, id);
    let node = solver.arena.get(id);
    for (side, actions) in [&node.actions1, &node.actions2].into_iter().enumerate() {
        let legal = crate::engine::legal_side_actions(&solver.ctx, &node.state, side);
        let ordered = actions.get().unwrap();
        assert_eq!(ordered.len(), legal.len());
        assert!(legal.iter().all(|action| ordered.contains(action)));
        assert!(matches!(
            ordered[0][0],
            SlotAction::Move { move_index: 2, .. }
        ));
    }
}
