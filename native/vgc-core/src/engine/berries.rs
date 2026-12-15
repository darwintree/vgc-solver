//! Field-wide berry Update checkpoints in @pkmn/sim.
use super::branch::WorkingBranch;
use super::damage::active_ability_spec_ctx;
use super::effects::{can_trigger_sitrus, maybe_trigger_sitrus, maybe_trigger_status_berry};
use crate::context::{ability_flag, StaticContext};
use crate::state::{BattlePhase, TurnScratch};

#[inline]
pub(super) fn enabled(ctx: &StaticContext) -> bool {
    // FeatureBit.UNNERVE_BERRIES, compiled once for both engines.
    ctx.feature_mask & (1 << 31) != 0
}

// A queued switch ends Unnerve before the replacement's SwitchIn (even
// another Unnerve). on_switch_out restores the ability for future entries.
pub(super) fn end_switching_unnerve(
    ctx: &StaticContext,
    batch: &mut Vec<WorkingBranch>,
    side: usize,
    slot: usize,
    scratch: &mut TurnScratch,
) {
    let mut ended = false;
    for b in &mut *batch {
        let idx = b.state.sides[side].active[slot];
        if idx < 0 {
            continue;
        }
        let p = &mut b.state.sides[side].pokemon[idx as usize];
        let sp = &ctx.sides[side].team[idx as usize];
        if !p.fainted
            && p.ability_active
            && active_ability_spec_ctx(ctx, sp, p).has_flag(ability_flag::UNNERVE)
        {
            p.ability_active = false;
            ended = true;
        }
    }
    if ended {
        update(ctx, batch, scratch);
    }
}

/// Visit living actives, including those untouched by the hit. Only HP
/// berries can split a branch. Keep its queued actions on both outcomes.
pub(super) fn update(
    ctx: &StaticContext,
    batch: &mut Vec<WorkingBranch>,
    scratch: &mut TurnScratch,
) {
    if batch.is_empty() {
        return;
    }
    let active_count = (ctx.active_count as usize).min(2);
    for s in 0..2 {
        for sl in 0..active_count {
            let mut any_sitrus = false;
            for b in &mut *batch {
                if matches!(b.state.phase, BattlePhase::Ended { .. }) {
                    continue;
                }
                let idx = b.state.sides[s].active[sl];
                if idx >= 0 && b.state.sides[s].pokemon[idx as usize].item_active {
                    let ui = idx as usize;
                    maybe_trigger_status_berry(ctx, &mut b.state, s, ui, scratch);
                    if !any_sitrus && can_trigger_sitrus(ctx, &b.state, s, ui) {
                        any_sitrus = true;
                    }
                }
            }
            if any_sitrus {
                let mut next = Vec::with_capacity(batch.len());
                for b in batch.drain(..) {
                    let idx = b.state.sides[s].active[sl];
                    if idx >= 0 && !matches!(b.state.phase, BattlePhase::Ended { .. }) {
                        next.extend(maybe_trigger_sitrus(ctx, b, s, idx as usize, scratch));
                    } else {
                        next.push(b);
                    }
                }
                *batch = next;
            }
        }
    }
}

pub(super) fn after_spread(
    ctx: &StaticContext,
    branches: Vec<(WorkingBranch, bool, bool)>,
    scratch: &mut TurnScratch,
) -> Vec<(WorkingBranch, bool, bool)> {
    let mut out = Vec::with_capacity(branches.len());
    let mut batch = Vec::new();
    for (branch, hit, double) in branches {
        batch.push(branch);
        update(ctx, &mut batch, scratch);
        out.extend(batch.drain(..).map(|b| (b, hit, double)));
    }
    out
}
