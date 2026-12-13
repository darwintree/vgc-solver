//! Joint HPxPP transfer, witness and watcher tests.

use super::support::*;
use crate::solver::arena::EPSILON;
use crate::solver::dominance::joint::{JointGroupView, JointShardStore, JointWitness};
use crate::solver::dominance::PropagationOutput;

fn view(modes: [u8; 2]) -> JointGroupView {
    JointGroupView {
        sides: smallvec::SmallVec::from_slice(&[0u8, 1u8]),
        bits: smallvec::SmallVec::from_slice(&[1u16, 2u16]),
        modes: smallvec::SmallVec::from_slice(&modes),
        max_pp_loss_per_turn: 2,
    }
}

fn witness(vec: [i16; 2], val: f64, faint: u16, drain: bool) -> JointWitness {
    JointWitness {
        vec: smallvec::SmallVec::from_slice(&vec),
        pp: smallvec::SmallVec::from_slice(&[16u8, 16, 16, 16]),
        val,
        depth: 2,
        faint_mask: faint,
        used_drain: drain,
    }
}

#[test]
fn transfer_lower_unconditional_mode() {
    let group = view([0, 0]);
    let w = witness([100, -100], 0.5, 0b001, true);
    let mask = super::super::joint_transfer_lower_mask(&w, &[100, -90], &[16, 16, 16, 16], &group);
    assert_eq!(mask, Some(0b011));
}

#[test]
fn transfer_lower_mode1_blocked_by_drain_and_sets_opp_faint() {
    let group = view([0, 1]);
    let w = witness([100, -100], 0.5, 0, true);
    assert!(
        super::super::joint_transfer_lower_mask(&w, &[100, -90], &[16, 16, 16, 16], &group)
            .is_none()
    );
    let w = witness([100, -100], 0.5, 0, false);
    assert_eq!(
        super::super::joint_transfer_lower_mask(&w, &[100, -90], &[16, 16, 16, 16], &group),
        Some(0b010)
    );
}

#[test]
fn transfer_lower_mode2_blocks_opp_hp_decrease_only() {
    let group = view([2, 2]);
    // Worse P2 HP than the witness is blocked by survive-self.
    let w = witness([100, -100], 0.5, 0, false);
    assert!(
        super::super::joint_transfer_lower_mask(&w, &[100, -90], &[16, 16, 16, 16], &group)
            .is_none()
    );
    // Equal P2 HP is allowed and produces a clean faint mask.
    assert_eq!(
        super::super::joint_transfer_lower_mask(&w, &[100, -100], &[16, 16, 16, 16], &group),
        Some(0)
    );
}

#[test]
fn transfer_lower_mode2_blocked_when_self_fainted_and_self_hp_rises() {
    let group = view([2, 2]);
    let w = witness([100, -100], 0.5, 0b001, false);
    assert!(
        super::super::joint_transfer_lower_mask(&w, &[110, -100], &[16, 16, 16, 16], &group)
            .is_none()
    );
    let w = witness([100, -100], 0.5, 0, false);
    assert_eq!(
        super::super::joint_transfer_lower_mask(&w, &[110, -100], &[16, 16, 16, 16], &group),
        Some(0)
    );
}

#[test]
fn transfer_upper_is_dual() {
    let group = view([0, 0]);
    let w = witness([100, -100], 0.3, 0, false);
    // P1 HP decreases: out faint gains P1 bit, unconditional mode allows it.
    assert_eq!(
        super::super::joint_transfer_upper_mask(&w, &[90, -100], &[16, 16, 16, 16], &group),
        Some(0b001)
    );
    // P2 HP increases is fine for unconditional mode.
    assert_eq!(
        super::super::joint_transfer_upper_mask(&w, &[100, -110], &[16, 16, 16, 16], &group),
        Some(0)
    );
    // Mode 2 forbids decreasing P1 HP.
    let strict = view([2, 0]);
    assert!(
        super::super::joint_transfer_upper_mask(&w, &[90, -100], &[16, 16, 16, 16], &strict)
            .is_none()
    );
    // Mode 1 forbids decreasing P1 HP when the witness drained.
    let drain = witness([100, -100], 0.3, 0, true);
    let no_drain_opp = view([1, 0]);
    assert!(super::super::joint_transfer_upper_mask(
        &drain,
        &[90, -100],
        &[16, 16, 16, 16],
        &no_drain_opp
    )
    .is_none());
}

#[test]
fn witness_dominance_requires_wider_coverage_and_clean_witness() {
    let group = view([0, 0]);
    let stronger = witness([90, -100], 0.5, 0, false);
    let weaker = witness([100, -100], 0.4, 0, false);
    assert!(super::super::joint_lower_witness_dominates(
        &stronger, &weaker, &group
    ));
    assert!(!super::super::joint_lower_witness_dominates(
        &weaker, &stronger, &group
    ));

    let upper_strong = witness([110, -100], 0.2, 0, false);
    let upper_weak = witness([100, -100], 0.3, 0, false);
    assert!(super::super::joint_upper_witness_dominates(
        &upper_strong,
        &upper_weak,
        &group
    ));
    assert!(!super::super::joint_upper_witness_dominates(
        &upper_weak,
        &upper_strong,
        &group
    ));

    let dirty = witness([90, -100], 0.5, 0b001, false);
    assert!(!super::super::joint_lower_witness_dominates(
        &dirty, &weaker, &group
    ));
}

#[test]
fn joint_register_pulls_lower_witness_including_faint_target() {
    let key = state(100, [16, 16, 16, 16]);
    let arena = arena_of(&[key.clone(), key.clone()]);
    let (a, b) = (
        crate::solver::arena::NodeId(0),
        crate::solver::arena::NodeId(1),
    );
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
    let peer = arena.get(b).bound.read();
    assert!((peer.lower - 0.5).abs() <= EPSILON);
    assert_eq!(peer.lower_faint_mask, 0b010);
}

#[test]
fn joint_active_node_gets_peer_witness_on_register() {
    let key = state(100, [16, 16, 16, 16]);
    let arena = arena_of(&[key.clone(), key.clone()]);
    let (a, b) = (
        crate::solver::arena::NodeId(0),
        crate::solver::arena::NodeId(1),
    );
    let _ = arena.get(a).joint_sig.set(Some(joint_sig(
        key.clone(),
        [100, -100],
        [16, 16, 16, 16],
        [0, 0],
    )));
    let _ = arena
        .get(b)
        .joint_sig
        .set(Some(joint_sig(key, [100, -100], [16, 16, 16, 16], [0, 0])));
    let store = JointShardStore::new();
    assert!(store.register(&arena, None, a));
    arena.get(a).bound.update_lower(0.5, 2, 0, false);
    let mut out = PropagationOutput::default();
    store.propagate(&arena, a, None, &mut out);
    assert!(store.register(&arena, None, b));
    let peer = arena.get(b).bound.read();
    assert!((peer.lower - 0.5).abs() <= EPSILON);
    assert!((peer.upper - 1.0).abs() <= EPSILON);
}

#[test]
fn joint_split_watchers_and_envelope_filter_wake_exact_targets() {
    let key = state(100, [16, 16, 16, 16]);
    let arena = arena_of(&[key.clone(), key.clone()]);
    let (high_src, low_src) = (
        crate::solver::arena::NodeId(0),
        crate::solver::arena::NodeId(1),
    );
    let _ = arena.get(high_src).joint_sig.set(Some(joint_sig(
        key.clone(),
        [120, -100],
        [16, 16, 16, 16],
        [0, 0],
    )));
    let _ = arena.get(low_src).joint_sig.set(Some(joint_sig(
        key.clone(),
        [80, -100],
        [16, 16, 16, 16],
        [0, 0],
    )));
    let watcher_sig = joint_sig(key, [100, -100], [16, 16, 16, 16], [0, 0]);
    let store = JointShardStore::new();
    assert!(store.register(&arena, None, high_src));
    assert!(store.register(&arena, None, low_src));
    assert!(store.register_lazy_watcher(
        &watcher_sig,
        crate::solver::arena::NodeId(0),
        0,
        1,
        1,
        0,
        false,
        -1.0,
        1.0,
    ));
    assert!(store.register_lazy_watcher(
        &watcher_sig,
        crate::solver::arena::NodeId(0),
        0,
        2,
        2,
        0,
        false,
        -1.0,
        1.0,
    ));

    // high_src ([120, -100]) cannot lower-dominate watcher ([100, -100]), so envelope skips kind=1;
    // it DOES upper-dominate watcher ([100, -100]), waking only kind=2.
    arena.get(high_src).bound.update_lower(0.2, 2, 0, false);
    arena.get(high_src).bound.update_upper(0.6, 2, 0, false);
    let mut out = PropagationOutput::default();
    store.propagate(&arena, high_src, None, &mut out);
    assert_eq!(out.lazy_wakes.len(), 1);
    assert_eq!(out.lazy_wakes[0].kind, 2);
    assert_eq!(out.lazy_wakes[0].upper.map(|u| u.0), Some(0.6));

    // low_src ([80, -100]) lower-dominates watcher ([100, -100]), waking only kind=1.
    arena.get(low_src).bound.update_lower(0.5, 2, 0, false);
    out.clear();
    store.propagate(&arena, low_src, None, &mut out);
    assert_eq!(out.lazy_wakes.len(), 1);
    assert_eq!(out.lazy_wakes[0].kind, 1);
    assert_eq!(out.lazy_wakes[0].lower.map(|l| l.0), Some(0.5));
}

#[test]
fn joint_delta_coalesces_non_tight_micro_ticks_but_flushes_tight_bounds() {
    let key = state(100, [16, 16, 16, 16]);
    let arena = arena_of(&[key.clone(), key.clone()]);
    let (a, b) = (
        crate::solver::arena::NodeId(0),
        crate::solver::arena::NodeId(1),
    );
    let _ = arena.get(a).joint_sig.set(Some(joint_sig(
        key.clone(),
        [100, -100],
        [16, 16, 16, 16],
        [0, 0],
    )));
    let _ = arena
        .get(b)
        .joint_sig
        .set(Some(joint_sig(key, [100, -100], [16, 16, 16, 16], [0, 0])));
    let store = JointShardStore::with_tolerance(0.04);
    assert!(store.register(&arena, None, a));
    assert!(store.register(&arena, None, b));

    let mut out = PropagationOutput::default();
    arena.get(a).bound.update_lower(0.500, 2, 0, false);
    store.propagate(&arena, a, None, &mut out);
    assert!((arena.get(b).bound.read().lower - 0.500).abs() <= EPSILON);

    // Non-tight micro-tick (< prop_delta = 0.002) is coalesced without subscriber lock.
    out.clear();
    arena.get(a).bound.update_lower(0.501, 2, 0, false);
    store.propagate(&arena, a, None, &mut out);
    assert_eq!(out.pp_updates, 0);
    assert!((arena.get(b).bound.read().lower - 0.500).abs() <= EPSILON);

    // Meaningful step (> 0.002) propagates immediately.
    out.clear();
    arena.get(a).bound.update_lower(0.505, 2, 0, false);
    store.propagate(&arena, a, None, &mut out);
    assert_eq!(out.pp_updates, 1);
    assert!((arena.get(b).bound.read().lower - 0.505).abs() <= EPSILON);

    // Tight/converged node (width <= 0.04) flushes even a < 0.002 step at full precision.
    out.clear();
    arena.get(a).bound.update_lower(0.506, 2, 0, false);
    arena.get(a).bound.update_upper(0.520, 2, 0, false);
    store.propagate(&arena, a, None, &mut out);
    let peer = arena.get(b).bound.read();
    assert!((peer.lower - 0.506).abs() <= EPSILON);
    assert!((peer.upper - 0.520).abs() <= EPSILON);
}
