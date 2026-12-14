use super::*;
impl ActiveSubList {
    // Every subscriber has the group's fixed dimension (up to twelve
    // inline coordinates). Only oversized rosters can have spilled entries.
    pub(in crate::solver::dominance::joint) fn retained(&self) -> usize {
        use crate::solver::memory_report::{spill, vec_bytes};
        let mut bytes = vec_bytes(&self.hot) + vec_bytes(&self.cold);
        if self.cold.first().is_some_and(|e| e.vec.spilled()) {
            bytes += self.cold.iter().map(|e| spill(&e.vec)).sum::<usize>();
        }
        bytes
    }
    pub(in crate::solver::dominance::joint) fn heap_bytes(&self) -> usize {
        use crate::solver::memory_report::{spill, vec_bytes};
        vec_bytes(&self.hot)
            + vec_bytes(&self.cold)
            + spill(&self.max_vec)
            + spill(&self.min_vec)
            + self
                .cold
                .iter()
                .map(|entry| spill(&entry.vec))
                .sum::<usize>()
    }
}
impl ConcreteWatchList {
    // Every subscriber has the group's fixed dimension (up to twelve
    // inline coordinates). Only oversized rosters can have spilled entries.
    pub(in crate::solver::dominance::joint) fn retained(&self) -> usize {
        use crate::solver::memory_report::{spill, vec_bytes};
        let mut bytes = vec_bytes(&self.hot) + vec_bytes(&self.cold);
        if self.cold.first().is_some_and(|e| e.vec.spilled()) {
            bytes += self.cold.iter().map(|e| spill(&e.vec)).sum::<usize>();
        }
        bytes
    }
    pub(in crate::solver::dominance::joint) fn heap_bytes(&self, watchers: &mut usize) -> usize {
        use crate::solver::memory_report::{spill, vec_bytes};
        *watchers += self.cold.len();
        vec_bytes(&self.hot)
            + vec_bytes(&self.cold)
            + spill(&self.max_vec)
            + spill(&self.min_vec)
            + self
                .cold
                .iter()
                .map(|entry| spill(&entry.vec))
                .sum::<usize>()
    }
}
impl CornerWatchList {
    // Every subscriber has the group's fixed dimension (up to twelve
    // inline coordinates). Only oversized rosters can have spilled entries.
    pub(in crate::solver::dominance::joint) fn retained(&self) -> usize {
        use crate::solver::memory_report::{spill, vec_bytes};
        let mut bytes = vec_bytes(&self.hot) + vec_bytes(&self.cold);
        if self.cold.first().is_some_and(|e| e.vec.spilled()) {
            bytes += self.cold.iter().map(|e| spill(&e.vec)).sum::<usize>();
        }
        bytes
    }
    pub(in crate::solver::dominance::joint) fn heap_bytes(&self, watchers: &mut usize) -> usize {
        use crate::solver::memory_report::{spill, vec_bytes};
        *watchers += self.cold.len();
        vec_bytes(&self.hot)
            + vec_bytes(&self.cold)
            + spill(&self.env)
            + self
                .cold
                .iter()
                .map(|entry| spill(&entry.vec))
                .sum::<usize>()
    }
}
