use super::*;
use crate::solver::backup::backup_from;
use crate::solver::frontier::{
    find_any_frontier, select_frontier, FrontierAction, FrontierScratch,
};
use crate::state::TurnScratch;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AdvanceOptions {
    /// Wall clock budget for this call, in milliseconds. Zero disables the deadline.
    pub max_search_ms: u64,
    /// Absolute graph size, including nodes retained by previous calls.
    pub max_nodes: usize,
    /// Retained storage admission ceiling. Zero disables enforcement.
    pub max_bytes: usize,
    pub focus: FocusTarget,
    pub focus_tolerance: Option<f64>,
}
impl Default for AdvanceOptions {
    fn default() -> Self {
        BoundedSolveOptions::default().into()
    }
}
impl From<BoundedSolveOptions> for AdvanceOptions {
    fn from(o: BoundedSolveOptions) -> Self {
        Self {
            max_search_ms: o.max_search_ms,
            max_nodes: o.max_nodes,
            max_bytes: 0,
            focus: FocusTarget::Root,
            focus_tolerance: None,
        }
    }
}

pub struct Advance<'a> {
    shared: &'a SharedSolver,
    pub limits: AdvanceOptions,
    pub deadline: Option<Instant>,
    pub done: AtomicBool,
    pub node_limit_reached: AtomicBool,
    pub memory_limit_reached: AtomicBool,
    pub focus_satisfied: AtomicBool,
    pub backup_updates_at_start: u64,
    stop_reason: Mutex<Option<String>>,
}
impl std::ops::Deref for Advance<'_> {
    type Target = SharedSolver;
    fn deref(&self) -> &Self::Target {
        self.shared
    }
}
impl<'a> Advance<'a> {
    pub(crate) fn new(shared: &'a SharedSolver, limits: AdvanceOptions) -> Self {
        shared.memory.set_cache_limit(limits.max_bytes);
        let deadline = (limits.max_search_ms != 0)
            .then(|| Instant::now().checked_add(Duration::from_millis(limits.max_search_ms)))
            .flatten();
        Self {
            shared,
            limits,
            deadline,
            done: false.into(),
            node_limit_reached: false.into(),
            memory_limit_reached: false.into(),
            focus_satisfied: false.into(),
            backup_updates_at_start: shared.stats.backup_updates.load(Ordering::Relaxed),
            stop_reason: Mutex::default(),
        }
    }
    pub fn timed_out(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    pub fn set_stop_reason(&self, reason: &str) {
        let mut guard = self.stop_reason.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(reason.to_string());
        }
    }

    pub(crate) fn stop_reason(&self) -> Option<String> {
        if self.memory_limit_reached.load(Ordering::Relaxed) {
            return Some("memory_limit".into());
        }
        if self.node_limit_reached.load(Ordering::Relaxed) {
            return Some("max_nodes".into());
        }
        self.stop_reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn admit(&self, bytes: usize) -> bool {
        if self.memory.admit(bytes, self.limits.max_bytes) {
            return true;
        }
        self.memory_limit_reached.store(true, Ordering::Relaxed);
        false
    }
    pub(crate) fn check_memory(&self) -> bool {
        if self.limits.max_bytes != 0 && self.memory.bytes() > self.limits.max_bytes {
            self.memory_limit_reached.store(true, Ordering::Relaxed);
        }
        !self.memory_limit_reached.load(Ordering::Relaxed)
    }
    pub(crate) fn tolerance(&self) -> f64 {
        self.limits
            .focus_tolerance
            .unwrap_or(self.options.tolerance)
    }

    pub(crate) fn stopped(&self) -> bool {
        if self.timed_out() {
            self.set_stop_reason("time");
            return true;
        }
        if self.done.load(Ordering::Relaxed)
            || self.node_limit_reached.load(Ordering::Relaxed)
            || !self.check_memory()
        {
            return true;
        }
        self.focus_satisfied.load(Ordering::Acquire)
    }

    pub(crate) fn publish_focus(&self, matrix: &crate::solver::arena::NodeMatrix) {
        let width = self.limits.focus.width(matrix, self.root_bound().width());
        self.focus_satisfied
            .store(width <= self.tolerance(), Ordering::Release);
    }

    fn attempt_prior(&self) {
        if !self.options.enable_prior || self.stats.gpu_prior_calls.load(Ordering::Relaxed) != 0 {
            return;
        }
        let node = self.arena.get(self.root_id);
        let (Some(a), Some(b)) = (node.actions1.get(), node.actions2.get()) else {
            return;
        };
        if let Some(prior) = crate::solver::prior::build(self, &node.state, a, b) {
            let mut matrix = node.matrix.get().unwrap().write().unwrap();
            let old = matrix.axis_bytes();
            matrix.prior = Some(prior);
            if !self.admit(matrix.axis_bytes() - old) {
                matrix.prior = None;
            }
        }
    }

    pub(super) fn run(&self, pending: &mut Vec<NodeId>, on_action: impl FnMut(FrontierAction)) {
        // The first backup can be empty on a resumed or terminal root.
        let root = self.arena.get(self.root_id);
        if let Some(lock) = root.matrix.get() {
            self.publish_focus(&lock.read().unwrap_or_else(|e| e.into_inner()));
        } else {
            self.focus_satisfied.store(
                self.root_bound().width() <= self.tolerance(),
                Ordering::Release,
            );
        }
        // Keep pending proofs intact if a lower cap excludes the graph.
        // Equality still permits work that needs no additional storage.
        if !self.check_memory() {
            return;
        }
        if self.limits.max_nodes < 2 || self.limits.max_nodes < self.arena.len() {
            self.node_limit_reached.store(true, Ordering::Relaxed);
        }
        let mut backup = BackupScratch::new();
        backup_from(self, pending, &mut backup, false);
        pending.clear();
        if !self.stopped() {
            if self.limits.focus == FocusTarget::Root {
                self.attempt_prior();
            }
            if !self.stopped()
                && !crate::solver::worker::run_parallel_search(self, self.root_id, &mut backup)
            {
                self.serial(&mut backup, on_action);
            }
        }
        // No owners remain. A deadline or update guard may still suspend this drain.
        backup_from(self, &[], &mut backup, false);
        pending.extend(backup.queue);
        self.check_memory();
    }

    fn serial(&self, backup: &mut BackupScratch, mut on_action: impl FnMut(FrontierAction)) {
        let solver = self;
        let root_id = self.root_id;
        let mut turn = TurnScratch::new();
        let mut frontier = FrontierScratch::new();
        let mut last_action: Option<FrontierAction> = None;
        let mut repeats = 0u32;
        let mut last_root_bound = solver.root_bound();

        while !self.stopped() {
            let config = frontier_config(self);
            let Some(action) = select_frontier(&self.arena, root_id, &config, &mut frontier)
                .or_else(|| find_any_frontier(&self.arena, root_id, &config, &mut frontier))
            else {
                self.set_stop_reason("stalled");
                break;
            };
            // A frontier that cannot make progress repeats verbatim without
            // moving the root interval. Detect that instead of spinning forever.
            let root_bound = solver.root_bound();
            if root_bound.lower.to_bits() != last_root_bound.lower.to_bits()
                || root_bound.upper.to_bits() != last_root_bound.upper.to_bits()
            {
                last_root_bound = root_bound;
                repeats = 0;
            }
            if last_action == Some(action) {
                repeats += 1;
                if repeats > 4096 {
                    solver.set_stop_reason("stalled");
                    break;
                }
            } else {
                last_action = Some(action);
                repeats = 0;
            }
            on_action(action);

            let (node, _) =
                crate::solver::worker::execute_action(self, action, &[], &mut turn, backup);
            backup_from(self, &[node], backup, false);
        }
    }
}
