//! Zero-unsafe concurrent solver arena: nodes, sharded transposition table,
//! seqlock bounds, cell equivalence classes and the PP template cache.
//!
//! Mirrors the bounded-solver constants and monotone update rules in
//! src/bounded/types.ts and src/bounded-solver.ts.

pub mod cell;
pub mod node;
pub mod pp_cache;
pub mod seqlock;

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
pub const MAX_PP_PROP_DEPTH: u16 = 32;
pub const MAX_PP_GROUP_NODES: usize = 128;
pub const MAX_ND_GROUP_NODES: usize = 256;
pub const MAX_ND_FRONTIER: usize = 64;
pub const MAX_JOINT_WITNESSES: usize = 256;
pub const MAX_JOINT_ACTIVE_NODES: usize = 4096;
pub const MAX_JOINT_LAZY_WATCHERS: usize = 16384;
pub const MAX_EXACT_LAZY_WATCHERS_TOTAL: usize = 262144;
pub const TW_P1_BIT: u16 = 1 << 12;
pub const TW_P2_BIT: u16 = 1 << 13;

/// Stable slot index into a node arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub u32);

/// Index of an equivalence class within a node matrix groups vector.
pub type CellGroupId = u32;

pub use cell::{
    BoundedOutcome, CellConcurrency, CellCoord, CellEquivClass, InFlightGuard, NodeMatrix,
    SparseSupport, CELL_EXPANDED, CELL_EXPANDING, CELL_UNEXPANDED,
};
pub use node::{ChunkedArena, ParentLink, ParentLinks, SearchNode, ShardedTT};
pub use pp_cache::{PpDelta, PpTemplateCache, PpTemplateEntry, PpTemplateKey, PpTemplateOutcome};
pub use seqlock::{BoundSnapshot, BoundUpdateResult, SeqlockBound};
