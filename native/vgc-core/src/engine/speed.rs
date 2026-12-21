//! Effective speed, dynamic move priority, sub-priority, and exact speed-tie action ordering.

use smallvec::SmallVec;

use crate::context::{
    ability_flag, MoveCategory, MoveSpec, MoveSpecialKind, StaticContext, TerrainId, TypeId,
};
use crate::engine::branch::{hp_min, WorkingBranch};
use crate::engine::damage::{
    active_ability_spec, active_ability_spec_ctx, effective_speed as calc_effective_speed,
    is_grounded, raw_effective_speed as calc_raw_effective_speed,
};
use crate::state::{PendingQueuedAction, PersistentState};

/// Returns the `MoveSpec` for a move index (`< 0` => Struggle).
#[inline]
pub fn get_move_for_action(
    ctx: &StaticContext,
    side: usize,
    poke_idx: usize,
    move_idx: i8,
) -> &MoveSpec {
    if move_idx < 0 {
        return &ctx.struggle_move;
    }
    ctx.sides[side].team[poke_idx]
        .moves
        .get(move_idx as usize)
        .unwrap_or(&ctx.struggle_move)
}

/// Raw effective speed before Trick Room inversion for `(side, slot)`.
#[inline]
pub fn raw_slot_speed(
    ctx: &StaticContext,
    branch: &WorkingBranch,
    side: usize,
    slot: usize,
) -> i64 {
    let side_st = &branch.state.sides[side];
    if slot >= (side_st.active_len as usize).min(2) {
        return 0;
    }
    let idx = side_st.active[slot];
    if idx < 0 || side_st.pokemon[idx as usize].fainted {
        return 0;
    }
    calc_raw_effective_speed(ctx, &branch.state, side, idx as usize)
}

/// Effective speed (including Trick Room per `ctx.ruleset`) for `(side, slot)`.
#[inline]
pub fn effective_speed(
    ctx: &StaticContext,
    branch: &WorkingBranch,
    side: usize,
    slot: usize,
) -> i32 {
    let side_st = &branch.state.sides[side];
    if slot >= (side_st.active_len as usize).min(2) {
        return i32::MIN;
    }
    let idx = side_st.active[slot];
    if idx < 0 || side_st.pokemon[idx as usize].fainted {
        return i32::MIN;
    }
    calc_effective_speed(ctx, &branch.state, side, idx as usize)
}

/// Effective speed for a specific `(side, poke_idx)`.
#[inline]
pub fn effective_poke_speed(
    ctx: &StaticContext,
    state: &PersistentState,
    side: usize,
    poke_idx: usize,
) -> i32 {
    if state.sides[side].pokemon[poke_idx].fainted {
        return i32::MIN;
    }
    calc_effective_speed(ctx, state, side, poke_idx)
}

/// Computes effective move priority matching `src/engine/turn.ts`:
/// base priority + Prankster (+1 Status) + Gale Wings (+1 Flying at full HP)
/// + Grassy Glide (+1 in Grassy Terrain when grounded).
pub fn effective_priority(
    ctx: &StaticContext,
    state: &PersistentState,
    side: usize,
    poke_idx: usize,
    mv: &MoveSpec,
) -> i8 {
    let sp = &ctx.sides[side].team[poke_idx];
    let p = &state.sides[side].pokemon[poke_idx];
    let ab = active_ability_spec_ctx(ctx, sp, p);
    let ab_active = p.ability_active && !p.gastro_acid;

    let mut prio = mv.priority;
    if ab_active && ab.has_flag(ability_flag::PRANKSTER) && mv.category == MoveCategory::Status {
        prio = prio.saturating_add(1);
    }
    if ab_active
        && ab.has_flag(ability_flag::GALE_WINGS)
        && mv.move_type == TypeId::Flying
        && hp_min(p) == sp.max_hp
    {
        prio = prio.saturating_add(1);
    }
    if mv.special_kind == MoveSpecialKind::GrassyGlide
        && state.field.terrain == TerrainId::Grassy
        && is_grounded(sp, p, false, state)
    {
        prio = prio.saturating_add(1);
    }
    prio
}

/// Sub-order within a priority bracket (`0` = normal, `1` = Stall moves last, `2` = Quick Draw moves first).
/// Stored in `PendingQueuedAction.sub_order` as `u8`: 0 = Stall, 1 = Normal, 2 = Quick Draw.
#[inline]
pub fn effective_sub_order(
    ctx: &StaticContext,
    state: &PersistentState,
    side: usize,
    poke_idx: usize,
    quick_draw_triggered: bool,
) -> u8 {
    if quick_draw_triggered {
        return 2;
    }
    let sp = &ctx.sides[side].team[poke_idx];
    let p = &state.sides[side].pokemon[poke_idx];
    if p.ability_active
        && !p.gastro_acid
        && active_ability_spec(sp, p).has_flag(ability_flag::STALL)
    {
        0
    } else {
        1
    }
}

/// Dynamic ordering score for a queued move action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ActionOrderKey {
    priority: i8,
    sub_order: u8,
    speed: i32,
}

/// Selects the next move(s) to execute from `branch.remaining_actions`, branching equally
/// across exact `(priority, sub_order, speed)` ties.
///
/// Each returned tuple is `(child_branch_with_action_removed, chosen_action)`.
pub fn order_actions_with_speed_ties(
    ctx: &StaticContext,
    branch: WorkingBranch,
) -> SmallVec<[(WorkingBranch, PendingQueuedAction); 4]> {
    let mut out = SmallVec::new();
    let n = branch.remaining_actions.len();
    if n == 0 {
        return out;
    }

    let mut keys: SmallVec<[ActionOrderKey; 4]> = SmallVec::with_capacity(n);
    let mut best = ActionOrderKey {
        priority: i8::MIN,
        sub_order: 0,
        speed: i32::MIN,
    };

    for ra in &branch.remaining_actions {
        let side = ra.side as usize;
        let slot = ra.slot as usize;
        let side_st = &branch.state.sides[side];
        let poke_idx = if slot < (side_st.active_len as usize).min(2) {
            side_st.active[slot]
        } else {
            -1
        };

        let spe = if poke_idx >= 0 && !side_st.pokemon[poke_idx as usize].fainted {
            calc_effective_speed(ctx, &branch.state, side, poke_idx as usize)
        } else {
            i32::MIN
        };

        // Recompute Grassy Glide dynamic priority if Terrain changed mid-turn.
        let mut prio = ra.priority;
        if poke_idx >= 0 && prio > -50 && prio < 50 {
            let ui = poke_idx as usize;
            let p = &side_st.pokemon[ui];
            let sp = &ctx.sides[side].team[ui];
            let eff_idx = if p.encore_move_idx >= 0 {
                p.encore_move_idx
            } else {
                ra.move_index
            };
            let mv = get_move_for_action(ctx, side, ui, eff_idx);
            if mv.special_kind == MoveSpecialKind::GrassyGlide {
                let grounded = is_grounded(
                    sp,
                    p,
                    branch.transient[side].slots[slot].roosted,
                    &branch.state,
                );
                prio = mv.priority
                    + if branch.state.field.terrain == TerrainId::Grassy && grounded {
                        1
                    } else {
                        0
                    };
            }
        }

        let key = ActionOrderKey {
            priority: prio,
            sub_order: ra.sub_order,
            speed: spe,
        };
        if key > best {
            best = key;
        }
        keys.push(key);
    }

    let mut tied_indices: SmallVec<[usize; 4]> = SmallVec::new();
    for (idx, &k) in keys.iter().enumerate() {
        if k == best {
            tied_indices.push(idx);
        }
    }

    let tie_count = tied_indices.len();
    if tie_count == 1 {
        let pick = tied_indices[0];
        let mut b = branch;
        let chosen = b.remaining_actions.remove(pick);
        out.push((b, chosen));
        return out;
    }

    let mut share = branch.prob / tie_count as f64;
    if share == 0.0 && branch.prob > 0.0 {
        share = f64::from_bits(1);
    }
    let mut branch_opt = Some(branch);
    for (ti, &pick) in tied_indices.iter().enumerate() {
        let mut child = if ti + 1 == tie_count {
            branch_opt.take().unwrap()
        } else {
            branch_opt.as_ref().unwrap().clone()
        };
        child.prob = share;
        let chosen = child.remaining_actions.remove(pick);
        out.push((child, chosen));
    }
    out
}

/// Active Pokemon slot entry sorted by descending effective speed (used for switches, Megas, and EoT).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeedSlotEntry {
    pub side: usize,
    pub slot: usize,
    pub poke_idx: usize,
    pub speed: i32,
}

/// Collects all alive active slots sorted by effective speed descending.
pub fn sorted_active_slots_desc(
    ctx: &StaticContext,
    state: &PersistentState,
) -> SmallVec<[SpeedSlotEntry; 4]> {
    let mut slots: SmallVec<[SpeedSlotEntry; 4]> = SmallVec::new();
    for s in 0..2 {
        let active_len = (state.sides[s].active_len as usize).min(2);
        for sl in 0..active_len {
            let idx = state.sides[s].active[sl];
            if idx >= 0 && !state.sides[s].pokemon[idx as usize].fainted {
                let ui = idx as usize;
                slots.push(SpeedSlotEntry {
                    side: s,
                    slot: sl,
                    poke_idx: ui,
                    speed: calc_effective_speed(ctx, state, s, ui),
                });
            }
        }
    }
    slots.sort_by(|a, b| b.speed.cmp(&a.speed));
    slots
}
