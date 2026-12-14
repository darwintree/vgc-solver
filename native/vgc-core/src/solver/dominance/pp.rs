//! Bounded Pareto witnesses are independent of subscriber lifetime.
use super::{clean, Bounds, PropagationOutput, ShardedMap};
use crate::context::StaticContext;
use crate::solver::arena::seqlock::Endpoint;
use crate::solver::arena::{BoundSnapshot, ChunkedArena, NodeId, SearchNode, EPSILON};
use crate::solver::pp_domain::{PpDomainId, PpDomainInterner, PpVector};
use crate::solver::signatures::{pp::pp_nonzero_key, MonotoneAnalyzer, PpSignature};
use crate::state::{BattlePhase, PersistentState};
use std::sync::{Arc, RwLock};

const MAX_SUBSCRIBERS: usize = 256;
const MAX_PP_WITNESSES: usize = 64;

#[derive(Debug, Clone, Copy)]
struct PpWitness {
    domain: PpDomainId,
    value: f64,
    depth: u16,
    faint: u16,
    drain: bool,
}

impl PpWitness {
    fn from(s: BoundSnapshot, lower: bool) -> Option<Self> {
        let (value, depth, faint, drain, domain) = s.endpoint(lower);
        (domain != PpDomainId::SOURCE_ONLY && if lower { value > -1.0 } else { value < 1.0 })
            .then_some(Self {
                domain,
                value,
                depth,
                faint,
                drain,
            })
    }
    fn endpoint(self) -> Endpoint {
        (self.value, self.depth, self.faint, self.drain, self.domain)
    }
    fn covers(self, b: Self, lower: bool, pool: &PpDomainInterner) -> bool {
        (if lower {
            self.value >= b.value
        } else {
            self.value <= b.value
        }) && self.depth <= b.depth
            && self.faint & !b.faint == 0
            && (!self.drain || b.drain)
            && pool.subsumes(self.domain, b.domain)
    }
    fn insert(self, list: &mut Vec<Self>, lower: bool, pool: &PpDomainInterner) -> bool {
        if list.iter().any(|w| w.covers(self, lower, pool)) {
            return false;
        }
        list.retain(|w| !self.covers(*w, lower, pool));
        let pos = list.partition_point(|w| {
            if lower {
                w.value >= self.value
            } else {
                w.value <= self.value
            }
        });
        // Strongest first. Eviction forgets an entire proof, never
        // broadens its domain. Still offer this proof to current peers.
        if pos < MAX_PP_WITNESSES {
            if list.len() == MAX_PP_WITNESSES {
                list.pop();
            }
            list.insert(pos, self);
        }
        true
    }
}

#[derive(Debug, Default)]
pub(crate) struct PpGroup {
    lower_witnesses: Vec<PpWitness>,
    upper_witnesses: Vec<PpWitness>,
    subscribers: Vec<NodeId>,
}
impl PpGroup {
    fn best(
        &self,
        pool: &PpDomainInterner,
        pp: &PpVector,
        req: (u16, bool, u16, bool),
    ) -> [Option<Endpoint>; 2] {
        let select = |list: &[PpWitness], lower, faint, drain| {
            list.iter()
                .find(|w| {
                    clean(lower, w.faint, w.drain, faint, drain) && pool.matches(w.domain, pp)
                })
                .map(|w| w.endpoint())
        };
        [
            select(&self.lower_witnesses, true, req.0, req.1),
            select(&self.upper_witnesses, false, req.2, req.3),
        ]
    }
}
pub(crate) struct PpShardStore {
    tolerance: f64,
    groups: ShardedMap<PersistentState, Arc<RwLock<PpGroup>>>,
}

fn signature(node: &SearchNode) -> Option<&PpSignature> {
    node.pp_sig.get().and_then(|sig| sig.as_ref())
}

impl PpShardStore {
    pub(crate) fn heap_bytes(&self) -> usize {
        use crate::solver::memory_report::{state_bytes, vec_bytes};
        self.groups.heap_bytes(state_bytes, |lock| {
            let g = lock.read().unwrap_or_else(|e| e.into_inner());
            vec_bytes(&g.lower_witnesses)
                + vec_bytes(&g.upper_witnesses)
                + vec_bytes(&g.subscribers)
        })
    }

    pub(crate) fn with_tolerance(tolerance: f64) -> Self {
        Self {
            groups: ShardedMap::new(),
            tolerance,
        }
    }

    #[inline]
    fn get_group(&self, sig: &PpSignature) -> Option<Arc<RwLock<PpGroup>>> {
        let map = self.groups.read_hash(sig.group_hash);
        map.get(sig.group_hash, &sig.group_key).cloned()
    }

    fn get_or_create_group(&self, arena: &ChunkedArena, sig: &PpSignature) -> Arc<RwLock<PpGroup>> {
        if let Some(group) = self.get_group(sig) {
            return group;
        }
        let mut map = self.groups.write_hash(sig.group_hash);
        if let Some(group) = map.get(sig.group_hash, &sig.group_key) {
            return group.clone();
        }
        let key = sig.group_key.clone();
        let group = Arc::new(RwLock::new(PpGroup::default()));
        let before = map.storage_at(sig.group_hash);
        let owned = crate::solver::memory_report::state_bytes(&key)
            + crate::solver::memory_report::arc_bytes(&group);
        map.insert(sig.group_hash, key, group.clone());
        arena
            .memory
            .add(map.storage_at(sig.group_hash) - before + owned);
        group
    }

    pub(crate) fn register(
        &self,
        arena: &ChunkedArena,
        root: Option<NodeId>,
        id: NodeId,
    ) -> Option<BoundSnapshot> {
        let node = arena.get(id);
        let sig = signature(node)?;
        let arc = self.get_or_create_group(arena, sig);
        if node.pp_group.set(arc.clone()).is_err() {
            return None;
        }
        if Some(id) == root {
            return Some(node.bound.read());
        }
        // Subscribe and read existing proofs in the same critical section.
        // A racing publisher either appears in best() or sees this subscriber.
        let open = node.bound.read().width() > self.tolerance;
        let [lo, hi] = {
            let mut group = arc.write().unwrap_or_else(|e| e.into_inner());
            if open {
                if group.subscribers.len() == MAX_SUBSCRIBERS {
                    group
                        .subscribers
                        .retain(|&sub| arena.get(sub).bound.read().width() > self.tolerance);
                }
                if group.subscribers.len() < MAX_SUBSCRIBERS {
                    let before = crate::solver::memory_report::vec_bytes(&group.subscribers);
                    group.subscribers.push(id);
                    arena.memory.resize(
                        before,
                        crate::solver::memory_report::vec_bytes(&group.subscribers),
                    );
                }
            }
            group.best(&arena.domains, &sig.pp, (0, false, 0, false))
        };
        if lo.is_some() || hi.is_some() {
            return Some(
                node.bound
                    .write_proofs(Some(&arena.domains), lo, hi, false)
                    .snapshot,
            );
        }
        Some(node.bound.read())
    }

    #[cfg(test)]
    pub(crate) fn propagate(
        &self,
        arena: &ChunkedArena,
        source: NodeId,
        root: Option<NodeId>,
        out: &mut PropagationOutput,
    ) -> Vec<NodeId> {
        self.propagate_snapshot(arena, source, root, arena.get(source).bound.read(), out)
    }

    pub(crate) fn propagate_snapshot(
        &self,
        arena: &ChunkedArena,
        source: NodeId,
        root: Option<NodeId>,
        snap: BoundSnapshot,
        out: &mut PropagationOutput,
    ) -> Vec<NodeId> {
        let node = arena.get(source);
        let mut touched = Vec::new();
        let Some(arc) = node.pp_group.get() else {
            return touched;
        };
        if Some(source) == root {
            return touched;
        }
        let lo = PpWitness::from(snap, true);
        let hi = PpWitness::from(snap, false);
        if lo.is_none() && hi.is_none() {
            return touched;
        }
        let pool = &arena.domains;
        let mut group = arc.write().unwrap_or_else(|e| e.into_inner());
        let bytes = |g: &PpGroup| {
            crate::solver::memory_report::vec_bytes(&g.lower_witnesses)
                + crate::solver::memory_report::vec_bytes(&g.upper_witnesses)
        };
        let before = bytes(&group);
        let lo = lo.filter(|w| w.insert(&mut group.lower_witnesses, true, pool));
        let hi = hi.filter(|w| w.insert(&mut group.upper_witnesses, false, pool));
        arena.memory.resize(before, bytes(&group));
        if lo.is_none() && hi.is_none() {
            return touched;
        }
        // Defer pruning to registration at capacity. Even a retrying
        // seqlock read must not delay the publisher's group handoff.
        if group.subscribers.as_slice() == [source] {
            return touched;
        }
        let subscribers = smallvec::SmallVec::<[NodeId; 32]>::from_slice(&group.subscribers);
        drop(group);

        for id in subscribers {
            if id == source {
                continue;
            }
            let peer = arena.get(id);
            let cur = peer.bound.read();
            if cur.width() <= self.tolerance {
                continue;
            }
            let pp = &signature(peer).unwrap().pp;
            let l = lo.filter(|w| w.value > cur.lower + EPSILON && pool.matches(w.domain, pp));
            let h = hi.filter(|w| w.value < cur.upper - EPSILON && pool.matches(w.domain, pp));
            if l.is_none() && h.is_none() {
                continue;
            }
            let r = peer.bound.write_proofs(
                Some(pool),
                l.map(PpWitness::endpoint),
                h.map(PpWitness::endpoint),
                false,
            );
            if r.changed {
                out.pp_updates += u64::from(r.lower_improved) + u64::from(r.upper_improved);
                out.updated_nodes.push(id);
                touched.push(id);
            }
        }
        touched
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn query(
        &self,
        analyzer: &MonotoneAnalyzer,
        ctx: &StaticContext,
        arena: &ChunkedArena,
        snapshot: &PersistentState,
        bounds: &mut Bounds,
        req: (u16, bool, u16, bool),
        scratch: &mut PersistentState,
    ) {
        if !analyzer.pp_linear_safe || !matches!(snapshot.phase, BattlePhase::Turn) {
            return;
        }
        let Some(pp) = pp_nonzero_key(ctx, snapshot, scratch, 0) else {
            return;
        };
        let hash = crate::state::fx_hash(scratch);
        let Some(arc) = self.groups.read_hash(hash).get(hash, scratch).cloned() else {
            return;
        };
        let group = arc.read().unwrap_or_else(|e| e.into_inner());
        let [lo, hi] = group.best(&arena.domains, &pp, req);
        if let Some((v, d, f, r, id)) = lo {
            if v > bounds.lower + EPSILON {
                bounds.lower = v.min(bounds.upper);
                bounds.lower_depth = d;
                bounds.lower_faint_mask = f;
                bounds.lower_used_drain = r;
                bounds.lower_pp_domain = id;
            }
        }
        if let Some((v, d, f, r, id)) = hi {
            if v < bounds.upper - EPSILON {
                bounds.upper = v.max(bounds.lower);
                bounds.upper_depth = d;
                bounds.upper_faint_mask = f;
                bounds.upper_used_drain = r;
                bounds.upper_pp_domain = id;
            }
        }
    }
}

#[test]
fn incomparable_pinned_vectors_retain_bounded_strongest_proofs() {
    use crate::solver::pp_domain::CanonicalPpDomain;
    let pool = PpDomainInterner::default();
    let mut group = PpGroup::default();
    let vector = |i: usize| {
        let mut pp = [0; 24];
        for (k, x) in pp[..4].iter_mut().enumerate() {
            *x = 1 + ((i >> (4 * k)) & 15) as u8;
        }
        pp
    };
    // 16^4 incomparable exact domains. Equal lower values stress ties,
    // decreasing upper values force eviction of the weakest proof.
    const COUNT: usize = 1 << 16;
    for i in 0..COUNT {
        let domain = pool.intern(CanonicalPpDomain::new(&vector(i), [0; 24], 15, 15));
        let mut w = PpWitness {
            domain,
            value: 0.0,
            depth: 1,
            faint: 0,
            drain: false,
        };
        w.insert(&mut group.lower_witnesses, true, &pool);
        w.value = 1.0 - (i + 1) as f64 / COUNT as f64;
        w.insert(&mut group.upper_witnesses, false, &pool);
    }
    assert_eq!(group.lower_witnesses.len(), MAX_PP_WITNESSES);
    assert_eq!(group.upper_witnesses.len(), MAX_PP_WITNESSES);
    for i in [
        0,
        MAX_PP_WITNESSES - 1,
        MAX_PP_WITNESSES,
        COUNT - MAX_PP_WITNESSES - 1,
        COUNT - MAX_PP_WITNESSES,
        COUNT - 1,
    ] {
        let [lo, hi] = group.best(&pool, &vector(i), (0, false, 0, false));
        let value = 1.0 - (i + 1) as f64 / COUNT as f64;
        assert_eq!(lo.map(|e| e.0), (i < MAX_PP_WITNESSES).then_some(0.0));
        assert_eq!(
            hi.map(|e| e.0),
            (i >= COUNT - MAX_PP_WITNESSES).then_some(value)
        );
    }
}
