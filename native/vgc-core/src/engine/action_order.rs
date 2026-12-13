//! Doubles heuristic action ordering, ported from `createDoublesActionScorer`
//! in `src/engine/adapter.ts`.

mod scorer;

use crate::context::StaticContext;
use crate::state::{BattlePhase, PersistentState, SideAction};

use scorer::Scorer;

/// Stable-orders legal actions by the doubles heuristic score. Never adds or removes actions.
pub fn sort_legal_actions(
    ctx: &StaticContext,
    state: &PersistentState,
    side_idx: usize,
    actions: &mut [SideAction],
) {
    if !matches!(state.phase, BattlePhase::Turn) || ctx.active_count != 2 || actions.len() <= 1 {
        return;
    }
    let scorer = Scorer::new(ctx, state, side_idx);
    let mut scored: Vec<(f64, SideAction)> = actions
        .iter()
        .map(|sa| (scorer.score(sa), sa.clone()))
        .collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    for (dst, (_, sa)) in actions.iter_mut().zip(scored) {
        *dst = sa;
    }
}

/// Greedy policy for sampled continuations. Evaluate each slot choice once,
/// then maximize over legal pairs (including switch and Mega constraints).
pub(crate) fn greedy_action(
    ctx: &StaticContext,
    state: &PersistentState,
    side: usize,
) -> Option<SideAction> {
    let actions = super::legal_side_actions(ctx, state, side);
    if actions.len() <= 1 || !matches!(state.phase, BattlePhase::Turn) {
        return actions.into_iter().next();
    }
    let scorer = Scorer::new(ctx, state, side);
    let mut cache = smallvec::SmallVec::<[(crate::state::SlotAction, f64); 24]>::new();
    let mut best = None;
    let mut high = f64::NEG_INFINITY;
    for action in actions {
        let mut score = 0.0;
        for &slot in &action {
            if let Some((_, value)) = cache.iter().find(|(a, _)| *a == slot) {
                score += value;
            } else {
                let value = scorer.score(&smallvec::smallvec![slot]);
                cache.push((slot, value));
                score += value;
            }
        }
        if score > high {
            best = Some(action);
            high = score;
        }
    }
    best
}
