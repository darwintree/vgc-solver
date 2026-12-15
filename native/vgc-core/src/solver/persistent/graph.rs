use super::{
    codec::*,
    sparse::Revision,
    store::{Store, MODEL, PROOF},
    *,
};
use std::path::Path;

/// The canonical region must include the rules/context version. The same
/// region must always yield the same complete action dimensions and facts.
pub trait Game {
    fn expand(&self, region: &Region) -> Result<Expansion>;
    /// Scheduling preference only. Canonical action numbers never change.
    fn action_order(&self, _region: &Region, _side: usize, count: usize) -> Result<Vec<usize>> {
        Ok((0..count).collect())
    }
    /// Reopening the same canonical state and original action pair must
    /// reproduce the same cursor bytes and ordering of disjoint outcomes.
    fn open_cell(&self, _region: &Region, _row: usize, _col: usize) -> Result<Chance> {
        Err(Error::Invalid("no chance cursor"))
    }
    fn materialize(
        &self,
        _region: &Region,
        _cursor: &[u8],
        _start: u64,
        _count: usize,
    ) -> Result<Vec<Outcome>> {
        Err(Error::Invalid("no chance cursor"))
    }
}

pub struct Outcome {
    pub probability_lower: Score,
    /// Exact child, or the lower corner of a certified monotone box.
    pub successor: Region,
    /// A distinct upper endpoint shares the same event and probability.
    /// Only sparse games can supply boxes.
    pub upper_successor: Option<Region>,
}

pub enum Expansion {
    Terminal(Score),
    /// Initialize only the legal action axes. A later unit opens one group.
    Sparse {
        n_rows: usize,
        n_cols: usize,
    },
    /// One integer candidate per side. Lengths define the action dimensions.
    /// Cells are row-major. An empty cell has completely unknown payoff.
    Matrix {
        rows: Vec<u64>,
        cols: Vec<u64>,
        cells: Vec<Vec<Outcome>>,
    },
}

/// Dense v1 models remain valid for small synthetic games.
pub(super) fn expand(store: &mut Store, id: NodeId, expansion: Expansion) -> Result<()> {
    let mut e = Encoder::default();
    match expansion {
        Expansion::Sparse { n_rows, n_cols } => {
            return Revision::initialize(store, id, n_rows, n_cols)
        }
        Expansion::Terminal(score) => {
            e.u32(0);
            e.u64(score.ticks());
        }
        Expansion::Matrix { rows, cols, cells } => {
            if rows.is_empty()
                || cols.is_empty()
                || rows.len().checked_mul(cols.len()) != Some(cells.len())
            {
                return Err(Error::Invalid("action dimensions"));
            }
            e.u32(1);
            e.u64(store.reserve_cells(cells.len())?.0);
            for weights in [rows, cols] {
                e.count(weights.len())?;
                for weight in weights {
                    e.u64(weight);
                }
            }
            e.count(cells.len())?;
            for outcomes in cells {
                e.count(outcomes.len())?;
                for outcome in outcomes {
                    if outcome.upper_successor.is_some() {
                        return Err(Error::Invalid("directional outcome in dense matrix"));
                    }
                    let child = store.intern(&outcome.successor)?;
                    if store.directed && store.summary(child)?.model.len == 0 {
                        store.enqueue(child)?;
                    }
                    store.link(child, id, None)?;
                    e.u64(outcome.probability_lower.ticks());
                    e.u64(child.0);
                }
            }
        }
    }
    // Self-edges can change the summary during expansion.
    let mut s = store.summary(id)?;
    s.model = store.append(MODEL, &e.0)?;
    store.save(s)
}

fn weights(d: &mut Decoder<'_>) -> Result<Vec<u64>> {
    (0..d.count(8)?).map(|_| d.u64()).collect()
}

/// The same rule is replayed with immutable proof references in the auditor
/// and with current child snapshots in the producer.
pub(super) fn derive(
    store: &mut Store,
    node: NodeSummary,
    scope: evidence::Scope,
    mut child: impl FnMut(&mut Store, NodeId) -> Result<Interval>,
) -> Result<Interval> {
    if node.n_rows != 0 {
        return Revision::load(store, node)?.derive(store, scope, child);
    }
    let model = store.payload(MODEL, node.model)?;
    let mut d = Decoder(&model);
    let result = match d.u32()? {
        0 => {
            let score = d.score()?;
            Interval::new(score, score)?
        }
        1 => {
            let first = CellId(d.u64()?);
            let rows = weights(&mut d)?;
            let cols = weights(&mut d)?;
            let n = d.count(4)?;
            if first.0 == 0 || n == 0 || rows.len().checked_mul(cols.len()) != Some(n) {
                return Err(Error::Corrupt("cell dimensions"));
            }
            let mut matrix = Vec::with_capacity(n);
            let mut outcomes = Vec::new();
            for _ in 0..n {
                outcomes.clear();
                for _ in 0..d.count(16)? {
                    outcomes.push((d.score()?, child(store, NodeId(d.u64()?))?));
                }
                matrix.push(cell_backup(outcomes.iter().copied())?);
            }
            let mixed = verify_strategy(&matrix, &rows, &cols)?;
            let lower = matrix
                .chunks_exact(cols.len())
                .map(|row| row.iter().map(|b| b.lower).min().unwrap())
                .max()
                .unwrap();
            let upper = (0..cols.len())
                .map(|j| {
                    matrix[j..]
                        .iter()
                        .step_by(cols.len())
                        .map(|b| b.upper)
                        .max()
                        .unwrap()
                })
                .min()
                .unwrap();
            mixed.intersect(Interval::new(lower, upper)?)?
        }
        _ => return Err(Error::Corrupt("model type")),
    };
    d.end()?;
    Ok(result)
}

impl NodeSummary {
    pub fn witness(&self) -> Option<WitnessId> {
        (self.model.len != 0).then(|| WitnessId(self.model.offset + 1))
    }
}

pub(super) fn backup(store: &mut Store, id: NodeId) -> Result<()> {
    backup_with_scope(store, id, evidence::Scope::Support)
}

pub(super) fn backup_with_scope(
    store: &mut Store,
    id: NodeId,
    scope: evidence::Scope,
) -> Result<()> {
    let mut s = store.summary(id)?;
    let mut dependencies = evidence::Dependencies::default();
    let mut dense = Encoder::default();
    let bounds = derive(store, s, scope, |store, child| {
        let snapshot = store.summary(child)?;
        if s.n_rows != 0 {
            dependencies.push(snapshot.proof)?;
        } else {
            dense.u64(snapshot.proof.0);
        }
        Ok(snapshot.bounds)
    })?;
    let tighter = s.bounds.intersect(bounds)?;
    if tighter == s.bounds {
        return Ok(());
    }
    if s.n_rows == 0 && tighter != bounds {
        return Err(Error::Corrupt("nonmonotone derivation"));
    }

    let mut e = Encoder::default();
    e.u64(id.0);
    e.u64(store.generation().0);
    e.u64(s.witness().unwrap().0);
    e.bounds(tighter);
    // A replacement strategy can improve just one side. Preserve the other
    // endpoint by citing the earlier certificate, never the mutable summary.
    if s.n_rows != 0 {
        e.u64(if tighter == bounds { 0 } else { s.proof.0 });
        dependencies.publish(store, &mut e, scope)?;
    } else {
        e.0.extend(dense.0);
    }
    s.proof = ProofId(store.append(PROOF, &e.0)?.offset + 1);
    s.bounds = tighter;
    store.save(s)?;
    store.wake(s.parents)
}

/// In addition to the store cache budget, retain one sparse root and its
/// scheduler, proportional to the legal axes and opened coordinates.
/// Transient work is one expansion and scratch proportional to a single
/// model, independent of graph size. The v1 frame limit is 16 MiB.
pub struct PersistentGraph {
    pub(super) store: Store,
    pub(super) scheduler: schedule::Scheduler,
    pub(super) root: Option<schedule::Root>,
    failed: bool,
}

impl PersistentGraph {
    pub const ROOT: NodeId = NodeId(1);

    pub fn open(path: impl AsRef<Path>, root: Region, cache_bytes: usize) -> Result<Self> {
        let mut store = Store::open(path.as_ref(), cache_bytes)?;
        if store.nodes() == 0 {
            store.intern(&root)?;
            store.checkpoint()?;
        } else if store.region(Self::ROOT)? != root {
            return Err(Error::Invalid("root mismatch"));
        }
        Self::from_store(store)
    }

    fn from_store(mut store: Store) -> Result<Self> {
        store.directed = store.summary(Self::ROOT)?.n_rows != 0;
        let scheduler = schedule::Scheduler::restore(&mut store)?;
        Ok(Self {
            store,
            root: None,
            failed: false,
            scheduler,
        })
    }

    pub(super) fn resume(path: &Path, cache_bytes: usize) -> Result<Self> {
        let store = Store::open(path, cache_bytes)?;
        if store.nodes() == 0 {
            return Err(Error::Invalid("missing root"));
        }
        Self::from_store(store)
    }

    /// Read-only inspection needs no live simulator.
    pub fn inspect(
        path: impl AsRef<Path>,
        cache_bytes: usize,
    ) -> Result<(Generation, u64, NodeSummary, usize)> {
        let mut store = Store::snapshot(path.as_ref(), cache_bytes)?;
        let root = store.summary(Self::ROOT)?;
        let groups = if root.n_rows == 0 {
            0
        } else {
            Revision::load(&mut store, root)?.group_count()
        };
        Ok((store.generation(), store.nodes(), root, groups))
    }

    pub fn cell_info(&mut self, id: NodeId, row: usize, col: usize) -> Result<Option<CellInfo>> {
        if id == Self::ROOT {
            return schedule::Root::cached(&mut self.root, &mut self.store)?
                .rev
                .info(row, col);
        }
        let node = self.store.summary(id)?;
        Revision::load(&mut self.store, node)?.info(row, col)
    }

    /// Open a particular coordinate or advance its shared cursor by a batch.
    pub fn open_cell(
        &mut self,
        game: &impl Game,
        id: NodeId,
        row: usize,
        col: usize,
        batch: usize,
    ) -> Result<CellInfo> {
        self.writable()?;
        let node = self.store.summary(id)?;
        self.failed = true;
        self.store.tick();
        let info = if id == Self::ROOT {
            let root = schedule::Root::cached(&mut self.root, &mut self.store)?;
            let info = root.rev.widen(&mut self.store, game, row, col, batch)?;
            root.publish(&mut self.store)?;
            info
        } else {
            let mut rev = Revision::load(&mut self.store, node)?;
            let info = rev.widen(&mut self.store, game, row, col, batch)?;
            backup(&mut self.store, id)?;
            info
        };
        self.failed = false;
        Ok(info)
    }

    pub fn update_witness(&mut self, id: NodeId, rows: Vec<u64>, cols: Vec<u64>) -> Result<()> {
        self.writable()?;
        let node = self.store.summary(id)?;
        let mut rev = Revision::load(&mut self.store, node)?;
        rev.update(rows, cols)?;
        if id == Self::ROOT {
            self.root = None;
        }
        self.failed = true;
        self.store.tick();
        rev.save_weights(&mut self.store)?;
        backup(&mut self.store, id)?;
        self.failed = false;
        Ok(())
    }

    pub fn set_target(&mut self, target: Score) -> Result<()> {
        self.scheduler.set_target(target)
    }

    pub fn generation(&self) -> Generation {
        self.store.generation()
    }
    pub fn node_count(&self) -> u64 {
        self.store.nodes()
    }
    pub fn cache_stats(&self) -> CacheStats {
        self.store.stats()
    }
    pub fn summary(&mut self, id: NodeId) -> Result<NodeSummary> {
        self.store.summary(id)
    }
    pub fn region(&mut self, id: NodeId) -> Result<Region> {
        self.store.region(id)
    }

    fn writable(&self) -> Result<()> {
        if self.failed {
            return Err(Error::Invalid("reopen after failed transaction"));
        }
        Ok(())
    }

    /// Returns the actual number of work units performed. An empty frontier
    /// need not imply convergence, particularly for cyclic games.
    pub fn advance(&mut self, game: &impl Game, units: u64) -> Result<u64> {
        self.writable()?;
        self.failed = true;
        let mut count = 0;
        while count < units {
            if self.store.directed {
                let root = schedule::Root::cached(&mut self.root, &mut self.store)?;
                if !self.scheduler.step(&mut self.store, game, root)? {
                    break;
                }
                count += 1;
                continue;
            }
            let Some(id) = self.store.pop()? else {
                break;
            };
            let node = self.store.summary(id)?;
            if node.model.len == 0 {
                let expansion = game.expand(&self.store.region(id)?)?;
                if id == Self::ROOT && matches!(&expansion, Expansion::Sparse { .. }) {
                    self.store.directed = true;
                }
                expand(&mut self.store, id, expansion)?;
                if self.store.directed {
                    self.scheduler.initialize(&mut self.store, game)?;
                }
            } else if node.n_rows != 0 && node.bounds.lower != node.bounds.upper {
                let mut rev = Revision::load(&mut self.store, node)?;
                if let Some((r, c)) = rev.next() {
                    rev.widen(&mut self.store, game, r, c, 16)?;
                    if rev.next().is_some() {
                        self.store.enqueue(id)?;
                    }
                }
            }
            backup(&mut self.store, id)?;
            count += 1;
        }
        self.failed = false;
        Ok(count)
    }

    pub fn checkpoint(&mut self) -> Result<()> {
        self.writable()?;
        self.failed = true;
        self.scheduler.save(&mut self.store)?;
        self.store.checkpoint()?;
        self.failed = false;
        Ok(())
    }
}
