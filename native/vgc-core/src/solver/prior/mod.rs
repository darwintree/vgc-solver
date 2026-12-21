//! Root-only scheduling hints. No rollout can publish a transition, an
//! endpoint or a strategy into the certified search (L1, L5).

mod pcfr;
mod rollout;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::solver::search::Advance;
use crate::state::{BattlePhase, PersistentState, SideAction};

#[derive(Clone, Debug)]
pub(crate) struct Prior {
    pub row: Vec<f64>,
    pub col: Vec<f64>,
    pub value: f64,
    /// Greedy continuations undervalue switching when both teams can pivot.
    /// In those positions only use the prior to order individual cells.
    pub guide_axes: bool,
    pub cells: Vec<f64>,
}

impl Prior {
    pub fn joint(&self, i: usize, j: usize) -> f64 {
        (self.row[i] + 1e-3) * (self.col[j] + 1e-3)
    }
}

fn budget(m: usize, n: usize, ms: u64) -> Option<Duration> {
    // The native action order is already strong on small and asymmetric
    // roots. On wide doubles, start before the first incumbent accumulates
    // a blocker advantage, when the prior can still resolve the initial tie.
    if m.max(n) > 256 || m.min(n) * 3 < m.max(n) || m * n < 4096 || (ms != 0 && ms < 200) {
        return None;
    }
    Some(Duration::from_millis(if ms == 0 {
        36
    } else {
        (ms / 25).min(36)
    }))
}

pub(crate) fn build(
    solver: &Advance,
    state: &PersistentState,
    rows: &[SideAction],
    cols: &[SideAction],
) -> Option<Box<Prior>> {
    if !matches!(state.phase, BattlePhase::Turn) || solver.is_converged() {
        return None;
    }
    let cap = budget(rows.len(), cols.len(), solver.limits.max_search_ms)?;
    let start = Instant::now();
    let deadline = start + cap;
    if solver.deadline.is_some_and(|end| deadline >= end) {
        return None;
    }
    let position = rollout::Position {
        ctx: &solver.ctx,
        state,
        rows,
        cols,
    };
    let est_deadline = deadline
        .checked_sub(Duration::from_millis(3))
        .unwrap_or(deadline);
    let prior = position
        .estimate(solver.options.threads, est_deadline)
        .and_then(|cells| {
            let (row, col, value) = pcfr::solve(&cells, rows.len(), cols.len(), deadline)?;
            Some(Prior {
                row,
                col,
                value,
                guide_axes: state
                    .sides
                    .iter()
                    .any(|side| crate::engine::actions::legal_bench_switches(side).is_empty()),
                cells,
            })
        });
    let ms = start.elapsed().as_secs_f64() * 1000.;
    solver.stats.gpu_prior_calls.fetch_add(1, Ordering::Relaxed);
    solver
        .stats
        .gpu_prior_ms_bits
        .store(ms.to_bits(), Ordering::Relaxed);
    prior.map(Box::new)
}

pub(crate) use rollout::{
    frozen_continuation_actions, CompletePolicy, CompleteSamplingConfig, CompleteSamplingSummary,
    Position,
};
#[cfg(test)]
mod tests;
