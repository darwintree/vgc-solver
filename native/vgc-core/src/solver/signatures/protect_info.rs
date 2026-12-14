//! Protect-streak contraction info mirroring `protectContractionInfo` in
//! `src/engine/adapter.ts`.

use smallvec::SmallVec;

use crate::context::{fnv1a_id, move_flag, MoveSpecialKind, StaticContext, StatusId, TerrainId};
use crate::state::{BattlePhase, PersistentState};

use super::analyzer::MonotoneAnalyzer;
use super::keys::canonical_masked_state;
use super::terrain_inert::{alive_bench, is_terrain_inert};

#[derive(Debug, Clone)]
pub struct ProtectContractionInfo {
    pub stalling_side: u8,
    pub stall_slots_count: u8,
    pub streak: u8,
    pub streaks: [u8; 2],
    pub stalling_slots: [u8; 2],
    pub stalling_poke_idxs: [u8; 2],
    pub stall_bits: u16,
    pub base_key: PersistentState,
    pub equal_tailwind: bool,
    pub inert_terrain: bool,
    pub orig_terrain: TerrainId,
    pub battle_has_move_locker: bool,
    pub stall_has_contact_protect: bool,
    pub max_pp_loss_per_turn: u8,
    pub(crate) move_loss: [u8; 2],
}

#[derive(Debug, Clone)]
pub struct ProtectOutcomeInspection {
    pub valid: bool,
    pub succ_count: u8,
    pub succ_mask: u8,
    pub base_key: Option<PersistentState>,
}

pub fn protect_contraction_info(
    ctx: &StaticContext,
    analyzer: &MonotoneAnalyzer,
    state: &PersistentState,
) -> Option<ProtectContractionInfo> {
    if !analyzer.can_use_pp_template_cache || !matches!(state.phase, BattlePhase::Turn) {
        return None;
    }
    let f = state.field;
    if f.weather_turns > 0
        || f.trick_room_turns > 0
        || f.gravity_turns > 0
        || f.magic_room_turns > 0
        || f.wonder_room_turns > 0
        || f.fairy_lock_turns > 0
    {
        return None;
    }
    let inert_terrain = f.terrain_turns > 0;
    if inert_terrain && !is_terrain_inert(ctx, state) {
        return None;
    }
    let tw0 = state.sides[0].tailwind_turns;
    let tw1 = state.sides[1].tailwind_turns;
    if tw0 != tw1 {
        return None;
    }
    let equal_tailwind = tw0 > 0;
    for s in 0..2 {
        let sd = &state.sides[s];
        if sd.reflect_turns > 0
            || sd.light_screen_turns > 0
            || sd.aurora_veil_turns > 0
            || sd.safeguard_turns > 0
        {
            return None;
        }
        if sd.wish_turns.iter().any(|&t| t > 0) {
            return None;
        }
        if sd.future_moves.iter().any(|m| m.is_some()) {
            return None;
        }
    }
    if analyzer.battle_has_mid_turn_switch
        && (alive_bench(state, 0) > 0 || alive_bench(state, 1) > 0)
    {
        return None;
    }

    let mut stalling_side: i16 = -1;
    let mut slots: SmallVec<[u8; 2]> = SmallVec::new();
    let mut poke_idxs: SmallVec<[u8; 2]> = SmallVec::new();
    let mut streaks: SmallVec<[u8; 2]> = SmallVec::new();
    for s in 0..2 {
        let side = &state.sides[s];
        for sl in 0..(side.active_len as usize).min(2) {
            let idx = side.active[sl];
            if idx < 0 {
                continue;
            }
            let idx = idx as usize;
            let p = &side.pokemon[idx];
            if p.fainted {
                continue;
            }
            let fake_out = analyzer
                .mon_has_fake_out
                .get(s)
                .and_then(|v| v.get(idx))
                .copied()
                .unwrap_or(false);
            if p.hp_dist.is_some() || (p.active_turns == 0 && fake_out) {
                return None;
            }
            if p.protect_streak > 0 {
                if stalling_side != -1 && stalling_side != s as i16 {
                    return None;
                }
                stalling_side = s as i16;
                slots.push(sl as u8);
                poke_idxs.push(idx as u8);
                streaks.push(p.protect_streak);
            }
        }
    }
    if stalling_side == -1 || slots.is_empty() || slots.len() > 2 {
        return None;
    }
    let streak = if streaks.len() == 2 {
        streaks[0].min(streaks[1])
    } else {
        streaks[0]
    };
    let max_streak = if streaks.len() == 2 {
        streaks[0].max(streaks[1])
    } else {
        streaks[0]
    };
    if !(1..6).contains(&streak) || max_streak > 6 {
        return None;
    }
    let stall_slots_count = slots.len() as u8;

    for &idx in &poke_idxs {
        let p = &state.sides[stalling_side as usize].pokemon[idx as usize];
        if p.status != StatusId::None
            || p.confusion_turns > 0
            || p.attract_side >= 0
            || p.encore_move_idx >= 0
        {
            return None;
        }
    }

    let mut battle_has_move_locker = false;
    for s in 0..2 {
        let side = &state.sides[s];
        let team = &ctx.sides[s].team;
        for (i, p) in side.pokemon.iter().enumerate() {
            if p.fainted {
                continue;
            }
            let sp = &team[i];
            if s == stalling_side as usize
                && (p.choice_locked_move_idx >= 0
                    || p.disabled_move_idx >= 0
                    || p.tormented
                    || p.taunt_turns > 0
                    || p.throat_chop_turns > 0)
            {
                battle_has_move_locker = true;
            }
            if equal_tailwind {
                if sp.stats.spe > 340 {
                    return None;
                }
                if !side.mega_used && sp.mega_forme.as_ref().is_some_and(|m| m.stats.spe > 340) {
                    return None;
                }
                for af in &sp.alt_formes {
                    if af.stats.spe > 340 {
                        return None;
                    }
                }
            }
            for mv in &sp.moves {
                let sk = mv.special_kind;
                if sk == MoveSpecialKind::RevivalBlessing {
                    return None;
                }
                if s == stalling_side as usize && sk == MoveSpecialKind::Encore {
                    return None;
                }
                if matches!(
                    sk,
                    MoveSpecialKind::Encore
                        | MoveSpecialKind::Disable
                        | MoveSpecialKind::Torment
                        | MoveSpecialKind::Imprison
                        | MoveSpecialKind::ThroatChop
                        | MoveSpecialKind::Gravity
                ) {
                    battle_has_move_locker = true;
                }
                if equal_tailwind {
                    if matches!(sk, MoveSpecialKind::GyroBall | MoveSpecialKind::ElectroBall) {
                        return None;
                    }
                    if sk == MoveSpecialKind::TrickRoom && !ctx.ruleset.trick_room_negates_speed {
                        return None;
                    }
                    if s == stalling_side as usize
                        && matches!(
                            sk,
                            MoveSpecialKind::Tailwind
                                | MoveSpecialKind::SleepTalk
                                | MoveSpecialKind::Copycat
                                | MoveSpecialKind::Instruct
                                | MoveSpecialKind::Transform
                        )
                    {
                        return None;
                    }
                }
            }
        }
    }

    let mut stall_bits = 0u16;
    for &idx in &poke_idxs {
        stall_bits |= 1u16 << (stalling_side as usize * 6 + idx as usize);
    }
    let base_key = canonical_masked_state(
        ctx,
        state,
        true,
        0,
        stall_bits,
        equal_tailwind,
        inert_terrain,
    );
    let mut stall_has_contact_protect = false;
    for &idx in &poke_idxs {
        for mv in &ctx.sides[stalling_side as usize].team[idx as usize].moves {
            if mv.flags & move_flag::PROTECT != 0
                && mv.id_hash != fnv1a_id(b"protect")
                && mv.id_hash != fnv1a_id(b"detect")
            {
                stall_has_contact_protect = true;
            }
        }
    }

    let mut streaks_arr = [0u8; 2];
    let mut slots_arr = [0u8; 2];
    let mut idxs_arr = [0u8; 2];
    for i in 0..streaks.len() {
        streaks_arr[i] = streaks[i];
        slots_arr[i] = slots[i];
        idxs_arr[i] = poke_idxs[i];
    }

    Some(ProtectContractionInfo {
        stalling_side: stalling_side as u8,
        stall_slots_count,
        streak,
        streaks: streaks_arr,
        stalling_slots: slots_arr,
        stalling_poke_idxs: idxs_arr,
        stall_bits,
        base_key,
        equal_tailwind,
        inert_terrain,
        orig_terrain: f.terrain,
        battle_has_move_locker,
        stall_has_contact_protect,
        max_pp_loss_per_turn: analyzer.max_pp_loss_per_turn,
        move_loss: analyzer.move_loss,
    })
}
