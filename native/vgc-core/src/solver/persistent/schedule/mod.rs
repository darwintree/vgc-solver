//! Root obligations own the whole descent, including reverse-edge work.
//! A unit performs one initialization, bounded batch, descent or backup.
//! The scheduler has no authority to publish bounds or discard a reply.
mod progress;
pub use progress::Progress;
mod security;
#[cfg(test)]
thread_local! {
    pub(super) static SECURITY_SOLVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
use security::Security;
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

const SHARED_LANE: usize = 3;

impl Class {
    // Lower and Repair share a continuation. A preempting Upper or Fair
    // turn must never inherit a path through the other corner.
    fn lane(self) -> usize {
        match self {
            Lower | Repair => 0,
            Upper => 1,
            Fair => 2,
        }
    }

    fn exhausted(self, node: NodeSummary) -> bool {
        match self {
            Fair => node.spent == [true; 2],
            _ => node.spent[self.lane()],
        }
    }
}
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
    // Per-invocation scheduling hint. It never changes stored legal axes or witnesses.
    pub(super) upper_column: Option<usize>,
    pub(super) upper_mix: bool,
    pub(super) short_lines: bool,
    order: Vec<usize>,
    replies: Vec<usize>,
    pub(super) best: Vec<u64>,
    accounts: FxHashMap<usize, Account>,
    trails: FxHashMap<(usize, usize), Trail>,
    rows: Vec<Hypothesis>,
    debt: [i64; 4],
    pub(super) round: u64,
    pub(super) charged: [u64; 4],
    pub(super) max_depth: u64,
    backups: u64,
    selections: u64,
    fair_turns: u64,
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
            upper_column: None,
            upper_mix: false,
            short_lines: false,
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
            selections: 0,
            fair_turns: 0,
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
        if self.upper_column.is_some_and(|c| c >= root.n_cols as usize) {
            return Err(Error::Invalid("upper column out of range"));
        }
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

    // Before a positive mixed guarantee exists, focus on the most
    // covered tactical column. A newly uncovered row on it takes priority
    // over any positive gain, even if its cold budget just expired.
    fn counter(&self, v: &View) -> usize {
        *self
            .replies
            .iter()
            .rev()
            .max_by_key(|&&c| (v.col_floor[c], v.covered[c], v.pressure[c]))
            .unwrap()
    }

    fn upper_choice(&self, root: &Root, counter: usize) -> Option<usize> {
        let v = &root.view;
        let mixed = root.upper.as_ref();
        let mut common = FxHashMap::<NodeId, (usize, usize)>::default();
        let mut best = None;
        let mut rank = None;
        // A refuted pure column can have a permanently uncovered row.
        // Try complementary columns for that row before grinding a tail.
        let mut columns = Vec::new();
        if let Some(w) = mixed {
            columns.extend(self.replies.iter().copied().filter(|&c| w.weights[c] > 0));
        } else {
            columns.push(counter);
        }
        for &c in &self.replies {
            if columns.len() >= 3 {
                break;
            }
            if !columns.contains(&c) {
                columns.push(c);
            }
        }
        for &r in &self.order {
            for &c in &columns {
                let cell = v.at(r * v.cols + c);
                if cell.bounds.upper == Score::ONE {
                    if let Some((id, _)) = cell.child(Upper) {
                        // A transposition shared by several columns of the
                        // same row only discharges one opposing obligation.
                        let (last, count) = common.entry(id).or_insert((usize::MAX, 0));
                        if *last != r {
                            *last = r;
                            *count += 1;
                        }
                    }
                }
            }
        }
        for &r in &self.order {
            let binding = mixed.map_or_else(
                || S - v.at(r * v.cols + counter).bounds.upper.ticks(),
                |w| w.gains[r],
            );
            let mut try_column = |c: usize| {
                let k = r * v.cols + c;
                let cell = v.at(k);
                if !cell.live(Upper) || cell.bounds.lower == cell.bounds.upper {
                    return false;
                }
                let a = self.account(k);
                if a.until > self.round {
                    return false;
                }
                let gain = S - cell.bounds.upper.ticks();
                let shared = cell
                    .child(Upper)
                    .and_then(|(id, _)| common.get(&id))
                    .map_or(0, |&(_, count)| count);
                let support = mixed.map_or(c == counter && v.covered[c] > 0, |w| w.weights[c] > 0);
                let key = (
                    Reverse(binding),
                    Reverse(a.parks),
                    support,
                    Reverse(gain),
                    shared.saturating_sub(1),
                    a.by_class[Upper as usize] != 0,
                    self.best[r] > 0,
                    a.by_class[Lower as usize] == 0,
                    a.last,
                );
                if rank.is_none_or(|old| key > old) {
                    rank = Some(key);
                    best = Some(k);
                }
                a.parks == 0
            };
            // Search outside the short list only for an uncovered row
            // whose usual counters have all stalled or become ineligible.
            // Cooldowns may expire in sequence, so include past parks too.
            let mut fresh = false;
            for &c in &columns {
                fresh |= try_column(c);
            }
            if binding == 0 && !fresh {
                for &c in &self.replies {
                    if !columns.contains(&c) {
                        try_column(c);
                    }
                }
            }
        }
        best
    }

    fn lower_choice(&self, root: &Root, repair: bool) -> Option<usize> {
        let v = &root.view;
        let security = root.lower.as_ref();
        let weights = security.map_or(self.best.as_slice(), |w| &w.weights);
        let support = weights.iter().filter(|&&w| w > 0).count();
        let ready = |r: usize| self.rows[r].until <= self.round;
        let active =
            |r: usize| weights[r] > 0 && ready(r) && (support > 1 || !v.refuted(r, self.target));
        let replacement = if self.order.iter().copied().any(active) {
            None
        } else {
            self.order
                .iter()
                .copied()
                .find(|&r| ready(r) && !v.refuted(r, self.target))
        };
        let replies = &root.coverage().replies;
        let floor = security.map_or_else(|| root.coverage().floor().ticks(), |w| w.floor);
        let goal = self.target.ticks().max(floor.saturating_add(1));
        let mut winner = None;
        let mut rank = None;
        let class = if repair { Repair } else { Lower };
        // Repair alternates complementary discovery with work on the
        // actual support. Parking is an eligibility filter, never a bound.
        let reinforce = self.charged[Repair as usize] % 4 == 3;
        let rows: Vec<_> = self
            .order
            .iter()
            .copied()
            .filter(|&r| ready(r) && (repair || active(r) || replacement == Some(r)))
            .collect();
        for &c in &self.replies {
            let reply = security.map_or_else(|| replies[c].ticks(), |w| w.gains[c]);
            if repair && reply != floor {
                continue;
            }
            for &r in &rows {
                let k = r * v.cols + c;
                let cell = v.at(k);
                let a = self.account(k);
                let low = cell.bounds.lower.ticks();
                let high = cell.bounds.upper.ticks();
                let gain = if !repair && replacement == Some(r) {
                    low
                } else {
                    reply
                };
                let on_support = active(r) || replacement == Some(r);
                if gain >= goal
                    || !cell.live(class)
                    || high <= low
                    || a.until > self.round
                    || (repair && !on_support && high <= reply)
                {
                    continue;
                }
                let key = (
                    Reverse(gain),
                    !repair || on_support == reinforce,
                    v.cells.contains_key(&k),
                    a.by_class[class as usize] > 0,
                    weights[r],
                    high - low,
                    a.last,
                );
                if rank.is_none_or(|old| key > old) {
                    rank = Some(key);
                    winner = Some(k);
                }
            }
        }
        winner
    }

    fn fair_choice(&self, root: &Root, counter: usize) -> Option<usize> {
        let v = &root.view;
        fair_scan(self.fair_turns, v.rows, v.cols, |i, j| {
            let (r, c) = (self.order[i], self.replies[j]);
            let k = r * v.cols + c;
            let active = self.best[r] > 0
                || c == counter
                || root.lower.as_ref().is_some_and(|w| w.weights[r] > 0)
                || root.upper.as_ref().is_some_and(|w| w.weights[c] > 0);
            v.at(k).live(Fair).then_some((k, active))
        })
    }

    fn choose(&self, root: &Root) -> Option<(Class, usize)> {
        let counter = self.counter(&root.view);
        // Backups consume class credit, but cannot displace all fair turns.
        if self.selections % 32 == 31 {
            return self.fair_choice(root, counter).map(|k| (Fair, k));
        }
        if self.upper_mix && self.selections % 8 != 7 {
            if let Some(k) = self.binding_upper(root) {
                return Some((Upper, k));
            }
        }
        if let Some(c) = self.upper_column {
            // Reserve one in eight selections for normal strategy discovery.
            // Sweep all replies in this column, prioritizing the weakest
            // guarantees. Park a stalled path so siblings can catch up.
            let v = &root.view;
            if self.selections % 8 != 7 {
                let k = self
                    .order
                    .iter()
                    .map(|&r| r * v.cols + c)
                    .filter(|&k| {
                        let cell = v.at(k);
                        cell.live(Upper)
                            && cell.bounds.upper > cell.bounds.lower
                            && self.account(k).until <= self.round
                    })
                    .max_by_key(|&k| {
                        let a = self.account(k);
                        (
                            v.at(k).bounds.upper,
                            Reverse(a.by_class[Upper as usize]),
                            Reverse(a.last),
                        )
                    });
                if let Some(k) = k {
                    return Some((Upper, k));
                }
            }
        }
        for class in self.classes() {
            let choice = match class {
                Fair => self.fair_choice(root, counter),
                Upper => self.upper_choice(root, counter),
                Lower | Repair => self.lower_choice(root, class == Repair),
            };
            if let Some(k) = choice {
                return Some((class, k));
            }
        }
        None
    }

    // Hold the current column mixture fixed for one scheduling choice.
    // First serve a binding response, allowing for a rounding tie. Inside
    // that band, rank cells by weighted width per unit already spent.
    fn binding_upper(&self, root: &Root) -> Option<usize> {
        let w = root.upper.as_ref()?;
        let v = &root.view;
        let mut best = None;
        for &c in &self.replies {
            // A challenger can be outside the support. Probe it against
            // the weakest replies to the incumbent mixture before spending
            // time completing an entire new column.
            let weight = match self.upper_column {
                Some(index) => u64::from(c == index),
                None => w.weights[c],
            };
            if weight == 0 {
                continue;
            }
            for &r in &self.order {
                let k = r * v.cols + c;
                let cell = v.at(k);
                let width = cell.bounds.upper.ticks() - cell.bounds.lower.ticks();
                if width == 0 || !cell.live(Upper) {
                    continue;
                }
                let a = self.account(k);
                if a.until > self.round {
                    continue;
                }
                let excess = w.gains[r] - w.floor;
                let work = 256 + u128::from(a.by_class[Upper as usize]);
                let impact = u128::from(weight) * u128::from(width) / work;
                let rank = (Reverse(excess / (S / 10_000)), impact, Reverse(a.last));
                if best.is_none_or(|(old, _)| rank > old) {
                    best = Some((rank, k));
                }
            }
        }
        best.map(|(_, k)| k)
    }
}

// Rotate in bursts across the active proof cross plus a growing tactical
// prefix. Once the prefix covers the shorter axis, every coordinate heads
// a burst each cycle, including permanently parked obligations.
fn fair_scan(
    turns: u64,
    rows: usize,
    cols: usize,
    mut candidate: impl FnMut(usize, usize) -> Option<(usize, bool)>,
) -> Option<usize> {
    let width = 1 + (turns / 1024).isqrt() as usize;
    let area = rows * cols;
    let start = (turns / 32) as usize % area;
    let mut fallback = None;
    for offset in 0..area {
        let n = (start + offset) % area;
        let (i, j) = (n % rows, n / rows);
        if let Some((k, active)) = candidate(i, j) {
            if active || i < width || j < width {
                return Some(k);
            }
            fallback.get_or_insert(k);
        }
    }
    fallback
}

#[test]
fn fair_rotation_starts_on_the_cross_and_eventually_serves_every_coordinate() {
    let cycle = |first: u64| {
        (0..16)
            .map(|n| {
                fair_scan(first + n * 32, 4, 4, |r, c| {
                    Some((4 * r + c, r == 2 || c == 3))
                })
                .unwrap()
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    let early = cycle(0);
    assert!(early
        .iter()
        .all(|k| matches!(k / 4, 0 | 2) || matches!(k % 4, 0 | 3)));
    assert!(early.contains(&9) && early.contains(&15));
    assert_eq!(cycle(9 * 1024), (0..16).collect());
}

// A plan may try several complementary actions. Save a proposed mixture
// only when the response-wise floor improves. The caller replays the full
// immutable revision and publishes the intersection with prior evidence.
pub(super) fn propose_mixture(
    store: &mut Store,
    rev: &mut Revision,
    node: NodeSummary,
    upper: bool,
) -> Result<()> {
    let view = View::read(store, rev)?;
    let (x, y) = rev.weights();
    let (stored, floor) = if upper {
        (y, S - node.bounds.upper.ticks())
    } else {
        (x, node.bounds.lower.ticks())
    };
    let Some(candidate) = view.security(upper, stored)? else {
        return Ok(());
    };
    if candidate.floor <= floor || candidate.weights == stored {
        return Ok(());
    }
    if upper {
        rev.update(x.to_vec(), candidate.weights)?;
    } else {
        rev.update(candidate.weights, y.to_vec())?;
    }
    rev.save_weights(store)
}
