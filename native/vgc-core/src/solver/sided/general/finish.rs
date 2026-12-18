//! Verify a short conversion after a knockout. A row gets credit only if it
//! survived every reply. The only nonterminal replies pursued here are those
//! where the last opponent has just protected.
use super::*;

const MAX_FINISHES: usize = 12_000;
impl Proof<'_> {
    pub(super) fn finish(&mut self, s: State, mut pass: Stage) -> f64 {
        self.stats.finishing_calls += 1;
        let key = (s, pass.horizon);
        if let Some(&v) = self.finishes.get(&key) {
            self.stats.hits += 1;
            return v;
        }
        if self.stopped() || self.finishes.len() >= MAX_FINISHES {
            return 0.;
        }
        pass.mode = Mode::Finish;
        pass.cutoff = 0.;
        let a = self.plan(&key.0, false);
        let mut best = 0f64;
        // One refutation can retire a pure strategy. Its partial minimum
        // must never become the certified score of an unfinished row.
        'rows: for &r in &a.rows {
            let mut worst = 1f64;
            if a.order.is_empty() {
                break;
            }
            let mut covered = vec![false; a.order.len()];
            for &j in &a.order {
                if covered[j] {
                    continue;
                }
                if self.stopped() {
                    return best;
                }
                let (v, equivalent) = self.transition(&key.0, &a.own[r], &a, j, pass);
                if v <= best {
                    continue 'rows;
                }
                for q in equivalent {
                    covered[q] = true
                }
                worst = worst.min(v);
            }
            best = worst;
            if best >= 0.99999 {
                break;
            }
        }
        if self.finishes.len() < MAX_FINISHES {
            self.finishes.insert(key, best);
            self.stats.values += 1;
        }
        best
    }

    pub(super) fn probe(&mut self, a: &Plan, s: &State, scores: &mut [f64], depth: u8) {
        let started = Instant::now();
        let budget = self.budget;
        let slice = (budget / 6).min(Duration::from_millis(900));
        self.budget = budget.min(self.started.elapsed() + slice);
        let pairs = a.probe_order(self.ctx, s, self.side);
        let mut matrix = Matrix {
            plan: a,
            scores,
            visited: vec![false; a.rows.len() * a.order.len()],
        };
        let stage = Stage {
            horizon: depth,
            cutoff: 0.,
            root_rows: 0,
            child_rows: 0,
            first: false,
            mode: Mode::Capture,
        };
        for (_, i, j) in pairs {
            if self.stopped() || self.finishes.len() >= MAX_FINISHES {
                break;
            }
            if matrix.scores[i * a.order.len() + j] < 0.99999 {
                self.fill(s, stage, &mut matrix, i, j)
            }
        }
        self.stats.states = self.memo.len() + self.finishes.len();
        self.finishes = Default::default();
        self.budget = budget;
        if self.stats.stop == Some("time") && self.started.elapsed() < budget {
            self.stats.stop = None
        }
        self.stats.finishing_time += started.elapsed();
    }
}
