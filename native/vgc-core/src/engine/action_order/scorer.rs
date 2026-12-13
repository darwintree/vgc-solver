//! Doubles heuristic action ordering, ported from `createDoublesActionScorer`
//! in `src/engine/adapter.ts`.

use crate::context::{
    ability_flag, fnv1a_id, move_flag, AbilitySpec, ItemArchetype, MoveCategory, MoveSpec,
    MoveSpecialKind, MoveTargetType, StaticContext, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::engine::branch::hp_min;
use crate::engine::damage::{
    active_ability_spec_ctx, active_item_spec, active_stats, active_types, apply_boost_to_stat,
    effective_field_weather, effective_speed, is_grounded, is_item_effect_active,
    resolve_move_type, type_effectiveness,
};
use crate::state::{PersistentState, SideAction, SideTurnTransient, SlotAction};

#[derive(Clone, Copy)]
struct MoveEval {
    raw: f64,
    ohko_slot: i32,
    ko0: f64,
    ko1: f64,
}

impl MoveEval {
    const ZERO: Self = Self {
        raw: 0.0,
        ohko_slot: -1,
        ko0: 0.0,
        ko1: 0.0,
    };
}

struct FoeSlot<'a> {
    slot: usize,
    hp: f64,
    speed: i32,
    types: [TypeId; 2],
    grounded: bool,
    def: i64,
    spd: i64,
    ab: &'a AbilitySpec,
    ab_active: bool,
    sash: bool,
}

pub(super) struct Scorer<'a> {
    ctx: &'a StaticContext,
    state: &'a PersistentState,
    side_idx: usize,
    opp_side: usize,
    weather: WeatherId,
    terrain: TerrainId,
    my_fainted: usize,
    alive_foe_count: usize,
    foes: [Option<FoeSlot<'a>>; 2],
}

impl<'a> Scorer<'a> {
    pub(super) fn new(ctx: &'a StaticContext, state: &'a PersistentState, side_idx: usize) -> Self {
        let opp_side = 1 - side_idx;
        let my_side = &state.sides[side_idx];
        let foe_side = &state.sides[opp_side];
        let mut my_fainted = 0;
        for p in &my_side.pokemon {
            if p.fainted {
                my_fainted += 1;
            }
        }
        let mut foes: [Option<FoeSlot<'a>>; 2] = [None, None];
        let mut alive_foe_count = 0;
        for (slot, foe) in foes.iter_mut().enumerate() {
            let idx = foe_side.active[slot];
            if idx < 0 {
                continue;
            }
            let ui = idx as usize;
            let fp = &foe_side.pokemon[ui];
            if fp.fainted || fp.hp == 0 {
                continue;
            }
            let f_sp = &ctx.sides[opp_side].team[ui];
            let f_stats = active_stats(f_sp, fp);
            let f_ab = active_ability_spec_ctx(ctx, f_sp, fp);
            let f_hp = fp.hp.max(1) as f64;
            let sash = fp.hp == f_sp.max_hp
                && is_item_effect_active(state, f_sp, fp)
                && active_item_spec(f_sp, fp).archetype == ItemArchetype::FocusSash;
            *foe = Some(FoeSlot {
                slot,
                hp: f_hp,
                speed: effective_speed(ctx, state, opp_side, ui),
                types: active_types(f_sp, fp, false),
                grounded: is_grounded(f_sp, fp, false, state),
                def: apply_boost_to_stat(f_stats.def, fp.boosts[1]).max(1),
                spd: apply_boost_to_stat(f_stats.spd, fp.boosts[3]).max(1),
                ab: f_ab,
                ab_active: fp.ability_active && !fp.gastro_acid,
                sash,
            });
            alive_foe_count += 1;
        }
        Self {
            ctx,
            state,
            side_idx,
            opp_side,
            weather: effective_field_weather(ctx, state),
            terrain: state.field.terrain,
            my_fainted,
            alive_foe_count,
            foes,
        }
    }

    fn eval_move(&self, act: &SlotAction) -> MoveEval {
        let SlotAction::Move {
            slot,
            move_index,
            mega,
            target_side,
            target_slot,
        } = *act
        else {
            return MoveEval::ZERO;
        };
        let my_side = &self.state.sides[self.side_idx];
        let poke_idx = my_side.active[slot as usize];
        if poke_idx < 0 {
            return MoveEval::ZERO;
        }
        let poke = &my_side.pokemon[poke_idx as usize];
        let sp = &self.ctx.sides[self.side_idx].team[poke_idx as usize];
        if move_index < 0 {
            return MoveEval {
                raw: 150.0,
                ..MoveEval::ZERO
            };
        }
        let Some(mv) = sp.moves.get(move_index as usize) else {
            return MoveEval::ZERO;
        };
        if target_side == Some(self.side_idx as u8)
            && target_slot != Some(slot)
            && mv.category != MoveCategory::Status
            && mv.special_kind != MoveSpecialKind::PollenPuff
        {
            return MoveEval {
                raw: 1000.0,
                ..MoveEval::ZERO
            };
        }
        if mv.special_kind == MoveSpecialKind::FakeOut && poke.active_turns > 0 {
            return MoveEval {
                raw: 450.0,
                ..MoveEval::ZERO
            };
        }
        if matches!(
            mv.special_kind,
            MoveSpecialKind::Protect
                | MoveSpecialKind::SpikyShield
                | MoveSpecialKind::KingsShield
                | MoveSpecialKind::BanefulBunker
                | MoveSpecialKind::Endure
                | MoveSpecialKind::WideGuard
                | MoveSpecialKind::QuickGuard
        ) {
            return MoveEval {
                raw: 180.0 + f64::from(poke.protect_streak) * 80.0,
                ..MoveEval::ZERO
            };
        }
        if mv.category == MoveCategory::Status {
            let mut s = 110.0;
            let roomy = mv.special_kind == MoveSpecialKind::TrickRoom
                && self.state.field.trick_room_turns > 0;
            let tailwindy =
                mv.special_kind == MoveSpecialKind::Tailwind && my_side.tailwind_turns > 0;
            if roomy || tailwindy {
                s = 350.0;
            } else if mv.special_kind == MoveSpecialKind::Redirect {
                s = 95.0;
            } else if mv.special_kind == MoveSpecialKind::HelpingHand {
                s = 105.0;
            }
            return MoveEval {
                raw: s - if mega { 6.0 } else { 0.0 },
                ..MoveEval::ZERO
            };
        }
        self.eval_offensive(mv, poke_idx as usize, poke, mega, target_side, target_slot)
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_offensive(
        &self,
        mv: &MoveSpec,
        poke_idx: usize,
        poke: &crate::state::PokemonState,
        mega: bool,
        target_side: Option<u8>,
        target_slot: Option<u8>,
    ) -> MoveEval {
        let sp = &self.ctx.sides[self.side_idx].team[poke_idx];
        let my_side = &self.state.sides[self.side_idx];
        let use_mega = mega && sp.mega_forme.is_some() && !poke.mega_evolved && !my_side.mega_used;
        let mega_forme = sp.mega_forme.as_ref();
        let stats = if use_mega {
            mega_forme
                .map(|m| m.stats)
                .unwrap_or_else(|| active_stats(sp, poke))
        } else {
            active_stats(sp, poke)
        };
        let atk_ab = if use_mega {
            mega_forme
                .map(|m| &m.ability_spec)
                .unwrap_or(&sp.ability_spec)
        } else {
            active_ability_spec_ctx(self.ctx, sp, poke)
        };
        let ab_active = use_mega || (poke.ability_active && !poke.gastro_acid);
        let atk_types = if use_mega {
            mega_forme
                .map(|m| m.types)
                .unwrap_or_else(|| active_types(sp, poke, false))
        } else {
            active_types(sp, poke, false)
        };
        let atk_item = if is_item_effect_active(self.state, sp, poke) {
            Some(active_item_spec(sp, poke))
        } else {
            None
        };
        let my_speed = effective_speed(self.ctx, self.state, self.side_idx, poke_idx);
        let my_grounded = is_grounded(sp, poke, false, self.state);
        let trans = [SideTurnTransient::default(); 2];
        let (move_type, ate_boosted) =
            resolve_move_type(self.ctx, self.state, &trans, self.side_idx, poke_idx, mv);

        let mut prio = mv.priority;
        if ab_active
            && atk_ab.has_flag(ability_flag::GALE_WINGS)
            && mv.move_type == TypeId::Flying
            && hp_min(poke) == sp.max_hp
        {
            prio = prio.saturating_add(1);
        }
        if mv.special_kind == MoveSpecialKind::GrassyGlide
            && self.terrain == TerrainId::Grassy
            && my_grounded
        {
            prio = prio.saturating_add(1);
        }

        let mut bp = if mv.base_power == 0 {
            60.0
        } else {
            f64::from(mv.base_power)
        };
        if mv.special_kind == MoveSpecialKind::LastRespects {
            bp = 50.0 + 50.0 * self.my_fainted as f64;
        } else if (mv.special_kind == MoveSpecialKind::WeatherBall
            && self.weather != WeatherId::None)
            || (mv.special_kind == MoveSpecialKind::TerrainPulse
                && self.terrain != TerrainId::None
                && my_grounded)
        {
            bp = 100.0;
        } else if mv.id_hash == fnv1a_id(b"lowkick") || mv.id_hash == fnv1a_id(b"grassknot") {
            bp = 80.0;
        } else if mv.special_kind == MoveSpecialKind::ElectroShot
            && self.weather != WeatherId::Rain
            && poke.charging_move_idx < 0
        {
            bp *= 0.45;
        }
        if mv.multihit_min > 0 {
            bp *= if mv.multihit_max != mv.multihit_min {
                3.1
            } else {
                f64::from(mv.multihit_min)
            };
        }
        if ate_boosted {
            bp *= 1.2;
        }
        if ab_active && atk_ab.has_flag(ability_flag::TECHNICIAN) && bp <= 60.0 {
            bp *= 1.5;
        }
        if ab_active
            && atk_ab.has_flag(ability_flag::TOUGH_CLAWS)
            && (mv.flags & move_flag::CONTACT) != 0
        {
            bp *= 1.3;
        }
        if ab_active && atk_ab.has_flag(ability_flag::SHEER_FORCE) && !mv.secondaries.is_empty() {
            bp *= 1.3;
        }

        let is_phys = mv.category == MoveCategory::Physical;
        let mut off_stat = apply_boost_to_stat(
            if is_phys { stats.atk } else { stats.spa },
            poke.boosts[if is_phys { 0 } else { 2 }],
        )
        .max(1);
        if is_phys
            && poke.status == StatusId::Brn
            && !(ab_active && atk_ab.has_flag(ability_flag::GUTS))
        {
            off_stat = off_stat * 5 / 10;
        }
        if is_phys && ab_active && atk_ab.has_flag(ability_flag::HUGE_POWER) {
            off_stat *= 2;
        }
        let stab = if atk_types.contains(&move_type) {
            if ab_active && atk_ab.has_flag(ability_flag::ADAPTABILITY) {
                2.0
            } else {
                1.5
            }
        } else {
            1.0
        };
        let mut mod_ = stab;
        if let Some(item) = atk_item {
            if item.archetype == ItemArchetype::LifeOrb {
                mod_ *= 1.3;
            } else if (item.archetype == ItemArchetype::ChoiceBand && is_phys)
                || (item.archetype == ItemArchetype::ChoiceSpecs && !is_phys)
            {
                mod_ *= 1.5;
            } else if item.archetype == ItemArchetype::TypeBoost && item.affected_type == move_type
            {
                mod_ *= 1.2;
            } else if (item.archetype == ItemArchetype::MuscleBand && is_phys)
                || (item.archetype == ItemArchetype::WiseGlasses && !is_phys)
            {
                mod_ *= 1.1;
            }
        }
        match self.weather {
            WeatherId::Rain => {
                if move_type == TypeId::Water {
                    mod_ *= 1.5;
                } else if move_type == TypeId::Fire {
                    mod_ *= 0.5;
                }
            }
            WeatherId::Sun => {
                if move_type == TypeId::Fire {
                    mod_ *= 1.5;
                } else if move_type == TypeId::Water {
                    mod_ *= 0.5;
                }
            }
            _ => {}
        }
        if my_grounded {
            let terrain_boost = (self.terrain == TerrainId::Grassy && move_type == TypeId::Grass)
                || (self.terrain == TerrainId::Electric && move_type == TypeId::Electric)
                || (self.terrain == TerrainId::Psychic && move_type == TypeId::Psychic);
            if terrain_boost {
                mod_ *= 1.3;
            }
        }

        let is_spread = matches!(
            mv.target,
            MoveTargetType::AllAdjacentFoes | MoveTargetType::AllAdjacent
        );
        let spread_mod = if is_spread && self.alive_foe_count > 1 {
            0.75
        } else {
            1.0
        };
        let mut targets: [Option<usize>; 2] = [None, None];
        let mut target_count = 0;
        if is_spread {
            for (tsl, foe) in self.foes.iter().enumerate() {
                if foe.is_some() {
                    targets[target_count] = Some(tsl);
                    target_count += 1;
                }
            }
        } else {
            let explicit = if target_side == Some(self.opp_side as u8) {
                target_slot
                    .map(|tsl| tsl as usize)
                    .filter(|tsl| self.foes.get(*tsl).is_some_and(Option::is_some))
            } else {
                None
            };
            if let Some(tsl) = explicit.or_else(|| self.foes.iter().position(Option::is_some)) {
                targets[0] = Some(tsl);
                target_count = 1;
            }
        }
        if target_count == 0 {
            return MoveEval {
                raw: 260.0,
                ..MoveEval::ZERO
            };
        }

        let scrappy = ab_active && atk_ab.has_flag(ability_flag::SCRAPPY);
        let no_guard = ab_active && atk_ab.has_flag(ability_flag::NO_GUARD);
        let is_sucker = mv.flags & move_flag::SUCKER_PUNCH != 0;
        let mut total_benefit = 0.0;
        let mut ohko_slot = -1i32;
        let mut ko0 = 0.0f64;
        let mut ko1 = 0.0f64;
        for &target in targets.iter().take(target_count) {
            let Some(ti) = target else { continue };
            let Some(f) = self.foes[ti].as_ref() else {
                continue;
            };
            if prio > 0 && self.terrain == TerrainId::Psychic && f.grounded {
                continue;
            }
            if f.ab_active && !(ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER)) {
                if f.ab.immune_type == move_type {
                    continue;
                }
                if move_type == TypeId::Ground && f.ab.has_flag(ability_flag::EELEVATE) {
                    continue;
                }
                if move_type == TypeId::Fire && f.ab.has_flag(ability_flag::FLASH_FIRE) {
                    continue;
                }
                if move_type == TypeId::Water && f.ab.has_flag(ability_flag::DRY_SKIN) {
                    continue;
                }
                if mv.flags & move_flag::SOUND != 0 && f.ab.has_flag(ability_flag::SOUNDPROOF) {
                    continue;
                }
                if mv.flags & move_flag::BULLET != 0 && f.ab.has_flag(ability_flag::BULLETPROOF) {
                    continue;
                }
            }
            let (immune, eff_mod) =
                type_effectiveness(self.ctx, move_type, f.types, scrappy, mv.special_kind);
            if immune {
                continue;
            }
            let type_mult = if eff_mod >= 0 {
                (1i64 << eff_mod) as f64
            } else {
                1.0 / (1i64 << -eff_mod) as f64
            };
            let def_stat = if is_phys { f.def } else { f.spd };
            let raw_dmg = (((22.0 * bp * off_stat as f64) / def_stat as f64) / 50.0 + 2.0)
                * mod_
                * spread_mod
                * type_mult;
            let acc = if no_guard
                || (f.ab_active && f.ab.has_flag(ability_flag::NO_GUARD))
                || mv.accuracy == 0
            {
                1.0
            } else {
                (f64::from(mv.accuracy) / 100.0).min(1.0)
            };
            let ko_frac = (raw_dmg / f.hp).min(1.2);
            let likely_ohko = raw_dmg >= f.hp * 0.95 && !f.sash;
            let outspeeds = prio > 0 || my_speed > f.speed;
            let mut val = ko_frac * 90.0 * acc;
            if likely_ohko {
                val += 60.0 * acc;
                if outspeeds {
                    val += 25.0 * acc;
                }
                if acc >= 0.999 {
                    val += 22.0;
                }
                let reliable_ko = if is_sucker { acc * 0.5 } else { acc };
                if f.slot == 0 {
                    ko0 = ko0.max(reliable_ko);
                } else if f.slot == 1 {
                    ko1 = ko1.max(reliable_ko);
                }
                if !is_spread
                    && !is_sucker
                    && acc >= 0.95
                    && raw_dmg >= f.hp * 1.08
                    && ohko_slot < 0
                {
                    ohko_slot = f.slot as i32;
                }
            } else if outspeeds {
                val += 10.0 * acc;
            }
            if mv.special_kind == MoveSpecialKind::FakeOut {
                val += 40.0;
            }
            if is_sucker {
                val -= 34.0;
            }
            total_benefit += val;
        }

        if total_benefit <= 0.0 {
            return MoveEval {
                raw: 360.0,
                ..MoveEval::ZERO
            };
        }
        MoveEval {
            raw: -total_benefit - if mega { 6.0 } else { 0.0 } - if prio > 0 { 4.0 } else { 0.0 },
            ohko_slot,
            ko0,
            ko1,
        }
    }

    pub(super) fn score(&self, side_action: &SideAction) -> f64 {
        let mut raw = 0.0;
        let mut first_ohko_slot = -1i32;
        let mut first_target_slot = -1i32;
        let mut cov0 = 0.0f64;
        let mut cov1 = 0.0f64;
        for (i, act) in side_action.iter().enumerate() {
            match act {
                SlotAction::Pass { .. } => {
                    raw += 300.0;
                    continue;
                }
                SlotAction::Switch { .. } => {
                    raw += 240.0;
                    continue;
                }
                SlotAction::Move { .. } => {}
            }
            let res = self.eval_move(act);
            raw += res.raw;
            cov0 = 1.0 - (1.0 - cov0) * (1.0 - res.ko0);
            cov1 = 1.0 - (1.0 - cov1) * (1.0 - res.ko1);
            let (target_side, target_slot) = match *act {
                SlotAction::Move {
                    target_side,
                    target_slot,
                    ..
                } => (target_side, target_slot),
                _ => (None, None),
            };
            let t_slot = if target_side == Some(self.opp_side as u8) {
                target_slot.map(i32::from).unwrap_or(-1)
            } else {
                -1
            };
            if i == 0 {
                first_ohko_slot = res.ohko_slot;
                first_target_slot = t_slot;
            } else if self.alive_foe_count > 1
                && t_slot >= 0
                && t_slot == first_target_slot
                && (first_ohko_slot == t_slot || res.ohko_slot == t_slot)
            {
                raw += 65.0;
            }
        }
        if self.alive_foe_count > 1 {
            raw -= 90.0 * (cov0 * cov1) + 25.0 * (cov0 + cov1);
        }
        // TS sorts ascending on this score (negative = better); return goodness so the
        // caller can use a plain descending sort.
        -raw
    }
}
