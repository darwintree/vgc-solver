//! Keep the incoming HP boxes on high-impact paths instead of rounding to
//! the grid on every turn. The current LP chooses what to open. Only a full
//! replay against the actual replies can raise an entry in its parent.
use super::super::{mixture, model::Board, race::Race};
use super::reprice::{floor, guards, pair, weighted};
use super::{parallel, Action, Env, Stats, ONE};
use crate::solver::matrix::{solve_zero_sum_matrix, MatrixScratch};
use rustc_hash::FxHashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

const MAX_DEPTH: usize = 7;
// Per side. A single wave can fall just beyond either threshold. The
// matrix budget counts just the opened (rather than requested) boards.
const MAX_BOARDS: usize = 1 << 20;
const MAX_CELLS: usize = 1 << 24;

// Visits drive scheduling and change detection only. In particular they
// may overlap and must never be summed to price a cell.
struct Visit {
    index: u32,
    last: u32,
    probability: f64,
}

struct Reply {
    cell: usize,
    visits: Option<Box<[Visit]>>,
}

impl Reply {
    fn changed(&mut self, next: &Level) -> bool {
        let Some(visits) = &mut self.visits else {
            return false;
        };
        let mut dirty = false;
        for visit in visits.iter_mut() {
            let value = next.entries[visit.index as usize].value;
            dirty |= value != visit.last;
            visit.last = value;
        }
        dirty
    }
}

struct Matrix {
    rows: Vec<Action>,
    scores: Vec<f64>,
    // Index into seen, and the scheduling weight for this wave.
    support: Vec<(usize, f64)>,
    // Keep improving a pair even if its latest repricing left the support.
    seen: Vec<Reply>,
}

impl Matrix {
    fn new(e: &Env, b: Board, ply: usize) -> Self {
        let prior = guards(&b);
        let rows = e.rows[b.mask() as usize]
            .iter()
            .copied()
            .filter(|&r| e.allowed(r, prior, ply))
            .collect();
        Self {
            rows,
            scores: vec![],
            support: vec![],
            seen: vec![],
        }
    }

    fn solve(&mut self, lp: &mut MatrixScratch) -> u32 {
        self.support.clear();
        if self.scores.is_empty() {
            return 0;
        }
        let n = self.scores.len() / self.rows.len();
        let v = mixture::safe(&self.scores, n, lp);
        if let Ok(sol) = solve_zero_sum_matrix(&self.scores, self.rows.len(), n, lp) {
            for (i, &x) in sol.p1.iter().enumerate() {
                for (j, &y) in sol.p2.iter().enumerate() {
                    if x * y > 1e-9 {
                        let k = i * n + j;
                        let index =
                            self.seen
                                .iter()
                                .position(|r| r.cell == k)
                                .unwrap_or_else(|| {
                                    self.seen.push(Reply {
                                        cell: k,
                                        visits: None,
                                    });
                                    self.seen.len() - 1
                                });
                        self.support.push((index, x * y));
                    }
                }
            }
        }
        (v * f64::from(ONE)) as u32
    }
}

// A separate map per ply preserves the absolute resource horizon. The
// key includes the actual Protect streaks, even for repeated no-damage turns.
struct Entry {
    b: Board,
    value: u32,
    matrix: Option<Box<Matrix>>,
    mass: f64,
}

#[derive(Default)]
struct Level {
    ids: FxHashMap<Board, usize>,
    entries: Vec<Entry>,
    active: Vec<usize>,
}

impl Level {
    fn intern(&mut self, b: Board, initial: impl FnOnce() -> u32) -> usize {
        *self.ids.entry(b).or_insert_with(|| {
            let i = self.entries.len();
            self.entries.push(Entry {
                b,
                value: initial(),
                matrix: None,
                mass: 0.,
            });
            i
        })
    }

    fn visit(&mut self, i: usize, mass: f64) {
        if mass <= 1e-11 {
            return;
        }
        let entry = &mut self.entries[i];
        if entry.mass == 0. {
            self.active.push(i);
        }
        entry.mass += mass;
    }

    fn clear_visits(&mut self) {
        for i in self.active.drain(..) {
            self.entries[i].mass = 0.;
        }
    }
}

struct Turn<'a> {
    e: &'a Env<'a>,
    ply: usize,
    after: &'a [u32],
    next: &'a Level,
}
impl Turn<'_> {
    fn price(&self, b: Board, row: Action, col: Action) -> f64 {
        let e = self.e;
        e.g.evaluate(
            e.side,
            b,
            self.ply,
            pair(e.side, row, col),
            1,
            |child, p| {
                let v = self.next.ids.get(&child).map_or_else(
                    || floor(&e.ax, child, self.after),
                    |&i| self.next.entries[i].value,
                );
                weighted(v, p)
            },
        )
    }

    fn open(
        &self,
        b: Board,
        lp: &mut MatrixScratch,
        end: Instant,
        stats: &mut Stats,
    ) -> Option<(Box<Matrix>, u32)> {
        let mut m = Box::new(Matrix::new(self.e, b, self.ply));
        let cols = &self.e.g.reduced[b.mask() as usize][self.e.side ^ 1];
        m.scores.reserve_exact(m.rows.len() * cols.len());
        // Start with a certified price against every reply. The widest
        // damage groups still split at KO thresholds and keep the minimum
        // over ambiguous survival patterns. No child lookup is needed here.
        let e = self.e;
        for &row in &m.rows {
            if Instant::now() >= end {
                return None;
            }
            for &col in cols {
                m.scores.push(e.g.evaluate(
                    e.side,
                    b,
                    self.ply,
                    pair(e.side, row, col),
                    u16::MAX,
                    |child, p| weighted(floor(&e.ax, child, self.after), p),
                ));
            }
            stats.transitions += cols.len();
        }
        // The LP only proposes columns for finer grouping. Retain the
        // stronger proof per pair, then certify the mix against all columns.
        // On wide matrices defer fine work to the support replay below.
        let rounds = if m.rows.len() <= 8 { 4 } else { 0 };
        let mut tested = vec![false; cols.len()];
        for _ in 0..rounds {
            if m.scores.is_empty() || Instant::now() >= end {
                break;
            }
            stats.solves += 1;
            let Ok(sol) = solve_zero_sum_matrix(&m.scores, m.rows.len(), cols.len(), lp) else {
                break;
            };
            let mut changed = false;
            for (j, &y) in sol.p2.iter().enumerate() {
                if y <= 1e-9 || tested[j] {
                    continue;
                }
                if Instant::now() >= end {
                    break;
                }
                tested[j] = true;
                for (i, &row) in m.rows.iter().enumerate() {
                    let cell = &mut m.scores[i * cols.len() + j];
                    let v = self.price(b, row, cols[j]);
                    if v > *cell {
                        *cell = v;
                        changed = true;
                    }
                }
                stats.transitions += m.rows.len();
            }
            if !changed {
                break;
            }
        }
        stats.solves += 1;
        let v = m.solve(lp);
        Some((m, v))
    }

    fn update(&self, item: &mut Entry, lp: &mut MatrixScratch, stats: &mut Stats) {
        let Some(m) = &mut item.matrix else { return };
        let cols = &self.e.g.reduced[item.b.mask() as usize][self.e.side ^ 1];
        let mut changed = false;
        for reply in &mut m.seen {
            if !reply.changed(self.next) {
                continue;
            }
            let k = reply.cell;
            stats.transitions += 1;
            let v = self.price(item.b, m.rows[k / cols.len()], cols[k % cols.len()]);
            if v > m.scores[k] {
                m.scores[k] = v;
                changed = true;
            }
        }
        if changed {
            item.value = item.value.max(m.solve(lp));
            stats.solves += 1;
        }
    }
}

struct Task {
    ply: usize,
    index: usize,
    priority: f64,
}

// Request weights can double count ambiguous outcomes. They are only used
// to order refinements, never as probabilities in an expectation.
fn requests(
    e: &Env,
    race: &Race,
    levels: &mut [Level],
    layers: &[Vec<u32>],
    stats: &mut Stats,
    end: Instant,
    visits_left: &mut usize,
) -> Vec<Task> {
    let mut tasks = vec![];
    for l in levels.iter_mut().skip(1) {
        l.clear_visits();
    }
    let mut total = 0;
    for ply in 0..levels.len() - 2 {
        let (left, right) = levels.split_at_mut(ply + 1);
        let curr = &mut left[ply];
        let next = &mut right[0];
        let after = &layers[layers.len() - ply - 1];
        for &i in &curr.active {
            let item = &mut curr.entries[i];
            let Some(m) = &mut item.matrix else { continue };
            if total + next.entries.len() >= MAX_BOARDS {
                stats.stop = Some("capacity");
                return vec![];
            }
            if Instant::now() >= end {
                return vec![];
            }
            let cols = &e.g.reduced[item.b.mask() as usize][e.side ^ 1];
            for &(index, w) in &m.support {
                let reply = &mut m.seen[index];
                let k = reply.cell;
                if m.scores[k] >= 1. {
                    continue;
                }
                if reply.visits.is_none() {
                    let ab = pair(e.side, m.rows[k / cols.len()], cols[k % cols.len()]);
                    let mut visits = vec![];
                    e.g.evaluate(e.side, item.b, ply, ab, 1, |b, p| {
                        // Even a rare event can reach a child opened from
                        // a different parent. Track every dependency, and
                        // apply the threshold only to scheduling below.
                        let id = next.intern(b, || {
                            let repeated = (race.score(b, ply + 1) * f64::from(ONE)) as u32;
                            floor(&e.ax, b, after)
                                .max(repeated)
                                .max(e.pressure.score(b, ply + 1))
                        });
                        visits.push(Visit {
                            index: id as u32,
                            last: u32::MAX,
                            probability: p,
                        });
                        p
                    });
                    stats.transitions += 1;
                    if visits.len() > *visits_left {
                        stats.stop = Some("capacity");
                        return vec![];
                    }
                    *visits_left -= visits.len();
                    reply.visits = Some(visits.into_boxed_slice());
                }
                for v in reply.visits.as_deref().unwrap() {
                    if v.probability >= 1. / 256. {
                        next.visit(v.index as usize, v.probability * item.mass * w);
                    }
                }
            }
        }
        total += next.entries.len();
        for &index in &next.active {
            let x = &next.entries[index];
            if x.matrix.is_none() && x.value < ONE {
                tasks.push(Task {
                    ply: ply + 1,
                    index,
                    // Four survivors lack a repeated-attack guarantee.
                    priority: x.mass
                        * f64::from(ONE - x.value)
                        * if x.b.mask() == 15 { 3. } else { 1. },
                });
            }
        }
    }
    let limit = (48 * (stats.direct_pool + 1)).min(256);
    if tasks.len() > limit {
        tasks.select_nth_unstable_by(limit, |a, b| b.priority.total_cmp(&a.priority));
        tasks.truncate(limit);
    }
    tasks
}

pub(super) fn deepen(
    e: &Env,
    race: &Race,
    scores: &mut [Vec<f64>],
    layers: &[Vec<u32>],
    stats: &mut Stats,
    end: Instant,
) {
    let depth = MAX_DEPTH.min(layers.len() - 1);
    let mut levels: Vec<Level> = (0..=depth + 1).map(|_| Level::default()).collect();
    let mut lp = MatrixScratch::default();
    let mut root = Box::new(Matrix::new(e, e.g.root, 0));
    assert_eq!(root.rows.len(), scores.len());
    root.scores = scores.concat();
    let mut cells = root.scores.len();
    let value = root.solve(&mut lp);
    stats.solves += 1;
    levels[0].entries.push(Entry {
        b: e.g.root,
        value,
        matrix: Some(root),
        mass: 1.,
    });
    levels[0].active.push(0);
    let mut batches: Vec<_> = (0..=stats.direct_pool)
        .map(|_| (MatrixScratch::default(), vec![], Stats::default()))
        .collect();
    // Bound retained scheduling data independently of matrix storage.
    let mut visits_left = 1 << 23;
    'search: while cells < MAX_CELLS && Instant::now() < end {
        let tasks = requests(e, race, &mut levels, layers, stats, end, &mut visits_left);
        if tasks.is_empty() {
            break;
        }
        let index = AtomicUsize::new(0);
        parallel(&mut batches, |_, (lp, batch, local)| {
            while Instant::now() < end {
                let k = index.fetch_add(1, Ordering::Relaxed);
                let Some(t) = tasks.get(k) else { break };
                let b = levels[t.ply].entries[t.index].b;
                let turn = Turn {
                    e,
                    ply: t.ply,
                    after: &layers[layers.len() - t.ply - 1],
                    next: &levels[t.ply + 1],
                };
                if let Some((m, v)) = turn.open(b, lp, end, local) {
                    batch.push((k, m, v));
                }
            }
        });
        for (_, batch, local) in &mut batches {
            stats.transitions += std::mem::take(&mut local.transitions);
            stats.solves += std::mem::take(&mut local.solves);
            for (k, m, v) in batch.drain(..) {
                let t = &tasks[k];
                let item = &mut levels[t.ply].entries[t.index];
                stats.states += 1;
                cells += m.scores.len();
                item.value = item.value.max(v);
                item.matrix = Some(m);
            }
        }
        // Back up only complete action pairs. Each price reads the next
        // layer, so stopping anywhere leaves every published value valid.
        for ply in (0..depth).rev() {
            let (left, right) = levels.split_at_mut(ply + 1);
            let current = &mut left[ply];
            let turn = Turn {
                e,
                ply,
                after: &layers[layers.len() - ply - 1],
                next: &right[0],
            };
            for &i in &current.active {
                if Instant::now() >= end {
                    break 'search;
                }
                turn.update(&mut current.entries[i], &mut lp, stats);
            }
        }
    }
    if cells >= MAX_CELLS {
        stats.stop = Some("capacity");
    }
    stats.projections += levels
        .iter()
        .skip(1)
        .map(|l| l.entries.len())
        .sum::<usize>();
    let matrix = levels[0].entries[0].matrix.take().unwrap();
    for (dst, x) in scores.iter_mut().flatten().zip(matrix.scores) {
        *dst = x;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        tests::{box_minima, model, tape},
        Band,
    };
    use super::*;
    use std::time::Duration;

    #[test]
    fn cached_visits_follow_changed_children_without_pricing_their_mass() {
        let mut g = model();
        // No single hit can end the game on its own.
        for damage in &mut g.damage {
            damage.normal = [28; 16];
            damage.crit = [37; 16];
        }
        let e = Env::new(&g, 0, 6, 1, false).unwrap();
        let after = tape(&e, 9);
        let mut lp = MatrixScratch::default();
        let mut next = Level::default();
        let b = g.root;
        let mut matrix = Box::new(Matrix::new(&e, b, 1));
        let cols = &g.reduced[15][1];
        let row = matrix.rows[0];
        let mut visits = vec![];
        g.evaluate(0, b, 1, pair(0, row, cols[0]), 1, |child, p| {
            let i = next.intern(child, || floor(&e.ax, child, &after));
            // Synthetic duplicate scheduling weights can exceed unit mass.
            for _ in 0..2 {
                visits.push(Visit {
                    index: i as u32,
                    last: u32::MAX,
                    probability: p,
                });
            }
            p
        });
        assert!(!visits.is_empty());
        let turn = Turn {
            e: &e,
            ply: 1,
            after: &after,
            next: &next,
        };
        let expected = turn.price(b, row, cols[0]);
        matrix.scores.resize(matrix.rows.len() * cols.len(), 0.);
        matrix.seen.push(Reply {
            cell: 0,
            visits: Some(visits.into_boxed_slice()),
        });
        let mut item = Entry {
            b,
            value: 0,
            matrix: Some(matrix),
            mass: 1.,
        };
        let mut stats = Stats::default();
        turn.update(&mut item, &mut lp, &mut stats);
        assert_eq!(item.matrix.as_ref().unwrap().scores[0], expected);
        turn.update(&mut item, &mut lp, &mut stats);
        assert_eq!(stats.transitions, 1);
        next.entries[0].value = ONE;
        let turn = Turn {
            e: &e,
            ply: 1,
            after: &after,
            next: &next,
        };
        turn.update(&mut item, &mut lp, &mut stats);
        assert_eq!(stats.transitions, 2);
        assert_eq!(
            item.matrix.as_ref().unwrap().scores[0],
            turn.price(b, row, cols[0])
        );
    }

    #[test]
    fn all_live_sets_keep_each_reply_and_bound_interior_hp() {
        let g = model();
        let end = Instant::now() + Duration::from_secs(20);
        let mut lp = MatrixScratch::default();
        for side in 0..2 {
            let e = Env::new(&g, side, 6, 1, false).unwrap();
            let point_values = tape(&e, 11);
            let after = box_minima(&e, &point_values);
            for mask in [5, 6, 9, 10, 7, 11, 13, 14, 15] {
                let mut b = g.root;
                for i in 0..4 {
                    if mask & (1 << i) == 0 {
                        b.hp[i] = Band::default();
                    } else {
                        b.hp[i].lo = b.hp[i].hi.saturating_sub(9).max(1);
                    }
                }
                let mut history = [0, 1, 3, 6];
                for _ in 0..4 {
                    for i in 0..4 {
                        b.guard[i] = if b.hp[i].hi == 0 { 0 } else { history[i] };
                    }
                    history.rotate_left(1);
                    let mut point = b;
                    for h in &mut point.hp {
                        *h = Band::point((h.lo + h.hi) / 2);
                    }
                    let next = Level::default();
                    let turn = Turn {
                        e: &e,
                        ply: 1,
                        after: &after,
                        next: &next,
                    };
                    let (m, lower) = turn.open(b, &mut lp, end, &mut Stats::default()).unwrap();
                    let replies = &g.reduced[mask][side ^ 1];
                    assert_eq!(m.scores.len(), m.rows.len() * replies.len());
                    let mut prices = vec![];
                    for &r in &m.rows {
                        assert!(e.allowed(r, guards(&b), 1));
                        for &c in replies {
                            let v = g.evaluate(side, point, 1, pair(side, r, c), 0, |child, p| {
                                weighted(floor(&e.ax, child, &point_values), p)
                            });
                            assert!(m.scores[prices.len()] <= v + 1e-10);
                            prices.push(v);
                        }
                    }
                    if prices.is_empty() {
                        assert_eq!(lower, 0);
                    } else {
                        let val =
                            solve_zero_sum_matrix(&prices, m.rows.len(), replies.len(), &mut lp)
                                .unwrap()
                                .value;
                        assert!(f64::from(lower) / f64::from(ONE) <= val + 1e-8);
                    }
                }
            }
        }
    }

    #[test]
    fn paid_paths_obey_the_absolute_horizon_and_preserve_previous_guarantees() {
        let mut g = model();
        for damage in &mut g.damage {
            damage.normal = [28; 16];
            damage.crit = [37; 16];
        }
        let mut certs = [0, 1].map(|side| {
            let e = Env::new(&g, side, 6, 1, false).unwrap();
            let now = Instant::now();
            let end = now + Duration::from_secs(10);
            let mut c = super::super::sweep(&g, side, 2, 1, end, None).unwrap();
            let old = c.scores.clone();
            // Empty tapes charge every unexpanded continuation in full.
            let layers = vec![vec![0; 2 + 16 * e.ax.size]; 6];
            let race = Race::new(&g, side);
            let mut stats = Stats {
                direct_pool: 1,
                ..Default::default()
            };
            deepen(&e, &race, &mut c.scores, &layers, &mut stats, now);
            assert_eq!(c.scores, old);
            deepen(&e, &race, &mut c.scores, &layers, &mut stats, end);
            assert!(stats.states > 0);
            assert!(c
                .scores
                .iter()
                .flatten()
                .zip(old.iter().flatten())
                .all(|(x, y)| x >= y));
            c
        });
        crate::solver::sided::verify_pair(&mut certs, g.legal.each_ref().map(|a| a.len())).unwrap();
    }
    #[test]
    fn two_guard_histories_share_the_capped_successor_on_replay() {
        let g = model();
        let e = Env::new(&g, 0, 6, 1, false).unwrap();
        let race = Race::new(&g, 0);
        let layers = vec![vec![0; 2 + 16 * e.ax.size]; 6];
        let mut levels: Vec<Level> = (0..3).map(|_| Level::default()).collect();
        let mut lp = MatrixScratch::default();
        let mut stats = Stats::default();
        let end = Instant::now() + Duration::from_secs(10);

        // Two local parents at the same decision depth. Slot 0 is faster
        // than 2 and knocks it out unless 2 successfully guards. Streaks
        // 6 and 5 both lead to 6, with probabilities 1/729 and 1/243.
        let mut selected = None;
        for streak in [6, 5] {
            let mut b = g.root;
            b.hp[1] = Band::default();
            b.hp[3] = Band::default();
            b.guard[2] = streak;
            assert_eq!(b.mask(), 5);
            let turn = Turn {
                e: &e,
                ply: 0,
                after: &layers[5],
                next: &levels[1],
            };
            let (m, value) = turn.open(b, &mut lp, end, &mut stats).unwrap();
            let cols = &g.reduced[5][1];
            let i = m.rows.iter().position(|r| r[0].index() == 0).unwrap();
            let j = cols
                .iter()
                .position(|c| g.moves[c[0].index()].guard)
                .unwrap();
            let k = i * cols.len() + j;
            assert!(m.support.iter().any(|&(idx, _)| m.seen[idx].cell == k));
            if streak == 6 {
                assert!((m.scores[k] - 728. / 729.).abs() < 1e-12);
                selected = Some((k, m.rows[i], cols[j]));
            }
            let id = levels[0].intern(b, || value);
            levels[0].entries[id].matrix = Some(m);
            levels[0].visit(id, 0.5);
        }
        let mut budget = 4096;
        let _ = requests(
            &e,
            &race,
            &mut levels,
            &layers,
            &mut stats,
            end,
            &mut budget,
        );
        let (curr, next) = levels.split_at_mut(1);
        let item = &mut curr[0].entries[0];
        let (k, row, col) = selected.unwrap();
        let mut child = item.b;
        child.guard[2] = 6;
        let id = *next[0].ids.get(&child).unwrap();
        // Race can already certify a nonzero price from the other parent.
        // No manually injected score, omitted mass or normalization.
        assert!(next[0].entries[id].value > 0);
        let turn = Turn {
            e: &e,
            ply: 0,
            after: &layers[5],
            next: &next[0],
        };
        let replay = turn.price(item.b, row, col);
        let old = item.matrix.as_ref().unwrap().scores[k];
        assert!(replay > old);
        turn.update(item, &mut lp, &mut stats);
        let new = item.matrix.as_ref().unwrap().scores[k];
        assert_eq!(new, replay);
    }
}
