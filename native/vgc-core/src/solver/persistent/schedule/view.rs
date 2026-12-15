//! A single working root. Only the current revision and per-coordinate
//! scores are resident. Batch bodies and child summaries remain evictable.
use super::*;
use rustc_hash::FxHashMap;

#[derive(Clone, Copy)]
pub(super) struct Cell {
    pub bounds: Interval,
    pub more: bool,
    pub child: Option<(NodeId, bool)>,
    overdue: Option<(NodeId, bool)>,
    pub multiple: bool,
}

impl Cell {
    pub fn live(self) -> bool {
        self.more || self.child.is_some()
    }

    pub fn select(mut self, fair: bool) -> Self {
        if fair {
            self.child = self.overdue;
        }
        self
    }
}

pub(in crate::solver::persistent) struct View {
    pub(super) rows: usize,
    pub(super) cols: usize,
    pub(super) cells: FxHashMap<usize, Cell>,
    row_upper: Vec<Score>,
    col_lower: Vec<Score>,
    pub(super) blocked: bool,
    // Weighted gains for the actual revision, independent of the
    // scheduler's current challenger. Each change touches just two sums.
    lower: Vec<u128>,
    complement: Vec<u128>,
    pub(super) pure_lower: u64,
    pub(super) pure_complement: u64,
    pub(super) pressure: Vec<u128>,
    changed: Vec<usize>,
    lower_changed: bool,
}

impl View {
    pub(in crate::solver::persistent) fn read(
        store: &mut Store,
        rev: &Revision,
        fair: bool,
    ) -> Result<Self> {
        Self::filtered(store, rev, fair, |_| true)
    }

    pub(super) fn filtered(
        store: &mut Store,
        rev: &Revision,
        fair: bool,
        allowed: impl Fn(NodeId) -> bool,
    ) -> Result<Self> {
        let (r, c) = rev.weights();
        arithmetic::total(r)?;
        arithmetic::total(c)?;
        let mut v = Self {
            rows: r.len(),
            cols: c.len(),
            cells: FxHashMap::default(),
            row_upper: vec![Score::ONE; r.len()],
            col_lower: vec![Score::ZERO; c.len()],
            blocked: false,
            lower: vec![0; c.len()],
            complement: vec![0; r.len()],
            pure_lower: 0,
            pure_complement: 0,
            pressure: vec![0; c.len()],
            changed: vec![],
            lower_changed: false,
        };
        for key in rev.keys() {
            v.refresh(store, rev, key, fair, &allowed)?;
        }
        Ok(v)
    }

    fn refresh(
        &mut self,
        store: &mut Store,
        rev: &Revision,
        key: u32,
        fair: bool,
        allowed: impl Fn(NodeId) -> bool,
    ) -> Result<()> {
        let g = rev.inspect_group(store, key, allowed)?;
        self.blocked |= g.blocked;
        let candidate = |s: NodeSummary| (s.id, s.model.len == 0);
        let cell = Cell {
            bounds: g.bounds,
            more: g.more,
            child: g.best.map(candidate),
            overdue: g.overdue.map(candidate),
            multiple: g.multiple,
        }
        .select(fair);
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
            if hi > 0 {
                let mut gain = S;
                for r in 0..self.rows {
                    gain = gain.min(S - self.at(r * self.cols + j).bounds.upper.ticks());
                    if gain <= self.pure_complement {
                        break;
                    }
                }
                self.pure_complement = self.pure_complement.max(gain);
            }
        }
        Ok(())
    }

    pub(super) fn at(&self, k: usize) -> Cell {
        self.cells.get(&k).copied().unwrap_or(Cell {
            bounds: Interval::UNKNOWN,
            more: true,
            child: None,
            overdue: None,
            multiple: false,
        })
    }
    pub(super) fn live(&self) -> bool {
        self.cells.len() < self.rows * self.cols || self.cells.values().any(|c| c.live())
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
    coverage: Option<(Score, Coverage)>,
    retry_repair: bool,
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
        let view = View::read(store, &rev, false)?;
        store.dirty_root.clear();
        Ok(Self {
            rev,
            view,
            coverage: None,
            retry_repair: false,
        })
    }

    pub(super) fn sync(&mut self, store: &mut Store) -> Result<()> {
        if store.dirty_root.contains(&u32::MAX) {
            self.view = View::read(store, &self.rev, false)?;
            store.dirty_root.clear();
        } else if !store.dirty_root.is_empty() {
            let mut keys = std::mem::take(&mut store.dirty_root);
            for k in keys.drain() {
                self.view.refresh(store, &self.rev, k, false, |_| true)?;
            }
            store.dirty_root = keys;
        }
        if std::mem::take(&mut self.view.lower_changed) {
            self.coverage = None;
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
                    if let Some(trail) = state.trails.get_mut(&k) {
                        trail.rewind();
                    }
                }
            }
        }
        if self.retry_repair
            || self
                .coverage
                .as_ref()
                .is_none_or(|(t, _)| *t != state.target)
        {
            // A bounded repair pass can expose another improvement. Cache
            // only a fixed point so a restart cannot add an extra pass.
            let previous = state.best.clone();
            let c = state.repair(v, self.rev.weights().0)?;
            self.retry_repair = previous != state.best;
            self.coverage = Some((state.target, c));
        }
        Ok(())
    }

    pub(super) fn coverage(&self) -> &Coverage {
        &self.coverage.as_ref().unwrap().1
    }

    pub(super) fn reweight(&mut self, weights: &[u64]) -> Result<()> {
        self.rev
            .update(weights.to_vec(), self.rev.weights().1.to_vec())?;
        self.view.lower.fill(0);
        for (&k, c) in &self.view.cells {
            self.view.lower[k % self.view.cols] +=
                weights[k / self.view.cols] as u128 * c.bounds.lower.ticks() as u128;
        }
        Ok(())
    }

    // This filter never certifies a bound. Only a possible improvement
    // merits freezing a full witness and replaying all its dependencies.
    pub(in crate::solver::persistent) fn publish(&mut self, store: &mut Store) -> Result<()> {
        self.sync(store)?;
        let old = store.summary(ROOT)?.bounds;
        let (rows, cols) = self.rev.weights();
        let mixed = |g: &[u128], w: &[u64]| -> Result<u64> {
            Ok((g.iter().min().unwrap() / arithmetic::total(w)?) as u64)
        };
        let v = &self.view;
        let lo = v.pure_lower.max(mixed(&v.lower, rows)?);
        let hi = S - v.pure_complement.max(mixed(&v.complement, cols)?);
        if lo > old.lower.ticks() || hi < old.upper.ticks() {
            self.rev.save(store)?;
            graph::backup(store, ROOT)?;
        }
        Ok(())
    }
}
