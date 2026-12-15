//! Resumable path for one root coordinate. Deferral and ancestry affect
//! child selection only. Every edge still participates in proof backup.
use super::*;
use rustc_hash::FxHashSet;

// Shared aliases spend one budget. Remember interrupted slices across
// backtracking, including when an ancestor's slice expires first.
pub(super) const HISTORY: usize = 32;

#[derive(Clone, Copy)]
pub(super) struct Turn {
    pub id: NodeId,
    pub group: u32,
    pub units: u64,
    pub rounds: u32,
}

pub(super) struct Trail {
    // A fork marks an incoming edge whose parent had other work.
    nodes: Vec<(NodeId, bool)>,
    // Rebuilt from the frames at restore. Avoid a scan of the path for
    // every outcome in a chance batch and every linear forced extension.
    positions: FxHashMap<NodeId, usize>,
    forks: usize,
    // Sparse stack, omitting forced edges. History is oldest first.
    pub active: Vec<Turn>,
    pub history: Vec<Turn>,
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
            active: vec![],
            history: vec![],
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
            self.pause(id);
            self.positions.remove(&id);
            self.forks -= usize::from(fork);
        }
    }
    fn truncate(&mut self, len: usize) {
        while self.nodes.len() > len {
            self.pop()
        }
    }

    fn pause(&mut self, id: NodeId) {
        if self.active.last().is_some_and(|t| t.id == id) {
            let turn = self.active.pop().unwrap();
            if self.history.len() == HISTORY {
                // Keep the rotation cursor when a deep subtree sheds
                // many partially used slices at once.
                let victim = self.history.iter().position(|t| t.rounds == 0).unwrap_or(0);
                self.history.remove(victim);
            }
            self.history.push(turn);
        }
    }

    pub fn last_stall(&self) -> Option<u32> {
        let id = self.focus();
        self.history
            .iter()
            .rev()
            .find(|t| t.id == id && t.rounds > 0)
            .map(|t| t.group)
    }

    pub fn penalty(&self, group: u32) -> u32 {
        let id = self.focus();
        self.active
            .last()
            .into_iter()
            .chain(self.history.iter().rev())
            .find(|t| t.id == id && t.group == group)
            .map_or(0, |t| t.rounds)
    }

    pub fn select(&mut self, group: u32) {
        let id = self.focus();
        if self
            .active
            .last()
            .is_some_and(|t| t.id == id && t.group == group)
        {
            return;
        }
        let turn = self
            .history
            .iter()
            .position(|t| t.id == id && t.group == group)
            .map(|i| self.history.remove(i))
            .unwrap_or(Turn {
                id,
                group,
                units: 0,
                rounds: 0,
            });
        self.pause(id);
        self.active.push(turn);
    }

    // Charge the preceding selection to every decision on its path.
    // Preempt at the shallowest expired frame even when the root has
    // only one successor and probing it would never change the path.
    pub fn preempt(&mut self) -> Option<(NodeId, u32)> {
        let mut expired = None;
        for turn in &mut self.active {
            // Repeated sweeps allow replay to the current frontier,
            // without an exponential backoff or a fixed depth cap.
            let budget = if turn.rounds == 0 {
                32
            } else {
                32.max(self.horizon.saturating_mul(2))
            };
            turn.units = turn.units.saturating_add(1);
            if turn.units >= budget {
                turn.units = 0;
                turn.rounds = turn.rounds.saturating_add(1);
                expired.get_or_insert((turn.id, turn.group));
            }
        }
        if let Some((id, _)) = expired {
            self.truncate(self.positions[&id] + 1);
            self.pause(id);
            self.deferred.clear();
            self.raise_at = 0;
        }
        expired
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
                // One alternate open or visit for deterministic play.
                // Give a stochastic frontier a batch of sibling probes.
                let slice = if chance { 16 } else { 2 };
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
