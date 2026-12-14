//! Eliminate 1x1 replacement phases before HP box formatting.

use std::collections::hash_map::Entry;

use rustc_hash::FxHashMap;

use crate::context::StaticContext;
use crate::engine::{legal_side_actions, step_battle_dist, StepOutcome, StepResult};
use crate::state::{BattlePhase, TurnScratch};

fn is_switch(outcome: &StepOutcome) -> bool {
    outcome.terminal.is_none() && matches!(outcome.state.phase, BattlePhase::Switch { .. })
}

pub(super) fn resolve_forced_switches(
    ctx: &StaticContext,
    step: &mut StepResult,
    scratch: &mut TurnScratch,
) {
    let mut changed = false;
    for _ in 0..8 {
        if !step.outcomes.iter().any(is_switch) {
            break;
        }
        let mut resolved = false;
        let mut next = Vec::with_capacity(step.outcomes.len());
        for parent in step.outcomes.drain(..) {
            if is_switch(&parent) {
                let a = legal_side_actions(ctx, &parent.state, 0);
                let b = legal_side_actions(ctx, &parent.state, 1);
                if let ([a], [b]) = (a.as_slice(), b.as_slice()) {
                    let sw = step_battle_dist(ctx, &parent.state, a, b, scratch);
                    // Only the original actions' observation can justify folding this cell.
                    step.branches_evaluated = step
                        .branches_evaluated
                        .saturating_add(sw.branches_evaluated);
                    if sw.remaining_mass > 0.0 {
                        // Enclose the scaled unknown mass with one outward rounding.
                        step.remaining_mass = parent
                            .prob
                            .mul_add(sw.remaining_mass, step.remaining_mass)
                            .next_up();
                    }
                    for mut child in sw.outcomes {
                        child.prob *= parent.prob;
                        next.push(child);
                    }
                    resolved = true;
                    continue;
                }
            }
            next.push(parent);
        }
        step.outcomes = next;
        if !resolved {
            break;
        }
        changed = true;
    }
    if changed {
        merge_successors(ctx, &mut step.outcomes);
    }
}

fn merge_successors(ctx: &StaticContext, outcomes: &mut Vec<StepOutcome>) {
    // Keep first-seen order and the original distributional state. Terminal
    // branches retain their own faint masks for the formatter.
    let mut positions = FxHashMap::default();
    let mut merged: Vec<StepOutcome> = Vec::with_capacity(outcomes.len());
    for outcome in outcomes.drain(..) {
        if outcome.terminal.is_none() {
            let mut key = outcome.state.clone();
            key.canonicalize_in_place(ctx);
            match positions.entry(key) {
                Entry::Occupied(pos) => {
                    let idx: usize = *pos.get();
                    merged[idx].prob += outcome.prob;
                    continue;
                }
                Entry::Vacant(pos) => {
                    pos.insert(merged.len());
                }
            }
        }
        merged.push(outcome);
    }
    *outcomes = merged;
}
