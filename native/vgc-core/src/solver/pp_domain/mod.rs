//! Applicability of a single endpoint inside a fixed zero-PP bucket.
mod intern;
mod proof;
#[cfg(test)]
mod tests;

use crate::state::PersistentState;
pub use intern::PpDomainInterner;
pub(crate) use proof::{debit, Requirements};

pub type PpVector = [u8; 24];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PpDomainId(u32);

impl PpDomainId {
    pub const SOURCE_ONLY: Self = Self(0);
    pub const UNIVERSAL: Self = Self(1);

    pub(crate) fn pack(self, upper: Self) -> u64 {
        self.0 as u64 | ((upper.0 as u64) << 32)
    }

    pub(crate) fn unpack(bits: u64) -> (Self, Self) {
        (Self(bits as u32), Self((bits >> 32) as u32))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CanonicalPpDomain {
    exact_mask: u32,
    val: PpVector,
}

impl CanonicalPpDomain {
    pub fn new(source: &PpVector, mut req: PpVector, pinned: u32, alive: u32) -> Self {
        let mut exact_mask = 0;
        for (k, v) in req.iter_mut().enumerate() {
            let bit = 1 << k;
            if alive & bit == 0 || pinned & bit != 0 || source[k] <= *v {
                exact_mask |= bit;
                *v = if alive & bit == 0 { 0 } else { source[k] };
            }
        }
        Self {
            exact_mask,
            val: req,
        }
    }

    #[inline]
    pub fn matches(&self, q: &PpVector) -> bool {
        // A fixed-size reduction lets LLVM compare the byte lanes in parallel.
        let mut ok = true;
        for (k, &x) in q.iter().enumerate() {
            ok &= if self.exact_mask & (1 << k) != 0 {
                x == self.val[k]
            } else {
                x > self.val[k]
            };
        }
        ok
    }

    pub fn subsumes(&self, other: &Self) -> bool {
        if self.exact_mask & !other.exact_mask != 0 {
            return false;
        }
        let mut ok = true;
        for (k, &x) in self.val.iter().enumerate() {
            let bit = 1 << k;
            ok &= if self.exact_mask & bit != 0 {
                x == other.val[k]
            } else if other.exact_mask & bit != 0 {
                x < other.val[k]
            } else {
                x <= other.val[k]
            };
        }
        ok
    }
}

/// Roster positions, never active slots. Missing and fainted moves are exact zero.
/// A fourth live roster position cannot be represented without aliasing.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Roster {
    pub pp: PpVector,
    pub alive: u32,
}

impl Roster {
    pub fn read(state: &PersistentState) -> Option<Self> {
        let mut out = Self::default();
        for (s, side) in state.sides.iter().enumerate() {
            for (i, p) in side.pokemon.iter().enumerate() {
                if p.fainted {
                    continue;
                }
                if i >= 3 || p.pp_len > 4 {
                    return None;
                }
                let base = s * 12 + i * 4;
                let n = p.pp_len as usize;
                out.alive |= ((1 << n) - 1) << base;
                out.pp[base..base + n].copy_from_slice(&p.pp[..n]);
            }
        }
        Some(out)
    }
}
