use super::support::*;

#[test]
fn matrix_groups_and_equivalence_folding() {
    let mut matrix = NodeMatrix::new(3, 4);
    assert_eq!(matrix.idx(2, 3), 11);
    let (g0, created) = matrix.get_or_create_group(0, 0);
    assert!(created);
    assert_eq!(g0, 0);
    let (same, created) = matrix.get_or_create_group(0, 0);
    assert!(!created && same == g0);

    assert!(matrix.fold_equivalent_cell(g0, 1, 2));
    assert!(matrix
        .group(g0)
        .coords
        .iter()
        .any(|c| c.i == 1 && c.j == 2 && c.probes.load(std::sync::atomic::Ordering::Relaxed) == 0));
    assert_eq!(matrix.populated_coords.len(), 2);
    assert!(!matrix.fold_equivalent_cell(g0, 1, 2));

    matrix.mark_group_dirty(g0);
    matrix.mark_group_dirty(g0);
    assert_eq!(matrix.dirty_groups, vec![g0]);
    matrix.mark_row_dirty(2);
    matrix.mark_row_dirty(2);
    assert_eq!(matrix.dirty_row_list, vec![2]);
    matrix.mark_col_dirty(3);
    assert_eq!(matrix.dirty_col_list, vec![3]);
    assert_eq!(matrix.cells.bounds(matrix.idx(2, 3))[0], DEFAULT_LOWER);
    assert_eq!(matrix.cells.bounds(matrix.idx(2, 3))[1], DEFAULT_UPPER);
}

#[test]
fn cell_concurrency_claim_is_unique_across_threads() {
    let cell = Arc::new(CellConcurrency::new(1, 1));
    assert_eq!(cell.load_state(0, 0), CELL_UNEXPANDED);
    let winners = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..THREADS {
        let cell = Arc::clone(&cell);
        let winners = Arc::clone(&winners);
        handles.push(thread::spawn(move || {
            if cell.try_claim_expand(0, 0) {
                winners.fetch_add(1, Ordering::AcqRel);
                assert_eq!(cell.load_state(0, 0), CELL_EXPANDING);
                cell.mark_expanded(0, 0);
            }
        }));
    }
    for handle in handles {
        handle.join().expect("thread panicked");
    }
    assert_eq!(winners.load(Ordering::Acquire), 1);
    assert_eq!(cell.load_state(0, 0), CELL_EXPANDED);
}

#[test]
fn cell_concurrency_release_and_in_flight_guard() {
    let cell = CellConcurrency::new(2, 2);
    assert!(cell.try_claim_expand(1, 1));
    cell.release_expand_claim(1, 1);
    assert_eq!(cell.load_state(1, 1), CELL_UNEXPANDED);
    {
        let _a = cell.enter_in_flight(1, 1);
        let _b = cell.enter_in_flight(1, 1);
        assert_eq!(cell.get_in_flight(1, 1), 2);
    }
    assert_eq!(cell.get_in_flight(1, 1), 0);
}

#[test]
fn sparse_claims_and_guards_survive_promotion() {
    use crate::solver::arena::storage::CellStorage;
    use std::sync::{Barrier, RwLock};

    const N: usize = 33;
    let matrix = RwLock::new(NodeMatrix::new(N, N));
    let cells = CellConcurrency::new(N, N);
    let barrier = Barrier::new(THREADS + 1);
    let wins = AtomicUsize::new(0);
    let last = N - 1;
    assert!(matches!(
        matrix.read().unwrap().cells,
        CellStorage::Sparse(_)
    ));
    thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                barrier.wait();
                let guard = cells.enter_in_flight(last, last);
                barrier.wait();
                // All workers race on the same pages, including 31/32 and
                // the partial last page.
                for idx in 0..cells.len() {
                    let (i, j) = (idx / N, idx % N);
                    let _busy = cells.enter_in_flight(i, j);
                    if cells.try_claim_expand(i, j) {
                        wins.fetch_add(1, Ordering::Relaxed);
                        cells.mark_expanded(i, j);
                    }
                }
                barrier.wait();
                drop(guard);
            });
        }
        barrier.wait();
        barrier.wait();
        {
            let mut m = matrix.write().unwrap();
            for idx in 0..(N * N).div_ceil(2) {
                m.get_or_create_group(idx / N, idx % N);
            }
        }
        let held = cells.get_in_flight(last, last);
        barrier.wait();
        assert!(held >= THREADS as u16);
        assert!(matches!(
            matrix.read().unwrap().cells,
            CellStorage::Dense(_)
        ));
    });
    assert_eq!(wins.load(Ordering::Relaxed), N * N);
    for idx in 0..cells.len() {
        assert_eq!(cells.load_state(idx / N, idx % N), CELL_EXPANDED);
        assert_eq!(cells.get_in_flight(idx / N, idx % N), 0);
    }
}

#[test]
fn sparse_reads_and_release_leave_directories_empty() {
    use crate::solver::arena::storage::CellStorage;
    use std::sync::OnceLock;
    for (m, n) in [(8, 16), (3, 43), (48, 48)] {
        let mut matrix = NodeMatrix::new(m, n);
        let cells = CellConcurrency::new(m, n);
        let count = m * n;
        let dense = NodeMatrix::for_node(m, n, true);
        let root_counters = CellConcurrency::for_node(m, n, true);
        assert_eq!(dense.cells.heap_bytes(), 20 * count);
        assert_eq!(root_counters.heap_bytes(), 3 * count);
        if count == 128 {
            assert!(matches!(matrix.cells, CellStorage::Dense(_)));
            assert_eq!(cells.heap_bytes(), 3 * count);
            continue;
        }
        let pages = count.div_ceil(32);
        let directory = pages * size_of::<Option<Box<[u32; 32]>>>() + (m + n) * 4;
        let atomics = pages * size_of::<OnceLock<Box<[u8; 96]>>>();
        for idx in 0..count {
            assert_eq!(matrix.group_id_at(idx), None);
            assert_eq!(matrix.cells.bounds(idx), [-1., 1.]);
            cells.release_expand_claim(idx / n, idx % n);
            assert_eq!(cells.load_state(idx / n, idx % n), CELL_UNEXPANDED);
            assert_eq!(cells.get_in_flight(idx / n, idx % n), 0);
        }
        assert_eq!(matrix.cells.heap_bytes(), directory);
        assert_eq!(cells.heap_bytes(), atomics);
        matrix.get_or_create_group(0, 0);
        matrix.get_or_create_group(31 / n, 31 % n);
        matrix.get_or_create_group(32 / n, 32 % n);
        assert_eq!(matrix.cells.heap_bytes(), directory + 2 * 128 + 4 * 16);
        assert!(cells.try_claim_expand(0, 0));
        cells.release_expand_claim(0, 0);
        assert!(cells.try_claim_expand(0, 0));
        cells.mark_expanded(31 / n, 31 % n);
        cells.mark_expanded(32 / n, 32 % n);
        assert_eq!(cells.heap_bytes(), atomics + 2 * 96);
    }
}
