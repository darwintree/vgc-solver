use super::prop::Side;
use crate::solver::arena::{DEFAULT_LOWER, DEFAULT_UPPER, EPSILON};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Atomic lock-free pre-filter for two-sided subscriber lists.
#[derive(Debug)]
pub(crate) struct SubAtomics {
    len: AtomicUsize,
    min_lower: AtomicU64,
    max_upper: AtomicU64,
}

impl SubAtomics {
    pub(crate) fn new() -> Self {
        Self {
            len: AtomicUsize::new(0),
            min_lower: AtomicU64::new(f64::to_bits(DEFAULT_UPPER)),
            max_upper: AtomicU64::new(f64::to_bits(DEFAULT_LOWER)),
        }
    }

    #[inline]
    pub(crate) fn store(&self, len: usize, min_lower: f64, max_upper: f64) {
        self.min_lower
            .store(f64::to_bits(min_lower), Ordering::Relaxed);
        self.max_upper
            .store(f64::to_bits(max_upper), Ordering::Relaxed);
        self.len.store(len, Ordering::Release);
    }

    #[inline]
    pub(crate) fn may_match(&self, side: Side, val: f64) -> bool {
        if self.len.load(Ordering::Acquire) == 0 {
            return false;
        }
        let ext = f64::from_bits(if side == Side::Lower {
            self.min_lower.load(Ordering::Relaxed)
        } else {
            self.max_upper.load(Ordering::Relaxed)
        });
        side.improves(val, ext, EPSILON)
    }
}

/// Atomic lock-free pre-filter for one-sided corner watcher lists.
#[derive(Debug)]
pub(crate) struct CornerAtomics {
    len: AtomicUsize,
    ext: AtomicU64,
}

impl CornerAtomics {
    pub(crate) fn new(side: Side) -> Self {
        Self {
            len: AtomicUsize::new(0),
            ext: AtomicU64::new(f64::to_bits(if side == Side::Lower {
                DEFAULT_UPPER
            } else {
                DEFAULT_LOWER
            })),
        }
    }

    #[inline]
    pub(crate) fn store(&self, len: usize, ext: f64) {
        self.ext.store(f64::to_bits(ext), Ordering::Relaxed);
        self.len.store(len, Ordering::Release);
    }

    #[inline]
    pub(crate) fn may_match(&self, side: Side, val: f64) -> bool {
        if self.len.load(Ordering::Acquire) == 0 {
            return false;
        }
        side.improves(
            val,
            f64::from_bits(self.ext.load(Ordering::Relaxed)),
            EPSILON,
        )
    }
}
