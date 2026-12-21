//! Repair the largest loss from projecting HP after *each* move. First
//! reprice openings with exact damage rolls. Then use the support of the
//! small root LP to request a second turn on the actual incoming HP boxes.
//! The support affects work allocation only. Each new price is independent.
use super::super::{mixture, model::Board};
use super::{parallel, Action, Axes, Env, Stats, ONE};
use crate::solver::matrix::{solve_zero_sum_matrix, MatrixScratch};
use rustc_hash::FxHashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

pub(super) fn guards(b: &Board) -> u8 {
    b.guard
        .iter()
        .enumerate()
        .fold(0, |bits, (i, &s)| bits | (u8::from(s > 0) << i))
}

// Turn evaluation has already separated survivor sets. The selected
// product covers the entire box, even for nonmonotone point payoffs.
pub(super) fn floor(ax: &Axes, board: Board, layer: &[u32]) -> u32 {
    let key = usize::from(guards(&board)) + 2;
    let h = std::array::from_fn(|i| ax.cover(i, board.hp[i]));
    layer[ax.key(h) * 16 + key]
}

pub(super) fn weighted(score: u32, p: f64) -> f64 {
    if score == 0 {
        0.
    } else {
        (p * (f64::from(score) / f64::from(ONE))).next_down()
    }
}

pub(super) fn pair(side: usize, row: Action, col: Action) -> [Action; 2] {
    if side == 0 {
        [row, col]
    } else {
        [col, row]
    }
}

#[derive(Default)]
pub(super) struct Worker {
    lp: MatrixScratch,
    cells: Vec<f64>,
    prices: Vec<(usize, f64)>,
    children: Vec<(Board, u32)>,
    transitions: usize,
    solves: usize,
}

// Keep a child's guard history until the next decision. The reply set
// may grant extra PP but must include every available command.
impl Worker {
    fn solve(&mut self, e: &Env, b: Board, after: &[u32], end: Instant) -> Option<u32> {
        let m = b.mask() as usize;
        let prior = guards(&b);
        let cols = &e.g.reduced[m][1 - e.side];
        self.cells.clear();
        for &row in &e.rows[m] {
            if !e.allowed(row, prior, 1) {
                continue;
            }
            if Instant::now() >= end {
                return None;
            }
            for &col in cols {
                let value =
                    e.g.evaluate(e.side, b, 1, pair(e.side, row, col), 1, |y, p| {
                        weighted(floor(&e.ax, y, after), p)
                    });
                self.cells.push(value);
            }
            self.transitions += cols.len();
        }
        if self.cells.is_empty() {
            return Some(0);
        }
        self.solves += 1;
        let value = mixture::safe(&self.cells, cols.len(), &mut self.lp);
        Some((value * f64::from(ONE)) as u32)
    }
}

// Enumerate exact rolls at the root. At a later large matrix, start with
// a complete grouped proof, then revisit the current support rows and
// columns with exact rolls. Exact enumeration can cost the rest of a
// batch for a single worker. Share even a single board across the pool.
// If interrupted, unvisited cells contribute zero for this proposal.
pub(super) fn opening_prices(
    e: &Env,
    b: Board,
    ply: usize,
    after: &[u32],
    workers: &mut [Worker],
    end: Instant,
) -> Vec<f64> {
    let m = b.mask() as usize;
    let prior = guards(&b);
    let rows = e.rows[m]
        .iter()
        .copied()
        .filter(|&r| e.allowed(r, prior, ply))
        .collect::<Vec<_>>();
    let cols = &e.g.reduced[m][1 - e.side];
    let mut result = vec![0.; rows.len() * cols.len()];
    let n = cols.len();
    let mut done = vec![false; result.len()];
    let mut work: Vec<usize> = (0..result.len()).collect();
    let mut detailed = ply == 0 || rows.len() < 3 || cols.len() < 16;
    let mut lp = MatrixScratch::default();
    while !work.is_empty() && Instant::now() < end {
        let index = AtomicUsize::new(0);
        parallel(workers, |_, w| {
            while Instant::now() < end {
                let p = index.fetch_add(1, Ordering::Relaxed);
                let Some(&k) = work.get(p) else {
                    break;
                };
                let action = pair(e.side, rows[k / n], cols[k % n]);
                let price =
                    e.g.evaluate(e.side, b, ply, action, u16::from(!detailed), |x, p| {
                        weighted(floor(&e.ax, x, after), p)
                    });
                w.transitions += 1;
                w.prices.push((k, price));
            }
        });
        for w in workers.iter_mut() {
            for (k, v) in w.prices.drain(..) {
                result[k] = f64::max(result[k], v);
                done[k] = detailed;
            }
        }
        if ply == 0 || done.iter().all(|&x| x) || Instant::now() >= end {
            break;
        }
        // Every entry already has a price for the complete response set.
        // The LP only schedules which entries get finer rolls. Close the
        // support cross again if either support changes. Even on timeout
        // the caller still verifies its strategy against the whole matrix.
        let Ok(sol) = solve_zero_sum_matrix(&result, rows.len(), n, &mut lp) else {
            break;
        };
        workers[0].solves += 1;
        work.clear();
        for (i, &x) in sol.p1.iter().enumerate() {
            for (j, &y) in sol.p2.iter().enumerate() {
                let k = i * n + j;
                if !done[k] && (x > 0. || y > 0.) {
                    work.push(k);
                }
            }
        }
        detailed = true;
    }
    result
}

pub(super) fn refine(
    e: &Env,
    rows: &[usize],
    scores: &mut [Vec<f64>],
    after_one: &[u32],
    after_two: &[u32],
    stats: &mut Stats,
    end: Instant,
) {
    let side = e.side;
    let g = e.g;
    let cols = g.legal[1 - side].len();
    let commands = |k: usize| {
        pair(
            side,
            g.legal[side][rows[k / cols]],
            g.legal[1 - side][k % cols],
        )
    };
    let mut workers: Vec<_> = (0..=stats.direct_pool).map(|_| Worker::default()).collect();
    let index = AtomicUsize::new(0);
    let first = opening_prices(e, g.root, 0, after_one, &mut workers, end);
    debug_assert_eq!(first.len(), rows.len() * cols);
    for (x, v) in scores.iter_mut().flatten().zip(first) {
        *x = x.max(v);
    }

    let mut tested = vec![false; rows.len() * cols];
    let mut lp = MatrixScratch::default();
    let mut cache = FxHashMap::default();
    for _ in 0..3 {
        if Instant::now() >= end {
            break;
        }
        let Ok(sol) = solve_zero_sum_matrix(&scores.concat(), rows.len(), cols, &mut lp) else {
            break;
        };
        stats.solves += 1;
        let mut tasks = vec![];
        for (i, &x) in sol.p1.iter().enumerate() {
            for (j, &y) in sol.p2.iter().enumerate() {
                let k = i * cols + j;
                if x * y > 1e-8 && !tested[k] {
                    tasks.push(k);
                    tested[k] = true;
                }
            }
        }
        if tasks.is_empty() {
            break;
        }
        // Visits may overlap when some rolls have ambiguous survival.
        // Use their masses only for ordering. Replay the whole turn, with
        // its original minima, to obtain the certified score below.
        let mut requests = FxHashMap::default();
        for &k in &tasks {
            g.evaluate(side, g.root, 0, commands(k), 1, |b, p| {
                if !cache.contains_key(&b) {
                    *requests.entry(b).or_insert(0.) += p;
                }
                p
            });
            stats.transitions += 1;
        }
        let mut requests: Vec<_> = requests.into_iter().collect();
        requests.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
        // High-mass point successors (for instance simultaneous blocks)
        // can afford exact rolls one turn further. Even an interrupted
        // repricing retains the grid guarantee and the grouped replay.
        for &(b, mass) in &requests {
            if mass < 0.4 || Instant::now() >= end {
                break;
            }
            if b.hp.iter().any(|v| v.lo != v.hi) {
                continue;
            }
            let m = b.mask() as usize;
            let prices = opening_prices(e, b, 1, after_two, &mut workers, end);
            if !prices.is_empty() {
                let v = mixture::safe(&prices, g.reduced[m][1 - side].len(), &mut lp);
                cache.insert(
                    b,
                    floor(&e.ax, b, after_one).max((v * f64::from(ONE)) as u32),
                );
                stats.solves += 1;
            }
        }
        index.store(0, Ordering::Relaxed);
        parallel(&mut workers, |_, w| {
            while Instant::now() < end {
                let k = index.fetch_add(1, Ordering::Relaxed);
                let Some(&(b, _)) = requests.get(k) else {
                    break;
                };
                let old = floor(&e.ax, b, after_one);
                let v = if old == ONE {
                    old
                } else {
                    let Some(new) = w.solve(e, b, after_two, end) else {
                        break;
                    };
                    old.max(new)
                };
                w.children.push((b, v));
            }
        });
        for w in &mut workers {
            for (b, v) in w.children.drain(..) {
                let item = cache.entry(b).or_insert(0);
                *item = (*item).max(v);
            }
        }
        for k in tasks {
            let v = g.evaluate(side, g.root, 0, commands(k), 1, |b, p| {
                weighted(
                    cache
                        .get(&b)
                        .copied()
                        .unwrap_or_else(|| floor(&e.ax, b, after_one)),
                    p,
                )
            });
            let price = &mut scores[k / cols][k % cols];
            *price = price.max(v);
            stats.transitions += 1;
        }
    }
    stats.projections += cache.len();
    for w in workers {
        stats.solves += w.solves;
        stats.transitions += w.transitions;
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{box_minima, model, tape};
    use super::*;
    use crate::solver::sided::direct::model::Band;

    #[test]
    fn cover_includes_an_interior_minimum_and_a_prior_streak() {
        // Leave room for several hits in this projection-only test.
        let mut g = model();
        for profile in &mut g.damage {
            profile.normal = [20; 16];
            profile.crit = [30; 16];
        }
        let e = Env::new(&g, 0, 6, 1, false).unwrap();
        let mut layer = tape(&e, 7);
        for ix in 0..e.ax.size {
            layer[16 * ix + 2 + 6] = ONE;
        }
        let mut b = g.root;
        b.guard = [0, 3, 2, 0];
        let mut h = e.ax.decode(e.ax.size - 1);
        for i in 0..4 {
            if h[i] < 3 {
                continue;
            }
            let mut payoffs = layer.clone();
            for n in 1..e.ax.spans[i].len() {
                h[i] = n as u8;
                payoffs[e.ax.key(h) * 16 + 2 + 6] = if n == 2 { 1234 } else { ONE };
            }
            b.hp[i] = Band {
                lo: 1,
                hi: g.root.hp[i].hi,
            };
            let boxes = box_minima(&e, &payoffs);
            assert_eq!(floor(&e.ax, b, &boxes), 1234);
            b.hp[i] = if i / 2 == e.side {
                g.root.hp[i]
            } else {
                Band::point(1)
            };
            assert_eq!(floor(&e.ax, b, &boxes), ONE);
            b.hp[i] = g.root.hp[i];
        }
    }
}
