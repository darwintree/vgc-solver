//! Read-only root transition diagnostics. Nothing in the search loop calls these helpers.
use super::{forced_switch::resolve_forced_switches, SolverSession};
use crate::abi::{decode_persistent_state, encode_persistent_state, AbiError};
use crate::context::StaticContext;
use crate::engine::step_battle_dist;
use crate::solver::arena::PROBABILITY_SUM_TOLERANCE;
use crate::solver::signatures::{
    format_step_outcomes_owned, AxisMonoMode, SolverTransitionOutcome as Outcome,
};
use crate::state::{fx_hash, BattlePhase, PersistentState, TurnScratch};
use rustc_hash::FxHashSet;

#[derive(Debug, PartialEq, Eq)]
pub struct CanonicalState {
    pub bytes: Vec<u8>,
    pub hash: u64,
}

/// Check coordinates before either inspecting a move or normalizing its targets.
pub fn validate_structure(
    ctx: &StaticContext,
    state: &PersistentState,
) -> Result<(), &'static str> {
    for (side, team) in state.sides.iter().zip(&ctx.sides) {
        if side.pokemon.len() != team.team.len()
            || side.active_len > ctx.active_count
            || side
                .active
                .iter()
                .any(|&i| i < -1 || i >= team.team.len() as i8)
        {
            return Err("state does not match context team or active slots");
        }
    }
    if let BattlePhase::Switch {
        pending_slots,
        remaining_actions,
        ..
    } = &state.phase
    {
        if pending_slots.is_empty() {
            return Err("empty pending switch list");
        }
        let valid = |side: u8, slot: u8| {
            state
                .sides
                .get(side as usize)
                .is_some_and(|s| slot < s.active_len)
        };
        let mut seen = [[false; 2]; 2];
        for p in pending_slots {
            if !valid(p.side, p.slot) || seen[p.side as usize][p.slot as usize] {
                return Err("invalid pending switch coordinates");
            }
            seen[p.side as usize][p.slot as usize] = true;
        }
        let mut queued = [[false; 2]; 2];
        for a in remaining_actions {
            let target_ok = match (a.target_side, a.target_slot) {
                (None, None) => true,
                (Some(side), Some(slot)) => valid(side, slot),
                _ => false,
            };
            if !valid(a.side, a.slot) || !target_ok {
                return Err("invalid queued action coordinates");
            }
            let side = a.side as usize;
            if queued[side][a.slot as usize] {
                return Err("duplicate queued actor");
            }
            queued[side][a.slot as usize] = true;
            let actor = state.sides[side].active[a.slot as usize];
            if a.move_index < -1
                || actor < 0
                || a.move_index >= ctx.sides[side].team[actor as usize].moves.len() as i8
            {
                return Err("invalid queued move coordinates");
            }
        }
    }
    Ok(())
}

/// Compare bytes within one context. Hash equality alone cannot establish identity.
pub fn canonicalize(ctx: &StaticContext, input: &[u8]) -> Result<CanonicalState, AbiError> {
    let mut state = decode_persistent_state(input)?;
    validate_structure(ctx, &state).map_err(AbiError::InvalidValue)?;
    state.canonicalize_in_place(ctx);
    Ok(CanonicalState {
        bytes: encode_persistent_state(&state),
        hash: fx_hash(&state),
    })
}

#[derive(Debug, Default, PartialEq)]
pub struct Tally {
    pub count: usize,
    pub mass: f64,
}

/// Disjoint categories of the formatted distribution, before child interning.
/// Deferred items are represented only by their bucket, never by its base state.
#[derive(Debug, Default, PartialEq)]
pub struct Partition {
    pub raw_outcomes: usize,
    pub post_switch_outcomes: usize,
    pub formatted_before_tail: usize,
    pub formatted_after_tail: usize,
    pub terminals: Tally,
    pub concrete: Tally,
    pub unconditional_upper: Tally,
    pub conditional_upper: Tally,
    pub no_upper_opaque: Tally,
    pub no_upper_other: Tally,
    pub deferred_tail: Tally,
    pub deferred_items: usize,
    pub distinct_upper_states: usize,
    pub remaining_mass: f64,
}

/// Use the canonical root and ordered actions published by the session. The
/// scratch state, successor distribution and corner set are private to this call.
pub fn inspect_pair(
    session: &SolverSession,
    row: usize,
    col: usize,
) -> Result<Partition, &'static str> {
    let solver = session.shared();
    let root = solver.arena.get(solver.root_id);
    let a = root
        .actions1
        .get()
        .and_then(|v| v.get(row))
        .ok_or("row out of range")?;
    let b = root
        .actions2
        .get()
        .and_then(|v| v.get(col))
        .ok_or("column out of range")?;
    let ctx = &solver.ctx;
    let mut scratch = TurnScratch::new();
    let mut step = step_battle_dist(ctx, &root.state, a, b, &mut scratch);
    let raw_outcomes = step.outcomes.len();
    resolve_forced_switches(ctx, &mut step, &mut scratch);
    let post_switch_outcomes = step.outcomes.len();
    let formatted = format_step_outcomes_owned(
        ctx,
        &solver.analyzer,
        &root.state,
        step.outcomes,
        true,
        true,
    );
    let mut report = Partition {
        raw_outcomes,
        post_switch_outcomes,
        remaining_mass: step.remaining_mass,
        ..Default::default()
    };
    report.summarize(ctx, &formatted)?;
    Ok(report)
}

// FastTwoSum keeps the rounding errors as non-overlapping components,
// smallest first. The last nonzero component determines the exact sign.
#[derive(Default)]
struct MassSum(Vec<f64>);

impl MassSum {
    fn add(&mut self, mut x: f64) {
        self.0.retain_mut(|part| {
            if part.abs() > x.abs() {
                std::mem::swap(part, &mut x);
            }
            let sum = x + *part;
            *part -= sum - x;
            x = sum;
            *part != 0.
        });
        if x != 0. {
            self.0.push(x);
        }
    }

    fn within_tolerance(mut self) -> bool {
        self.add(-1.);
        self.add(PROBABILITY_SUM_TOLERANCE);
        if self.0.last().is_some_and(|&x| x < 0.) {
            return false;
        }
        self.add(-2. * PROBABILITY_SUM_TOLERANCE);
        self.0.last().is_none_or(|&x| x <= 0.)
    }
}

impl Partition {
    fn summarize(
        &mut self,
        ctx: &StaticContext,
        formatted: &[Outcome],
    ) -> Result<(), &'static str> {
        let mut corners = FxHashSet::default();
        let mut total = MassSum::default();
        if !self.remaining_mass.is_finite() || self.remaining_mass < 0. {
            return Err("invalid remaining probability");
        }
        for outcome in formatted {
            let prob = outcome.prob();
            if !prob.is_finite() || prob < 0. {
                return Err("invalid outcome probability");
            }
            if outcome.defer_subnormal(&mut self.remaining_mass) {
                continue;
            }
            if prob > 1. + PROBABILITY_SUM_TOLERANCE {
                return Err("invalid total probability");
            }
            total.add(prob);
            self.formatted_after_tail += 1;
            let tally = match outcome {
                Outcome::Terminal { .. } => &mut self.terminals,
                Outcome::Concrete { .. } => &mut self.concrete,
                Outcome::MonotoneBox(b) => {
                    if let Some(tail) = &b.tail {
                        self.deferred_items += tail.len();
                        &mut self.deferred_tail
                    } else if let Some(upper) = b.canonical_corner(ctx, false) {
                        corners.insert(upper);
                        if b.upper_req_no_faint_mask != 0 || b.upper_req_no_drain {
                            &mut self.conditional_upper
                        } else {
                            &mut self.unconditional_upper
                        }
                    } else if b
                        .axes
                        .iter()
                        .any(|a| a.mode == AxisMonoMode::Opaque && a.entries().len() > 1)
                    {
                        &mut self.no_upper_opaque
                    } else {
                        &mut self.no_upper_other
                    }
                }
            };
            tally.count += 1;
            tally.mass += prob;
        }
        if self.remaining_mass > 1. + PROBABILITY_SUM_TOLERANCE {
            return Err("invalid total probability");
        }
        total.add(self.remaining_mass);
        if !total.within_tolerance() {
            return Err("invalid total probability");
        }
        // A successful bucket replaces exactly its item count with one entry.
        self.formatted_before_tail =
            self.formatted_after_tail - self.deferred_tail.count + self.deferred_items;
        self.distinct_upper_states = corners.len();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::StepOutcome;
    use crate::solver::search::tests::{deterministic_ko, make_state};
    use crate::solver::signatures::{
        box_outcome::make_box_or_singleton, MonotoneAnalyzer, MultiHpAxis,
    };
    use crate::state::HpEntry;
    use std::sync::Arc;

    fn terminal(prob: f64) -> Outcome {
        Outcome::Terminal {
            prob,
            utility: 1.,
            faint_mask: 0,
        }
    }

    #[test]
    fn subnormal_mass_is_unknown_before_tallying() {
        let (ctx, _) = deterministic_ko();
        let mut report = Partition::default();
        report
            .summarize(&ctx, &[terminal(1.), terminal(f64::from_bits(1))])
            .unwrap();
        assert_eq!(report.terminals, Tally { count: 1, mass: 1. });
        assert_eq!(report.formatted_after_tail, 1);
        assert!(report.remaining_mass >= f64::MIN_POSITIVE);
    }

    #[test]
    fn validates_total_including_remaining_mass() {
        let (ctx, _) = deterministic_ko();
        for p in [0.49, 0.51] {
            let mut report = Partition {
                remaining_mass: 0.5,
                ..Default::default()
            };
            assert_eq!(
                report.summarize(&ctx, &[terminal(p)]),
                Err("invalid total probability")
            );
        }
    }

    #[test]
    fn total_mass_compares_exactly_at_both_tolerance_limits() {
        let (ctx, _) = deterministic_ko();
        let tol = PROBABILITY_SUM_TOLERANCE;
        // Express 1 - tol as two positive binary64 terms.
        let base = 1. - 2_f64.powi(-29);
        let rest = (1. - base) - tol;
        for (known, remaining, valid) in [
            (1., tol, true),
            (1., tol.next_up(), false),
            (base, rest, true),
            (base, rest.next_down(), false),
        ] {
            let mut report = Partition {
                remaining_mass: remaining,
                ..Default::default()
            };
            assert_eq!(report.summarize(&ctx, &[terminal(known)]).is_ok(), valid);
        }
    }

    #[test]
    fn canonical_bytes_match_native_keys_and_preserve_observed_differences() {
        let (ctx, mut state) = deterministic_ko();
        let key = canonicalize(&ctx, &encode_persistent_state(&state)).unwrap();
        assert_eq!(key.hash, state.canonical_hash(&ctx));
        assert_eq!(canonicalize(&ctx, &key.bytes).unwrap(), key);
        state.field.last_move_id_hash = 123;
        assert_eq!(
            canonicalize(&ctx, &encode_persistent_state(&state)).unwrap(),
            key
        );
        state.sides[0].pokemon[0].hp -= 1;
        let changed = canonicalize(&ctx, &encode_persistent_state(&state)).unwrap();
        assert_ne!(key.bytes, changed.bytes);
        state.canonicalize_in_place(&ctx);
        assert_eq!(decode_persistent_state(&changed.bytes).unwrap(), state);
        assert!(canonicalize(&ctx, &key.bytes[..key.bytes.len() - 1]).is_err());
    }

    #[test]
    fn terminal_identity_depends_on_the_winner() {
        let (ctx, mut state) = deterministic_ko();
        state.phase = BattlePhase::Ended { winner: 0 };
        let key = canonicalize(&ctx, &encode_persistent_state(&state)).unwrap();
        state.sides[1].pokemon[0].hp -= 1;
        assert_eq!(
            canonicalize(&ctx, &encode_persistent_state(&state)).unwrap(),
            key
        );
        state.phase = BattlePhase::Ended { winner: 1 };
        assert_ne!(
            canonicalize(&ctx, &encode_persistent_state(&state))
                .unwrap()
                .bytes,
            key.bytes
        );
    }

    #[test]
    fn inspection_uses_session_order_without_advancing_the_graph() {
        let (mut ctx, _) = deterministic_ko();
        let mut weak = ctx.sides[0].team[0].moves[0].clone();
        weak.base_power = 1;
        weak.id_hash += 1;
        ctx.sides[0].team[0].moves.insert(0, weak);
        let state = make_state(&ctx);
        let session = SolverSession::new(ctx, state, Default::default());
        let before = session.snapshot();
        for (row, action) in before.result.root_actions1.iter().enumerate() {
            let report = inspect_pair(&session, row, 0).unwrap();
            let ko = matches!(
                action[0],
                crate::state::SlotAction::Move { move_index: 1, .. }
            );
            assert_eq!(report.terminals.mass, if ko { 1. } else { 0. });
            assert!(report.raw_outcomes > 0);
            assert_eq!(report.raw_outcomes, report.post_switch_outcomes);
        }
        assert!(inspect_pair(&session, 2, 0).is_err());
        assert!(inspect_pair(&session, 0, 1).is_err());
        assert_eq!(session.snapshot(), before);
    }

    #[test]
    fn forced_replacement_resolves_entry_damage_before_formatting() {
        let (mut ctx, _) = deterministic_ko();
        ctx.feature_mask |= crate::context::feature_bit::HAZARDS;
        let bench = ctx.sides[1].team[0].clone();
        ctx.sides[1].team.push(bench);
        let mut state = make_state(&ctx);
        state.sides[1].pokemon[1].hp = 1;
        state.sides[1].stealth_rock = true;
        let session = SolverSession::new(ctx, state, Default::default());
        let before = session.snapshot();
        let col = before
            .result
            .root_actions2
            .iter()
            .position(|a| matches!(a[0], crate::state::SlotAction::Move { .. }))
            .unwrap();
        let report = inspect_pair(&session, 0, col).unwrap();
        assert_eq!(report.terminals.mass, 1.);
        assert_eq!(report.terminals.count, report.post_switch_outcomes);
        assert_eq!(report.remaining_mass, 0.);
    }

    #[test]
    fn partitions_boxes_by_upper_guards_and_deduplicates_canonical_corners() {
        use AxisMonoMode::*;
        let (ctx, state) = deterministic_ko();
        let axis = |side, mode| {
            MultiHpAxis::new(
                side,
                0,
                smallvec::smallvec![HpEntry { hp: 10, prob: 0.5 }, HpEntry { hp: 11, prob: 0.5 }],
                mode,
                false,
                false,
            )
        };
        let make = |tag, axes| {
            let mut base = state.clone();
            base.field.last_move_id_hash = tag;
            make_box_or_singleton(&ctx, 0, &Arc::new(base), 0.2, axes)
        };
        let outcomes = [
            make(1, vec![axis(0, Unconditional)]),
            make(2, vec![axis(0, NoDrainOpp)]),
            make(3, vec![axis(1, SurviveSelf)]),
            make(4, vec![axis(0, Opaque)]),
            make(5, vec![axis(0, SurviveSelf), axis(1, Opaque).singleton(0)]),
        ];
        let mut report = Partition::default();
        report.summarize(&ctx, &outcomes).unwrap();
        assert_eq!(
            report.unconditional_upper,
            Tally {
                count: 1,
                mass: 0.2
            }
        );
        assert_eq!(
            report.conditional_upper,
            Tally {
                count: 2,
                mass: 0.4
            }
        );
        assert_eq!(report.distinct_upper_states, 2);
        assert_eq!(
            report.no_upper_opaque,
            Tally {
                count: 1,
                mass: 0.2
            }
        );
        assert_eq!(
            report.no_upper_other,
            Tally {
                count: 1,
                mass: 0.2
            }
        );
        assert_eq!(report.formatted_before_tail, 5);
        assert_eq!(report.formatted_after_tail, 5);
    }

    #[test]
    fn tail_counts_each_deferred_probability_once() {
        let (ctx, state) = deterministic_ko();
        let steps = (0..10)
            .map(|i| {
                let mut child = state.clone();
                child.sides[0].pokemon[0].hp -= i;
                StepOutcome {
                    state: child,
                    terminal: None,
                    prob: if i < 4 { 0.244 } else { 0.004 },
                }
            })
            .collect();
        let formatted = format_step_outcomes_owned(
            &ctx,
            &MonotoneAnalyzer::new(&ctx),
            &state,
            steps,
            true,
            false,
        );
        let mut report = Partition::default();
        report.summarize(&ctx, &formatted).unwrap();
        assert_eq!(report.formatted_before_tail, 10);
        assert_eq!(report.formatted_after_tail, 5);
        assert_eq!(report.deferred_items, 6);
        assert_eq!(report.deferred_tail.count, 1);
        assert!((report.deferred_tail.mass - 0.024).abs() < 1e-12);
        assert_eq!(report.concrete.count, 4);
        assert_eq!(report.no_upper_other.count, 0);
        assert!((report.concrete.mass + report.deferred_tail.mass - 1.).abs() < 1e-12);
    }
}
