use super::{SharedSolver, SnapshotStats};
use crate::solver::matrix::{solve_matrix_fast, FastSolveHints, MatrixScratch};
use crate::state::SideAction;
/// Solver output: a certified interval plus root matrices and strategies.
#[derive(Debug, Clone, PartialEq)]
pub struct BoundedSolveResult {
    pub value: f64,
    pub lower_bound: f64,
    pub upper_bound: f64,
    pub value_error_bound: f64,
    pub converged: bool,
    pub exact: bool,
    pub stop_reason: Option<String>,
    pub root_actions1: Vec<SideAction>,
    pub root_actions2: Vec<SideAction>,
    pub p1_strategy: Vec<f64>,
    pub p2_strategy: Vec<f64>,
    pub payoff_matrix: Vec<f64>,
    pub payoff_matrix_lower: Vec<f64>,
    pub payoff_matrix_upper: Vec<f64>,
    pub stats: SnapshotStats,
}

impl SharedSolver {
    pub(super) fn empty_result(&self, prepare_ms: f64) -> BoundedSolveResult {
        BoundedSolveResult {
            value: 0.,
            lower_bound: -1.,
            upper_bound: 1.,
            value_error_bound: 1.,
            exact: false,
            converged: false,
            stop_reason: Some("max_nodes".into()),
            root_actions1: vec![],
            root_actions2: vec![],
            p1_strategy: vec![],
            p2_strategy: vec![],
            payoff_matrix: vec![],
            payoff_matrix_lower: vec![],
            payoff_matrix_upper: vec![],
            stats: SnapshotStats {
                prepare_ms,
                retained_bytes: self.memory.bytes(),
                ..Default::default()
            },
        }
    }

    pub(super) fn build_result(
        &self,
        prepare_ms: f64,
        search_ms: f64,
        stop_reason: Option<String>,
    ) -> BoundedSolveResult {
        let node = self.arena.get(self.root_id);
        let bound = node.bound.read();
        let actions1: Vec<SideAction> = node.actions1.get().cloned().unwrap_or_default();
        let actions2: Vec<SideAction> = node.actions2.get().cloned().unwrap_or_default();
        let (m, n) = (actions1.len(), actions2.len());

        let mut lower_solution = None;
        let mut upper_solution = None;
        let (mut lower_matrix, mut upper_matrix) = (Vec::new(), Vec::new());
        if let Some(lock) = node.matrix.get() {
            let matrix = lock.read().unwrap_or_else(|e| e.into_inner());
            lower_matrix = matrix.cells.dense().lower_matrix.clone();
            upper_matrix = matrix.cells.dense().upper_matrix.clone();
            lower_solution = matrix.lower_solution.clone();
            upper_solution = matrix.upper_solution.clone();
        }

        let payoff_matrix = lower_matrix
            .iter()
            .zip(upper_matrix.iter())
            .map(|(lo, hi)| (lo + hi) / 2.0)
            .collect::<Vec<f64>>();

        let solve = |matrix: &[f64]| {
            if m == 0 || n == 0 || matrix.len() != m * n {
                return None;
            }
            solve_matrix_fast(
                matrix,
                m,
                n,
                FastSolveHints::default(),
                &mut MatrixScratch::new(),
            )
            .ok()
        };
        let p1_strategy = distribution(
            lower_solution
                .or_else(|| solve(&lower_matrix))
                .map(|s| s.p1),
            m,
        );
        let p2_strategy = distribution(
            upper_solution
                .or_else(|| solve(&upper_matrix))
                .map(|s| s.p2),
            n,
        );

        let width = (bound.upper - bound.lower).max(0.0);
        let value = (bound.lower + bound.upper) / 2.0;
        // FastTwoSum detects a downward-rounded distance from the actual
        // midpoint. Keep representable distances (including zero) exact.
        let distance = |mut a: f64, mut b: f64| {
            if a.abs() < b.abs() {
                std::mem::swap(&mut a, &mut b);
            }
            let sum = a + b;
            if sum - a < b {
                sum.next_up()
            } else {
                sum
            }
        };
        let stats =
            self.stats
                .snapshot(self.arena.len(), prepare_ms, search_ms, self.memory.bytes());
        let converged = width <= self.options.tolerance;
        BoundedSolveResult {
            value,
            lower_bound: bound.lower,
            upper_bound: bound.upper,
            value_error_bound: distance(value, -bound.lower).max(distance(bound.upper, -value)),
            converged,
            exact: bound.exact_certified && width <= 1e-8,
            stop_reason: if converged && stop_reason.as_deref() != Some("memory_limit") {
                None
            } else {
                stop_reason
            },
            root_actions1: actions1,
            root_actions2: actions2,
            p1_strategy,
            p2_strategy,
            payoff_matrix,
            payoff_matrix_lower: lower_matrix,
            payoff_matrix_upper: upper_matrix,
            stats,
        }
    }
}
fn distribution(candidate: Option<Vec<f64>>, size: usize) -> Vec<f64> {
    if size == 0 {
        return Vec::new();
    }
    if let Some(mut weights) = candidate {
        let total: f64 = weights.iter().sum();
        if weights.len() == size
            && total.is_finite()
            && total > 0.0
            && weights.iter().all(|&p| p >= 0.0)
        {
            for p in &mut weights {
                *p /= total;
            }
            return weights;
        }
    }
    vec![1.0 / size as f64; size]
}
