//! Cell bounds, expandability and virtual-loss score adjustment.

use rustc_hash::FxHashSet;

use crate::solver::arena::{
    faint_req_violated, BoundedOutcome, ChunkedArena, NodeId, NodeMatrix, CELL_EXPANDING,
    DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, FRONTIER_TIE_EPSILON,
};

use super::FrontierConfig;
use crate::solver::arena::storage::CellRead;

/// Specialize a scan once per locked matrix. The dirty path must see the
/// live group even when a newly folded sibling has no publication yet.
pub(super) struct Scan<'a, C> {
    pub matrix: &'a NodeMatrix,
    cells: &'a C,
    pub clean: bool,
}

impl<'a, C: CellRead> Scan<'a, C> {
    pub fn new(matrix: &'a NodeMatrix, cells: &'a C) -> Self {
        let clean =
            matrix.flat_synced && matrix.dirty_groups.is_empty() && !matrix.full_refresh_needed;
        Self {
            matrix,
            cells,
            clean,
        }
    }

    #[inline]
    pub fn group_id(&self, i: usize, j: usize) -> Option<crate::solver::arena::CellGroupId> {
        self.cells
            .group_id(self.matrix.idx(i, j), &self.matrix.populated_coords)
    }

    #[inline]
    pub fn bounds(&self, i: usize, j: usize) -> (f64, f64) {
        if !self.clean {
            if let Some(gid) = self.group_id(i, j) {
                let g = self.matrix.group(gid);
                return (g.lower, g.upper);
            }
        }
        self.cells.bounds(self.matrix.idx(i, j)).into()
    }

    /// The ranking loop has already checked the interval width.
    pub fn has_live_leaf(
        &self,
        arena: &ChunkedArena,
        i: usize,
        j: usize,
        path: &FxHashSet<NodeId>,
        min_gap: f64,
    ) -> bool {
        let Some(gid) = self.group_id(i, j) else {
            return true;
        };
        let Some(outcomes) = self.matrix.group(gid).outcomes.as_deref() else {
            return true;
        };
        live_outcomes(arena, outcomes, path, min_gap)
    }

    #[inline]
    pub fn is_unexpanded(&self, i: usize, j: usize) -> bool {
        self.group_id(i, j)
            .is_none_or(|gid| self.matrix.group(gid).outcomes.is_none())
    }
}

macro_rules! with_scan {
    // A promoted matrix still has paged counters. Only specialize the
    // dense/dense combination when both independently supply slices.
    ($matrix:expr, $concurrency:expr, |$scan:ident, $counters:ident| $body:expr) => {{
        use $crate::solver::arena::storage::CellStorage;
        use $crate::solver::frontier::scan::Scan;
        let matrix: &$crate::solver::arena::NodeMatrix = $matrix;
        let counters = $concurrency;
        match (&matrix.cells, counters.and_then(|c| c.dense())) {
            (CellStorage::Dense(d), Some(dense)) => {
                let $scan = Scan::new(matrix, d);
                let $counters = Some(&dense);
                $body
            }
            (CellStorage::Dense(d), None) => {
                let $scan = Scan::new(matrix, d);
                let $counters = counters;
                $body
            }
            (CellStorage::Sparse(s), _) => {
                let $scan = Scan::new(matrix, s);
                let $counters = counters;
                $body
            }
        }
    }};
    ($matrix:expr, |$scan:ident| $body:expr) => {{
        use $crate::solver::arena::storage::CellStorage;
        use $crate::solver::frontier::scan::Scan;
        let matrix: &$crate::solver::arena::NodeMatrix = $matrix;
        match &matrix.cells {
            CellStorage::Dense(d) => {
                let $scan = Scan::new(matrix, d);
                $body
            }
            CellStorage::Sparse(s) => {
                let $scan = Scan::new(matrix, s);
                $body
            }
        }
    }};
}
pub(super) use with_scan;

#[inline]
pub(crate) fn cell_bounds(matrix: &NodeMatrix, i: usize, j: usize) -> (f64, f64) {
    with_scan!(matrix, |scan| scan.bounds(i, j))
}

pub(crate) fn is_unexpanded(matrix: &NodeMatrix, i: usize, j: usize) -> bool {
    with_scan!(matrix, |scan| scan.is_unexpanded(i, j))
}

pub(crate) fn box_live_gap(arena: &ChunkedArena, outcome: &BoundedOutcome) -> f64 {
    let has_lo = outcome.has_corner(true);
    let (lo_val, lo_faint, lo_drain) = match outcome.child {
        Some(id) => {
            let s = arena.get(id).bound.read();
            (s.lower, s.lower_faint_mask, s.lower_used_drain)
        }
        None if outcome.has_lazy_corner(true) => (
            outcome.lazy_lower.unwrap_or(DEFAULT_LOWER),
            outcome.lazy_lower_faint_mask,
            outcome.lazy_lower_used_drain,
        ),
        None => (DEFAULT_LOWER, 0, false),
    };
    let lo_bad = has_lo
        && lo_val > DEFAULT_LOWER + EPSILON
        && (faint_req_violated(true, lo_faint, outcome.lower_req_no_faint_mask)
            || (outcome.lower_req_no_drain && lo_drain));

    let has_hi = outcome.has_corner(false);
    let (hi_val, hi_faint, hi_drain) = match outcome.upper_child {
        Some(id) => {
            let s = arena.get(id).bound.read();
            (s.upper, s.upper_faint_mask, s.upper_used_drain)
        }
        None if outcome.has_lazy_corner(false) => (
            outcome.lazy_upper.unwrap_or(DEFAULT_UPPER),
            outcome.lazy_upper_faint_mask,
            outcome.lazy_upper_used_drain,
        ),
        None => (DEFAULT_UPPER, 0, false),
    };
    let hi_bad = has_hi
        && hi_val < DEFAULT_UPPER - EPSILON
        && (faint_req_violated(false, hi_faint, outcome.upper_req_no_faint_mask)
            || (outcome.upper_req_no_drain && hi_drain));

    let lo = if has_lo && !lo_bad {
        lo_val
    } else {
        DEFAULT_LOWER
    }
    .max(outcome.valid_box_lower.unwrap_or(DEFAULT_LOWER));
    let hi = if has_hi && !hi_bad {
        hi_val
    } else {
        DEFAULT_UPPER
    }
    .min(outcome.valid_box_upper.unwrap_or(DEFAULT_UPPER));
    hi - lo
}

pub(crate) fn can_expand_cell(
    arena: &ChunkedArena,
    matrix: &NodeMatrix,
    i: usize,
    j: usize,
    path: &FxHashSet<NodeId>,
    min_gap: f64,
) -> bool {
    with_scan!(matrix, |scan| {
        let (lo, hi) = scan.bounds(i, j);
        hi - lo > min_gap && scan.has_live_leaf(arena, i, j, path, min_gap)
    })
}

fn live_outcomes(
    arena: &ChunkedArena,
    outcomes: &[BoundedOutcome],
    path: &FxHashSet<NodeId>,
    min_gap: f64,
) -> bool {
    // Native turns are single-pass. Discarded mass widens the certificate
    // but only retained successors can be refined after publication.
    for outcome in outcomes {
        if outcome.utility.is_some() {
            continue;
        }
        if let Some(box_data) = outcome.box_data.as_ref() {
            if box_live_gap(arena, outcome) <= min_gap {
                continue;
            }
            let lo_live = outcome.child.is_some_and(|id| {
                !path.contains(&id) && arena.get(id).bound.read().width() > min_gap
            }) || outcome.has_lazy_corner(true);
            let hi_live = outcome.upper_child.is_some_and(|id| {
                !path.contains(&id) && arena.get(id).bound.read().width() > min_gap
            }) || outcome.has_lazy_corner(false);
            let splittable =
                box_data.tail.is_some() || box_data.axes.iter().any(|a| a.entries().len() > 1);
            if lo_live || hi_live || splittable {
                return true;
            }
            continue;
        }
        if let Some(child_id) = outcome.child {
            if !path.contains(&child_id) && arena.get(child_id).bound.read().width() > min_gap {
                return true;
            }
        } else if outcome.lazy_snapshot.is_some() {
            let gap = outcome.lazy_upper.unwrap_or(DEFAULT_UPPER)
                - outcome.lazy_lower.unwrap_or(DEFAULT_LOWER);
            if gap > min_gap {
                return true;
            }
        }
    }
    false
}

/// Applies virtual-loss damping and deterministic tie diversification.
pub(crate) fn adjust_score(
    config: &FrontierConfig,
    concurrency: Option<&impl crate::solver::arena::concurrency::CounterRead>,
    i: usize,
    j: usize,
    score: f64,
) -> f64 {
    if !config.virtual_loss {
        return score;
    }
    let Some(conc) = concurrency else {
        return score;
    };
    let mut adjusted = score;
    if conc.load_state(i, j) == CELL_EXPANDING {
        adjusted *= 0.05;
    }
    let in_flight = conc.get_in_flight(i, j) as f64;
    if in_flight > 0.0 {
        adjusted /= 1.0 + in_flight;
    }
    adjusted
}

/// Deterministic sibling diversification for exact score ties.
pub(crate) fn tie_break(config: &FrontierConfig, i: usize, j: usize) -> u64 {
    if !config.virtual_loss {
        return 0;
    }
    let mixed = (i as u64)
        .wrapping_mul(31)
        .wrapping_add((j as u64).wrapping_mul(17))
        .wrapping_add(config.worker_id as u64);
    // SplitMix64 finaliser keeps adjacent coordinates well separated.
    let mut z = mixed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// True when `a` should beat `b` on a tie, given their deterministic hashes.
pub(crate) fn tie_prefers(a: (f64, u64), b: (f64, u64)) -> bool {
    if (a.0 - b.0).abs() <= FRONTIER_TIE_EPSILON {
        return a.1 > b.1;
    }
    a.0 > b.0
}
