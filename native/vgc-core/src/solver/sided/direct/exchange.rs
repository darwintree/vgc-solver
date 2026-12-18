//! Share prices once, in legal action order. The two directional lower
//! matrices L and B define U = 1 - transpose(B). Strategies of L, U and
//! their midpoint can expose different candidates. None of the resulting
//! probabilities, midpoints or upper prices enter a lower proof.
use crate::solver::matrix::{solve_zero_sum_matrix, MatrixScratch};
use std::{
    sync::mpsc::{channel, Receiver, Sender},
    time::Instant,
};

pub(in crate::solver::sided) struct Exchange {
    pub(super) target: Option<std::sync::Arc<super::Target>>,
    send: Sender<Vec<f64>>,
    receive: Receiver<Vec<f64>>,
}

impl Exchange {
    pub(in crate::solver::sided) fn pair(
        target: Option<std::sync::Arc<super::Target>>,
    ) -> [Self; 2] {
        let (tx, rx) = channel();
        let (other, peer) = channel();
        [
            Self {
                target: target.clone(),
                send: tx,
                receive: peer,
            },
            Self {
                target,
                send: other,
                receive: rx,
            },
        ]
    }
    pub(super) fn rank(
        &self,
        scores: Vec<f64>,
        rows: &mut Vec<usize>,
        replies: &mut [usize],
        lp: &mut MatrixScratch,
        deadline: Instant,
    ) -> bool {
        // No rendezvous on send. A deadline, early finish or disconnect
        // leaves all local scores intact and ends this optional refinement.
        if self.send.send(scores.clone()).is_err() {
            return false;
        }
        let Ok(other) = self
            .receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        else {
            return false;
        };
        prioritize(&scores, &other, rows, replies, lp, deadline)
    }
}

fn prioritize(
    low: &[f64],
    other: &[f64],
    rows: &mut Vec<usize>,
    replies: &mut [usize],
    lp: &mut MatrixScratch,
    deadline: Instant,
) -> bool {
    let n = replies.len();
    let k = low.len() / n;
    let mid = low
        .iter()
        .enumerate()
        .map(|(z, &v)| 0.5 * (v + (1. - other[z % n * k + z / n])))
        .collect::<Vec<_>>();
    let mut interest = vec![0.; k];
    let mut risk = vec![0.; n];
    for (m, transpose) in [(low, false), (other, true), (&mid[..], false)] {
        if Instant::now() >= deadline {
            return false;
        }
        let (x, y) = if transpose { (n, k) } else { (k, n) };
        if let Ok(sol) = solve_zero_sum_matrix(m, x, y, lp) {
            let (u, v) = if transpose {
                (sol.p2, sol.p1)
            } else {
                (sol.p1, sol.p2)
            };
            for (p, q) in interest.iter_mut().zip(u) {
                *p += q
            }
            for (p, q) in risk.iter_mut().zip(v) {
                *p += q
            }
        }
    }
    rows.sort_by(|&i, &j| interest[j].total_cmp(&interest[i]));
    rows.retain(|&i| interest[i] > 0.001);
    replies.sort_by(|&i, &j| risk[j].total_cmp(&risk[i]));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_missing_or_late_peer_leaves_the_proof_order_intact() {
        for disconnected in [false, true] {
            let [worker, other] = Exchange::pair(None);
            if disconnected {
                drop(other);
            }
            let mut rows = vec![1, 0];
            let mut replies = vec![0, 1, 2];
            let received = worker.rank(
                vec![0.; 6],
                &mut rows,
                &mut replies,
                &mut MatrixScratch::default(),
                Instant::now(),
            );
            assert!(!received);
            assert_eq!(rows, [1, 0]);
            assert_eq!(replies, [0, 1, 2]);
        }
    }

    #[test]
    fn include_a_challenger_that_only_prices_well_at_the_opposite_endpoint() {
        let mut candidates = vec![0, 1, 2];
        let mut replies = vec![0, 1];
        assert!(prioritize(
            &[0.6, 0.7, 0., 0., 0., 0.],
            &[0.4, 0.1, 1., 0.3, 0.2, 1.],
            &mut candidates,
            &mut replies,
            &mut MatrixScratch::default(),
            Instant::now() + std::time::Duration::from_secs(5),
        ));
        assert!(candidates.contains(&0) && candidates.contains(&1));
        replies.sort_unstable();
        assert_eq!(replies, [0, 1]);
    }
}
