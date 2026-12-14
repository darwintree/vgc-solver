use super::certificates::{damage_position, large_position};
use super::*;
use crate::solver::arena::{storage::CellStorage, BoundedOutcome};
use crate::solver::backup::BackupScratch;
use crate::solver::search::ops;
use crate::solver::signatures::{
    box_format::lazy_tail_bucket, SolverTransitionOutcome, SplitTarget,
};
use std::sync::atomic::Ordering;

pub(super) fn check(s: &SharedSolver) {
    let report = s.memory_report();
    assert_eq!(
        s.memory.bytes(),
        report.total_accounted_bytes,
        "{report:#?}"
    );
}

fn damage(lazy: bool) -> SolverSession {
    let ctx = damage_position();
    let mut opts = options(10000, 1e-6);
    opts.lazy_cells = lazy;
    let session = SolverSession::new(ctx.clone(), make_state(&ctx), opts.into());
    // Exercise both admission policies on the very same small exact game.
    session
        .shared()
        .root_is_large_matrix
        .store(lazy, Ordering::Relaxed);
    session
}

fn distribution(s: &SharedSolver) -> Vec<(u64, PersistentState)> {
    let matrix = s.arena.get(s.root_id).matrix.get().unwrap().read().unwrap();
    let g = matrix.group(matrix.group_id(0, 0).unwrap());
    let outcomes = g.outcomes.as_ref().unwrap();
    assert_eq!(g.remaining_probability, 0.);
    assert!((outcomes.iter().map(|o| o.probability).sum::<f64>() - 1.).abs() < 1e-9);
    outcomes
        .iter()
        .filter_map(|o| {
            o.child
                .map(|id| (o.probability.to_bits(), s.arena.get(id).state.clone()))
        })
        .collect()
}

#[test]
fn interrupted_distributions_recover_without_duplicate_mass() {
    for lazy in [false, true] {
        let mut reference = damage(lazy);
        let exact = reference.advance(Default::default()).unwrap().result;
        assert!(exact.exact);
        let expected = distribution(reference.shared());
        assert!(!expected.is_empty());
        for nodes in [false, true] {
            let mut session = damage(lazy);
            check(session.shared());
            let limits = if nodes {
                AdvanceOptions {
                    max_nodes: 2,
                    ..Default::default()
                }
            } else {
                AdvanceOptions {
                    max_bytes: session.snapshot().retained_bytes + 128,
                    ..Default::default()
                }
            };
            let capped = session.advance(limits).unwrap().result;
            assert_eq!(
                capped.stop_reason.as_deref(),
                Some(if nodes { "max_nodes" } else { "memory_limit" })
            );
            assert!(!capped.exact && capped.upper_bound >= exact.lower_bound);
            check(session.shared());
            let recovered = session.advance(Default::default()).unwrap().result;
            assert!(recovered.exact);
            assert_eq!(recovered.payoff_matrix, exact.payoff_matrix);
            assert_eq!(distribution(session.shared()), expected);
            check(session.shared());
            let s = session.shared();
            assert!(!s.pp_cache.is_empty());
            let before = s.memory.bytes();
            s.pp_cache.clear();
            assert!(s.memory.bytes() < before);
            check(s);
        }
    }
}

#[test]
fn promotion_can_wait_for_room_without_disturbing_sparse_pages() {
    let mut ctx = large_position();
    ctx.game_type = GameType::Doubles;
    ctx.active_count = 2;
    let mut state = make_state(&ctx);
    let session = SolverSession::new(ctx, state.clone(), Default::default());
    let s = session.shared();
    let run = Advance::new(s, Default::default());
    state.sides[0].pokemon[0].hp -= 1;
    let id = ops::intern_state(&run, state, &mut Default::default()).unwrap();
    ops::initialize_node(&run, id);
    let node = s.arena.get(id);
    let lock = node.matrix.get().unwrap();
    let counters = node.concurrency.get().unwrap();
    {
        let mut m = lock.write().unwrap();
        let n = m.n;
        for k in 0..(m.m * n * 2).div_ceil(5) {
            m.get_or_create_group(k / n, k % n);
            counters.mark_expanded(k / n, k % n);
        }
        let capped = Advance::new(
            s,
            AdvanceOptions {
                max_bytes: s.memory.bytes(),
                ..Default::default()
            },
        );
        let m = &mut *m;
        m.cells.promote(&m.populated_coords, Some(&capped));
        assert!(matches!(m.cells, CellStorage::Sparse(_)));
        assert_eq!(capped.stop_reason().as_deref(), Some("memory_limit"));
    }
    check(s);
    {
        let mut m = lock.write().unwrap();
        let m = &mut *m;
        m.cells.promote(&m.populated_coords, Some(&run));
        assert!(matches!(m.cells, CellStorage::Dense(_)));
    }
    check(s);
}

#[test]
fn tail_peeling_rechecks_uid_and_preserves_shared_states_until_last_use() {
    let session = damage(true);
    let s = session.shared();
    let root = s.arena.get(s.root_id);
    let lock = root.matrix.get().unwrap();
    let pieces = (1..=8)
        .map(|n| {
            let mut state = root.state.clone();
            state.sides[0].pokemon[0].hp -= n;
            SolverTransitionOutcome::Concrete {
                state: state.into(),
                prob: 0.125,
                faint_mask: 0,
            }
        })
        .collect();
    let SolverTransitionOutcome::MonotoneBox(tail) = lazy_tail_bucket(pieces).unwrap() else {
        unreachable!()
    };
    let (gid, uid) = {
        let mut matrix = lock.write().unwrap();
        let gid = matrix.get_or_create_group(0, 0).0;
        let group = matrix.group_mut(gid);
        let uid = group.alloc_outcome_uid();
        let mut item = BoundedOutcome::monotone_box(tail);
        item.uid = uid;
        let v = vec![item];
        group.backing_bytes = crate::solver::memory_budget::backing_bytes(&v);
        s.memory
            .add(group.backing_bytes + crate::solver::memory_report::vec_bytes(&v));
        group.outcomes = Some(v);
        (gid, uid)
    };
    check(s);
    let tight = Advance::new(
        s,
        AdvanceOptions {
            max_bytes: s.memory.bytes(),
            ..Default::default()
        },
    );
    let split = |run: &Advance, index, uid| {
        ops::split_outcome(
            run,
            s.root_id,
            gid,
            index,
            uid,
            SplitTarget::Any,
            &mut Default::default(),
        )
    };
    assert!(!split(&tight, 0, uid));
    assert_eq!(tight.stop_reason().as_deref(), Some("memory_limit"));
    assert_eq!(lock.read().unwrap().group(gid).next_outcome_uid, uid + 1);
    check(s);
    let run = Advance::new(s, Default::default());
    assert!(split(&run, 0, uid));
    check(s);
    let (first, rest) = {
        let m = lock.read().unwrap();
        (
            m.outcome(gid, 0).unwrap().uid,
            m.outcome(gid, 4).unwrap().uid,
        )
    };
    // Position zero now holds a concrete leaf. A stale action must not resolve it.
    let mut scratch = BackupScratch::new();
    assert!(!ops::materialize_lazy(
        &run,
        s.root_id,
        gid,
        0,
        uid,
        0,
        &mut scratch
    ));
    assert!(!split(&run, 4, uid));
    let cap = Advance::new(
        s,
        AdvanceOptions {
            max_bytes: s.memory.bytes(),
            ..Default::default()
        },
    );
    assert!(!ops::materialize_lazy(
        &cap,
        s.root_id,
        gid,
        0,
        first,
        0,
        &mut scratch
    ));
    assert!(lock
        .read()
        .unwrap()
        .outcome(gid, 0)
        .unwrap()
        .lazy_snapshot
        .is_some());
    check(s);
    assert!(ops::materialize_lazy(
        &run,
        s.root_id,
        gid,
        0,
        first,
        0,
        &mut scratch
    ));
    check(s);
    let child = lock.read().unwrap().outcome(gid, 0).unwrap().child.unwrap();
    assert_eq!(s.arena.get(child).snapshot_parents().len(), 1);
    assert!(split(&run, 4, rest));
    check(s);
    let m = lock.read().unwrap();
    let outcomes = m.group(gid).outcomes.as_ref().unwrap();
    assert_eq!(outcomes.len(), 8);
    assert!(outcomes.iter().all(|o| o.probability == 0.125));
}

#[test]
fn watcher_sweep_accounts_for_retained_list_capacity() {
    let ctx = large_position();
    let session = SolverSession::new(ctx.clone(), make_state(&ctx), Default::default());
    let s = session.shared();
    let node = s.arena.get(s.root_id);
    let sig = node.joint_sig.get().unwrap().as_ref().unwrap();
    let store = &s.dominance.joint;
    for uid in 1..=8 {
        assert!(store.register_lazy_watcher(&s.arena, sig, s.root_id, 0, uid, 0, 0, false, -1., 1.));
    }
    check(s);
    assert_eq!(store.sweep(&s.arena, sig), 8);
    assert_eq!(s.memory_report().counts.joint_watchers, 0);
    check(s);
}

#[test]
fn capped_publication_releases_claim_and_reuses_interned_nodes() {
    let session = damage(false);
    let s = session.shared();
    let mut scratch = BackupScratch::new();
    let mut turn = crate::state::TurnScratch::new();
    let root = s.arena.get(s.root_id);
    let mut run = Advance::new(
        s,
        AdvanceOptions {
            max_nodes: 2,
            ..Default::default()
        },
    );
    assert!(!ops::expand_cell(
        &run,
        s.root_id,
        0,
        0,
        &mut turn,
        &mut scratch
    ));
    assert_eq!(s.arena.len(), 2);
    let child = s.arena.get(crate::solver::arena::NodeId(1));
    let original = child.state.clone();
    run = Advance::new(
        s,
        AdvanceOptions {
            max_bytes: s.memory.bytes(),
            ..Default::default()
        },
    );
    assert!(!ops::expand_cell(
        &run,
        s.root_id,
        0,
        0,
        &mut turn,
        &mut scratch
    ));
    assert_eq!(
        root.concurrency.get().unwrap().load_state(0, 0),
        crate::solver::arena::CELL_UNEXPANDED
    );
    check(s);
    let resumed = Advance::new(s, Default::default());
    assert!(ops::expand_cell(
        &resumed,
        s.root_id,
        0,
        0,
        &mut turn,
        &mut scratch
    ));
    assert_eq!(s.tt.get(&original), Some(child.id));
    assert!(child
        .snapshot_parents()
        .iter()
        .any(|l| l.parent == s.root_id));
    check(s);
}

#[test]
fn cached_lazy_transition_still_needs_publication_credit() {
    use crate::solver::arena::{PpTemplateKey, CELL_UNEXPANDED};
    let session = damage(true);
    let s = session.shared();
    let node = s.arena.get(s.root_id);
    let a = &node.actions1.get().unwrap()[0];
    let b = &node.actions2.get().unwrap()[0];
    let key = PpTemplateKey::new(&s.ctx, &node.state, a, b);
    let mut turn = crate::state::TurnScratch::new();
    let step = crate::engine::step_battle_dist(&s.ctx, &node.state, a, b, &mut turn);
    let mut short = step.clone();
    short.outcomes.truncate(1);
    for transition in [&step, &short, &step] {
        s.pp_cache.store(key.clone(), &node.state, transition, true);
        check(s);
    }
    let bytes = s.memory.bytes();
    let capped = Advance::new(
        s,
        AdvanceOptions {
            max_bytes: bytes + 1,
            ..Default::default()
        },
    );
    let mut scratch = BackupScratch::new();
    assert!(!ops::expand_cell(
        &capped,
        s.root_id,
        0,
        0,
        &mut turn,
        &mut scratch
    ));
    assert_eq!(capped.stop_reason().as_deref(), Some("memory_limit"));
    assert_eq!(
        node.concurrency.get().unwrap().load_state(0, 0),
        CELL_UNEXPANDED
    );
    assert_eq!(s.memory.bytes(), bytes);
    check(s);
    let run = Advance::new(
        s,
        AdvanceOptions {
            max_bytes: bytes + 1_000_000,
            ..Default::default()
        },
    );
    assert!(ops::expand_cell(
        &run,
        s.root_id,
        0,
        0,
        &mut turn,
        &mut scratch
    ));
    assert_eq!(s.stats.pp_cache_hits.load(Ordering::Relaxed), 2);
    assert!(s.memory_report().counts.total_lazy_snapshots > 0);
    check(s);
}

#[test]
fn retained_limit_allows_zero_growth_and_preserves_pending_work_when_lowered() {
    let (ctx, state) = deterministic_ko();
    let mut session = SolverSession::new(ctx, state, Default::default());
    let solved = session.advance(Default::default()).unwrap();
    assert!(solved.result.exact);
    let root = session.shared().root_id;
    session.pending.push(root);
    let capped = session
        .advance(AdvanceOptions {
            max_bytes: solved.retained_bytes - 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(capped.result.stop_reason.as_deref(), Some("memory_limit"));
    assert_eq!(
        capped.result.stats.backup_updates,
        solved.result.stats.backup_updates
    );
    assert_eq!(session.pending, vec![root]);
    let drained = session
        .advance(AdvanceOptions {
            max_bytes: solved.retained_bytes,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(drained.result.stop_reason, None);
    assert_eq!(drained.retained_bytes, solved.retained_bytes);
    assert_eq!(
        drained.result.stats.backup_updates,
        solved.result.stats.backup_updates + 1
    );
    assert!(session.pending.is_empty());
    check(session.shared());
}

#[test]
fn tight_limit_skips_optional_storage_without_losing_the_ko_certificate() {
    let (ctx, state) = deterministic_ko();
    let mut session = SolverSession::new(ctx, state, Default::default());
    let max_bytes = session.snapshot().retained_bytes + 32 * 1024;
    let solved = session
        .advance(AdvanceOptions {
            max_bytes,
            ..Default::default()
        })
        .unwrap();
    assert!(solved.result.exact);
    assert_eq!(solved.result.lower_bound, 1.);
    assert_eq!(solved.result.stop_reason, None);
    assert!(solved.retained_bytes <= max_bytes);
    check(session.shared());
}

#[test]
fn template_credit_includes_table_growth() {
    use crate::solver::arena::PpTemplateKey;
    let (ctx, state) = deterministic_ko();
    let session = SolverSession::new(ctx, state, Default::default());
    let s = session.shared();
    let node = s.arena.get(s.root_id);
    let a = &node.actions1.get().unwrap()[0];
    let b = &node.actions2.get().unwrap()[0];
    let key = PpTemplateKey::new(&s.ctx, &node.state, a, b);
    let step = crate::engine::step_battle_dist(&s.ctx, &node.state, a, b, &mut Default::default());
    let before = s.memory.bytes();
    let payload = crate::solver::memory_report::state_bytes(&key.masked_state)
        + step
            .outcomes
            .iter()
            .map(|o| {
                size_of::<crate::solver::arena::PpTemplateOutcome>()
                    + crate::solver::memory_report::state_bytes(&o.state)
            })
            .sum::<usize>();
    assert!(!s
        .pp_cache
        .store_limited(key.clone(), &node.state, &step, true, before + payload));
    assert_eq!(s.memory.bytes(), before);
    assert!(s
        .pp_cache
        .store_limited(key, &node.state, &step, true, before + payload + 65536));
    assert_eq!(s.pp_cache.len(), 1);
    check(s);
}
