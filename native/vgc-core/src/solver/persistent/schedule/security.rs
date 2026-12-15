//! Root maximin proposals. The two games use L and transposed S-U.
//! Only the integer replay over every legal reply can justify publication.
use super::*;
use crate::solver::matrix::{solve_zero_sum_matrix, MatrixScratch};

pub(super) struct Security {
    pub weights: Vec<u64>,
    pub gains: Vec<u64>,
    pub floor: u64,
}

impl View {
    pub(super) fn security(&self, upper: bool, stored: &[u64]) -> Result<Option<Security>> {
        let (n, m) = if upper {
            (self.cols, self.rows)
        } else {
            (self.rows, self.cols)
        };
        // Every mixture's floor is bounded by the weakest reply's
        // best individual gain. This also detects uncovered replies.
        let ceiling = if upper {
            S - self.row_upper.iter().max().unwrap().ticks()
        } else {
            self.col_lower.iter().min().unwrap().ticks()
        };
        if ceiling == 0 {
            return Ok(None);
        }
        let gain = |i: usize, j: usize| {
            if upper {
                S - self.at(j * self.cols + i).bounds.upper.ticks()
            } else {
                self.at(i * self.cols + j).bounds.lower.ticks()
            }
        };
        let mut best = None::<Security>;
        let mut consider = |weights: Vec<u64>| -> Result<bool> {
            let total = arithmetic::total(&weights)?;
            let mut sums = vec![0u128; m];
            for (i, &w) in weights.iter().enumerate().filter(|(_, w)| **w > 0) {
                for (j, sum) in sums.iter_mut().enumerate() {
                    *sum += u128::from(w) * u128::from(gain(i, j));
                }
            }
            let gains: Vec<_> = sums.into_iter().map(|s| (s / total) as u64).collect();
            let floor = *gains.iter().min().unwrap();
            if floor > 0 && best.as_ref().is_none_or(|b| floor > b.floor) {
                best = Some(Security {
                    weights,
                    gains,
                    floor,
                });
            }
            Ok(floor == ceiling)
        };
        // An exact integer equality is safe to reuse on any restart.
        // Even a one-tick difference may change the binding reply.
        if consider(stored.to_vec())? {
            return Ok(best);
        }
        // Even if the proposal solver fails, a pure certificate or the
        // uniform mixture over productive actions can improve the floor.
        let mut productive = vec![0; n];
        let mut pure = (0, 0);
        for (i, weight) in productive.iter_mut().enumerate() {
            let mut floor = S;
            for j in 0..m {
                let g = gain(i, j);
                if g != 0 {
                    *weight = 1;
                }
                floor = floor.min(g);
            }
            if floor > pure.0 {
                pure = (floor, i);
            }
        }
        if (pure.0 > 0 && consider(witness::pure(n, pure.1))?) || consider(productive)? {
            return Ok(best);
        }
        // Bound scratch even for unusually wide synthetic action axes.
        // Shifting by one in the simplex can lose tiny gains, so normalize
        // the gain matrix itself, before proposing either strategy.
        if n.max(m) <= 256 && n > 1 && m > 1 {
            let mut matrix = Vec::with_capacity(n * m);
            for i in 0..n {
                for j in 0..m {
                    matrix.push(gain(i, j) as f64);
                }
            }
            let scale = matrix.iter().copied().fold(0., f64::max);
            for v in &mut matrix {
                *v /= scale;
            }
            if let Ok(solution) = solve_zero_sum_matrix(&matrix, n, m, &mut MatrixScratch::new()) {
                // Try small integer ratios as well as a high-precision grid.
                // E.g. 1:2 is exact and avoids losing a tick at a binding tie.
                let smallest = solution
                    .p1
                    .iter()
                    .copied()
                    .filter(|&w| w > 0.)
                    .fold(1., f64::min);
                for factor in [
                    (1. / smallest).min((1u64 << 48) as f64),
                    (1u64 << 48) as f64,
                ] {
                    let w: Vec<_> = solution
                        .p1
                        .iter()
                        .map(|p| (p.clamp(0., 1.) * factor).round() as u64)
                        .collect();
                    if w.iter().any(|&x| x > 0) {
                        consider(w)?;
                    }
                }
            }
        }
        Ok(best)
    }
}
