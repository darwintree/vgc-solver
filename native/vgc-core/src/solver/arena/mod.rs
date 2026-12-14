//! Concurrent solver arena with nodes, a sharded transposition table,
//! seqlock bounds, cell equivalence classes and the PP template cache.
//!
//! Mirrors the bounded-solver constants and monotone update rules in
//! src/bounded/types.ts and src/bounded-solver.ts.

pub mod cell;
pub(crate) mod concurrency;
pub mod node;
pub mod pp_cache;
mod publication;
pub mod seqlock;
pub(crate) mod storage;

#[cfg(test)]
mod tests;

/// Sum tolerance when validating a probability distribution.
pub const PROBABILITY_SUM_TOLERANCE: f64 = 1e-9;
/// Default conservative lower bound before a node is certified.
pub const DEFAULT_LOWER: f64 = -1.0;
/// Default conservative upper bound before a node is certified.
pub const DEFAULT_UPPER: f64 = 1.0;
/// Smallest meaningful monotone improvement.
pub const EPSILON: f64 = 1e-12;
/// Tie tolerance when selecting a frontier cell.
pub const FRONTIER_TIE_EPSILON: f64 = 1e-9;

pub const MAX_ND_GROUP_NODES: usize = 256;
pub const MAX_ND_FRONTIER: usize = 64;
pub const MAX_JOINT_WITNESSES: usize = 256;
pub const MAX_JOINT_ACTIVE_NODES: usize = 4096;
pub const MAX_JOINT_LAZY_WATCHERS: usize = 16384;
pub const MAX_EXACT_LAZY_WATCHERS_TOTAL: usize = 262144;
pub const TW_P1_BIT: u16 = 1 << 12;
pub const TW_P2_BIT: u16 = 1 << 13;
pub const ALL_ADJ_P1_BIT: u16 = 1 << 14;
pub const ALL_ADJ_P2_BIT: u16 = 1 << 15;

/// True when `faint_mask` violates any requirement packed in `req`.
/// For `is_lower`, `req` holds strict side-0 survival bits in `0..6` and
/// `NoAllAdjSelf` side-0 poke bits in `6..12`.
/// For `!is_lower`, `req` holds strict side-1 survival bits in `6..12` and
/// `NoAllAdjSelf` side-1 poke bits in `0..6`.
#[inline]
pub fn faint_req_violated(is_lower: bool, faint_mask: u16, req: u16) -> bool {
    if req == 0 {
        return false;
    }
    if is_lower {
        let strict = req & 0x003F;
        if (faint_mask & strict) != 0 {
            return true;
        }
        let all_adj = (req >> 6) & 0x003F;
        all_adj != 0 && (faint_mask & ALL_ADJ_P1_BIT) != 0 && (faint_mask & all_adj) != 0
    } else {
        let strict = req & 0x0FC0;
        if (faint_mask & strict) != 0 {
            return true;
        }
        let all_adj = (req & 0x003F) << 6;
        all_adj != 0 && (faint_mask & ALL_ADJ_P2_BIT) != 0 && (faint_mask & all_adj) != 0
    }
}

/// Exact violated pokemon bits (`0..6` for lower, `6..12` for upper) for box splitting.
#[inline]
pub fn faint_req_violation_bits(is_lower: bool, faint_mask: u16, req: u16) -> u16 {
    if req == 0 {
        return 0;
    }
    if is_lower {
        let strict = req & 0x003F;
        let all_adj = (req >> 6) & 0x003F;
        let mut viol = faint_mask & strict;
        if all_adj != 0 && (faint_mask & ALL_ADJ_P1_BIT) != 0 {
            viol |= faint_mask & all_adj;
        }
        viol
    } else {
        let strict = req & 0x0FC0;
        let all_adj = (req & 0x003F) << 6;
        let mut viol = faint_mask & strict;
        if all_adj != 0 && (faint_mask & ALL_ADJ_P2_BIT) != 0 {
            viol |= faint_mask & all_adj;
        }
        viol
    }
}

/// Stable slot index into a node arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub u32);

/// Index of an equivalence class within a node matrix groups vector.
pub type CellGroupId = u32;

pub use cell::{BoundedOutcome, CellCoord, CellEquivClass, NodeMatrix, SparseSupport};
pub use concurrency::{
    CellConcurrency, InFlightGuard, CELL_EXPANDED, CELL_EXPANDING, CELL_UNEXPANDED,
};
pub use node::{ChunkedArena, ParentLink, ParentLinks, SearchNode, ShardedTT};
pub use pp_cache::{PpDelta, PpTemplateCache, PpTemplateEntry, PpTemplateKey, PpTemplateOutcome};
pub use seqlock::{BoundSnapshot, BoundUpdateResult, SeqlockBound};
