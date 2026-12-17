//! Single-writer, disk-backed proof graph. One unit expands or backs up a
//! queued node. Only checkpointed work is durable. Reopen after a write error.
//!
//! The trusted inputs are canonical states, complete action sets, terminal
//! scores and lower bounds on disjoint transition masses supplied by Game.
//! For directional events Game also certifies that the two corners bound
//! every concrete successor in the event. Verification replays integer
//! certificates against these immutable facts without a simulator.
//! Unknown successors contribute zero gain on both sides.

mod arithmetic;
pub mod cli;
mod codec;
mod evidence;
mod graph;
mod native;
mod plan;
pub mod schedule;
mod sparse;
mod store;
mod tactics;
mod verify;

pub use arithmetic::{cell_backup, verify_strategy, Interval, Score, S};
pub use graph::{Expansion, Game, Outcome, PersistentGraph};
pub use native::NativeGame;
pub use sparse::{CellInfo, Chance};
pub use store::{CacheStats, NodeSummary};
pub use verify::{verify_native_observed, verify_proof, verify_root_proof, Audit};

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Invalid(&'static str),
    Contradiction { lower: Score, upper: Score },
    CircularProof(ProofId),
    Corrupt(&'static str),
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

macro_rules! ids {
    ($($id:ident),*) => {$(
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr(transparent)]
        pub struct $id(pub u64);
    )*};
}
ids!(NodeId, CellId, ProofId, WitnessId, Generation);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RecordRef {
    pub segment: u32,
    pub offset: u64,
    pub len: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RegionKind {
    Exact = 0,
    /// Reserved on disk. No set-valued transitions in format v1.
    HpSet = 1,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    pub kind: RegionKind,
    pub canonical: Vec<u8>,
}

impl Region {
    pub fn exact(canonical: impl Into<Vec<u8>>) -> Self {
        Self {
            kind: RegionKind::Exact,
            canonical: canonical.into(),
        }
    }

    /// Format v1 FNV-1a, domain separated by version and region tag.
    /// This is only a lookup accelerator. Equality always includes every byte.
    pub fn fingerprint(&self) -> u64 {
        [1, self.kind as u8]
            .iter()
            .chain(&self.canonical)
            .fold(0xcbf29ce484222325, |h, &b| {
                (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
            })
    }
}

#[cfg(test)]
mod tests;
