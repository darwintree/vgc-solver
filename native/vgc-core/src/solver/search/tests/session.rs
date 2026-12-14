use super::certificates::{damage_position, large_position};
use super::*;
use crate::solver::arena::{BoundedOutcome, CellEquivClass, NodeId};
use crate::solver::backup::{backup_from, BackupScratch};
use crate::solver::search::{ops, BoundedSolveResult};
use std::sync::atomic::Ordering;

fn nested(old: &BoundedSolveResult, new: &BoundedSolveResult) {
    assert_eq!(old.root_actions1, new.root_actions1);
    assert_eq!(old.root_actions2, new.root_actions2);
    assert!(
        old.lower_bound <= new.lower_bound + 1e-12 && new.upper_bound <= old.upper_bound + 1e-12
    );
    for (lo, hi) in [
        (&old.payoff_matrix_lower, &new.payoff_matrix_lower),
        (&new.payoff_matrix_upper, &old.payoff_matrix_upper),
    ] {
        assert_eq!(lo.len(), hi.len());
        assert!(lo.iter().zip(hi).all(|(a, b)| *a <= *b + 1e-12));
    }
    let (a, b) = (&old.stats, &new.stats);
    assert_eq!(a.prepare_ms, b.prepare_ms);
    assert!(b.nodes >= a.nodes && b.search_ms >= a.search_ms);
    assert!(b.backup_updates >= a.backup_updates && b.expanded_cells >= a.expanded_cells);
    assert!(b.transition_calls >= a.transition_calls && b.simulator_runs >= a.simulator_runs);
}

#[test]
fn repeated_advances_keep_root_dimensions_and_cumulative_certificates() {
    for threads in [1, 8] {
        let ctx = large_position();
        let mut opts = options(100, 1e-6);
        opts.threads = threads;
        opts.warm_start_root = false;
        let mut session = SolverSession::new(ctx.clone(), make_state(&ctx), opts.into());
        let mut before = session.snapshot().result;
        assert_eq!(before.stats.nodes, 1);
        assert_eq!(before.stats.search_ms, 0.);
        assert_eq!(before.payoff_matrix_lower, vec![-1.; 36]);
        assert_eq!(before.payoff_matrix_upper, vec![1.; 36]);
        for max_nodes in [3, 6, 12, 24] {
            let after = session
                .advance(AdvanceOptions {
                    max_nodes,
                    ..Default::default()
                })
                .unwrap()
                .result;
            nested(&before, &after);
            assert_eq!(after, session.snapshot().result);
            assert_eq!(after.stats.nodes, max_nodes);
            assert_eq!(after.stop_reason.as_deref(), Some("max_nodes"));
            super::budget::check(session.shared());
            // A cap introduced after uncapped work uses the current graph
            // footprint. The next larger advance must clear this stop.
            let capped = session
                .advance(AdvanceOptions {
                    max_bytes: after.stats.retained_bytes - 1,
                    ..Default::default()
                })
                .unwrap()
                .result;
            assert_eq!(capped.stop_reason.as_deref(), Some("memory_limit"));
            assert_eq!(capped.stats.expanded_cells, after.stats.expanded_cells);
            assert_eq!(capped.stats.retained_bytes, after.stats.retained_bytes);
            nested(&after, &capped);
            before = capped;
        }
        session.close();
        session.close();
    }
}

#[test]
fn prior_waits_for_an_eligible_advance_and_runs_once() {
    let mut ctx = large_position();
    ctx.game_type = GameType::Doubles;
    ctx.active_count = 2;
    let mut session = SolverSession::new(ctx.clone(), make_state(&ctx), options(2, 0.04).into());
    let mut limits = AdvanceOptions {
        max_nodes: 2,
        max_search_ms: 1,
        ..Default::default()
    };
    assert_eq!(
        session
            .advance(limits)
            .unwrap()
            .result
            .stats
            .gpu_prior_calls,
        0
    );
    limits.max_search_ms = 0;
    let first = session.advance(limits).unwrap().result;
    assert_eq!(first.stats.gpu_prior_calls, 1);
    assert!(first.stats.search_ms >= first.stats.gpu_prior_ms);
    limits.max_nodes = 3;
    let second = session.advance(limits).unwrap().result;
    assert_eq!(second.stats.gpu_prior_ms, first.stats.gpu_prior_ms);
    assert_eq!(second.stats.gpu_prior_calls, 1);
    super::budget::check(session.shared());
}

#[test]
fn interrupted_chain_drains_before_any_new_frontier() {
    let ctx = damage_position();
    let mut session = SolverSession::new(ctx.clone(), make_state(&ctx), Default::default());
    let mut scratch = BackupScratch::new();
    {
        let s = session.shared();
        let mut run = Advance::new(
            s,
            AdvanceOptions {
                max_nodes: 3,
                ..Default::default()
            },
        );
        let mut st = make_state(&ctx);
        st.sides[0].pokemon[0].hp -= 1;
        let child = ops::intern_state(&run, st, &mut scratch).unwrap();
        ops::initialize_node(&run, child);
        for (id, outcome) in [
            (run.root_id, BoundedOutcome::concrete_interned(1., child, 0)),
            (child, BoundedOutcome::terminal(1., 1., 0)),
        ] {
            let mut matrix = run.arena.get(id).matrix.get().unwrap().write().unwrap();
            let gid = matrix.get_or_create_group(0, 0).0;
            matrix.group_mut(gid).outcomes = Some(vec![outcome]);
            matrix.mark_group_dirty(gid);
        }
        s.link_child(s.root_id, 0, child);
        // Leave just one update in this advance, so the child enqueues the root.
        s.stats.backup_updates.fetch_add(2999, Ordering::Relaxed);
        backup_from(&run, &[child], &mut scratch, false);
        assert_eq!(scratch.queue, [NodeId(0)]);
        run.deadline = Some(std::time::Instant::now());
        scratch.dirty_parents.extend([child, child]);
        backup_from(&run, &[], &mut scratch, false);
        assert_eq!(scratch.queue, [NodeId(0), child]);
        assert_eq!(s.root_bound().width(), 2.);
    }
    session.pending = scratch.queue.into();
    let result = session
        .advance(AdvanceOptions {
            max_nodes: 2,
            ..Default::default()
        })
        .unwrap()
        .result;
    assert!(result.exact && result.lower_bound == 1.);
    assert_eq!(result.stats.transition_calls, 0);
    assert!(session.pending.is_empty());
}

#[test]
fn checked_uids_cannot_wrap() {
    let mut group = CellEquivClass::new(0, 0, 0);
    group.next_outcome_uid = u32::MAX - 1;
    assert_eq!(group.alloc_outcome_uid(), u32::MAX - 1);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| group.alloc_outcome_uid()))
            .is_err()
    );
    assert_eq!(group.next_outcome_uid, u32::MAX);
}
