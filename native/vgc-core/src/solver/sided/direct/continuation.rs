//! Column generation at a continuation. Prices can include guesses until
//! the associated support is backed up. Only the complete matrix of actual
//! lower bounds (zeros included) goes to the final security check.
use super::{
    mixture::{safe, suggest},
    model::*,
    Solver, MIN_GAIN, MIN_MASS,
};

#[derive(Clone, Copy, Default)]
struct Cell {
    bound: f64,
    estimate: f64,
    stage: u8,
}
// No certified score is stored under this approximate key. At a deeper
// node, keep a previous mixture and one additional candidate if the
// previous policy proved a positive score. Every reply remains available.
pub(super) struct Hint {
    support: Vec<(usize, f64)>,
    replies: Vec<usize>,
    positive: bool,
}

impl Hint {
    pub(super) fn reorder(&self, rows: &mut Vec<usize>, cols: &mut [usize], narrow: bool) {
        fn promote(actions: &mut [usize], pos: usize, id: usize) -> bool {
            let Some(i) = actions.iter().position(|&x| x == id) else {
                return false;
            };
            actions[pos..=i].rotate_right(1);
            true
        }
        for (i, &j) in self.replies.iter().enumerate() {
            promote(cols, i, j);
        }
        let mut count = 0;
        for &(id, _) in &self.support {
            count += usize::from(promote(rows, count, id));
        }
        if narrow && self.positive {
            rows.truncate(count + 1);
        }
    }
}
impl Solver<'_> {
    #[inline]
    fn preview(&mut self, b: Board, ply: usize, r: f64) -> (f64, f64) {
        if ply >= self.depth || self.ended {
            return (0., 0.);
        }
        let mask = b.mask() as usize;
        let count = mask.count_ones();
        if count == 2 {
            let v = self.value(b, ply, r);
            return (v, v);
        }
        let g = self.g;
        let mut old = 0.;
        if let Some(&(v, r0)) = self.memo.get(&(b, ply)) {
            old = v;
            if v > 0.995 || self.reusable(r0, r) {
                return (v, v);
            }
        }
        if count == 3 {
            let duo = mask & (3 << 2 * self.side) == 3 << 2 * self.side;
            let v = self.finish_score(b, ply, if duo { self.side } else { self.side ^ 1 });
            if duo {
                let low = v.max(old).max(self.race.score(b, ply));
                if ply >= self.reduced_limit || r < MIN_MASS || v >= 0.95 || ply + 1 == self.depth {
                    return (low, low);
                }
                return (low, low + (1. - low) * 0.75);
            } else {
                if ply >= self.reduced_limit || r < MIN_MASS || v >= 0.99 || ply + 1 == self.depth {
                    return (old, old);
                }
                return (old, (1. - v) * (1. - 0.75));
            }
        }
        if ply >= self.full_limit || r < MIN_MASS {
            return (old, old);
        }
        if !self.hints {
            return (old, old);
        }
        let mut val = 0.;
        for (i, h) in b.hp.iter().enumerate() {
            let hp = (f64::from(h.lo) + f64::from(h.hi)) / (2. * f64::from(g.max[i]));
            let t =
                0.22 * hp + 0.04 * b.attack[i] as f64 - 0.045 * usize::from(b.guard[i] != 0) as f64;
            val += if self.side == i / 2 { t } else { -t };
        }
        (old, (0.5 + val).clamp(0.11, 0.89))
    }
    fn price(
        &mut self,
        x: &mut Cell,
        b: Board,
        ply: usize,
        mut acts: [Action; 2],
        reach: f64,
        step: u8,
    ) {
        if self.ended || x.stage >= step {
            return;
        }
        if self.side == 1 {
            acts.swap(0, 1)
        }
        let g = self.g;
        self.stats.transitions += 1;
        if self.stats.transitions % 256 == 0 && self.stopped() {
            return;
        }
        let mut guess = 0.;

        let factor = if step == 2 { 0.125 } else { 1. };
        let v = g.evaluate(
            self.side,
            b,
            ply,
            acts,
            if ply == 1 { self.reply_group } else { u16::MAX },
            |n, p| {
                if ply + 1 >= self.depth {
                    return 0.;
                }
                let r = reach * p;
                if step == 1 && self.hints {
                    let (floor, estimate) = self.preview(n, ply + 1, r);
                    guess += p * (estimate - floor).max(0.);
                    return (p * floor).next_down().max(0.);
                }
                let score = self.value(n, ply + 1, r * factor);
                (p * score).next_down().max(0.)
            },
        );
        x.bound = x.bound.max(v);
        x.estimate = if step == 3 {
            x.bound
        } else if step == 1 {
            (x.bound + guess * 0.875).min(1.)
        } else {
            x.bound.max(x.estimate)
        };
        x.stage = if x.bound > 0.99999 || (step == 1 && guess == 0.) {
            3
        } else {
            step
        };
    }
    pub(super) fn certify_node(
        &mut self,
        b: Board,
        ply: usize,
        reach: f64,
        rows: &[usize],
        cols: &[usize],
        key: u64,
    ) -> f64 {
        let s = self.side;
        let mask = b.mask() as usize;
        let own = &self.g.reduced[mask][s];
        let replies = &self.g.reduced[mask][s ^ 1];
        let k = rows.len();
        let n = replies.len();
        // Equivalent columns can differ between rows. Always reconstruct
        // the entire reply matrix before repricing any mixture.
        let group = if ply == 1 { self.reply_group } else { u16::MAX };
        let rep = self.replies.get(self.g, b, ply, s, group);
        let index = |i: usize, j: usize| i * n + usize::from(rep[rows[i] * n + j]);
        let mut prices = vec![Cell::default(); k * n];
        let mut mix = vec![0.; k];
        mix[0] = 1.;
        let mut order = (0..k).collect::<Vec<_>>();
        let mut in_set = vec![false; n];
        let mut block = vec![];
        let mut target = 0.99_f64;
        let delta = if ply == 1 { MIN_GAIN } else { MIN_GAIN * 2. };
        let mut sub = Vec::<f64>::new();

        if self.hints && !self.broad && ply >= self.full_limit {
            if let Some(h) = self.learned.get(&key) {
                mix.fill(0.);
                for &(id, w) in &h.support {
                    if let Some(i) = rows.iter().position(|&x| x == id) {
                        mix[i] = w;
                    }
                }
                if mix.iter().sum::<f64>() < 0.999999 {
                    mix.fill(0.);
                    mix[0] = 1.;
                }
                order.sort_unstable_by(|&a, &b| mix[b].total_cmp(&mix[a]));
            }
        }
        let mut passes = 0;
        loop {
            let mut bad = None;
            let mut refresh = false;
            'col: for &j in cols {
                let mut done = 0.;
                let mut approx = 0.;
                for &i in &order {
                    let w = mix[i];
                    if w < 1e-8 {
                        break;
                    }
                    let e = &mut prices[index(i, j)];
                    if e.stage == 0 {
                        self.price(
                            e,
                            b,
                            ply,
                            [own[rows[i]], replies[j]],
                            reach,
                            if self.hints { 1 } else { 3 },
                        );
                    }
                    done += w * e.bound;
                    if done >= target - 1e-8 {
                        continue 'col;
                    }
                    approx += w * e.estimate;
                }
                if self.ended {
                    break;
                }
                if !in_set[j] && approx < target - 0.006 {
                    bad = Some(j);
                    break;
                }
                for stage in 2..=3 {
                    if stage == 2 && (in_set[j] || reach * 0.125 < MIN_MASS) {
                        continue;
                    }
                    for &i in &order {
                        let w = mix[i];
                        if w < 1e-8 {
                            break;
                        }
                        let e = &mut prices[index(i, j)];
                        if e.stage >= stage {
                            continue;
                        }
                        let old = e.bound;
                        self.price(e, b, ply, [own[rows[i]], replies[j]], reach, stage);
                        done += w * (e.bound - old);
                        if done >= target - 1e-8 {
                            continue 'col;
                        }
                    }
                }
                if done + 1e-7 < target {
                    if in_set[j] {
                        refresh = true
                    } else {
                        bad = Some(j)
                    }
                    break;
                }
            }
            if self.ended || (bad.is_none() && !refresh) {
                break;
            }
            if let Some(j) = bad {
                in_set[j] = true;
                block.push(j);
                for i in 0..k {
                    let e = &mut prices[index(i, j)];
                    if e.stage == 0 {
                        self.price(
                            e,
                            b,
                            ply,
                            [own[rows[i]], replies[j]],
                            reach,
                            if self.hints { 1 } else { 3 },
                        )
                    }
                }
                if (0..k).all(|i| prices[index(i, j)].estimate < 1e-6) {
                    return 0.;
                }
            }
            // Re-price all proposed support pairs in the active restricted game.
            'market: loop {
                passes += 1;
                if passes > k * (n + 1) + 5 {
                    break 'market;
                }
                sub.clear();
                for i in 0..k {
                    for &j in &block {
                        sub.push(prices[index(i, j)].estimate)
                    }
                }
                self.stats.solves += 1;
                let val = suggest(&sub, block.len(), &mut self.lp, &mut mix);
                if val < 1e-7 {
                    return 0.;
                }
                target = (val - delta.min(val * 0.1)).min(0.99_f64);
                order.sort_unstable_by(|&a, &b| mix[b].total_cmp(&mix[a]));
                let mut changed = false;
                for &j in &block {
                    let mut v = 0.;
                    for &i in &order {
                        v += mix[i] * prices[index(i, j)].bound
                    }
                    if v >= target || self.ended {
                        continue;
                    }
                    for &i in &order {
                        let w = mix[i];
                        if w < 1e-8 {
                            break;
                        }
                        let e = &mut prices[index(i, j)];
                        if e.stage >= 3 {
                            continue;
                        }
                        let old = e.bound;
                        self.price(e, b, ply, [own[rows[i]], replies[j]], reach, 3);
                        v += w * (e.bound - old);
                        changed = true;
                        if v >= target {
                            break;
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
            if passes > k * (n + 1) + 5 {
                break;
            }
        }
        let mut m = Vec::with_capacity(k * n);
        for i in 0..k {
            for j in 0..n {
                m.push(prices[index(i, j)].bound);
            }
        }
        let v = safe(&m, n, &mut self.lp);
        if self.hints
            && !self.ended
            && self.learned.len() < super::max_states()
            && (v > 0.001 || !self.learned.contains_key(&key))
        {
            let support = order
                .into_iter()
                .filter(|&i| mix[i] > 1e-8)
                .map(|i| (rows[i], mix[i]))
                .collect();
            if block.is_empty() {
                block.extend_from_slice(&cols[..cols.len().min(2)]);
            }
            self.learned.insert(
                key,
                Hint {
                    support,
                    replies: block,
                    positive: v > 1e-6,
                },
            );
        }
        v
    }
}
