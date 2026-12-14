use super::certificates::{damage_position, large_position};
use super::*;
use crate::solver::arena::{BoundedOutcome, CellEquivClass, NodeId};
use crate::solver::backup::{backup_from, BackupScratch};
use crate::solver::search::{ops, BoundedSolveResult, FocusGoal, FocusTarget};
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
fn pair_thresholds_stop_on_partial_publications_and_preserve_pending_work() {
    use FocusGoal::{LowerAtLeast, UpperAtMost};
    for (utility, goal, satisfied) in [
        (-1., UpperAtMost(-0.4), true),
        (-1., LowerAtLeast(0.), false),
        (1., LowerAtLeast(0.4), true),
        (1., UpperAtMost(0.), false),
    ] {
        let (ctx, state) = deterministic_ko();
        let mut session = SolverSession::new(ctx, state.clone(), Default::default());
        let solver = session.shared();
        let child = solver.arena.alloc(state, None).unwrap();
        let root = solver.arena.get(solver.root_id);
        {
            let mut matrix = root.matrix.get().unwrap().write().unwrap();
            let gid = matrix.get_or_create_group(0, 0).0;
            matrix.group_mut(gid).outcomes = Some(vec![
                BoundedOutcome::terminal(0.75, utility, 0),
                BoundedOutcome::concrete_interned(0.25, child, 0),
            ]);
            matrix.mark_group_dirty(gid);
        }
        session.pending.push(child);
        let limits = AdvanceOptions {
            focus: FocusTarget::Pair(0, 0),
            focus_goal: Some(goal),
            ..Default::default()
        };
        let first = session.advance(limits).unwrap();
        assert_eq!(first.focus_satisfied, satisfied);
        assert_eq!(
            first.result.stop_reason.as_deref(),
            (!satisfied).then_some("stalled")
        );
        assert!(!first.root_converged && !first.result.exact);
        let lo = first.result.payoff_matrix_lower[0];
        let hi = first.result.payoff_matrix_upper[0];
        assert!((hi - lo - 0.5).abs() < 1e-12);
        assert_eq!(first.result.stats.transition_calls, 0);
        assert_eq!(session.pending, [child]);
        assert_eq!(session.snapshot().result, first.result);
        assert_eq!(session.snapshot().focus_satisfied, satisfied);
        // Equality on the requested side succeeds. Equality on the other
        // side leaves the outcome open, so the budget is consulted.
        let refuted = if utility > 0. {
            UpperAtMost(lo.next_down())
        } else {
            LowerAtLeast(hi.next_up())
        };
        for (goal, stop) in [
            (UpperAtMost(hi), None),
            (LowerAtLeast(lo), None),
            (UpperAtMost(lo), Some("memory_limit")),
            (LowerAtLeast(hi), Some("memory_limit")),
            (UpperAtMost(hi.next_down()), Some("memory_limit")),
            (LowerAtLeast(lo.next_up()), Some("memory_limit")),
            // Refutation needs only one representable step past the endpoint.
            (refuted, Some("stalled")),
        ] {
            let next = session
                .advance(AdvanceOptions {
                    focus_goal: Some(goal),
                    max_bytes: 1,
                    ..limits
                })
                .unwrap();
            assert_eq!(next.focus_satisfied, stop.is_none());
            assert_eq!(next.result.stop_reason.as_deref(), stop);
            assert_eq!(
                next.result.stats.backup_updates,
                first.result.stats.backup_updates
            );
            let read = session.snapshot();
            assert_eq!(read.focus_satisfied, next.focus_satisfied);
            assert_eq!(read.result, next.result);
            assert_eq!(session.pending, [child]);
        }
    }
}

#[test]
fn pending_pair_resumes_with_the_current_request() {
    use FocusGoal::{LowerAtLeast, UpperAtMost};
    let (ctx, state) = deterministic_ko();
    let mut session = SolverSession::new(ctx, state, Default::default());
    let limits = AdvanceOptions {
        focus: FocusTarget::Pair(0, 0),
        focus_goal: Some(UpperAtMost(-1.)),
        ..Default::default()
    };
    let mut expired = Advance::new(session.shared(), limits);
    expired.deadline = Some(std::time::Instant::now());
    expired.run(&mut Vec::new(), |_| panic!("expired advance selected work"));
    assert!(!expired.focus_resolved());
    assert_eq!(expired.stop_reason().as_deref(), Some("time"));

    for (goal, cap, stop) in [
        (UpperAtMost(-1.), 1, Some("max_nodes")),
        (LowerAtLeast(1.), 100, None),
        (UpperAtMost(1.0_f64.next_down()), 1, Some("stalled")),
        (UpperAtMost(1.), 1, None),
    ] {
        let next = session
            .advance(AdvanceOptions {
                focus_goal: Some(goal),
                max_nodes: cap,
                ..limits
            })
            .unwrap();
        assert_eq!(next.focus_satisfied, stop.is_none());
        assert_eq!(next.result.stop_reason.as_deref(), stop);
        assert_eq!(
            next.result.stats.transition_calls,
            u64::from(stop != Some("max_nodes"))
        );
        let read = session.snapshot();
        assert_eq!(read.focus_satisfied, next.focus_satisfied);
        assert_eq!(read.result, next.result);
    }
}

#[test]
fn invalid_pair_goals_leave_the_last_advance_intact() {
    let (ctx, state) = deterministic_ko();
    let mut session = SolverSession::new(ctx, state, Default::default());
    let valid = AdvanceOptions {
        focus: FocusTarget::Pair(0, 0),
        focus_goal: Some(FocusGoal::UpperAtMost(0.)),
        ..Default::default()
    };
    let done = session.advance(valid).unwrap();
    assert!(done.root_converged && done.result.exact && !done.focus_satisfied);
    assert_eq!(done.result.stop_reason.as_deref(), Some("stalled"));
    let before = session.snapshot();
    for invalid in [
        AdvanceOptions {
            focus: FocusTarget::Row(0),
            ..valid
        },
        AdvanceOptions {
            focus: FocusTarget::Pair(0, 1),
            ..valid
        },
        AdvanceOptions {
            focus_tolerance: Some(0.),
            ..valid
        },
        AdvanceOptions {
            focus_goal: Some(FocusGoal::LowerAtLeast(f64::NAN)),
            ..valid
        },
        AdvanceOptions {
            focus_goal: Some(FocusGoal::UpperAtMost(-1.1)),
            ..valid
        },
    ] {
        assert!(session.advance(invalid).is_err());
        assert_eq!(session.snapshot(), before);
    }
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
