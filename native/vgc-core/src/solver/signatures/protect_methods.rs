//! Runtime helpers for `ProtectContractionInfo`.

use crate::context::{move_flag, MoveCategory, MoveSpecialKind, StaticContext, TerrainId};
use crate::state::{BattlePhase, PersistentState, SideAction, SlotAction};

use super::keys::canonical_masked_state;
use super::protect_info::{ProtectContractionInfo, ProtectOutcomeInspection};

impl ProtectContractionInfo {
    pub fn stall_action_mask(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
        action: &SideAction,
    ) -> u8 {
        let _ = state;
        let side = self.stalling_side as usize;
        let mut mask = 0u8;
        for act in action {
            if let SlotAction::Move {
                slot, move_index, ..
            } = act
            {
                if *move_index < 0 {
                    continue;
                }
                for t in 0..self.stall_slots_count as usize {
                    if *slot == self.stalling_slots[t] {
                        let idx = self.stalling_poke_idxs[t] as usize;
                        let mv = ctx.sides[side].team[idx].moves.get(*move_index as usize);
                        if let Some(mv) = mv {
                            if mv.flags & move_flag::PROTECT != 0
                                || mv.special_kind == MoveSpecialKind::Endure
                            {
                                mask |= 1 << t;
                            }
                        }
                        break;
                    }
                }
            }
        }
        mask
    }

    pub fn stall_action_count(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
        action: &SideAction,
    ) -> u8 {
        match self.stall_action_mask(ctx, state, action) {
            3 => 2,
            0 => 0,
            _ => 1,
        }
    }

    pub fn is_opponent_action_eligible(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
        action: &SideAction,
    ) -> bool {
        let opp = 1 - self.stalling_side as usize;
        for act in action {
            match act {
                SlotAction::Switch { .. } => return false,
                SlotAction::Move {
                    slot,
                    move_index,
                    mega,
                    ..
                } => {
                    if *mega || *move_index < 0 {
                        return false;
                    }
                    let poke_idx = state.sides[opp].active[*slot as usize];
                    if poke_idx < 0 {
                        return false;
                    }
                    let mv = ctx.sides[opp].team[poke_idx as usize]
                        .moves
                        .get(*move_index as usize);
                    let Some(mv) = mv else {
                        return false;
                    };
                    if mv.flags & move_flag::PROTECT != 0
                        || mv.special_kind == MoveSpecialKind::Endure
                        || mv.special_kind == MoveSpecialKind::Encore
                    {
                        return false;
                    }
                    if self.equal_tailwind
                        && matches!(
                            mv.special_kind,
                            MoveSpecialKind::Tailwind
                                | MoveSpecialKind::SleepTalk
                                | MoveSpecialKind::Copycat
                                | MoveSpecialKind::Instruct
                                | MoveSpecialKind::Transform
                        )
                    {
                        return false;
                    }
                    if self.stall_has_contact_protect
                        && mv.flags & move_flag::CONTACT != 0
                        && mv.flags & move_flag::PROTECTABLE != 0
                    {
                        return false;
                    }
                }
                SlotAction::Pass { .. } => {}
            }
        }
        true
    }

    pub fn max_safe_streak(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
        opp_action: &SideAction,
        self_shift_actions: &[&SideAction],
        max_proof_depth: u16,
    ) -> u8 {
        self.streak_plan(
            ctx,
            state,
            opp_action,
            self_shift_actions,
            max_proof_depth,
            &mut Default::default(),
        )
    }

    pub(crate) fn streak_plan(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
        opp_action: &SideAction,
        self_shift_actions: &[&SideAction],
        max_proof_depth: u16,
        backup: &mut crate::solver::pp_domain::Requirements,
    ) -> u8 {
        let req = (self.max_pp_loss_per_turn as u32 * max_proof_depth as u32 + 1).max(3);
        let mut min_pp: Option<u8> = None;
        let opp = 1 - self.stalling_side as usize;
        for act in opp_action {
            if let SlotAction::Move {
                slot, move_index, ..
            } = act
            {
                if *move_index < 0 {
                    return self.streak;
                }
                let poke_idx = state.sides[opp].active[*slot as usize];
                if poke_idx < 0 {
                    return self.streak;
                }
                let pp = state.sides[opp].pokemon[poke_idx as usize].pp[*move_index as usize];
                min_pp = Some(min_pp.map_or(pp, |m| m.min(pp)));
            }
        }
        let side = self.stalling_side as usize;
        for sa in self_shift_actions {
            for act in sa.iter() {
                if let SlotAction::Move {
                    slot,
                    move_index,
                    mega,
                    ..
                } = act
                {
                    if *move_index < 0 || *mega {
                        return self.streak;
                    }
                    let poke_idx = state.sides[side].active[*slot as usize];
                    if poke_idx < 0 {
                        return self.streak;
                    }
                    let p = &state.sides[side].pokemon[poke_idx as usize];
                    let mvs = &ctx.sides[side].team[poke_idx as usize].moves;
                    let mv = mvs.get(*move_index as usize);
                    if !self.battle_has_move_locker
                        && mv.is_some_and(|m| {
                            m.flags & move_flag::PROTECT != 0
                                || m.special_kind == MoveSpecialKind::Endure
                        })
                    {
                        let safe_backup = mvs.iter().enumerate().position(|(mi, bm)| {
                            mi != *move_index as usize
                                && bm.category != MoveCategory::Status
                                && bm.flags & move_flag::PROTECT == 0
                                && !matches!(
                                    bm.special_kind,
                                    MoveSpecialKind::Endure
                                        | MoveSpecialKind::FakeOut
                                        | MoveSpecialKind::SteelRoller
                                )
                                && p.pp[mi] as u32 >= req
                        });
                        if let Some(mi) = safe_backup {
                            // Record the actual witness for the exemption.
                            let longest = req
                                + u32::from(5u8.saturating_sub(self.streak))
                                    * u32::from(self.max_pp_loss_per_turn);
                            if poke_idx < 3 && u32::from(p.pp[*move_index as usize]) < longest {
                                let k = side * 12 + poke_idx as usize * 4 + mi;
                                backup.req[k] = (req - 1) as u8;
                            }
                            continue;
                        }
                    }
                    let pp = p.pp[*move_index as usize];
                    min_pp = Some(min_pp.map_or(pp, |m| m.min(pp)));
                }
            }
        }
        let Some(min_pp) = min_pp else {
            return self.streak;
        };
        let mut target = self.streak;
        for cand in (self.streak + 1)..=6 {
            let cost = (cand - 1 - self.streak) as u32 * self.max_pp_loss_per_turn as u32;
            if min_pp as u32 >= req + cost {
                target = cand;
            } else {
                break;
            }
        }
        target
    }

    pub fn inspect_outcome(
        &self,
        ctx: &StaticContext,
        out_state: &PersistentState,
    ) -> Option<ProtectOutcomeInspection> {
        if self.equal_tailwind
            && out_state.sides[0].tailwind_turns != out_state.sides[1].tailwind_turns
        {
            return Some(ProtectOutcomeInspection {
                valid: false,
                succ_count: 0,
                succ_mask: 0,
                base_key: None,
            });
        }
        if self.inert_terrain
            && out_state.field.terrain != TerrainId::None
            && out_state.field.terrain != self.orig_terrain
        {
            return Some(ProtectOutcomeInspection {
                valid: false,
                succ_count: 0,
                succ_mask: 0,
                base_key: None,
            });
        }
        let team = &out_state.sides[self.stalling_side as usize].pokemon;
        let mut succ = 0u8;
        let mut succ_mask = 0u8;
        for t in 0..self.stall_slots_count as usize {
            let Some(out_p) = team.get(self.stalling_poke_idxs[t] as usize) else {
                continue;
            };
            if out_p.fainted {
                continue;
            }
            let expected = (self.streaks[t] + 1).min(6);
            if out_p.protect_streak == expected {
                succ += 1;
                succ_mask |= 1 << t;
            } else if out_p.protect_streak > 0 {
                return Some(ProtectOutcomeInspection {
                    valid: false,
                    succ_count: 0,
                    succ_mask: 0,
                    base_key: None,
                });
            }
        }
        let succ_count = if succ == 2 { 2 } else { u8::from(succ == 1) };
        if succ_count == self.stall_slots_count && matches!(out_state.phase, BattlePhase::Turn) {
            return Some(ProtectOutcomeInspection {
                valid: true,
                succ_count,
                succ_mask,
                base_key: Some(canonical_masked_state(
                    ctx,
                    out_state,
                    true,
                    0,
                    self.stall_bits,
                    self.equal_tailwind,
                    self.inert_terrain,
                )),
            });
        }
        Some(ProtectOutcomeInspection {
            valid: true,
            succ_count,
            succ_mask,
            base_key: None,
        })
    }
}
