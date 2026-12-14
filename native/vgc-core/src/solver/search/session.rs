use super::*;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SessionOptions {
    pub tolerance: f64,
    pub warm_start_root: bool,
    pub lazy_cells: bool,
    pub enable_prior: bool,
    pub selection_policy: SelectionPolicy,
    pub threads: usize,
}
impl From<BoundedSolveOptions> for SessionOptions {
    fn from(o: BoundedSolveOptions) -> Self {
        Self {
            tolerance: o.tolerance,
            warm_start_root: o.warm_start_root,
            lazy_cells: o.lazy_cells,
            enable_prior: o.enable_prior,
            selection_policy: o.selection_policy,
            threads: o.threads,
        }
    }
}
impl Default for SessionOptions {
    fn default() -> Self {
        BoundedSolveOptions::default().into()
    }
}

impl SharedSolver {
    pub(super) fn new(ctx: StaticContext, options: SessionOptions) -> Self {
        let analyzer = MonotoneAnalyzer::new(&ctx);

        let mut arena = ChunkedArena::new();
        let memory = arena.memory.clone();
        arena.linear_pp = analyzer.pp_linear_safe;
        let mut dominance = DominanceIndex::with_tolerance(options.tolerance);
        dominance.exact.memory = memory.clone();
        let mut pp_cache = PpTemplateCache::new();
        pp_cache.memory = memory.clone();
        let solver = SharedSolver {
            ctx,
            analyzer,
            arena,
            tt: ShardedTT::new(),
            dominance,
            pp_cache,
            root_id: NodeId(0),
            root_is_large_matrix: AtomicBool::new(false),
            options,
            stats: AtomicSolveStats::new(),
            memory,
        };
        // Seed the empty directories and immutable context once, before
        // interning anything. All subsequent accounting is incremental.
        solver
            .memory
            .add(solver.memory_report().total_accounted_bytes);
        solver
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionSnapshot {
    pub result: BoundedSolveResult,
    pub root_converged: bool,
    pub focus_satisfied: bool,
    pub retained_bytes: usize,
    pub advance_search_ms: f64,
}

/// Owns the graph between calls. Mutable access excludes overlapping advances.
pub struct SolverSession {
    shared: Option<SharedSolver>,
    pub(super) pending: Vec<NodeId>,
    prepare_ms: f64,
    search_ms: f64,
    last_stop: Option<String>,
    last_focus: (FocusTarget, f64),
}

impl SolverSession {
    pub fn new(ctx: StaticContext, state: PersistentState, options: SessionOptions) -> Self {
        let start = Instant::now();
        let shared = SharedSolver::new(ctx, options);
        let mut scratch = BackupScratch::new();
        let init = Advance::new(&shared, AdvanceOptions::default());
        let root = ops::intern_state(&init, state, &mut scratch).expect("empty arena admits root");
        assert_eq!(root, shared.root_id);
        ops::initialize_node(&init, root);
        let pending = if !options.warm_start_root || shared.arena.get(root).is_terminal() {
            Vec::new()
        } else {
            vec![root]
        };
        Self {
            shared: Some(shared),
            pending,
            prepare_ms: start.elapsed().as_secs_f64() * 1000.,
            search_ms: 0.,
            last_stop: None,
            last_focus: (FocusTarget::Root, options.tolerance),
        }
    }

    pub fn shared(&self) -> &SharedSolver {
        self.shared.as_ref().expect("session closed")
    }

    /// Read the last published certificates without advancing the graph.
    pub fn snapshot(&self) -> SessionSnapshot {
        let shared = self.shared();
        let result = shared.build_result(self.prepare_ms, self.search_ms, self.last_stop.clone());
        let (focus, tolerance) = self.last_focus;
        let width = result.upper_bound - result.lower_bound;
        let focus_width = match focus {
            FocusTarget::Root => width,
            _ => {
                let root = shared.arena.get(shared.root_id);
                let matrix = root.matrix.get().expect("validated focus").read().unwrap();
                focus.width(&matrix, width)
            }
        };
        SessionSnapshot {
            root_converged: result.converged,
            focus_satisfied: focus_width <= tolerance,
            retained_bytes: result.stats.retained_bytes,
            advance_search_ms: 0.,
            result,
        }
    }

    /// Reject invalid requests before changing the last published advance.
    pub fn advance(&mut self, limits: AdvanceOptions) -> Result<SessionSnapshot, &'static str> {
        if limits
            .focus_tolerance
            .is_some_and(|t| !t.is_finite() || t < 0.)
        {
            return Err("focus tolerance must be finite and nonnegative");
        }
        let shared = self.shared.as_ref().ok_or("session closed")?;
        let root = shared.arena.get(shared.root_id);
        limits.focus.validate(
            root.actions1.get().map_or(0, Vec::len),
            root.actions2.get().map_or(0, Vec::len),
        )?;
        let start = Instant::now();
        let run = Advance::new(shared, limits);
        run.run(&mut self.pending, |_| {});
        self.last_stop = run.stop_reason();
        self.last_focus = (limits.focus, run.tolerance());
        let advance_search_ms = start.elapsed().as_secs_f64() * 1000.;
        self.search_ms += advance_search_ms;
        Ok(SessionSnapshot {
            advance_search_ms,
            ..self.snapshot()
        })
    }

    /// Environment teardown must not launch background work.
    pub fn close_sync(&mut self) {
        self.pending = Vec::new();
        self.shared = None;
    }

    /// Retire the graph once. No graph access is valid after closing.
    pub fn close(&mut self) {
        if let Some(shared) = self.shared.take() {
            self.pending = Vec::new();
            crate::solver::reclaim::retire(shared);
        }
    }
}
impl Drop for SolverSession {
    fn drop(&mut self) {
        self.close()
    }
}
