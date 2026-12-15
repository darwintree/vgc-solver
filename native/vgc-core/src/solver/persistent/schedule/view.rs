//! A single working root. Only the current revision and per-coordinate
//! scores are resident. Batch bodies and child summaries remain evictable.
use super::*;
use rustc_hash::FxHashMap;

use sparse::Candidate;

#[derive(Clone, Copy)]
pub(super) struct Cell {
    pub group: u32,
    pub bounds: Interval,
    pub more: bool,
    best: [Option<Candidate>; 2],
    overdue: [Option<Candidate>; 3],
    pub multiple: [bool; 3],
    pub split: bool,
}

impl Cell {
    pub fn from_group(g: &sparse::Selection<'_>) -> Self {
        Self {
            group: g.keys[0],
            bounds: g.bounds,
            more: g.more,
            best: g.best,
            overdue: g.overdue,
            multiple: g.multiple,
            split: g.split,
        }
    }

    pub fn live(self, class: Class) -> bool {
        self.more || self.child(class).is_some()
    }

    pub fn child(self, class: Class) -> Option<Candidate> {
        if class == Fair {
            self.overdue(class)
        } else {
            self.best[class.lane()]
        }
    }

    pub fn overdue(self, class: Class) -> Option<Candidate> {
        self.overdue[class.lane()]
    }
}

pub(in crate::solver::persistent) struct View {
    pub(super) rows: usize,
    pub(super) cols: usize,
    pub(super) cells: FxHashMap<usize, Cell>,
    pub(super) row_upper: Vec<Score>,
    pub(super) col_lower: Vec<Score>,
    blocked: [bool; 2],
    // Weighted gains for the actual revision, independent of the
    // scheduler's current challenger. Each change touches just two sums.
    lower: Vec<u128>,
    complement: Vec<u128>,
    pub(super) pure_lower: u64,
    pub(super) pure_complement: u64,
    pub(super) pressure: Vec<u128>,
    pub(super) covered: Vec<usize>,
    pub(super) positive: Vec<usize>,
    pub(super) col_floor: Vec<u64>,
    upper_changed: bool,
    changed: Vec<usize>,
    lower_changed: bool,
}

impl View {
    pub(in crate::solver::persistent) fn read(store: &mut Store, rev: &Revision) -> Result<Self> {
        Self::filtered(store, rev, |_| true)
    }

    pub(super) fn filtered(
        store: &mut Store,
        rev: &Revision,
        allowed: impl Fn(NodeId) -> bool,
    ) -> Result<Self> {
        let (r, c) = rev.weights();
        arithmetic::total(r)?;
        arithmetic::total(c)?;
        let mut v = Self::empty(r.len(), c.len());
        for key in rev.keys() {
            v.refresh(store, rev, key, &allowed)?;
        }
        Ok(v)
    }

    pub(super) fn empty(rows: usize, cols: usize) -> Self {
        Self {
            rows,
            cols,
            cells: FxHashMap::default(),
            row_upper: vec![Score::ONE; rows],
            col_lower: vec![Score::ZERO; cols],
            blocked: [false; 2],
            lower: vec![0; cols],
            complement: vec![0; rows],
            pure_lower: 0,
            pure_complement: 0,
            pressure: vec![0; cols],
            covered: vec![0; cols],
            positive: vec![0; rows],
            col_floor: vec![0; cols],
            upper_changed: false,
            changed: vec![],
            lower_changed: false,
        }
    }

    pub(super) fn refresh(
        &mut self,
        store: &mut Store,
        rev: &Revision,
        key: u32,
        allowed: impl Fn(NodeId) -> bool,
    ) -> Result<()> {
        let g = rev.inspect_group(store, key, allowed)?;
        for (flag, blocked) in self.blocked.iter_mut().zip(g.blocked) {
            *flag |= blocked;
        }
        let cell = Cell::from_group(&g);
        let (rows, cols) = rev.weights();
        for &k in g.keys {
            let k = k as usize;
            let old = self
                .cells
                .insert(k, cell)
                .map_or(Interval::UNKNOWN, |x| x.bounds);
            let new = cell.bounds;
            if old == new {
                continue;
            }
            if old.intersect(new)? != new {
                return Err(Error::Corrupt("nonmonotone root cell"));
            }
            self.changed.push(k);
            let (i, j) = (k / self.cols, k % self.cols);
            self.col_lower[j] = self.col_lower[j].max(new.lower);
            self.row_upper[i] = self.row_upper[i].min(new.upper);
            let lo = (new.lower.ticks() - old.lower.ticks()) as u128;
            let hi = (old.upper.ticks() - new.upper.ticks()) as u128;
            self.lower_changed |= lo > 0;
            self.upper_changed |= hi > 0;
            if old.lower == Score::ZERO && new.lower > Score::ZERO {
                self.positive[i] += 1;
            }
            if old.upper == Score::ONE && new.upper < Score::ONE {
                self.covered[j] += 1;
            }
            self.lower[j] += lo * rows[i] as u128;
            self.complement[i] += hi * cols[j] as u128;
            self.pressure[j] += hi;
            // A pure guarantee can improve only along the changed axis.
            // Stop immediately at a missing or otherwise binding reply.
            if lo > 0 {
                let mut gain = S;
                for c in 0..self.cols {
                    gain = gain.min(self.at(i * self.cols + c).bounds.lower.ticks());
                    if gain <= self.pure_lower {
                        break;
                    }
                }
                self.pure_lower = self.pure_lower.max(gain);
            }
            if hi > 0 && self.covered[j] == self.rows {
                let mut gain = S;
                for r in 0..self.rows {
                    gain = gain.min(S - self.at(r * self.cols + j).bounds.upper.ticks());
                    if gain <= self.col_floor[j] {
                        break;
                    }
                }
                self.col_floor[j] = gain;
                self.pure_complement = self.pure_complement.max(gain);
            }
        }
        Ok(())
    }

    pub(super) fn mixed_choice(
        &self,
        trail: &Trail,
        outer: &[usize],
        inner: &[usize],
        class: Class,
        weights: &[u64],
    ) -> Option<usize> {
        if class == Fair
            || weights.iter().all(|&w| w == 1)
            || weights.iter().filter(|&&w| w != 0).nth(1).is_none()
        {
            return None;
        }
        let upper = class == Upper;
        // All reply numerators share the same denominator. A cold slice
        // yields to other support cells, with tactical order breaking ties.
        let gains = if upper { &self.complement } else { &self.lower };
        let binding = *gains.iter().min().unwrap();
        let mut best = None;
        let mut can_raise = false;
        for &x in outer.iter().filter(|&&x| weights[x] != 0) {
            for &y in inner.iter() {
                let k = if upper {
                    y * self.cols + x
                } else {
                    x * self.cols + y
                };
                let cell = self.at(k);
                if !cell.live(class) {
                    continue;
                }
                can_raise |= gains[y] == binding;
                let gap = cell.bounds.upper.ticks() - cell.bounds.lower.ticks();
                let impact = u128::from(weights[x]) * u128::from(gap);
                let rank = (trail.penalty(cell.group), gains[y], Reverse(impact));
                if best.is_none_or(|(prev, _)| rank < prev) {
                    best = Some((rank, k));
                }
            }
        }
        // If every binding support cell is exhausted, discover alternatives.
        best.filter(|_| can_raise).map(|(_, k)| k)
    }

    pub(super) fn at(&self, k: usize) -> Cell {
        self.cells.get(&k).copied().unwrap_or(Cell {
            group: k as u32,
            bounds: Interval::UNKNOWN,
            more: true,
            best: [None; 2],
            overdue: [None; 3],
            multiple: [false; 3],
            split: false,
        })
    }
    pub(super) fn blocked(&self, class: Class) -> bool {
        match class {
            Fair => self.blocked.contains(&true),
            _ => self.blocked[class.lane()],
        }
    }

    pub(super) fn spent(&self) -> [bool; 2] {
        [Lower, Upper].map(|class| {
            !self.blocked(class)
                && self.cells.len() == self.rows * self.cols
                && !self.cells.values().any(|c| c.live(class))
        })
    }
    pub(super) fn potential(&self, action: usize, upper: bool) -> u64 {
        if upper {
            S - self.col_lower[action].ticks()
        } else {
            self.row_upper[action].ticks()
        }
    }
    pub(super) fn refuted(&self, row: usize, t: Score) -> bool {
        self.row_upper[row] < t
    }
}

pub(in crate::solver::persistent) struct Root {
    pub(in crate::solver::persistent) rev: Revision,
    pub(super) view: View,
    completion: Option<witness::Completion>,
    #[cfg(test)]
    pub(in crate::solver::persistent) repair_passes: usize,
    pub(super) lower: Option<Security>,
    pub(super) upper: Option<Security>,
}

impl Root {
    pub(in crate::solver::persistent) fn cached<'a>(
        slot: &'a mut Option<Self>,
        store: &mut Store,
    ) -> Result<&'a mut Self> {
        if slot.is_none() {
            let node = store.summary(ROOT)?;
            *slot = Some(Self::load(store, node)?);
        }
        Ok(slot.as_mut().unwrap())
    }

    fn load(store: &mut Store, node: NodeSummary) -> Result<Self> {
        let rev = Revision::load(store, node)?;
        let view = View::read(store, &rev)?;
        store.dirty_root.clear();
        Ok(Self {
            rev,
            view,
            completion: None,
            #[cfg(test)]
            repair_passes: 0,
            lower: None,
            upper: None,
        })
    }

    pub(super) fn sync(&mut self, store: &mut Store) -> Result<()> {
        if store.dirty_root.contains(&u32::MAX) {
            // Legacy links have no coordinate. Refresh in place so visits
            // that only change child ranking still preserve both caches.
            for key in self.rev.keys() {
                self.view.refresh(store, &self.rev, key, |_| true)?;
            }
            store.dirty_root.clear();
        } else if !store.dirty_root.is_empty() {
            let mut keys = std::mem::take(&mut store.dirty_root);
            for k in keys.drain() {
                self.view.refresh(store, &self.rev, k, |_| true)?;
            }
            store.dirty_root = keys;
        }
        if std::mem::take(&mut self.view.lower_changed) {
            self.completion = None;
            self.lower = self.view.security(false, self.rev.weights().0)?;
        }
        if std::mem::take(&mut self.view.upper_changed) {
            self.upper = self.view.security(true, self.rev.weights().1)?;
        }
        Ok(())
    }

    pub(super) fn prepare(&mut self, store: &mut Store, state: &mut Scheduler) -> Result<()> {
        self.sync(store)?;
        let v = &mut self.view;
        for k in std::mem::take(&mut v.changed) {
            if let Some(a) = state.accounts.get_mut(&k) {
                let bounds = v.at(k).bounds;
                if a.seen != bounds {
                    state.rows[k / v.cols].wake();
                    a.seen = bounds;
                    a.cold = 0;
                    a.until = 0;
                    for lane in 0..=SHARED_LANE {
                        if let Some(trail) = state.trails.get_mut(&(k, lane)) {
                            trail.rewind();
                        }
                    }
                }
            }
        }
        let completion = self.completion(state)?;
        if state.best != completion.weights {
            state.best.clone_from(&completion.weights);
        }
        Ok(())
    }

    // Reporting may populate this cache, but only prepare installs the
    // winner. Upper-only changes and visits leave the lower inputs intact.
    pub(super) fn completion(&mut self, state: &Scheduler) -> Result<&witness::Completion> {
        if self
            .completion
            .as_ref()
            .is_none_or(|c| c.target != state.target)
        {
            self.completion = Some(state.repair(&self.view, self.rev.weights().0)?);
            #[cfg(test)]
            {
                self.repair_passes += 1;
            }
        }
        Ok(self.completion.as_ref().unwrap())
    }

    pub(super) fn coverage(&self) -> &Coverage {
        &self.completion.as_ref().unwrap().coverage
    }

    // A scheduled proof is due only as a function of the current evidence
    // and the last certified interval. Accumulate small changes against that
    // interval across checkpoints. Each side measures its own positive gain.
    pub(super) fn improvement(&self, bounds: Interval) -> Option<Class> {
        let floors = [
            self.lower.as_ref().map_or(0, |w| w.floor),
            self.upper.as_ref().map_or(0, |w| w.floor),
        ];
        match security::due(bounds, self.rev.group_count(), floors) {
            [true, _] => Some(Lower),
            [_, true] => Some(Upper),
            _ => None,
        }
    }

    // Manual open_cell/update_witness retain the caller's strategy. Only
    // scheduled work substitutes optimized security proposals.
    pub(super) fn certify(&mut self, store: &mut Store) -> Result<()> {
        self.sync(store)?;
        let bounds = store.summary(ROOT)?.bounds;
        if self.improvement(bounds).is_none() {
            return Ok(());
        }
        let (rows, cols) = self.rev.weights();
        let x = self
            .lower
            .as_ref()
            .filter(|w| w.floor > bounds.lower.ticks())
            .map_or(rows, |w| &w.weights);
        let y = self
            .upper
            .as_ref()
            .filter(|w| w.floor > S - bounds.upper.ticks())
            .map_or(cols, |w| &w.weights);
        if x != rows || y != cols {
            if x != rows {
                if let Some(c) = &mut self.completion {
                    c.consider(&self.view, x)?;
                }
            }
            self.rev.update(x.to_vec(), y.to_vec())?;
            self.rev.save_weights(store)?;
            let (rows, cols) = self.rev.weights();
            self.view.lower.fill(0);
            self.view.complement.fill(0);
            for (&k, c) in &self.view.cells {
                let (i, j) = (k / self.view.cols, k % self.view.cols);
                self.view.lower[j] += rows[i] as u128 * c.bounds.lower.ticks() as u128;
                self.view.complement[i] += cols[j] as u128 * (S - c.bounds.upper.ticks()) as u128;
            }
        }
        self.publish(store)
    }

    // This filter never certifies a bound. Only a possible improvement
    // merits replaying the current immutable witness and its dependencies.
    pub(in crate::solver::persistent) fn publish(&mut self, store: &mut Store) -> Result<()> {
        self.sync(store)?;
        let old = store.summary(ROOT)?.bounds;
        let (rows, cols) = self.rev.weights();
        let mixed = |g: &[u128], w: &[u64]| -> Result<u64> {
            Ok((g.iter().min().unwrap() / arithmetic::total(w)?) as u64)
        };
        let v = &self.view;
        let lower = mixed(&v.lower, rows)?;
        let upper_gain = mixed(&v.complement, cols)?;
        // Manual openings retain the caller's weights. A newly decisive
        // pure action may be outside them, requiring the full proof rule.
        // Scheduled security already competes against every pure action.
        if v.pure_lower > lower.max(old.lower.ticks())
            || v.pure_complement > upper_gain.max(S - old.upper.ticks())
        {
            graph::backup_with_scope(store, ROOT, evidence::Scope::Full)?;
        } else if lower > old.lower.ticks() || upper_gain > S - old.upper.ticks() {
            graph::backup(store, ROOT)?;
        }
        Ok(())
    }
}

#[test]
fn mixed_internal_choice_tracks_binding_support_and_rotates_on_stall() {
    let mut view = View::empty(3, 3);
    view.lower = vec![11, 9, 10];
    view.complement = vec![8, 7, 6];
    let axis = [0, 1, 2];
    for class in [Lower, Repair, Upper] {
        let mut trail = Trail::default();
        trail.push(NodeId(2), false);
        let choose = |path: &Trail, w: &[u64]| view.mixed_choice(path, &axis, &axis, class, w);
        assert_eq!(choose(&trail, &[1, 1, 1]), None);
        assert_eq!(choose(&trail, &[0, 1, 0]), None);
        // Action 0 is first tactically and has no support. The heavier
        // action 2 gets the first slice on the weakest opposing reply.
        let (first, second) = if class == Upper { (8, 7) } else { (7, 4) };
        let weights = [0, 1, 3];
        assert_eq!(choose(&trail, &weights), Some(first));
        trail.select(first as u32);
        for _ in 0..32 {
            trail.preempt();
        }
        assert_eq!(choose(&trail, &weights), Some(second));
    }
}
