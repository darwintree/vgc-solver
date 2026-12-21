use super::*;

fn compare(m: &[f64], n: usize) -> Vec<f64> {
    let rows = m.len() / n;
    let mut lp = MatrixScratch::new();
    let reference = solve_zero_sum_matrix(m, rows, n, &mut lp).unwrap();
    let mut weights = vec![f64::NAN; rows];
    let value = suggest(m, n, &mut lp, &mut weights);
    assert!(weights.iter().all(|p| (0.0..=1.0).contains(p)));
    assert!((weights.iter().sum::<f64>() - 1.).abs() < 1e-12);
    let worst = (0..n)
        .map(|j| (0..rows).map(|i| weights[i] * m[i * n + j]).sum::<f64>())
        .fold(1., f64::min);
    let lower = safe(m, n, &mut lp);
    assert!((worst - value).abs() < 1e-9, "{worst} vs {value}");
    assert!((value - reference.value).abs() < 1e-9, "{m:?}");
    assert!(lower <= reference.value + 1e-12, "{m:?}");
    assert!(lower >= guarantee(m, n, &mut lp) - 1e-9, "{m:?}");
    weights
}

#[test]
fn pure_floors_keep_their_full_precision() {
    let cases: &[(&[f64], usize, f64)] = &[
        (&[0.2, 0.7, 0.7], 1, 0.7),
        (&[0.6, 0.3, 0.7], 3, 0.3),
        (&[0.8, 0.3, 0.3, 0.1, 0.6, 0.3, 0.9, 0.8, 0.15], 3, 0.3),
        (&[1., 0., 0., 1., 0.7, 0.7], 2, 0.7),
    ];
    for &(m, n, expected) in cases {
        compare(m, n);
        assert_eq!(safe(m, n, &mut MatrixScratch::new()), expected);
    }
}

#[test]
fn two_columns_can_replace_both_endpoint_maximizers() {
    let m = [1., 0., 0., 1., 0.875, 0.5, 0.625, 0.8125];
    let w = compare(&m, 2);
    assert!((w[2] - 1. / 3.).abs() < 1e-12);
    assert!((w[3] - 2. / 3.).abs() < 1e-12);
}

#[test]
fn duplicate_rows_mix_against_a_flat_limiting_column() {
    let a = [1., 0., 0.375, 1.];
    let b = [0., 1., 0.375, 0.25];
    let m = [a, a, b, a, b].concat();
    let w = compare(&m, 4);
    assert_eq!(w.iter().filter(|&&p| p > 0.).count(), 2);
    assert_eq!(safe(&m, 4, &mut MatrixScratch::new()), 0.375);
}

#[test]
fn mixed_floor_rounds_down_and_handles_two_wins_in_one_column() {
    // min(p, (1-p)/4, 1) has maximum 1/5, between adjacent dyadic units.
    let m = [1., 0., 1., 0., 0.25, 1.];
    compare(&m, 3);
    let scale = 1u64 << 32;
    assert_eq!(
        safe(&m, 3, &mut MatrixScratch::new()),
        (scale / 5) as f64 / scale as f64
    );
    // A pure guarantee just below the crossing beats the quantized mixture.
    let floor = 0.2 - 1e-12;
    let m = [1., 0., 0., 0.25, floor, floor];
    assert_eq!(safe(&m, 2, &mut MatrixScratch::new()), floor);
}

#[test]
fn thin_rectangles_and_full_support_match_the_full_lp() {
    let mut seed = 17u32;
    for (rows, n) in [(2, 2), (8, 2), (16, 2), (32, 2), (2, 8), (2, 32)] {
        for _ in 0..12 {
            let m: Vec<_> = (0..rows * n)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 24) as f64 / 255.
                })
                .collect();
            compare(&m, n);
        }
    }
    compare(&[1., 0., 0., 0., 1., 0., 0., 0., 1.], 3);
}

fn check(m: &[f64], n: usize, weights: &mut [f64]) {
    let mut lp = MatrixScratch::new();
    let reference = solve_zero_sum_matrix(m, weights.len(), n, &mut lp).unwrap();
    let hint = suggest(m, n, &mut lp, weights);
    assert!(weights.iter().all(|p| (0.0..=1.0).contains(p)));
    assert!((weights.iter().sum::<f64>() - 1.).abs() < 1e-12);
    let value = (0..n)
        .map(|j| {
            m.chunks_exact(n)
                .zip(weights.iter())
                .map(|(row, p)| p * row[j])
                .sum::<f64>()
        })
        .fold(1., f64::min);
    let lower = safe(m, n, &mut lp);
    assert!(hint <= value && value - hint < 1e-12);
    assert!((value - reference.value).abs() < 1e-9);
    assert!(lower <= reference.value + 1e-12);
    // Allow one dyadic unit per weight and one each for the matrix
    // entries and the final dot product, plus the floating LP tolerance.
    let rounding = (weights.len() + 2) as f64 / SCALE as f64;
    assert!(lower >= reference.value - rounding - 1e-10);
}

#[test]
fn a_warm_pair_must_withstand_a_new_row_and_a_third_reply() {
    let mut m = [1., 0., 1., 0., 1., 1., 0.25, 0.25, 0.];
    let mut weights = [0.1, 0.9, 0.];
    check(&m, 3, &mut weights);
    assert_eq!(weights, [0.5, 0.5, 0.]);
    m[6..8].fill(0.75);
    assert!(pair(&m, 3, 0, 1).is_none());
    let (_, low) = sparse(&m, 3, 1).unwrap();
    assert!((low - 0.6).abs() < 1e-12);
    check(&m, 3, &mut weights);
    assert!((weights[2] - 0.4).abs() < 1e-12);
}

#[test]
fn a_last_column_can_be_binding_or_completely_unknown() {
    let n = 100;
    let mut m = vec![0.; 24 * n];
    let mut weights = [f64::NAN; 24];
    for (i, row) in m.chunks_exact_mut(n).take(3).enumerate() {
        row.fill(1.);
        for (k, j) in [0, 1, n - 1].into_iter().enumerate() {
            row[j] = if i == k { 1. } else { 0. };
        }
    }
    check(&m, n, &mut weights);
    let mut lp = MatrixScratch::new();
    assert_eq!(safe(&m, n, &mut lp), (SCALE / 3) as f64 / SCALE as f64);
    m[3 * n - 1] = 0.;
    assert_eq!(safe(&m, n, &mut lp), 0.);
    assert_eq!(suggest(&m, n, &mut lp, &mut weights), 0.);
}

#[test]
fn three_way_integer_pricing_floors_entries_and_preserves_all_mass() {
    let x = [(0, 0.125), (1, 0.375), (2, 0.5)];
    assert_eq!(certified(&[1.; 6], 2, &x), 1.);
    let v = 0.5_f64.next_down();
    assert_eq!(
        certified(&[1., v, 1., v, 1., v], 2, &x),
        0.5 - 1. / SCALE as f64
    );
}

#[test]
fn broad_support_and_tall_matrices_use_the_same_security_contract() {
    for (rows, n) in [(9, 9), (25, 4)] {
        let mut m = vec![0.; rows * n];
        for i in 0..n {
            m[i * n + i] = 1.;
        }
        check(&m, n, &mut vec![0.; rows]);
    }
}

#[test]
fn repricing_rectangular_matrices_matches_the_full_game() {
    let mut seed = 127u32;
    for (rows, n) in [(5, 6), (12, 8), (8, 25), (24, 100)] {
        let mut weights = vec![0.; rows];
        let mut m = vec![0.; rows * n];
        for _ in 0..4 {
            for v in &mut m {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *v = (seed >> 27) as f64 / 32.;
            }
            check(&m, n, &mut weights);
        }
    }
}

#[test]
fn wide_prices_keep_the_first_binding_reply_and_cover_the_tail() {
    for n in [31, 32, 33, 47, 48, 49, 99, 100, 101, 127, 128, 129] {
        let mut m = vec![1.; n * 3];
        for (i, row) in m.chunks_exact_mut(n).enumerate() {
            row[6] = i as f64 / 8.;
            row[n - 1] = row[6];
        }
        let x = [(0, 0.25), (1, 0.25), (2, 0.5)];
        assert_eq!(pure(&m, n), (2, 0.25));
        assert_eq!(worst(&m, n, &x), (6, 0.15625));
        m[3 * n - 1] = 0.;
        assert_eq!(pure(&m, n), (1, 0.125));
        assert_eq!(worst(&m, n, &x), (n - 1, 0.03125));
    }
}

#[test]
fn grid_prices_a_three_way_plan_above_the_sparse_row_limit() {
    let n = 33;
    let mut m = vec![0.; (ROWS + 1) * n];
    for (i, row) in m.chunks_exact_mut(n).take(3).enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = f64::from((i == j % 3) as u8);
        }
    }
    let (_, _, plan) = grid_plan(&m, n, &mut MatrixScratch::new()).unwrap();
    assert_eq!(plan.iter().map(|t| t.1).sum::<u64>(), SCALE);
    let floor = (0..n)
        .map(|j| {
            plan.iter()
                .map(|&(i, w)| w * m[i * n + j] as u64)
                .sum::<u64>()
        })
        .min()
        .unwrap();
    assert_eq!(floor, SCALE / 3);
}
