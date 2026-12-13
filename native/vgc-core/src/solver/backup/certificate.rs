//! L4 best-response checks. The row minima and column maxima are rebuilt for
//! every touched axis, including every coordinate of a folded group.

use crate::solver::arena::EPSILON;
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

/// Reuse only at the same value (up to `CERT_ROUND_EPS` dot-product rounding).
/// A hit publishes no new bound or provenance; soundness is preserved by L4/L5.
pub(super) fn reusable(
    solution: &MatrixSolution,
    data: &[f64],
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
    (0..m).all(|i| {
        let payoff: f64 = y.iter().map(|&(j, w)| data[i * n + j] * w).sum();
        payoff <= v + CERT_ROUND_EPS
    }) && (0..n).all(|j| {
        let payoff: f64 = x.iter().map(|&(i, w)| data[i * n + j] * w).sum();
        payoff >= v - CERT_ROUND_EPS
    })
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
        let ok = |s: &MatrixSolution, a: &[f64]| reusable(s, a, &[-1.0; 3], &[1.0; 3]);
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
        assert!(reusable(&s, &a, &[0.0, 0.0], &[1.0, 0.5]));
        // Strictly-better off-value payoff within `[v - EPSILON, v)` still reuses.
        let slightly_tighter = [1.0 - 1e-13, 0.0, 0.0, 0.5];
        assert!(reusable(&s, &slightly_tighter, &[0.0, 0.0], &[1.0, 0.5]));
        // Real EPSILON-level shift invalidates reuse.
        let shifted = [1.0 + 3.0 * EPSILON, 0.0, 0.0, 0.5];
        assert!(!reusable(&s, &shifted, &[0.0, 0.0], &[1.0, 0.5]));
    }
}
