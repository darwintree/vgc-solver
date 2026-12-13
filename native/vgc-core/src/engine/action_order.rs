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
