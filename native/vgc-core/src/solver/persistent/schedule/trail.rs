//! Resumable path for one root coordinate. Deferral and ancestry affect
//! child selection only. Every edge still participates in proof backup.
use super::*;
use rustc_hash::FxHashSet;

pub(super) struct Trail {
    // A fork marks an incoming edge whose parent had other work.
    nodes: Vec<(NodeId, bool)>,
    // Rebuilt from the frames at restore. Avoid a scan of the path for
    // every outcome in a chance batch and every linear forced extension.
    positions: FxHashMap<NodeId, usize>,
    forks: usize,
    pub deferred: FxHashSet<NodeId>,
    pub horizon: u64,
    pub raise_at: u64,
}

impl Default for Trail {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            positions: FxHashMap::default(),
            forks: 0,
            deferred: FxHashSet::default(),
            horizon: 3,
            raise_at: 0,
        }
    }
}

impl Trail {
    pub fn frames(&self) -> &[(NodeId, bool)] {
        &self.nodes
    }

    pub fn push(&mut self, id: NodeId, fork: bool) {
        self.positions.insert(id, self.nodes.len());
        self.forks += usize::from(fork);
        self.nodes.push((id, fork));
    }
    pub fn pop(&mut self) {
        if let Some((id, fork)) = self.nodes.pop() {
            self.positions.remove(&id);
            self.forks -= usize::from(fork);
        }
    }
    fn truncate(&mut self, len: usize) {
        while self.nodes.len() > len {
            self.pop()
        }
    }

    pub fn focus(&self) -> NodeId {
        self.nodes.last().map_or(ROOT, |&(id, _)| id)
    }
    pub fn allows(&self, id: NodeId) -> bool {
        id != ROOT && !self.deferred.contains(&id) && !self.positions.contains_key(&id)
    }
    pub fn rewind(&mut self) {
        self.truncate(0);
        self.deferred.clear();
        self.raise_at = 0;
    }
    pub fn improved(&mut self, id: NodeId) {
        if let Some(&i) = self.positions.get(&id) {
            self.truncate(i);
            self.deferred.clear();
            self.raise_at = 0;
        }
    }

    pub fn raise(&mut self) {
        self.horizon = self.horizon.saturating_add(1);
        self.raise_at = 0;
        self.deferred.clear();
    }

    // At the frontier, try siblings of the nearest decision instead of
    // replaying a forced prefix. A purely linear path has no siblings.
    pub fn defer_branch(&mut self, units: u64, chance: bool) {
        if let Some(i) = self.nodes.iter().rposition(|&(_, fork)| fork) {
            self.deferred.insert(self.nodes[i].0);
            self.truncate(i);
            if self.raise_at == 0 {
                // One alternate open/visit pair for deterministic play.
                // Give a stochastic frontier a batch of sibling probes.
                let slice = if chance { 16 } else { 3 };
                let stage = self.horizon.saturating_sub(9);
                self.raise_at = units
                    .saturating_add(slice)
                    .saturating_add(stage.saturating_mul(stage));
            }
        } else if !self.deferred.is_empty() {
            self.raise();
        } else {
            self.rewind();
        }
    }

    pub fn descend(&mut self, child: NodeId, fork: bool, chance: bool, units: u64) {
        self.push(child, fork);
        if self.nodes.len() as u64 >= self.horizon {
            if self.forks != 0 {
                self.defer_branch(units, chance);
            } else {
                self.raise();
            }
        }
    }
}
