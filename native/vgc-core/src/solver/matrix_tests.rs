use super::matrix::*;

fn check_shape(sol: &MatrixSolution, rows: usize, cols: usize) {
    assert_eq!(sol.p1.len(), rows);
    assert_eq!(sol.p2.len(), cols);
    for &p in &sol.p1 {
        assert!(p >= -1e-12, "negative p1 weight {p}");
    }
    for &q in &sol.p2 {
        assert!(q >= -1e-12, "negative p2 weight {q}");
    }
    assert!((sol.p1.iter().sum::<f64>() - 1.0).abs() <= 1e-9);
    assert!((sol.p2.iter().sum::<f64>() - 1.0).abs() <= 1e-9);
}

fn check_l5(matrix: &[f64], rows: usize, cols: usize, sol: &MatrixSolution) {
    check_shape(sol, rows, cols);
    let (row_guarantee, col_upper) = verify_security_bounds(matrix, rows, cols, &sol.p1, &sol.p2);
    assert!(row_guarantee.is_finite() && col_upper.is_finite());
    assert!(
        row_guarantee <= sol.value + 1e-8,
        "row {row_guarantee} > value {}",
        sol.value
    );
    assert!(
        sol.value <= col_upper + 1e-8,
        "value {} > col {col_upper}",
        sol.value
    );
    assert!((row_guarantee - sol.value).abs() <= 1e-8);
    assert!((col_upper - sol.value).abs() <= 1e-8);
    assert!(
        col_upper - row_guarantee <= 1e-8,
        "gap {} exceeds 1e-8",
        col_upper - row_guarantee
    );
}

fn assert_pure(matrix: &[f64], rows: usize, cols: usize, value: f64, row: usize, col: usize) {
    let sol = solve_zero_sum_matrix(matrix, rows, cols, &mut MatrixScratch::new()).unwrap();
    assert!((sol.value - value).abs() <= 1e-12);
    assert!((sol.p1[row] - 1.0).abs() <= 1e-12);
    assert!((sol.p2[col] - 1.0).abs() <= 1e-12);
    check_l5(matrix, rows, cols, &sol);
}

#[test]
fn pure_saddle_points() {
    assert_pure(&[-3.5], 1, 1, -3.5, 0, 0);
    assert_pure(&[-2.0, 1.0, -4.0, 0.0, 2.0], 1, 5, -4.0, 0, 2);
    assert_pure(&[3.0, -1.0, 7.0, 7.0, 0.0], 5, 1, 7.0, 2, 0);
    assert_pure(
        &[
            4.0, 4.0, 4.0, 4.0, 1.0, 2.0, 3.0, 4.0, 0.0, 5.0, 6.0, 7.0, -1.0, 8.0, 9.0, 10.0,
        ],
        4,
        4,
        4.0,
        0,
        0,
    );
    assert_pure(&[-5.0, -4.0, -3.0, -2.0], 2, 2, -3.0, 1, 0);
    assert_pure(&[0.0; 9], 3, 3, 0.0, 0, 0);
    assert_pure(&[2.5; 6], 3, 2, 2.5, 0, 0);
}

#[test]
fn classic_mixed_equilibria() {
    let pennies = [1.0, -1.0, -1.0, 1.0];
    let sol = solve_zero_sum_matrix(&pennies, 2, 2, &mut MatrixScratch::new()).unwrap();
    assert!(sol.value.abs() <= 1e-10);
    for &p in &sol.p1 {
        assert!((p - 0.5).abs() <= 1e-10);
    }
    for &q in &sol.p2 {
        assert!((q - 0.5).abs() <= 1e-10);
    }
    check_l5(&pennies, 2, 2, &sol);

    let rps = [0.0, -1.0, 1.0, 1.0, 0.0, -1.0, -1.0, 1.0, 0.0];
    let sol = solve_zero_sum_matrix(&rps, 3, 3, &mut MatrixScratch::new()).unwrap();
    assert!(sol.value.abs() <= 1e-10);
    for &p in &sol.p1 {
        assert!((p - 1.0 / 3.0).abs() <= 1e-10);
    }
    for &q in &sol.p2 {
        assert!((q - 1.0 / 3.0).abs() <= 1e-10);
    }
    check_l5(&rps, 3, 3, &sol);

    let sucker_2x2 = [3.0, -1.0, -2.0, 1.0];
    let sol = solve_zero_sum_matrix(&sucker_2x2, 2, 2, &mut MatrixScratch::new()).unwrap();
    assert!((sol.value - 1.0 / 7.0).abs() <= 1e-10);
    assert!((sol.p1[0] - 3.0 / 7.0).abs() <= 1e-10 && (sol.p1[1] - 4.0 / 7.0).abs() <= 1e-10);
    assert!((sol.p2[0] - 2.0 / 7.0).abs() <= 1e-10 && (sol.p2[1] - 5.0 / 7.0).abs() <= 1e-10);
    check_l5(&sucker_2x2, 2, 2, &sol);

    let sucker_3x3 = [0.0, -1.0, 2.0, 2.0, 0.0, -1.0, -1.0, 2.0, 0.0];
    let sol = solve_zero_sum_matrix(&sucker_3x3, 3, 3, &mut MatrixScratch::new()).unwrap();
    assert!((sol.value - 1.0 / 3.0).abs() <= 1e-10);
    for &p in &sol.p1 {
        assert!((p - 1.0 / 3.0).abs() <= 1e-10);
    }
    for &q in &sol.p2 {
        assert!((q - 1.0 / 3.0).abs() <= 1e-10);
    }
    check_l5(&sucker_3x3, 3, 3, &sol);
}

#[test]
fn dominance_and_duplicates() {
    let duplicate_rows = [1.0, 2.0, 1.0, 2.0, 3.0, 0.0];
    let mut scratch = MatrixScratch::new();
    scratch.reduce_dominated(&duplicate_rows, 3, 2);
    assert_eq!(scratch.red_rows, vec![0, 2]);
    let sol = solve_zero_sum_matrix(&duplicate_rows, 3, 2, &mut MatrixScratch::new()).unwrap();
    assert!((sol.value - 1.5).abs() <= 1e-10);
    assert!(sol.p1[1].abs() <= 1e-12);
    check_l5(&duplicate_rows, 3, 2, &sol);

    let duplicate_cols = [1.0, 3.0, 1.0, 2.0, 0.0, 2.0];
    let mut scratch = MatrixScratch::new();
    scratch.reduce_dominated(&duplicate_cols, 2, 3);
    assert_eq!(scratch.red_cols, vec![0, 1]);
    let sol = solve_zero_sum_matrix(&duplicate_cols, 2, 3, &mut MatrixScratch::new()).unwrap();
    assert!((sol.value - 1.5).abs() <= 1e-10);
    assert!(sol.p2[2].abs() <= 1e-12);
    check_l5(&duplicate_cols, 2, 3, &sol);

    let weakly_dominated = [1.0, 1.0, 2.0, 2.0, 0.0, -1.0];
    let mut scratch = MatrixScratch::new();
    scratch.reduce_dominated(&weakly_dominated, 3, 2);
    assert_eq!(scratch.red_rows, vec![1]);
    let sol = solve_zero_sum_matrix(&weakly_dominated, 3, 2, &mut MatrixScratch::new()).unwrap();
    assert!((sol.value - 2.0).abs() <= 1e-10 && (sol.p1[1] - 1.0).abs() <= 1e-12);
    check_l5(&weakly_dominated, 3, 2, &sol);

    let degenerate = [1.0, -1.0, 0.0, -1.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    let sol = solve_zero_sum_matrix(&degenerate, 3, 3, &mut MatrixScratch::new()).unwrap();
    check_l5(&degenerate, 3, 3, &sol);
}

#[test]
fn ill_conditioned_and_enumeration_fallback() {
    let near_equal = [1.0, 1.0 + 1e-13, 1.0 + 2e-13, 1.0];
    let sol = solve_zero_sum_matrix(&near_equal, 2, 2, &mut MatrixScratch::new()).unwrap();
    check_l5(&near_equal, 2, 2, &sol);

    let near_duplicate = [0.0, 1.0, 0.0, 1e-13, 1.0 + 1e-13, 1e-13, 1.0, 0.0, 1.0];
    let sol = solve_zero_sum_matrix(&near_duplicate, 3, 3, &mut MatrixScratch::new()).unwrap();
    check_l5(&near_duplicate, 3, 3, &sol);

    let positive = [1.0, 2.0, 3.0, 1.0];
    let enumerated = solve_by_enumeration(&positive, 2, 2).unwrap();
    check_l5(&positive, 2, 2, &enumerated);
    let reduced = solve_reduced_matrix(&positive, 2, 2, &mut MatrixScratch::new()).unwrap();
    check_l5(&positive, 2, 2, &reduced);
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.max(1))
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn payoff(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
    }
}

fn row_mins(matrix: &[f64], rows: usize, cols: usize) -> Vec<f64> {
    (0..rows)
        .map(|i| {
            (0..cols)
                .map(|j| matrix[i * cols + j])
                .fold(f64::INFINITY, f64::min)
        })
        .collect()
}

fn col_maxs(matrix: &[f64], rows: usize, cols: usize) -> Vec<f64> {
    (0..cols)
        .map(|j| {
            (0..rows)
                .map(|i| matrix[i * cols + j])
                .fold(f64::NEG_INFINITY, f64::max)
        })
        .collect()
}

fn check_fast(matrix: &[f64], rows: usize, cols: usize, exact: &MatrixSolution) {
    let plain = solve_matrix_fast(
        matrix,
        rows,
        cols,
        FastSolveHints::default(),
        &mut MatrixScratch::new(),
    )
    .unwrap();
    check_l5(matrix, rows, cols, &plain);
    assert!((plain.value - exact.value).abs() <= 1e-9);

    let mins = row_mins(matrix, rows, cols);
    let maxs = col_maxs(matrix, rows, cols);
    let row_prior: Vec<f32> = exact.p1.iter().map(|&p| p as f32).collect();
    let col_prior: Vec<f32> = exact.p2.iter().map(|&q| q as f32).collect();
    let warm_hints = FastSolveHints {
        prev_p1: Some(&exact.p1),
        prev_p2: Some(&exact.p2),
        row_mins: Some(&mins),
        col_maxs: Some(&maxs),
        row_prior: Some(&row_prior),
        col_prior: Some(&col_prior),
        ..FastSolveHints::default()
    };
    let warm =
        solve_matrix_fast(matrix, rows, cols, warm_hints, &mut MatrixScratch::new()).unwrap();
    check_l5(matrix, rows, cols, &warm);
    assert!((warm.value - exact.value).abs() <= 1e-9);

    let prior_hints = FastSolveHints {
        row_prior: Some(&row_prior),
        col_prior: Some(&col_prior),
        ..Default::default()
    };
    let priors =
        solve_matrix_fast(matrix, rows, cols, prior_hints, &mut MatrixScratch::new()).unwrap();
    check_l5(matrix, rows, cols, &priors);
    assert!((priors.value - exact.value).abs() <= 1e-9);
}

#[test]
fn deterministic_random_rectangular_games() {
    let mut rng = Rng::new(0x9E37_79B9_7F4A_7C15);
    for game in 0..50usize {
        let rows = 2 + game % 23;
        let cols = 3 + (game * 7) % 30;
        let matrix: Vec<f64> = (0..rows * cols).map(|_| rng.payoff()).collect();
        let exact = solve_zero_sum_matrix(&matrix, rows, cols, &mut MatrixScratch::new()).unwrap();
        check_l5(&matrix, rows, cols, &exact);
        check_fast(&matrix, rows, cols, &exact);
    }
}

#[test]
fn vgc_sized_random_game() {
    let (rows, cols) = (72usize, 120usize);
    let mut rng = Rng::new(0xD1B5_4A32_D192_ED03);
    let matrix: Vec<f64> = (0..rows * cols).map(|_| rng.payoff()).collect();
    let exact = solve_zero_sum_matrix(&matrix, rows, cols, &mut MatrixScratch::new()).unwrap();
    check_l5(&matrix, rows, cols, &exact);
    check_fast(&matrix, rows, cols, &exact);
}
