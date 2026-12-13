//! Predictive regret matching+ for a zero-sum matrix. This approximation is
//! deliberately independent of solver::matrix and its certificate checks.

use std::time::Instant;

struct Player {
    regret: Vec<f64>,
    strategy: Vec<f64>,
    average: Vec<f64>,
    utility: Vec<f64>,
}

impl Player {
    fn new(n: usize) -> Self {
        Self {
            regret: vec![0.; n],
            strategy: vec![1. / n as f64; n],
            average: vec![0.; n],
            utility: vec![0.; n],
        }
    }

    fn update(&mut self, weight: f64) {
        let ev = dot(&self.strategy, &self.utility);
        let mut sum = 0.;
        for i in 0..self.strategy.len() {
            self.average[i] += weight * self.strategy[i];
            let delta = self.utility[i] - ev;
            self.regret[i] = (self.regret[i] + delta).max(0.);
            // Predict the next regret increment with the current one.
            self.strategy[i] = (self.regret[i] + delta).max(0.);
            sum += self.strategy[i];
        }
        if sum > 0. {
            self.strategy.iter_mut().for_each(|x| *x /= sum);
        } else {
            let uniform = 1. / self.strategy.len() as f64;
            self.strategy.fill(uniform);
        }
        self.utility.fill(0.);
    }
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

pub(super) fn solve(
    data: &[f32],
    m: usize,
    n: usize,
    deadline: Instant,
) -> Option<(Vec<f64>, Vec<f64>, f64)> {
    let (mut row, mut col) = (Player::new(m), Player::new(n));
    let mut total = 0.;
    for t in 1..=80 {
        if Instant::now() >= deadline {
            return None;
        }
        for (i, values) in data.chunks_exact(n).enumerate() {
            let mut ev = 0.;
            for ((&v, &p), u) in values.iter().zip(&col.strategy).zip(&mut col.utility) {
                ev += v as f64 * p;
                *u -= v as f64 * row.strategy[i];
            }
            row.utility[i] = ev;
        }
        let weight = (t * t) as f64;
        row.update(weight);
        col.update(weight);
        total += weight;
    }
    for x in row.average.iter_mut().chain(&mut col.average) {
        *x /= total;
    }
    for (i, values) in data.chunks_exact(n).enumerate() {
        row.utility[i] = values
            .iter()
            .zip(&col.average)
            .map(|(&v, p)| v as f64 * p)
            .sum();
    }
    let value = dot(&row.utility, &row.average).clamp(-1., 1.);
    Some((row.average, col.average, value))
}
