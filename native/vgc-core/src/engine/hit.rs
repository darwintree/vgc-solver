//! Single-hit target execution pipeline, contact punishments, move secondaries,
//! and KO reward abilities matching `src/engine/turn.ts` bit-for-bit.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::context::{
    ability_flag, id_hash, move_flag, ItemArchetype, MoveCategory, MoveSecondarySpec, MoveSpec,
    MoveSpecialKind, StaticContext, StatusId, TerrainId, TypeId,
};
use crate::engine::actions::{check_ended, legal_bench_switches};
use crate::engine::branch::{
    apply_damage_rolls_to_hp, hp_max, hp_min, is_unnerved, merge_active_branches,
    set_normalized_hp_dist, side_has_active_ability_flag, split_branch_by_hp_predicate,
    split_branch_by_threshold, HpThreshold, WorkingBranch,
};
use crate::engine::damage::{
    active_ability_spec_ctx, active_item_spec, active_stats, active_types,
    get_or_compute_damage_rolls, get_slot_trans, has_pinch_boost, has_type, is_grounded,
    is_item_effect_active, js_round, poke_round, resolve_move_type, slot_of_poke,
    type_effectiveness, DamageRollOptions,
};
use crate::engine::effects::{
    apply_fixed_damage_with_thresholds, apply_stat_boost, can_apply_status_ext, can_remove_item,
    consume_item, eat_berry_effect, maybe_trigger_sitrus, set_terrain, set_weather,
};
use crate::engine::residual::{inflict_confusion_ext, inflict_status_ext};
use crate::state::{HpEntry, PersistentState, TurnScratch};

const GEN9_CRIT_DENOM: [u32; 5] = [0, 24, 8, 2, 1];

#[derive(Debug, Clone, Copy, Default)]
pub struct HitExecutionOpts {
    pub is_spread: bool,
    pub is_final_hit: bool,
    pub bypass_protect: bool,
    pub target_slot: usize,
    pub move_index: i8,
    pub analytic_boost: bool,
    pub fickle_double: bool,
    pub base_power_override: u16,
    pub category_override: Option<MoveCategory>,
    pub contact_override: Option<bool>,
    pub parental_bond_second_hit: bool,
    pub run_secondaries_on_every_hit: bool,
}

pub struct HitResult {
    pub branches: Vec<WorkingBranch>,
    pub any_hit_landed: bool,
}

#[inline]
fn field_has_active_ability_flag(ctx: &StaticContext, state: &PersistentState, bit: usize) -> bool {
    side_has_active_ability_flag(ctx, state, 0, bit)
        || side_has_active_ability_flag(ctx, state, 1, bit)
}

#[inline]
fn poke_reads_exact_damage(ctx: &StaticContext, side: usize, idx: usize) -> bool {
    ctx.sides[side].team[idx].moves.iter().any(|m| {
        matches!(
            m.special_kind,
            MoveSpecialKind::Counter | MoveSpecialKind::MirrorCoat | MoveSpecialKind::MetalBurst
        )
    })
}

/// Applies Moxie and Champions Eelevate on KO.
pub fn award_ko_abilities(
    ctx: &StaticContext,
    branch: &mut WorkingBranch,
    atk_side: usize,
    atk_idx: usize,
    scratch: &mut TurnScratch,
) {
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let (fainted, ab_active, ab) = {
        let atk = &branch.state.sides[atk_side].pokemon[atk_idx];
        (
            atk.fainted,
            atk.ability_active && !atk.gastro_acid,
            *active_ability_spec_ctx(ctx, atk_sp, atk),
        )
    };
    if fainted || !ab_active {
        return;
    }
    if ab.has_flag(ability_flag::MOXIE) {
        apply_stat_boost(
            ctx, branch, atk_side, atk_idx, 0, 1, false, false, None, true, scratch,
        );
    }
    if ab.has_flag(ability_flag::EELEVATE) {
        let s = active_stats(atk_sp, &branch.state.sides[atk_side].pokemon[atk_idx]);
        let vals = [s.atk, s.def, s.spa, s.spd, s.spe];
        let mut best_idx = 0usize;
        for i in 1..5 {
            if vals[i] > vals[best_idx] {
                best_idx = i;
            }
        }
        apply_stat_boost(
            ctx, branch, atk_side, atk_idx, best_idx, 1, false, false, None, true, scratch,
        );
    }
}

mod pipeline;
mod triggers;
pub use pipeline::execute_single_hit_on_target;

/// O(1) guard matching every branch-producing or mutating trigger in `apply_contact_punish`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn may_contact_punish(
    ctx: &StaticContext,
    b: &WorkingBranch,
    atk_side: usize,
    atk_idx: usize,
    target_side: usize,
    target_idx: usize,
    mv: &MoveSpec,
    target_fainted: bool,
    contact_override: Option<bool>,
) -> bool {
    if !contact_override.unwrap_or((mv.flags & move_flag::CONTACT) != 0) {
        return false;
    }
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let atk = &b.state.sides[atk_side].pokemon[atk_idx];
    if atk.ability_active
        && !atk.gastro_acid
        && active_ability_spec_ctx(ctx, atk_sp, atk).has_flag(ability_flag::LONG_REACH)
    {
        return false;
    }
    let def_sp = &ctx.sides[target_side].team[target_idx];
    let dp = &b.state.sides[target_side].pokemon[target_idx];
    if dp.ability_active && !dp.gastro_acid {
        let ab = active_ability_spec_ctx(ctx, def_sp, dp);
        if ab.has_flag(ability_flag::ROUGH_SKIN)
            || (target_fainted && ab.has_flag(ability_flag::AFTERMATH))
            || ab.has_flag(ability_flag::GOOEY)
            || ab.contact_status != StatusId::None
            || ab.has_flag(ability_flag::EFFECT_SPORE)
        {
            return true;
        }
    }
    is_item_effect_active(&b.state, def_sp, dp)
        && active_item_spec(def_sp, dp).archetype == ItemArchetype::RockyHelmet
}

#[allow(clippy::too_many_arguments)]
pub fn apply_contact_punish(
    ctx: &StaticContext,
    batch: Vec<WorkingBranch>,
    atk_side: usize,
    atk_idx: usize,
    target_side: usize,
    target_idx: usize,
    mv: &MoveSpec,
    target_fainted: bool,
    contact_override: Option<bool>,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    if !contact_override.unwrap_or((mv.flags & move_flag::CONTACT) != 0) || batch.is_empty() {
        return batch;
    }
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let def_sp = &ctx.sides[target_side].team[target_idx];
    let first_atk = &batch[0].state.sides[atk_side].pokemon[atk_idx];
    if first_atk.ability_active
        && !first_atk.gastro_acid
        && active_ability_spec_ctx(ctx, atk_sp, first_atk).has_flag(ability_flag::LONG_REACH)
    {
        return batch;
    }
    let mut cur = batch;

    // Rough Skin / Iron Barbs (1/8)
    if cur.iter().any(|b| {
        let dp = &b.state.sides[target_side].pokemon[target_idx];
        dp.ability_active
            && !dp.gastro_acid
            && active_ability_spec_ctx(ctx, def_sp, dp).has_flag(ability_flag::ROUGH_SKIN)
    }) {
        let mut next = Vec::with_capacity(cur.len());
        for b in cur {
            let dp = &b.state.sides[target_side].pokemon[target_idx];
            if dp.ability_active
                && !dp.gastro_acid
                && active_ability_spec_ctx(ctx, def_sp, dp).has_flag(ability_flag::ROUGH_SKIN)
            {
                for mut r in apply_fixed_damage_with_thresholds(
                    ctx,
                    b,
                    atk_side,
                    atk_idx,
                    (atk_sp.max_hp / 8).max(1),
                    true,
                    true,
                    scratch,
                ) {
                    if target_fainted {
                        check_ended(&mut r.state, Some(target_side as u8));
                    }
                    next.push(r);
                }
            } else {
                next.push(b);
            }
        }
        cur = next;
    }

    // Aftermath (1/4 on KO if no Damp)
    if target_fainted
        && cur.iter().any(|b| {
            let dp = &b.state.sides[target_side].pokemon[target_idx];
            dp.ability_active
                && !dp.gastro_acid
                && active_ability_spec_ctx(ctx, def_sp, dp).has_flag(ability_flag::AFTERMATH)
        })
    {
        let mut next = Vec::with_capacity(cur.len());
        for b in cur {
            let dp = &b.state.sides[target_side].pokemon[target_idx];
            if dp.ability_active
                && !dp.gastro_acid
                && active_ability_spec_ctx(ctx, def_sp, dp).has_flag(ability_flag::AFTERMATH)
                && !field_has_active_ability_flag(ctx, &b.state, ability_flag::DAMP)
            {
                for mut r in apply_fixed_damage_with_thresholds(
                    ctx,
                    b,
                    atk_side,
                    atk_idx,
                    (atk_sp.max_hp / 4).max(1),
                    true,
                    true,
                    scratch,
                ) {
                    check_ended(&mut r.state, Some(target_side as u8));
                    next.push(r);
                }
            } else {
                next.push(b);
            }
        }
        cur = next;
    }

    // Rocky Helmet (1/6)
    if cur.iter().any(|b| {
        let dp = &b.state.sides[target_side].pokemon[target_idx];
        is_item_effect_active(&b.state, def_sp, dp)
            && active_item_spec(def_sp, dp).archetype == ItemArchetype::RockyHelmet
    }) {
        let mut next = Vec::with_capacity(cur.len());
        for b in cur {
            let dp = &b.state.sides[target_side].pokemon[target_idx];
            if is_item_effect_active(&b.state, def_sp, dp)
                && active_item_spec(def_sp, dp).archetype == ItemArchetype::RockyHelmet
            {
                for mut r in apply_fixed_damage_with_thresholds(
                    ctx,
                    b,
                    atk_side,
                    atk_idx,
                    (atk_sp.max_hp / 6).max(1),
                    true,
                    true,
                    scratch,
                ) {
                    if target_fainted {
                        check_ended(&mut r.state, Some(target_side as u8));
                    }
                    next.push(r);
                }
            } else {
                next.push(b);
            }
        }
        cur = next;
    }

    // Gooey (-1 Speed)
    for b in &mut cur {
        let dp = &b.state.sides[target_side].pokemon[target_idx];
        let ap = &b.state.sides[atk_side].pokemon[atk_idx];
        if !ap.fainted
            && dp.ability_active
            && !dp.gastro_acid
            && active_ability_spec_ctx(ctx, def_sp, dp).has_flag(ability_flag::GOOEY)
        {
            apply_stat_boost(
                ctx,
                b,
                atk_side,
                atk_idx,
                4,
                -1,
                true,
                false,
                Some((target_side, target_idx)),
                true,
                scratch,
            );
        }
    }

    // Contact status abilities (Static, Flame Body, Poison Point)
    if cur.iter().any(|b| {
        let dp = &b.state.sides[target_side].pokemon[target_idx];
        dp.ability_active
            && !dp.gastro_acid
            && active_ability_spec_ctx(ctx, def_sp, dp).contact_status != StatusId::None
    }) {
        let mut next = Vec::with_capacity(cur.len());
        for mut b in cur {
            let (proc_st, proc_ch) = {
                let dp = &b.state.sides[target_side].pokemon[target_idx];
                let d_ab = active_ability_spec_ctx(ctx, def_sp, dp);
                if dp.ability_active && !dp.gastro_acid && d_ab.contact_status != StatusId::None {
                    (d_ab.contact_status, d_ab.contact_status_chance)
                } else {
                    (StatusId::None, 0)
                }
            };
            if proc_st != StatusId::None
                && can_apply_status_ext(
                    ctx, &b.state, atk_side, atk_idx, proc_st, true, false, false, true,
                )
            {
                let p_proc = (proc_ch as f64) / 100.0;
                let mut proc_b = b.clone();
                proc_b.scale_probability(p_proc);
                b.scale_probability(1.0 - p_proc);
                next.push(b);
                next.extend(inflict_status_ext(
                    ctx,
                    proc_b,
                    atk_side,
                    atk_idx,
                    proc_st,
                    false,
                    Some((target_side, target_idx)),
                    true,
                    false,
                    scratch,
                ));
            } else {
                next.push(b);
            }
        }
        cur = next;
    }

    // Effect Spore (11% slp, 10% par, 9% psn)
    if !cur.iter().any(|b| {
        let dp = &b.state.sides[target_side].pokemon[target_idx];
        dp.ability_active
            && !dp.gastro_acid
            && active_ability_spec_ctx(ctx, def_sp, dp).has_flag(ability_flag::EFFECT_SPORE)
    }) {
        return cur;
    }
    let mut out = Vec::with_capacity(cur.len());
    for b in cur {
        let dp = &b.state.sides[target_side].pokemon[target_idx];
        let ap = &b.state.sides[atk_side].pokemon[atk_idx];
        let d_ab = active_ability_spec_ctx(ctx, def_sp, dp);
        let a_ab = active_ability_spec_ctx(ctx, atk_sp, ap);
        let powder_immune = has_type(active_types(atk_sp, ap, false), TypeId::Grass)
            || (ap.ability_active && !ap.gastro_acid && a_ab.has_flag(ability_flag::OVERCOAT))
            || (is_item_effect_active(&b.state, atk_sp, ap)
                && active_item_spec(atk_sp, ap).archetype == ItemArchetype::SafetyGoggles);
        if dp.ability_active
            && !dp.gastro_acid
            && d_ab.has_flag(ability_flag::EFFECT_SPORE)
            && !ap.fainted
            && !powder_immune
            && ap.status == StatusId::None
        {
            let p_slp = if can_apply_status_ext(
                ctx,
                &b.state,
                atk_side,
                atk_idx,
                StatusId::Slp,
                true,
                false,
                false,
                true,
            ) {
                0.11
            } else {
                0.0
            };
            let p_par = if can_apply_status_ext(
                ctx,
                &b.state,
                atk_side,
                atk_idx,
                StatusId::Par,
                true,
                false,
                false,
                true,
            ) {
                0.10
            } else {
                0.0
            };
            let p_psn = if can_apply_status_ext(
                ctx,
                &b.state,
                atk_side,
                atk_idx,
                StatusId::Psn,
                true,
                false,
                false,
                true,
            ) {
                0.09
            } else {
                0.0
            };
            let p_none = (1.0_f64 - p_slp - p_par - p_psn).max(0.0);
            if p_none > 0.0 {
                let mut c = b.clone();
                c.scale_probability(p_none);
                out.push(c);
            }
            for (st, pr) in [
                (StatusId::Slp, p_slp),
                (StatusId::Par, p_par),
                (StatusId::Psn, p_psn),
            ] {
                if pr > 0.0 {
                    let mut c = b.clone();
                    c.scale_probability(pr);
                    out.extend(inflict_status_ext(
                        ctx,
                        c,
                        atk_side,
                        atk_idx,
                        st,
                        false,
                        Some((target_side, target_idx)),
                        true,
                        false,
                        scratch,
                    ));
                }
            }
        } else {
            out.push(b);
        }
    }
    out
}

// Ability rolls can also occur on a plain attack. They do not turn a
// plain move into a Sheer Force move for damage or Life Orb.
#[inline]
fn can_roll_secondaries(
    mv: &MoveSpec,
    ability: &crate::context::AbilitySpec,
    active: bool,
) -> bool {
    mv.has_secondary_effect()
        || (active
            && (ability.has_flag(ability_flag::STENCH)
                || (ability.has_flag(ability_flag::POISON_TOUCH)
                    && mv.flags & move_flag::CONTACT != 0)))
}

#[allow(clippy::too_many_arguments)]
pub fn apply_secondaries(
    ctx: &StaticContext,
    ab: WorkingBranch,
    atk_side: usize,
    atk_idx: usize,
    target_side: usize,
    target_idx: usize,
    mv: &MoveSpec,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let def_sp = &ctx.sides[target_side].team[target_idx];
    let atk_p0 = &ab.state.sides[atk_side].pokemon[atk_idx];
    let atk_ab = *active_ability_spec_ctx(ctx, atk_sp, atk_p0);
    let atk_ab_active = atk_p0.ability_active && !atk_p0.gastro_acid;
    let serene = atk_ab_active && atk_ab.has_flag(ability_flag::SERENE_GRACE);
    let mold_breaker = atk_ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER);
    let corrosion = atk_ab_active && atk_ab.has_flag(ability_flag::CORROSION);
    let makes_contact = (mv.flags & move_flag::CONTACT) != 0
        && !(atk_ab_active && atk_ab.has_flag(ability_flag::LONG_REACH));

    let mut branches = vec![ab];

    // These callbacks pick one status after a single trigger. An immune
    // result contributes to no effect, without rerolling the other statuses.
    let lottery = if mv.id_hash == id_hash::DIRE_CLAW {
        let chance = match ctx.ruleset.id {
            crate::context::RulesetId::Champions => 0.3,
            crate::context::RulesetId::Gen9 => 0.5,
        };
        Some((chance, [StatusId::Psn, StatusId::Par, StatusId::Slp]))
    } else if mv.special_kind == MoveSpecialKind::TriAttack {
        Some((0.2, [StatusId::Brn, StatusId::Par, StatusId::Frz]))
    } else {
        None
    };
    if let Some((chance, statuses)) = lottery {
        let each = (if serene { 2. * chance } else { chance }) / 3.;
        let mut next = Vec::with_capacity(branches.len() * 4);
        for b in branches {
            let def = &b.state.sides[target_side].pokemon[target_idx];
            if def.fainted || def.status != StatusId::None {
                next.push(b);
                continue;
            }
            let possible = statuses.map(|status| {
                can_apply_status_ext(
                    ctx,
                    &b.state,
                    target_side,
                    target_idx,
                    status,
                    atk_side != target_side,
                    mold_breaker,
                    corrosion,
                    true,
                )
            });
            let none = possible
                .iter()
                .fold(1.0_f64, |p, &ok| if ok { p - each } else { p });
            if none > 0. {
                let mut c = b.clone();
                c.scale_probability(none);
                next.push(c);
            }
            for (status, ok) in statuses.into_iter().zip(possible) {
                if ok {
                    let mut c = b.clone();
                    c.scale_probability(each);
                    next.extend(inflict_status_ext(
                        ctx,
                        c,
                        target_side,
                        target_idx,
                        status,
                        mold_breaker,
                        Some((atk_side, atk_idx)),
                        true,
                        corrosion,
                        scratch,
                    ));
                }
            }
        }
        branches = next;
    }

    let mut secs: SmallVec<[MoveSecondarySpec; 4]> = mv.secondaries.iter().copied().collect();
    if atk_ab_active && atk_ab.has_flag(ability_flag::POISON_TOUCH) && makes_contact {
        secs.push(MoveSecondarySpec {
            chance: 30,
            status: StatusId::Psn,
            volatile_status: 0,
            has_boosts: false,
            boosts: [0; 7],
            has_self_boosts: false,
            self_boosts: [0; 7],
        });
    }
    if atk_ab_active
        && atk_ab.has_flag(ability_flag::STENCH)
        && !mv.secondaries.iter().any(|s| s.volatile_status == 1)
    {
        secs.push(MoveSecondarySpec {
            chance: 10,
            status: StatusId::None,
            volatile_status: 1,
            has_boosts: false,
            boosts: [0; 7],
            has_self_boosts: false,
            self_boosts: [0; 7],
        });
    }

    for sec in secs {
        let mut next = Vec::with_capacity(branches.len() * 2);
        for mut b in branches {
            if b.state.sides[target_side].pokemon[target_idx].fainted {
                next.push(b);
                continue;
            }
            let (can_flinch, can_confuse, observable) = {
                let def = &b.state.sides[target_side].pokemon[target_idx];
                let atk = &b.state.sides[atk_side].pokemon[atk_idx];
                let def_ab = active_ability_spec_ctx(ctx, def_sp, def);
                let def_tr = get_slot_trans(&b.state, &b.transient, target_side, target_idx);
                let has_inner_focus = def.ability_active
                    && !def.gastro_acid
                    && !mold_breaker
                    && def_ab.has_flag(ability_flag::INNER_FOCUS);
                let has_own_tempo = def.ability_active
                    && !def.gastro_acid
                    && !mold_breaker
                    && def_ab.has_flag(ability_flag::OWN_TEMPO);
                let cf = sec.volatile_status == 1
                    && !def_tr.moved_this_turn
                    && !def_tr.focus_punch_ready
                    && !has_inner_focus;
                let cc = sec.volatile_status == 2
                    && def.confusion_turns == 0
                    && !has_own_tempo
                    && b.state.sides[target_side].safeguard_turns == 0
                    && !(is_grounded(def_sp, def, def_tr.roosted, &b.state)
                        && b.state.field.terrain == TerrainId::Misty);
                let mut obs = cf
                    || cc
                    || (sec.status != StatusId::None
                        && can_apply_status_ext(
                            ctx,
                            &b.state,
                            target_side,
                            target_idx,
                            sec.status,
                            atk_side != target_side,
                            mold_breaker,
                            corrosion,
                            true,
                        ));
                if !obs && sec.has_boosts {
                    for i in 0..7 {
                        let d = sec.boosts[i];
                        if d != 0
                            && ((def.boosts[i] + d).clamp(-6, 6) != def.boosts[i]
                                || (def.ability_active
                                    && !def.gastro_acid
                                    && def_ab.has_flag(ability_flag::MIRROR_ARMOR)
                                    && d < 0))
                        {
                            obs = true;
                            break;
                        }
                    }
                }
                if !obs && sec.has_self_boosts && !atk.fainted {
                    for i in 0..7 {
                        let d = sec.self_boosts[i];
                        if d != 0 && (atk.boosts[i] + d).clamp(-6, 6) != atk.boosts[i] {
                            obs = true;
                            break;
                        }
                    }
                }
                (cf, cc, obs)
            };
            if !observable {
                next.push(b);
                continue;
            }
            let raw_ch = if serene {
                (sec.chance.saturating_mul(2)).min(100)
            } else {
                sec.chance
            };
            let p_proc = if raw_ch >= 100 {
                1.0
            } else {
                (raw_ch as f64) / 100.0
            };
            let mut proc_b = if p_proc >= 1.0 {
                b
            } else {
                let mut pb = b.clone();
                pb.scale_probability(p_proc);
                b.scale_probability(1.0 - p_proc);
                next.push(b);
                pb
            };
            if can_flinch {
                if let Some(sl) = slot_of_poke(&proc_b.state, target_side, target_idx) {
                    proc_b.transient[target_side].slots[sl].flinched = true;
                }
            }
            if sec.has_boosts {
                for i in 0..7 {
                    if sec.boosts[i] != 0 {
                        apply_stat_boost(
                            ctx,
                            &mut proc_b,
                            target_side,
                            target_idx,
                            i,
                            sec.boosts[i],
                            atk_side != target_side,
                            mold_breaker,
                            Some((atk_side, atk_idx)),
                            true,
                            scratch,
                        );
                    }
                }
            }
            if sec.has_self_boosts && !proc_b.state.sides[atk_side].pokemon[atk_idx].fainted {
                for i in 0..7 {
                    if sec.self_boosts[i] != 0 {
                        apply_stat_boost(
                            ctx,
                            &mut proc_b,
                            atk_side,
                            atk_idx,
                            i,
                            sec.self_boosts[i],
                            false,
                            false,
                            None,
                            true,
                            scratch,
                        );
                    }
                }
            }
            let mut sub = if sec.status != StatusId::None {
                inflict_status_ext(
                    ctx,
                    proc_b,
                    target_side,
                    target_idx,
                    sec.status,
                    mold_breaker,
                    Some((atk_side, atk_idx)),
                    true,
                    corrosion,
                    scratch,
                )
            } else {
                vec![proc_b]
            };
            if can_confuse {
                let mut nc = Vec::with_capacity(sub.len() * 4);
                for sb in sub {
                    nc.extend(inflict_confusion_ext(
                        ctx,
                        sb,
                        target_side,
                        target_idx,
                        atk_side != target_side,
                        mold_breaker,
                        scratch,
                    ));
                }
                sub = nc;
            }
            next.extend(sub);
        }
        branches = next;
    }
    branches
}
