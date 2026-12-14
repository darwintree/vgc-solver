//! Coordinate publications, owned by the node matrix write lock. A group's
//! live bounds can differ from the last publication of any of its members.

use super::{CellGroupId, DEFAULT_LOWER, DEFAULT_UPPER};
use crate::solver::memory_report::vec_bytes;

pub(super) const PAGE: usize = 32;
pub(super) const DENSE_LIMIT: usize = 128;
const UNKNOWN: [f64; 2] = [DEFAULT_LOWER, DEFAULT_UPPER];
const CELL_GROUP_NONE: u32 = 0;
type Coord = (u16, u16, CellGroupId);

#[derive(Debug)]
pub(crate) enum CellStorage {
    Dense(DenseCells),
    Sparse(SparseCells),
}

#[derive(Debug)]
pub(crate) struct DenseCells {
    pub lower_matrix: Vec<f64>,
    pub upper_matrix: Vec<f64>,
    cell_group: Vec<u32>,
}

#[derive(Debug)]
pub(crate) struct SparseCells {
    // Zero or a one-based index into both populated_coords and synced.
    pages: Box<[Option<Box<[u32; PAGE]>>]>,
    allocated_pages: usize,
    synced: Vec<[f64; 2]>,
    row_counts: Box<[u32]>,
    col_counts: Box<[u32]>,
}

/// Hot loops dispatch once, so dense scans index the slices directly.
pub(crate) trait CellRead {
    fn bounds(&self, idx: usize) -> [f64; 2];
    fn group_id(&self, idx: usize, coords: &[Coord]) -> Option<CellGroupId>;
    fn dense_side(&self, k: usize) -> Option<&[f64]>;
    fn for_each_synced(
        &self,
        coords: &[Coord],
        n: usize,
        visit: impl FnMut(usize, usize, [f64; 2]),
    );
}

impl DenseCells {
    fn new(count: usize) -> Self {
        Self {
            lower_matrix: vec![DEFAULT_LOWER; count],
            upper_matrix: vec![DEFAULT_UPPER; count],
            cell_group: vec![CELL_GROUP_NONE; count],
        }
    }

    fn set(&mut self, idx: usize, [lo, hi]: [f64; 2]) {
        self.lower_matrix[idx] = lo;
        self.upper_matrix[idx] = hi;
    }
}

impl CellRead for DenseCells {
    #[inline]
    fn bounds(&self, idx: usize) -> [f64; 2] {
        [self.lower_matrix[idx], self.upper_matrix[idx]]
    }

    #[inline]
    fn group_id(&self, idx: usize, _: &[Coord]) -> Option<CellGroupId> {
        self.cell_group[idx].checked_sub(1)
    }

    fn for_each_synced(
        &self,
        coords: &[Coord],
        n: usize,
        mut visit: impl FnMut(usize, usize, [f64; 2]),
    ) {
        for &(i, j, _) in coords {
            let (i, j) = (i as usize, j as usize);
            visit(i, j, self.bounds(i * n + j));
        }
    }

    fn dense_side(&self, k: usize) -> Option<&[f64]> {
        Some([self.lower_matrix.as_slice(), self.upper_matrix.as_slice()][k])
    }
}

impl SparseCells {
    #[inline]
    fn slot(&self, idx: usize) -> Option<usize> {
        let page = self.pages[idx / PAGE].as_ref()?;
        page[idx % PAGE].checked_sub(1).map(|s| s as usize)
    }

    pub(crate) fn row_full(&self, i: usize) -> bool {
        self.row_counts[i] as usize == self.col_counts.len()
    }

    pub(crate) fn col_full(&self, j: usize) -> bool {
        self.col_counts[j] as usize == self.row_counts.len()
    }
}

impl CellRead for SparseCells {
    #[inline]
    fn bounds(&self, idx: usize) -> [f64; 2] {
        self.slot(idx).map_or(UNKNOWN, |s| self.synced[s])
    }

    #[inline]
    fn group_id(&self, idx: usize, coords: &[Coord]) -> Option<CellGroupId> {
        self.slot(idx).map(|s| coords[s].2)
    }

    fn for_each_synced(
        &self,
        coords: &[Coord],
        _: usize,
        mut visit: impl FnMut(usize, usize, [f64; 2]),
    ) {
        for (&(i, j, _), &bounds) in coords.iter().zip(&self.synced) {
            visit(i as usize, j as usize, bounds);
        }
    }

    fn dense_side(&self, _: usize) -> Option<&[f64]> {
        None
    }
}

impl CellStorage {
    pub(super) fn new(m: usize, n: usize, root: bool) -> Self {
        let count = m * n;
        if root || count <= DENSE_LIMIT {
            return Self::Dense(DenseCells::new(count));
        }
        Self::Sparse(SparseCells {
            pages: (0..count.div_ceil(PAGE)).map(|_| None).collect(),
            allocated_pages: 0,
            synced: Vec::new(),
            row_counts: vec![0; m].into_boxed_slice(),
            col_counts: vec![0; n].into_boxed_slice(),
        })
    }

    pub(crate) fn dense(&self) -> &DenseCells {
        let Self::Dense(d) = self else {
            panic!("root matrix must be dense")
        };
        d
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::Dense(d) => {
                vec_bytes(&d.cell_group) + vec_bytes(&d.lower_matrix) + vec_bytes(&d.upper_matrix)
            }
            Self::Sparse(s) => {
                size_of_val(&*s.pages)
                    + s.allocated_pages * size_of::<[u32; PAGE]>()
                    + vec_bytes(&s.synced)
                    + size_of_val(&*s.row_counts)
                    + size_of_val(&*s.col_counts)
            }
        }
    }

    #[inline]
    pub(crate) fn bounds(&self, idx: usize) -> [f64; 2] {
        match self {
            Self::Dense(d) => d.bounds(idx),
            Self::Sparse(s) => s.bounds(idx),
        }
    }

    #[inline]
    pub(super) fn group_id(&self, idx: usize, coords: &[Coord]) -> Option<CellGroupId> {
        match self {
            Self::Dense(d) => d.group_id(idx, coords),
            Self::Sparse(s) => s.group_id(idx, coords),
        }
    }

    pub(crate) fn for_each_synced(
        &self,
        coords: &[Coord],
        n: usize,
        visit: impl FnMut(usize, usize, [f64; 2]),
    ) {
        match self {
            Self::Dense(d) => d.for_each_synced(coords, n, visit),
            Self::Sparse(s) => s.for_each_synced(coords, n, visit),
        }
    }

    pub(crate) fn publish(&mut self, idx: usize, bounds: [f64; 2]) {
        match self {
            Self::Dense(d) => d.set(idx, bounds),
            Self::Sparse(s) => {
                let slot = s
                    .slot(idx)
                    .expect("publication requires a populated coordinate");
                s.synced[slot] = bounds;
            }
        }
    }

    /// Called once per newly attached coordinate, including folded siblings.
    pub(super) fn attach(&mut self, idx: usize, coords: &[Coord]) {
        let &(i, j, gid) = coords.last().unwrap();
        let encoded = gid.checked_add(1).expect("cell group ID overflow");
        let s = match self {
            Self::Dense(d) => {
                d.cell_group[idx] = encoded;
                return;
            }
            Self::Sparse(s) => s,
        };
        debug_assert_eq!(s.synced.len() + 1, coords.len());
        let page = s.pages[idx / PAGE].get_or_insert_with(|| {
            s.allocated_pages += 1;
            Box::new([0; PAGE])
        });
        page[idx % PAGE] = u32::try_from(coords.len()).expect("cell slot overflow");
        s.synced.push(UNKNOWN);
        s.row_counts[i as usize] += 1;
        s.col_counts[j as usize] += 1;
    }

    pub(super) fn growth(&self, coords: impl Iterator<Item = usize>) -> usize {
        let Self::Sparse(s) = self else { return 0 };
        let mut missing = rustc_hash::FxHashSet::default();
        let mut count = 0;
        for idx in coords {
            count += 1;
            if s.pages[idx / PAGE].is_none() {
                missing.insert(idx / PAGE);
            }
        }
        missing.len() * size_of::<[u32; PAGE]>() + super::publication::growth(&s.synced, count)
    }

    pub(crate) fn promote(
        &mut self,
        coords: &[Coord],
        budget: Option<&crate::solver::search::Advance>,
    ) {
        let Self::Sparse(s) = self else { return };
        let n = s.col_counts.len();
        let count = s.row_counts.len() * n;
        if coords.len() * 5 >= count * 2 {
            // Copy publications, never the pending group endpoints. Dirty
            // groups and atomic guards belong to separate storage.
            if let Some(run) = budget {
                let before = size_of_val(&*s.pages)
                    + s.allocated_pages * size_of::<[u32; PAGE]>()
                    + vec_bytes(&s.synced)
                    + size_of_val(&*s.row_counts)
                    + size_of_val(&*s.col_counts);
                let after = count * (size_of::<u32>() + 2 * size_of::<f64>());
                if after > before {
                    if !run.admit(after - before) {
                        return;
                    }
                } else {
                    run.memory.resize(before, after);
                }
            }
            let mut dense = DenseCells::new(count);
            for (&(i, j, gid), &bounds) in coords.iter().zip(&s.synced) {
                let idx = i as usize * n + j as usize;
                dense.cell_group[idx] = gid + 1;
                dense.set(idx, bounds);
            }
            *self = Self::Dense(dense);
        }
    }
}
