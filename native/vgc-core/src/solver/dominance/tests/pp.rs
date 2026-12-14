use super::support::*;
use crate::solver::arena::{ChunkedArena, NodeId, ShardedTT};
use crate::solver::dominance::{pp::PpShardStore, DominanceIndex, PropagationOutput};
use crate::solver::pp_domain::{CanonicalPpDomain, PpDomainId as Id, Roster};
use crate::solver::signatures::MonotoneAnalyzer;

fn domain(arena: &ChunkedArena, pp: [u8; 4], threshold: u8) -> Id {
    arena.domains.intern(CanonicalPpDomain::new(
        &test_pp(pp),
        test_pp([threshold, 0, 0, 0]),
        0,
        15,
    ))
}

fn register(arena: &ChunkedArena, store: &PpShardStore, pp: [u8; 4]) -> NodeId {
    let id = arena.alloc(state(100, pp), None).unwrap();
    arena
        .get(id)
        .pp_sig
        .set(Some(pp_sig(state(100, [255; 4]), pp)))
        .unwrap();
    store.register(arena, None, id).unwrap();
    id
}

#[test]
fn two_hops_preserve_exact_and_threshold_constraints() {
    let arena = ChunkedArena::new();
    let store = PpShardStore::with_tolerance(0.0);
    let a = register(&arena, &store, [2, 8, 12, 4]);
    let b = register(&arena, &store, [2, 1, 15, 1]);
    let exact = domain(&arena, [2, 8, 12, 4], 2);
    let mut out = PropagationOutput::default();
    arena
        .get(a)
        .bound
        .publish(&arena.domains, true, (0.75, 45, 1, true, exact));
    store.propagate(&arena, a, None, &mut out);
    let snap = arena.get(b).bound.read();
    assert_eq!((snap.lower, snap.lower_pp_domain), (0.75, exact));
    store.propagate(&arena, b, None, &mut out);
    let c = register(&arena, &store, [3, 1, 15, 1]);
    assert_eq!(arena.get(c).bound.read().lower, -1.0);

    let threshold = domain(&arena, [8; 4], 5);
    let d = register(&arena, &store, [8; 4]);
    arena
        .get(d)
        .bound
        .publish(&arena.domains, false, (0.85, 1, 0, false, threshold));
    store.propagate(&arena, d, None, &mut out);
    let e = register(&arena, &store, [6, 2, 1, 3]);
    assert_eq!(arena.get(e).bound.read().upper_pp_domain, threshold);
    store.propagate(&arena, e, None, &mut out);
    let f = register(&arena, &store, [5, 2, 1, 3]);
    assert_eq!(arena.get(f).bound.read().upper, 1.0);
}

#[test]
fn closed_donor_past_subscriber_limit_still_serves_new_nodes() {
    let arena = ChunkedArena::new();
    let store = PpShardStore::with_tolerance(0.04);
    for i in 0..300 {
        register(
            &arena,
            &store,
            [8, (i % 15 + 1) as u8, (i / 15 + 1) as u8, 1],
        );
    }
    let id = register(&arena, &store, [16; 4]);
    let d = domain(&arena, [16; 4], 1);
    let n = arena.get(id);
    let mut out = PropagationOutput::default();
    n.bound.publish(&arena.domains, true, (0.5, 3, 0, false, d));
    n.bound
        .publish(&arena.domains, false, (0.5, 3, 0, false, d));
    store.propagate(&arena, id, None, &mut out);
    let b = register(&arena, &store, [2, 2, 2, 2]);
    assert_eq!(arena.get(b).bound.read(), n.bound.read());
}

#[test]
fn lazy_lookup_preserves_clean_weaker_and_broader_witnesses() {
    let arena = ChunkedArena::new();
    let index = DominanceIndex::new();
    let ctx = test_ctx();
    let a = MonotoneAnalyzer::new(&ctx);
    let s = state(100, [12; 4]);
    let id = arena.alloc(s.clone(), None).unwrap();
    arena.get(id).pp_sig.set(a.pp_signature(&ctx, &s)).unwrap();
    index.pp.register(&arena, None, id).unwrap();
    let mut out = PropagationOutput::default();
    let src = Roster::read(&s).unwrap();
    let d = |t| {
        arena.domains.intern(CanonicalPpDomain::new(
            &src.pp,
            test_pp([t, 0, 0, 0]),
            0,
            src.alive,
        ))
    };
    for (v, t, mask) in [(0.2, 1, 0), (0.4, 4, 0), (0.6, 4, 1)] {
        arena
            .get(id)
            .bound
            .publish(&arena.domains, true, (v, 3, mask, false, d(t)));
        index.pp.propagate(&arena, id, None, &mut out);
    }
    let tt = ShardedTT::new();
    for (p, req, v, t) in [(2, 0, 0.2, 1), (5, 1, 0.4, 4), (5, 0, 0.6, 4)] {
        let b = index.query_lazy_snapshot(
            &ctx,
            &a,
            &arena,
            &tt,
            &state(100, [p; 4]),
            req,
            false,
            0,
            false,
        );
        assert_eq!((b.lower, b.lower_pp_domain), (v, d(t)));
    }
}

#[test]
fn local_proof_never_serves_other_vectors() {
    let arena = ChunkedArena::new();
    let store = PpShardStore::with_tolerance(0.0);
    let a = register(&arena, &store, [8; 4]);
    arena.get(a).bound.update_lower(0.5, 1, 0, false);
    store.propagate(&arena, a, None, &mut Default::default());
    let b = register(&arena, &store, [9; 4]);
    assert_eq!(arena.get(b).bound.read().lower, -1.0);
}

#[test]
fn delayed_publication_preserves_a_broader_lower_proof() {
    let arena = ChunkedArena::new();
    let index = DominanceIndex::new();
    let source = register(&arena, &index.pp, [12; 4]);
    let peer = register(&arena, &index.pp, [2; 4]);
    let broad = domain(&arena, [12; 4], 1);
    let narrow = domain(&arena, [12; 4], 4);
    let bound = &arena.get(source).bound;
    let first = bound.publish(&arena.domains, true, (0.2, 3, 0, false, broad));
    let second = bound.publish(&arena.domains, true, (0.6, 5, 0, false, narrow));
    assert!(first.changed && second.changed);

    // Worker two indexes its proof before worker one releases its snapshot.
    let mut out = PropagationOutput::default();
    for snapshot in [second.snapshot, first.snapshot] {
        index.propagate_snapshots(&arena, source, None, &[snapshot], &mut out);
    }
    assert!(out.updated_nodes.contains(&peer));
    let late = register(&arena, &index.pp, [3; 4]);
    let strong = register(&arena, &index.pp, [5; 4]);
    for (id, value, depth, domain) in [
        (peer, 0.2, 3, broad),
        (late, 0.2, 3, broad),
        (strong, 0.6, 5, narrow),
    ] {
        let s = arena.get(id).bound.read();
        assert_eq!(
            (s.lower, s.lower_depth, s.lower_pp_domain),
            (value, depth, domain)
        );
    }
}
