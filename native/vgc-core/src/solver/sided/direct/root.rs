//! Candidate generation and refinement of the root matrix. Only Cell::low
//! is exported, in full engine reply order. Every other matrix is disposable.
use super::{
    model::{Action, Board, Game},
    Exchange, RootKey, RootTransition, Solver, Stats,
};
use crate::solver::matrix::{solve_matrix_fast, solve_zero_sum_matrix};
use rustc_hash::FxHashMap;
use std::{
    sync::{
        mpsc::{channel, Receiver, Sender},
        Arc, Mutex,
    },
    time::Instant,
};
const INITIAL_LIVE_ROWS: usize = 4;
const ROOT_PROBE_FRACTION: u32 = 16;

/// Classify only outcomes which are decided by the first root turn.
/// Non-terminal branches deliberately stay inside [0, 1]. They are not
/// estimates of the continuation value and never enter Cell::low.
#[cfg(test)]
fn first_turn_bounds(mask: u8, side: usize) -> (f64, f64) {
    let own = mask & (3 << (2 * side));
    let foe = mask & (3 << (2 * (side ^ 1)));
    if own == 0 {
        (0., 0.)
    } else if foe == 0 {
        (1., 1.)
    } else {
        (0., 1.)
    }
}

#[derive(Clone, Copy)]
struct Cell {
    low: f64,
    gain: f64,
    level: usize,
    /// A certified upper bound for this action pair. It caps accumulation
    /// and rules out further work once reached.
    ceiling: f64,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            low: 0.,
            gain: 0.,
            level: 0,
            ceiling: 1.,
        }
    }
}

impl Cell {
    fn combine(&mut self, job: Self) {
        self.low = self.low.max(job.low);
        self.ceiling = self.ceiling.min(job.ceiling);
        if job.level > self.level {
            self.level = job.level;
            self.gain = job.gain;
        }
    }
}

struct Job {
    index: usize,
    cell: Cell,
    broad: bool,
}

struct ResultCell {
    index: usize,
    cell: Cell,
    ended: bool,
}

pub(super) struct Partner {
    tx: Sender<Job>,
    rx: Receiver<ResultCell>,
    ended: bool,
    pending: Option<usize>,
}
impl Partner {
    pub(super) fn attach<'a, 'env: 'a>(
        scope: &'a std::thread::Scope<'a, 'env>,
        create: impl FnOnce() -> Solver<'env> + Send + 'a,
    ) -> (Self, std::thread::ScopedJoinHandle<'a, Stats>) {
        let (tx, request) = channel::<Job>();
        let (result, rx) = channel::<ResultCell>();
        let handle = scope.spawn(move || {
            let mut worker = create();
            let n = worker.g.legal[worker.side ^ 1].len();
            while let Ok(Job {
                index,
                mut cell,
                broad,
            }) = request.recv()
            {
                worker.broad = broad;
                worker.improve(&mut cell, index / n, index % n);
                let ended = worker.ended;
                if result.send(ResultCell { index, cell, ended }).is_err() || ended {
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
                ended: false,
            },
            handle,
        )
    }
    fn refresh(&mut self, mat: &mut [Cell], force: bool) -> Option<usize> {
        let z = self.pending?;
        let result = if force {
            self.rx.recv().ok()?
        } else {
            self.rx.try_recv().ok()?
        };
        assert_eq!(result.index, z);
        mat[z].combine(result.cell);
        self.ended = result.ended;
        self.pending = None;
        Some(z)
    }
    fn send(&mut self, z: usize, cell: Cell, broad: bool) {
        assert!(!self.ended && self.pending.is_none());
        self.tx
            .send(Job {
                index: z,
                cell,
                broad,
            })
            .unwrap();
        self.pending = Some(z);
    }
}

type HelperPool = Vec<Partner>;

fn refresh_pool(pool: &mut HelperPool, mat: &mut [Cell], force: bool) {
    for helper in pool {
        helper.refresh(mat, force);
    }
}

fn refresh_one(pool: &mut HelperPool, mat: &mut [Cell]) -> bool {
    for helper in pool {
        if helper.pending.is_some() && helper.refresh(mat, true).is_some() {
            return true;
        }
    }
    false
}

fn pending_in_pool(pool: &HelperPool, z: usize) -> bool {
    pool.iter().any(|helper| helper.pending == Some(z))
}

/// Keep the coordinator on scheduling and result collection. A selected cell
/// is sent only once. If every helper is occupied, wait for one result before
/// retrying the same selected cell. Value updates still go through
/// `Partner::refresh` and `Cell::combine`.
fn dispatch_one(pool: &mut HelperPool, z: usize, mat: &mut [Cell], broad: bool) -> bool {
    loop {
        refresh_pool(pool, mat, false);
        if let Some(helper) = pool.iter_mut().find(|h| !h.ended && h.pending.is_none()) {
            helper.send(z, mat[z], broad);
            return true;
        }
        if !refresh_one(pool, mat) {
            return false;
        }
    }
}

/// Pick a cell from the currently worst certified reply columns. The values
/// used here come only from `mat`, which contains completed lower proofs.
/// `prior` is a tie breaker for work ordering and never contributes to a
/// payoff or a stopping decision.
fn blocking_cell(
    live: &[usize],
    n: usize,
    mat: &[Cell],
    p1: &[f64],
    prior: &[f64],
    depth: usize,
    cursor: &mut usize,
    pending: impl Fn(usize) -> bool,
) -> Option<usize> {
    let mut columns = vec![0.; n];
    for (local, &i) in live.iter().enumerate() {
        for j in 0..n {
            columns[j] += p1[local] * mat[i * n + j].low;
        }
    }
    let floor = columns.iter().copied().fold(f64::INFINITY, f64::min);
    for offset in 0..n {
        let j = (*cursor + offset) % n;
        if columns[j] > floor + 1e-9 {
            continue;
        }
        // An all-zero column makes every row a maximin choice. The LP
        // can return the same pure strategy indefinitely. Give each live
        // row a chance against such replies before deepening the same cell.
        let uncovered = live.iter().all(|&i| mat[i * n + j].low == 0.);
        let mut best = None;
        for offset in 0..live.len() {
            let local = if uncovered {
                (j + offset) % live.len()
            } else {
                offset
            };
            let z = live[local] * n + j;
            let e = mat[z];
            if (!uncovered && p1[local] < 1e-7)
                || pending(z)
                || e.level >= depth
                || e.low + 1e-9 >= e.ceiling
            {
                continue;
            }
            let score = if uncovered {
                -(e.level as f64)
            } else {
                p1[local] * (e.ceiling - e.low) * 0.4_f64.powi(e.level as i32) + prior[z] * 1e-12
            };
            if best.is_none_or(|(old, _)| score > old) {
                best = Some((score, z));
            }
        }
        if let Some((_, z)) = best {
            *cursor = (j + 1) % n;
            return Some(z);
        }
    }
    None
}

/// Probe an admitted candidate row before it has a price in the certified
/// restricted game. This is the row-generation step of CEGAR. A row becomes
/// useful only after its own certified cells show that it can improve the
/// current matrix.
fn probe_row(
    row: usize,
    n: usize,
    mat: &[Cell],
    depth: usize,
    cursor: &mut usize,
    pending: impl Fn(usize) -> bool,
) -> Option<usize> {
    // At most one sweep per admitted row, even if it never earns credit.
    if mat[row * n..(row + 1) * n].iter().any(|e| e.low > 0.) {
        return None;
    }
    while *cursor < n {
        let z = row * n + *cursor;
        *cursor += 1;
        let e = mat[z];
        if !pending(z) && e.level < depth && e.low + 1e-9 < e.ceiling {
            return Some(z);
        }
    }
    None
}

enum RootTurn<'a> {
    Additive(Arc<RootTransition>),
    Replay {
        game: &'a Game,
        side: usize,
        actions: [Action; 2],
        group: u16,
        terminal: f64,
    },
}

impl RootTurn<'_> {
    fn terminal(&self) -> f64 {
        match self {
            Self::Additive(t) => t.terminal,
            Self::Replay { terminal, .. } => *terminal,
        }
    }

    fn price(self, ceiling: f64, mut visit: impl FnMut(Board, f64) -> f64) -> f64 {
        if self.terminal() >= ceiling {
            return ceiling;
        }
        match self {
            Self::Additive(t) => {
                let mut value = t.terminal;
                for &(b, p) in &t.children {
                    value = (value + visit(b, p)).next_down().max(value);
                    if value >= ceiling {
                        return ceiling;
                    }
                }
                value
            }
            Self::Replay {
                game,
                side,
                actions,
                group,
                ..
            } => {
                // The walk includes terminal wins inside the minima. Its
                // result replaces the terminal-only floor in full.
                game.evaluate(side, game.root, 0, actions, group, visit)
                    .min(ceiling)
            }
        }
    }
}

impl Game {
    /// Share disjoint chance buckets only. Continuation values stay local
    /// because depth, effort and reply cuts can differ between workers.
    fn root_transition_for(
        &self,
        cache: &Mutex<FxHashMap<RootKey, Arc<RootTransition>>>,
        side: usize,
        row: usize,
        col: usize,
        group: u16,
    ) -> RootTurn<'_> {
        let key = RootKey {
            side,
            row,
            col,
            group,
        };
        if let Some(value) = cache.lock().unwrap().get(&key).cloned() {
            return RootTurn::Additive(value);
        }
        let mut acts = [self.legal[side][row], self.legal[side ^ 1][col]];
        if side == 1 {
            acts.swap(0, 1);
        }
        // Merge identical full boards provisionally. A zero visitor gives
        // a valid terminal floor even when its callbacks are not additive.
        let mut children = Vec::<(Board, f64)>::new();
        let mut child_ids = FxHashMap::<Board, usize>::default();
        let (terminal, ambiguous) =
            self.evaluate_with_ambiguity(side, self.root, 0, acts, group, |board, probability| {
                if let Some(&index) = child_ids.get(&board) {
                    let mass = &mut children[index].1;
                    *mass = (*mass + probability)
                        .next_down()
                        .max(*mass)
                        .max(probability);
                } else {
                    let index = children.len();
                    child_ids.insert(board, index);
                    children.push((board, probability));
                }
                0.
            });
        if ambiguous {
            return RootTurn::Replay {
                game: self,
                side,
                actions: acts,
                group,
                terminal,
            };
        }
        // Price the largest probability masses first. This matters
        // when a certified cell ceiling allows the fixed-action subproblem to
        // stop early, while leaving the distribution and every child intact.
        children.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
        let value = Arc::new(RootTransition { terminal, children });
        cache.lock().unwrap().insert(key, value.clone());
        RootTurn::Additive(value)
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

    fn opening(&mut self, row: usize, col: usize) -> Cell {
        self.stats.transitions += 2;
        let s = self.side;
        let turn = self
            .g
            .root_transition_for(&self.root_cache, s, row, col, u16::MAX);
        let low = turn.price(1., |b, p| {
            if b.mask().count_ones() == 4 {
                return 0.;
            }
            (p * self.race.score(b, 1)).next_down().max(0.)
        });
        let foe = self
            .g
            .root_transition_for(&self.root_cache, s ^ 1, col, row, u16::MAX)
            .terminal();
        Cell {
            low,
            ceiling: (1. - foe).next_up().min(1.).max(low),
            level: 1,
            gain: low,
        }
    }

    fn improve(&mut self, c: &mut Cell, row: usize, col: usize) {
        if self.stopped() {
            return;
        }
        let k = c.level;
        // Complete an interrupted initial scan on demand. Every helper
        // uses the same schedule regardless of the last cell it priced.
        if k == 0 {
            *c = self.opening(row, col);
            return;
        }
        let deep = self.deep_three || (self.broad && k == 1);
        self.full_limit = if deep {
            self.depth
        } else {
            (k + 2).min(self.depth)
        };
        self.reduced_limit = if deep {
            self.depth
        } else {
            (k + 4).min(self.depth)
        };
        let (group, effort) = if k == 1 {
            (u16::MAX, 1. / 32.)
        } else if self.broad {
            (
                if k < 5 { u16::MAX } else { 4 },
                0.25 * 4_f64.powi(k as i32 - 2),
            )
        } else {
            (if k == 2 { 4 } else { 1 }, 0.5 * 2_f64.powi(k as i32 - 2))
        };
        self.stats.transitions += 1;
        let v = if self.probe.enabled(k) {
            self.trial_cell(row, col, k)
        } else {
            let transition =
                self.g
                    .root_transition_for(&self.root_cache, self.side, row, col, group);
            transition.price(c.ceiling, |b, p| {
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
            })
        };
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
        mut helpers: Option<HelperPool>,
        exchange: Option<Exchange>,
    ) -> (Vec<usize>, Vec<Vec<f64>>) {
        let t = Instant::now();

        let g = self.g;
        let s = self.side;
        let [order, mut cols] = self.guide.order(g, g.root, 0, s);
        let n = cols.len();
        let k = order.len();
        let prior_deadline =
            Instant::now() + self.deadline.saturating_duration_since(Instant::now()) / 8;
        let mut prior = self.guide.surface(g, s, prior_deadline);
        self.stats.policy_time += t.elapsed();
        self.stats.policy_calls += 1;
        let mut mat = vec![Cell::default(); k * n];
        let mut admitted = vec![false; k];
        // Keep several guide-ranked rows live before the initial scan. If
        // the scan reaches the deadline, refine still has a deterministic
        // active set instead of ending with no rows to revisit.
        let mut live = order
            .iter()
            .copied()
            .take(INITIAL_LIVE_ROWS.min(k))
            .collect::<Vec<_>>();
        let probe_deadline = Instant::now()
            + self.deadline.saturating_duration_since(Instant::now()) / ROOT_PROBE_FRACTION;
        'scan: for i in 0..k {
            for j in 0..n {
                if Instant::now() >= probe_deadline {
                    break 'scan;
                }
                if self.stopped() {
                    break 'scan;
                }
                let z = i * n + j;
                mat[z] = self.opening(i, j);
                prior[z] = prior[z].clamp(mat[z].low, mat[z].ceiling);
            }
        }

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
        // Run CEGAR before broad widening. The certified matrix starts with
        // terminal and attack-race bounds and grows by challenging its worst
        // reply columns. The prior and guide ranking affect only queue order.
        self.refine(
            &mut mat,
            &prior,
            &mut live,
            &rowset,
            &mut admitted,
            helpers.as_mut(),
        );
        let has_worker = helpers
            .as_ref()
            .is_none_or(|pool| pool.iter().any(|h| !h.ended));
        if let Some(exchange) = exchange.filter(|_| has_worker && !self.stopped()) {
            let current = mat.iter().map(|e| e.low).collect::<Vec<_>>();
            if super::safe(&current, n, &mut self.lp) <= 0.90 {
                self.widen(&mut mat, &live, &mut admitted, exchange, helpers.as_mut());
                self.checkpoint(&mat, true);
            }
        }
        if let Some(pool) = helpers.as_mut() {
            refresh_pool(pool, &mut mat, true);
        }
        self.checkpoint(&mat, true);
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
        focus_rows: &[usize],
        admitted: &mut [bool],
        exchange: Exchange,
        mut helpers: Option<&mut HelperPool>,
    ) {
        let n = self.g.legal[self.side ^ 1].len();
        let mut replies = (0..n).collect::<Vec<_>>();
        self.broad = true;
        self.full_limit = self.depth;
        self.reduced_limit = self.depth;
        // Reprice only rows admitted by the certified active-row search.
        // Broadening the reply cuts is useful, but reopening every legal row
        // would discard the CEGAR focus that found the current blockers.
        for e in mat.iter_mut() {
            e.level = e.level.min(2);
            e.gain = 0.;
        }
        let mut rows = focus_rows.to_vec();
        for level in 1..=2 {
            let jobs = rows
                .iter()
                .flat_map(|&i| replies.iter().map(move |&j| i * n + j))
                .filter(|&z| mat[z].level < level && mat[z].low + 1e-6 < mat[z].ceiling)
                .collect::<Vec<_>>();
            if let Some(pool) = helpers.as_deref_mut() {
                for z in jobs {
                    if self.stopped() {
                        return;
                    }
                    admitted[z / n] = true;
                    self.checkpoint(mat, false);
                    if !dispatch_one(pool, z, mat, self.broad) {
                        return;
                    }
                }
            } else {
                for z in jobs {
                    if self.stopped() {
                        return;
                    }
                    admitted[z / n] = true;
                    self.checkpoint(mat, false);
                    self.improve(&mut mat[z], z / n, z % n);
                }
            }
            if let Some(pool) = helpers.as_deref_mut() {
                refresh_pool(pool, mat, true);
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
    }
    fn refine(
        &mut self,
        mat: &mut [Cell],
        prior: &[f64],
        live: &mut Vec<usize>,
        row_order: &[usize],
        admitted: &mut [bool],
        mut helpers: Option<&mut HelperPool>,
    ) {
        let n = self.g.legal[self.side ^ 1].len();
        let k = mat.len() / n;
        let mut ls = vec![];
        let mut cursor = 0;
        let mut probe = None;
        for _ in 0..2 * k * n {
            if self.stopped() || live.is_empty() {
                break;
            }
            if let Some(pool) = helpers.as_mut() {
                refresh_pool(pool, mat, false);
                if pool.iter().all(|h| h.ended) {
                    break;
                }
            }
            self.checkpoint(mat, false);
            ls.clear();
            for &i in live.iter() {
                ls.extend(mat[i * n..i * n + n].iter().map(|e| e.low));
            }
            self.stats.solves += 1;
            let Ok(sol) = solve_zero_sum_matrix(&ls, live.len(), n, &mut self.lp) else {
                break;
            };
            if sol.value > 0.90 {
                break;
            }
            let pending = |z| {
                helpers
                    .as_ref()
                    .is_some_and(|pool| pending_in_pool(pool, z))
            };
            let z = if let Some(row) = probe {
                if let Some(z) = probe_row(row, n, mat, self.depth, &mut cursor, &pending) {
                    Some(z)
                } else {
                    probe = None;
                    cursor = 0;
                    continue;
                }
            } else {
                blocking_cell(
                    live,
                    n,
                    mat,
                    &sol.p1,
                    prior,
                    self.depth,
                    &mut cursor,
                    &pending,
                )
            };
            let Some(z) = z else {
                if let Some(pool) = helpers.as_mut() {
                    if refresh_one(pool, mat) {
                        continue;
                    }
                }
                if let Some(row) = row_order.iter().copied().find(|i| !live.contains(i)) {
                    live.push(row);
                    probe = Some(row);
                    cursor = 0;
                    continue;
                }
                if let Some(pool) = helpers.as_mut() {
                    refresh_pool(pool, mat, true);
                }
                break;
            };
            if self.stopped() {
                break;
            }
            if let Some(pool) = helpers.as_mut() {
                if !dispatch_one(pool, z, mat, self.broad) {
                    break;
                }
            } else {
                self.improve(&mut mat[z], z / n, z % n);
                if mat[z].low > 0. {
                    admitted[z / n] = true;
                }
            }
            self.stats.refinements += 1;
        }
        if let Some(pool) = helpers.as_mut() {
            refresh_pool(pool, mat, true);
        }
    }
}

#[cfg(test)]
#[path = "root_cache_tests.rs"]
mod root_cache_tests;

#[cfg(test)]
mod tests {
    use super::{
        blocking_cell, channel, dispatch_one, first_turn_bounds, probe_row, Cell, Partner,
        ResultCell,
    };

    #[test]
    fn zero_columns_allow_each_live_row_to_offer_a_proof() {
        let mut mat = [Cell::default(); 4];
        let mut cursor = 0;
        for expected in [0, 3, 2, 1] {
            let z = blocking_cell(
                &[0, 1],
                2,
                &mat,
                &[1., 0.],
                &[0.; 4],
                4,
                &mut cursor,
                |_| false,
            )
            .unwrap();
            assert_eq!(z, expected);
            mat[z].level += 1;
        }
    }

    #[test]
    fn probe_has_one_sweep_and_reacts_to_a_positive_reply() {
        let mut mat = [Cell::default(); 3];
        mat[1].level = 4;
        let mut cursor = 0;
        let next = |mat: &[Cell], cursor: &mut usize| probe_row(0, 3, mat, 4, cursor, |_| false);
        assert_eq!(next(&mat, &mut cursor), Some(0));
        assert_eq!(next(&mat, &mut cursor), Some(2));
        assert_eq!(next(&mat, &mut cursor), None);
        cursor = 0;
        mat[2].low = 0.4;
        assert_eq!(next(&mat, &mut cursor), None);
    }

    #[test]
    fn final_worker_result_keeps_the_partial_proof() {
        let (tx, jobs) = channel();
        let (results, rx) = channel();
        let mut pool = vec![Partner {
            tx,
            rx,
            pending: None,
            ended: false,
        }];
        let mut mat = [Cell::default(); 2];
        assert!(dispatch_one(&mut pool, 0, &mut mat, true));
        let job = jobs.recv().unwrap();
        assert!(job.broad);
        results
            .send(ResultCell {
                index: job.index,
                cell: Cell {
                    low: 0.25,
                    ceiling: 0.75,
                    ..job.cell
                },
                ended: true,
            })
            .unwrap();
        assert!(!dispatch_one(&mut pool, 1, &mut mat, false));
        assert_eq!((mat[0].low, mat[0].ceiling), (0.25, 0.75));
    }

    #[test]
    fn first_turn_bounds_leave_non_terminal_branches_unknown() {
        for side in 0..2 {
            let own = 3 << (2 * side);
            let foe = 3 << (2 * (side ^ 1));
            assert_eq!(first_turn_bounds(own | foe, side), (0., 1.));
            assert_eq!(first_turn_bounds(own, side), (1., 1.));
            assert_eq!(first_turn_bounds(foe, side), (0., 0.));
            assert_eq!(first_turn_bounds(0, side), (0., 0.));
        }
    }

    #[test]
    fn blocking_cell_uses_certified_column_floor() {
        let mat = vec![
            Cell {
                low: 0.8,
                ..Default::default()
            },
            Cell::default(),
            Cell {
                low: 0.6,
                ..Default::default()
            },
            Cell {
                low: 0.2,
                ..Default::default()
            },
        ];
        let mut cursor = 0;
        let z = blocking_cell(
            &[0, 1],
            2,
            &mat,
            &[0.5, 0.5],
            &[0.9, 0.9, 0.9, 0.9],
            8,
            &mut cursor,
            |_| false,
        )
        .unwrap();
        assert_eq!(z % 2, 1);
    }

    #[test]
    fn narrow_stalled_column_is_revisited_before_admitting_a_row() {
        let mat = vec![
            Cell {
                low: 0.8,
                level: 2,
                gain: 0.,
                ..Default::default()
            },
            Cell {
                low: 0.1,
                level: 2,
                gain: 0.,
                ..Default::default()
            },
        ];
        let mut cursor = 0;
        let z = blocking_cell(&[0], 2, &mat, &[1.], &[0.; 2], 8, &mut cursor, |_| false).unwrap();
        assert_eq!(z, 1);
    }
}
