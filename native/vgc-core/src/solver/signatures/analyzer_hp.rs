//! HP-monotonicity classification helpers (mirrors `classifyPokeHp`).

use crate::context::{
    ability_flag, move_flag, AbilitySpec, MoveCategory, MoveSpecialKind, StaticContext,
    StaticPokemonData, TerrainId, TypeId,
};
use crate::engine::damage::{active_ability_spec_ctx, active_item_spec, is_item_effect_active};
use crate::state::PersistentState;

use super::analyzer::{
    ability_flag_set, count_alive_and_bench, AxisMonoMode, MonotoneAnalyzer, MoveFlags,
};

impl MonotoneAnalyzer {
    fn mon_available_move_flags(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
        side_idx: usize,
        poke_idx: usize,
        side_alive_bench: u8,
    ) -> MoveFlags {
        let base = self.info[side_idx][poke_idx];
        let p = &state.sides[side_idx].pokemon[poke_idx];
        let sp = &ctx.sides[side_idx].team[poke_idx];
        let permanent_choice_lock = !self.battle_has_choice_unlocker
            && state.field.magic_room_turns == 0
            && side_alive_bench == 0
            && p.choice_locked_move_idx >= 0
            && (p.choice_locked_move_idx as usize) < sp.moves.len()
            && is_item_effect_active(state, sp, p);
        let mut any_zero_pp = false;
        if !permanent_choice_lock && !self.battle_has_pp_restorer {
            for mi in 0..sp.moves.len().min(4) {
                if p.pp[mi] == 0 {
                    any_zero_pp = true;
                    break;
                }
            }
        }
        if !permanent_choice_lock && !any_zero_pp {
            return MoveFlags {
                unsafe_self_move: base.unsafe_self_move,
                has_unsafe_target: base.has_unsafe_target,
                has_drain: base.has_drain,
                has_recoil_move: base.has_recoil_move,
                has_all_adjacent_damage: base.has_all_adjacent_damage,
                has_move_ko_bonus: base.has_move_ko_bonus,
            };
        }
        let start = if permanent_choice_lock {
            p.choice_locked_move_idx as usize
        } else {
            0
        };
        let end = if permanent_choice_lock {
            start + 1
        } else {
            sp.moves.len()
        };
        let mut out = MoveFlags::default();
        for mi in start..end.min(sp.moves.len()) {
            if !self.battle_has_pp_restorer && p.pp.get(mi).copied().unwrap_or(0) == 0 {
                continue;
            }
            let m = &sp.moves[mi];
            if m.opt_hp_monotone == 1 {
                out.unsafe_self_move = true;
            }
            if m.opt_hp_monotone == 2 {
                out.has_unsafe_target = true;
            }
            if m.opt_flags & (1 << 0) != 0 {
                out.has_drain = true;
            }
            if m.recoil_den != 0 {
                out.has_recoil_move = true;
            }
            if m.target == crate::context::MoveTargetType::AllAdjacent
                && m.category != MoveCategory::Status
            {
                out.has_all_adjacent_damage = true;
            }
            if matches!(
                m.special_kind,
                MoveSpecialKind::LastRespects | MoveSpecialKind::FellStinger
            ) {
                out.has_move_ko_bonus = true;
            }
        }
        out
    }

    fn can_mon_heal_now(&self, state: &PersistentState, s: usize, poke_idx: usize) -> bool {
        let side = &state.sides[s];
        let p = &side.pokemon[poke_idx];
        let opp = 1 - s;
        if self.info[s][poke_idx].can_heal_self
            || state.field.terrain == TerrainId::Grassy
            || p.aqua_ring
            || p.ingrain
        {
            return true;
        }
        if let Some(slot) = side
            .active
            .iter()
            .take((side.active_len as usize).min(2))
            .position(|&x| x == poke_idx as i8)
        {
            if side.wish_turns[slot] > 0 {
                return true;
            }
        }
        for (j, fp) in state.sides[opp].pokemon.iter().enumerate() {
            if fp.fainted {
                continue;
            }
            if fp.leech_seed_slot >= 0 {
                return true;
            }
            if self.info[opp][j].can_heal_other || self.info[opp][j].sets_grassy {
                return true;
            }
        }
        for (j, jp) in side.pokemon.iter().enumerate() {
            if j == poke_idx || jp.fainted {
                continue;
            }
            if self.info[s][j].can_heal_other || self.info[s][j].sets_grassy {
                return true;
            }
        }
        false
    }

    fn any_other_alive_can_deal_fairy_damage(
        &self,
        state: &PersistentState,
        s: usize,
        poke_idx: usize,
    ) -> bool {
        for os in 0..2 {
            for (oj, op) in state.sides[os].pokemon.iter().enumerate() {
                if (os == s && oj == poke_idx) || op.fainted {
                    continue;
                }
                if self.info[os][oj].can_deal_fairy_damage {
                    return true;
                }
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn ability_still_has_threshold(
        &self,
        state: &PersistentState,
        s: usize,
        poke_idx: usize,
        mon: &StaticPokemonData,
        ab: &AbilitySpec,
        hp: u16,
        alive_bench: u8,
    ) -> bool {
        let needs_heal = |this: &Self| !this.can_mon_heal_now(state, s, poke_idx);
        match ab.opt_hp_threshold {
            0 => false,
            3 => alive_bench > 0,
            1 => {
                ab.pinch_type != TypeId::None
                    && side_has_move_of_type_or_dynamic(mon, ab.pinch_type, ab)
                    && !(hp <= mon.max_hp / 3 && needs_heal(self))
            }
            2 => !(hp <= mon.max_hp / 2 && needs_heal(self)),
            4 => !(hp < mon.max_hp && needs_heal(self)),
            5 => true,
            _ => false,
        }
    }
}

fn check_ability_1v1(
    mon: &StaticPokemonData,
    ab: &AbilitySpec,
    hp: u16,
    can_heal_now: bool,
) -> bool {
    match ab.opt_hp_threshold {
        0 | 3 => true,
        1 => {
            ab.pinch_type == TypeId::None
                || !side_has_move_of_type_or_dynamic(mon, ab.pinch_type, ab)
                || (hp <= mon.max_hp / 3 && !can_heal_now)
        }
        2 => hp <= mon.max_hp / 2 && !can_heal_now,
        4 => hp < mon.max_hp && !can_heal_now,
        5 => false,
        _ => true,
    }
}

fn side_has_move_of_type_or_dynamic(
    mon: &StaticPokemonData,
    target_type: TypeId,
    ab: &AbilitySpec,
) -> bool {
    for m in &mon.moves {
        if m.category == MoveCategory::Status {
            continue;
        }
        if m.move_type == target_type || m.opt_flags & (1 << 5) != 0 {
            return true;
        }
        if ability_flag_set(ab, ability_flag::LIQUID_VOICE)
            && target_type == TypeId::Water
            && m.flags & move_flag::SOUND != 0
        {
            return true;
        }
        if ab.ate_type == target_type && m.move_type == TypeId::Normal {
            return true;
        }
    }
    false
}

impl MonotoneAnalyzer {
    pub(super) fn classify_1v1(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
        s: usize,
        hp: u16,
    ) -> AxisMonoMode {
        if !self.static_axis_allowed[s] {
            return AxisMonoMode::Opaque;
        }
        let side = &state.sides[s];
        let Some(p) = side.pokemon.first() else {
            return AxisMonoMode::Opaque;
        };
        if p.fainted || hp == 0 {
            return AxisMonoMode::Opaque;
        }
        let mon = &ctx.sides[s].team[0];
        if p.item_active && active_item_spec(mon, p).opt_flags & 1 != 0 {
            return AxisMonoMode::Opaque;
        }
        if p.cudchew_berry_hash != 0 {
            return AxisMonoMode::Opaque;
        }
        let opp_leeched = state.sides[1 - s]
            .pokemon
            .first()
            .is_some_and(|q| q.leech_seed_slot >= 0);
        let can_heal = self.can_heal_without_berry[s]
            || state.field.terrain == TerrainId::Grassy
            || p.aqua_ring
            || p.ingrain
            || side.wish_turns[0] > 0
            || opp_leeched;
        if p.ability_active && !p.gastro_acid {
            let ab = active_ability_spec_ctx(ctx, mon, p);
            if !check_ability_1v1(mon, ab, hp, can_heal) {
                return AxisMonoMode::Opaque;
            }
        }
        if !side.mega_used {
            if let Some(mf) = &mon.mega_forme {
                if !check_ability_1v1(mon, &mf.ability_spec, hp, can_heal) {
                    return AxisMonoMode::Opaque;
                }
            }
        }
        AxisMonoMode::Unconditional
    }

    pub(super) fn classify_general(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
        s: usize,
        poke_idx: usize,
        hp: u16,
    ) -> AxisMonoMode {
        let side = &state.sides[s];
        let Some(p) = side.pokemon.get(poke_idx) else {
            return AxisMonoMode::Opaque;
        };
        if p.fainted || hp == 0 {
            return AxisMonoMode::Opaque;
        }
        let (my_alive, alive_bench) = count_alive_and_bench(state, s);
        let my_info = &self.info[s][poke_idx];
        if my_info.unsafe_self_ability {
            return AxisMonoMode::Opaque;
        }
        if my_info.unsafe_self_move
            && self
                .mon_available_move_flags(ctx, state, s, poke_idx, alive_bench)
                .unsafe_self_move
        {
            return AxisMonoMode::Opaque;
        }
        let mon = &ctx.sides[s].team[poke_idx];
        if p.item_active && active_item_spec(mon, p).opt_flags & 1 != 0 {
            return AxisMonoMode::Opaque;
        }
        if p.cudchew_berry_hash != 0 {
            return AxisMonoMode::Opaque;
        }
        if p.ability_active && !p.gastro_acid {
            let ab = active_ability_spec_ctx(ctx, mon, p);
            if self.ability_still_has_threshold(state, s, poke_idx, mon, ab, hp, alive_bench) {
                return AxisMonoMode::Opaque;
            }
        }
        if !side.mega_used {
            if let Some(mf) = &mon.mega_forme {
                if self.ability_still_has_threshold(
                    state,
                    s,
                    poke_idx,
                    mon,
                    &mf.ability_spec,
                    hp,
                    alive_bench,
                ) {
                    return AxisMonoMode::Opaque;
                }
            }
        }

        let fairy_aura_blocks = my_alive > 1
            && my_info.has_fairy_aura
            && self.any_other_alive_can_deal_fairy_damage(state, s, poke_idx);
        let mut blocked_non_drain = alive_bench > 0 || fairy_aura_blocks;
        let mut blocked_by_ally_all_adjacent = false;
        if my_alive > 1 {
            for (j, q) in side.pokemon.iter().enumerate() {
                if j == poke_idx || q.fainted {
                    continue;
                }
                let ally = &self.info[s][j];
                if ally.has_ability_ko_bonus {
                    blocked_non_drain = true;
                }
                if ally.has_all_adjacent_damage || ally.has_move_ko_bonus || ally.has_unsafe_target
                {
                    let af = self.mon_available_move_flags(ctx, state, s, j, alive_bench);
                    if af.has_unsafe_target {
                        return AxisMonoMode::Opaque;
                    }
                    if af.has_move_ko_bonus {
                        blocked_non_drain = true;
                    }
                    if af.has_all_adjacent_damage {
                        blocked_by_ally_all_adjacent = true;
                    }
                }
            }
        }

        let mut blocked_by_foe_drain = false;
        let opp = 1 - s;
        let opp_side = &state.sides[opp];
        let (_, opp_bench) = count_alive_and_bench(state, opp);
        for (j, fp) in opp_side.pokemon.iter().enumerate() {
            if fp.fainted {
                continue;
            }
            let foe_info = &self.info[opp][j];
            if foe_info.breaks_foe_hp_mono {
                return AxisMonoMode::Opaque;
            }
            let need_move_check = foe_info.has_unsafe_target
                || (foe_info.has_drain
                    && (my_alive > 1
                        || my_info.damages_attacker_on_hit
                        || foe_info.has_self_recoil_item))
                || (my_alive > 1 && foe_info.has_recoil_move);
            if !need_move_check {
                continue;
            }
            let ff = self.mon_available_move_flags(ctx, state, opp, j, opp_bench);
            if ff.has_unsafe_target {
                return AxisMonoMode::Opaque;
            }
            if ff.has_drain
                && (my_alive > 1
                    || my_info.damages_attacker_on_hit
                    || foe_info.has_self_recoil_item)
            {
                blocked_by_foe_drain = true;
            }
            if my_alive > 1 && ff.has_recoil_move {
                let foe_mon = &ctx.sides[opp].team[j];
                let threshold_berry =
                    fp.item_active && active_item_spec(foe_mon, fp).opt_flags & 1 != 0;
                if threshold_berry
                    || fp.cudchew_berry_hash != 0
                    || ff.unsafe_self_move
                    || foe_info.unsafe_self_ability
                {
                    blocked_non_drain = true;
                } else if foe_info.has_static_threshold_ability {
                    let f_hp = fp
                        .hp_dist
                        .as_ref()
                        .and_then(|d| d.last())
                        .map_or(fp.hp, |e| e.hp);
                    let mut blocked = false;
                    if fp.ability_active && !fp.gastro_acid {
                        let ab = active_ability_spec_ctx(ctx, foe_mon, fp);
                        blocked = self.ability_still_has_threshold(
                            state, opp, j, foe_mon, ab, f_hp, opp_bench,
                        );
                    }
                    if !blocked && !opp_side.mega_used {
                        if let Some(mf) = &foe_mon.mega_forme {
                            blocked = self.ability_still_has_threshold(
                                state,
                                opp,
                                j,
                                foe_mon,
                                &mf.ability_spec,
                                f_hp,
                                opp_bench,
                            );
                        }
                    }
                    if blocked {
                        blocked_non_drain = true;
                    }
                }
            }
        }

        if !blocked_non_drain && !blocked_by_foe_drain && !blocked_by_ally_all_adjacent {
            AxisMonoMode::Unconditional
        } else if !blocked_non_drain && !blocked_by_ally_all_adjacent {
            AxisMonoMode::NoDrainOpp
        } else if !blocked_non_drain && !blocked_by_foe_drain {
            AxisMonoMode::NoAllAdjSelf
        } else {
            AxisMonoMode::SurviveSelf
        }
    }
}
