//! Immutable HP distributions shared by Cartesian products and contiguous splits.
use super::AxisMonoMode;
use crate::state::{HpDist, HpEntry};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct MultiHpAxis {
    entries: Arc<[HpEntry]>,
    start: u32,
    len: u32,
    pub side: u8,
    pub poke_idx: u8,
    pub mode: AxisMonoMode,
    flags: u8,
}

impl MultiHpAxis {
    const NO_LOWER: u8 = 1;
    const NO_UPPER: u8 = 2;

    pub fn new(
        side: u8,
        poke_idx: u8,
        entries: HpDist,
        mode: AxisMonoMode,
        no_lower_cond: bool,
        no_upper_cond: bool,
    ) -> Self {
        Self {
            len: entries.len().try_into().expect("HP distribution length"),
            entries: Arc::from(entries.as_slice()),
            start: 0,
            side,
            poke_idx,
            mode,
            flags: (u8::from(no_lower_cond) * Self::NO_LOWER)
                | (u8::from(no_upper_cond) * Self::NO_UPPER),
        }
    }

    pub fn no_lower_cond(&self) -> bool {
        self.flags & Self::NO_LOWER != 0
    }
    pub fn no_upper_cond(&self) -> bool {
        self.flags & Self::NO_UPPER != 0
    }

    pub(crate) fn backing(&self) -> &Arc<[HpEntry]> {
        &self.entries
    }

    pub fn entries(&self) -> &[HpEntry] {
        let start = self.start as usize;
        &self.entries[start..start + self.len as usize]
    }

    pub fn subrange(&self, rel_start: usize, rel_len: usize) -> Self {
        assert!(rel_start <= self.len as usize && rel_len <= self.len as usize - rel_start);
        Self {
            start: self.start + rel_start as u32,
            len: rel_len as u32,
            ..self.clone()
        }
    }

    pub fn singleton(&self, index: usize) -> Self {
        self.subrange(index, 1)
    }

    /// The selected entries may have holes in the source distribution.
    pub fn from_selected_entries(&self, entries: HpDist) -> Self {
        Self::new(
            self.side,
            self.poke_idx,
            entries,
            self.mode,
            self.no_lower_cond(),
            self.no_upper_cond(),
        )
    }
}
