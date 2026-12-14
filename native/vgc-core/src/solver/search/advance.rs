use super::*;
use crate::solver::backup::backup_from;
use crate::solver::frontier::{
    find_any_frontier, select_frontier, FrontierAction, FrontierScratch,
};
use crate::state::TurnScratch;
use std::sync::{atomic::AtomicU8, Mutex};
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
    pub focus_goal: Option<FocusGoal>,
}

impl AdvanceOptions {
    pub(crate) fn validate_focus(&self) -> Result<(), &'static str> {
        if let Some(goal) = self.focus_goal {
            if !matches!(self.focus, FocusTarget::Pair(..)) {
                return Err("focus goal requires pair focus");
            }
            if self.focus_tolerance.is_some() {
                return Err("cannot combine focus goal and focus tolerance");
            }
            if !(-1.0..=1.0).contains(&goal.target()) {
                return Err("focus goal target must be finite and in [-1, 1]");
            }
        }
        if self
            .focus_tolerance
            .is_some_and(|t| !t.is_finite() || t < 0.)
        {
            return Err("focus tolerance must be finite and nonnegative");
        }
        Ok(())
    }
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
            focus_goal: None,
        }
    }
}

#[repr(u8)]
enum FocusStatus {
    Pending,
    Satisfied,
    Refuted,
}

pub struct Advance<'a> {
    shared: &'a SharedSolver,
    pub limits: AdvanceOptions,
    pub deadline: Option<Instant>,
    pub done: AtomicBool,
    pub node_limit_reached: AtomicBool,
    pub memory_limit_reached: AtomicBool,
    focus_status: AtomicU8,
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
            focus_status: AtomicU8::new(FocusStatus::Pending as u8),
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
        if self.goal_resolved() {
            return (!self.focus_satisfied()).then(|| "stalled".into());
        }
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
        // Even a very narrow interval can straddle a threshold.
        if self.limits.focus_goal.is_some() {
            return 0.;
        }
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
        self.focus_resolved()
    }

    pub(crate) fn focus_resolved(&self) -> bool {
        self.focus_status.load(Ordering::Acquire) != FocusStatus::Pending as u8
    }

    pub(crate) fn goal_resolved(&self) -> bool {
        self.limits.focus_goal.is_some() && self.focus_resolved()
    }

    pub(super) fn focus_satisfied(&self) -> bool {
        self.focus_status.load(Ordering::Acquire) == FocusStatus::Satisfied as u8
    }

    pub(crate) fn publish_focus(&self, matrix: &crate::solver::arena::NodeMatrix) {
        self.publish_interval(self.limits.focus.interval(matrix, self.root_bound()));
    }

    fn publish_interval(&self, [lo, hi]: [f64; 2]) {
        let status = match self.limits.focus_goal {
            Some(FocusGoal::UpperAtMost(t)) if hi <= t => FocusStatus::Satisfied,
            Some(FocusGoal::UpperAtMost(t)) if lo > t => FocusStatus::Refuted,
            Some(FocusGoal::LowerAtLeast(t)) if lo >= t => FocusStatus::Satisfied,
            Some(FocusGoal::LowerAtLeast(t)) if hi < t => FocusStatus::Refuted,
            None if hi - lo <= self.tolerance() => FocusStatus::Satisfied,
            _ => FocusStatus::Pending,
        };
        self.focus_status.store(status as u8, Ordering::Release);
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
            let bound = self.root_bound();
            self.publish_interval([bound.lower, bound.upper]);
        }
        if self.goal_resolved() {
            return;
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
