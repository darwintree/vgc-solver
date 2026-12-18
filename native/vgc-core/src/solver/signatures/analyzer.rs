//! HP-monotonicity / PP-safety analyzer mirroring `createMonotoneAnalyzer`
//! in `src/engine/adapter.ts`.

use smallvec::SmallVec;

use crate::context::{
    ability_flag, fnv1a_id, move_flag, AbilitySpec, ItemArchetype, MoveCategory, MoveSpecialKind,
    MoveTargetType, StaticContext, StaticPokemonData, TerrainId, TypeId,
};
use crate::engine::speed::get_move_for_action;
use crate::solver::arena::{ALL_ADJ_P1_BIT, ALL_ADJ_P2_BIT, TW_P1_BIT, TW_P2_BIT};
use crate::state::{BattlePhase, PersistentState, SideAction, SlotAction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AxisMonoMode {
    Opaque,
    Unconditional,
    NoDrainOpp,
    SurviveSelf,
    NoAllAdjSelf,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct MonStaticMonoInfo {
    pub(super) unsafe_self_ability: bool,
    pub(super) unsafe_self_move: bool,
    pub(super) has_fairy_aura: bool,
    pub(super) can_deal_fairy_damage: bool,
    pub(super) damages_attacker_on_hit: bool,
    pub(super) has_self_recoil_item: bool,
    pub(super) has_drain: bool,
    pub(super) has_recoil_move: bool,
    pub(super) has_ability_ko_bonus: bool,
    pub(super) has_move_ko_bonus: bool,
    pub(super) has_unsafe_target: bool,
    pub(super) breaks_foe_hp_mono: bool,
    pub(super) has_all_adjacent_damage: bool,
    pub(super) can_heal_self: bool,
    pub(super) can_heal_other: bool,
    pub(super) sets_grassy: bool,
    pub(super) has_static_threshold_ability: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct MoveFlags {
    pub(super) unsafe_self_move: bool,
    pub(super) has_unsafe_target: bool,
    pub(super) has_drain: bool,
    pub(super) has_recoil_move: bool,
    pub(super) has_all_adjacent_damage: bool,
    pub(super) has_move_ko_bonus: bool,
}

pub(super) fn abilities(sp: &StaticPokemonData) -> SmallVec<[&AbilitySpec; 2]> {
    let mut out: SmallVec<[&AbilitySpec; 2]> = SmallVec::new();
    out.push(&sp.ability_spec);
    if let Some(mega) = &sp.mega_forme {
        out.push(&mega.ability_spec);
    }
    out
}

#[inline]
pub(super) fn ability_flag_set(ab: &AbilitySpec, bit: usize) -> bool {
    ab.has_flag(bit)
}

pub(super) fn count_alive_and_bench(state: &PersistentState, s: usize) -> (u8, u8) {
    let side = &state.sides[s];
    let mut alive = 0u8;
    let mut alive_active = 0u8;
    for p in &side.pokemon {
        if !p.fainted {
            alive += 1;
        }
    }
    for &idx in side.active.iter().take((side.active_len as usize).min(2)) {
        if idx >= 0 {
            if let Some(p) = side.pokemon.get(idx as usize) {
                if !p.fainted {
                    alive_active += 1;
                }
            }
        }
    }
    (alive, alive.saturating_sub(alive_active))
}

/// Static per-battle analyzer, built once per solve.
#[derive(Debug, Clone)]
pub struct MonotoneAnalyzer {
    pub(crate) any_axis_allowed: bool,
    pub(crate) is_1v1: bool,
    pub(super) info: [SmallVec<[MonStaticMonoInfo; 6]>; 2],
    pub(crate) static_axis_allowed: [bool; 2],
    pub(crate) can_heal_without_berry: [bool; 2],
    pub(crate) battle_has_choice_unlocker: bool,
    pub(crate) battle_has_pp_restorer: bool,
    pub(crate) pp_linear_safe: bool,
    pub(crate) max_pp_loss_per_turn: u8,
    pub(crate) move_loss: [u8; 2],
    pub(crate) can_use_pp_template_cache: bool,
    pub(crate) battle_has_mid_turn_switch: bool,
    pub(crate) mon_has_endure: [SmallVec<[bool; 6]>; 2],
    pub(crate) mon_has_fake_out: [SmallVec<[bool; 6]>; 2],
}

impl MonotoneAnalyzer {
    pub(crate) fn heap_bytes(&self) -> usize {
        use crate::solver::memory_report::spill;
        self.info.iter().map(spill).sum::<usize>()
            + self.mon_has_endure.iter().map(spill).sum::<usize>()
            + self.mon_has_fake_out.iter().map(spill).sum::<usize>()
    }

    pub fn new(ctx: &StaticContext) -> Self {
        let mut info: [SmallVec<[MonStaticMonoInfo; 6]>; 2] = [SmallVec::new(), SmallVec::new()];
        let mut mon_has_endure: [SmallVec<[bool; 6]>; 2] = [SmallVec::new(), SmallVec::new()];
        let mut mon_has_fake_out: [SmallVec<[bool; 6]>; 2] = [SmallVec::new(), SmallVec::new()];
        let mut battle_has_hp_berry = false;
        let mut battle_has_berry_mutator = false;
        let mut battle_has_choice_unlocker = false;
        let mut battle_has_pp_restorer = false;
        let mut any_axis_allowed = true;

        for s in 0..2 {
            for mon in &ctx.sides[s].team {
                let mut st = MonStaticMonoInfo {
                    damages_attacker_on_hit: mon.item_spec.opt_flags & (1 << 4) != 0,
                    has_self_recoil_item: mon.item_spec.opt_flags & (1 << 5) != 0,
                    breaks_foe_hp_mono: mon.item_spec.opt_flags & (1 << 1) != 0,
                    can_heal_self: mon.item_spec.opt_flags & (1 << 2) != 0,
                    ..MonStaticMonoInfo::default()
                };
                if mon.item_spec.opt_flags & 1 != 0 {
                    battle_has_hp_berry = true;
                }
                let mon_has_pixilate = abilities(mon).iter().any(|ab| ab.ate_type == TypeId::Fairy);
                let mut mon_endure = false;
                let mut mon_fake_out = false;
                for m in &mon.moves {
                    if matches!(
                        m.special_kind,
                        MoveSpecialKind::Copycat
                            | MoveSpecialKind::SleepTalk
                            | MoveSpecialKind::Instruct
                            | MoveSpecialKind::Transform
                    ) || (m.category != MoveCategory::Status
                        && (m.move_type == TypeId::Fairy
                            || m.opt_flags & (1 << 5) != 0
                            || (mon_has_pixilate && m.move_type == TypeId::Normal)))
                    {
                        st.can_deal_fairy_damage = true;
                    }
                    // ABI 2 represents Dire Claw as Standard. Survival can
                    // feed its implicit status back to the attacker.
                    if m.opt_hp_monotone == 3 || m.id_hash == crate::context::id_hash::DIRE_CLAW {
                        any_axis_allowed = false;
                    }
                    if m.opt_hp_monotone == 1 {
                        st.unsafe_self_move = true;
                    }
                    if m.opt_hp_monotone == 2 {
                        st.has_unsafe_target = true;
                    }
                    if m.opt_flags & (1 << 0) != 0 {
                        st.has_drain = true;
                    }
                    if m.recoil_den != 0 {
                        st.has_recoil_move = true;
                    }
                    if m.target == crate::context::MoveTargetType::AllAdjacent
                        && m.category != MoveCategory::Status
                    {
                        st.has_all_adjacent_damage = true;
                    }
                    if matches!(
                        m.special_kind,
                        MoveSpecialKind::LastRespects | MoveSpecialKind::FellStinger
                    ) {
                        st.has_move_ko_bonus = true;
                    }
                    if m.opt_flags & (1 << 1) != 0 {
                        st.can_heal_self = true;
                    }
                    if m.opt_flags & (1 << 2) != 0
                        || matches!(
                            m.special_kind,
                            MoveSpecialKind::HealPulse | MoveSpecialKind::PollenPuff
                        )
                    {
                        st.can_heal_other = true;
                    }
                    if m.sets_terrain == TerrainId::Grassy {
                        st.sets_grassy = true;
                    }
                    if m.opt_flags & (1 << 3) != 0 {
                        battle_has_berry_mutator = true;
                    }
                    if m.flags & move_flag::KNOCK_OFF != 0
                        || matches!(
                            m.special_kind,
                            MoveSpecialKind::StealItem
                                | MoveSpecialKind::Trick
                                | MoveSpecialKind::MagicRoom
                                | MoveSpecialKind::CorrosiveGas
                                | MoveSpecialKind::Fling
                                | MoveSpecialKind::Transform
                                | MoveSpecialKind::RevivalBlessing
                                | MoveSpecialKind::SleepTalk
                                | MoveSpecialKind::Copycat
                                | MoveSpecialKind::Instruct
                        )
                    {
                        battle_has_choice_unlocker = true;
                    }
                    if m.id_hash == fnv1a_id(b"lunardance")
                        || matches!(
                            m.special_kind,
                            MoveSpecialKind::RevivalBlessing
                                | MoveSpecialKind::Transform
                                | MoveSpecialKind::SleepTalk
                                | MoveSpecialKind::Copycat
                        )
                    {
                        battle_has_pp_restorer = true;
                    }
                    if m.special_kind == MoveSpecialKind::Endure {
                        mon_endure = true;
                    }
                    if m.special_kind == MoveSpecialKind::FakeOut {
                        mon_fake_out = true;
                    }
                }
                for ab in abilities(mon) {
                    if ab.opt_flags & 1 != 0 {
                        any_axis_allowed = false;
                    }
                    if ab.opt_flags & 2 != 0 {
                        battle_has_berry_mutator = true;
                    }
                    if ab.opt_hp_threshold == 5 {
                        st.unsafe_self_ability = true;
                    }
                    if ab.opt_hp_threshold != 0 {
                        st.has_static_threshold_ability = true;
                    }
                    if ability_flag_set(ab, ability_flag::FAIRY_AURA) {
                        st.has_fairy_aura = true;
                    }
                    if ab.opt_flags & (1 << 5) != 0 {
                        st.damages_attacker_on_hit = true;
                    }
                    if ability_flag_set(ab, ability_flag::SUPREME_OVERLORD)
                        || ability_flag_set(ab, ability_flag::MOXIE)
                        || ability_flag_set(ab, ability_flag::BATTLE_BOND)
                    {
                        st.has_ability_ko_bonus = true;
                    }
                    if ab.opt_flags & (1 << 2) != 0 {
                        st.can_heal_self = true;
                    }
                    if ab.opt_flags & (1 << 3) != 0 {
                        st.can_heal_other = true;
                    }
                    if ab.sets_terrain == TerrainId::Grassy
                        || ability_flag_set(ab, ability_flag::SEED_SOWER)
                    {
                        st.sets_grassy = true;
                    }
                    if ability_flag_set(ab, ability_flag::MAGICIAN)
                        || ability_flag_set(ab, ability_flag::PICKPOCKET)
                        || ability_flag_set(ab, ability_flag::SYMBIOSIS)
                        || ability_flag_set(ab, ability_flag::IMPOSTER)
                        || ability_flag_set(ab, ability_flag::KLUTZ)
                    {
                        battle_has_choice_unlocker = true;
                    }
                    if ability_flag_set(ab, ability_flag::IMPOSTER) {
                        battle_has_pp_restorer = true;
                        st.can_deal_fairy_damage = true;
                    }
                }
                if mon.item_spec.archetype == ItemArchetype::LeppaBerry {
                    battle_has_pp_restorer = true;
                }
                info[s].push(st);
                mon_has_endure[s].push(mon_endure);
                mon_has_fake_out[s].push(mon_fake_out);
            }
        }
        if battle_has_hp_berry && battle_has_berry_mutator {
            any_axis_allowed = false;
        }

        let is_1v1 =
            ctx.active_count == 1 && ctx.sides[0].team.len() == 1 && ctx.sides[1].team.len() == 1;
        let mut static_axis_allowed = [true, true];
        let mut can_heal_without_berry = [false, false];
        if is_1v1 && any_axis_allowed {
            for s in 0..2 {
                let sp = [&ctx.sides[0].team[0], &ctx.sides[1].team[0]];
                let this = sp[s];
                let foe = sp[1 - s];
                let mut self_damages_attacker_on_hit = this.item_spec.opt_flags & (1 << 4) != 0;
                for m in &this.moves {
                    if m.opt_hp_monotone == 1 {
                        static_axis_allowed[s] = false;
                    }
                    if m.opt_flags & (1 << 1) != 0 {
                        can_heal_without_berry[s] = true;
                    }
                }
                if this.item_spec.opt_flags & (1 << 2) != 0 {
                    can_heal_without_berry[s] = true;
                }
                for ab in abilities(this) {
                    if ab.opt_flags & (1 << 2) != 0 {
                        can_heal_without_berry[s] = true;
                    }
                    if ab.opt_flags & (1 << 5) != 0 {
                        self_damages_attacker_on_hit = true;
                    }
                    if ab.opt_hp_threshold == 5 {
                        static_axis_allowed[s] = false;
                    }
                }
                let foe_self_recoil_item = foe.item_spec.opt_flags & (1 << 5) != 0;
                for m in &foe.moves {
                    if m.opt_hp_monotone == 2 {
                        static_axis_allowed[s] = false;
                    }
                    if m.opt_flags & (1 << 0) != 0
                        && (self_damages_attacker_on_hit || foe_self_recoil_item)
                    {
                        static_axis_allowed[s] = false;
                    }
                    if m.opt_flags & (1 << 2) != 0 {
                        can_heal_without_berry[s] = true;
                    }
                }
                if foe.item_spec.opt_flags & (1 << 1) != 0 {
                    static_axis_allowed[s] = false;
                }
                for ab in abilities(foe) {
                    if ab.opt_flags & (1 << 3) != 0 {
                        can_heal_without_berry[s] = true;
                    }
                }
            }
            if !static_axis_allowed[0] && !static_axis_allowed[1] {
                any_axis_allowed = false;
            }
        }

        let mut pp_linear_safe = true;
        let mut move_loss = [1; 2];
        let mut trace = false;
        for s in 0..2 {
            if !pp_linear_safe {
                break;
            }
            let mut side_pressure = 0u8;
            for mon in &ctx.sides[s].team {
                if mon.item_spec.archetype == ItemArchetype::LeppaBerry {
                    pp_linear_safe = false;
                    break;
                }
                let mut has_pressure = false;
                let mut bad_ability = false;
                for ab in abilities(mon)
                    .into_iter()
                    .chain(mon.alt_formes.iter().map(|f| &f.ability_spec))
                {
                    trace |= ability_flag_set(ab, ability_flag::TRACE);
                    if ability_flag_set(ab, ability_flag::IMPOSTER) {
                        bad_ability = true;
                        break;
                    }
                    if ability_flag_set(ab, ability_flag::PRESSURE) {
                        has_pressure = true;
                    }
                }
                if bad_ability {
                    pp_linear_safe = false;
                    break;
                }
                if has_pressure {
                    side_pressure += 1;
                }
                let mut bad_move = false;
                for m in &mon.moves {
                    if matches!(
                        m.special_kind,
                        // Ally Switch can make one actor spend PP for both queued slots.
                        MoveSpecialKind::Spite
                            | MoveSpecialKind::AllySwitch
                            | MoveSpecialKind::RevivalBlessing
                            | MoveSpecialKind::Transform
                            | MoveSpecialKind::Instruct
                            | MoveSpecialKind::Copycat
                            | MoveSpecialKind::SleepTalk
                    ) || m.id_hash == fnv1a_id(b"mimic")
                        || m.id_hash == fnv1a_id(b"eeriespell")
                        || m.id_hash == fnv1a_id(b"grudge")
                        || m.id_hash == fnv1a_id(b"trumpcard")
                        || m.id_hash == fnv1a_id(b"lunardance")
                    {
                        bad_move = true;
                        break;
                    }
                }
                if bad_move {
                    pp_linear_safe = false;
                    break;
                }
            }
            move_loss[1 - s] = 1 + ctx.active_count.min(side_pressure);
        }
        // Trace can copy Pressure beside a native holder.
        if trace && move_loss != [1, 1] {
            move_loss = [1 + ctx.active_count; 2];
        }
        let max_pp_loss_per_turn = move_loss[0].max(move_loss[1]);
        let can_use_pp_template_cache = pp_linear_safe && max_pp_loss_per_turn <= 2;

        let mut battle_has_mid_turn_switch = false;
        if can_use_pp_template_cache {
            for s in 0..2 {
                for mon in &ctx.sides[s].team {
                    if matches!(
                        mon.item_spec.archetype,
                        ItemArchetype::EjectButton | ItemArchetype::RedCard
                    ) {
                        battle_has_mid_turn_switch = true;
                    }
                    for ab in abilities(mon) {
                        if ab.opt_hp_threshold == 3 {
                            battle_has_mid_turn_switch = true;
                        }
                    }
                    for m in &mon.moves {
                        if m.flags & (move_flag::SELF_SWITCH | move_flag::FORCE_SWITCH) != 0 {
                            battle_has_mid_turn_switch = true;
                        }
                    }
                }
            }
        }

        Self {
            any_axis_allowed,
            is_1v1,
            info,
            static_axis_allowed,
            can_heal_without_berry,
            battle_has_choice_unlocker,
            battle_has_pp_restorer,
            pp_linear_safe,
            max_pp_loss_per_turn,
            move_loss,
            can_use_pp_template_cache,
            battle_has_mid_turn_switch,
            mon_has_endure,
            mon_has_fake_out,
        }
    }
}

impl MonotoneAnalyzer {
    pub fn classify_poke_hp(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
        side_idx: usize,
        poke_idx: usize,
        hp: u16,
    ) -> AxisMonoMode {
        if !self.any_axis_allowed || !matches!(state.phase, BattlePhase::Turn) {
            return AxisMonoMode::Opaque;
        }
        if self.is_1v1 {
            if poke_idx == 0 {
                self.classify_1v1(ctx, state, side_idx, hp)
            } else {
                AxisMonoMode::Opaque
            }
        } else {
            self.classify_general(ctx, state, side_idx, poke_idx, hp)
        }
    }
}

impl MonotoneAnalyzer {
    pub fn is_poke_hp_monotone(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
        side_idx: usize,
        poke_idx: usize,
        hp: u16,
    ) -> bool {
        self.classify_poke_hp(ctx, state, side_idx, poke_idx, hp) == AxisMonoMode::Unconditional
    }

    /// Equivalent to checking every HP in `lo..=hi` against the same state.
    /// Both classifiers reject zero. For positive HP, the only varying gates
    /// (current and potential Mega abilities) require hp <= max_hp / 3,
    /// hp <= max_hp / 2, or hp < max_hp. Healing and all other checks are
    /// fixed, so if hi passes, every smaller positive HP also passes.
    #[inline]
    pub(crate) fn is_poke_hp_range_monotone(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
        side_idx: usize,
        poke_idx: usize,
        lo: u16,
        hi: u16,
    ) -> bool {
        lo > hi || (lo != 0 && self.is_poke_hp_monotone(ctx, state, side_idx, poke_idx, hi))
    }

    /// Each proving action faces every opposing response. Precompute their
    /// union once so backup and Protect see the same evidence in O(m + n).
    pub fn action_flags(
        ctx: &StaticContext,
        state: &PersistentState,
        actions: [&[SideAction]; 2],
    ) -> [Vec<(bool, u16)>; 2] {
        let mut common = ActionFlags::default();
        let mut last = ActionFlags::default();
        for (side, team) in state.sides.iter().enumerate() {
            for &idx in team.active.iter().take(team.active_len as usize) {
                if idx < 0 {
                    continue;
                }
                let p = &team.pokemon[idx as usize];
                for mi in [p.charging_move_idx, p.locked_move_idx, p.encore_move_idx] {
                    common.include(ctx, side, idx, mi);
                }
                last.include(ctx, side, idx, p.last_move_idx);
            }
        }
        if let BattlePhase::Switch {
            remaining_actions, ..
        } = &state.phase
        {
            for a in remaining_actions {
                let side = a.side as usize;
                common.include(
                    ctx,
                    side,
                    state.sides[side].active[a.slot as usize],
                    a.move_index,
                );
            }
        }
        if common.encore {
            common.merge(last);
        }
        let mut responses = [common; 2];
        let mut result = std::array::from_fn(|side| {
            actions[side]
                .iter()
                .map(|action| {
                    let mut flags = ActionFlags::default();
                    for act in action {
                        if let SlotAction::Move {
                            slot, move_index, ..
                        } = *act
                        {
                            flags.include(
                                ctx,
                                side,
                                state.sides[side].active[slot as usize],
                                move_index,
                            );
                        }
                    }
                    if flags.encore {
                        flags.merge(last);
                    }
                    responses[side].merge(flags);
                    (flags.drain, flags.bits)
                })
                .collect::<Vec<_>>()
        });
        for (side, entries) in result.iter_mut().enumerate() {
            let other = responses[1 - side];
            for (drain, bits) in entries {
                *drain |= other.drain;
                *bits |= other.bits;
            }
        }
        result
    }
}

#[derive(Clone, Copy, Default)]
struct ActionFlags {
    drain: bool,
    bits: u16,
    encore: bool,
}

impl ActionFlags {
    fn merge(&mut self, other: Self) {
        self.drain |= other.drain;
        self.bits |= other.bits;
        self.encore |= other.encore;
    }

    fn include(&mut self, ctx: &StaticContext, side: usize, idx: i8, mi: i8) {
        if idx < 0 || mi < 0 {
            return;
        }
        let mv = get_move_for_action(ctx, side, idx as usize, mi);
        // After Ally Switch the engine resolves a queued index on the new
        // occupant. As with move callers, conservatively cover any effect,
        // including a redirected Encore on the other side.
        if matches!(
            mv.special_kind,
            MoveSpecialKind::AllySwitch
                | MoveSpecialKind::SleepTalk
                | MoveSpecialKind::Copycat
                | MoveSpecialKind::Instruct
                | MoveSpecialKind::Transform
        ) {
            self.drain = true;
            self.bits |= TW_P1_BIT | TW_P2_BIT | ALL_ADJ_P1_BIT | ALL_ADJ_P2_BIT;
            return;
        }
        self.encore |= mv.special_kind == MoveSpecialKind::Encore;
        self.drain |= mv.opt_flags & 1 != 0;
        if mv.special_kind == MoveSpecialKind::Tailwind {
            self.bits |= [TW_P1_BIT, TW_P2_BIT][side];
        }
        if mv.target == MoveTargetType::AllAdjacent && mv.category != MoveCategory::Status {
            self.bits |= [ALL_ADJ_P1_BIT, ALL_ADJ_P2_BIT][side];
        }
    }
}
