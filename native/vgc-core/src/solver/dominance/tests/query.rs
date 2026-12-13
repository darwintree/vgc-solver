//! Lazy snapshot query cleanliness gates.

use super::support::*;
use crate::solver::arena::{NodeId, EPSILON};
use crate::solver::dominance::joint::JointShardStore;
use crate::solver::dominance::{Bounds, PropagationOutput};

#[test]
fn joint_query_skips_dirty_witness_for_clean_request() {
    let key = state(100, [16, 16, 16, 16]);
    let arena = arena_of(&[key.clone(), key.clone()]);
    let (a, b) = (NodeId(0), NodeId(1));
    let _ = arena.get(a).joint_sig.set(Some(joint_sig(
        key.clone(),
        [100, -100],
        [16, 16, 16, 16],
        [0, 0],
    )));
    let _ = arena
        .get(b)
        .joint_sig
        .set(Some(joint_sig(key, [100, -90], [16, 16, 16, 16], [0, 0])));
    let store = JointShardStore::new();
    assert!(store.register(&arena, None, a));
    assert!(store.register(&arena, None, b));
    arena.get(a).bound.update_lower(0.5, 2, 0, false);
    let mut out = PropagationOutput::default();
    store.propagate(&arena, a, None, &mut out);

    let target = arena.get(b).joint_sig.get().unwrap().as_ref().unwrap();
    let mut clean_bounds = Bounds::unbounded();
    store.query(target, &mut clean_bounds, (0, false, 0, false));
    assert!((clean_bounds.lower - 0.5).abs() <= EPSILON);
    assert_eq!(clean_bounds.lower_faint_mask, 0b010);

    let mut dirty_req = Bounds::unbounded();
    store.query(target, &mut dirty_req, (0b010, false, 0, false));
    assert!((dirty_req.lower - (-1.0)).abs() <= EPSILON);
}
