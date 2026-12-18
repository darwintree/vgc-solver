//! Candidate generation and refinement of the root matrix. Only Cell::low
//! is exported, in full engine reply order. Every other matrix is disposable.
use super::{Exchange, Solver, Stats, MIN_GAIN};
use crate::solver::matrix::{solve_matrix_fast, solve_zero_sum_matrix};
use std::{
    sync::mpsc::{channel, Receiver, Sender},
    time::Instant,
};
const INITIAL_REPLIES: usize = 6;
#[derive(Default, Clone, Copy)]
struct Cell {
    low: f64,
    gain: f64,
    level: usize,
}

impl Cell {
    fn combine(&mut self, job: Self) {
        self.low = self.low.max(job.low);
        if job.level > self.level {
            self.level = job.level;
            self.gain = job.gain;
        }
    }
}

type Job = (usize, Cell);
pub(super) struct Partner {
    tx: Sender<Job>,
    rx: Receiver<Job>,
    pending: Option<usize>,
}
impl Partner {
    pub(super) fn attach<'a, 'env: 'a>(
        scope: &'a std::thread::Scope<'a, 'env>,
        create: impl FnOnce() -> Solver<'env> + Send + 'a,
    ) -> (Self, std::thread::ScopedJoinHandle<'a, Stats>) {
        let (tx, request) = channel::<Job>();
        let (result, rx) = channel::<Job>();
        let handle = scope.spawn(move || {
            let mut worker = create();
            let n = worker.g.legal[worker.side ^ 1].len();
            while let Ok((z, mut e)) = request.recv() {
                worker.improve(&mut e, z / n, z % n);
                if result.send((z, e)).is_err() {
                    break;
                }
            }
            worker.finish_stats()
        });
        (
            Self {
                tx,
                rx,
                pending: None,
            },
            handle,
        )
    }
    fn refresh(&mut self, mat: &mut [Cell], force: bool) -> Option<usize> {
        let z = self.pending?;
        let (idx, e) = if force {
            self.rx.recv().ok()?
        } else {
            self.rx.try_recv().ok()?
        };
        assert_eq!(idx, z);
        mat[z].combine(e);
        self.pending = None;
        Some(z)
    }
    fn send(&mut self, z: usize, e: Cell) {
        assert!(self.pending.is_none());
        self.tx.send((z, e)).unwrap();
        self.pending = Some(z);
    }
}
impl Solver<'_> {
    // Amortize the full legal-order LP over many updates. This interval
    // affects only how promptly we notice a certificate, never its score.
    fn checkpoint(&mut self, mat: &[Cell], force: bool) {
        let Some(target) = &self.target else { return };
        if self.ended || target.reached() || (!force && self.last_check.elapsed().as_millis() < 8) {
            return;
        }
        let n = self.g.legal[self.side ^ 1].len();
        let scores = mat.iter().map(|e| e.low).collect();
        self.stats.solves += 1;
        target.publish(self.side, scores, n, &mut self.lp);
        self.last_check = Instant::now();
    }

    fn improve(&mut self, c: &mut Cell, row: usize, col: usize) {
        if self.stopped() {
            return;
        }
        let s = self.side;
        let g = self.g;
        let mut acts = [g.legal[s][row], g.legal[s ^ 1][col]];
        if s == 1 {
            acts.swap(0, 1)
        }
        let k = c.level;
        // The first proof groups damage into conservative intervals.
        // Refine HP classes and raise effort on increasingly rare branches
        // only if the root still benefits from a better lower guarantee.
        let (group, effort) = if k == 1 {
            (u16::MAX, 1. / 32.)
        } else if self.broad {
            // After widening, spend extra work on additional turns first.
            // Charging the same effort to a finer partition can lose many
            // tiny branches to the mass cutoff.
            self.full_limit = (k + 2).min(6);
            self.reduced_limit = (k + 4).min(8);
            (
                if k < 5 { u16::MAX } else { 4 },
                0.25 * 4_f64.powi(k as i32 - 2),
            )
        } else {
            (if k == 2 { 4 } else { 1 }, 0.5 * 2_f64.powi(k as i32 - 2))
        };
        self.stats.transitions += 1;
        let v = g.evaluate(s, g.root, 0, acts, group, |b, p| {
            let r = if k == 1 {
                p * effort
            } else {
                p.powf(0.7) * effort
            };
            // A point successor carries no HP uncertainty into its
            // responses. Finer reply cuts are most useful on such states.
            let fine = k >= 2 && (!self.broad || (k >= 3 && b.hp.iter().all(|h| h.lo == h.hi)));
            self.reply_group = if fine { 3 } else { u16::MAX };
            (p * self.value(b, 1, r)).next_down().max(0.)
        });
        // An interrupted evaluation can still contribute a lower bound,
        // but it did not finish this refinement level.
        if !self.ended {
            c.gain = (v - c.low).max(0.);
            c.level += 1;
        }
        c.low = c.low.max(v);
    }

    pub(super) fn search(
        &mut self,
        mut helper: Option<Partner>,
        exchange: Option<Exchange>,
    ) -> (Vec<usize>, Vec<Vec<f64>>) {
        let t = Instant::now();

        let g = self.g;
        let s = self.side;
        let [order, mut cols] = self.guide.order(g, g.root, 0, s);
        let n = cols.len();
        let k = order.len();
        let mut prior = self.guide.surface(g, s, self.deadline);
        self.stats.policy_time += t.elapsed();
        self.stats.policy_calls += 1;
        let mut mat = vec![Cell::default(); k * n];
        let mut cap = vec![1.; k * n];

        let foe = s ^ 1;
        'scan: for i in 0..k {
            for j in 0..n {
                if self.stopped() {
                    break 'scan;
                }
                let mut acts = [g.legal[s][i], g.legal[foe][j]];
                if s == 1 {
                    acts.swap(0, 1)
                }
                let z = i * n + j;
                let f = |this: &mut Self, who: usize| {
                    g.evaluate(who, g.root, 0, acts, u16::MAX, |b, p| {
                        if b.mask().count_ones() == 4 {
                            return 0.;
                        }
                        let v = this.finish_score(b, 1, who);
                        (p * v).next_down().max(0.)
                    })
                };
                self.stats.transitions += 2;
                mat[z].low = f(self, s);
                mat[z].level = 1;
                cap[z] = (1. - f(self, foe)).max(mat[z].low);
                prior[z] = prior[z].clamp(mat[z].low, cap[z]);
            }
        }

        let tol = MIN_GAIN;
        let t = Instant::now();
        let mut quality = vec![0f64; k];
        let mut risk = vec![0f64; n];
        if self.hints && !self.stopped() {
            if let Ok(est) = solve_matrix_fast(&prior, k, n, Default::default(), &mut self.lp) {
                quality = est.p1;
                risk = est.p2;
            }
        }
        let rm = self.guide.mass(g, g.root, 0, s);
        let cm = self.guide.mass(g, g.root, 0, s ^ 1);
        for (x, p) in quality.iter_mut().zip(&rm) {
            *x += f64::from(*p)
        }
        for (x, p) in risk.iter_mut().zip(&cm) {
            *x += f64::from(*p)
        }
        let mut rowset = (0..k).collect::<Vec<_>>();
        rowset.sort_by(|&a, &b| quality[b].total_cmp(&quality[a]));
        cols.sort_by(|&a, &b| risk[b].total_cmp(&risk[a]));
        self.stats.policy_time += t.elapsed();
        let mut admitted = vec![false; k];
        let mut live = vec![];
        let mut support = vec![];
        // Build the candidate set using provisional prices. For a row
        // to contribute to the guarantee its cells must later be backed
        // by a proof against each reply. Keep the speculative queue separate
        // throughout discovery so thread timing cannot change these prices.
        let mut fetched = vec![Cell::default(); mat.len()];
        if !self.ended {
            // All legal proposing rows can enter at once. A small
            // restricted game in the LP solver handles large row counts.
            let mut prices = prior.clone();
            let mut active = cols
                .iter()
                .copied()
                .take(INITIAL_REPLIES)
                .collect::<Vec<_>>();
            let mut passes = 0;
            'inner: loop {
                if self.stopped() {
                    break;
                }
                self.checkpoint(&mat, false);
                passes += 1;
                if passes > k * n * 2 {
                    break;
                }
                let mut sub = Vec::with_capacity(rowset.len() * active.len());
                for &i in &rowset {
                    for &j in &active {
                        sub.push(prices[i * n + j]);
                    }
                }
                self.stats.solves += 1;
                let Ok(sol) =
                    solve_matrix_fast(&sub, k, active.len(), Default::default(), &mut self.lp)
                else {
                    break;
                };
                let val = sol.value;
                let target = val - tol.min(0.1 * val);
                support.clear();
                for (&i, &w) in rowset.iter().zip(&sol.p1) {
                    if w >= 1e-7 {
                        support.push((i, w));
                    }
                }
                support.sort_by(|a, b| b.1.total_cmp(&a.1));

                // A proposed policy can be challenged by every pure response,
                // including any not in the active LP. Cheap bounds first.
                let mut blockers = cols
                    .iter()
                    .map(|&j| {
                        (
                            j,
                            support
                                .iter()
                                .map(|&(i, w)| w * prices[i * n + j])
                                .sum::<f64>(),
                        )
                    })
                    .collect::<Vec<_>>();
                blockers.sort_by(|a, b| a.1.total_cmp(&b.1));
                for &(j, c) in &blockers {
                    if c + 1e-8 < target && !active.contains(&j) {
                        active.push(j);
                        continue 'inner;
                    }
                }
                if val <= 0. {
                    break;
                }
                for &(i, _) in &support {
                    if !admitted[i] {
                        admitted[i] = true;
                        live.push(i);
                    }
                }
                for &(j, _) in &blockers {
                    loop {
                        let mut ev = 0.;
                        let mut guess = 0.;
                        let mut choose = None;
                        let mut peak = 0.;
                        for &(i, w) in &support {
                            let z = i * n + j;
                            let e = mat[z];
                            ev += w * e.low;
                            guess += w * prices[z];
                            if e.level >= 2 {
                                continue;
                            }
                            let p = (cap[z] - e.low).max(1e-8) * w * 0.25f64.powi(e.level as i32);
                            if p > peak {
                                choose = Some((i, z));
                                peak = p;
                            }
                        }
                        if ev + 1e-8 >= target {
                            break;
                        }
                        if guess + 1e-8 < target || choose.is_none() {
                            if !active.contains(&j) {
                                active.push(j);
                            }

                            continue 'inner;
                        }
                        if self.stopped() {
                            break 'inner;
                        }
                        let (i, z) = choose.unwrap();
                        if let Some(h) = helper.as_mut() {
                            h.refresh(&mut fetched, false);
                            if h.pending.is_none() {
                                let mut peak = 0.;
                                let mut alt = None;
                                for &(r, p) in &support {
                                    if p <= 1e-3 {
                                        continue;
                                    }
                                    for (&c, &q) in active.iter().zip(&sol.p2) {
                                        let w = r * n + c;
                                        let cell = mat[w];
                                        if w == z
                                            || cell.level != 2
                                            || cell.low + 1e-8 >= cap[w]
                                            || fetched[w].level > cell.level
                                        {
                                            continue;
                                        }
                                        let d = p * q * (cap[w] - cell.low);
                                        if d > peak {
                                            peak = d;
                                            alt = Some(w);
                                        }
                                    }
                                }
                                if let Some(w) = alt {
                                    h.send(w, mat[w]);
                                }
                            }
                        }
                        let e = &mut mat[z];
                        self.improve(e, i, j);

                        prices[z] = e.low;
                        if self.ended {
                            break 'inner;
                        }
                    }
                }
                break;
            }
            if !self.ended {
                self.stats.refinements = 1;
            }
        }
        for (e, job) in mat.iter_mut().zip(&fetched) {
            e.combine(*job);
        }

        self.refine(&mut mat, &cap, &prior, &live, helper);
        self.checkpoint(&mat, true);
        if let Some(exchange) = exchange.filter(|_| !self.stopped()) {
            let current = mat.iter().map(|e| e.low).collect::<Vec<_>>();
            if super::safe(&current, n, &mut self.lp) <= 0.90 {
                self.widen(&mut mat, &cap, &prior, &mut admitted, exchange);
                self.checkpoint(&mat, true);
            }
        }
        // Include even promising rows which never reached a restricted-game
        // optimum. The cheap certificates cost no additional tree search.
        let rows = (0..k)
            .filter(|&i| admitted[i] || mat[i * n..(i + 1) * n].iter().any(|e| e.low > 0.))
            .collect::<Vec<_>>();
        let scores = rows
            .iter()
            .map(|&i| mat[i * n..(i + 1) * n].iter().map(|e| e.low).collect())
            .collect();
        (rows, scores)
    }
    fn widen(
        &mut self,
        mat: &mut [Cell],
        cap: &[f64],
        prior: &[f64],
        admitted: &mut [bool],
        exchange: Exchange,
    ) {
        let s = self.side;
        let n = self.g.legal[s ^ 1].len();
        let mut replies = (0..n).collect::<Vec<_>>();
        self.broad = true;
        self.full_limit = 6;
        self.reduced_limit = 8;
        // Reprice every non-friendly attacking row at the cheapest level.
        // A move targeting the ally remains a legal reply throughout.
        let live = self.g.legal[s]
            .iter()
            .enumerate()
            .filter_map(|(i, pair)| {
                pair.iter()
                    .all(|a| !self.g.moves[a.index()].attack() || a.target() / 2 != s)
                    .then_some(i)
            })
            .collect::<Vec<_>>();
        for e in mat.iter_mut() {
            e.level = e.level.min(2);
            e.gain = 0.;
        }
        let mut rows = live.clone();
        for level in 1..=2 {
            for &i in &rows {
                self.checkpoint(mat, false);
                admitted[i] = true;
                for &j in &replies {
                    if self.stopped() {
                        return;
                    }
                    let z = i * n + j;
                    if mat[z].level == level && mat[z].low + 1e-6 < cap[z] {
                        self.improve(&mut mat[z], i, j);
                    }
                }
            }
            if level == 1 && !self.stopped() {
                let low = mat.iter().map(|e| e.low).collect();
                self.stats.shared_prices =
                    exchange.rank(low, &mut rows, &mut replies, &mut self.lp, self.deadline);
                if !self.stats.shared_prices {
                    return;
                }
                self.stats.solves += 3;
            }
        }
        self.refine(mat, cap, prior, &live, None);
    }
    fn refine(
        &mut self,
        mat: &mut [Cell],
        cap: &[f64],
        prior: &[f64],
        live: &[usize],
        mut helper: Option<Partner>,
    ) {
        let n = self.g.legal[self.side ^ 1].len();
        let k = mat.len() / n;
        // For a lower matrix the product of the primal and dual
        // probabilities measures local sensitivity. It selects the next
        // job only. Save all rows with proof mass for the final repricing.
        let mut ls = vec![];
        for _ in 0..k * n {
            if self.stopped() || live.is_empty() {
                break;
            }
            if let Some(h) = helper.as_mut() {
                h.refresh(mat, false);
            }
            self.checkpoint(mat, false);
            ls.clear();
            for &i in live {
                ls.extend(mat[i * n..i * n + n].iter().map(|e| e.low));
            }
            self.stats.solves += 1;
            let Ok(sol) = solve_zero_sum_matrix(&ls, live.len(), n, &mut self.lp) else {
                break;
            };
            if sol.value > 0.90 {
                break;
            }
            let pending = helper.as_ref().and_then(|h| h.pending);
            let mut best = 0.;
            let mut second = 0.;
            let mut pair = None;
            let mut next = None;
            for (&i, &p) in live.iter().zip(&sol.p1) {
                if p < 1e-6 {
                    continue;
                }
                for (j, &q) in sol.p2.iter().enumerate() {
                    let z = i * n + j;
                    let e = mat[z];
                    if pending == Some(z) || q < 1e-6 || e.level >= 6 || e.low + 1e-9 >= cap[z] {
                        continue;
                    }
                    let gap = (prior[z] - e.low).max(0.) + 0.25 * (cap[z] - e.low);
                    let potential = if e.level < 3 {
                        gap
                    } else {
                        gap.min(e.gain + MIN_GAIN)
                    };
                    let score = potential * p * q * 0.4f64.powi(e.level as i32);
                    if score > best {
                        second = best;
                        next = pair;
                        best = score;
                        pair = Some(z);
                    } else if score > second {
                        second = score;
                        next = Some(z);
                    }
                }
            }
            let Some(mut z) = pair else {
                if let Some(h) = helper.as_mut() {
                    if h.refresh(mat, true).is_some() {
                        continue;
                    }
                }
                break;
            };
            if self.stopped() {
                break;
            }
            if let (Some(h), Some(mut alt)) =
                (helper.as_mut().filter(|h| h.pending.is_none()), next)
            {
                if mat[alt].level <= mat[z].level {
                    std::mem::swap(&mut z, &mut alt);
                }
                h.send(alt, mat[alt]);
            }
            self.improve(&mut mat[z], z / n, z % n);
            self.stats.refinements += 1;
        }
        if let Some(h) = helper.as_mut() {
            h.refresh(mat, true);
        }
    }
}
