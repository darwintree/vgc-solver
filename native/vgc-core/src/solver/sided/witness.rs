//! The LP proposes rows. Only a complete repricing of a feasible strategy
//! can set an endpoint. All dyadic weights fit exactly into JSON numbers.
use super::{solve_zero_sum_matrix, Certificate, MatrixScratch};

pub const WEIGHT_SCALE: u64 = 1 << 32;

pub struct Witness {
    pub weights: Vec<u64>,
    pub reply_scores: Vec<f64>,
    pub guarantee: f64,
}

/// Return the upper endpoint and width rounded toward +infinity. Both the
/// progress check and the exported certificate must compare the same width.
pub fn upper_and_width(lower: f64, opponent: f64) -> Result<(f64, f64), &'static str> {
    // FastTwoSum(a, -b) recovers the sign of the residual for a >= b >= 0.
    let difference = |a: f64, b: f64| {
        let d = a - b;
        if a - d > b {
            d.next_up()
        } else {
            d
        }
    };
    if !(0.0..=1.).contains(&opponent) {
        return Err("invalid opponent score");
    }
    let upper = difference(1., opponent);
    if !(0.0..=upper).contains(&lower) {
        return Err("conflicting root scores");
    }
    Ok((upper, difference(upper, lower)))
}

enum Plan {
    Pure(usize),
    Mixed(Vec<u64>),
}

impl Plan {
    fn price(&self, m: &[f64], n: usize, j: usize) -> f64 {
        match self {
            Self::Pure(i) => m[i * n + j],
            Self::Mixed(weights) => {
                let dot = weights
                    .iter()
                    .enumerate()
                    .map(|(i, &w)| {
                        u128::from(w) * u128::from((m[i * n + j] * WEIGHT_SCALE as f64) as u64)
                    })
                    .sum::<u128>();
                (dot >> 32) as f64 / WEIGHT_SCALE as f64
            }
        }
    }
}

/// Quantize the proposed mixture to exact dyadic weights. Downward rounding
/// each entry, then taking the worst response, protects against LP error.
fn security(m: &[f64], n: usize, lp: &mut MatrixScratch) -> (f64, Plan) {
    let (best, floor) = m
        .chunks_exact(n)
        .enumerate()
        .map(|(i, r)| (i, r.iter().copied().fold(1., f64::min)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    let rows = m.len() / n;
    // If a column caps every row at the pure floor, the saddle is exact.
    if rows == 1
        || floor == 1.
        || (0..n).any(|j| m[best * n + j] == floor && (0..rows).all(|i| m[i * n + j] <= floor))
    {
        return (floor, Plan::Pure(best));
    }
    let Ok(sol) = solve_zero_sum_matrix(m, rows, n, lp) else {
        return (floor, Plan::Pure(best));
    };
    let mut left = WEIGHT_SCALE;
    let mut weights = sol
        .p1
        .iter()
        .map(|&p| {
            let w = ((p * WEIGHT_SCALE as f64) as u64).min(left);
            left -= w;
            w
        })
        .collect::<Vec<_>>();
    weights[best] += left;
    let plan = Plan::Mixed(weights);
    let worst = (0..n).map(|j| plan.price(m, n, j)).fold(1., f64::min);
    if worst > floor {
        (worst, plan)
    } else {
        (floor, Plan::Pure(best))
    }
}

pub(super) fn guarantee(m: &[f64], n: usize, lp: &mut MatrixScratch) -> f64 {
    security(m, n, lp).0
}

fn witness(c: &Certificate, n: usize, lp: &mut MatrixScratch) -> Witness {
    let m = c.scores.concat();
    let (guarantee, plan) = security(&m, n, lp);
    let reply_scores = (0..n).map(|j| plan.price(&m, n, j)).collect();
    let weights = match plan {
        Plan::Pure(i) => {
            let mut w = vec![0; c.rows.len()];
            w[i] = WEIGHT_SCALE;
            w
        }
        Plan::Mixed(w) => w,
    };
    Witness {
        weights,
        reply_scores,
        guarantee,
    }
}

/// Both proof matrices have proposing rows and all legal opponent replies.
/// A cutoff before the first row leaves one arbitrary row with zero credit.
pub fn verify_pair(
    certs: &mut [Certificate; 2],
    counts: [usize; 2],
) -> Result<[Witness; 2], &'static str> {
    if counts.contains(&0) {
        return Err("expected nonterminal action spaces");
    }
    for (side, c) in certs.iter_mut().enumerate() {
        if c.rows.len() != c.scores.len() {
            return Err("inconsistent row count");
        }
        let n = counts[side ^ 1];
        if c.rows.is_empty() {
            c.rows.push(0);
            c.scores.push(vec![0.; n]);
        }
        let mut seen = vec![false; counts[side]];
        for (&i, row) in c.rows.iter().zip(&c.scores) {
            if i >= seen.len()
                || seen[i]
                || row.len() != n
                || row.iter().any(|v| !(0.0..=1.).contains(v))
            {
                return Err("invalid row or incomplete response matrix");
            }
            seen[i] = true;
        }
    }
    let [a, b] = certs;
    for (&i, u) in a.rows.iter().zip(&a.scores) {
        for (&j, v) in b.rows.iter().zip(&b.scores) {
            // Sterbenz: the complement of the larger entry is exact
            // whenever a conflict is possible.
            let (x, y) = (u[j], v[i]);
            if x.max(y) >= 0.5 && x.min(y) > 1. - x.max(y) {
                return Err("conflicting directional bounds");
            }
        }
    }
    let mut lp = MatrixScratch::new();
    Ok([
        witness(a, counts[1], &mut lp),
        witness(b, counts[0], &mut lp),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cert(rows: Vec<usize>, scores: Vec<Vec<f64>>) -> Certificate {
        Certificate {
            rows,
            scores,
            stats: Default::default(),
        }
    }

    #[test]
    fn transpose_and_price_all_replies_with_an_exact_weight_sum() {
        let mut c = [
            cert(vec![0, 1], vec![vec![0., 1., 1.], vec![1., 1., 0.]]),
            cert(vec![2, 0], vec![vec![0., 1.], vec![1., 0.]]),
        ];
        let w = verify_pair(&mut c, [2, 3]).unwrap();
        assert_eq!(w[0].reply_scores, [0.5, 1., 0.5]);
        for p in w {
            assert_eq!(p.weights, [WEIGHT_SCALE / 2; 2]);
            assert_eq!(p.guarantee, 0.5);
        }
    }

    #[test]
    fn reject_sub_ulp_conflicts_and_missing_replies() {
        let mut c = [
            cert(vec![0], vec![vec![1.]]),
            cert(vec![0], vec![vec![f64::from_bits(1)]]),
        ];
        assert!(verify_pair(&mut c, [1, 1]).is_err());
        assert!(verify_pair(&mut c, [1, 2]).is_err());
    }

    #[test]
    fn interrupted_search_gives_zero_against_every_response() {
        let mut c = [cert(vec![], vec![]), cert(vec![0], vec![vec![0.8]])];
        let w = verify_pair(&mut c, [1, 2]).unwrap();
        assert_eq!(w[0].weights, [WEIGHT_SCALE]);
        assert_eq!(w[0].reply_scores, [0., 0.]);
        assert_eq!(w[1].guarantee, 0.8);
    }
}
