//! Test a proposed action at a family of second- and third-turn states. The plan is
//! transient. It can only open ordinary cells and request existing proof
//! operations. Even a misidentified position must pass every reply check.
use super::{
    graph::{backup, backup_with_scope, expand},
    sparse::Revision,
    store::Store,
    *,
};
use rustc_hash::FxHashMap;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashSet, VecDeque},
};

const ROOT: NodeId = PersistentGraph::ROOT;
const ROOT_PREFIX: usize = 256;
const MAX_STORED_PREFIX: usize = 4096;
const REPLY_PREFIX: usize = 34;
const OPEN_BATCH: usize = 64;
const MAX_DECISIONS: usize = 8192;
const MAX_FOLLOW_HINTS: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Lower,
    Upper,
}

impl Direction {
    // The same transpose maps (rows, cols) to (choices, replies) and
    // (choice, reply) back to the original matrix coordinates.
    fn orient(self, a: usize, b: usize) -> (usize, usize) {
        match self {
            Self::Lower => (a, b),
            Self::Upper => (b, a),
        }
    }

    fn side(self) -> usize {
        usize::from(self == Self::Upper)
    }
}

enum Task {
    Try(NodeId, usize),
    Batch(Box<Batch>),
    Publish(NodeId),
}

struct Refinement {
    prefix: usize,
    // Shared by all matched states and hints for this invocation.
    leaves: HashSet<NodeId>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Job {
    Open(usize),
    Visit(NodeId),
    Follow(NodeId, (usize, usize), u64),
}

// The same position can be reached by several draws. Combine their mass
// only for scheduling. The stored cursor and the verifier keep each draw.
fn priorities(store: &mut Store, events: Vec<(NodeId, Score)>) -> Result<Vec<(u64, NodeId)>> {
    let mut mass = FxHashMap::<NodeId, u64>::default();
    for (id, p) in events {
        *mass.entry(id).or_default() += p.ticks();
    }
    let mut ranked = Vec::with_capacity(mass.len());
    for (id, p) in mass {
        let node = store.summary(id)?;
        let width = node.bounds.upper.ticks() - node.bounds.lower.ticks();
        if width != 0 {
            let impact = Score::new(p)?.mul_down(Score::new(width)?).ticks();
            ranked.push((S - impact / node.visits.saturating_add(1), id));
        }
    }
    ranked.sort_unstable();
    Ok(ranked)
}

// Open a batch for every reply, then visit its uncertain outcomes in
// descending impact order. Defer nested plans until all replies have
// had a chance to provide an inexpensive tactical proof.
struct Batch {
    id: NodeId,
    slot: usize,
    jobs: BinaryHeap<Reverse<(usize, u64, Job)>>,
    cells: HashSet<CellId>,
    branches: HashSet<NodeId>,
}

impl Batch {
    fn new(id: NodeId, slot: usize, replies: usize) -> Self {
        Self {
            id,
            slot,
            jobs: (0..replies)
                .map(|r| Reverse((0, 0, Job::Open(r))))
                .collect(),
            cells: HashSet::new(),
            branches: HashSet::new(),
        }
    }
}

pub(super) struct Plan {
    direction: Direction,
    root: (usize, usize),
    route: Vec<(usize, usize, u64, usize)>,
    // Slot zero is the second-turn action. Further slots are third-turn hints.
    hints: Vec<[usize; 3]>,
    ready: bool,
    todo: VecDeque<Task>,
    seen: HashSet<(NodeId, usize)>,
    refinement: Option<Refinement>,
}

fn fields<const N: usize>(part: &str) -> Option<[usize; N]> {
    part.split(',')
        .map(str::parse::<usize>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()?
        .try_into()
        .ok()
}

impl Plan {
    pub fn parse(direction: Direction, value: &str) -> Result<Self> {
        let bad = || match direction {
            Direction::Lower => Error::Invalid("--lower-plan R,C,M,N,I"),
            Direction::Upper => Error::Invalid("--upper-plan R,C,M,N,J"),
        };
        let valid = |m, n, choice| {
            let (choices, replies) = direction.orient(m, n);
            (1..=128).contains(&replies) && choice < choices
        };
        let mut parts = value.split(':');
        let [r, c, m, n, choice] = parts.next().and_then(fields::<5>).ok_or_else(bad)?;
        if !valid(m, n, choice) {
            return Err(bad());
        }
        let mut hints = vec![[m, n, choice]];
        for (k, part) in parts.enumerate() {
            let [m, n, choice] = fields::<3>(part).ok_or_else(bad)?;
            if k >= MAX_FOLLOW_HINTS || !valid(m, n, choice) {
                return Err(bad());
            }
            hints.push([m, n, choice]);
        }
        Ok(Self {
            direction,
            root: (r, c),
            route: vec![],
            hints,
            ready: false,
            todo: VecDeque::new(),
            seen: HashSet::new(),
            refinement: None,
        })
    }

    pub fn set_route(&mut self, route: Vec<(usize, usize, u64, usize)>) -> Result<()> {
        if route.len() > 16 || route.iter().any(|hop| hop.3 != self.direction.side()) {
            return Err(Error::Invalid(
                "expected at most 16 hops on the plan's side",
            ));
        }
        self.route = route;
        Ok(())
    }

    pub fn refine(&mut self, prefix: usize) -> Result<()> {
        if !(1..=1024).contains(&prefix) {
            return Err(Error::Invalid("--refine-plan requires 1..1024 events"));
        }
        self.refinement = Some(Refinement {
            prefix,
            leaves: HashSet::new(),
        });
        Ok(())
    }

    fn publish_node(&self, store: &mut Store, id: NodeId) -> Result<()> {
        store.tick();
        let node = store.summary(id)?;
        let mut rev = Revision::load(store, node)?;
        let upper = self.direction == Direction::Upper;
        schedule::propose_mixture(store, &mut rev, node, upper)?;
        backup_with_scope(store, id, evidence::Scope::Full)
    }

    // Publish markers delimit the active path, deepest first. A timed or
    // interrupted slice can replay it without executing pending searches.
    pub fn publish_pending(&self, graph: &mut PersistentGraph) -> Result<()> {
        if self.ready && (self.refinement.is_some() || !self.route.is_empty()) {
            let store = &mut graph.store;
            for task in &self.todo {
                if let Task::Publish(id) = task {
                    self.publish_node(store, *id)?;
                }
            }
            store.tick();
            schedule::Root::cached(&mut graph.root, store)?.publish(store)?;
        }
        Ok(())
    }

    fn follow(&mut self, child: NodeId, dims: (usize, usize), visits: u64) {
        let mut slots: Vec<_> = (1..self.hints.len())
            .filter(|&k| (self.hints[k][0], self.hints[k][1]) == dims)
            .collect();
        // Rotate the first hint across short slices. Ordinary plans pass
        // zero and retain the original hint order.
        if slots.len() > 1 {
            let start = visits as usize % slots.len();
            slots.rotate_left(start);
        }
        for k in slots.into_iter().rev() {
            self.todo.push_front(Task::Try(child, k));
        }
    }

    pub fn step(&mut self, graph: &mut PersistentGraph, game: &impl Game) -> Result<bool> {
        let side = self.direction.side();
        if !self.ready {
            let (r, c) = self.root;
            let mut base = ROOT;
            let mut ancestors = vec![];
            for &(row, col, event, corner) in &self.route {
                let node = graph.store.summary(base)?;
                if node.n_rows == 0 {
                    return Err(Error::Invalid("plan path needs stored matrices"));
                }
                let rev = Revision::load(&mut graph.store, node)?;
                base = rev.event_corner(&mut graph.store, row, col, event, corner)?;
                if base == ROOT || ancestors.contains(&base) {
                    return Err(Error::Invalid("plan path revisits a node"));
                }
                ancestors.push(base);
            }
            if graph.store.summary(base)?.n_rows == 0 {
                return Err(Error::Invalid("plan needs a stored decision"));
            }
            let remaining = missing_prefix(graph.cell_info(base, r, c)?, ROOT_PREFIX);
            if remaining > 0 {
                graph.open_cell(game, base, r, c, remaining)?;
            }
            // Refinement ranks existing draws by mass. A previous sweep may
            // already have reached likely outcomes late in the cursor order.
            // Read those too, without requesting any additional draws.
            let limit = if self.refinement.is_some() {
                MAX_STORED_PREFIX
            } else {
                ROOT_PREFIX
            };
            let children = if base == ROOT {
                schedule::Root::cached(&mut graph.root, &mut graph.store)?
                    .rev
                    .corner_events(&mut graph.store, r, c, side, limit)?
            } else {
                let node = graph.store.summary(base)?;
                Revision::load(&mut graph.store, node)?.corner_events(
                    &mut graph.store,
                    r,
                    c,
                    side,
                    limit,
                )?
            };
            if self.refinement.is_some() {
                let ranked = priorities(&mut graph.store, children)?;
                self.todo
                    .extend(ranked.into_iter().map(|(_, id)| Task::Try(id, 0)));
            } else {
                self.todo
                    .extend(children.into_iter().map(|(id, _)| Task::Try(id, 0)));
            }
            // Recompute each parent from all replies. Nothing on the
            // selected path can be credited with unit probability.
            self.todo
                .extend(ancestors.into_iter().rev().map(Task::Publish));
            self.ready = true;
            return Ok(true);
        }
        let store = &mut graph.store;
        let Some(task) = self.todo.pop_front() else {
            // The reverse queue may still contain earlier generations.
            // Replay the current root weights before normal search resumes.
            store.tick();
            schedule::Root::cached(&mut graph.root, store)?.publish(store)?;
            return Ok(false);
        };
        let (id, slot) = match task {
            Task::Batch(batch) => {
                self.step_batch(store, game, batch)?;
                return Ok(true);
            }
            Task::Publish(id) => {
                self.publish_node(store, id)?;
                return Ok(true);
            }
            Task::Try(id, slot) => (id, slot),
        };
        if id == ROOT || self.seen.len() >= MAX_DECISIONS || !self.seen.insert((id, slot)) {
            return Ok(true);
        }
        let [m, n, choice] = self.hints[slot];
        let node = store.summary(id)?;
        if node.bounds.upper == node.bounds.lower {
            return Ok(true);
        }
        if node.model.len == 0 {
            let model = game.expand(&store.region(id)?)?;
            if !matches!(model, Expansion::Sparse { n_rows, n_cols } if (n_rows, n_cols) == (m, n))
            {
                return Ok(true);
            }
            store.tick();
            expand(store, id, model)?;
        } else if (node.n_rows as usize, node.n_cols as usize) != (m, n) {
            return Ok(true);
        }
        let node = store.summary(id)?;
        self.todo.push_front(Task::Publish(id));
        let (_, replies) = self.direction.orient(m, n);
        if self.refinement.is_some() {
            store.tick();
            store.visit(node)?;
            self.todo
                .push_front(Task::Batch(Box::new(Batch::new(id, slot, replies))));
            return Ok(true);
        }
        let mut rev = Revision::load(store, node)?;
        let mut cells = HashSet::new();
        let mut leaves = HashSet::new();
        for reply in 0..replies {
            let (i, j) = self.direction.orient(choice, reply);
            let existing = rev.info(i, j)?;
            if existing.is_some_and(|a| cells.contains(&a.id)) {
                continue;
            }
            let remaining = missing_prefix(existing, REPLY_PREFIX);
            let info = if remaining > 0 {
                store.tick();
                rev.widen(store, game, i, j, remaining)?
            } else {
                existing.ok_or(Error::Corrupt("policy cursor"))?
            };
            cells.insert(info.id);
            for child in rev.corner_prefix(store, i, j, side, REPLY_PREFIX)? {
                if child != ROOT && child != id && leaves.insert(child) {
                    let dims = self.finish(store, game, child)?;
                    if slot == 0 {
                        self.follow(child, dims, 0);
                    }
                }
            }
        }
        Ok(true)
    }

    fn step_batch(
        &mut self,
        store: &mut Store,
        game: &impl Game,
        mut batch: Box<Batch>,
    ) -> Result<()> {
        let last = batch.slot != 0 || self.hints.len() == 1;
        let mut follow = None;
        let Some(Reverse((depth, priority, job))) = batch.jobs.pop() else {
            return Ok(());
        };
        match job {
            Job::Open(reply) => {
                // Reload after a checkpoint: publishing a mixture can change
                // the stored revision even while this decision is active.
                let node = store.summary(batch.id)?;
                let mut rev = Revision::load(store, node)?;
                let choice = self.hints[batch.slot][2];
                let (r, c) = self.direction.orient(choice, reply);
                let existing = rev.info(r, c)?;
                let alias = depth == 0 && existing.is_some_and(|g| batch.cells.contains(&g.id));
                if !alias {
                    let mode = self.refinement.as_mut().unwrap();
                    let limit = if last { mode.prefix } else { REPLY_PREFIX };
                    let remaining = missing_prefix(existing, limit);
                    let info = if remaining > 0 {
                        store.tick();
                        rev.widen(store, game, r, c, remaining.min(OPEN_BATCH))?
                    } else {
                        existing.ok_or(Error::Corrupt("policy cursor"))?
                    };
                    batch.cells.insert(info.id);
                    if missing_prefix(Some(info), limit) > 0 {
                        batch
                            .jobs
                            .push(Reverse((info.materialized as usize, 0, Job::Open(reply))));
                    }
                    let seen = if last {
                        &mut mode.leaves
                    } else {
                        &mut batch.branches
                    };
                    let children = rev.corner_events(store, r, c, self.direction.side(), limit)?;
                    for (rank, id) in priorities(store, children)? {
                        if id == ROOT || id == batch.id || !seen.insert(id) {
                            continue;
                        }
                        batch.jobs.push(Reverse((depth + 1, rank, Job::Visit(id))));
                    }
                }
            }
            Job::Visit(id) if last => self.direction.deepen_leaf(store, game, id, true)?,
            Job::Visit(id) => {
                let dims = self.finish(store, game, id)?;
                if self.hints[1..].iter().any(|h| (h[0], h[1]) == dims) {
                    let child = store.summary(id)?;
                    if child.bounds.lower < child.bounds.upper {
                        batch.jobs.push(Reverse((
                            usize::MAX,
                            priority,
                            Job::Follow(id, dims, child.visits),
                        )));
                    }
                }
            }
            Job::Follow(id, dims, visits) => follow = Some((id, dims, visits)),
        }
        if !batch.jobs.is_empty() {
            self.todo.push_front(Task::Batch(batch));
        }
        if let Some((child, dims, visits)) = follow {
            self.follow(child, dims, visits);
        }
        Ok(())
    }

    fn finish(&self, store: &mut Store, game: &impl Game, id: NodeId) -> Result<(usize, usize)> {
        let mut node = store.summary(id)?;
        if node.proof.0 != 0 {
            return Ok((node.n_rows as usize, node.n_cols as usize));
        }
        store.tick();
        if node.model.len == 0 {
            let model = game.expand(&store.region(id)?)?;
            if let Expansion::Sparse { n_rows, n_cols } = &model {
                let (_, replies) = self.direction.orient(*n_rows, *n_cols);
                if replies > tactics::REPLIES {
                    return Ok((*n_rows, *n_cols));
                }
            }
            expand(store, id, model)?;
            node = store.summary(id)?;
        }
        if node.n_rows == 0 {
            backup(store, id)?;
        } else {
            tactics::try_publish(store, game, node, self.direction.side())?;
        }
        Ok((node.n_rows as usize, node.n_cols as usize))
    }
}

fn missing_prefix(info: Option<CellInfo>, limit: usize) -> usize {
    info.map_or(limit, |cell| {
        cell.total
            .min(limit as u64)
            .saturating_sub(cell.materialized) as usize
    })
}

// A sweep holds one cell's pending corners and a transient set of visited
// nodes across cells. Bound that set up front, before opening any cell.
const MAX_SWEEP_EVENTS: usize = 1 << 19;

pub(super) struct Sweep {
    direction: Direction,
    choice: usize,
    prefix: usize,
    replies: VecDeque<usize>,
    ready: bool,
    pending: Option<std::vec::IntoIter<NodeId>>,
    seen: HashSet<NodeId>,
}

impl Sweep {
    pub fn parse(direction: Direction, value: &str) -> Result<Self> {
        let bad = || match direction {
            Direction::Upper => Error::Invalid("--upper-sweep C,P[:r,r,...]"),
            Direction::Lower => Error::Invalid("--lower-sweep R,P[:c,c,...]"),
        };
        let (head, list) = value
            .split_once(':')
            .map_or((value, None), |(h, l)| (h, Some(l)));
        let [choice, prefix] = fields::<2>(head).ok_or_else(bad)?;
        if !(1..=MAX_STORED_PREFIX).contains(&prefix) {
            return Err(bad());
        }
        let mut replies = VecDeque::new();
        if let Some(list) = list {
            let mut unique = HashSet::new();
            for item in list.split(',') {
                let reply = item.parse::<usize>().map_err(|_| bad())?;
                if unique.insert(reply) {
                    replies.push_back(reply);
                }
            }
        }
        Ok(Self {
            direction,
            choice,
            prefix,
            replies,
            ready: false,
            pending: None,
            seen: HashSet::new(),
        })
    }

    fn prepare(&mut self, node: NodeSummary) -> Result<()> {
        let (choices, replies) = self
            .direction
            .orient(node.n_rows as usize, node.n_cols as usize);
        if self.choice >= choices || self.replies.iter().any(|&r| r >= replies) {
            return Err(Error::Invalid("sweep coordinate out of range"));
        }
        let count = if self.replies.is_empty() {
            replies
        } else {
            self.replies.len()
        };
        if count > MAX_SWEEP_EVENTS / self.prefix {
            return Err(Error::Invalid(
                "sweep exceeds 524288 events, specify a smaller subset",
            ));
        }
        if self.replies.is_empty() {
            self.replies.extend(0..replies);
        }
        self.ready = true;
        Ok(())
    }

    // A slice can end during a long cell. Replay completed child evidence
    // without advancing the cursor or claiming unvisited events.
    pub fn publish_pending(&self, graph: &mut PersistentGraph) -> Result<()> {
        if self.pending.is_some() {
            let store = &mut graph.store;
            store.tick();
            schedule::Root::cached(&mut graph.root, store)?.publish(store)?;
        }
        Ok(())
    }

    // Yield to the CLI budget checks between batches, individual trees and
    // root publications. Only the durable cursor determines how much to open.
    pub fn step(&mut self, graph: &mut PersistentGraph, game: &impl Game) -> Result<bool> {
        if !self.ready {
            self.prepare(graph.summary(ROOT)?)?;
        }
        if let Some(children) = &mut self.pending {
            if let Some(id) = children.next() {
                self.direction
                    .deepen_leaf(&mut graph.store, game, id, false)?;
            } else {
                self.publish_pending(graph)?;
                self.pending = None;
                self.replies.pop_front();
            }
            return Ok(true);
        }
        let Some(&reply) = self.replies.front() else {
            return Ok(false);
        };
        let (r, c) = self.direction.orient(self.choice, reply);
        let store = &mut graph.store;
        let root = schedule::Root::cached(&mut graph.root, store)?;
        let remaining = missing_prefix(root.rev.info(r, c)?, self.prefix);
        if remaining > 0 {
            // Defer replay until this cell's children have been processed.
            store.tick();
            root.rev
                .widen(store, game, r, c, remaining.min(OPEN_BATCH))?;
        } else {
            let mut children =
                root.rev
                    .corner_prefix(store, r, c, self.direction.side(), self.prefix)?;
            children.retain(|&id| id != ROOT && self.seen.insert(id));
            self.pending = Some(children.into_iter());
        }
        Ok(true)
    }
}

impl Direction {
    fn deepen_leaf(
        self,
        store: &mut Store,
        game: &impl Game,
        id: NodeId,
        count_visit: bool,
    ) -> Result<()> {
        let mut node = store.summary(id)?;
        if node.bounds.lower == node.bounds.upper {
            return Ok(());
        }
        let small = |m, n| self.orient(m, n).1 <= tactics::REPLIES;
        if node.model.len == 0 {
            let model = game.expand(&store.region(id)?)?;
            match &model {
                Expansion::Sparse { n_rows, n_cols } if small(*n_rows, *n_cols) => {}
                Expansion::Terminal(_) => {}
                _ => return Ok(()),
            }
            store.tick();
            expand(store, id, model)?;
            node = store.summary(id)?;
        }
        if node.n_rows == 0 {
            store.tick();
            backup(store, id)?;
        } else if small(node.n_rows as usize, node.n_cols as usize) {
            // A prior proof can be strengthened, including after a restart.
            store.tick();
            if count_visit {
                store.visit(node)?;
                node = store.summary(id)?;
            }
            tactics::deepen(store, game, node, self.side())?;
        }
        Ok(())
    }
}
