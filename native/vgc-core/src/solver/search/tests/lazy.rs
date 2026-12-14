use super::certificates::{damage_position, large_position};
use super::*;
use crate::solver::arena::{BoundedOutcome, NodeId};
use crate::solver::backup::BackupScratch;
use crate::solver::pp_domain::{PpDomainId, Requirements, Roster};
use crate::solver::search::ops;

// Seed only the PP index, so registration still has to bridge to HP and Joint.
fn seed(solver: &SharedSolver, witness: NodeId, both: bool) -> PpDomainId {
    let arena = &solver.arena;
    let node = arena.get(witness);
    let mut proof = Requirements::default();
    proof.req[0] = 2;
    let id = proof.publish(&arena.domains, Roster::read(&node.state).as_ref());
    node.bound
        .publish(&arena.domains, true, (0.25, 2, 0, false, id));
    if both {
        node.bound
            .publish(&arena.domains, false, (0.75, 2, 0, false, id));
    }
    solver
        .dominance
        .pp
        .propagate(arena, witness, None, &mut Default::default());
    id
}

fn lazy_hp_box(
    solver: &SharedSolver,
    base: crate::state::PersistentState,
    probability: f64,
) -> BoundedOutcome {
    use crate::solver::signatures::{
        box_outcome::make_box_or_singleton, AxisMonoMode, MultiHpAxis, SolverTransitionOutcome,
    };
    let hp = base.sides[0].pokemon[0].hp;
    let entries = [hp - 1, hp]
        .into_iter()
        .map(|hp| crate::state::HpEntry { hp, prob: 0.5 })
        .collect();
    let axis = MultiHpAxis::new(0, 0, entries, AxisMonoMode::Unconditional, false, false);
    let SolverTransitionOutcome::MonotoneBox(data) =
        make_box_or_singleton(&solver.ctx, 0, &base.into(), probability, vec![axis])
    else {
        unreachable!()
    };
    BoundedOutcome::monotone_box(data)
}

#[test]
fn lazy_requery_tightens_siblings_and_attaches_tt_hits_before_allocating() {
    let ctx = damage_position();
    let (solver, root, limits) = prepare(ctx.clone(), make_state(&ctx), options(100, 0.04));
    let solver = Advance::new(&solver, limits);
    let mut scratch = BackupScratch::new();
    let parent = ops::intern_state(&solver, root.clone(), &mut scratch).unwrap();
    ops::initialize_node(&solver, parent);
    let snapshot = |pp| {
        let mut s = root.clone();
        s.sides[0].pokemon[0].pp[0] = pp;
        s.canonicalize_in_place(&solver.ctx);
        s
    };
    let witness = ops::intern_state(&solver, snapshot(12), &mut scratch).unwrap();
    let id = seed(&solver, witness, true);
    // Seed the PP group for the other HP endpoint as well.
    let mut lower = snapshot(12);
    lower.sides[0].pokemon[0].hp -= 1;
    let lower = ops::intern_state(&solver, lower, &mut scratch).unwrap();
    seed(&solver, lower, false);
    let lock = solver.arena.get(parent).matrix.get().unwrap();
    let gid = {
        let mut m = lock.write().unwrap();
        let gid = m.get_or_create_group(0, 0).0;
        let mut corners = lazy_hp_box(&solver, snapshot(14), 0.5);
        corners.lazy_lower = Some(-1.0);
        corners.lazy_upper = Some(1.0);
        m.group_mut(gid).outcomes = Some(vec![
            BoundedOutcome::concrete_lazy(0.25, snapshot(13), 0),
            corners,
            BoundedOutcome::concrete_lazy(0.25, snapshot(12), 0),
        ]);
        gid
    };
    assert!(ops::materialize_lazy(
        &solver,
        parent,
        gid,
        0,
        0,
        0,
        &mut scratch
    ));
    assert_eq!(solver.arena.len(), 3);
    {
        let m = lock.read().unwrap();
        let o = m.outcome(gid, 0).unwrap();
        assert_eq!((o.lazy_lower, o.lazy_upper), (Some(0.25), Some(0.75)));
        assert_eq!((o.lazy_lower_pp_domain, o.lazy_upper_pp_domain), (id, id));
        let corners = m.outcome(gid, 1).unwrap();
        assert_eq!(
            (corners.lazy_lower, corners.lazy_upper),
            (Some(0.25), Some(0.75))
        );
        assert_eq!(m.outcome(gid, 2).unwrap().child, Some(witness));
        assert!(m.group(gid).dirty);
    }
    assert!(ops::materialize_lazy(
        &solver,
        parent,
        gid,
        0,
        0,
        0,
        &mut scratch
    ));
    let child = lock.read().unwrap().outcome(gid, 0).unwrap().child.unwrap();
    assert!(solver.arena.get(child).is_initialized());
    assert_eq!(solver.arena.len(), 4);
}

#[test]
fn registration_backs_up_both_lazy_wakes_and_improved_peers() {
    let ctx = large_position();
    let (solver, root, limits) = prepare(ctx.clone(), make_state(&ctx), options(100, 0.04));
    let solver = Advance::new(&solver, limits);
    let mut scratch = BackupScratch::new();
    let parent = ops::intern_state(&solver, root.clone(), &mut scratch).unwrap();
    ops::initialize_node(&solver, parent);
    let snapshot = |hp, pp| {
        let mut s = root.clone();
        s.sides[0].pokemon[0].hp = hp;
        s.sides[0].pokemon[0].pp[0] = pp;
        s.canonicalize_in_place(&solver.ctx);
        s
    };
    let witness = ops::intern_state(&solver, snapshot(90, 12), &mut scratch).unwrap();
    let peer = ops::intern_state(&solver, snapshot(95, 14), &mut scratch).unwrap();
    let lazy = snapshot(96, 15);
    let sig = solver
        .analyzer
        .joint_mono_pp_signature(&solver.ctx, &lazy)
        .unwrap();
    let lock = solver.arena.get(parent).matrix.get().unwrap();
    let (direct, watched) = {
        let mut m = lock.write().unwrap();
        let direct = m.get_or_create_group(0, 0).0;
        let watched = m.get_or_create_group(0, 1).0;
        m.group_mut(direct).outcomes = Some(vec![BoundedOutcome::concrete_interned(1.0, peer, 0)]);
        m.group_mut(watched).outcomes =
            Some(vec![BoundedOutcome::concrete_lazy(1.0, lazy.clone(), 0)]);
        (direct, watched)
    };
    solver.link_child(parent, direct, peer);
    solver.dominance.register_lazy_watchers(
        &solver.arena,
        lazy,
        Some(&sig),
        parent,
        watched,
        0,
        0,
        0,
        false,
        -1.0,
        1.0,
    );
    let id = seed(&solver, witness, false);
    // Registration pulls the PP-compatible bound and publishes it at higher HP.
    ops::intern_state(&solver, snapshot(90, 14), &mut scratch).unwrap();
    let m = lock.read().unwrap();
    assert_eq!(m.outcome(watched, 0).unwrap().lazy_lower_pp_domain, id);
    assert_eq!(solver.arena.get(peer).bound.read().lower_pp_domain, id);
    assert_eq!(m.group(direct).lower, 0.25);
    assert_eq!(m.group(watched).lower, 0.25);
}

#[test]
fn backup_publishes_distinct_composed_cell_and_matrix_endpoints() {
    let ctx = damage_position();
    let (solver, root, limits) = prepare(ctx.clone(), make_state(&ctx), options(100, 0.04));
    let solver = Advance::new(&solver, limits);
    let mut scratch = BackupScratch::new();
    let parent = ops::intern_state(&solver, root.clone(), &mut scratch).unwrap();
    ops::initialize_node(&solver, parent);
    let mut child = root.clone();
    for side in &mut child.sides {
        side.pokemon[0].pp[0] -= 1;
    }
    let child = ops::intern_state(&solver, child, &mut scratch).unwrap();
    let child_node = solver.arena.get(child);
    let child_src = Roster::read(&child_node.state).unwrap();
    let pool = &solver.arena.domains;
    let mut proof = Requirements::default();
    proof.req[0] = 2;
    let lo = proof.publish(pool, Some(&child_src));
    proof.req[0] = 4;
    let hi = proof.publish(pool, Some(&child_src));
    child_node.bound.publish(pool, true, (0.1, 2, 0, false, lo));
    child_node
        .bound
        .publish(pool, false, (0.5, 2, 0, false, hi));
    let node = solver.arena.get(parent);
    let lock = node.matrix.get().unwrap();
    {
        let mut m = lock.write().unwrap();
        let gid = m.get_or_create_group(0, 0).0;
        let g = m.group_mut(gid);
        g.remaining_probability = 0.25;
        g.outcomes = Some(vec![
            BoundedOutcome::terminal(0.25, 1.0, 0),
            BoundedOutcome::concrete_interned(0.5, child, 0),
        ]);
        m.mark_group_dirty(gid);
    }
    crate::solver::backup::backup_from(&solver, &[parent], &mut scratch, false);
    let snap = node.bound.read();
    let m = lock.read().unwrap();
    let group = m.group(m.group_id(0, 0).unwrap());
    assert_eq!(
        snap.lower_pp_domain,
        group.pp_proofs[0].publish(pool, node.roster.as_ref())
    );
    assert_eq!(
        snap.upper_pp_domain,
        group.pp_proofs[1].publish(pool, node.roster.as_ref())
    );
    assert!((snap.lower - 0.05).abs() < 1e-12 && (snap.upper - 0.75).abs() < 1e-12);
    let mut q = Roster::read(&root).unwrap().pp;
    for (x, l, h) in [
        (3, false, false),
        (4, true, false),
        (5, true, false),
        (6, true, true),
    ] {
        q[0] = x;
        assert_eq!(pool.matches(snap.lower_pp_domain, &q), l);
        assert_eq!(pool.matches(snap.upper_pp_domain, &q), h);
    }
    q[12] = 1;
    assert!(!pool.matches(snap.lower_pp_domain, &q));
}

#[test]
fn repeated_child_domain_intersects_live_depletion_and_ko_separately() {
    let ctx = large_position();
    let (solver, root, limits) = prepare(ctx.clone(), make_state(&ctx), options(100, 0.04));
    let solver = Advance::new(&solver, limits);
    let mut scratch = BackupScratch::new();
    let parent = ops::intern_state(&solver, root.clone(), &mut scratch).unwrap();
    ops::initialize_node(&solver, parent);
    let node = solver.arena.get(parent);
    let pool = &solver.arena.domains;
    let mut depleted = root.clone();
    depleted.sides[0].pokemon[2].pp = [0; 4];
    let mut ko = depleted.clone();
    ko.sides[0].pokemon[2].fainted = true;
    let mut proof = Requirements::default();
    proof.req[0] = 2;
    let domain = proof.publish(pool, Roster::read(&ko).as_ref());
    assert_eq!(
        domain,
        proof.publish(pool, Roster::read(&depleted).as_ref())
    );
    let roll = |state| {
        let mut o = BoundedOutcome::concrete_lazy(0.5, state, 0);
        o.lazy_lower = Some(0.25);
        o.lazy_lower_pp_domain = domain;
        o
    };
    let lock = node.matrix.get().unwrap();
    let gid = {
        let mut m = lock.write().unwrap();
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![roll(ko), roll(depleted)]);
        m.mark_group_dirty(gid);
        gid
    };
    crate::solver::backup::backup_from(&solver, &[parent], &mut scratch, false);
    let m = lock.read().unwrap();
    let id = m.group(gid).pp_proofs[0].publish(pool, node.roster.as_ref());
    let mut q = node.roster.unwrap().pp;
    assert!(pool.matches(id, &q));
    q[8] -= 1;
    assert!(!pool.matches(id, &q));
}

#[test]
fn strict_frontier_requeries_an_unsubscribed_leaf_below_one_nanounit() {
    for kind in [0, 1] {
        check_strict_frontier(kind);
    }
}

fn check_strict_frontier(kind: u8) {
    use crate::solver::frontier::{
        find_any_frontier, select_frontier, FrontierAction, FrontierScratch,
    };
    use crate::solver::search::frontier_config;
    let ctx = damage_position();
    let (solver, root, limits) = prepare(ctx.clone(), make_state(&ctx), options(100, 1e-10));
    let solver = Advance::new(&solver, limits);
    let mut scratch = BackupScratch::new();
    let id = ops::intern_state(&solver, root.clone(), &mut scratch).unwrap();
    ops::initialize_node(&solver, id);
    let mut child = root.clone();
    child.sides[0].pokemon[0].hp -= 1;
    let target = ops::intern_state(&solver, child.clone(), &mut scratch).unwrap();
    solver
        .arena
        .get(target)
        .bound
        .update_lower(1.0, 1, 0, false);
    let mut lazy = if kind == 0 {
        BoundedOutcome::concrete_lazy(1.0, child, 0)
    } else {
        lazy_hp_box(&solver, root, 1.0)
    };
    lazy.lazy_lower = Some(1.0 - 5e-10);
    lazy.lazy_upper = Some(1.0);
    let node = solver.arena.get(id);
    let gid = {
        let mut m = node.matrix.get().unwrap().write().unwrap();
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![lazy]);
        m.mark_group_dirty(gid);
        gid
    };
    crate::solver::backup::backup_from(&solver, &[id], &mut scratch, false);
    let width = solver.root_bound().width();
    assert!(width > solver.options.tolerance && width < 1e-9, "{width}");
    let mut cfg = frontier_config(&solver);
    cfg.selection_policy = crate::solver::frontier::SelectionPolicy::Joint;
    let mut frontier = FrontierScratch::new();
    frontier.mono_corner_turn = 1;
    let expected = Some(FrontierAction::MaterializeLazy {
        node: id,
        group_id: gid,
        outcome_idx: 0,
        outcome_uid: 0,
        kind,
    });
    assert_eq!(
        find_any_frontier(&solver.arena, id, &cfg, &mut frontier),
        expected
    );
    assert_eq!(
        select_frontier(&solver.arena, id, &cfg, &mut frontier),
        expected
    );
    assert!(ops::materialize_lazy(
        &solver,
        id,
        gid,
        0,
        0,
        kind,
        &mut scratch
    ));
    crate::solver::backup::backup_from(&solver, &[id], &mut scratch, true);
    assert!(solver.is_converged());
}
