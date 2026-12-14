use std::sync::atomic::{AtomicU64, Ordering};
/// Lock-free counters shared by every worker.
#[derive(Debug, Default)]
pub struct AtomicSolveStats {
    pub expanded_states: AtomicU64,
    pub solved_states: AtomicU64,
    pub discovered_states: AtomicU64,
    pub transition_calls: AtomicU64,
    pub simulator_runs: AtomicU64,
    pub memo_hits: AtomicU64,
    pub pp_cache_hits: AtomicU64,
    pub backup_updates: AtomicU64,
    pub expanded_cells: AtomicU64,
    pub matrix_solves: AtomicU64,
    pub terminal_envelopes: AtomicU64,
    pub monotone_updates: AtomicU64,
    pub pp_bound_updates: AtomicU64,
    pub box_splits: AtomicU64,
    pub equiv_cells_filled: AtomicU64,
    pub protect_contractions: AtomicU64,
    pub gpu_prior_calls: AtomicU64,
    /// Fractional milliseconds stored as raw f64 bits.
    pub gpu_prior_ms_bits: AtomicU64,
}

impl AtomicSolveStats {
    pub fn new() -> Self {
        Self::default()
    }

    fn load_all(&self) -> [u64; 17] {
        [
            self.expanded_states.load(Ordering::Relaxed),
            self.solved_states.load(Ordering::Relaxed),
            self.discovered_states.load(Ordering::Relaxed),
            self.transition_calls.load(Ordering::Relaxed),
            self.simulator_runs.load(Ordering::Relaxed),
            self.memo_hits.load(Ordering::Relaxed),
            self.pp_cache_hits.load(Ordering::Relaxed),
            self.backup_updates.load(Ordering::Relaxed),
            self.expanded_cells.load(Ordering::Relaxed),
            self.matrix_solves.load(Ordering::Relaxed),
            self.terminal_envelopes.load(Ordering::Relaxed),
            self.monotone_updates.load(Ordering::Relaxed),
            self.pp_bound_updates.load(Ordering::Relaxed),
            self.box_splits.load(Ordering::Relaxed),
            self.equiv_cells_filled.load(Ordering::Relaxed),
            self.protect_contractions.load(Ordering::Relaxed),
            self.gpu_prior_calls.load(Ordering::Relaxed),
        ]
    }
}

/// Plain-value snapshot of AtomicSolveStats plus timing and node count.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SnapshotStats {
    pub expanded_states: u64,
    pub solved_states: u64,
    pub discovered_states: u64,
    pub transition_calls: u64,
    pub simulator_runs: u64,
    pub memo_hits: u64,
    pub pp_cache_hits: u64,
    pub backup_updates: u64,
    pub expanded_cells: u64,
    pub matrix_solves: u64,
    pub terminal_envelopes: u64,
    pub monotone_updates: u64,
    pub pp_bound_updates: u64,
    pub box_splits: u64,
    pub equiv_cells_filled: u64,
    pub protect_contractions: u64,
    pub gpu_prior_calls: u64,
    pub gpu_prior_ms: f64,
    pub prepare_ms: f64,
    pub search_ms: f64,
    pub nodes: usize,
    pub retained_bytes: usize,
}

impl AtomicSolveStats {
    pub fn snapshot(
        &self,
        nodes: usize,
        prepare_ms: f64,
        search_ms: f64,
        retained_bytes: usize,
    ) -> SnapshotStats {
        let s = self.load_all();
        SnapshotStats {
            expanded_states: s[0],
            solved_states: s[1],
            discovered_states: s[2],
            transition_calls: s[3],
            simulator_runs: s[4],
            memo_hits: s[5],
            pp_cache_hits: s[6],
            backup_updates: s[7],
            expanded_cells: s[8],
            matrix_solves: s[9],
            terminal_envelopes: s[10],
            monotone_updates: s[11],
            pp_bound_updates: s[12],
            box_splits: s[13],
            equiv_cells_filled: s[14],
            protect_contractions: s[15],
            gpu_prior_calls: s[16],
            gpu_prior_ms: f64::from_bits(self.gpu_prior_ms_bits.load(Ordering::Relaxed)),
            prepare_ms,
            search_ms,
            nodes,
            retained_bytes,
        }
    }
}
