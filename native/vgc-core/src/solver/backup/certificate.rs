//! L4 best-response checks. The row minima and column maxima are rebuilt for
//! every touched axis, including every coordinate of a folded group.

use crate::solver::arena::{SparseSupport, EPSILON};
use crate::solver::matrix::MatrixSolution;
use smallvec::SmallVec;

type Support = SmallVec<[(usize, f64); 4]>;

fn support(weights: &[f64], size: usize) -> Option<Support> {
    if weights.len() != size {
        return None;
    }
    let mut entries = Support::new();
    let mut total = 0.0;
    for (idx, &w) in weights.iter().enumerate() {
        if !w.is_finite() || w < 0.0 {
            return None;
        }
        if w > 0.0 {
            total += w;
            entries.push((idx, w));
        }
    }
    ((total - 1.0).abs() <= EPSILON).then_some(entries)
}

/// Floating-point rounding slack for verifying an unchanged equilibrium value.
/// Strictly below `EPSILON / 2` so any `EPSILON`-level bound movement still
/// triggers a fresh solve, while mixed dot-product rounding (`~1e-16..1e-14`)
/// and strictly-better payoffs in `[v - EPSILON, v)` no longer defeat reuse.
const CERT_ROUND_EPS: f64 = 1e-13;

#[inline]
fn all_rows_ok(
    v: f64,
    y: &[(usize, f64)],
    data: impl Fn(usize) -> f64 + Copy,
    m: usize,
    n: usize,
) -> bool {
    (0..m).all(|i| {
        let payoff: f64 = y.iter().map(|&(j, w)| data(i * n + j) * w).sum();
        payoff <= v + CERT_ROUND_EPS
    })
}

#[inline]
fn all_cols_ok(v: f64, x: &[(usize, f64)], data: impl Fn(usize) -> f64 + Copy, n: usize) -> bool {
    (0..n).all(|j| {
        let payoff: f64 = x.iter().map(|&(i, w)| data(i * n + j) * w).sum();
        payoff >= v - CERT_ROUND_EPS
    })
}

/// Extracts and certifies the sparse positive support of a fresh solution once.
pub(super) fn build_support(
    solution: &MatrixSolution,
    data: impl Fn(usize) -> f64 + Copy,
    row_mins: &[f64],
    col_maxs: &[f64],
) -> Option<SparseSupport> {
    let (m, n) = (row_mins.len(), col_maxs.len());
    let p1 = support(&solution.p1, m)?;
    let p2 = support(&solution.p2, n)?;
    let v = solution.value;
    let cert_tight = if !v.is_finite() {
        false
    } else if let ([(i, 1.0)], [(j, 1.0)]) = (&p1[..], &p2[..]) {
        row_mins[*i] == v && col_maxs[*j] == v
    } else {
        all_rows_ok(v, &p2, data, m, n) && all_cols_ok(v, &p1, data, n)
    };
    Some(SparseSupport { p1, p2, cert_tight })
}

/// Reuse only at the same value (up to `CERT_ROUND_EPS` dot-product rounding).
/// A hit publishes no new bound or provenance; soundness is preserved by L4/L5.
pub(super) fn reusable(
    solution: &MatrixSolution,
    data: impl Fn(usize) -> f64 + Copy,
    row_mins: &[f64],
    col_maxs: &[f64],
) -> bool {
    let v = solution.value;
    if !v.is_finite() {
        return false;
    }
    let (m, n) = (row_mins.len(), col_maxs.len());
    let (Some(x), Some(y)) = (support(&solution.p1, m), support(&solution.p2, n)) else {
        return false;
    };
    if let ([(i, 1.0)], [(j, 1.0)]) = (&x[..], &y[..]) {
        return row_mins[*i] == v && col_maxs[*j] == v;
    }
    // Include even tiny positive weights. Off-support actions can become
    // profitable deviations, so both scans cover the full opponent axis.
    all_rows_ok(v, &y, data, m, n) && all_cols_ok(v, &x, data, n)
}

/// Incremental monotone certificate check using cached sparse supports.
///
/// For `k == 0` (LOWER), entries only increase (`new_lo > old_lo`), so
/// `(x^T data)_j >= v - CERT_ROUND_EPS` is preserved automatically for all `j`,
/// and `(data y)_i <= v + CERT_ROUND_EPS` can only fail on rows `i` touched at
/// some `j in supp(y)`. Symmetrically for `k == 1` (UPPER), entries only
/// decrease so only cols `j` touched at some `i in supp(x)` can fail.
#[allow(clippy::too_many_arguments)]
pub(super) fn reusable_incremental(
    k: usize,
    solution: &MatrixSolution,
    sup: &SparseSupport,
    data: impl Fn(usize) -> f64 + Copy,
    row_mins: &[f64],
    col_maxs: &[f64],
    changed: &[(u16, u16)],
    non_monotone: bool,
) -> bool {
    let v = solution.value;
    if !v.is_finite() {
        return false;
    }
    let (m, n) = (row_mins.len(), col_maxs.len());
    if let ([(i, 1.0)], [(j, 1.0)]) = (&sup.p1[..], &sup.p2[..]) {
        return row_mins[*i] == v && col_maxs[*j] == v;
    }
    if !sup.cert_tight || non_monotone {
        return all_rows_ok(v, &sup.p2, data, m, n) && all_cols_ok(v, &sup.p1, data, n);
    }
    if changed.is_empty() {
        return true;
    }
    if k == 0 {
        for &(ci, cj) in changed {
            let j = cj as usize;
            if sup.p2.iter().any(|&(col, _)| col == j) {
                let i = ci as usize;
                let payoff: f64 = sup.p2.iter().map(|&(col, w)| data(i * n + col) * w).sum();
                if payoff > v + CERT_ROUND_EPS {
                    return false;
                }
            }
        }
        true
    } else {
        for &(ci, cj) in changed {
            let i = ci as usize;
            if sup.p1.iter().any(|&(row, _)| row == i) {
                let j = cj as usize;
                let payoff: f64 = sup.p1.iter().map(|&(row, w)| data(row * n + j) * w).sum();
                if payoff < v - CERT_ROUND_EPS {
                    return false;
                }
            }
        }
        true
    }
}

/// A new pure saddle needs no LP either. The two extrema must coincide
/// exactly. The caller still certifies the new strategy and its provenance.
pub(super) fn saddle(row_mins: &[f64], col_maxs: &[f64]) -> Option<MatrixSolution> {
    let mut i = 0;
    for r in 1..row_mins.len() {
        if row_mins[r] > row_mins[i] {
            i = r;
        }
    }
    let value = row_mins[i];
    let j = col_maxs.iter().position(|&max| max == value)?;
    let mut p1 = vec![0.0; row_mins.len()];
    let mut p2 = vec![0.0; col_maxs.len()];
    p1[i] = 1.0;
    p2[j] = 1.0;
    Some(MatrixSolution { value, p1, p2 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_certificate_checks_both_players_including_outside_actions() {
        let mut s = MatrixSolution {
            value: 0.0,
            p1: vec![0.5, 0.5, 0.0],
            p2: vec![0.5, 0.5, 0.0],
        };
        let ok = |s: &MatrixSolution, a: &[f64]| reusable(s, |idx| a[idx], &[-1.0; 3], &[1.0; 3]);
        let mut a = [1., -1., 0.25, -1., 1., 0.25, -0.25, -0.25, 0.];
        assert!(ok(&s, &a));
        a[6] = 0.2;
        a[8] = 1.0;
        assert!(ok(&s, &a));
        a[7] = -0.2 + EPSILON;
        assert!(!ok(&s, &a));
        a[7] = -0.25;
        a[5] = -0.25 - EPSILON;
        assert!(!ok(&s, &a));
        a[5] = 0.25;
        a[1] = -0.9;
        assert!(!ok(&s, &a));
        a[1] = -1.;
        s.p2[2] = f64::NAN;
        assert!(!ok(&s, &a));
    }

    #[test]
    fn mixed_certificate_tolerates_ieee_dot_rounding_only() {
        let s = MatrixSolution {
            value: 1.0 / 3.0,
            p1: vec![1.0 / 3.0, 2.0 / 3.0],
            p2: vec![1.0 / 3.0, 2.0 / 3.0],
        };
        let a = [1.0, 0.0, 0.0, 0.5];
        assert!(reusable(&s, |idx| a[idx], &[0.0, 0.0], &[1.0, 0.5]));
        // Strictly-better off-value payoff within `[v - EPSILON, v)` still reuses.
        let slightly_tighter = [1.0 - 1e-13, 0.0, 0.0, 0.5];
        assert!(reusable(
            &s,
            |idx| slightly_tighter[idx],
            &[0.0, 0.0],
            &[1.0, 0.5]
        ));
        // Real EPSILON-level shift invalidates reuse.
        let shifted = [1.0 + 3.0 * EPSILON, 0.0, 0.0, 0.5];
        assert!(!reusable(&s, |idx| shifted[idx], &[0.0, 0.0], &[1.0, 0.5]));
    }

    #[test]
    fn incremental_reusable_matches_full_check_on_monotone_updates() {
        let s = MatrixSolution {
            value: 0.0,
            p1: vec![0.5, 0.5, 0.0],
            p2: vec![0.5, 0.5, 0.0],
        };
        let mut a = [1., -1., 0.25, -1., 1., 0.25, -0.25, -0.25, 0.];
        let sup = build_support(&s, |idx| a[idx], &[-1.0; 3], &[1.0; 3]).unwrap();
        assert!(sup.cert_tight);

        // LOWER (k = 0): raising an off-support column (j = 2) keeps certificate valid.
        a[8] = 1.0;
        assert!(reusable_incremental(
            0,
            &s,
            &sup,
            |idx| a[idx],
            &[-1.0; 3],
            &[1.0; 3],
            &[(2, 2)],
            false
        ));
        assert!(reusable(&s, |idx| a[idx], &[-1.0; 3], &[1.0; 3]));

        // LOWER (k = 0): raising (2, 0) on support col 0 within v stays valid,
        // raising (2, 1) above v invalidates just like full check.
        a[6] = 0.2;
        assert!(reusable_incremental(
            0,
            &s,
            &sup,
            |idx| a[idx],
            &[-1.0; 3],
            &[1.0; 3],
            &[(2, 0)],
            false
        ));
        a[7] = -0.2 + EPSILON;
        assert!(!reusable_incremental(
            0,
            &s,
            &sup,
            |idx| a[idx],
            &[-1.0; 3],
            &[1.0; 3],
            &[(2, 1)],
            false
        ));
        assert!(!reusable(&s, |idx| a[idx], &[-1.0; 3], &[1.0; 3]));

        // UPPER (k = 1): lowering off-support row (i = 2) keeps certificate valid,
        // lowering (1, 2) on support row 1 below v invalidates.
        let mut u = [1., -1., 0.25, -1., 1., 0.25, -0.25, -0.25, 0.];
        let usup = build_support(&s, |idx| u[idx], &[-1.0; 3], &[1.0; 3]).unwrap();
        u[8] = -1.0;
        assert!(reusable_incremental(
            1,
            &s,
            &usup,
            |idx| u[idx],
            &[-1.0; 3],
            &[1.0; 3],
            &[(2, 2)],
            false
        ));
        u[5] = -0.25 - EPSILON;
        assert!(!reusable_incremental(
            1,
            &s,
            &usup,
            |idx| u[idx],
            &[-1.0; 3],
            &[1.0; 3],
            &[(1, 2)],
            false
        ));
        assert!(!reusable(&s, |idx| u[idx], &[-1.0; 3], &[1.0; 3]));
    }
}
