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

/// Owns the graph between calls. Mutable access excludes overlapping advances.
pub struct SolverSession {
    shared: Option<SharedSolver>,
    pub(super) pending: Vec<NodeId>,
    prepare_ms: f64,
    search_ms: f64,
    last_stop: Option<String>,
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
        }
    }

    pub fn shared(&self) -> &SharedSolver {
        self.shared.as_ref().expect("session closed")
    }

    /// Read the last published certificates without advancing the graph.
    pub fn snapshot(&self) -> BoundedSolveResult {
        self.shared()
            .build_result(self.prepare_ms, self.search_ms, self.last_stop.clone())
    }

    /// Run a fresh worker scope, then return the cumulative root result.
    pub fn advance(&mut self, limits: AdvanceOptions) -> BoundedSolveResult {
        let start = Instant::now();
        let run = Advance::new(self.shared.as_ref().expect("session closed"), limits);
        run.run(&mut self.pending, |_| {});
        self.last_stop = run.stop_reason();
        self.search_ms += start.elapsed().as_secs_f64() * 1000.;
        self.snapshot()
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
