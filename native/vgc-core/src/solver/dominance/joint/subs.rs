//! Cache-friendly SOA subscriber lists for a `JointGroup`.
//!
//! Splits active nodes, concrete watchers, lower corner watchers, and upper
//! corner watchers into independent mutex-protected lists with atomic
//! lock-free pre-checks (`len`, `min_lower`/`max_upper`) and O(1) swap-remove.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use smallvec::SmallVec;

use crate::solver::arena::{
    ChunkedArena, NodeId, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, MAX_JOINT_ACTIVE_NODES,
};
use crate::solver::dominance::{LazyWakeEvent, PropagationOutput};

use super::prop::{clean_req, emit_wake, Side};
use super::{extend_max, extend_min, JointGroupView, JointLazyWatcher, JointWitness};

#[inline]
fn f64_to_bits(v: f64) -> u64 {
    v.to_bits()
}

#[inline]
fn bits_to_f64(b: u64) -> f64 {
    f64::from_bits(b)
}

#[inline]
fn first_two(vec: &[i16]) -> (i16, i16) {
    (
        vec.first().copied().unwrap_or(0),
        vec.get(1).copied().unwrap_or(0),
    )
}

#[derive(Debug, Clone)]
pub(crate) struct ActiveNodeCold {
    pub id: NodeId,
    pub vec: SmallVec<[i16; 12]>,
    pub pp: SmallVec<[u8; 24]>,
}

#[derive(Debug, Clone, Copy)]
struct ActiveHot {
    lower: f64,
    upper: f64,
    v0: i16,
    v1: i16,
}

#[derive(Debug)]
pub(crate) struct ActiveSubList {
    hot: Vec<ActiveHot>,
    cold: Vec<ActiveNodeCold>,
    min_lower: f64,
    max_upper: f64,
    max_vec: SmallVec<[i16; 12]>,
    min_vec: SmallVec<[i16; 12]>,
}

impl ActiveSubList {
    pub(crate) fn new(dims: usize) -> Self {
        Self {
            hot: Vec::new(),
            cold: Vec::new(),
            min_lower: DEFAULT_UPPER,
            max_upper: DEFAULT_LOWER,
            max_vec: SmallVec::from_elem(i16::MIN, dims),
            min_vec: SmallVec::from_elem(i16::MAX, dims),
        }
    }

    pub(crate) fn subscribe(
        &mut self,
        arena: &ChunkedArena,
        node_id: NodeId,
        vec: &[i16],
        pp: &[u8],
        bounds: (f64, f64),
        meta: &SubAtomics,
    ) -> bool {
        let (lo, hi) = bounds;
        if self.cold.iter().any(|e| e.id == node_id) {
            return false;
        }
        if hi - lo > 1e-9 {
            self.compact(arena);
            if self.cold.len() < MAX_JOINT_ACTIVE_NODES {
                self.min_lower = self.min_lower.min(lo);
                self.max_upper = self.max_upper.max(hi);
                extend_max(&mut self.max_vec, vec);
                extend_min(&mut self.min_vec, vec);
                let (v0, v1) = first_two(vec);
                self.hot.push(ActiveHot {
                    lower: lo,
                    upper: hi,
                    v0,
                    v1,
                });
                self.cold.push(ActiveNodeCold {
                    id: node_id,
                    vec: SmallVec::from_slice(vec),
                    pp: SmallVec::from_slice(pp),
                });
                meta.store(self.cold.len(), self.min_lower, self.max_upper);
            }
        }
        true
    }

    fn compact(&mut self, arena: &ChunkedArena) {
        if self.cold.len() < MAX_JOINT_ACTIVE_NODES {
            return;
        }
        let mut i = 0;
        while i < self.cold.len() {
            let snap = arena.get(self.cold[i].id).bound.read();
            self.hot[i].lower = snap.lower;
            self.hot[i].upper = snap.upper;
            if snap.width() <= 1e-9 {
                self.hot.swap_remove(i);
                self.cold.swap_remove(i);
            } else {
                i += 1;
            }
        }
        self.rebuild_envelopes();
    }

    fn rebuild_envelopes(&mut self) {
        let (mut min_l, mut max_u) = (DEFAULT_UPPER, DEFAULT_LOWER);
        self.max_vec.fill(i16::MIN);
        self.min_vec.fill(i16::MAX);
        for (h, c) in self.hot.iter().zip(self.cold.iter()) {
            min_l = min_l.min(h.lower);
            max_u = max_u.max(h.upper);
            extend_max(&mut self.max_vec, &c.vec);
            extend_min(&mut self.min_vec, &c.vec);
        }
        self.min_lower = min_l;
        self.max_upper = max_u;
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn notify(
        &mut self,
        side: Side,
        arena: &ChunkedArena,
        source_id: NodeId,
        root_id: Option<NodeId>,
        cand: &JointWitness,
        view: &JointGroupView,
        meta: &SubAtomics,
        out: &mut PropagationOutput,
        touched: &mut Vec<NodeId>,
    ) {
        let (ext, env) = if side == Side::Lower {
            (self.min_lower, self.max_vec.as_slice())
        } else {
            (self.max_upper, self.min_vec.as_slice())
        };
        if self.cold.is_empty()
            || !side.improves(cand.val, ext, EPSILON)
            || side.outside(&cand.vec, env)
        {
            return;
        }
        let (cv0, cv1) = first_two(&cand.vec);
        let dims = cand.vec.len();
        let mut removed = false;
        let mut changed = false;
        let mut i = 0;
        while i < self.hot.len() {
            let h = &mut self.hot[i];
            let cached = if side == Side::Lower { h.lower } else { h.upper };
            if !side.improves(cand.val, cached, EPSILON)
                || (dims >= 1 && if side == Side::Lower { h.v0 < cv0 } else { h.v0 > cv0 })
                || (dims >= 2 && if side == Side::Lower { h.v1 < cv1 } else { h.v1 > cv1 })
            {
                i += 1;
                continue;
            }
            let c = &self.cold[i];
            let peer_id = c.id;
            if peer_id == source_id || Some(peer_id) == root_id {
                i += 1;
                continue;
            }
            let Some(mask) = side.transfer_mask(cand, &c.vec, &c.pp, view) else {
                i += 1;
                continue;
            };
            let peer_node = arena.get(peer_id);
            let peer = peer_node.bound.read();
            h.lower = peer.lower;
            h.upper = peer.upper;
            if peer.width() <= 1e-9 {
                self.hot.swap_remove(i);
                self.cold.swap_remove(i);
                removed = true;
                continue;
            }
            let live = if side == Side::Lower { peer.lower } else { peer.upper };
            if !side.improves(cand.val, live, EPSILON) {
                changed = true;
                i += 1;
                continue;
            }
            let improved = if side == Side::Lower {
                peer_node
                    .bound
                    .update_lower(cand.val, cand.depth, mask, cand.used_drain)
                    .lower_improved
            } else {
                peer_node
                    .bound
                    .update_upper(cand.val, cand.depth, mask, cand.used_drain)
                    .upper_improved
            };
            if improved {
                out.pp_updates += 1;
                out.updated_nodes.push(peer_id);
                touched.push(peer_id);
                let after = peer_node.bound.read();
                h.lower = after.lower;
                h.upper = after.upper;
                changed = true;
                if after.width() <= 1e-9 {
                    self.hot.swap_remove(i);
                    self.cold.swap_remove(i);
                    removed = true;
                    continue;
                }
            }
            i += 1;
        }
        if removed {
            self.rebuild_envelopes();
            meta.store(self.cold.len(), self.min_lower, self.max_upper);
        } else if changed {
            if side == Side::Lower {
                self.min_lower = self.hot.iter().fold(DEFAULT_UPPER, |m, h| m.min(h.lower));
            } else {
                self.max_upper = self.hot.iter().fold(DEFAULT_LOWER, |m, h| m.max(h.upper));
            }
            meta.store(self.cold.len(), self.min_lower, self.max_upper);
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ConcreteHot {
    lower: f64,
    upper: f64,
    v0: i16,
    v1: i16,
}

#[derive(Debug)]
pub(crate) struct ConcreteWatchList {
    hot: Vec<ConcreteHot>,
    cold: Vec<JointLazyWatcher>,
    min_lower: f64,
    max_upper: f64,
    max_vec: SmallVec<[i16; 12]>,
    min_vec: SmallVec<[i16; 12]>,
}

impl ConcreteWatchList {
    pub(crate) fn new(dims: usize) -> Self {
        Self {
            hot: Vec::new(),
            cold: Vec::new(),
            min_lower: DEFAULT_UPPER,
            max_upper: DEFAULT_LOWER,
            max_vec: SmallVec::from_elem(i16::MIN, dims),
            min_vec: SmallVec::from_elem(i16::MAX, dims),
        }
    }

    pub(crate) fn push(&mut self, w: JointLazyWatcher, meta: &SubAtomics) {
        self.min_lower = self.min_lower.min(w.cached_lower);
        self.max_upper = self.max_upper.max(w.cached_upper);
        extend_max(&mut self.max_vec, &w.vec);
        extend_min(&mut self.min_vec, &w.vec);
        let (v0, v1) = first_two(&w.vec);
        self.hot.push(ConcreteHot {
            lower: w.cached_lower,
            upper: w.cached_upper,
            v0,
            v1,
        });
        self.cold.push(w);
        meta.store(self.cold.len(), self.min_lower, self.max_upper);
    }

    pub(crate) fn notify(
        &mut self,
        side: Side,
        cand: &JointWitness,
        view: &JointGroupView,
        meta: &SubAtomics,
        wakes: &mut Vec<LazyWakeEvent>,
    ) -> usize {
        let (ext, env) = if side == Side::Lower {
            (self.min_lower, self.max_vec.as_slice())
        } else {
            (self.max_upper, self.min_vec.as_slice())
        };
        if self.cold.is_empty()
            || !side.improves(cand.val, ext, EPSILON)
            || side.outside(&cand.vec, env)
        {
            return 0;
        }
        let (cv0, cv1) = first_two(&cand.vec);
        let dims = cand.vec.len();
        let mut removed = 0usize;
        let mut changed = false;
        let mut i = 0;
        while i < self.hot.len() {
            let h = &mut self.hot[i];
            if h.upper - h.lower <= 1e-9 {
                self.hot.swap_remove(i);
                self.cold.swap_remove(i);
                removed += 1;
                continue;
            }
            let cur = if side == Side::Lower { h.lower } else { h.upper };
            if !side.improves(cand.val, cur, EPSILON)
                || (dims >= 1 && if side == Side::Lower { h.v0 < cv0 } else { h.v0 > cv0 })
                || (dims >= 2 && if side == Side::Lower { h.v1 < cv1 } else { h.v1 > cv1 })
            {
                i += 1;
                continue;
            }
            let w = &mut self.cold[i];
            if let Some(mask) = side.transfer_mask(cand, &w.vec, &w.pp, view) {
                let (val, depth) = if side == Side::Lower {
                    if cand.val > w.cached_upper {
                        (w.cached_upper, cand.depth.max(w.cached_upper_depth))
                    } else {
                        (cand.val, cand.depth)
                    }
                } else if cand.val < w.cached_lower {
                    (w.cached_lower, cand.depth.max(w.cached_lower_depth))
                } else {
                    (cand.val, cand.depth)
                };
                emit_wake(side, wakes, w, val, depth, mask, cand.used_drain);
                if side == Side::Lower {
                    w.cached_lower = val;
                    w.cached_lower_depth = depth;
                    w.cached_lower_faint = mask;
                    w.cached_lower_drain = cand.used_drain;
                    h.lower = val;
                } else {
                    w.cached_upper = val;
                    w.cached_upper_depth = depth;
                    w.cached_upper_faint = mask;
                    w.cached_upper_drain = cand.used_drain;
                    h.upper = val;
                }
                changed = true;
                if h.upper - h.lower <= 1e-9 {
                    self.hot.swap_remove(i);
                    self.cold.swap_remove(i);
                    removed += 1;
                    continue;
                }
            }
            i += 1;
        }
        if removed > 0 {
            let (mut min_l, mut max_u) = (DEFAULT_UPPER, DEFAULT_LOWER);
            self.max_vec.fill(i16::MIN);
            self.min_vec.fill(i16::MAX);
            for (h, w) in self.hot.iter().zip(self.cold.iter()) {
                min_l = min_l.min(h.lower);
                max_u = max_u.max(h.upper);
                extend_max(&mut self.max_vec, &w.vec);
                extend_min(&mut self.min_vec, &w.vec);
            }
            self.min_lower = min_l;
            self.max_upper = max_u;
            meta.store(self.cold.len(), self.min_lower, self.max_upper);
        } else if changed {
            if side == Side::Lower {
                self.min_lower = self.hot.iter().fold(DEFAULT_UPPER, |m, h| m.min(h.lower));
            } else {
                self.max_upper = self.hot.iter().fold(DEFAULT_LOWER, |m, h| m.max(h.upper));
            }
            meta.store(self.cold.len(), self.min_lower, self.max_upper);
        }
        removed
    }
}

#[derive(Debug, Clone, Copy)]
struct CornerHot {
    eff: f64,
    v0: i16,
    v1: i16,
    req_faint: u16,
    req_drain: bool,
}

#[derive(Debug)]
pub(crate) struct CornerWatchList {
    side: Side,
    hot: Vec<CornerHot>,
    cold: Vec<JointLazyWatcher>,
    ext: f64,
    env: SmallVec<[i16; 12]>,
}

impl CornerWatchList {
    pub(crate) fn new(side: Side, dims: usize) -> Self {
        Self {
            side,
            hot: Vec::new(),
            cold: Vec::new(),
            ext: if side == Side::Lower {
                DEFAULT_UPPER
            } else {
                DEFAULT_LOWER
            },
            env: SmallVec::from_elem(if side == Side::Lower { i16::MIN } else { i16::MAX }, dims),
        }
    }

    pub(crate) fn push(&mut self, w: JointLazyWatcher, meta: &CornerAtomics) {
        let eff = if self.side == Side::Lower {
            if w.cached_lower > DEFAULT_LOWER + EPSILON
                && clean_req(&w, w.cached_lower_faint, w.cached_lower_drain)
            {
                w.cached_lower
            } else {
                DEFAULT_LOWER
            }
        } else if w.cached_upper < DEFAULT_UPPER - EPSILON
            && clean_req(&w, w.cached_upper_faint, w.cached_upper_drain)
        {
            w.cached_upper
        } else {
            DEFAULT_UPPER
        };
        if self.side == Side::Lower {
            self.ext = self.ext.min(eff);
            extend_max(&mut self.env, &w.vec);
        } else {
            self.ext = self.ext.max(eff);
            extend_min(&mut self.env, &w.vec);
        }
        let (v0, v1) = first_two(&w.vec);
        self.hot.push(CornerHot {
            eff,
            v0,
            v1,
            req_faint: w.req_no_faint_mask,
            req_drain: w.req_no_drain,
        });
        self.cold.push(w);
        meta.store(self.cold.len(), self.ext);
    }

    pub(crate) fn notify(
        &mut self,
        cand: &JointWitness,
        view: &JointGroupView,
        meta: &CornerAtomics,
        wakes: &mut Vec<LazyWakeEvent>,
    ) -> usize {
        let side = self.side;
        if self.cold.is_empty()
            || !side.improves(cand.val, self.ext, EPSILON)
            || side.outside(&cand.vec, &self.env)
        {
            return 0;
        }
        let (cv0, cv1) = first_two(&cand.vec);
        let dims = cand.vec.len();
        let mut removed = 0usize;
        let mut next_ext = if side == Side::Lower {
            DEFAULT_UPPER
        } else {
            DEFAULT_LOWER
        };
        let mut i = 0;
        while i < self.hot.len() {
            let h = &mut self.hot[i];
            if !side.improves(cand.val, h.eff, EPSILON)
                || (h.req_drain && cand.used_drain)
                || crate::solver::arena::faint_req_violated(
                    side == Side::Lower,
                    cand.faint_mask,
                    h.req_faint,
                )
                || (dims >= 1 && if side == Side::Lower { h.v0 < cv0 } else { h.v0 > cv0 })
                || (dims >= 2 && if side == Side::Lower { h.v1 < cv1 } else { h.v1 > cv1 })
            {
                next_ext = if side == Side::Lower {
                    next_ext.min(h.eff)
                } else {
                    next_ext.max(h.eff)
                };
                i += 1;
                continue;
            }
            let w = &mut self.cold[i];
            if let Some(mask) = side.transfer_mask(cand, &w.vec, &w.pp, view) {
                if clean_req(w, mask, cand.used_drain) {
                    emit_wake(side, wakes, w, cand.val, cand.depth, mask, cand.used_drain);
                    if side == Side::Lower {
                        w.cached_lower = cand.val;
                        w.cached_lower_depth = cand.depth;
                        w.cached_lower_faint = mask;
                        w.cached_lower_drain = cand.used_drain;
                    } else {
                        w.cached_upper = cand.val;
                        w.cached_upper_depth = cand.depth;
                        w.cached_upper_faint = mask;
                        w.cached_upper_drain = cand.used_drain;
                    }
                    h.eff = cand.val;
                }
            }
            let alive = if side == Side::Lower {
                h.eff < DEFAULT_UPPER - 1e-9
            } else {
                h.eff > DEFAULT_LOWER + 1e-9
            };
            if !alive {
                self.hot.swap_remove(i);
                self.cold.swap_remove(i);
                removed += 1;
            } else {
                next_ext = if side == Side::Lower {
                    next_ext.min(h.eff)
                } else {
                    next_ext.max(h.eff)
                };
                i += 1;
            }
        }
        self.ext = next_ext;
        if removed > 0 {
            if side == Side::Lower {
                self.env.fill(i16::MIN);
                for w in &self.cold {
                    extend_max(&mut self.env, &w.vec);
                }
            } else {
                self.env.fill(i16::MAX);
                for w in &self.cold {
                    extend_min(&mut self.env, &w.vec);
                }
            }
        }
        meta.store(self.cold.len(), self.ext);
        removed
    }
}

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
            min_lower: AtomicU64::new(f64_to_bits(DEFAULT_UPPER)),
            max_upper: AtomicU64::new(f64_to_bits(DEFAULT_LOWER)),
        }
    }

    #[inline]
    pub(crate) fn store(&self, len: usize, min_lower: f64, max_upper: f64) {
        self.min_lower.store(f64_to_bits(min_lower), Ordering::Relaxed);
        self.max_upper.store(f64_to_bits(max_upper), Ordering::Relaxed);
        self.len.store(len, Ordering::Release);
    }

    #[inline]
    pub(crate) fn may_match(&self, side: Side, val: f64) -> bool {
        if self.len.load(Ordering::Acquire) == 0 {
            return false;
        }
        let ext = bits_to_f64(if side == Side::Lower {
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
            ext: AtomicU64::new(f64_to_bits(if side == Side::Lower {
                DEFAULT_UPPER
            } else {
                DEFAULT_LOWER
            })),
        }
    }

    #[inline]
    pub(crate) fn store(&self, len: usize, ext: f64) {
        self.ext.store(f64_to_bits(ext), Ordering::Relaxed);
        self.len.store(len, Ordering::Release);
    }

    #[inline]
    pub(crate) fn may_match(&self, side: Side, val: f64) -> bool {
        if self.len.load(Ordering::Acquire) == 0 {
            return false;
        }
        side.improves(val, bits_to_f64(self.ext.load(Ordering::Relaxed)), EPSILON)
    }
}
