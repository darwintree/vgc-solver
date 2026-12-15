//! Evaluate every opposing reply on the integer grid. A missing cell
//! contributes zero lower gain. No tactical hint enters these sums.
use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coverage {
    pub replies: Vec<Score>,
    pub deficit: u128,
    pub positive: usize,
    pub reached: usize,
}

impl Coverage {
    pub(super) fn new(replies: Vec<Score>, target: Score) -> Self {
        let deficit = replies
            .iter()
            .map(|p| target.ticks().saturating_sub(p.ticks()) as u128)
            .sum();
        let positive = replies.iter().filter(|p| **p > Score::ZERO).count();
        let reached = replies.iter().filter(|p| **p >= target).count();
        Self {
            replies,
            deficit,
            positive,
            reached,
        }
    }

    pub(super) fn floor(&self) -> Score {
        self.replies.iter().copied().min().unwrap_or(Score::ZERO)
    }
    fn rank(&self) -> (u128, Reverse<Score>, Reverse<usize>, Reverse<usize>) {
        (
            self.deficit,
            Reverse(self.floor()),
            Reverse(self.reached),
            Reverse(self.positive),
        )
    }
}

impl View {
    pub(super) fn coverage(&self, w: &[u64], target: Score) -> Result<Coverage> {
        if w.len() != self.rows {
            return Err(Error::Invalid("row weights"));
        }
        let total = arithmetic::total(w)?;
        let mut sums = vec![0u128; self.cols];
        for (row, &weight) in w.iter().enumerate().filter(|(_, weight)| **weight != 0) {
            let start = row * self.cols;
            for (j, sum) in sums.iter_mut().enumerate() {
                *sum += weight as u128 * self.at(start + j).bounds.lower.ticks() as u128;
            }
        }
        let replies = sums
            .into_iter()
            .map(|s| Score::new((s / total) as u64))
            .collect::<Result<_>>()?;
        Ok(Coverage::new(replies, target))
    }
}

pub(super) fn pure(n: usize, i: usize) -> Vec<u64> {
    let mut w = vec![0; n];
    w[i] = 1;
    w
}

pub(super) struct Completion {
    pub target: Score,
    pub weights: Vec<u64>,
    pub coverage: Coverage,
}

impl Completion {
    pub fn consider(&mut self, view: &View, weights: &[u64]) -> Result<()> {
        let coverage = view.coverage(weights, self.target)?;
        if coverage.rank() < self.coverage.rank() {
            self.weights = weights.to_vec();
            self.coverage = coverage;
        }
        Ok(())
    }
}

impl Scheduler {
    // Generate the same bounded proposal from the same lower matrix,
    // regardless of when it was checkpointed. The durable incumbent only
    // competes at the end, so rebuilding cannot extend the search.
    pub(super) fn repair(&self, v: &View, stored: &[u64]) -> Result<Completion> {
        let t = self.target;
        let row = |r: usize| (0..v.cols).map(move |j| v.at(r * v.cols + j).bounds.lower);
        let (seed, mut best) = self
            .order
            .iter()
            .map(|&r| (r, Coverage::new(row(r).collect(), t)))
            .min_by_key(|(_, c)| c.rank())
            .ok_or(Error::Invalid("empty action order"))?;
        let mut weights = pure(v.rows, seed);
        let mut sums: Vec<_> = row(seed).map(|s| u128::from(s.ticks())).collect();
        let mut total = 1u128;
        // Retain the unrounded numerators. A scaled mixture plus one row
        // costs one pass over the replies regardless of support size.
        for _ in 0..v.rows {
            if best.deficit == 0 {
                break;
            }
            let mut next = None;
            let replies = best.replies.clone();
            for &r in &self.order {
                if !row(r).zip(&replies).any(|(g, &p)| p < t && g > p) {
                    continue;
                }
                let gains: Vec<_> = row(r).map(|s| u128::from(s.ticks())).collect();
                for scale in [1u128, 2, 4, 8, 16, 32] {
                    let mass = total * scale + 1;
                    if mass > u128::from(u64::MAX) {
                        break;
                    }
                    let scores = sums
                        .iter()
                        .zip(&gains)
                        .map(|(&sum, &g)| Score::new(((sum * scale + g) / mass) as u64))
                        .collect::<Result<_>>()?;
                    let c = Coverage::new(scores, t);
                    if c.rank() < best.rank() {
                        best = c;
                        next = Some((r, scale, mass));
                        break;
                    }
                }
            }
            let Some((r, scale, mass)) = next else { break };
            total = mass;
            for (sum, gain) in sums.iter_mut().zip(row(r)) {
                *sum = *sum * scale + u128::from(gain.ticks());
            }
            for w in &mut weights {
                *w *= scale as u64;
            }
            weights[r] += 1;
        }
        let mut result = Completion {
            target: t,
            weights,
            coverage: best,
        };
        result.consider(v, stored)?;
        let incumbent = v.coverage(&self.best, t)?;
        if incumbent.rank() <= result.coverage.rank() {
            result.weights.clone_from(&self.best);
            result.coverage = incumbent;
        }
        Ok(result)
    }
}
