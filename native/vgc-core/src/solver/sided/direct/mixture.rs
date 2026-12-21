//! One-sided score matrices in [0, 1]. Floating point chooses a strategy.
//! Only the pure floor or a full integer repricing can enter the proof.
use super::super::guarantee;
use crate::solver::matrix::{solve_matrix_fast, solve_zero_sum_matrix, MatrixScratch};
use smallvec::{smallvec, SmallVec};

#[cfg(test)]
#[path = "mixture_tests.rs"]
mod tests;

const ROWS: usize = 24;
const SUPPORT: usize = 8;
const EPS: f64 = 1e-12;
type Term = (usize, f64);
type Mix = SmallVec<[Term; SUPPORT]>;

// All scores are finite. Split the dependency chain for wide rows,
// then locate the first minimizer in the original column order.
#[inline]
fn wide_min(values: &[f64]) -> f64 {
    let mut lo = [f64::INFINITY; 8];
    let mut blocks = values.chunks_exact(8);
    for b in &mut blocks {
        for k in 0..8 {
            if b[k] < lo[k] {
                lo[k] = b[k];
            }
        }
    }
    lo.into_iter()
        .chain(blocks.remainder().iter().copied())
        .reduce(|a, b| if b < a { b } else { a })
        .unwrap()
}

#[inline]
fn wide_argmin(values: &[f64]) -> (usize, f64) {
    let low = wide_min(values);
    match values.iter().position(|&v| v == low) {
        Some(i) => (i, values[i]),
        None => minimum(values.iter().copied()),
    }
}

// A row can be discarded as a *pure* candidate at its first non-improvement.
// It is still available in every mixed solve.
fn pure(m: &[f64], n: usize) -> (usize, f64) {
    if n <= 2 {
        let (i, neg) = if n == 1 {
            minimum(m.iter().map(|&v| -v))
        } else {
            minimum(m.chunks_exact(2).map(|r| -r[0].min(r[1])))
        };
        return (i, -neg);
    }
    if n >= 32 {
        let mut best = (0, wide_min(&m[..n]));
        for (i, row) in m.chunks_exact(n).enumerate().skip(1) {
            let low = wide_min(row);
            if low > best.1 {
                best = (i, low);
            }
        }
        return best;
    }
    let mut best = (0, m[..n].iter().copied().fold(1., f64::min));
    'rows: for (i, r) in m.chunks_exact(n).enumerate().skip(1) {
        let mut low = 1_f64;
        for &v in r {
            if v <= best.1 {
                continue 'rows;
            }
            low = low.min(v);
        }
        best = (i, low);
        if low == 1. {
            break;
        }
    }
    best
}

#[inline]
fn minimum(values: impl Iterator<Item = f64>) -> (usize, f64) {
    values
        .enumerate()
        .reduce(|a, b| if b.1 < a.1 { b } else { a })
        .unwrap()
}

fn worst(m: &[f64], n: usize, x: &[Term]) -> (usize, f64) {
    let row = |i: usize| &m[i * n..(i + 1) * n];
    match x {
        _ if (16..=128).contains(&n) => {
            let mut sums = [0.; 128];
            for &(i, p) in x {
                for (s, &v) in sums[..n].iter_mut().zip(row(i)) {
                    *s += p * v;
                }
            }
            wide_argmin(&sums[..n])
        }
        &[(i, p)] => minimum(row(i).iter().map(|&v| p * v)),
        &[(i, p), (k, q)] => minimum(row(i).iter().zip(row(k)).map(|(&a, &b)| p * a + q * b)),
        _ => minimum((0..n).map(|j| x.iter().map(|&(i, p)| p * m[i * n + j]).sum())),
    }
}

// Reject an exploitable restricted solution. The gap tolerance controls
// candidate selection only. Never publish the dual value as a lower bound.
fn checked(m: &[f64], n: usize, x: Mix, low: f64, y: &[Term]) -> Option<(Mix, f64)> {
    for r in m.chunks_exact(n) {
        let high: f64 = y.iter().map(|&(j, q)| q * r[j]).sum();
        if !high.is_finite() || high > low + 16. * EPS {
            return None;
        }
    }
    low.is_finite().then_some((x, low))
}

// Minimize max_i q*a_i + (1-q)*b_i. At a crossing replace the line
// of the same slope sign as the violator. A flat maximizer is itself
// a pure response. The last scan also gives the full dual price.
fn crossing(len: usize, line: impl Fn(usize) -> (f64, f64)) -> Option<(Mix, f64, f64)> {
    let (mut i, mut j) = (0, 0);
    let (mut left, mut right) = line(0);
    for k in 1..len {
        let (a, b) = line(k);
        if a > left {
            (i, left) = (k, a);
        }
        if b > right {
            (j, right) = (k, b);
        }
    }
    for _ in 0..len.min(12) {
        let (a, b) = line(i);
        let (c, d) = line(j);
        if a <= b || d <= c {
            return None;
        }
        let den = (a - b) + (d - c);
        let q = ((d - b) / den).clamp(0., 1.);
        let at = |(x, y): (f64, f64)| q * x + (1. - q) * y;
        let mut high = at((a, b)).max(at((c, d)));
        let mut next = i;
        for k in 0..len {
            let v = at(line(k));
            if v > high {
                high = v;
                next = k;
            }
        }
        if next == i {
            let p = (d - c) / den;
            return Some((smallvec![(i, p), (j, 1. - p)], q, high));
        }
        let (x, y) = line(next);
        if x == y {
            return Some((smallvec![(next, 1.)], q, high));
        }
        if x > y {
            i = next;
        } else {
            j = next;
        }
    }
    None
}

fn pair(m: &[f64], n: usize, i: usize, k: usize) -> Option<(Mix, f64)> {
    // Solve -M^T on two proposed rows, even when their old weights went stale.
    let a = &m[i * n..(i + 1) * n];
    let b = &m[k * n..(k + 1) * n];
    let (y, p, high) = crossing(n, |j| (-a[j], -b[j]))?;
    checked(m, n, smallvec![(i, p), (k, 1. - p)], -high, &y)
}

fn two_columns(m: &[f64], n: usize, j: usize, k: usize) -> Option<(Mix, f64)> {
    let (x, _, high) = crossing(m.len() / n, |i| (m[i * n + j], m[i * n + k]))?;
    let (_, low) = worst(m, n, &x);
    (high <= low + 16. * EPS).then_some((x, low))
}

fn normalize(terms: &mut [Term]) -> Option<()> {
    let sum: f64 = terms.iter().map(|t| t.1).sum();
    if !sum.is_finite() || sum <= EPS {
        return None;
    }
    for (_, p) in terms {
        *p /= sum;
    }
    Some(())
}

// Maximize sum(y) subject to (1 + M)y + slack = 1, y, slack >= 0.
// The nonbasic slacks identify the only rows with nonzero dual prices.
// Keep just their columns of B^-1. Every basic slack already has a unit
// column, so one entering column can be formed from these two parts.
// The tableau has O(rows * support) entries regardless of reply count.
fn sparse(m: &[f64], n: usize, seed: usize) -> Option<(Mix, f64)> {
    let rows = m.len() / n;
    if rows > ROWS {
        return None;
    }
    let mut basis = std::array::from_fn::<_, ROWS, _>(|i| n + i);
    let mut rhs = [1.; ROWS];
    let mut inverse = [[0.; ROWS]; SUPPORT];
    let mut x = [(0usize, 0_f64); SUPPORT];
    let mut count = 0;
    for _ in 0..32 {
        let active = &x[..count];
        let mut direction = [0.; ROWS];
        let (enter, gain) = if let Some(t) = active.iter().position(|&(_, p)| p < -EPS) {
            // A negative dual price lets this row's slack re-enter.
            let (i, p) = active[t];
            direction = inverse[t];
            count -= 1;
            inverse[t] = inverse[count];
            x[t] = x[count];
            (n + i, -p)
        } else {
            let (j, gain) = if count == 0 {
                (seed, 1.)
            } else {
                let (j, v) = worst(m, n, active);
                (j, 1. - active.iter().map(|t| t.1).sum::<f64>() - v)
            };
            if gain <= EPS {
                let mut primal: Mix = active.iter().copied().filter(|t| t.1 > 0.).collect();
                let mut dual: Mix = (0..rows)
                    .filter(|&r| basis[r] < n && rhs[r] > 0.)
                    .map(|r| (basis[r], rhs[r]))
                    .collect();
                normalize(&mut primal)?;
                normalize(&mut dual)?;
                let (_, low) = worst(m, n, &primal);
                return checked(m, n, primal, low, &dual);
            }
            for r in 0..rows {
                if basis[r] >= n {
                    direction[r] = 1. + m[(basis[r] - n) * n + j];
                } else if basis[r] == j {
                    return None;
                }
            }
            for (t, &(i, _)) in active.iter().enumerate() {
                let a = 1. + m[i * n + j];
                for r in 0..rows {
                    direction[r] += a * inverse[t][r];
                }
            }
            (j, gain)
        };

        let mut leave = None;
        let mut step = f64::INFINITY;
        for r in 0..rows {
            if direction[r] > EPS {
                let ratio = rhs[r] / direction[r];
                if ratio < step {
                    leave = Some(r);
                    step = ratio;
                }
            }
        }
        let r = leave?;
        if step < -EPS || !step.is_finite() {
            return None;
        }
        if basis[r] >= n {
            if count == SUPPORT {
                return None;
            }
            // The leaving slack used to be basic with zero reduced cost.
            x[count] = (basis[r] - n, 0.);
            inverse[count] = [0.; ROWS];
            inverse[count][r] = 1.;
            count += 1;
        }
        basis[r] = enter;
        let pivot = direction[r].recip();
        let update = |v: &mut [f64; ROWS]| {
            let scale = v[r] * pivot;
            for k in 0..rows {
                v[k] -= scale * direction[k];
            }
            v[r] = scale;
            scale
        };
        update(&mut rhs);
        for t in 0..count {
            x[t].1 += gain * update(&mut inverse[t]);
        }
    }
    None
}

// A pure saddle needs a cap on the entire column, including rows that
// lost the pure competition. Otherwise seed pricing with a binding reply.
fn start(m: &[f64], n: usize) -> (usize, f64, Option<usize>) {
    let (i, floor) = pure(m, n);
    if n == 1 || m.len() == n || floor == 1. {
        return (i, floor, None);
    }
    let mut seed = None;
    for (j, &v) in m[i * n..(i + 1) * n].iter().enumerate() {
        if v == floor {
            if m.chunks_exact(n).all(|r| r[j] <= floor) {
                return (i, floor, None);
            }
            seed.get_or_insert(j);
        }
    }
    (i, floor, seed)
}

fn propose(m: &[f64], n: usize, seed: usize, previous: &[f64]) -> Option<(Mix, f64)> {
    let rows = m.len() / n;
    if n == 2 {
        return two_columns(m, n, 0, 1);
    }
    if rows == 2 {
        return pair(m, n, 0, 1);
    }
    let mut used = previous.iter().enumerate().filter(|&(_, &p)| p > 0.);
    if let (Some((i, _)), Some((k, _)), None) = (used.next(), used.next(), used.next()) {
        if let Some(solution) = pair(m, n, i, k) {
            return Some(solution);
        }
    }
    // A pure best response to the binding reply suggests a second column.
    // The two-column envelope handles arbitrary external rows in one pass
    // per pivot. A third binding column requires further pricing.
    let (i, _) = minimum(m.chunks_exact(n).map(|r| -r[seed]));
    let row = &m[i * n..(i + 1) * n];
    let (j, _) = if n >= 32 {
        wide_argmin(row)
    } else {
        minimum(row.iter().copied())
    };
    if j != seed {
        if let Some(solution) = two_columns(m, n, seed, j) {
            return Some(solution);
        }
    }
    sparse(m, n, seed)
}

const SCALE: u64 = 1 << 32;

fn integer_weights(x: &[Term]) -> [u64; SUPPORT] {
    let mut weights = [0u64; SUPPORT];
    let mut used = 0;
    let mut total = 0.;
    for (t, &(_, p)) in x.iter().enumerate() {
        total += p;
        let cut = if t + 1 == x.len() {
            SCALE
        } else {
            ((total * SCALE as f64).round() as u64).clamp(used, SCALE)
        };
        weights[t] = cut - used;
        used = cut;
    }
    weights
}

// The grid has exactly representable scores in units of 2^-30. Return
// a proposal only. The grid must price it against every current reply.
pub(super) fn grid_plan(
    m: &[f64],
    n: usize,
    lp: &mut MatrixScratch,
) -> Option<(usize, f64, SmallVec<[(usize, u64); SUPPORT]>)> {
    let (best, floor, seed) = start(m, n);
    let Some(j) = seed else {
        return Some((best, floor, smallvec![(best, SCALE)]));
    };
    // An ill-conditioned basis can defeat both the sparse proposal and
    // the dense LP. Try a different basis via the restricted game. Only
    // the usual full integer repricing in the caller can admit a plan.
    let mix = match propose(m, n, j, &[]) {
        Some((mix, _)) => mix,
        None => {
            let sol = solve_matrix_fast(m, m.len() / n, n, Default::default(), lp).ok()?;
            sol.p1
                .into_iter()
                .enumerate()
                .filter(|&(_, p)| p > 0.)
                .collect()
        }
    };
    if mix.is_empty() || mix.len() > SUPPORT {
        return None;
    }
    let weights = integer_weights(&mix);
    let plan = mix
        .into_iter()
        .zip(weights)
        .filter_map(|((i, _), w)| (w > 0).then_some((i, w)))
        .collect();
    Some((best, floor, plan))
}

// Round cumulative probabilities, pinning the endpoints at 0 and 2^32.
// Every integer weight is nonnegative and their sum is exact. Even a
// column of wins fits in u128 (the sum can be exactly 2^64).
fn certified(m: &[f64], n: usize, x: &[Term]) -> f64 {
    let units = |v: f64| (v * SCALE as f64) as u64 as u128;
    if let &[(i, p), (k, _)] = x {
        let w = ((p * SCALE as f64).round() as u64).min(SCALE);
        let a = &m[i * n..(i + 1) * n];
        let b = &m[k * n..(k + 1) * n];
        let low = a
            .iter()
            .zip(b)
            .map(|(&u, &v)| u128::from(w) * units(u) + u128::from(SCALE - w) * units(v))
            .min()
            .unwrap();
        return (low >> 32) as f64 / SCALE as f64;
    }
    let weights = integer_weights(x);
    let mut low = SCALE;
    for j in 0..n {
        let mut dot = 0u128;
        for (t, &(i, _)) in x.iter().enumerate() {
            dot += u128::from(weights[t]) * units(m[i * n + j]);
        }
        low = low.min((dot >> 32) as u64);
    }
    low as f64 / SCALE as f64
}

pub(super) fn safe(m: &[f64], n: usize, lp: &mut MatrixScratch) -> f64 {
    let (_, floor, seed) = start(m, n);
    let Some(seed) = seed else {
        return floor;
    };
    match propose(m, n, seed, &[]) {
        Some((x, _)) => floor.max(certified(m, n, &x)),
        None => guarantee(m, n, lp),
    }
}

pub(super) fn suggest(m: &[f64], n: usize, lp: &mut MatrixScratch, weights: &mut [f64]) -> f64 {
    let (best, floor, seed) = start(m, n);
    let solution = seed.and_then(|j| {
        propose(m, n, j, weights).or_else(|| {
            let sol = solve_zero_sum_matrix(m, weights.len(), n, lp).ok()?;
            let x: Mix = sol
                .p1
                .into_iter()
                .enumerate()
                .filter(|t| t.1 > 0.)
                .collect();
            let (_, low) = worst(m, n, &x);
            Some((x, low))
        })
    });
    weights.fill(0.);
    if let Some((x, low)) = solution {
        // For scores in [0,1] and near-unit mass every partial sum is
        // below 2. Charge one absolute epsilon per multiply and add, and
        // allow for normalization by the actual mass of the returned mix.
        let mass = x.iter().fold(0., |s, t| (s + t.1).next_up());
        let guarded = (low - 2. * x.len() as f64 * f64::EPSILON).next_down();
        let value = (guarded / mass.max(1.)).next_down();
        if (mass - 1.).abs() <= EPS && value > floor {
            for &(i, p) in &x {
                weights[i] = p;
            }
            return value;
        }
    }
    weights[best] = 1.;
    floor
}
