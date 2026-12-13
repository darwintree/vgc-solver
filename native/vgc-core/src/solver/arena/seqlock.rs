//! Wait-free seqlock-wrapped bounds interval.
//!
//! Readers never block and never observe a torn snapshot. Writers serialize on a
//! mutex so the monotone update rule is applied to a consistent current value.

use std::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

use super::{DEFAULT_LOWER, DEFAULT_UPPER, EPSILON};

const LOWER_DEPTH_SHIFT: u32 = 0;
const LOWER_FAINT_SHIFT: u32 = 16;
const LOWER_DRAIN_BIT: u64 = 1 << 32;
const EXACT_BIT: u64 = 1 << 33;
const UPPER_DEPTH_SHIFT: u32 = 0;
const UPPER_FAINT_SHIFT: u32 = 16;
const UPPER_DRAIN_BIT: u64 = 1 << 32;
const MASK16: u64 = 0xFFFF;

/// Immutable decoded snapshot of a SeqlockBound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundSnapshot {
    pub lower: f64,
    pub upper: f64,
    pub lower_depth: u16,
    pub upper_depth: u16,
    pub lower_faint_mask: u16,
    pub upper_faint_mask: u16,
    pub lower_used_drain: bool,
    pub upper_used_drain: bool,
    pub exact_certified: bool,
}

impl BoundSnapshot {
    pub fn width(&self) -> f64 {
        self.upper - self.lower
    }

    /// Fully unbounded interval used before any work is done.
    pub fn default_unbounded() -> Self {
        Self {
            lower: DEFAULT_LOWER,
            upper: DEFAULT_UPPER,
            lower_depth: 0,
            upper_depth: 0,
            lower_faint_mask: 0,
            upper_faint_mask: 0,
            lower_used_drain: false,
            upper_used_drain: false,
            exact_certified: false,
        }
    }

    /// Degenerate exact interval for a terminal payoff.
    pub fn terminal(val: f64) -> Self {
        let v = clamp_bound(val);
        Self {
            lower: v,
            upper: v,
            lower_depth: 0,
            upper_depth: 0,
            lower_faint_mask: 0,
            upper_faint_mask: 0,
            lower_used_drain: false,
            upper_used_drain: false,
            exact_certified: true,
        }
    }
}

/// Outcome of a monotone write attempt.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundUpdateResult {
    pub changed: bool,
    pub lower_improved: bool,
    pub upper_improved: bool,
    pub exact_changed: bool,
    pub snapshot: BoundSnapshot,
}

#[inline]
fn clamp_bound(val: f64) -> f64 {
    val.clamp(DEFAULT_LOWER, DEFAULT_UPPER)
}

#[inline]
fn pack_lo(depth: u16, faint_mask: u16, drain: bool, exact: bool) -> u64 {
    (depth as u64) << LOWER_DEPTH_SHIFT
        | (faint_mask as u64) << LOWER_FAINT_SHIFT
        | if drain { LOWER_DRAIN_BIT } else { 0 }
        | if exact { EXACT_BIT } else { 0 }
}

#[inline]
fn pack_hi(depth: u16, faint_mask: u16, drain: bool) -> u64 {
    (depth as u64) << UPPER_DEPTH_SHIFT
        | (faint_mask as u64) << UPPER_FAINT_SHIFT
        | if drain { UPPER_DRAIN_BIT } else { 0 }
}

fn decode(lower: u64, upper: u64, meta_lo: u64, meta_hi: u64) -> BoundSnapshot {
    BoundSnapshot {
        lower: f64::from_bits(lower),
        upper: f64::from_bits(upper),
        lower_depth: ((meta_lo >> LOWER_DEPTH_SHIFT) & MASK16) as u16,
        upper_depth: ((meta_hi >> UPPER_DEPTH_SHIFT) & MASK16) as u16,
        lower_faint_mask: ((meta_lo >> LOWER_FAINT_SHIFT) & MASK16) as u16,
        upper_faint_mask: ((meta_hi >> UPPER_FAINT_SHIFT) & MASK16) as u16,
        lower_used_drain: meta_lo & LOWER_DRAIN_BIT != 0,
        upper_used_drain: meta_hi & UPPER_DRAIN_BIT != 0,
        exact_certified: meta_lo & EXACT_BIT != 0,
    }
}

/// Concurrent monotone bounds for one search node.
#[derive(Debug)]
pub struct SeqlockBound {
    seq: AtomicU32,
    lower_bits: AtomicU64,
    upper_bits: AtomicU64,
    meta_lo: AtomicU64,
    meta_hi: AtomicU64,
    write_lock: Mutex<()>,
}

impl SeqlockBound {
    fn from_snapshot(snap: BoundSnapshot) -> Self {
        Self {
            seq: AtomicU32::new(0),
            lower_bits: AtomicU64::new(snap.lower.to_bits()),
            upper_bits: AtomicU64::new(snap.upper.to_bits()),
            meta_lo: AtomicU64::new(pack_lo(
                snap.lower_depth,
                snap.lower_faint_mask,
                snap.lower_used_drain,
                snap.exact_certified,
            )),
            meta_hi: AtomicU64::new(pack_hi(
                snap.upper_depth,
                snap.upper_faint_mask,
                snap.upper_used_drain,
            )),
            write_lock: Mutex::new(()),
        }
    }

    pub fn new_unbounded() -> Self {
        Self::from_snapshot(BoundSnapshot::default_unbounded())
    }

    pub fn new_terminal(val: f64) -> Self {
        Self::from_snapshot(BoundSnapshot::terminal(val))
    }

    /// Wait-free read of a consistent snapshot.
    pub fn read(&self) -> BoundSnapshot {
        loop {
            let seq1 = self.seq.load(Ordering::Acquire);
            if seq1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let lower = self.lower_bits.load(Ordering::Acquire);
            let upper = self.upper_bits.load(Ordering::Acquire);
            let meta_lo = self.meta_lo.load(Ordering::Relaxed);
            let meta_hi = self.meta_hi.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            let seq2 = self.seq.load(Ordering::Acquire);
            if seq1 == seq2 && seq2 & 1 == 0 {
                return decode(lower, upper, meta_lo, meta_hi);
            }
            std::hint::spin_loop();
        }
    }

    pub fn write_monotone(
        &self,
        cand_lower: Option<(f64, u16, u16, bool)>,
        cand_upper: Option<(f64, u16, u16, bool)>,
        mark_exact: bool,
    ) -> BoundUpdateResult {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let cur = self.read();
        let old_lo_bits = self.meta_lo.load(Ordering::Relaxed);
        let old_hi_bits = self.meta_hi.load(Ordering::Relaxed);
        let old_lower_bits = self.lower_bits.load(Ordering::Relaxed);
        let old_upper_bits = self.upper_bits.load(Ordering::Relaxed);

        let mut next = cur;
        if let Some((val, depth, mask, drain)) = cand_lower {
            let cand = clamp_bound(val);
            if cand > cur.lower + EPSILON {
                if cand > cur.upper {
                    next.lower = cur.upper;
                    next.lower_depth = depth.max(cur.upper_depth);
                } else {
                    next.lower = cand;
                    next.lower_depth = depth;
                }
                next.lower_faint_mask = mask;
                next.lower_used_drain = drain;
            } else if cand > cur.lower {
                next.lower = cand.min(cur.upper);
            }
        }
        if let Some((val, depth, mask, drain)) = cand_upper {
            let cand = clamp_bound(val);
            if cand < cur.upper - EPSILON {
                if cand < next.lower {
                    next.upper = next.lower;
                    next.upper_depth = depth.max(next.lower_depth);
                } else {
                    next.upper = cand;
                    next.upper_depth = depth;
                }
                next.upper_faint_mask = mask;
                next.upper_used_drain = drain;
            } else if cand < cur.upper {
                next.upper = cand.max(next.lower);
            }
        }
        next.exact_certified = cur.exact_certified || mark_exact;

        let lo_bits = pack_lo(
            next.lower_depth,
            next.lower_faint_mask,
            next.lower_used_drain,
            next.exact_certified,
        );
        let hi_bits = pack_hi(
            next.upper_depth,
            next.upper_faint_mask,
            next.upper_used_drain,
        );
        let lower_bits = next.lower.to_bits();
        let upper_bits = next.upper.to_bits();
        let unchanged = lo_bits == old_lo_bits
            && hi_bits == old_hi_bits
            && lower_bits == old_lower_bits
            && upper_bits == old_upper_bits;
        let lower_improved = next.lower - cur.lower > EPSILON;
        let upper_improved = cur.upper - next.upper > EPSILON;
        let exact_changed = next.exact_certified != cur.exact_certified;
        if unchanged {
            return BoundUpdateResult {
                changed: false,
                lower_improved: false,
                upper_improved: false,
                exact_changed: false,
                snapshot: cur,
            };
        }

        let seq = self.seq.load(Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.lower_bits.store(lower_bits, Ordering::Relaxed);
        self.upper_bits.store(upper_bits, Ordering::Relaxed);
        self.meta_lo.store(lo_bits, Ordering::Relaxed);
        self.meta_hi.store(hi_bits, Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(2), Ordering::Release);
        BoundUpdateResult {
            changed: lower_improved || upper_improved || exact_changed,
            lower_improved,
            upper_improved,
            exact_changed,
            snapshot: next,
        }
    }

    pub fn update_lower(
        &self,
        val: f64,
        depth: u16,
        faint_mask: u16,
        used_drain: bool,
    ) -> BoundUpdateResult {
        self.write_monotone(Some((val, depth, faint_mask, used_drain)), None, false)
    }

    pub fn update_upper(
        &self,
        val: f64,
        depth: u16,
        faint_mask: u16,
        used_drain: bool,
    ) -> BoundUpdateResult {
        self.write_monotone(None, Some((val, depth, faint_mask, used_drain)), false)
    }

    pub fn mark_exact(&self) -> BoundUpdateResult {
        self.write_monotone(None, None, true)
    }
}
