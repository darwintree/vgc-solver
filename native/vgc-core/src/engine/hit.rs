//! Single-hit target execution pipeline, contact punishments, move secondaries,
//! and KO reward abilities matching `src/engine/turn.ts` bit-for-bit.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::context::{
    ability_flag, id_hash, move_flag, ItemArchetype, MoveCategory, MoveSecondarySpec,
    MoveSpecialKind, MoveSpec, StaticContext, StatusId, TerrainId, TypeId,
};
use crate::engine::actions::{check_ended, legal_bench_switches};
use crate::engine::branch::{
    apply_damage_rolls_to_hp, hp_max, hp_min, is_unnerved, merge_active_branches,
    set_normalized_hp_dist, side_has_active_ability_flag, split_branch_by_hp_predicate,
    split_branch_by_threshold, HpThreshold, WorkingBranch, EPS,
};
use crate::engine::damage::{
    active_ability_spec_ctx, active_item_spec, active_stats, active_types, get_or_compute_damage_rolls,
    get_slot_trans, has_pinch_boost, has_type, is_grounded, is_item_effect_active, js_round,
    poke_round, resolve_move_type, slot_of_poke, type_effectiveness, DamageRollOptions,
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
        apply_stat_boost(ctx, branch, atk_side, atk_idx, 0, 1, false, false, None, true, scratch);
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

/// Executes a single damaging hit on `(target_side, target_idx)` across `batch`.
#[allow(clippy::too_many_arguments)]
pub fn execute_single_hit_on_target(
    ctx: &StaticContext,
    batch: Vec<WorkingBranch>,
    atk_side: usize,
    atk_idx: usize,
    target_side: usize,
    target_idx: usize,
    mv: &MoveSpec,
    opts: HitExecutionOpts,
    scratch: &mut TurnScratch,
) -> HitResult {
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let def_sp = &ctx.sides[target_side].team[target_idx];
    let mut any_hit_landed = false;

    // 1. Disguise absorb check
    let mut after_disguise: Vec<WorkingBranch> = Vec::new();
    let mut need_damage: Vec<WorkingBranch> = Vec::with_capacity(batch.len());
    for mut b in batch {
        let atk = &b.state.sides[atk_side].pokemon[atk_idx];
        let def = &b.state.sides[target_side].pokemon[target_idx];
        if atk.fainted || def.fainted {
            after_disguise.push(b);
            continue;
        }
        let atk_ab = active_ability_spec_ctx(ctx, atk_sp, atk);
        let def_ab = active_ability_spec_ctx(ctx, def_sp, def);
        let atk_ab_active = atk.ability_active && !atk.gastro_acid;
        let mold_breaker = atk_ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER);
        let bypass_sub = (mv.flags & move_flag::BYPASS_SUB) != 0
            || (atk_ab_active
                && (atk_ab.has_flag(ability_flag::INFILTRATOR)
                    || (ctx.ruleset.stalwart_bypasses_sub
                        && atk_ab.has_flag(ability_flag::STALWART))));
        let hit_sub = def.substitute_hp > 0 && !bypass_sub;

        if !hit_sub
            && !mold_breaker
            && def.ability_active
            && !def.gastro_acid
            && def_ab.has_flag(ability_flag::DISGUISE)
            && !def.disguise_busted
        {
            any_hit_landed = true;
            let sheer_force = atk_ab_active && atk_ab.has_flag(ability_flag::SHEER_FORCE);
            b.state.sides[target_side].pokemon[target_idx].disguise_busted = true;
            let chip = (def_sp.max_hp / 8).max(1);
            let chipped = apply_fixed_damage_with_thresholds(
                ctx, b, target_side, target_idx, chip, true, false, scratch,
            );
            if (opts.is_final_hit || opts.run_secondaries_on_every_hit)
                && (!mv.secondaries.is_empty() || mv.special_kind == MoveSpecialKind::TriAttack)
                && !sheer_force
            {
                for c in chipped {
                    after_disguise.extend(apply_secondaries(
                        ctx, c, atk_side, atk_idx, target_side, target_idx, mv, scratch,
                    ));
                }
            } else {
                after_disguise.extend(chipped);
            }
            continue;
        }
        need_damage.push(b);
    }

    if need_damage.is_empty() {
        return HitResult { branches: after_disguise, any_hit_landed };
    }

    // 2. Pinch split on attacker + Multiscale / Tera Shell full-HP split on defender
    struct ThreshEntry {
        b: WorkingBranch,
        pinch: bool,
        multiscale: bool,
        tera_shell: bool,
        is_crit: bool,
    }

    let mut after_thresh: Vec<ThreshEntry> = Vec::with_capacity(need_damage.len());
    for b in need_damage {
        let (has_pinch, atk_ab_active, mold_breaker) = {
            let atk = &b.state.sides[atk_side].pokemon[atk_idx];
            let atk_ab = active_ability_spec_ctx(ctx, atk_sp, atk);
            let (mtype, _) = resolve_move_type(ctx, &b.state, &b.transient, atk_side, atk_idx, mv);
            (
                atk.ability_active && !atk.gastro_acid && has_pinch_boost(atk_ab, mtype),
                atk.ability_active && !atk.gastro_acid,
                atk.ability_active && !atk.gastro_acid && atk_ab.has_flag(ability_flag::MOLD_BREAKER),
            )
        };
        let _ = atk_ab_active;
        let mut sub: SmallVec<[(WorkingBranch, bool); 2]> = SmallVec::new();
        if has_pinch {
            let sp = split_branch_by_threshold(
                b, atk_side, atk_idx, atk_sp.max_hp, HpThreshold::ThirdOrLess, scratch,
            );
            if let Some(m) = sp.matched { sub.push((m, true)); }
            if let Some(u) = sp.unmatched { sub.push((u, false)); }
        } else {
            sub.push((b, false));
        }

        for (sb, pinch) in sub {
            let (has_ms, has_ts) = {
                let def = &sb.state.sides[target_side].pokemon[target_idx];
                let def_ab = active_ability_spec_ctx(ctx, def_sp, def);
                let ok = def.ability_active && !def.gastro_acid && !mold_breaker;
                (
                    ok && def_ab.has_flag(ability_flag::MULTISCALE),
                    ok && def_ab.has_flag(ability_flag::TERA_SHELL),
                )
            };
            if has_ms || has_ts {
                let sp = split_branch_by_threshold(
                    sb, target_side, target_idx, def_sp.max_hp, HpThreshold::FullHp, scratch,
                );
                if let Some(m) = sp.matched {
                    after_thresh.push(ThreshEntry {
                        b: m, pinch, multiscale: has_ms, tera_shell: has_ts, is_crit: false,
                    });
                }
                if let Some(u) = sp.unmatched {
                    after_thresh.push(ThreshEntry {
                        b: u, pinch, multiscale: false, tera_shell: false, is_crit: false,
                    });
                }
            } else {
                after_thresh.push(ThreshEntry {
                    b: sb, pinch, multiscale: false, tera_shell: false, is_crit: false,
                });
            }
        }
    }

    // 3. Crit fork
    let no_crit_move = mv.fixed_damage_kind != 0
        || matches!(
            mv.special_kind,
            MoveSpecialKind::HalfHp
                | MoveSpecialKind::Endeavor
                | MoveSpecialKind::FinalGambit
                | MoveSpecialKind::Ohko
                | MoveSpecialKind::Counter
                | MoveSpecialKind::MirrorCoat
                | MoveSpecialKind::MetalBurst
        );

    let mut after_crit: Vec<ThreshEntry> = Vec::with_capacity(after_thresh.len() * 2);
    for mut entry in after_thresh {
        let mut crit_ratio: i32 = if no_crit_move { 0 } else { mv.crit_ratio as i32 };
        if crit_ratio > 0 {
            let atk = &entry.b.state.sides[atk_side].pokemon[atk_idx];
            let def = &entry.b.state.sides[target_side].pokemon[target_idx];
            let atk_ab = active_ability_spec_ctx(ctx, atk_sp, atk);
            let def_ab = active_ability_spec_ctx(ctx, def_sp, def);
            let atk_ab_active = atk.ability_active && !atk.gastro_acid;
            let mold_breaker = atk_ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER);
            if atk.focus_energy { crit_ratio += 2; }
            if atk.dragon_cheer > 0 { crit_ratio += atk.dragon_cheer as i32; }
            if atk_ab_active && atk_ab.has_flag(ability_flag::SUPER_LUCK) { crit_ratio += 1; }
            if is_item_effect_active(&entry.b.state, atk_sp, atk)
                && active_item_spec(atk_sp, atk).archetype == ItemArchetype::ScopeLens
            {
                crit_ratio += 1;
            }
            if atk_ab_active
                && atk_ab.has_flag(ability_flag::MERCILESS)
                && matches!(def.status, StatusId::Psn | StatusId::Tox)
            {
                crit_ratio = 4;
            }
            if def.ability_active
                && !def.gastro_acid
                && !mold_breaker
                && def_ab.has_flag(ability_flag::BATTLE_ARMOR)
            {
                crit_ratio = 0;
            }
        }
        let denom = GEN9_CRIT_DENOM[crit_ratio.clamp(0, 4) as usize];
        if denom == 0 {
            entry.is_crit = false;
            after_crit.push(entry);
        } else if denom == 1 {
            entry.is_crit = true;
            after_crit.push(entry);
        } else {
            let p_crit = 1.0 / (denom as f64);
            let mut crit_b = entry.b.clone();
            crit_b.prob = entry.b.prob * p_crit;
            entry.b.prob *= 1.0 - p_crit;
            after_crit.push(ThreshEntry {
                b: entry.b, pinch: entry.pinch, multiscale: entry.multiscale,
                tera_shell: entry.tera_shell, is_crit: false,
            });
            after_crit.push(ThreshEntry {
                b: crit_b, pinch: entry.pinch, multiscale: entry.multiscale,
                tera_shell: entry.tera_shell, is_crit: true,
            });
        }
    }

    // 4. Damage rolls + Substitute + Focus Sash/Sturdy + Recoil/Drain + KO & Surviving hit triggers
    let has_joint_coupling = mv.recoil_num > 0 || mv.drain_num > 0;
    let mut after_damage: Vec<WorkingBranch> = Vec::with_capacity(after_crit.len() * 2);

    for entry in after_crit {
        let mut b = entry.b;
        let (eff_type, eff_immune, eff_type_mod, resist_berry, mold_breaker, atk_ab, def_ab) = {
            let atk = &b.state.sides[atk_side].pokemon[atk_idx];
            let def = &b.state.sides[target_side].pokemon[target_idx];
            let atk_ab = *active_ability_spec_ctx(ctx, atk_sp, atk);
            let def_ab = *active_ability_spec_ctx(ctx, def_sp, def);
            let atk_ab_active = atk.ability_active && !atk.gastro_acid;
            let mb = atk_ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER);
            let (mtype, _) = resolve_move_type(ctx, &b.state, &b.transient, atk_side, atk_idx, mv);
            let def_roost = get_slot_trans(&b.state, &b.transient, target_side, target_idx).roosted;
            let (imm, tmod) = type_effectiveness(
                ctx, mtype, active_types(def_sp, def, def_roost),
                atk_ab_active && atk_ab.has_flag(ability_flag::SCRAPPY), mv.special_kind,
            );
            let etmod = if entry.tera_shell
                && def.ability_active
                && !def.gastro_acid
                && !mb
                && def_ab.has_flag(ability_flag::TERA_SHELL)
            {
                -1
            } else {
                tmod
            };
            let dit = active_item_spec(def_sp, def);
            let rb = is_item_effect_active(&b.state, def_sp, def)
                && !is_unnerved(ctx, &b.state, target_side)
                && dit.archetype == ItemArchetype::ResistBerry
                && dit.affected_type == mtype
                && (etmod > 0 || mtype == TypeId::Normal);
            (mtype, imm, etmod, rb, mb, atk_ab, def_ab)
        };
        if eff_immune {
            after_damage.push(b);
            continue;
        }
        let _ = eff_type_mod;

        // Compute rolls (special direct HP moves or standard 16-roll damage calc)
        let mut rolls_buf = [0u16; 16];
        let rolls_len: usize;
        let mut hit_type_mod: i8 = 0;
        match mv.special_kind {
            MoveSpecialKind::Ohko => {
                rolls_buf[0] = def_sp.max_hp;
                rolls_len = 1;
            }
            MoveSpecialKind::Counter => {
                let tr = get_slot_trans(&b.state, &b.transient, atk_side, atk_idx);
                if tr.damaged_this_turn == 0 || tr.damaged_category != 1 {
                    after_damage.push(b);
                    continue;
                }
                rolls_buf[0] = tr.damaged_this_turn.saturating_mul(2);
                rolls_len = 1;
            }
            MoveSpecialKind::MirrorCoat => {
                let tr = get_slot_trans(&b.state, &b.transient, atk_side, atk_idx);
                if tr.damaged_this_turn == 0 || tr.damaged_category != 2 {
                    after_damage.push(b);
                    continue;
                }
                rolls_buf[0] = tr.damaged_this_turn.saturating_mul(2);
                rolls_len = 1;
            }
            MoveSpecialKind::MetalBurst => {
                let tr = get_slot_trans(&b.state, &b.transient, atk_side, atk_idx);
                if tr.damaged_this_turn == 0 {
                    after_damage.push(b);
                    continue;
                }
                rolls_buf[0] = (((tr.damaged_this_turn as u32) * 3) / 2).max(1) as u16;
                rolls_len = 1;
            }
            MoveSpecialKind::HalfHp => {
                let dhp = b.state.sides[target_side].pokemon[target_idx].hp;
                rolls_buf[0] = (dhp / 2).max(1);
                rolls_len = 1;
            }
            MoveSpecialKind::Endeavor => {
                let ahp = b.state.sides[atk_side].pokemon[atk_idx].hp;
                let dhp = b.state.sides[target_side].pokemon[target_idx].hp;
                if dhp <= ahp {
                    after_damage.push(b);
                    continue;
                }
                rolls_buf[0] = dhp - ahp;
                rolls_len = 1;
            }
            MoveSpecialKind::FinalGambit => {
                rolls_buf[0] = b.state.sides[atk_side].pokemon[atk_idx].hp;
                rolls_len = 1;
            }
            _ => {
                let res = get_or_compute_damage_rolls(
                    &mut scratch.damage_cache, ctx, &b.state, &b.transient,
                    atk_side, atk_idx, target_side, target_idx, mv,
                    DamageRollOptions {
                        is_crit: entry.is_crit,
                        is_spread: opts.is_spread,
                        pinch_active: entry.pinch,
                        multiscale_active: entry.multiscale,
                        bypass_protect: opts.bypass_protect,
                        resist_berry_active: resist_berry,
                        analytic_boost: opts.analytic_boost,
                        fickle_double: opts.fickle_double,
                        base_power_override: opts.base_power_override,
                        category_override: opts.category_override,
                        contact_override: opts.contact_override,
                        parental_bond_second_hit: opts.parental_bond_second_hit,
                        tera_shell_active: entry.tera_shell,
                    },
                );
                if res.immune || res.rolls_len == 0 {
                    after_damage.push(b);
                    continue;
                }
                rolls_buf = res.rolls;
                rolls_len = res.rolls_len as usize;
                if mv.fixed_damage_kind == 0 {
                    hit_type_mod = res.type_mod;
                }
            }
        }
        let rolls = &rolls_buf[..rolls_len];
        let roll_prob = 1.0 / (rolls_len as f64);
        any_hit_landed = true;

        // Consume Charge / Resist Berry / Normal Gem
        if b.state.sides[atk_side].pokemon[atk_idx].charged
            && eff_type == TypeId::Electric
            && opts.is_final_hit
        {
            b.state.sides[atk_side].pokemon[atk_idx].charged = false;
        }
        if resist_berry {
            consume_item(ctx, &mut b.state, target_side, target_idx, true, scratch);
        }
        if eff_type == TypeId::Normal
            && is_item_effect_active(&b.state, atk_sp, &b.state.sides[atk_side].pokemon[atk_idx])
            && active_item_spec(atk_sp, &b.state.sides[atk_side].pokemon[atk_idx]).archetype
                == ItemArchetype::NormalGem
        {
            consume_item(ctx, &mut b.state, atk_side, atk_idx, false, scratch);
        }

        // Substitute absorption
        let atk_ab_active = b.state.sides[atk_side].pokemon[atk_idx].ability_active
            && !b.state.sides[atk_side].pokemon[atk_idx].gastro_acid;
        let bypass_sub = (mv.flags & move_flag::BYPASS_SUB) != 0
            || (atk_ab_active
                && (atk_ab.has_flag(ability_flag::INFILTRATOR)
                    || (ctx.ruleset.stalwart_bypasses_sub
                        && atk_ab.has_flag(ability_flag::STALWART))));
        let sub_hp = b.state.sides[target_side].pokemon[target_idx].substitute_hp;
        if sub_hp > 0 && !bypass_sub {
            let mut grouped: FxHashMap<u16, f64> = FxHashMap::default();
            for &d in rolls {
                *grouped.entry(sub_hp.saturating_sub(d)).or_insert(0.0) += roll_prob;
            }
            for (rem, pr) in grouped {
                let mut child = b.clone();
                child.prob = b.prob * pr;
                child.state.sides[target_side].pokemon[target_idx].substitute_hp = rem;
                if opts.is_final_hit {
                    apply_final_hit_field_effects(&mut child, target_side, mv);
                }
                after_damage.push(child);
            }
            continue;
        }

        // Pre-damage splits: Sash/Sturdy (full HP) & Berserk/Emergency Exit (>50% HP)
        let def_p = &b.state.sides[target_side].pokemon[target_idx];
        let def_ab_active = def_p.ability_active && !def_p.gastro_acid && !mold_breaker;
        let half_hp = def_sp.max_hp / 2;
        let berserk_elig = def_ab_active && def_ab.has_flag(ability_flag::BERSERK) && hp_max(def_p) > half_hp;
        let ee_elig = def_ab_active
            && def_ab.has_flag(ability_flag::EMERGENCY_EXIT)
            && hp_max(def_p) > half_hp
            && !legal_bench_switches(&b.state.sides[target_side]).is_empty();
        let half_elig = berserk_elig || ee_elig;
        let innards_elig = def_ab_active && def_ab.has_flag(ability_flag::INNARDS_OUT);
        let pre_hp_innards = def_p.hp;
        let has_sash = is_item_effect_active(&b.state, def_sp, def_p)
            && active_item_spec(def_sp, def_p).archetype == ItemArchetype::FocusSash;
        let has_sturdy = def_ab_active && def_ab.has_flag(ability_flag::STURDY);
        let can_survive_1 = (has_sash || has_sturdy) && hp_max(def_p) == def_sp.max_hp;
        let liquid_ooze = def_ab_active && def_ab.has_flag(ability_flag::LIQUID_OOZE);
        let rock_head = atk_ab_active && atk_ab.has_flag(ability_flag::ROCK_HEAD);
        let cat_code: u8 = if opts.category_override.unwrap_or(mv.category) == MoveCategory::Physical { 1 } else { 2 };

        let mut pre_list: SmallVec<[(WorkingBranch, bool, bool); 2]> = SmallVec::new();
        if can_survive_1 {
            let sp = split_branch_by_threshold(
                b, target_side, target_idx, def_sp.max_hp, HpThreshold::FullHp, scratch,
            );
            if let Some(m) = sp.matched { pre_list.push((m, true, true)); }
            if let Some(u) = sp.unmatched {
                let above = hp_min(&u.state.sides[target_side].pokemon[target_idx]) > half_hp;
                pre_list.push((u, false, above));
            }
        } else if half_elig && hp_min(def_p) <= half_hp {
            let sp = split_branch_by_hp_predicate(b, target_side, target_idx, scratch, |hp| hp > half_hp);
            if let Some(m) = sp.matched { pre_list.push((m, false, true)); }
            if let Some(u) = sp.unmatched { pre_list.push((u, false, false)); }
        } else {
            let above = hp_min(def_p) > half_hp;
            pre_list.push((b, false, above));
        }

        for (mut pre_b, at_full_hp, was_above_half) in pre_list {
            let mut target_branches: Vec<WorkingBranch> = Vec::with_capacity(4);
            let enduring = get_slot_trans(&pre_b.state, &pre_b.transient, target_side, target_idx).enduring;

            if has_joint_coupling {
                let def_reads = poke_reads_exact_damage(ctx, target_side, target_idx);
                let hp_entries: SmallVec<[HpEntry; 16]> = match pre_b.state.sides[target_side].pokemon[target_idx].hp_dist {
                    Some(ref d) => d.iter().copied().collect(),
                    None => {
                        let mut v = SmallVec::new();
                        v.push(HpEntry { hp: pre_b.state.sides[target_side].pokemon[target_idx].hp, prob: 1.0 });
                        v
                    }
                };
                let max_heal: i32 = if !pre_b.state.sides[atk_side].pokemon[atk_idx].fainted {
                    atk_sp.max_hp.saturating_sub(hp_min(&pre_b.state.sides[atk_side].pokemon[atk_idx])) as i32
                } else { 0 };
                let has_big_root = is_item_effect_active(&pre_b.state, atk_sp, &pre_b.state.sides[atk_side].pokemon[atk_idx])
                    && active_item_spec(atk_sp, &pre_b.state.sides[atk_side].pokemon[atk_idx]).archetype == ItemArchetype::BigRoot;

                struct JointGroup { dealt: u16, prob: f64, def_hp: FxHashMap<u16, f64> }
                let mut groups: FxHashMap<(i32, bool, bool, u16), JointGroup> = FxHashMap::default();
                for he in &hp_entries {
                    for &d in rolls {
                        let mut dealt = he.hp.min(d);
                        let mut new_hp = he.hp - dealt;
                        let mut sash_used = false;
                        if (at_full_hp || enduring) && d >= he.hp && (enduring || he.hp == def_sp.max_hp) {
                            dealt = he.hp.saturating_sub(1);
                            new_hp = 1;
                            sash_used = !enduring && !has_sturdy && has_sash;
                        }
                        let mut atk_delta: i32 = 0;
                        if mv.recoil_num > 0 && !rock_head {
                            let rec = js_round((dealt as f64) * (mv.recoil_num as f64) / (mv.recoil_den.max(1) as f64)).max(1) as i32;
                            atk_delta = -rec;
                        } else if mv.drain_num > 0 {
                            let mut heal = js_round((dealt as f64) * (mv.drain_num as f64) / (mv.drain_den.max(1) as f64)).max(1);
                            if has_big_root { heal = poke_round(ctx.trunc_bits, heal, 5324.0, 4096.0); }
                            atk_delta = if liquid_ooze { -(heal as i32) } else if !def_reads { (heal as i32).min(max_heal) } else { heal as i32 };
                        }
                        let is_ko = new_hp == 0;
                        let key = (atk_delta, sash_used, is_ko, if def_reads { new_hp } else { 0 });
                        let pr = he.prob * roll_prob;
                        let g = groups.entry(key).or_insert_with(|| JointGroup { dealt, prob: 0.0, def_hp: FxHashMap::default() });
                        g.prob += pr;
                        if dealt > g.dealt { g.dealt = dealt; }
                        *g.def_hp.entry(new_hp).or_insert(0.0) += pr;
                    }
                }
                for ((atk_delta, sash_used, is_ko, _), g) in groups {
                    let mut child = pre_b.clone();
                    child.prob = pre_b.prob * g.prob;
                    {
                        let dp = &mut child.state.sides[target_side].pokemon[target_idx];
                        if is_ko {
                            dp.hp = 0; dp.hp_dist = None; dp.fainted = true;
                        } else {
                            let entries: SmallVec<[HpEntry; 16]> = g.def_hp.into_iter().map(|(hp, w)| HpEntry { hp, prob: w / g.prob }).collect();
                            set_normalized_hp_dist(dp, &entries, scratch);
                        }
                        dp.times_attacked = dp.times_attacked.saturating_add(1);
                    }
                    record_damage_transient(&mut child, target_side, target_idx, g.dealt, cat_code, atk_side, opts.target_slot);
                    if sash_used { consume_item(ctx, &mut child.state, target_side, target_idx, false, scratch); }
                    if atk_delta < 0 {
                        target_branches.extend(apply_fixed_damage_with_thresholds(
                            ctx, child, atk_side, atk_idx, (-atk_delta) as u16, true, liquid_ooze, scratch,
                        ));
                    } else if atk_delta > 0 {
                        crate::engine::branch::apply_heal_to_hp(
                            &mut child.state.sides[atk_side].pokemon[atk_idx], atk_sp.max_hp, atk_delta as u16, scratch,
                        );
                        target_branches.push(child);
                    } else {
                        target_branches.push(child);
                    }
                }
            } else if at_full_hp {
                let mut normal_entries: SmallVec<[HpEntry; 16]> = SmallVec::new();
                let (mut normal_prob, mut sash_prob) = (0.0f64, 0.0f64);
                for &d in rolls {
                    if d >= def_sp.max_hp {
                        sash_prob += roll_prob;
                    } else {
                        normal_entries.push(HpEntry { hp: def_sp.max_hp - d, prob: roll_prob });
                        normal_prob += roll_prob;
                    }
                }
                if normal_prob > EPS {
                    let mut child = pre_b.clone();
                    child.prob = pre_b.prob * normal_prob;
                    let dp = &mut child.state.sides[target_side].pokemon[target_idx];
                    dp.times_attacked = dp.times_attacked.saturating_add(1);
                    set_normalized_hp_dist(dp, &normal_entries, scratch);
                    record_damage_transient(&mut child, target_side, target_idx, rolls[rolls_len - 1], cat_code, atk_side, opts.target_slot);
                    target_branches.push(child);
                }
                if sash_prob > EPS {
                    let mut child = pre_b;
                    child.prob *= sash_prob;
                    {
                        let dp = &mut child.state.sides[target_side].pokemon[target_idx];
                        dp.hp = 1; dp.hp_dist = None; dp.fainted = false;
                        dp.times_attacked = dp.times_attacked.saturating_add(1);
                    }
                    record_damage_transient(&mut child, target_side, target_idx, def_sp.max_hp.saturating_sub(1), cat_code, atk_side, opts.target_slot);
                    if !has_sturdy && has_sash {
                        consume_item(ctx, &mut child.state, target_side, target_idx, false, scratch);
                    }
                    target_branches.push(child);
                }
            } else {
                let min_hp = if enduring { 1 } else { 0 };
                if rolls_len == 16 {
                    apply_damage_rolls_to_hp(
                        &mut pre_b.state.sides[target_side].pokemon[target_idx], &rolls_buf, min_hp, scratch,
                    );
                } else {
                    let dmg = rolls[0];
                    let dp = &mut pre_b.state.sides[target_side].pokemon[target_idx];
                    match dp.hp_dist {
                        Some(ref dist) => {
                            let entries: SmallVec<[HpEntry; 16]> = dist.iter().map(|e| HpEntry {
                                hp: e.hp.saturating_sub(dmg).max(min_hp), prob: e.prob,
                            }).collect();
                            set_normalized_hp_dist(dp, &entries, scratch);
                        }
                        None => {
                            dp.hp = dp.hp.saturating_sub(dmg).max(min_hp);
                            dp.fainted = dp.hp == 0;
                        }
                    }
                }
                pre_b.state.sides[target_side].pokemon[target_idx].times_attacked =
                    pre_b.state.sides[target_side].pokemon[target_idx].times_attacked.saturating_add(1);
                record_damage_transient(&mut pre_b, target_side, target_idx, rolls[0], cat_code, atk_side, opts.target_slot);
                target_branches.push(pre_b);
            }

            // 5. Split KO vs surviving and run post-hit triggers
            for tb in target_branches {
                let ko_split = split_branch_by_threshold(
                    tb, target_side, target_idx, def_sp.max_hp, HpThreshold::Ko, scratch,
                );
                if let Some(mut ko_b) = ko_split.matched {
                    let was_dbond = ko_b.state.sides[target_side].pokemon[target_idx].destiny_bond;
                    {
                        let pk = &mut ko_b.state.sides[target_side].pokemon[target_idx];
                        pk.fainted = true; pk.hp = 0; pk.hp_dist = None;
                    }
                    if opts.is_final_hit {
                        apply_final_hit_field_effects(&mut ko_b, target_side, mv);
                    }
                    if ko_b.state.sides[target_side].pokemon[target_idx].ability_active
                        && !ko_b.state.sides[target_side].pokemon[target_idx].gastro_acid
                        && def_ab.has_flag(ability_flag::TOXIC_DEBRIS)
                        && opts.category_override.unwrap_or(mv.category) == MoveCategory::Physical
                    {
                        ko_b.state.sides[atk_side].toxic_spikes = (ko_b.state.sides[atk_side].toxic_spikes + 1).min(2);
                    }
                    let mut ko_list = apply_contact_punish(
                        ctx, vec![ko_b], atk_side, atk_idx, target_side, target_idx, mv, true, opts.contact_override, scratch,
                    );
                    if innards_elig && pre_hp_innards > 0 {
                        let mut next_io = Vec::with_capacity(ko_list.len());
                        for kb in ko_list {
                            for mut r in apply_fixed_damage_with_thresholds(ctx, kb, atk_side, atk_idx, pre_hp_innards, true, true, scratch) {
                                check_ended(&mut r.state, Some(target_side as u8));
                                next_io.push(r);
                            }
                        }
                        ko_list = next_io;
                    }
                    if was_dbond && target_side != atk_side {
                        for kb in &mut ko_list {
                            let ap = &mut kb.state.sides[atk_side].pokemon[atk_idx];
                            if !ap.fainted {
                                ap.hp = 0; ap.hp_dist = None; ap.fainted = true;
                                check_ended(&mut kb.state, Some(target_side as u8));
                            }
                        }
                    }
                    ko_list = apply_cursed_body(ctx, ko_list, atk_side, atk_idx, target_side, target_idx, mv, opts.move_index);
                    for kb in &mut ko_list {
                        kb.state.sides[target_side].pokemon[target_idx].illusion_active = false;
                        award_ko_abilities(ctx, kb, atk_side, atk_idx, scratch);
                        if mv.special_kind == MoveSpecialKind::FellStinger
                            && !kb.state.sides[atk_side].pokemon[atk_idx].fainted
                        {
                            apply_stat_boost(ctx, kb, atk_side, atk_idx, 0, 3, false, false, None, true, scratch);
                        }
                    }
                    after_damage.extend(ko_list);
                }

                if let Some(surv_b) = ko_split.unmatched {
                    let surv_list = run_surviving_hit_triggers(
                        ctx, surv_b, atk_side, atk_idx, target_side, target_idx, mv,
                        opts, eff_type, hit_type_mod, entry.is_crit, mold_breaker,
                        half_elig && was_above_half, berserk_elig, ee_elig, scratch,
                    );
                    after_damage.extend(surv_list);
                }
            }
        }
    }

    let mut all = after_disguise;
    all.extend(after_damage);
    HitResult {
        branches: merge_active_branches(ctx, all, scratch),
        any_hit_landed,
    }
}

#[inline]
fn record_damage_transient(
    b: &mut WorkingBranch,
    target_side: usize,
    target_idx: usize,
    dealt: u16,
    cat_code: u8,
    atk_side: usize,
    target_slot: usize,
) {
    if let Some(sl) = slot_of_poke(&b.state, target_side, target_idx) {
        let tr = &mut b.transient[target_side].slots[sl];
        tr.damaged_this_turn = dealt;
        tr.damaged_category = cat_code;
        tr.damaged_by_side = atk_side as i8;
        tr.damaged_by_slot = target_slot as i8;
    }
}

#[inline]
fn apply_final_hit_field_effects(b: &mut WorkingBranch, target_side: usize, mv: &MoveSpec) {
    match mv.special_kind {
        MoveSpecialKind::CeaselessEdge => {
            b.state.sides[target_side].spikes = (b.state.sides[target_side].spikes + 1).min(3);
        }
        MoveSpecialKind::StoneAxe => {
            b.state.sides[target_side].stealth_rock = true;
        }
        MoveSpecialKind::IceSpinner | MoveSpecialKind::SteelRoller => {
            b.state.field.terrain = TerrainId::None;
            b.state.field.terrain_turns = 0;
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_cursed_body(
    ctx: &StaticContext,
    batch: Vec<WorkingBranch>,
    atk_side: usize,
    atk_idx: usize,
    target_side: usize,
    target_idx: usize,
    mv: &MoveSpec,
    opt_move_idx: i8,
) -> Vec<WorkingBranch> {
    let def_sp = &ctx.sides[target_side].team[target_idx];
    let mut out = Vec::with_capacity(batch.len());
    for mut b in batch {
        let dp = &b.state.sides[target_side].pokemon[target_idx];
        let ap = &b.state.sides[atk_side].pokemon[atk_idx];
        let d_ab = active_ability_spec_ctx(ctx, def_sp, dp);
        let move_idx = if opt_move_idx >= 0 { opt_move_idx } else { ap.last_move_idx };
        let aroma = side_has_active_ability_flag(ctx, &b.state, atk_side, ability_flag::AROMA_VEIL);
        if dp.ability_active
            && !dp.gastro_acid
            && d_ab.has_flag(ability_flag::CURSED_BODY)
            && !ap.fainted
            && ap.disabled_turns == 0
            && move_idx >= 0
            && mv.id_hash != id_hash::STRUGGLE
            && !aroma
        {
            let mut proc_b = b.clone();
            proc_b.prob = b.prob * 0.3;
            proc_b.state.sides[atk_side].pokemon[atk_idx].disabled_move_idx = move_idx;
            proc_b.state.sides[atk_side].pokemon[atk_idx].disabled_turns = 4;
            b.prob *= 0.7;
            out.push(b);
            out.push(proc_b);
        } else {
            out.push(b);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn run_surviving_hit_triggers(
    ctx: &StaticContext,
    mut b: WorkingBranch,
    atk_side: usize,
    atk_idx: usize,
    target_side: usize,
    target_idx: usize,
    mv: &MoveSpec,
    opts: HitExecutionOpts,
    eff_type: TypeId,
    hit_type_mod: i8,
    is_crit: bool,
    mold_breaker: bool,
    check_half_drop: bool,
    berserk_elig: bool,
    ee_elig: bool,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let def_sp = &ctx.sides[target_side].team[target_idx];
    let eff_cat = opts.category_override.unwrap_or(mv.category);

    // Focus Punch lost + Air Balloon / Weakness Policy
    if let Some(sl) = slot_of_poke(&b.state, target_side, target_idx) {
        if b.transient[target_side].slots[sl].focus_punch_ready {
            b.transient[target_side].slots[sl].focus_punch_lost = true;
        }
    }
    b.state.sides[target_side].pokemon[target_idx].illusion_active = false;
    {
        let dp = &b.state.sides[target_side].pokemon[target_idx];
        if dp.item_active && is_item_effect_active(&b.state, def_sp, dp) {
            match active_item_spec(def_sp, dp).archetype {
                ItemArchetype::AirBalloon => {
                    consume_item(ctx, &mut b.state, target_side, target_idx, false, scratch);
                }
                ItemArchetype::WeaknessPolicy if hit_type_mod > 0 => {
                    consume_item(ctx, &mut b.state, target_side, target_idx, false, scratch);
                    apply_stat_boost(ctx, &mut b, target_side, target_idx, 0, 2, false, false, None, true, scratch);
                    apply_stat_boost(ctx, &mut b, target_side, target_idx, 2, 2, false, false, None, true, scratch);
                }
                _ => {}
            }
        }
    }

    // Defender onDamagingHit abilities
    let def_ab = *active_ability_spec_ctx(ctx, def_sp, &b.state.sides[target_side].pokemon[target_idx]);
    if b.state.sides[target_side].pokemon[target_idx].ability_active
        && !b.state.sides[target_side].pokemon[target_idx].gastro_acid
    {
        if def_ab.has_flag(ability_flag::STAMINA) {
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 1, 1, false, false, None, true, scratch);
        }
        if def_ab.has_flag(ability_flag::WATER_COMPACTION) && eff_type == TypeId::Water {
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 1, 2, false, false, None, true, scratch);
        }
        if def_ab.has_flag(ability_flag::WEAK_ARMOR) && eff_cat == MoveCategory::Physical {
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 1, -1, false, false, None, true, scratch);
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 4, 2, false, false, None, true, scratch);
        }
        if def_ab.has_flag(ability_flag::JUSTIFIED) && eff_type == TypeId::Dark {
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 0, 1, false, false, None, true, scratch);
        }
        if def_ab.has_flag(ability_flag::ANGER_POINT) && is_crit {
            b.state.sides[target_side].pokemon[target_idx].boosts[0] = 6;
        }
        if def_ab.has_flag(ability_flag::ELECTROMORPHOSIS) {
            b.state.sides[target_side].pokemon[target_idx].charged = true;
        }
        if def_ab.has_flag(ability_flag::RATTLED)
            && matches!(eff_type, TypeId::Bug | TypeId::Dark | TypeId::Ghost)
        {
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 4, 1, false, false, None, true, scratch);
        }
        if def_ab.has_flag(ability_flag::THERMAL_EXCHANGE) && eff_type == TypeId::Fire {
            apply_stat_boost(ctx, &mut b, target_side, target_idx, 0, 1, false, false, None, true, scratch);
        }
        if def_ab.has_flag(ability_flag::SAND_SPIT) {
            set_weather(ctx, &mut b.state, crate::context::WeatherId::Sand, target_side, target_idx);
        }
        if def_ab.has_flag(ability_flag::SEED_SOWER) {
            set_terrain(ctx, &mut b.state, TerrainId::Grassy, target_side, target_idx, scratch);
        }
        if def_ab.has_flag(ability_flag::TOXIC_DEBRIS) && eff_cat == MoveCategory::Physical {
            b.state.sides[atk_side].toxic_spikes = (b.state.sides[atk_side].toxic_spikes + 1).min(2);
        }
    }

    let mut surv = vec![b];

    // Berserk / Emergency Exit <= 50% threshold split
    if check_half_drop {
        let mut next = Vec::with_capacity(surv.len() * 2);
        for sb in surv {
            let sp = split_branch_by_threshold(sb, target_side, target_idx, def_sp.max_hp, HpThreshold::HalfOrLess, scratch);
            if let Some(mut m) = sp.matched {
                if berserk_elig {
                    apply_stat_boost(ctx, &mut m, target_side, target_idx, 2, 1, false, false, None, true, scratch);
                }
                if ee_elig {
                    if let Some(sl) = slot_of_poke(&m.state, target_side, target_idx) {
                        m.transient[target_side].slots[sl].emergency_exit_triggered = true;
                    }
                }
                next.push(m);
            }
            if let Some(u) = sp.unmatched { next.push(u); }
        }
        surv = next;
    }

    surv = apply_cursed_body(ctx, surv, atk_side, atk_idx, target_side, target_idx, mv, opts.move_index);

    // Champions Spicy Spray
    if def_ab.has_flag(ability_flag::SPICY_SPRAY) {
        let mut next = Vec::with_capacity(surv.len());
        for sb in surv {
            let dp = &sb.state.sides[target_side].pokemon[target_idx];
            if dp.ability_active && !dp.gastro_acid {
                next.extend(inflict_status_ext(
                    ctx, sb, atk_side, atk_idx, StatusId::Brn, false, Some((target_side, target_idx)), true, false, scratch,
                ));
            } else {
                next.push(sb);
            }
        }
        surv = next;
    }

    surv = apply_contact_punish(ctx, surv, atk_side, atk_idx, target_side, target_idx, mv, false, opts.contact_override, scratch);

    // Knock Off / Bug Bite (StealBerry) / move-specific on-hit effects
    for sb in &mut surv {
        let atk_alive = !sb.state.sides[atk_side].pokemon[atk_idx].fainted;
        let def_alive = !sb.state.sides[target_side].pokemon[target_idx].fainted;
        if (mv.flags & move_flag::KNOCK_OFF) != 0
            && atk_alive && def_alive
            && can_remove_item(ctx, &sb.state, target_side, target_idx, !mold_breaker)
        {
            consume_item(ctx, &mut sb.state, target_side, target_idx, false, scratch);
        }
        if mv.special_kind == MoveSpecialKind::StealBerry
            && atk_alive && def_alive
            && can_remove_item(ctx, &sb.state, target_side, target_idx, !mold_breaker)
        {
            let tit = *active_item_spec(def_sp, &sb.state.sides[target_side].pokemon[target_idx]);
            if tit.is_berry {
                let dp = &mut sb.state.sides[target_side].pokemon[target_idx];
                dp.item_active = false;
                dp.item_override_kind = 1;
                dp.item_override_hash = 0;
                eat_berry_effect(ctx, &mut sb.state, atk_side, atk_idx, &tit, scratch);
            }
        }
        if !sb.state.sides[target_side].pokemon[target_idx].fainted {
            let dp = &mut sb.state.sides[target_side].pokemon[target_idx];
            if (mv.flags & move_flag::CURES_BURN) != 0 && dp.status == StatusId::Brn {
                dp.status = StatusId::None; dp.status_turns = 0;
            }
            match mv.special_kind {
                MoveSpecialKind::ThroatChop => dp.throat_chop_turns = 2,
                MoveSpecialKind::ClearSmog => dp.boosts = [0; 7],
                MoveSpecialKind::SmackDown => dp.smacked_down = true,
                MoveSpecialKind::SyrupBomb => dp.syrup_bomb_turns = 3,
                _ => {}
            }
            if mv.id_hash == id_hash::JAW_LOCK {
                let atk_g = has_type(active_types(atk_sp, &sb.state.sides[atk_side].pokemon[atk_idx], false), TypeId::Ghost);
                let def_g = has_type(active_types(def_sp, &sb.state.sides[target_side].pokemon[target_idx], false), TypeId::Ghost);
                if !atk_g && !def_g && !sb.state.sides[atk_side].pokemon[atk_idx].trapped && !sb.state.sides[target_side].pokemon[target_idx].trapped {
                    sb.state.sides[target_side].pokemon[target_idx].trapped = true;
                    sb.state.sides[atk_side].pokemon[atk_idx].trapped = true;
                }
            }
            if opts.is_final_hit {
                apply_final_hit_field_effects(sb, target_side, mv);
            }
        }
    }

    if mv.special_kind == MoveSpecialKind::PartialTrap && opts.is_final_hit {
        let mut next = Vec::with_capacity(surv.len() * 2);
        for mut sb in surv {
            let dp = &sb.state.sides[target_side].pokemon[target_idx];
            if !dp.fainted && dp.partial_trap_turns == 0 {
                let mut b6 = sb.clone();
                sb.prob *= 0.5;
                b6.prob *= 0.5;
                sb.state.sides[target_side].pokemon[target_idx].partial_trap_turns = 5;
                b6.state.sides[target_side].pokemon[target_idx].partial_trap_turns = 6;
                next.push(sb);
                next.push(b6);
            } else {
                next.push(sb);
            }
        }
        surv = next;
    }

    // Sitrus / Oran Berry check
    let mut after_sitrus = Vec::with_capacity(surv.len());
    for sb in surv {
        after_sitrus.extend(maybe_trigger_sitrus(ctx, sb, target_side, target_idx, scratch));
    }
    surv = after_sitrus;

    // Secondaries (suppressed by Sheer Force or Shield Dust)
    let atk_ab = *active_ability_spec_ctx(ctx, atk_sp, &surv[0].state.sides[atk_side].pokemon[atk_idx]);
    let sheer_force = surv[0].state.sides[atk_side].pokemon[atk_idx].ability_active
        && !surv[0].state.sides[atk_side].pokemon[atk_idx].gastro_acid
        && atk_ab.has_flag(ability_flag::SHEER_FORCE)
        && (!mv.secondaries.is_empty() || mv.special_kind == MoveSpecialKind::TriAttack);
    let shield_dust = surv[0].state.sides[target_side].pokemon[target_idx].ability_active
        && !surv[0].state.sides[target_side].pokemon[target_idx].gastro_acid
        && !mold_breaker
        && def_ab.has_flag(ability_flag::SHIELD_DUST);
    if (opts.is_final_hit || opts.run_secondaries_on_every_hit) && !sheer_force && !shield_dust {
        let mut next = Vec::with_capacity(surv.len());
        for sb in surv {
            next.extend(apply_secondaries(ctx, sb, atk_side, atk_idx, target_side, target_idx, mv, scratch));
        }
        surv = next;
    }

    // Color Change
    if opts.is_final_hit && eff_type != TypeId::None {
        for sb in &mut surv {
            let dp = &mut sb.state.sides[target_side].pokemon[target_idx];
            if !dp.fainted
                && dp.ability_active
                && !dp.gastro_acid
                && active_ability_spec_ctx(ctx, def_sp, dp).has_flag(ability_flag::COLOR_CHANGE)
                && !has_type(active_types(def_sp, dp, false), eff_type)
            {
                dp.types_override = [eff_type, TypeId::None];
            }
        }
    }
    surv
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
    let mut next = Vec::with_capacity(cur.len());
    for b in cur {
        let dp = &b.state.sides[target_side].pokemon[target_idx];
        if dp.ability_active
            && !dp.gastro_acid
            && active_ability_spec_ctx(ctx, def_sp, dp).has_flag(ability_flag::ROUGH_SKIN)
        {
            for mut r in apply_fixed_damage_with_thresholds(
                ctx, b, atk_side, atk_idx, (atk_sp.max_hp / 8).max(1), true, true, scratch,
            ) {
                if target_fainted { check_ended(&mut r.state, Some(target_side as u8)); }
                next.push(r);
            }
        } else {
            next.push(b);
        }
    }
    cur = next;

    // Aftermath (1/4 on KO if no Damp)
    if target_fainted {
        let mut next = Vec::with_capacity(cur.len());
        for b in cur {
            let dp = &b.state.sides[target_side].pokemon[target_idx];
            if dp.ability_active
                && !dp.gastro_acid
                && active_ability_spec_ctx(ctx, def_sp, dp).has_flag(ability_flag::AFTERMATH)
                && !field_has_active_ability_flag(ctx, &b.state, ability_flag::DAMP)
            {
                for mut r in apply_fixed_damage_with_thresholds(
                    ctx, b, atk_side, atk_idx, (atk_sp.max_hp / 4).max(1), true, true, scratch,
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
    let mut next = Vec::with_capacity(cur.len());
    for b in cur {
        let dp = &b.state.sides[target_side].pokemon[target_idx];
        if is_item_effect_active(&b.state, def_sp, dp)
            && active_item_spec(def_sp, dp).archetype == ItemArchetype::RockyHelmet
        {
            for mut r in apply_fixed_damage_with_thresholds(
                ctx, b, atk_side, atk_idx, (atk_sp.max_hp / 6).max(1), true, true, scratch,
            ) {
                if target_fainted { check_ended(&mut r.state, Some(target_side as u8)); }
                next.push(r);
            }
        } else {
            next.push(b);
        }
    }
    cur = next;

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
                ctx, b, atk_side, atk_idx, 4, -1, true, false, Some((target_side, target_idx)), true, scratch,
            );
        }
    }

    // Contact status abilities (Static, Flame Body, Poison Point)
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
            && can_apply_status_ext(ctx, &b.state, atk_side, atk_idx, proc_st, true, false, false, true)
        {
            let p_proc = (proc_ch as f64) / 100.0;
            let mut proc_b = b.clone();
            proc_b.prob = b.prob * p_proc;
            b.prob *= 1.0 - p_proc;
            next.push(b);
            next.extend(inflict_status_ext(
                ctx, proc_b, atk_side, atk_idx, proc_st, false, Some((target_side, target_idx)), true, false, scratch,
            ));
        } else {
            next.push(b);
        }
    }
    cur = next;

    // Effect Spore (11% slp, 10% par, 9% psn)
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
        if dp.ability_active && !dp.gastro_acid && d_ab.has_flag(ability_flag::EFFECT_SPORE)
            && !ap.fainted && !powder_immune && ap.status == StatusId::None
        {
            let p_slp = if can_apply_status_ext(ctx, &b.state, atk_side, atk_idx, StatusId::Slp, true, false, false, true) { 0.11 } else { 0.0 };
            let p_par = if can_apply_status_ext(ctx, &b.state, atk_side, atk_idx, StatusId::Par, true, false, false, true) { 0.10 } else { 0.0 };
            let p_psn = if can_apply_status_ext(ctx, &b.state, atk_side, atk_idx, StatusId::Psn, true, false, false, true) { 0.09 } else { 0.0 };
            let p_none = (1.0_f64 - p_slp - p_par - p_psn).max(0.0);
            if p_none > EPS {
                let mut c = b.clone(); c.prob = b.prob * p_none; out.push(c);
            }
            for (st, pr) in [(StatusId::Slp, p_slp), (StatusId::Par, p_par), (StatusId::Psn, p_psn)] {
                if pr > EPS {
                    let mut c = b.clone(); c.prob = b.prob * pr;
                    out.extend(inflict_status_ext(ctx, c, atk_side, atk_idx, st, false, Some((target_side, target_idx)), true, false, scratch));
                }
            }
        } else {
            out.push(b);
        }
    }
    out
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

    // Tri Attack (20% / 40% Serene Grace split equally into brn/par/frz)
    if mv.special_kind == MoveSpecialKind::TriAttack {
        let total_p = if serene { 0.4 } else { 0.2 };
        let mut next = Vec::with_capacity(branches.len() * 4);
        for b in branches {
            let def = &b.state.sides[target_side].pokemon[target_idx];
            if def.fainted || def.status != StatusId::None {
                next.push(b);
                continue;
            }
            let p_brn = if can_apply_status_ext(ctx, &b.state, target_side, target_idx, StatusId::Brn, atk_side != target_side, mold_breaker, false, true) { total_p / 3.0 } else { 0.0 };
            let p_par = if can_apply_status_ext(ctx, &b.state, target_side, target_idx, StatusId::Par, atk_side != target_side, mold_breaker, false, true) { total_p / 3.0 } else { 0.0 };
            let p_frz = if can_apply_status_ext(ctx, &b.state, target_side, target_idx, StatusId::Frz, atk_side != target_side, mold_breaker, false, true) { total_p / 3.0 } else { 0.0 };
            let p_none = (1.0_f64 - p_brn - p_par - p_frz).max(0.0);
            if p_none > EPS { let mut c = b.clone(); c.prob = b.prob * p_none; next.push(c); }
            for (st, pr) in [(StatusId::Brn, p_brn), (StatusId::Par, p_par), (StatusId::Frz, p_frz)] {
                if pr > EPS {
                    let mut c = b.clone(); c.prob = b.prob * pr;
                    next.extend(inflict_status_ext(ctx, c, target_side, target_idx, st, mold_breaker, Some((atk_side, atk_idx)), true, false, scratch));
                }
            }
        }
        branches = next;
    }

    let mut secs: SmallVec<[MoveSecondarySpec; 4]> = mv.secondaries.iter().copied().collect();
    if atk_ab_active && atk_ab.has_flag(ability_flag::POISON_TOUCH) && makes_contact {
        secs.push(MoveSecondarySpec {
            chance: 30, status: StatusId::Psn, volatile_status: 0,
            has_boosts: false, boosts: [0; 7], has_self_boosts: false, self_boosts: [0; 7],
        });
    }
    if atk_ab_active && atk_ab.has_flag(ability_flag::STENCH)
        && !mv.secondaries.iter().any(|s| s.volatile_status == 1)
    {
        secs.push(MoveSecondarySpec {
            chance: 10, status: StatusId::None, volatile_status: 1,
            has_boosts: false, boosts: [0; 7], has_self_boosts: false, self_boosts: [0; 7],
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
                    && !(is_grounded(def_sp, def, def_tr.roosted, &b.state) && b.state.field.terrain == TerrainId::Misty);
                let mut obs = cf || cc
                    || (sec.status != StatusId::None
                        && can_apply_status_ext(ctx, &b.state, target_side, target_idx, sec.status, atk_side != target_side, mold_breaker, corrosion, true));
                if !obs && sec.has_boosts {
                    for i in 0..7 {
                        let d = sec.boosts[i];
                        if d != 0 && ((def.boosts[i] + d).clamp(-6, 6) != def.boosts[i]
                            || (def.ability_active && !def.gastro_acid && def_ab.has_flag(ability_flag::MIRROR_ARMOR) && d < 0))
                        {
                            obs = true; break;
                        }
                    }
                }
                if !obs && sec.has_self_boosts && !atk.fainted {
                    for i in 0..7 {
                        let d = sec.self_boosts[i];
                        if d != 0 && (atk.boosts[i] + d).clamp(-6, 6) != atk.boosts[i] {
                            obs = true; break;
                        }
                    }
                }
                (cf, cc, obs)
            };
            if !observable {
                next.push(b);
                continue;
            }
            let raw_ch = if serene { (sec.chance.saturating_mul(2)).min(100) } else { sec.chance };
            let p_proc = if raw_ch >= 100 { 1.0 } else { (raw_ch as f64) / 100.0 };
            let mut proc_b = if p_proc >= 1.0 - EPS {
                b
            } else {
                let mut pb = b.clone();
                pb.prob = b.prob * p_proc;
                b.prob *= 1.0 - p_proc;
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
                        apply_stat_boost(ctx, &mut proc_b, target_side, target_idx, i, sec.boosts[i], atk_side != target_side, mold_breaker, Some((atk_side, atk_idx)), true, scratch);
                    }
                }
            }
            if sec.has_self_boosts && !proc_b.state.sides[atk_side].pokemon[atk_idx].fainted {
                for i in 0..7 {
                    if sec.self_boosts[i] != 0 {
                        apply_stat_boost(ctx, &mut proc_b, atk_side, atk_idx, i, sec.self_boosts[i], false, false, None, true, scratch);
                    }
                }
            }
            let mut sub = if sec.status != StatusId::None {
                inflict_status_ext(ctx, proc_b, target_side, target_idx, sec.status, mold_breaker, Some((atk_side, atk_idx)), true, corrosion, scratch)
            } else {
                vec![proc_b]
            };
            if can_confuse {
                let mut nc = Vec::with_capacity(sub.len() * 4);
                for sb in sub {
                    nc.extend(inflict_confusion_ext(ctx, sb, target_side, target_idx, atk_side != target_side, mold_breaker, scratch));
                }
                sub = nc;
            }
            next.extend(sub);
        }
        branches = next;
    }
    branches
}
