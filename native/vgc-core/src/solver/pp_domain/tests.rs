use super::*;
use crate::context::{ability_flag, GameType, MoveCategory, MoveSpecialKind, MoveTargetType};
use crate::solver::arena::{ChunkedArena, SeqlockBound, EPSILON};
use crate::solver::protect::tests_support::*;
use crate::solver::signatures::MonotoneAnalyzer;
use crate::state::{BattlePhase, PendingQueuedAction, SideAction, SlotAction};

fn vec1(x: u8) -> PpVector {
    let mut v = [0; 24];
    v[0] = x;
    v
}
fn single(p: u8, t: u8, pin: bool) -> CanonicalPpDomain {
    CanonicalPpDomain::new(&vec1(p), vec1(t), u32::from(pin), 1)
}

#[test]
fn canonicalization_and_inclusion_agree_with_exhaustive_membership() {
    let mut domains = Vec::new();
    for p in 0..=8 {
        for t in 0..=8 {
            for pin in [false, true] {
                let d = single(p, t, pin);
                for q in 0..=9 {
                    assert_eq!(
                        d.matches(&vec1(q)),
                        if pin || p <= t { p == q } else { q > t }
                    );
                }
                assert!(d.matches(&vec1(p)));
                domains.push(d);
            }
        }
    }
    for a in &domains {
        for b in &domains {
            assert_eq!(
                a.subsumes(b),
                (0..=9).all(|x| !b.matches(&vec1(x)) || a.matches(&vec1(x)))
            );
        }
    }
    let pool = PpDomainInterner::default();
    assert_eq!(
        pool.intern(single(7, 3, false)),
        pool.intern(single(255, 3, false))
    );
    assert_eq!(pool.intern(single(8, 0, false)), PpDomainId::UNIVERSAL);
    assert!(single(255, 255, false).matches(&vec1(255)));
    assert!(!single(255, 255, false).matches(&vec1(254)));
}

#[test]
fn concurrent_interning_across_pages_and_seqlock_reads() {
    let pool = PpDomainInterner::default();
    let bound = SeqlockBound::new_unbounded();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for x in 1..=5000u16 {
                    let mut src = vec1((x % 200) as u8 + 1);
                    src[1] = (x / 200) as u8 + 1;
                    let d = CanonicalPpDomain::new(&src, [0; 24], 3, 3);
                    let id = pool.intern(d);
                    assert_eq!(pool.get(id), d);
                    assert_eq!(pool.intern(d), id);
                    let v = f64::from(x) / 10000.0;
                    bound.write_proofs(
                        Some(&pool),
                        Some((-1.0 + v, x, x, false, id)),
                        Some((1.0 - v, x, x, true, id)),
                        false,
                    );
                    let snap = bound.read();
                    assert_eq!(snap.lower_pp_domain, snap.upper_pp_domain);
                    let proof = pool.get(snap.lower_pp_domain);
                    assert_eq!(proof.val[0], (snap.lower_depth % 200) as u8 + 1);
                    assert_eq!(proof.val[1], (snap.upper_faint_mask / 200) as u8 + 1);
                }
            });
        }
    });
}

#[test]
fn epsilon_ties_replace_only_whole_proofs() {
    let pool = PpDomainInterner::default();
    let bound = SeqlockBound::new_unbounded();
    let wide = pool.intern(single(8, 2, false));
    let narrow = pool.intern(single(8, 4, false));
    for lower in [true, false] {
        bound.publish(&pool, lower, (0.0, 3, 1, true, narrow));
        let s = bound
            .publish(&pool, lower, (0.0, 3, 2, false, wide))
            .snapshot;
        // A shorter proof with narrower coverage cannot evict the existing
        // domain for an unchanged number.
        assert_eq!(
            bound
                .publish(&pool, lower, (0.0, 1, 8, true, narrow))
                .snapshot,
            s
        );
        let tiny = if lower { EPSILON / 2.0 } else { -EPSILON / 2.0 };
        assert_eq!(
            bound
                .publish(&pool, lower, (tiny, 4, 1, true, narrow))
                .snapshot,
            s
        );
        assert_eq!(
            if lower {
                s.lower_pp_domain
            } else {
                s.upper_pp_domain
            },
            wide
        );
        assert_eq!(
            if lower {
                s.lower_faint_mask
            } else {
                s.upper_faint_mask
            },
            2
        );
        assert_eq!(
            bound
                .publish(&pool, lower, (-tiny, 1, 4, true, narrow))
                .snapshot,
            s
        );
    }
}

#[test]
fn roster_survives_switch_and_ko_only_charges_the_edge() {
    let ctx = make_ctx(
        GameType::Singles,
        vec![poke(vec![tackle(), tackle()]); 3],
        vec![poke(vec![tackle()])],
    );
    let mut st = make_state(&ctx);
    st.sides[0].pokemon[0].pp[0] = 1;
    st.sides[0].pokemon[2].pp[1] = 3;
    let src = Roster::read(&st).unwrap();
    st.sides[0].active[0] = 2;
    assert_eq!(Roster::read(&st).unwrap().pp, src.pp);
    st.sides[0].pokemon[0].fainted = true;
    st.sides[0].pokemon[2].pp[1] = 2;
    let child = Roster::read(&st).unwrap();
    assert_eq!(child.pp[0], 0);
    assert_eq!(child.pp[9], 2);
    assert_eq!(child.pp[12], 16);
    let pool = PpDomainInterner::default();
    let id = pool.intern(CanonicalPpDomain::new(
        &child.pp,
        [0; 24],
        1 << 9,
        child.alive,
    ));
    let mut proof = Requirements::default();
    proof.child(&pool, id, Some(&st));
    let mut cost = debit(&ctx, &st, [&action(0, 1), &SideAction::new()], [1, 1]);
    assert_eq!(cost[9], 1);
    cost[1] = 2;
    proof.charge(&cost);
    let parent = pool.get(proof.publish(&pool, Some(&src)));
    let mut q = src.pp;
    q[0] = 8;
    q[1] = 3;
    assert!(parent.matches(&q));
    q[1] = 2;
    assert!(!parent.matches(&q));
    q[1] = 3;
    q[9] = 4;
    assert!(!parent.matches(&q));
    st.sides[0].pokemon.push(st.sides[1].pokemon[0].clone());
    assert!(Roster::read(&st).is_none());
}

#[test]
fn join_adds_debit_and_keeps_live_exhaustion_exact() {
    let pool = PpDomainInterner::default();
    let src = Roster {
        pp: vec1(8),
        alive: 1,
    };
    let mut proof = Requirements::default();
    proof.include(
        &pool,
        pool.intern(single(6, 3, false)),
        &Roster {
            pp: vec1(6),
            alive: 1,
        },
    );
    proof.charge(&vec1(2));
    let d = pool.get(proof.publish(&pool, Some(&src)));
    assert!(d.matches(&vec1(6)));
    assert!(!d.matches(&vec1(5)));
    let mut other = Requirements::default();
    other.req[0] = 255;
    other.charge(&vec1(1));
    proof.join(&other);
    assert_eq!(
        pool.get(proof.publish(&pool, Some(&src))),
        single(8, 0, true)
    );
    let mut child = Roster {
        pp: vec1(0),
        alive: 3,
    };
    child.pp[1] = 6;
    let mut parent = child;
    parent.pp[0] = 2;
    let mut req = [0; 24];
    req[1] = 1;
    let mut exhaust = Requirements::default();
    exhaust.include(
        &pool,
        pool.intern(CanonicalPpDomain::new(&child.pp, req, 0, 3)),
        &child,
    );
    exhaust.charge(&vec1(2));
    let id = exhaust.publish(&pool, Some(&parent));
    parent.pp[0] = 3;
    assert!(!pool.matches(id, &parent.pp));
}

#[test]
fn pressure_encore_and_queued_actions_cover_redirected_slots() {
    let encore = mv(b"encore", MoveCategory::Status, MoveSpecialKind::Encore);
    let mut spread = tackle();
    spread.target = MoveTargetType::AllAdjacentFoes;
    let mut holder = poke(vec![encore]);
    holder.ability_spec.flags[ability_flag::PRESSURE / 64] |= 1 << (ability_flag::PRESSURE % 64);
    let ctx = make_ctx(
        GameType::Doubles,
        vec![poke(vec![tackle(), spread]); 2],
        vec![holder; 2],
    );
    let analyzer = MonotoneAnalyzer::new(&ctx);
    assert_eq!(analyzer.max_pp_loss_per_turn, 3);
    let mut st = make_state(&ctx);
    st.sides[0].pokemon[1].last_move_idx = 1;
    let a = both(action(0, 0), action(1, 0));
    let b = action(0, 0);
    let d = debit(&ctx, &st, [&a, &b], analyzer.move_loss);
    assert_eq!((d[0], d[4], d[5], d[12]), (2, 2, 3, 1));
    let queued = |side, slot| PendingQueuedAction {
        side,
        slot,
        move_index: 0,
        mega: false,
        target_side: None,
        target_slot: None,
        priority: 0,
        speed: 0,
        sub_order: 0,
    };
    st.phase = BattlePhase::Switch {
        pending_slots: vec![],
        remaining_actions: vec![queued(0, 1), queued(1, 0)],
        needs_end_of_turn: true,
    };
    let d = debit(
        &ctx,
        &st,
        [&SideAction::new(), &SideAction::new()],
        analyzer.move_loss,
    );
    assert_eq!((d[0], d[4], d[5]), (0, 2, 3));
    st.sides[0].pokemon[1].encore_move_idx = 1;
    st.phase = BattlePhase::Turn;
    assert_eq!(
        debit(&ctx, &st, [&a, &SideAction::new()], analyzer.move_loss)[5],
        3
    );
}

#[test]
fn zero_mask_separates_struggle_and_nonlinear_context_is_local() {
    let mut ctx = make_ctx(
        GameType::Singles,
        vec![poke(vec![tackle()])],
        vec![poke(vec![tackle()])],
    );
    let mut st = make_state(&ctx);
    let analyzer = MonotoneAnalyzer::new(&ctx);
    let full = analyzer.pp_signature(&ctx, &st).unwrap();
    for x in [1, 2, 3] {
        st.sides[0].pokemon[0].pp[0] = x;
        let sig = analyzer.pp_signature(&ctx, &st).unwrap();
        assert_eq!(sig.group_key, full.group_key);
        assert_eq!(sig.template_compatible, x >= 3);
    }
    st.sides[0].pokemon[0].pp[0] = 0;
    assert_ne!(
        analyzer.pp_signature(&ctx, &st).unwrap().group_key,
        full.group_key
    );
    assert!(matches!(
        crate::engine::legal_side_actions(&ctx, &st, 0)[0][0],
        SlotAction::Move { move_index: -1, .. }
    ));
    ctx.sides[0].team[0].moves[0].special_kind = MoveSpecialKind::Copycat;
    let nonlinear = MonotoneAnalyzer::new(&ctx);
    assert!(nonlinear.pp_signature(&ctx, &st).is_none());
    assert!(nonlinear.joint_mono_pp_signature(&ctx, &st).is_none());
    let mut arena = ChunkedArena::new();
    arena.linear_pp = nonlinear.pp_linear_safe;
    let id = arena.alloc(st, Some(1.0)).unwrap();
    assert_eq!(
        arena.get(id).bound.read().lower_pp_domain,
        PpDomainId::SOURCE_ONLY
    );
}

#[test]
fn doubles_protect_preserves_backup_partner_and_exit_but_not_idle_bench_pp() {
    use crate::solver::arena::{BoundedOutcome, NodeId, NodeMatrix, SearchNode};
    use crate::solver::protect::try_protect_contraction;
    let ctx = make_ctx(
        GameType::Doubles,
        vec![
            poke(vec![protect(), tackle()]),
            poke(vec![tackle()]),
            poke(vec![tackle(), tackle()]),
        ],
        vec![poke(vec![tackle()]); 2],
    );
    let mut st = make_state(&ctx);
    st.sides[0].pokemon[0].protect_streak = 1;
    st.sides[0].pokemon[0].pp[0] = 5;
    st.sides[0].pokemon[2].pp[0] = 1;
    let arena = ChunkedArena::new();
    let mut succ = st.clone();
    succ.sides[0].pokemon[0].protect_streak = 2;
    for side in &mut succ.sides {
        for p in &mut side.pokemon[..2] {
            p.pp[0] -= 1;
        }
    }
    let mut fail = succ.clone();
    fail.sides[0].pokemon[0].protect_streak = 0;
    let fail_id = arena.alloc(fail.clone(), None).unwrap();
    let mut exit = Requirements::default();
    exit.req[9] = 4;
    let id = exit.publish(&arena.domains, Roster::read(&fail).as_ref());
    arena
        .get(fail_id)
        .bound
        .publish(&arena.domains, false, (0.4, 2, 0, false, id));
    let mut matrix = NodeMatrix::new(2, 1);
    group(
        &mut matrix,
        0,
        0,
        -1.0,
        0.9,
        3,
        vec![
            lazy_outcome(1.0 / 3.0, succ),
            BoundedOutcome::concrete_interned(2.0 / 3.0, fail_id, 0),
        ],
    );
    group(&mut matrix, 1, 0, -1.0, 0.1, 1, vec![]);
    let node = SearchNode::new(NodeId(1), st.clone(), None);
    node.protect_info.set(Some(info_of(&ctx, &st))).unwrap();
    let attack = both(action(0, 0), action(1, 0));
    node.actions1
        .set(vec![attack.clone(), both(action(0, 1), action(1, 0))])
        .unwrap();
    node.actions2.set(vec![attack]).unwrap();
    assert!(try_protect_contraction(&ctx, &arena, &node, &matrix));
    let snap = node.bound.read();
    assert!(snap.upper_depth > 4);
    let d = arena.domains.get(snap.upper_pp_domain);
    let mut q = Roster::read(&st).unwrap().pp;
    q[8] = 12;
    assert!(d.matches(&q));
    for (k, x) in [(0, 4), (1, 2), (4, 1), (9, 4), (12, 2), (16, 1)] {
        let mut other = q;
        other[k] = x;
        assert!(!d.matches(&other), "slot {k}");
    }
    // A donor may pin the ally even though the proof has small depth.
    exit.pinned = 1 << 4;
    let id = exit.publish(&arena.domains, Roster::read(&fail).as_ref());
    arena
        .get(fail_id)
        .bound
        .publish(&arena.domains, false, (0.0, 2, 0, false, id));
    let second = SearchNode::new(NodeId(2), st.clone(), None);
    second.protect_info.set(Some(info_of(&ctx, &st))).unwrap();
    second
        .actions1
        .set(node.actions1.get().unwrap().clone())
        .unwrap();
    second
        .actions2
        .set(node.actions2.get().unwrap().clone())
        .unwrap();
    assert!(try_protect_contraction(&ctx, &arena, &second, &matrix));
    assert_eq!(second.bound.read().upper_depth, 4);
}

#[test]
fn pressure_debits_agree_with_native_double_targets() {
    let mut spread = tackle();
    spread.target = MoveTargetType::AllAdjacentFoes;
    let mut pressure = poke(vec![tackle()]);
    pressure.ability_spec.flags[ability_flag::PRESSURE / 64] |= 1 << (ability_flag::PRESSURE % 64);
    let ctx = make_ctx(
        GameType::Doubles,
        vec![poke(vec![spread]), poke(vec![tackle()])],
        vec![pressure; 2],
    );
    let mut st = make_state(&ctx);
    for p in &mut st.sides[1].pokemon {
        p.ability_active = true;
    }
    let a = both(action(0, 0), action(1, 0));
    let b = smallvec::smallvec![SlotAction::Pass { slot: 0 }, SlotAction::Pass { slot: 1 }];
    let d = debit(&ctx, &st, [&a, &b], MonotoneAnalyzer::new(&ctx).move_loss);
    let step = crate::engine::step_battle_dist(&ctx, &st, &a, &b, &mut Default::default());
    assert!(!step.outcomes.is_empty());
    for out in step.outcomes {
        let team = &out.state.sides[0].pokemon;
        assert_eq!((16 - team[0].pp[0], 16 - team[1].pp[0]), (d[0], d[4]));
    }
}

#[test]
fn inline_intersection_agrees_with_canonical_domains_on_every_slot() {
    let pool = PpDomainInterner::default();
    let src = Roster {
        pp: [8; 24],
        alive: (1 << 24) - 1,
    };
    for i in 0..24 {
        for threshold in [0, 3, 7, 8, 255] {
            let mut a = Requirements::default();
            a.req[i] = threshold;
            let mut b = Requirements::default();
            b.req[(i + 1) % 24] = 2;
            b.pinned = 1 << ((i + 2) % 24);
            let da = a.publish(&pool, Some(&src));
            let db = b.publish(&pool, Some(&src));
            a.join(&b);
            let intersection = a.publish(&pool, Some(&src));
            assert!(pool.subsumes(da, intersection));
            assert!(pool.subsumes(db, intersection));
            for slot in [i, (i + 1) % 24, (i + 2) % 24] {
                for value in [1, 2, 3, 4, 7, 8, 9, 255] {
                    let mut q = src.pp;
                    q[slot] = value;
                    assert_eq!(
                        pool.matches(intersection, &q),
                        pool.matches(da, &q) && pool.matches(db, &q)
                    );
                }
            }
        }
    }
}
