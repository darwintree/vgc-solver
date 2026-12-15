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

impl Scheduler {
    /// Keep the incumbent until another exact all-reply evaluation improves
    /// its rank. Each pass may append a complementary row. There is no
    /// support-size limit. Weighted retries cover asymmetric binding replies.
    pub(super) fn repair(&mut self, v: &View, current: &[u64]) -> Result<Coverage> {
        let t = self.target;
        let mut best = v.coverage(&self.best, t)?;
        let mut winner = self.best.clone();
        let mut try_weights = |weights: Vec<u64>| -> Result<()> {
            let c = v.coverage(&weights, t)?;
            if c.rank() < best.rank() {
                best = c;
                winner = weights;
            }
            Ok(())
        };
        for &r in &self.order {
            try_weights(pure(v.rows, r))?;
        }
        self.best = winner;
        // A positive but deficient column may need more than one share.
        for _ in 0..v.rows {
            if best.deficit == 0 {
                break;
            }
            let mut next = None;
            let current = &self.best;
            let replies = best.replies.clone();
            for &r in &self.order {
                let complements = (0..v.cols)
                    .any(|j| replies[j] < t && v.at(r * v.cols + j).bounds.lower > replies[j]);
                if !complements {
                    continue;
                }
                // Diluting an almost-binding reply by a whole share may
                // undo more progress than the new row contributes. Try
                // smaller changes before abandoning that repair.
                for scale in [1, 2, 4, 8, 16, 32] {
                    if arithmetic::total(current)? * scale as u128 >= u64::MAX as u128 {
                        break;
                    }
                    let mut proposal: Vec<_> = current.iter().map(|w| w * scale).collect();
                    proposal[r] += 1;
                    let c = v.coverage(&proposal, t)?;
                    if c.rank() < best.rank() {
                        best = c;
                        next = Some(proposal);
                        break;
                    }
                }
            }
            let Some(w) = next else { break };
            self.best = w;
        }
        // Compare the stored strategy after sparse repair. Starting from
        // uniform weights can otherwise lock zero-gain rows into every mix.
        let stored = v.coverage(current, t)?;
        if stored.rank() < best.rank() {
            self.best = current.to_vec();
            best = stored;
        }
        Ok(best)
    }
}
