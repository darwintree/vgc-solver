//! Bounded matrix cells, equivalence groups and per-cell concurrency state.
//!
//! Mirrors the BoundedCell / CellEquivClass / NodeMatrix structures in
//! src/bounded/types.ts and src/bounded-solver.ts.

use crate::solver::pp_domain::{PpDomainId, PpVector, Requirements};
use std::sync::atomic::{AtomicI32, AtomicU32};
use std::sync::Arc;

use smallvec::SmallVec;

use crate::solver::matrix::MatrixSolution;
use crate::solver::signatures::MonotoneBoxData;
use crate::state::PersistentState;

use super::{CellGroupId, NodeId, DEFAULT_LOWER, DEFAULT_UPPER};

use super::storage::CellStorage;

/// One transition outcome inside a matrix cell.
#[derive(Debug, Clone)]
pub struct BoundedOutcome {
    /// Stable per-group outcome identifier (0 = unset in standalone unit tests).
    pub uid: u32,
    pub probability: f64,
    pub utility: Option<f64>,
    pub child: Option<NodeId>,
    pub upper_child: Option<NodeId>,
    pub box_data: Option<Arc<MonotoneBoxData>>,
    pub faint_mask: u16,
    pub(crate) pp_alive: Option<u32>,
    pub lower_req_no_faint_mask: u16,
    pub lower_req_no_drain: bool,
    pub upper_req_no_faint_mask: u16,
    pub upper_req_no_drain: bool,
    pub lazy_snapshot: Option<Arc<PersistentState>>,
    pub lazy_lower: Option<f64>,
    pub lazy_upper: Option<f64>,
    pub lazy_lower_pp_domain: PpDomainId,
    pub lazy_lower_depth: u16,
    pub lazy_upper_pp_domain: PpDomainId,
    pub lazy_upper_depth: u16,
    pub lazy_lower_faint_mask: u16,
    pub lazy_lower_used_drain: bool,
    pub lazy_upper_faint_mask: u16,
    pub lazy_upper_used_drain: bool,
    pub valid_box_lower: Option<f64>,
    pub valid_box_lower_pp_domain: PpDomainId,
    pub valid_box_lower_depth: u16,
    pub valid_box_lower_faint_mask: u16,
    pub valid_box_lower_used_drain: bool,
    pub valid_box_upper: Option<f64>,
    pub valid_box_upper_pp_domain: PpDomainId,
    pub valid_box_upper_depth: u16,
    pub valid_box_upper_faint_mask: u16,
    pub valid_box_upper_used_drain: bool,
}

impl BoundedOutcome {
    /// Permission to query a corner does not imply it was resolved.
    pub fn has_lazy_corner(&self, is_lower: bool) -> bool {
        self.box_data.is_some()
            && if is_lower {
                self.child.is_none() && self.lazy_lower.is_some()
            } else {
                self.upper_child.is_none() && self.lazy_upper.is_some()
            }
    }

    pub fn has_corner(&self, is_lower: bool) -> bool {
        let child = if is_lower {
            self.child
        } else {
            self.upper_child
        };
        self.box_data.is_some() && (child.is_some() || self.has_lazy_corner(is_lower))
    }

    fn base(probability: f64, faint_mask: u16) -> Self {
        Self {
            uid: 0,
            probability,
            utility: None,
            child: None,
            upper_child: None,
            box_data: None,
            faint_mask,
            pp_alive: None,
            lower_req_no_faint_mask: 0,
            lower_req_no_drain: false,
            upper_req_no_faint_mask: 0,
            upper_req_no_drain: false,
            lazy_snapshot: None,
            lazy_lower: None,
            lazy_upper: None,
            lazy_lower_pp_domain: PpDomainId::SOURCE_ONLY,
            lazy_lower_depth: 0,
            lazy_upper_pp_domain: PpDomainId::SOURCE_ONLY,
            lazy_upper_depth: 0,
            lazy_lower_faint_mask: 0,
            lazy_lower_used_drain: false,
            lazy_upper_faint_mask: 0,
            lazy_upper_used_drain: false,
            valid_box_lower: None,
            valid_box_lower_pp_domain: PpDomainId::SOURCE_ONLY,
            valid_box_lower_depth: 0,
            valid_box_lower_faint_mask: 0,
            valid_box_lower_used_drain: false,
            valid_box_upper: None,
            valid_box_upper_pp_domain: PpDomainId::SOURCE_ONLY,
            valid_box_upper_depth: 0,
            valid_box_upper_faint_mask: 0,
            valid_box_upper_used_drain: false,
        }
    }

    /// Copies the lower lazy bounds from a dominance snapshot.
    pub fn write_lazy_lower(&mut self, snap: &crate::solver::dominance::LazySnapshotBounds) {
        self.lazy_lower = Some(snap.lower);
        self.lazy_lower_pp_domain = snap.lower_pp_domain;
        self.lazy_lower_depth = snap.lower_depth;
        self.lazy_lower_faint_mask = snap.lower_faint_mask;
        self.lazy_lower_used_drain = snap.lower_used_drain;
    }

    /// Copies the upper lazy bounds from a dominance snapshot.
    pub fn write_lazy_upper(&mut self, snap: &crate::solver::dominance::LazySnapshotBounds) {
        self.lazy_upper = Some(snap.upper);
        self.lazy_upper_pp_domain = snap.upper_pp_domain;
        self.lazy_upper_depth = snap.upper_depth;
        self.lazy_upper_faint_mask = snap.upper_faint_mask;
        self.lazy_upper_used_drain = snap.upper_used_drain;
    }

    /// Copies both lazy bounds from a dominance snapshot.
    pub fn write_lazy_both(&mut self, snap: &crate::solver::dominance::LazySnapshotBounds) {
        self.write_lazy_lower(snap);
        self.write_lazy_upper(snap);
    }

    pub fn terminal(prob: f64, utility: f64, faint_mask: u16) -> Self {
        Self {
            utility: Some(utility),
            ..Self::base(prob, faint_mask)
        }
    }

    pub fn concrete_interned(prob: f64, child: NodeId, faint_mask: u16) -> Self {
        Self {
            child: Some(child),
            ..Self::base(prob, faint_mask)
        }
    }

    pub fn concrete_lazy(
        prob: f64,
        state: impl Into<Arc<PersistentState>>,
        faint_mask: u16,
    ) -> Self {
        Self {
            lazy_snapshot: Some(state.into()),
            ..Self::base(prob, faint_mask)
        }
    }

    pub fn monotone_box(data: Arc<MonotoneBoxData>) -> Self {
        let prob = data.prob;
        let faint_mask = data.faint_mask;
        let lower_req_no_faint_mask = data.lower_req_no_faint_mask;
        let lower_req_no_drain = data.lower_req_no_drain;
        let upper_req_no_faint_mask = data.upper_req_no_faint_mask;
        let upper_req_no_drain = data.upper_req_no_drain;
        Self {
            box_data: Some(data),
            lower_req_no_faint_mask,
            lower_req_no_drain,
            upper_req_no_faint_mask,
            upper_req_no_drain,
            ..Self::base(prob, faint_mask)
        }
    }
}

#[derive(Debug)]
pub struct CellCoord {
    pub i: u16,
    pub j: u16,
    pub probes: AtomicU32,
}

/// All matrix cells sharing one transition outcome list.
#[derive(Debug)]
pub struct CellEquivClass {
    pub id: CellGroupId,
    pub outcomes: Option<Vec<BoundedOutcome>>,
    pub remaining_probability: f64,
    pub lower: f64,
    pub upper: f64,
    // All coordinates use this node's roster. Normalize only at publication.
    pub(crate) pp_proofs: [Requirements; 2],
    pub(crate) pp_cost: Option<PpVector>,
    pub lower_depth: u16,
    pub upper_depth: u16,
    pub lower_faint_mask: u16,
    pub lower_used_drain: bool,
    pub upper_faint_mask: u16,
    pub upper_used_drain: bool,
    pub probes: AtomicU32,
    pub row: u16,
    pub col: u16,
    pub dirty: bool,
    pub needs_sync: bool,
    pub next_outcome_uid: u32,
    pub(crate) backing_bytes: usize,
    pub coords: SmallVec<[CellCoord; 4]>,
}

impl CellEquivClass {
    pub fn new(id: CellGroupId, row: u16, col: u16) -> Self {
        Self {
            id,
            outcomes: None,
            remaining_probability: 0.0,
            lower: DEFAULT_LOWER,
            upper: DEFAULT_UPPER,
            pp_proofs: [Requirements::BLOCKED; 2],
            pp_cost: None,
            lower_depth: 0,
            upper_depth: 0,
            lower_faint_mask: 0,
            lower_used_drain: false,
            upper_faint_mask: 0,
            upper_used_drain: false,
            probes: AtomicU32::new(0),
            row,
            col,
            dirty: false,
            needs_sync: false,
            next_outcome_uid: 1,
            backing_bytes: 0,
            coords: SmallVec::new(),
        }
    }

    pub fn alloc_outcome_uid(&mut self) -> u32 {
        let uid = self.next_outcome_uid;
        self.next_outcome_uid = uid.checked_add(1).expect("outcome UID exhausted");
        uid
    }
}

/// Cached sparse positive support of a `MatrixSolution` stored on `NodeMatrix`.
///
/// Avoids rescanning dense `m`/`n` strategy vectors on every worker descent and
/// every backup refresh.
#[derive(Debug, Clone)]
pub struct SparseSupport {
    pub p1: SmallVec<[(usize, f64); 4]>,
    pub p2: SmallVec<[(usize, f64); 4]>,
    /// True when the stored solution satisfied `CERT_ROUND_EPS` on both axes at
    /// creation, enabling exact O(|changed on support|) monotone reuse checks.
    pub cert_tight: bool,
}

/// Row-major matrix of equivalence groups for one search node.
#[derive(Debug)]
pub struct NodeMatrix {
    pub(crate) memory: Option<Arc<crate::solver::memory_budget::MemoryBudget>>,
    pub m: usize,
    pub n: usize,
    pub(crate) cells: CellStorage,
    pub groups: Vec<CellEquivClass>,
    pub populated_coords: Vec<(u16, u16, CellGroupId)>,
    pub dirty_groups: Vec<CellGroupId>,
    pub full_refresh_needed: bool,
    /// True once `refresh_node` has published the group endpoints.
    pub flat_synced: bool,
    pub dirty_row_flags: Vec<u8>,
    pub dirty_row_list: Vec<u16>,
    pub dirty_col_flags: Vec<u8>,
    pub dirty_col_list: Vec<u16>,
    pub row_floor: Vec<f64>,
    pub row_opt_floor: Vec<f64>,
    pub row_lower_sum: Vec<f64>,
    pub col_ceil: Vec<f64>,
    pub col_opt_ceil: Vec<f64>,
    pub col_upper_sum: Vec<f64>,
    /// Scheduling only. Responses that still pin a pure certificate to ±1.
    pub row_blockers: Vec<usize>,
    pub col_blockers: Vec<usize>,
    pub row_opaque_probes: Vec<AtomicI32>,
    pub col_opaque_probes: Vec<AtomicI32>,
    pub row_stall_probes: Vec<AtomicI32>,
    pub col_stall_probes: Vec<AtomicI32>,
    pub(crate) prior: Option<Box<crate::solver::prior::Prior>>,
    pub local_visit_turn: AtomicU32,
    pub best_pure_row_floor: f64,
    pub best_pure_col_ceil: f64,
    pub lower_solution: Option<MatrixSolution>,
    pub upper_solution: Option<MatrixSolution>,
    pub lower_support: Option<SparseSupport>,
    pub upper_support: Option<SparseSupport>,
}

impl NodeMatrix {
    pub(crate) fn axis_bytes(&self) -> usize {
        use crate::solver::memory_report::{spill, vec_bytes};
        let mut bytes = vec_bytes(&self.row_floor)
            + vec_bytes(&self.row_opt_floor)
            + vec_bytes(&self.row_lower_sum)
            + vec_bytes(&self.col_ceil)
            + vec_bytes(&self.col_opt_ceil)
            + vec_bytes(&self.col_upper_sum)
            + vec_bytes(&self.row_blockers)
            + vec_bytes(&self.col_blockers)
            + vec_bytes(&self.row_opaque_probes)
            + vec_bytes(&self.col_opaque_probes)
            + vec_bytes(&self.row_stall_probes)
            + vec_bytes(&self.col_stall_probes)
            + vec_bytes(&self.dirty_row_flags)
            + vec_bytes(&self.dirty_col_flags)
            + vec_bytes(&self.dirty_row_list)
            + vec_bytes(&self.dirty_col_list);
        for solution in self.lower_solution.iter().chain(&self.upper_solution) {
            bytes += vec_bytes(&solution.p1) + vec_bytes(&solution.p2);
        }
        for support in self.lower_support.iter().chain(&self.upper_support) {
            bytes += spill(&support.p1) + spill(&support.p2);
        }
        if let Some(prior) = self.prior.as_deref() {
            bytes += size_of_val(prior)
                + vec_bytes(&prior.row)
                + vec_bytes(&prior.col)
                + vec_bytes(&prior.cells);
        }
        bytes
    }

    pub fn new(m: usize, n: usize) -> Self {
        Self::for_node(m, n, false)
    }

    pub(crate) fn for_node(m: usize, n: usize, root: bool) -> Self {
        Self {
            m,
            n,
            memory: None,
            cells: CellStorage::new(m, n, root),
            groups: Vec::new(),
            populated_coords: Vec::new(),
            dirty_groups: Vec::new(),
            full_refresh_needed: false,
            flat_synced: false,
            dirty_row_flags: vec![0; m],
            dirty_row_list: Vec::new(),
            dirty_col_flags: vec![0; n],
            dirty_col_list: Vec::new(),
            row_floor: vec![if n > 0 { DEFAULT_LOWER } else { f64::INFINITY }; m],
            row_opt_floor: vec![if n > 0 { DEFAULT_UPPER } else { f64::INFINITY }; m],
            row_lower_sum: vec![DEFAULT_LOWER * n as f64; m],
            col_ceil: vec![
                if m > 0 {
                    DEFAULT_UPPER
                } else {
                    f64::NEG_INFINITY
                };
                n
            ],
            col_opt_ceil: vec![
                if m > 0 {
                    DEFAULT_LOWER
                } else {
                    f64::NEG_INFINITY
                };
                n
            ],
            col_upper_sum: vec![DEFAULT_UPPER * m as f64; n],
            row_blockers: vec![n; m],
            col_blockers: vec![m; n],
            row_opaque_probes: (0..m).map(|_| AtomicI32::new(0)).collect(),
            col_opaque_probes: (0..n).map(|_| AtomicI32::new(0)).collect(),
            row_stall_probes: (0..m).map(|_| AtomicI32::new(0)).collect(),
            col_stall_probes: (0..n).map(|_| AtomicI32::new(0)).collect(),
            prior: None,
            local_visit_turn: AtomicU32::new(0),
            best_pure_row_floor: if m > 0 && n > 0 {
                DEFAULT_LOWER
            } else {
                f64::NEG_INFINITY
            },
            best_pure_col_ceil: if m > 0 && n > 0 {
                DEFAULT_UPPER
            } else {
                f64::INFINITY
            },
            lower_solution: None,
            upper_solution: None,
            lower_support: None,
            upper_support: None,
        }
    }

    #[inline]
    pub fn idx(&self, i: usize, j: usize) -> usize {
        i * self.n + j
    }

    #[cfg(test)]
    pub(crate) fn set_test_bounds(&mut self, idx: usize, bounds: [f64; 2]) {
        if bounds != [DEFAULT_LOWER, DEFAULT_UPPER] || self.group_id_at(idx).is_some() {
            let (gid, _) = self.get_or_create_group(idx / self.n, idx % self.n);
            let group = self.group_mut(gid);
            [group.lower, group.upper] = bounds;
            self.cells.publish(idx, bounds);
        }
    }

    pub fn group_id(&self, i: usize, j: usize) -> Option<CellGroupId> {
        self.group_id_at(self.idx(i, j))
    }

    #[inline]
    pub(crate) fn group_id_at(&self, idx: usize) -> Option<CellGroupId> {
        self.cells.group_id(idx, &self.populated_coords)
    }

    pub fn group(&self, gid: CellGroupId) -> &CellEquivClass {
        &self.groups[gid as usize]
    }

    pub fn group_mut(&mut self, gid: CellGroupId) -> &mut CellEquivClass {
        &mut self.groups[gid as usize]
    }

    /// Mutable handle to one outcome inside a group's populated cell.
    pub fn outcome_mut(
        &mut self,
        gid: CellGroupId,
        outcome_idx: usize,
    ) -> Option<&mut BoundedOutcome> {
        self.groups
            .get_mut(gid as usize)?
            .outcomes
            .as_mut()?
            .get_mut(outcome_idx)
    }

    /// Shared handle to one outcome inside a group's populated cell.
    pub fn outcome(&self, gid: CellGroupId, outcome_idx: usize) -> Option<&BoundedOutcome> {
        self.groups
            .get(gid as usize)?
            .outcomes
            .as_ref()?
            .get(outcome_idx)
    }

    /// Returns the group for this cell, creating and folding a fresh group if absent.
    pub fn get_or_create_group(&mut self, i: usize, j: usize) -> (CellGroupId, bool) {
        if let Some(gid) = self.group_id(i, j) {
            return (gid, false);
        }
        let gid = self.groups.len() as CellGroupId;
        let group = CellEquivClass::new(gid, i as u16, j as u16);
        let before = self.groups.capacity();
        self.groups.push(group);
        if let Some(memory) = &self.memory {
            memory.add((self.groups.capacity() - before) * size_of::<CellEquivClass>());
        }
        self.fold_equivalent_cell(gid, i, j);
        (gid, true)
    }

    pub fn mark_group_dirty(&mut self, gid: CellGroupId) {
        let group = self.group_mut(gid);
        if !group.dirty {
            group.dirty = true;
            let before = self.dirty_groups.capacity();
            self.dirty_groups.push(gid);
            if let Some(memory) = &self.memory {
                memory.add((self.dirty_groups.capacity() - before) * size_of::<CellGroupId>());
            }
        }
    }

    pub fn mark_row_dirty(&mut self, i: usize) {
        if self.dirty_row_flags[i] == 0 {
            self.dirty_row_flags[i] = 1;
            self.dirty_row_list.push(i as u16);
        }
    }

    pub fn mark_col_dirty(&mut self, j: usize) {
        if self.dirty_col_flags[j] == 0 {
            self.dirty_col_flags[j] = 1;
            self.dirty_col_list.push(j as u16);
        }
    }

    /// Folds an unpopulated cell (i, j) into group gid. Returns true when newly attached.
    pub fn fold_equivalent_cell(&mut self, gid: CellGroupId, i: usize, j: usize) -> bool {
        let before = self.coord_bytes(gid);
        if !self.attach_coord(gid, i, j) {
            return false;
        }
        if let Some(memory) = &self.memory {
            memory.resize(before, self.coord_bytes(gid));
        } else {
            self.cells.promote(&self.populated_coords, None);
        }
        if self.group(gid).coords.len() > 1 {
            self.mark_group_dirty(gid);
        }
        true
    }

    pub(super) fn attach_coord(&mut self, gid: CellGroupId, i: usize, j: usize) -> bool {
        let idx = self.idx(i, j);
        if self.group_id_at(idx).is_some() {
            return false;
        }
        let coord = CellCoord {
            i: i as u16,
            j: j as u16,
            probes: AtomicU32::new(0),
        };
        {
            let group = self.group_mut(gid);
            group.coords.push(coord);
            group.pp_cost = None;
            let sibling = group.coords.len() > 1;
            if sibling {
                group.needs_sync = true;
            }
        };
        self.populated_coords.push((i as u16, j as u16, gid));
        self.cells.attach(idx, &self.populated_coords);
        true
    }
}
