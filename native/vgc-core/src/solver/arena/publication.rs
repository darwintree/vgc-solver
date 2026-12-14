//! Size the structural changes before installing a staged transition. A
//! competing publication invalidates the plan, never the existing group.
use super::{CellCoord, CellEquivClass, CellGroupId, NodeMatrix};
use crate::solver::memory_report::{spill, vec_bytes};

// Vec push grows geometrically. The actual retained capacity is always
// measured again under the owning lock, including the uncapped fast path.
pub(super) fn growth<T>(items: &Vec<T>, extra: usize) -> usize {
    let mut capacity = items.capacity();
    while capacity < items.len() + extra {
        capacity = (capacity * 2).max(if size_of::<T>() > 1024 { 1 } else { 4 });
    }
    (capacity - items.capacity()) * size_of::<T>()
}

impl NodeMatrix {
    pub(super) fn coord_bytes(&self, gid: CellGroupId) -> usize {
        self.cells.heap_bytes() + vec_bytes(&self.populated_coords) + spill(&self.group(gid).coords)
    }

    /// The caller has reserved structural growth under a cap. Settle
    /// against actual capacity once, after folding every equivalent cell.
    pub(crate) fn install_group(
        &mut self,
        mut group: CellEquivClass,
        rows: &[usize],
        cols: &[usize],
        credit: usize,
        mut folded: impl FnMut(usize, usize),
    ) {
        let bytes = |m: &Self| {
            vec_bytes(&m.groups)
                + vec_bytes(&m.populated_coords)
                + vec_bytes(&m.dirty_groups)
                + m.cells.heap_bytes()
        };
        let before = bytes(self);
        let (gid, i, j) = (group.id, group.row as usize, group.col as usize);
        group.dirty = true;
        self.groups.push(group);
        self.dirty_groups.push(gid);
        self.attach_coord(gid, i, j);
        for &row in rows {
            for &col in cols {
                if (row, col) != (i, j) && self.attach_coord(gid, row, col) {
                    folded(row, col);
                }
            }
        }
        let growth = bytes(self) - before + spill(&self.group(gid).coords);
        if let Some(memory) = &self.memory {
            memory.resize(credit, growth);
        }
    }

    pub(crate) fn publication_bytes(
        &self,
        i: usize,
        j: usize,
        rows: &[usize],
        cols: &[usize],
    ) -> usize {
        let siblings = rows
            .iter()
            .flat_map(|&r| cols.iter().map(move |&c| (r, c)))
            .filter(|&pair| pair != (i, j));
        let coords = std::iter::once((i, j))
            .chain(siblings)
            .filter(|&(r, c)| self.group_id(r, c).is_none())
            .map(|(r, c)| self.idx(r, c));
        let n = coords.clone().count();
        let spill = if n > 4 {
            n.next_power_of_two() * size_of::<CellCoord>()
        } else {
            0
        };
        growth(&self.groups, 1)
            + growth(&self.populated_coords, n)
            + growth(&self.dirty_groups, 1)
            + self.cells.growth(coords)
            + spill
    }
}
