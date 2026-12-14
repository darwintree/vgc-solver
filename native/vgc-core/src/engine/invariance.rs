//! Action-observation flags and exact equivalent-action folding.
//!
//! Mirrors `computeEquivalentSideIndices` in `src/engine/adapter.ts`.

use smallvec::SmallVec;

use crate::context::{ability_flag, MoveCategory, MoveSpecialKind, StaticContext};
use crate::engine::branch::{hp_max, hp_min};
use crate::engine::damage::active_ability_spec_ctx;
use crate::state::{BattlePhase, PersistentState, SideAction, SlotAction};

pub const ACTION_OBS_EXECUTED: u8 = 1 << 0;
pub const ACTION_OBS_CATEGORY: u8 = 1 << 1;
pub const ACTION_OBS_EXACT: u8 = 1 << 2;
pub const ACTION_OBS_OPP_TARGET_MATTERED: u8 = 1 << 3;
pub const ACTION_OBS_SLEEP_ONLY: u8 = 1 << 4;

/// Per-slot observation bits indexed by `slot_id = side * 2 + slot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionObservation {
    pub flags: [u8; 4],
    pub priority: [i8; 4],
    pub sub_order: [i8; 4],
}

impl ActionObservation {
    /// Treats every action as fully observed (no folding).
    pub const fn all_observed() -> Self {
        Self {
            flags: [ACTION_OBS_EXACT | ACTION_OBS_OPP_TARGET_MATTERED; 4],
            priority: [0; 4],
            sub_order: [0; 4],
        }
    }
}

impl Default for ActionObservation {
    fn default() -> Self {
        Self::all_observed()
    }
}

/// Returns indices of `all_actions` equivalent to `chosen` under `obs`.
///
/// Returns an empty vector when nothing can fold (or fewer than two matches).
pub fn compute_equivalent_actions(
    ctx: &StaticContext,
    state: &PersistentState,
    side_idx: usize,
    chosen: &SideAction,
    all_actions: &[SideAction],
    obs: &ActionObservation,
) -> SmallVec<[usize; 16]> {
    let mut out: SmallVec<[usize; 16]> = SmallVec::new();
    if !matches!(state.phase, BattlePhase::Turn) || all_actions.len() <= 1 {
        return out;
    }
    let opp_side = (1 - side_idx) as u8;

    let mut any_foldable = false;
    for act in chosen.iter() {
        let SlotAction::Move {
            slot,
            move_index,
            mega,
            target_side,
            ..
        } = *act
        else {
            continue;
        };
        let slot_id = side_idx * 2 + slot as usize;
        let flags = obs.flags[slot_id];
        if flags & (ACTION_OBS_EXECUTED | ACTION_OBS_EXACT) == 0 && !mega && move_index >= 0 {
            any_foldable = true;
            break;
        }
        if ctx.active_count == 2
            && target_side == Some(opp_side)
            && flags & ACTION_OBS_OPP_TARGET_MATTERED == 0
        {
            any_foldable = true;
            break;
        }
    }
    if !any_foldable {
        return out;
    }

    for (idx, cand) in all_actions.iter().enumerate() {
        if cand.len() != chosen.len() {
            continue;
        }
        let mut matched = true;
        for (ca, da) in chosen.iter().zip(cand.iter()) {
            if ca == da {
                continue;
            }
            let (
                SlotAction::Move {
                    slot: ca_slot,
                    move_index: ca_mi,
                    mega: ca_mega,
                    ..
                },
                SlotAction::Move {
                    slot: da_slot,
                    move_index: da_mi,
                    mega: da_mega,
                    ..
                },
            ) = (*ca, *da)
            else {
                matched = false;
                break;
            };
            if ca_slot != da_slot {
                matched = false;
                break;
            }
            let slot_id = side_idx * 2 + ca_slot as usize;
            let flags = obs.flags[slot_id];

            // Mode 1: unacted / sleep-immobilized slot folding.
            if flags & (ACTION_OBS_EXECUTED | ACTION_OBS_EXACT) == 0 {
                if ca_mega || da_mega || ca_mi < 0 || da_mi < 0 {
                    matched = false;
                    break;
                }
                let poke_idx = state.sides[side_idx].active[ca_slot as usize];
                if poke_idx < 0 {
                    matched = false;
                    break;
                }
                let ui = poke_idx as usize;
                let sp = &ctx.sides[side_idx].team[ui];
                let p = &state.sides[side_idx].pokemon[ui];
                let moves = &sp.moves;
                let (Some(c_mv), Some(d_mv)) =
                    (moves.get(ca_mi as usize), moves.get(da_mi as usize))
                else {
                    matched = false;
                    break;
                };
                if matches!(
                    d_mv.special_kind,
                    MoveSpecialKind::FocusPunch
                        | MoveSpecialKind::BeakBlast
                        | MoveSpecialKind::GrassyGlide
                ) {
                    matched = false;
                    break;
                }
                if flags & ACTION_OBS_SLEEP_ONLY != 0
                    && matches!(
                        d_mv.special_kind,
                        MoveSpecialKind::Snore | MoveSpecialKind::SleepTalk
                    )
                {
                    matched = false;
                    break;
                }
                let ab = active_ability_spec_ctx(ctx, sp, p);
                let ability_active = p.ability_active && !p.gastro_acid;
                let mut d_prio = d_mv.priority;
                if ability_active
                    && ab.has_flag(ability_flag::PRANKSTER)
                    && d_mv.category == MoveCategory::Status
                {
                    d_prio = d_prio.saturating_add(1);
                }
                if ability_active
                    && ab.has_flag(ability_flag::GALE_WINGS)
                    && d_mv.move_type == crate::context::TypeId::Flying
                    && hp_max(p) == sp.max_hp
                {
                    if hp_min(p) != sp.max_hp {
                        matched = false;
                        break;
                    }
                    d_prio = d_prio.saturating_add(1);
                }
                let d_sub = if ability_active && ab.has_flag(ability_flag::STALL) {
                    -1
                } else {
                    0
                };
                if d_prio != obs.priority[slot_id] || d_sub != obs.sub_order[slot_id] {
                    matched = false;
                    break;
                }
                if flags & ACTION_OBS_CATEGORY != 0
                    && (d_mv.category == MoveCategory::Status)
                        != (c_mv.category == MoveCategory::Status)
                {
                    matched = false;
                    break;
                }
                continue;
            }

            // Mode 2: opponent target-slot folding (+1 vs +2 identical).
            let ca_targets_opp =
                matches!(ca, SlotAction::Move { target_side: Some(t), .. } if *t == opp_side);
            let da_targets_opp =
                matches!(da, SlotAction::Move { target_side: Some(t), .. } if *t == opp_side);
            if ctx.active_count == 2
                && flags & ACTION_OBS_OPP_TARGET_MATTERED == 0
                && ca_mi == da_mi
                && ca_mega == da_mega
                && ca_targets_opp
                && da_targets_opp
            {
                continue;
            }
            matched = false;
            break;
        }
        if matched {
            out.push(idx);
        }
    }

    if out.len() > 1 {
        out
    } else {
        SmallVec::new()
    }
}
