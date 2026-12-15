//! Root obligations own the whole descent, including reverse-edge work.
//! A unit performs one initialization, bounded batch, descent or backup.
//! The scheduler has no authority to publish bounds or discard a reply.
mod progress;
pub use progress::Progress;
mod state;
mod trail;
use trail::Trail;
mod view;
mod witness;
mod work;
pub(super) use view::{Root, View};
pub use witness::Coverage;

use super::{sparse::Revision, store::Store, *};
use rustc_hash::FxHashMap;
use std::cmp::Reverse;

const ROOT: NodeId = PersistentGraph::ROOT;
const MILESTONES: [u64; 10] = [5, 10, 20, 50, 100, 250, 500, 750, 900, 1000];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Class {
    Lower,
    Upper,
    Repair,
    Fair,
}
use Class::*;
const SHARES: [i64; 4] = [11, 4, 3, 2];
const WHEEL: [Class; 20] = [
    Lower, Lower, Upper, Lower, Repair, Lower, Fair, Lower, Upper, Lower, Lower, Repair, Lower,
    Upper, Lower, Fair, Lower, Repair, Upper, Lower,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Account {
    pub units: u64,
    pub deep: u64,
    pub by_class: [u64; 4],
    pub last: u64,
    cold: u64,
    pub until: u64,
    pub parks: u64,
    probe: u64,
    seen: Interval,
}

impl Default for Account {
    fn default() -> Self {
        Self {
            units: 0,
            deep: 0,
            by_class: [0; 4],
            last: 0,
            cold: 0,
            until: 0,
            parks: 0,
            probe: 0,
            seen: Interval::UNKNOWN,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Hypothesis {
    pub units: u64,
    pub parks: u64,
    pub until: u64,
    cold: u64,
}
impl Hypothesis {
    fn wake(&mut self) {
        self.cold = 0;
        self.until = 0;
    }
}

pub(super) struct Scheduler {
    pub(super) target: Score,
    fixed: bool,
    order: Vec<usize>,
    replies: Vec<usize>,
    pub(super) best: Vec<u64>,
    accounts: FxHashMap<usize, Account>,
    trails: FxHashMap<usize, Trail>,
    rows: Vec<Hypothesis>,
    debt: [i64; 4],
    pub(super) round: u64,
    pub(super) charged: [u64; 4],
    pub(super) max_depth: u64,
    backups: u64,
    pub(super) elapsed_ms: u64,
    cache: [u64; 2],
}

fn milestone(n: u64) -> Score {
    Score::new((n as u128 * S as u128).div_ceil(1000) as u64).unwrap()
}

impl Default for Scheduler {
    fn default() -> Self {
        Self {
            target: milestone(MILESTONES[0]),
            fixed: false,
            order: vec![],
            replies: vec![],
            best: vec![],
            accounts: FxHashMap::default(),
            trails: FxHashMap::default(),
            rows: vec![],
            debt: [0; 4],
            round: 0,
            charged: [0; 4],
            max_depth: 0,
            backups: 0,
            elapsed_ms: 0,
            cache: [0; 2],
        }
    }
}

fn validate(order: &[usize], n: usize) -> Result<()> {
    let mut sorted = order.to_vec();
    sorted.sort_unstable();
    if sorted.into_iter().ne(0..n) {
        return Err(Error::Invalid("action order"));
    }
    Ok(())
}

impl Scheduler {
    pub(super) fn account(&self, k: usize) -> Account {
        self.accounts.get(&k).copied().unwrap_or_default()
    }

    pub(super) fn counters(&self, store: &Store) -> [u64; 2] {
        let stats = store.stats();
        [
            self.cache[0] + stats.summary_evictions + stats.payload_evictions,
            self.cache[1] + stats.summary_misses + stats.payload_misses,
        ]
    }

    pub(super) fn set_target(&mut self, t: Score) -> Result<()> {
        if t == Score::ZERO {
            return Err(Error::Invalid("zero target"));
        }
        if self.target != t {
            for row in &mut self.rows {
                row.wake();
            }
            for a in self.accounts.values_mut() {
                a.until = 0;
                a.cold = 0;
            }
        }
        self.target = t;
        self.fixed = true;
        Ok(())
    }

    fn prepare(&mut self, store: &mut Store, game: &impl Game, root: NodeSummary) -> Result<()> {
        if self.order.is_empty() {
            let region = store.region(ROOT)?;
            self.order = game.action_order(&region, 0, root.n_rows as usize)?;
            self.replies = game.action_order(&region, 1, root.n_cols as usize)?;
            validate(&self.order, root.n_rows as usize)?;
            validate(&self.replies, root.n_cols as usize)?;
            self.rows = vec![Hypothesis::default(); self.order.len()];
            self.best = witness::pure(self.order.len(), self.order[0]);
        }
        if !self.fixed && root.bounds.lower >= self.target {
            self.target = MILESTONES
                .into_iter()
                .map(milestone)
                .find(|&x| x > root.bounds.lower)
                .unwrap_or(Score::ONE);
        }
        Ok(())
    }

    fn bill(&mut self, class: Class, k: usize, depth: u64) {
        self.round += 1;
        self.charged[class as usize] += 1;
        // Propagation is charged too. Repay service displaced by backups,
        // without building up an unbounded claim for an idle class.
        for (i, d) in self.debt.iter_mut().enumerate() {
            *d = (*d + SHARES[i] - 20 * i64::from(i == class as usize)).clamp(-40, 40);
        }
        let row = &mut self.rows[k / self.replies.len()];
        row.units += 1;
        row.cold += 1;
        if row.cold >= 64 {
            row.parks += 1;
            row.until = self.round + 8 * (1 << row.parks.min(5));
            row.cold = 0;
        }
        self.max_depth = self.max_depth.max(depth);
        let a = self.accounts.entry(k).or_default();
        a.units += 1;
        a.by_class[class as usize] += 1;
        a.deep += u64::from(depth > 0);
        a.last = self.round;
        a.cold += 1;
        if a.cold >= 32 + depth.min(32) {
            a.cold = 0;
            a.parks += 1;
            a.until = self.round + 8 * (1 << a.parks.min(5));
        }
    }

    fn classes(&self) -> [Class; 4] {
        let preferred = WHEEL[self.round as usize % WHEEL.len()];
        let mut order = [Lower, Upper, Repair, Fair];
        order
            .sort_by_key(|&c| Reverse(self.debt[c as usize] + if preferred == c { 12 } else { 0 }));
        order
    }

    fn choose(&self, view: &View, coverage: &Coverage) -> Option<(Class, usize)> {
        let refuted: Vec<_> = (0..view.rows)
            .map(|r| view.refuted(r, self.target))
            .collect();
        let support = self.best.iter().filter(|&&w| w > 0).count();
        let ready = |r: usize| self.rows[r].until <= self.round;
        let incumbent = |r: usize| self.best[r] > 0 && ready(r) && (support > 1 || !refuted[r]);
        // Keep the best deficit as the incumbent even when a parked or
        // refuted pure strategy cedes its budget to a different challenger.
        let replacement = if self.order.iter().copied().any(incumbent) {
            None
        } else {
            self.order
                .iter()
                .copied()
                .find(|&r| ready(r) && !refuted[r])
        };
        let active = |r| incumbent(r) || replacement == Some(r);
        let binding = coverage.floor();
        for class in self.classes() {
            let mut winner = None;
            let mut rank = None;
            if class == Fair {
                // Rotate the starting coordinate once per burst. A busy
                // frontier cannot permanently exclude an unopened action.
                let area = view.rows * view.cols;
                let start = (self.charged[Fair as usize] / 32) as usize % area;
                for offset in 0..area {
                    let n = (start + offset) % area;
                    let k = self.order[n % view.rows] * view.cols + self.replies[n / view.rows];
                    if view.at(k).live() {
                        return Some((Fair, k));
                    }
                }
                continue;
            }
            let limit = if class == Upper { 3 } else { view.cols };
            let active_rows: Vec<_> = self
                .order
                .iter()
                .copied()
                .filter(|&r| {
                    ready(r)
                        && match class {
                            Lower => active(r),
                            Repair => !active(r),
                            _ => true,
                        }
                })
                .collect();
            if active_rows.is_empty() {
                continue;
            }
            for &c in self.replies.iter().take(limit) {
                // Ties are broken by tactical reply order. Commit the
                // repair slice to one binding column at a time.
                if class == Repair && (coverage.replies[c] != binding || binding >= self.target) {
                    continue;
                }
                for &r in &active_rows {
                    let k = r * view.cols + c;
                    let cell = view.at(k);
                    if !cell.live() {
                        continue;
                    }
                    let a = self.account(k);
                    if a.until > self.round {
                        continue;
                    }
                    let low = cell.bounds.lower.ticks();
                    let high = cell.bounds.upper.ticks();
                    let reply = if replacement == Some(r) {
                        low
                    } else {
                        coverage.replies[c].ticks()
                    };
                    let gap = self.target.ticks().saturating_sub(reply);
                    let open = view.cells.contains_key(&k);
                    let continuing = a.by_class[class as usize] > 0;
                    // Service an opened obligation until evidence, completion
                    // or its charged cold budget changes the ordering.
                    let priority = match class {
                        Lower if gap > 0 && high > low => {
                            (u128::from(open), continuing, gap, self.best[r], a.last)
                        }
                        Upper if high > low => (
                            view.pressure[c],
                            continuing,
                            u64::from(active(r)),
                            u64::from(a.by_class[Lower as usize] == 0),
                            a.last,
                        ),
                        Repair if high > reply => {
                            (u128::from(open), continuing, high - reply, S - low, a.last)
                        }
                        _ => continue,
                    };
                    if rank.is_none_or(|old| priority > old) {
                        rank = Some(priority);
                        winner = Some(k);
                    }
                }
                if class == Repair && winner.is_some() {
                    break;
                }
            }
            if let Some(k) = winner {
                return Some((class, k));
            }
        }
        None
    }
}
