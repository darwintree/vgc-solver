//! Stop a paired proof only on two *certified* floors. Keep the matrices
//! that actually crossed the threshold, so late work and different LP
//! tie breaks cannot invalidate the early-stop decision.
use super::super::{guarantee, upper_and_width, Certificate, MatrixScratch};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

struct Snapshot {
    score: f64,
    replies: usize,
    matrix: Vec<f64>,
}

pub(in crate::solver::sided) struct Target {
    width: f64,
    reached: AtomicBool,
    best: Mutex<[Option<Snapshot>; 2]>,
}

impl Target {
    pub(in crate::solver::sided) fn new(pp: u8) -> Self {
        Self {
            width: f64::from(pp) / 100.,
            reached: AtomicBool::new(false),
            best: Mutex::new([None, None]),
        }
    }

    pub(super) fn reached(&self) -> bool {
        self.reached.load(Ordering::Relaxed)
    }

    pub(super) fn publish(
        &self,
        side: usize,
        matrix: Vec<f64>,
        replies: usize,
        lp: &mut MatrixScratch,
    ) {
        // No LP work under the lock. The other side can finish or be
        // interrupted independently. A missing proof has score zero.
        let score = guarantee(&matrix, replies, lp);
        let mut best = self.best.lock().unwrap();
        if self.reached() || score <= best[side].as_ref().map_or(0., |s| s.score) {
            return;
        }
        best[side] = Some(Snapshot {
            score,
            replies,
            matrix,
        });
        let [ours, theirs] = best.each_ref().map(|s| s.as_ref().map_or(0., |x| x.score));
        if upper_and_width(ours, theirs).is_ok_and(|(_, gap)| gap < self.width) {
            self.reached.store(true, Ordering::Relaxed);
        }
    }

    pub(in crate::solver::sided) fn finish(&self, certs: &mut [Certificate; 2]) {
        if !self.reached() {
            return;
        }
        let mut best = self.best.lock().unwrap();
        for (c, snapshot) in certs.iter_mut().zip(best.iter_mut()) {
            if let Some(s) = snapshot.take() {
                c.rows = (0..s.matrix.len() / s.replies).collect();
                c.scores = s
                    .matrix
                    .chunks_exact(s.replies)
                    .map(<[f64]>::to_vec)
                    .collect();
            }
            c.stats.stop = Some("target");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_orientations_compare_the_exported_width_at_a_rounding_boundary() {
        let tiny = 7. * f64::EPSILON / 16.;
        let lower = (1. - 0.9) + tiny;
        assert_eq!(upper_and_width(lower, tiny), Ok((1., 0.9)));
        for first in [0, 1] {
            let target = Target::new(90);
            let mut lp = MatrixScratch::default();
            for side in [first, first ^ 1] {
                target.publish(side, vec![[lower, tiny][side]], 1, &mut lp);
            }
            assert!(!target.reached());
            target.publish(0, vec![lower + f64::EPSILON], 1, &mut lp);
            assert!(target.reached());
        }
    }

    #[test]
    fn two_certified_floors_must_strictly_cross_the_threshold() {
        let target = Target::new(25);
        let mut lp = MatrixScratch::default();
        target.publish(0, vec![0.625, 0.375, 0.375, 0.625], 2, &mut lp);
        target.publish(1, vec![0.25, 0.25], 2, &mut lp);
        assert!(!target.reached());
        target.publish(1, vec![0.375, 0.375], 2, &mut lp);
        assert!(target.reached());
        let mut pair = std::array::from_fn(|_| Certificate {
            rows: vec![],
            scores: vec![],
            stats: Default::default(),
        });
        target.finish(&mut pair);
        assert_eq!(pair[0].scores, vec![vec![0.625, 0.375], vec![0.375, 0.625]]);
        assert_eq!(pair[1].scores, vec![vec![0.375, 0.375]]);
        let proofs = super::super::super::verify_pair(&mut pair, [2, 2]).unwrap();
        assert_eq!(proofs.map(|w| w.guarantee), [0.5, 0.375]);
    }
}
