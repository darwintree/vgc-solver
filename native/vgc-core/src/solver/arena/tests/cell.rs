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
    assert_eq!(matrix.populated_cell_count, 2);
    assert!(!matrix.fold_equivalent_cell(g0, 1, 2));

    matrix.mark_group_dirty(g0);
    matrix.mark_group_dirty(g0);
    assert_eq!(matrix.dirty_groups, vec![g0]);
    matrix.mark_row_dirty(2);
    matrix.mark_row_dirty(2);
    assert_eq!(matrix.dirty_row_list, vec![2]);
    matrix.mark_col_dirty(3);
    assert_eq!(matrix.dirty_col_list, vec![3]);
    assert_eq!(matrix.lower_matrix[matrix.idx(2, 3)], DEFAULT_LOWER);
    assert_eq!(matrix.upper_matrix[matrix.idx(2, 3)], DEFAULT_UPPER);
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
