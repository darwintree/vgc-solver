use super::*;
use std::{fs, path::Path};

#[derive(Debug)]
pub struct Progress {
    pub generation: Generation,
    pub nodes: u64,
    pub opened_groups: u64,
    pub root: NodeSummary,
    pub target: Score,
    pub weights: Vec<u64>,
    pub coverage: Coverage,
    pub upper_covered: usize,
    actions: Actions,
    pub max_depth: u64,
    pub charged: [u64; 4],
    pub elapsed_ms: u64,
    pub evictions: u64,
    pub misses: u64,
    pub disk_written_bytes: u64,
    pub audit: Audit,
}

#[derive(Debug, Clone)]
struct Row {
    index: usize,
    min_l: Score,
    min_u: Score,
    positive: usize,
    open: usize,
}

#[derive(Debug, Clone)]
struct Column {
    index: usize,
    max_u: Score,
    covered: usize,
    open: usize,
}

#[derive(Debug, Default)]
struct Actions {
    rows: Vec<Row>,
    cols: Vec<Column>,
}

impl Actions {
    fn read(v: &View) -> Self {
        let mut rows: Vec<_> = (0..v.rows)
            .map(|index| Row {
                index,
                min_l: Score::ONE,
                min_u: Score::ONE,
                positive: 0,
                open: 0,
            })
            .collect();
        let mut cols: Vec<_> = (0..v.cols)
            .map(|index| Column {
                index,
                max_u: Score::ZERO,
                covered: 0,
                open: 0,
            })
            .collect();
        // The view has one entry per legal coordinate, including aliases.
        // Missing cells force minL to zero and maxU to one.
        for (&k, cell) in &v.cells {
            let b = cell.bounds;
            let row = &mut rows[k / v.cols];
            row.min_l = row.min_l.min(b.lower);
            row.min_u = row.min_u.min(b.upper);
            row.positive += usize::from(b.lower > Score::ZERO);
            row.open += 1;
            let col = &mut cols[k % v.cols];
            col.max_u = col.max_u.max(b.upper);
            col.covered += usize::from(b.upper < Score::ONE);
            col.open += 1;
        }
        for r in &mut rows {
            if r.open < v.cols {
                r.min_l = Score::ZERO;
            }
        }
        for c in &mut cols {
            if c.open < v.rows {
                c.max_u = Score::ONE;
            }
        }
        rows.sort_unstable_by_key(|r| (Reverse((r.min_l, r.positive, r.min_u, r.open)), r.index));
        cols.sort_unstable_by_key(|c| (c.max_u, Reverse((c.covered, c.open)), c.index));
        rows.truncate(10);
        cols.truncate(10);
        Self { rows, cols }
    }
}

fn percent(n: u128, d: u128, up: bool) -> String {
    let v = if d == 0 {
        0
    } else if up {
        (n * 1_000_000).div_ceil(d)
    } else {
        n * 1_000_000 / d
    };
    format!("{}.{:04}%", v / 10_000, v % 10_000)
}

impl Progress {
    fn read(store: &mut Store, state: &Scheduler, cache: &mut Option<Root>) -> Result<Self> {
        // Capture search counters before the dashboard reads cold evidence.
        let [evictions, misses] = state.counters(store);
        let root = store.summary(ROOT)?;
        let mut weights = Vec::new();
        let mut actions = Actions::default();
        let coverage = if root.n_rows != 0 {
            let live = Root::cached(cache, store)?;
            live.sync(store)?;
            actions = Actions::read(&live.view);
            if state.order.is_empty() {
                weights = live.rev.weights().0.to_vec();
                live.view.coverage(&weights, state.target)?
            } else {
                let completion = live.completion(state)?;
                weights = completion.weights.clone();
                completion.coverage.clone()
            }
        } else {
            Coverage::new(vec![], state.target)
        };
        let audit = verify::audit_store(store, ROOT)?;
        Ok(Self {
            generation: store.generation(),
            root,
            nodes: store.nodes(),
            opened_groups: store.groups(),
            target: state.target,
            coverage,
            upper_covered: actions.cols.first().map_or(0, |c| c.covered),
            actions,
            weights,
            elapsed_ms: state.elapsed_ms,
            evictions,
            misses,
            charged: state.charged,
            max_depth: state.max_depth,
            disk_written_bytes: store.stats().disk_written_bytes,
            audit,
        })
    }

    pub fn inspect(path: impl AsRef<Path>, bytes: usize) -> Result<Self> {
        let mut store = Store::snapshot(path.as_ref(), bytes)?;
        let state = Scheduler::restore(&mut store)?;
        let mut progress = Self::read(&mut store, &state, &mut None)?;
        [progress.evictions, progress.misses] = state.cache;
        Ok(progress)
    }

    // Resolve every hop and the final matrix in one committed snapshot.
    // The header reports the published proof, even when more recent cell
    // evidence has not yet been backed up to this node.
    pub(in crate::solver::persistent) fn inspect_quick(
        path: impl AsRef<Path>,
        bytes: usize,
        steps: &[(usize, usize, u64, usize)],
        cells: bool,
        events: Option<(usize, usize, usize)>,
    ) -> Result<String> {
        let mut store = Store::snapshot(path.as_ref(), bytes)?;
        let mut node = store.summary(ROOT)?;
        for &(r, c, event, side) in steps {
            if node.n_rows == 0 {
                return Err(Error::Invalid("path node has no stored matrix"));
            }
            let rev = Revision::load(&mut store, node)?;
            let child = rev.event_corner(&mut store, r, c, event, side)?;
            node = store.summary(child)?;
        }
        let mut out = format!(
            "node={} rows={} cols={} lower={} upper={} scale={} proof={} audit=pending",
            node.id.0,
            node.n_rows,
            node.n_cols,
            node.bounds.lower.ticks(),
            node.bounds.upper.ticks(),
            S,
            node.proof.0
        );
        if cells && node.n_rows != 0 {
            out.push('\n');
            Self::write_cells(&mut store, node, &mut out)?;
        }
        if let Some((r, c, side)) = events {
            use std::fmt::Write;
            if node.n_rows == 0 {
                return Err(Error::Invalid("event node has no stored matrix"));
            }
            let rev = Revision::load(&mut store, node)?;
            let draws = rev.stored_events(&mut store, r, c, side, 4096)?;
            for (i, (id, p)) in draws.into_iter().enumerate() {
                let child = store.summary(id)?;
                write!(
                    out,
                    "\nevent {i} {} {} {} {} {} {} {}",
                    p.ticks(),
                    id.0,
                    child.n_rows,
                    child.n_cols,
                    child.bounds.lower.ticks(),
                    child.bounds.upper.ticks(),
                    child.visits
                )
                .unwrap();
            }
        }
        Ok(out)
    }

    /// Integer root evidence for an independent evaluation of a proposed
    /// strategy. Unopened coordinates retain [0, S] and are not printed.
    pub fn cell_lines(path: impl AsRef<Path>, bytes: usize) -> Result<String> {
        let mut store = Store::snapshot(path.as_ref(), bytes)?;
        let node = store.summary(ROOT)?;
        let mut out = String::new();
        Self::write_cells(&mut store, node, &mut out)?;
        Ok(out)
    }

    fn write_cells(store: &mut Store, node: NodeSummary, out: &mut String) -> Result<()> {
        use std::fmt::Write;
        // Work counters are indexed by root coordinates only. Keep both
        // fields zero for descendants so every cell has the same layout.
        let state = if node.id == ROOT {
            Some(Scheduler::restore(store)?)
        } else {
            None
        };
        let rev = Revision::load(store, node)?;
        let view = View::read(store, &rev)?;
        let (x, y) = rev.weights();
        write!(out, "rows={x:?}\ncols={y:?}").unwrap();
        let mut keys: Vec<_> = view.cells.keys().copied().collect();
        keys.sort_unstable();
        for k in keys {
            let (i, j) = (k / y.len(), k % y.len());
            let b = view.at(k).bounds;
            let g = rev
                .info(i, j)?
                .ok_or(Error::Corrupt("missing cell group"))?;
            let a = state.as_ref().map(|s| s.account(k)).unwrap_or_default();
            write!(
                out,
                "\ncell {i} {j} {} {} {} {} {} {} {} {}",
                b.lower.ticks(),
                b.upper.ticks(),
                g.materialized,
                g.total,
                g.mass.ticks(),
                a.units,
                a.by_class[Upper as usize],
                g.id.0
            )
            .unwrap();
        }
        Ok(())
    }

    pub fn action_lines(&self) -> String {
        let pct = |s: Score, up| percent(s.ticks() as u128, S as u128, up);
        let mut lines = Vec::new();
        for r in &self.actions.rows {
            lines.push(format!(
                "P1 row={} minL={} minU={} pos_cols={}/{} open_cols={}",
                r.index,
                pct(r.min_l, false),
                pct(r.min_u, true),
                r.positive,
                self.root.n_cols,
                r.open
            ));
        }
        for c in &self.actions.cols {
            lines.push(format!(
                "P2 col={} maxU={} lt100_rows={}/{} open_rows={}",
                c.index,
                pct(c.max_u, true),
                c.covered,
                self.root.n_rows,
                c.open
            ));
        }
        lines.join("\n")
    }

    pub fn line(&self, path: impl AsRef<Path>) -> Result<String> {
        let mut disk = 0u64;
        for entry in fs::read_dir(path)? {
            let metadata = entry?.metadata()?;
            if metadata.is_file() {
                disk += metadata.len();
            }
        }
        let b = self.root.bounds;
        let lo = percent(b.lower.ticks() as u128, S as u128, false);
        let hi = percent(b.upper.ticks() as u128, S as u128, true);
        let target = percent(self.target.ticks() as u128, S as u128, false);
        let cols = self.root.n_cols;
        let denom = cols as u128 * self.target.ticks() as u128;
        let completion = percent(denom - self.coverage.deficit, denom, false);
        Ok(format!(concat!("elapsed_s={:.3} units={} full=[{}, {}] target={} ",
            "positive_replies={}/{} target_replies={}/{} completion={} best_deficit={} upper_covered={}/{} ",
            "nodes={} rows={} cols={} opened_groups={} max_depth={} cache_evictions={} cache_misses={} disk_mib={:.3} disk_written_mib={:.3} ",
            "lower={} upper={} scale={} proof={} proofs_checked={} anomalies={} strategy_trees={}"),
            self.elapsed_ms as f64/1000.,self.generation.0,lo,hi,target,self.coverage.positive,cols,
            self.coverage.reached,cols,completion,self.coverage.deficit,self.upper_covered,self.root.n_rows,self.nodes,self.root.n_rows,cols,self.opened_groups,self.max_depth,
            self.evictions,self.misses,disk as f64/1048576.,self.disk_written_bytes as f64/1048576.,b.lower.ticks(),b.upper.ticks(),S,self.root.proof.0,self.audit.proofs_checked,self.audit.anomalies,self.audit.strategy_trees))
    }
}

impl PersistentGraph {
    pub(in crate::solver::persistent) fn quick_status(&mut self) -> Result<String> {
        let root = self.store.summary(ROOT)?;
        let b = root.bounds;
        Ok(format!(
            "elapsed_s={:.3} units={} full=[{}, {}] nodes={} opened_groups={} disk_mib={:.3} lower={} upper={} scale={} proof={} audit=pending",
            self.scheduler.elapsed_ms as f64 / 1000., self.generation().0,
            percent(b.lower.ticks() as u128,S as u128,false),
            percent(b.upper.ticks() as u128,S as u128,true),
            self.node_count(), self.store.groups(), self.store.disk_bytes() as f64 / 1048576.,
            b.lower.ticks(), b.upper.ticks(), S, root.proof.0
        ))
    }

    pub fn progress(&mut self) -> Result<Progress> {
        Progress::read(&mut self.store, &self.scheduler, &mut self.root)
    }

    pub fn coverage(&mut self, weights: &[u64], target: Score) -> Result<Coverage> {
        let root = Root::cached(&mut self.root, &mut self.store)?;
        root.sync(&mut self.store)?;
        root.view.coverage(weights, target)
    }

    pub fn hypothesis(&self, row: usize) -> Option<Hypothesis> {
        self.scheduler.rows.get(row).copied()
    }

    pub fn obligation(&mut self, row: usize, col: usize) -> Result<Account> {
        let s = self.store.summary(ROOT)?;
        if row >= s.n_rows as usize || col >= s.n_cols as usize {
            return Err(Error::Invalid("obligation"));
        }
        Ok(self.scheduler.account(row * s.n_cols as usize + col))
    }

    pub fn refuted_rows(&mut self) -> Result<Vec<usize>> {
        let root = Root::cached(&mut self.root, &mut self.store)?;
        root.sync(&mut self.store)?;
        let v = &root.view;
        Ok((0..v.rows)
            .filter(|&r| v.refuted(r, self.scheduler.target))
            .collect())
    }
}
