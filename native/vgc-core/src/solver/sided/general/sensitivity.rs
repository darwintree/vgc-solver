//! Order real root transitions by their potential effect after re-mixing.
//! The scratch game is used only for choosing the next pair.
use super::*;
use crate::solver::matrix::{solve_matrix_fast, FastSolveHints};

fn next_pair(scores: &[f64], n: usize, visited: &[bool], lp: &mut MatrixScratch) -> Option<usize> {
    let k = scores.len() / n;
    let sol = solve_matrix_fast(scores, k, n, Default::default(), lp).ok()?;
    let hints = FastSolveHints {
        prev_p1: Some(&sol.p1),
        prev_p2: Some(&sol.p2),
        ..Default::default()
    };
    let mut trial = scores.to_vec();
    let mut candidates = Vec::new();
    for (i, &p) in sol.p1.iter().enumerate() {
        if p <= 0. {
            continue;
        }
        for (j, &q) in sol.p2.iter().enumerate() {
            let pos = i * n + j;
            if q > 0. && !visited[pos] && scores[pos] < 1. - 1e-9 {
                candidates.push((pos, p * q * (1. - scores[pos])));
            }
        }
    }
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut best = None;
    let mut gain = -1.;
    // On a one-sided run the other endpoint is unknown. Even a certain
    // win here may have little value if the opponent can switch replies.
    for (pos, _) in candidates.into_iter().take(12) {
        trial[pos] = 1.;
        let value = solve_matrix_fast(&trial, k, n, hints, lp).ok()?.value;
        trial[pos] = scores[pos];
        if value - sol.value > gain + 1e-9 {
            best = Some(pos);
            gain = value - sol.value;
        }
    }
    best
}

impl Proof<'_> {
    pub(super) fn refine_root(
        &mut self,
        s: &State,
        pass: Stage,
        a: &Plan,
        scores: &mut [f64],
    ) -> f64 {
        let n = a.order.len();
        let mut m = Matrix {
            plan: a,
            visited: vec![false; scores.len()],
            scores,
        };
        // Re-solve after each real update. At most one visit per pair
        // at this depth, including all proven equivalent replies.
        while !self.stopped() {
            let start = Instant::now();
            let next = next_pair(m.scores, n, &m.visited, &mut self.lp);
            self.stats.sensitivity_calls += 1;
            self.stats.sensitivity_time += start.elapsed();
            let Some(pos) = next else { break };
            self.fill(s, pass, &mut m, pos / n, pos % n);
        }
        guarantee(m.scores, n, &mut self.lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_substitute_reply_limits_the_gain_of_the_heaviest_pair() {
        // The floor is 1/3. Improving (0,2) to 1 brings column 1 into
        // play and only reaches 12/35. Improving (1,0) reaches 1/2.
        let scores = [0.4, 0.3, 0.3, 0., 0.6, 0.5];
        let mut lp = MatrixScratch::default();
        let mut visited = [false; 6];
        assert_eq!(next_pair(&scores, 3, &visited, &mut lp), Some(3));
        visited[3] = true;
        assert_eq!(next_pair(&scores, 3, &visited, &mut lp), Some(0));
        assert!((guarantee(&scores, 3, &mut lp) - 1. / 3.).abs() < 1e-8);
    }

    #[test]
    fn tied_replies_get_work_even_when_neither_alone_can_raise_the_floor() {
        let mut lp = MatrixScratch::default();
        let mut scores = [0.2, 0.2];
        let mut visited = [false; 2];
        let pos = next_pair(&scores, 2, &visited, &mut lp).unwrap();
        visited[pos] = true;
        scores[pos] = 0.7;
        assert_eq!(next_pair(&scores, 2, &visited, &mut lp), Some(1 - pos));
        assert_eq!(guarantee(&scores, 2, &mut lp), 0.2);
    }
}
