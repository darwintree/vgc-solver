//! Seqlock-wrapped bounds interval.
//!
//! Readers retry on interference. Writers serialize on a
//! mutex so the monotone update rule is applied to a consistent current value.

use crate::solver::pp_domain::{PpDomainId, PpDomainInterner};
use std::sync::atomic::{fence, AtomicU64, Ordering};
use std::sync::Mutex;

use super::{DEFAULT_LOWER, DEFAULT_UPPER, EPSILON};

/// Value, depth, faint mask, drain use and PP applicability travel together.
pub type Endpoint = (f64, u16, u16, bool, PpDomainId);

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
    pub lower_pp_domain: PpDomainId,
    pub upper_pp_domain: PpDomainId,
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

    pub(crate) fn endpoint(&self, lower: bool) -> Endpoint {
        if lower {
            (
                self.lower,
                self.lower_depth,
                self.lower_faint_mask,
                self.lower_used_drain,
                self.lower_pp_domain,
            )
        } else {
            (
                self.upper,
                self.upper_depth,
                self.upper_faint_mask,
                self.upper_used_drain,
                self.upper_pp_domain,
            )
        }
    }

    /// Fully unbounded interval used before any work is done.
    pub fn default_unbounded() -> Self {
        Self {
            lower: DEFAULT_LOWER,
            upper: DEFAULT_UPPER,
            lower_pp_domain: PpDomainId::SOURCE_ONLY,
            upper_pp_domain: PpDomainId::SOURCE_ONLY,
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
            lower_pp_domain: PpDomainId::UNIVERSAL,
            upper_pp_domain: PpDomainId::UNIVERSAL,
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

fn decode(lower: u64, upper: u64, meta_lo: u64, meta_hi: u64, domains: u64) -> BoundSnapshot {
    let (lower_pp_domain, upper_pp_domain) = PpDomainId::unpack(domains);
    BoundSnapshot {
        lower_pp_domain,
        upper_pp_domain,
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
    seq: AtomicU64,
    lower_bits: AtomicU64,
    upper_bits: AtomicU64,
    meta_lo: AtomicU64,
    meta_hi: AtomicU64,
    domains: AtomicU64,
    write_lock: Mutex<()>,
}

impl SeqlockBound {
    pub(super) fn from_snapshot(snap: BoundSnapshot) -> Self {
        Self {
            seq: AtomicU64::new(0),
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
            domains: AtomicU64::new(snap.lower_pp_domain.pack(snap.upper_pp_domain)),
            write_lock: Mutex::new(()),
        }
    }

    pub fn new_unbounded() -> Self {
        Self::from_snapshot(BoundSnapshot::default_unbounded())
    }

    pub fn new_terminal(val: f64) -> Self {
        Self::from_snapshot(BoundSnapshot::terminal(val))
    }

    /// Optimistic read. A concurrent writer can force arbitrarily many retries.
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
            let domains = self.domains.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            let seq2 = self.seq.load(Ordering::Acquire);
            if seq1 == seq2 && seq2 & 1 == 0 {
                return decode(lower, upper, meta_lo, meta_hi, domains);
            }
            std::hint::spin_loop();
        }
    }

    pub fn write_monotone(
        &self,
        lo: Option<(f64, u16, u16, bool)>,
        hi: Option<(f64, u16, u16, bool)>,
        exact: bool,
    ) -> BoundUpdateResult {
        let local = |(v, d, f, r)| (v, d, f, r, PpDomainId::SOURCE_ONLY);
        self.write_proofs(None, lo.map(local), hi.map(local), exact)
    }

    pub fn publish(
        &self,
        pool: &PpDomainInterner,
        lower: bool,
        proof: Endpoint,
    ) -> BoundUpdateResult {
        self.write_proofs(
            Some(pool),
            lower.then_some(proof),
            (!lower).then_some(proof),
            false,
        )
    }

    pub(crate) fn write_proofs(
        &self,
        pool: Option<&PpDomainInterner>,
        cand_lower: Option<Endpoint>,
        cand_upper: Option<Endpoint>,
        mark_exact: bool,
    ) -> BoundUpdateResult {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let cur = self.read();
        let mut next = cur;
        // Never tighten a number without its evidence, even below EPSILON.
        // A tie can replace an entire proof, never individual fields.
        let better = |id, old, depth: u16, old_depth: u16| {
            if id == old {
                depth < old_depth
            } else {
                pool.is_some_and(|p| p.subsumes(id, old))
            }
        };
        if let Some((val, depth, mask, drain, id)) = cand_lower.filter(|p| p.0.is_finite()) {
            let cand = clamp_bound(val);
            let v = cand.min(cur.upper);
            if v > cur.lower + EPSILON
                || (v >= cur.lower && better(id, cur.lower_pp_domain, depth, cur.lower_depth))
            {
                next.lower = v;
                next.lower_depth = if cand > cur.upper {
                    depth.max(cur.upper_depth)
                } else {
                    depth
                };
                next.lower_faint_mask = mask;
                next.lower_used_drain = drain;
                next.lower_pp_domain = id;
            }
        }
        if let Some((val, depth, mask, drain, id)) = cand_upper.filter(|p| p.0.is_finite()) {
            let cand = clamp_bound(val);
            let v = cand.max(next.lower);
            if v < cur.upper - EPSILON
                || (v <= cur.upper && better(id, cur.upper_pp_domain, depth, cur.upper_depth))
            {
                next.upper = v;
                next.upper_depth = if cand < next.lower {
                    depth.max(next.lower_depth)
                } else {
                    depth
                };
                next.upper_faint_mask = mask;
                next.upper_used_drain = drain;
                next.upper_pp_domain = id;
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
        let lower_improved = next.lower - cur.lower > EPSILON;
        let upper_improved = cur.upper - next.upper > EPSILON;
        let exact_changed = next.exact_certified != cur.exact_certified;
        if next == cur {
            return BoundUpdateResult {
                changed: false,
                lower_improved: false,
                upper_improved: false,
                exact_changed: false,
                snapshot: cur,
            };
        }

        let seq = self.seq.load(Ordering::Relaxed);
        // Never reuse a sequence an outstanding reader might still hold.
        // Check the 2^63 - 1 publication limit before marking the write in progress.
        let committed = seq.checked_add(2).expect("bound sequence exhausted");
        self.seq.store(seq + 1, Ordering::Relaxed);
        fence(Ordering::Release);
        self.lower_bits.store(lower_bits, Ordering::Relaxed);
        self.upper_bits.store(upper_bits, Ordering::Relaxed);
        self.meta_lo.store(lo_bits, Ordering::Relaxed);
        self.meta_hi.store(hi_bits, Ordering::Relaxed);
        self.domains.store(
            next.lower_pp_domain.pack(next.upper_pp_domain),
            Ordering::Relaxed,
        );
        self.seq.store(committed, Ordering::Release);
        BoundUpdateResult {
            changed: true,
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

#[test]
fn publication_across_32_bit_boundary_keeps_distinct_generations() {
    let bound = SeqlockBound::new_unbounded();
    let pool = PpDomainInterner::default();
    let domain = pool.intern(crate::solver::pp_domain::CanonicalPpDomain::new(
        &[12; 24], [4; 24], 0, 0xf,
    ));
    bound.publish(&pool, true, (0.0, 1, 0, false, PpDomainId::UNIVERSAL));
    // Advance to the even generation just before 2^31 changed publications.
    bound.seq.store(u64::from(u32::MAX) - 1, Ordering::Relaxed);
    let endpoint = (0.5, 4, 1, true, domain);
    let update = bound.publish(&pool, true, endpoint);
    assert_eq!(bound.seq.load(Ordering::Acquire), 1u64 << 32);
    assert_eq!(bound.read(), update.snapshot);
    assert_eq!(update.snapshot.endpoint(true), endpoint);
}
