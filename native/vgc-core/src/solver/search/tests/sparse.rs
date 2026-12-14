use super::*;
use crate::solver::arena::{storage::CellStorage, BoundedOutcome, NodeId, NodeMatrix};
use crate::solver::backup::{refresh_node, BackupScratch};

use std::sync::{atomic::Ordering, RwLock};

#[test]
fn doubles_with_sparse_descendants_certifies_the_same_interval_on_one_and_eight_threads() {
    // Four fixed-damage spread moves per active. Both sides survive turn
    // one, then the faster pair always wins. All moves retain their 16 PP.
    let team = |speed| {
        (0..2)
            .map(|slot| {
                let moves = (0..4)
                    .map(|k| {
                        let mut mv = make_move(
                            &[b'a' + k],
                            TypeId::Normal,
                            MoveCategory::Physical,
                            1,
                            100,
                            MoveSpecialKind::Standard,
                        );
                        mv.target = MoveTargetType::AllAdjacentFoes;
                        mv.fixed_damage_kind = 2;
                        mv.fixed_damage_value = 30 + k as u16;
                        mv
                    })
                    .collect();
                poke(&[speed, slot], 100, (speed + slot) as u16, 100, moves)
            })
            .collect()
    };
    let mut ctx = make_ctx(team(120), team(80));
    ctx.game_type = GameType::Doubles;
    ctx.active_count = 2;
    for threads in [1, 8] {
        let mut opts = options(10_000, 1e-9);
        opts.threads = threads;
        opts.lazy_cells = false;
        let (solver, root, limits) = prepare(ctx.clone(), make_state(&ctx), opts);
        let solver = Advance::new(&solver, limits);
        search(&solver, root, |_| {});
        let result = solver.build_result(0., 0., solver.stop_reason());
        assert!(result.converged, "{threads}: {:?}", result.stop_reason);
        assert_eq!((result.lower_bound, result.upper_bound), (1., 1.));
        assert_eq!(result.payoff_matrix_lower.len(), 256);
        assert_eq!(result.payoff_matrix_upper.len(), 256);
        assert_eq!(
            (result.p1_strategy.len(), result.p2_strategy.len()),
            (16, 16)
        );
        assert!((1..solver.arena.len()).any(|id| {
            solver
                .arena
                .get(NodeId(id as u32))
                .matrix
                .get()
                .is_some_and(|lock| {
                    let matrix = lock.read().unwrap();
                    matches!(matrix.cells, CellStorage::Sparse(_))
                        && !matrix.populated_coords.is_empty()
                })
        }));
    }
}

// Two nodes receive the same sequence under their normal matrix write locks.
// The root is the dense reference and the descendant starts sparse.
const M: usize = 13;
const N: usize = 17;

fn pair() -> SharedSolver {
    let (ctx, state) = deterministic_ko();
    let (solver, state, _) = prepare(ctx, state, options(100, 1e-9));
    for root in [true, false] {
        let id = solver.arena.alloc(state.clone(), None).unwrap();
        assert_eq!(id == solver.root_id, root);
        let node = solver.arena.get(id);
        node.matrix
            .set(RwLock::new(NodeMatrix::for_node(M, N, root)))
            .unwrap();
        node.publish_initialized();
    }
    solver
}

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|v| v.to_bits()).collect()
}

fn check_axes(a: &NodeMatrix, b: &NodeMatrix) {
    for (x, y) in [
        (&a.row_floor, &b.row_floor),
        (&a.row_opt_floor, &b.row_opt_floor),
        (&a.row_lower_sum, &b.row_lower_sum),
        (&a.col_ceil, &b.col_ceil),
        (&a.col_opt_ceil, &b.col_opt_ceil),
        (&a.col_upper_sum, &b.col_upper_sum),
    ] {
        assert_eq!(bits(x), bits(y));
    }
    assert_eq!(a.row_blockers, b.row_blockers);
    assert_eq!(a.col_blockers, b.col_blockers);
    assert_eq!(
        a.best_pure_row_floor.to_bits(),
        b.best_pure_row_floor.to_bits()
    );
    assert_eq!(
        a.best_pure_col_ceil.to_bits(),
        b.best_pure_col_ceil.to_bits()
    );
}

fn update(solver: &SharedSolver, scratch: &mut BackupScratch, edit: impl Fn(&mut NodeMatrix)) {
    let [reference, child] = [NodeId(0), NodeId(1)].map(|id| solver.arena.get(id));
    for node in [reference, child] {
        edit(&mut node.matrix.get().unwrap().write().unwrap());
        node.mark_dirty();
        refresh_node(
            &Advance::new(solver, Default::default()),
            node.id,
            scratch,
            false,
        );
    }
    let a = reference.matrix.get().unwrap().read().unwrap();
    let b = child.matrix.get().unwrap().read().unwrap();
    assert_eq!(a.populated_coords, b.populated_coords);
    assert!(b.dirty_groups.is_empty());
    assert_eq!(reference.bound.read(), child.bound.read());
    for idx in 0..M * N {
        assert_eq!(a.group_id_at(idx), b.group_id_at(idx));
        assert_eq!(bits(&a.cells.bounds(idx)), bits(&b.cells.bounds(idx)));
        if let Some(gid) = b.group_id_at(idx) {
            let g = b.group(gid);
            assert_eq!(b.cells.bounds(idx), [g.lower, g.upper]);
        }
    }
    check_axes(&a, &b);
    for (x, y) in [
        (&a.lower_solution, &b.lower_solution),
        (&a.upper_solution, &b.upper_solution),
    ] {
        let (x, y) = (x.as_ref().unwrap(), y.as_ref().unwrap());
        assert_eq!(x.value.to_bits(), y.value.to_bits());
        assert_eq!(bits(&x.p1), bits(&y.p1));
        assert_eq!(bits(&x.p2), bits(&y.p2));
    }
    // Compare rebuilds in the same operation order. Interval rounding
    // can make an incremental sum differ from a fresh sum by an ulp.
    let [dense, sparse] = [true, false].map(|root| {
        let mut rebuilt = NodeMatrix::for_node(M, N, root);
        for &(i, j, _) in &b.populated_coords {
            let idx = b.idx(i as usize, j as usize);
            rebuilt.get_or_create_group(i as usize, j as usize);
            rebuilt.cells.publish(idx, b.cells.bounds(idx));
        }
        crate::solver::frontier::refresh_axis_stats(&mut rebuilt);
        rebuilt
    });
    check_axes(&dense, &sparse);
    assert_eq!(a.row_floor, dense.row_floor);
    assert_eq!(a.col_ceil, dense.col_ceil);
    assert_eq!(a.row_opt_floor, dense.row_opt_floor);
    assert_eq!(a.col_opt_ceil, dense.col_opt_ceil);
    assert_eq!(a.row_blockers, dense.row_blockers);
    assert_eq!(a.col_blockers, dense.col_blockers);
    for (x, y) in a
        .row_lower_sum
        .iter()
        .chain(&a.col_upper_sum)
        .zip(dense.row_lower_sum.iter().chain(&dense.col_upper_sum))
    {
        assert!((x - y).abs() < 1e-13);
    }
}

fn terminal(matrix: &mut NodeMatrix, i: usize, j: usize, value: f64) {
    let gid = matrix.get_or_create_group(i, j).0;
    let g = matrix.group_mut(gid);
    g.outcomes = Some(vec![BoundedOutcome::terminal(1., value, 0)]);
    g.remaining_probability = 0.;
    matrix.mark_group_dirty(gid);
}

#[test]
fn randomized_dirty_publications_and_folds_match_dense_across_promotion() {
    for mut seed in [123u64, 987, 10007] {
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        let solver = pair();
        let mut scratch = BackupScratch::new();
        update(&solver, &mut scratch, |_| {});
        assert_eq!(scratch.payoff.capacity(), 0);
        let mut order: Vec<_> = (0..M * N).collect();
        for end in (1..order.len()).rev() {
            order.swap(end, random() % (end + 1));
        }
        let promotion = (M * N * 2).div_ceil(5);
        for (t, &idx) in order.iter().enumerate() {
            let (i, j) = (idx / N, idx % N);
            let value = (random() % 129) as f64 / 64. - 1.;
            let target = order[random() % t.max(1)];
            let fold = t > 0 && random() % 4 == 0;
            update(&solver, &mut scratch, |matrix| {
                if t == 0 {
                    // An attached, fully unknown coordinate is a blocker.
                    matrix.get_or_create_group(i, j);
                } else if t + 1 == promotion {
                    let first = order[0];
                    let previous = matrix.cells.bounds(first);
                    assert_eq!(previous, [-0.25, 0.75]);
                    terminal(matrix, first / N, first % N, 0.375);
                    assert!(matrix.fold_equivalent_cell(0, i, j));
                    assert_eq!(matrix.cells.bounds(first), previous);
                    assert_eq!(matrix.cells.bounds(idx), [-1., 1.]);
                    assert!(matrix.dirty_groups.contains(&0));
                } else if fold {
                    let gid = matrix.group_id_at(target).unwrap();
                    assert!(matrix.fold_equivalent_cell(gid, i, j));
                    assert!(!matrix.fold_equivalent_cell(gid, i, j));
                } else {
                    terminal(matrix, i, j, value);
                }
                if t + 2 == promotion {
                    let group = matrix.group_mut(0);
                    group.lower = -0.25;
                    group.upper = 0.75;
                    matrix.mark_group_dirty(0);
                }
                if t % 19 == 0 {
                    matrix.full_refresh_needed = true;
                }
            });
            let node = solver.arena.get(NodeId(1));
            let b = node.matrix.get().unwrap().read().unwrap();
            assert_eq!(matches!(b.cells, CellStorage::Dense(_)), t + 1 >= promotion);
            assert_eq!(node.bound.read().exact_certified, t + 1 == M * N);
            if t == 0 {
                assert_eq!((b.row_blockers[i], b.col_blockers[j]), (N, M));
            }
        }
    }
}

#[test]
fn sparse_mixed_certificates_cover_all_replies_and_reuse_without_lp_scratch() {
    let solver = pair();
    let mut scratch = BackupScratch::new();
    // The support cross forces mixing at value zero, with a 1:2 ratio.
    // All other cells can still be unknown.
    update(&solver, &mut scratch, |matrix| {
        for i in 0..M {
            for j in 0..N {
                let v = match (i, j) {
                    (0, 0) => 1.,
                    (1, 1) => 0.25,
                    (0, 1) | (1, 0) => -0.5,
                    (0..=1, _) => 0.5,
                    (_, 0..=1) => -0.5,
                    _ => continue,
                };
                terminal(matrix, i, j, v);
            }
        }
    });
    let node = solver.arena.get(NodeId(1));
    let bound = node.bound.read();
    assert!(bound.lower <= 0. && bound.upper >= 0. && bound.width() < 1e-8);
    assert!(!bound.exact_certified);
    assert_eq!(scratch.payoff.len(), M * N);
    {
        let m = node.matrix.get().unwrap().read().unwrap();
        assert!(matches!(m.cells, CellStorage::Sparse(_)));
        for s in [&m.lower_support, &m.upper_support] {
            let s = s.as_ref().unwrap();
            assert!(s.cert_tight);
            assert_eq!((s.p1.len(), s.p2.len()), (2, 2));
            assert!((s.p1[0].1 - 1. / 3.).abs() < 1e-12);
        }
    }
    let solves = solver.stats.matrix_solves.load(Ordering::Relaxed);
    let mut fresh = BackupScratch::new();
    update(&solver, &mut fresh, |m| terminal(m, M - 1, N - 1, 0.75));
    assert_eq!(fresh.payoff.capacity(), 0);
    assert_eq!(solver.stats.matrix_solves.load(Ordering::Relaxed), solves);
    update(&solver, &mut fresh, |m| {
        for i in 2..M {
            for j in 2..N {
                if m.group_id(i, j).is_none() {
                    let gid = m.get_or_create_group(i, j).0;
                    if (i, j) == (2, 2) {
                        let group = m.group_mut(gid);
                        group.outcomes = Some(vec![BoundedOutcome::terminal(0.5, 0., 0)]);
                        group.remaining_probability = 0.5;
                        m.mark_group_dirty(gid);
                    } else {
                        terminal(m, i, j, 0.);
                    }
                }
            }
        }
    });
    assert!(!node.bound.read().exact_certified);
    update(&solver, &mut fresh, |m| terminal(m, 2, 2, 0.));
    assert!(node.bound.read().exact_certified);
}

#[test]
fn memory_report_charges_sparse_pages_and_retains_atomic_directory_after_promotion() {
    use crate::solver::arena::CellConcurrency;
    use std::sync::OnceLock;

    let (ctx, state) = deterministic_ko();
    let (solver, state, _) = prepare(ctx, state, options(100, 1e-9));
    const DIM: usize = 48;
    const COUNT: usize = DIM * DIM;
    let dense = COUNT * 23;
    for root in [true, false] {
        let id = solver.arena.alloc(state.clone(), None).unwrap();
        let node = solver.arena.get(id);
        node.matrix
            .set(RwLock::new(NodeMatrix::for_node(DIM, DIM, root)))
            .unwrap();
        node.concurrency
            .set(CellConcurrency::for_node(DIM, DIM, root))
            .unwrap();
        node.publish_initialized();
    }
    let child = solver.arena.get(NodeId(1));
    let counters = child.concurrency.get().unwrap();
    let matrix = child.matrix.get().unwrap();
    for i in 0..8 {
        matrix.write().unwrap().get_or_create_group(i, 0);
        counters.mark_expanded(i, 0);
    }
    let pages = COUNT / 32;
    let atomic_bytes = pages * size_of::<OnceLock<Box<[u8; 96]>>>() + 8 * 96;
    let coord_bytes = pages * size_of::<Option<Box<[u32; 32]>>>() + 8 * 128 + 8 * 16 + 2 * DIM * 4;
    assert_eq!(
        solver.memory_report().matrix_dense_arrays,
        dense + atomic_bytes + coord_bytes
    );
    {
        let mut m = matrix.write().unwrap();
        for idx in 0..COUNT / 2 {
            m.get_or_create_group(idx / DIM, idx % DIM);
        }
    }
    assert_eq!(
        solver.memory_report().matrix_dense_arrays,
        dense + COUNT * 20 + atomic_bytes
    );
}

#[test]
fn complete_sparse_axes_keep_near_endpoint_blockers_distinct_from_missing_cells() {
    let solver = pair();
    let mut scratch = BackupScratch::new();
    let delta = 2f64.powi(-32);
    update(&solver, &mut scratch, |m| {
        for j in 1..N {
            terminal(m, 0, j, 0.25);
        }
        for i in 1..M {
            terminal(m, i, 0, -0.25);
        }
        let gid = m.get_or_create_group(0, 0).0;
        let g = m.group_mut(gid);
        g.lower = -1. + delta;
        g.upper = 1. - delta;
        m.mark_group_dirty(gid);
    });
    let child = solver.arena.get(NodeId(1));
    {
        let m = child.matrix.get().unwrap().read().unwrap();
        assert!(matches!(m.cells, CellStorage::Sparse(_)));
        assert_eq!((m.row_blockers[0], m.col_blockers[0]), (1, 1));
        assert_eq!((m.row_floor[0], m.col_ceil[0]), (-1. + delta, 1. - delta));
    }
    update(&solver, &mut scratch, |m| terminal(m, 0, 0, 0.));
    let m = child.matrix.get().unwrap().read().unwrap();
    assert_eq!((m.row_blockers[0], m.col_blockers[0]), (0, 0));
    assert_eq!((m.row_floor[0], m.col_ceil[0]), (0., 0.));
    assert!(!child.bound.read().exact_certified);
}
