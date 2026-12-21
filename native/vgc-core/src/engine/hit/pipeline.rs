use super::triggers::*;
use super::*;
use crate::engine::branch::{conditional_product, expand_slot_hp};

struct HitContext<'a> {
    ctx: &'a StaticContext,
    atk_side: usize,
    atk_idx: usize,
    target_side: usize,
    target_idx: usize,
    mv: &'a MoveSpec,
    opts: HitExecutionOpts,
    no_crit_move: bool,
    has_joint_coupling: bool,
}

/// Executes a single damaging hit on `(target_side, target_idx)` across `batch`.
///
/// Stages 1–5 (Disguise -> Pinch/Multiscale/Tera Shell -> Crit -> Damage ->
/// KO/Surviving triggers) are fused per branch into a single output buffer so
/// normal hits avoid intermediate `Vec<WorkingBranch>` allocations and `memmove`s.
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
    // A distributed slot stores its minimum as a representative. Resolve
    // exactly the variables read by the damage formula or a KO trigger.
    let batch = if matches!(
        mv.special_kind,
        MoveSpecialKind::FinalGambit
            | MoveSpecialKind::Endeavor
            | MoveSpecialKind::HpScaledBp
            | MoveSpecialKind::Flail
    ) {
        expand_slot_hp(batch, atk_side, atk_idx)
    } else {
        batch
    };
    let batch = if matches!(
        mv.special_kind,
        MoveSpecialKind::HalfHp
            | MoveSpecialKind::Endeavor
            | MoveSpecialKind::Brine
            | MoveSpecialKind::HardPress
            | MoveSpecialKind::CrushGrip
    ) || batch.iter().any(|b| {
        let p = &b.state.sides[target_side].pokemon[target_idx];
        p.hp_dist.is_some()
            && active_ability_spec_ctx(ctx, def_sp, p).has_flag(ability_flag::INNARDS_OUT)
    }) {
        expand_slot_hp(batch, target_side, target_idx)
    } else {
        batch
    };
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
    let hctx = HitContext {
        ctx,
        atk_side,
        atk_idx,
        target_side,
        target_idx,
        mv,
        opts,
        no_crit_move,
        has_joint_coupling: mv.recoil_num > 0
            || mv.drain_num > 0
            || poke_reads_exact_damage(ctx, target_side, target_idx),
    };

    let mut any_hit_landed = false;
    let mut all: Vec<WorkingBranch> = Vec::with_capacity(batch.len() * 2);

    for mut b in batch {
        // 1. Fainted & Disguise absorb check
        let atk = &b.state.sides[atk_side].pokemon[atk_idx];
        let def = &b.state.sides[target_side].pokemon[target_idx];
        if atk.fainted || def.fainted {
            all.push(b);
            continue;
        }
        let atk_ab = *active_ability_spec_ctx(ctx, atk_sp, atk);
        let def_ab = *active_ability_spec_ctx(ctx, def_sp, def);
        let atk_ab_active = atk.ability_active && !atk.gastro_acid;
        let mold_breaker = atk_ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER);
        let bypass_sub = (mv.flags & move_flag::BYPASS_SUB) != 0
            || (atk_ab_active
                && (atk_ab.has_flag(ability_flag::INFILTRATOR)
                    || (ctx.ruleset.stalwart_bypasses_sub
                        && atk_ab.has_flag(ability_flag::STALWART))));
        let hit_sub = def.substitute_hp > 0 && !bypass_sub;

        let def_ok = def.ability_active && !def.gastro_acid && !mold_breaker;
        if !hit_sub && def_ok && def_ab.has_flag(ability_flag::DISGUISE) && !def.disguise_busted {
            any_hit_landed = true;
            let sheer_force = atk_ab_active && atk_ab.has_flag(ability_flag::SHEER_FORCE);
            b.state.sides[target_side].pokemon[target_idx].disguise_busted = true;
            let chip = (def_sp.max_hp / 8).max(1);
            let chipped = apply_fixed_damage_with_thresholds(
                ctx,
                b,
                target_side,
                target_idx,
                chip,
                true,
                false,
                scratch,
            );
            if (opts.is_final_hit || opts.run_secondaries_on_every_hit)
                && can_roll_secondaries(mv, &atk_ab, atk_ab_active)
                && !sheer_force
            {
                for c in chipped {
                    all.extend(apply_secondaries(
                        ctx,
                        c,
                        atk_side,
                        atk_idx,
                        target_side,
                        target_idx,
                        mv,
                        scratch,
                    ));
                }
            } else {
                all.extend(chipped);
            }
            continue;
        }

        // 2. Pinch split on attacker + Multiscale / Tera Shell full-HP split on defender
        let (mtype, _) = resolve_move_type(ctx, &b.state, &b.transient, atk_side, atk_idx, mv);
        let has_pinch = atk_ab_active && has_pinch_boost(&atk_ab, mtype);
        let has_ms = def_ok && def_ab.has_flag(ability_flag::MULTISCALE);
        let has_ts = def_ok && def_ab.has_flag(ability_flag::TERA_SHELL);

        if !has_pinch && !has_ms && !has_ts {
            run_crit_and_damage(
                &hctx,
                b,
                false,
                false,
                false,
                scratch,
                &mut any_hit_landed,
                &mut all,
            );
        } else if !has_pinch {
            let sp = split_branch_by_threshold(
                b,
                target_side,
                target_idx,
                def_sp.max_hp,
                HpThreshold::FullHp,
                scratch,
            );
            if let Some(m) = sp.matched {
                run_crit_and_damage(
                    &hctx,
                    m,
                    false,
                    has_ms,
                    has_ts,
                    scratch,
                    &mut any_hit_landed,
                    &mut all,
                );
            }
            if let Some(u) = sp.unmatched {
                run_crit_and_damage(
                    &hctx,
                    u,
                    false,
                    false,
                    false,
                    scratch,
                    &mut any_hit_landed,
                    &mut all,
                );
            }
        } else {
            let psp = split_branch_by_threshold(
                b,
                atk_side,
                atk_idx,
                atk_sp.max_hp,
                HpThreshold::ThirdOrLess,
                scratch,
            );
            for (sb, pinch) in [(psp.matched, true), (psp.unmatched, false)] {
                let Some(sb) = sb else {
                    continue;
                };
                if has_ms || has_ts {
                    let dsp = split_branch_by_threshold(
                        sb,
                        target_side,
                        target_idx,
                        def_sp.max_hp,
                        HpThreshold::FullHp,
                        scratch,
                    );
                    if let Some(m) = dsp.matched {
                        run_crit_and_damage(
                            &hctx,
                            m,
                            pinch,
                            has_ms,
                            has_ts,
                            scratch,
                            &mut any_hit_landed,
                            &mut all,
                        );
                    }
                    if let Some(u) = dsp.unmatched {
                        run_crit_and_damage(
                            &hctx,
                            u,
                            pinch,
                            false,
                            false,
                            scratch,
                            &mut any_hit_landed,
                            &mut all,
                        );
                    }
                } else {
                    run_crit_and_damage(
                        &hctx,
                        sb,
                        pinch,
                        false,
                        false,
                        scratch,
                        &mut any_hit_landed,
                        &mut all,
                    );
                }
            }
        }
    }

    // TryEatItem excludes zero-HP foes even before resolveFaints.
    if !opts.is_spread && crate::engine::berries::enabled(ctx) {
        crate::engine::berries::update(ctx, &mut all, scratch);
    }
    HitResult {
        branches: merge_active_branches(ctx, all, scratch),
        any_hit_landed,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_crit_and_damage(
    hctx: &HitContext<'_>,
    mut b: WorkingBranch,
    pinch: bool,
    multiscale: bool,
    tera_shell: bool,
    scratch: &mut TurnScratch,
    any_hit_landed: &mut bool,
    all: &mut Vec<WorkingBranch>,
) {
    let ctx = hctx.ctx;
    let (atk_side, atk_idx) = (hctx.atk_side, hctx.atk_idx);
    let (target_side, target_idx) = (hctx.target_side, hctx.target_idx);
    let mv = hctx.mv;
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let def_sp = &ctx.sides[target_side].team[target_idx];

    let (eff_type, eff_immune, resist_berry, mold_breaker, atk_ab, def_ab) = {
        let atk = &b.state.sides[atk_side].pokemon[atk_idx];
        let def = &b.state.sides[target_side].pokemon[target_idx];
        let atk_ab = *active_ability_spec_ctx(ctx, atk_sp, atk);
        let def_ab = *active_ability_spec_ctx(ctx, def_sp, def);
        let atk_ab_active = atk.ability_active && !atk.gastro_acid;
        let mb = atk_ab_active && atk_ab.has_flag(ability_flag::MOLD_BREAKER);
        let (mtype, _) = resolve_move_type(ctx, &b.state, &b.transient, atk_side, atk_idx, mv);
        let def_roost = get_slot_trans(&b.state, &b.transient, target_side, target_idx).roosted;
        let (imm, tmod) = type_effectiveness(
            ctx,
            mtype,
            active_types(def_sp, def, def_roost),
            atk_ab_active && atk_ab.has_flag(ability_flag::SCRAPPY),
            mv.special_kind,
        );
        let etmod = if tera_shell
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
        (mtype, imm, rb, mb, atk_ab, def_ab)
    };
    if eff_immune {
        all.push(b);
        return;
    }

    // 3. Crit fork
    let mut crit_ratio: i32 = if hctx.no_crit_move {
        0
    } else {
        mv.crit_ratio as i32
    };
    if crit_ratio > 0 {
        let atk = &b.state.sides[atk_side].pokemon[atk_idx];
        let def = &b.state.sides[target_side].pokemon[target_idx];
        let atk_ab_active = atk.ability_active && !atk.gastro_acid;
        if atk.focus_energy {
            crit_ratio += 2;
        }
        if atk.dragon_cheer > 0 {
            crit_ratio += atk.dragon_cheer as i32;
        }
        if atk_ab_active && atk_ab.has_flag(ability_flag::SUPER_LUCK) {
            crit_ratio += 1;
        }
        if is_item_effect_active(&b.state, atk_sp, atk)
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
        execute_damage_entry(
            hctx,
            b,
            pinch,
            multiscale,
            tera_shell,
            false,
            eff_type,
            resist_berry,
            mold_breaker,
            &atk_ab,
            &def_ab,
            scratch,
            any_hit_landed,
            all,
        );
    } else if denom == 1 {
        execute_damage_entry(
            hctx,
            b,
            pinch,
            multiscale,
            tera_shell,
            true,
            eff_type,
            resist_berry,
            mold_breaker,
            &atk_ab,
            &def_ab,
            scratch,
            any_hit_landed,
            all,
        );
    } else if let Some(rng) = &mut scratch.sample {
        let is_crit = rng.unit() < 1.0 / denom as f64;
        execute_damage_entry(
            hctx,
            b,
            pinch,
            multiscale,
            tera_shell,
            is_crit,
            eff_type,
            resist_berry,
            mold_breaker,
            &atk_ab,
            &def_ab,
            scratch,
            any_hit_landed,
            all,
        );
    } else {
        let p_crit = 1.0 / (denom as f64);
        let mut crit_b = b.clone();
        crit_b.scale_probability(p_crit);
        b.scale_probability(1.0 - p_crit);
        execute_damage_entry(
            hctx,
            b,
            pinch,
            multiscale,
            tera_shell,
            false,
            eff_type,
            resist_berry,
            mold_breaker,
            &atk_ab,
            &def_ab,
            scratch,
            any_hit_landed,
            all,
        );
        execute_damage_entry(
            hctx,
            crit_b,
            pinch,
            multiscale,
            tera_shell,
            true,
            eff_type,
            resist_berry,
            mold_breaker,
            &atk_ab,
            &def_ab,
            scratch,
            any_hit_landed,
            all,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_damage_entry(
    hctx: &HitContext<'_>,
    mut b: WorkingBranch,
    pinch: bool,
    multiscale: bool,
    tera_shell: bool,
    is_crit: bool,
    eff_type: TypeId,
    resist_berry: bool,
    mold_breaker: bool,
    atk_ab: &crate::context::AbilitySpec,
    def_ab: &crate::context::AbilitySpec,
    scratch: &mut TurnScratch,
    any_hit_landed: &mut bool,
    all: &mut Vec<WorkingBranch>,
) {
    let ctx = hctx.ctx;
    let (atk_side, atk_idx) = (hctx.atk_side, hctx.atk_idx);
    let (target_side, target_idx) = (hctx.target_side, hctx.target_idx);
    let mv = hctx.mv;
    let opts = hctx.opts;
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let def_sp = &ctx.sides[target_side].team[target_idx];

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
                all.push(b);
                return;
            }
            rolls_buf[0] = tr.damaged_this_turn.saturating_mul(2);
            rolls_len = 1;
        }
        MoveSpecialKind::MirrorCoat => {
            let tr = get_slot_trans(&b.state, &b.transient, atk_side, atk_idx);
            if tr.damaged_this_turn == 0 || tr.damaged_category != 2 {
                all.push(b);
                return;
            }
            rolls_buf[0] = tr.damaged_this_turn.saturating_mul(2);
            rolls_len = 1;
        }
        MoveSpecialKind::MetalBurst => {
            let tr = get_slot_trans(&b.state, &b.transient, atk_side, atk_idx);
            if tr.damaged_this_turn == 0 {
                all.push(b);
                return;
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
                all.push(b);
                return;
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
                &mut scratch.damage_cache,
                ctx,
                &b.state,
                &b.transient,
                atk_side,
                atk_idx,
                target_side,
                target_idx,
                mv,
                DamageRollOptions {
                    is_crit,
                    is_spread: opts.is_spread,
                    pinch_active: pinch,
                    multiscale_active: multiscale,
                    bypass_protect: opts.bypass_protect,
                    resist_berry_active: resist_berry,
                    analytic_boost: opts.analytic_boost,
                    fickle_double: opts.fickle_double,
                    base_power_override: opts.base_power_override,
                    category_override: opts.category_override,
                    contact_override: opts.contact_override,
                    parental_bond_second_hit: opts.parental_bond_second_hit,
                    tera_shell_active: tera_shell,
                },
            );
            if res.immune || res.rolls_len == 0 {
                all.push(b);
                return;
            }
            rolls_buf = res.rolls;
            rolls_len = if let Some(rng) = &mut scratch.sample {
                rolls_buf[0] = res.rolls[(rng.unit() * res.rolls_len as f64) as usize];
                1
            } else {
                res.rolls_len as usize
            };
            if mv.fixed_damage_kind == 0 {
                hit_type_mod = res.type_mod;
            }
        }
    }
    let rolls = &rolls_buf[..rolls_len];
    let roll_prob = 1.0 / (rolls_len as f64);
    *any_hit_landed = true;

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
                || (ctx.ruleset.stalwart_bypasses_sub && atk_ab.has_flag(ability_flag::STALWART))));
    let sub_hp = b.state.sides[target_side].pokemon[target_idx].substitute_hp;
    if sub_hp > 0 && !bypass_sub {
        let mut grouped: FxHashMap<u16, f64> = FxHashMap::default();
        for &d in rolls {
            *grouped.entry(sub_hp.saturating_sub(d)).or_insert(0.0) += roll_prob;
        }
        for (rem, pr) in grouped {
            let mut child = b.clone();
            child.scale_probability(pr);
            child.state.sides[target_side].pokemon[target_idx].substitute_hp = rem;
            if opts.is_final_hit {
                apply_final_hit_field_effects(&mut child, target_side, mv);
            }
            all.push(child);
        }
        return;
    }

    // Pre-damage splits: Sash/Sturdy (full HP) & Berserk/Emergency Exit (>50% HP)
    let def_p = &b.state.sides[target_side].pokemon[target_idx];
    let def_ab_active = def_p.ability_active && !def_p.gastro_acid && !mold_breaker;
    let half_hp = def_sp.max_hp / 2;
    let berserk_elig =
        def_ab_active && def_ab.has_flag(ability_flag::BERSERK) && hp_max(def_p) > half_hp;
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
    let cat_code: u8 = if opts.category_override.unwrap_or(mv.category) == MoveCategory::Physical {
        1
    } else {
        2
    };

    let apply_pre = |pre_b: WorkingBranch,
                     at_full_hp: bool,
                     was_above_half: bool,
                     scratch: &mut TurnScratch,
                     all: &mut Vec<WorkingBranch>| {
        apply_damage_and_post(
            hctx,
            pre_b,
            &rolls_buf,
            rolls_len,
            roll_prob,
            at_full_hp,
            was_above_half,
            has_sash,
            has_sturdy,
            liquid_ooze,
            rock_head,
            cat_code,
            eff_type,
            hit_type_mod,
            is_crit,
            mold_breaker,
            def_ab,
            half_elig,
            berserk_elig,
            ee_elig,
            innards_elig,
            pre_hp_innards,
            scratch,
            all,
        );
    };

    let b = if can_survive_1 {
        let sp = split_branch_by_threshold(
            b,
            target_side,
            target_idx,
            def_sp.max_hp,
            HpThreshold::FullHp,
            scratch,
        );
        if let Some(m) = sp.matched {
            apply_pre(m, true, true, scratch, all);
        }
        let Some(rest) = sp.unmatched else { return };
        rest
    } else {
        b
    };
    let def_p = &b.state.sides[target_side].pokemon[target_idx];
    if half_elig && hp_min(def_p) <= half_hp {
        let sp =
            split_branch_by_hp_predicate(b, target_side, target_idx, scratch, |hp| hp > half_hp);
        if let Some(m) = sp.matched {
            apply_pre(m, false, true, scratch, all);
        }
        if let Some(u) = sp.unmatched {
            apply_pre(u, false, false, scratch, all);
        }
    } else {
        let above = hp_min(def_p) > half_hp;
        apply_pre(b, false, above, scratch, all);
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_damage_and_post(
    hctx: &HitContext<'_>,
    mut pre_b: WorkingBranch,
    rolls_buf: &[u16; 16],
    rolls_len: usize,
    roll_prob: f64,
    at_full_hp: bool,
    was_above_half: bool,
    has_sash: bool,
    has_sturdy: bool,
    liquid_ooze: bool,
    rock_head: bool,
    cat_code: u8,
    eff_type: TypeId,
    hit_type_mod: i8,
    is_crit: bool,
    mold_breaker: bool,
    def_ab: &crate::context::AbilitySpec,
    half_elig: bool,
    berserk_elig: bool,
    ee_elig: bool,
    innards_elig: bool,
    pre_hp_innards: u16,
    scratch: &mut TurnScratch,
    all: &mut Vec<WorkingBranch>,
) {
    let ctx = hctx.ctx;
    let (atk_side, atk_idx) = (hctx.atk_side, hctx.atk_idx);
    let (target_side, target_idx) = (hctx.target_side, hctx.target_idx);
    let mv = hctx.mv;
    let opts = hctx.opts;
    let atk_sp = &ctx.sides[atk_side].team[atk_idx];
    let def_sp = &ctx.sides[target_side].team[target_idx];
    let rolls = &rolls_buf[..rolls_len];
    let enduring = get_slot_trans(&pre_b.state, &pre_b.transient, target_side, target_idx).enduring;

    let finish_tb = |tb: WorkingBranch, scratch: &mut TurnScratch, all: &mut Vec<WorkingBranch>| {
        let ko_split = split_branch_by_threshold(
            tb,
            target_side,
            target_idx,
            def_sp.max_hp,
            HpThreshold::Ko,
            scratch,
        );
        if let Some(ko_b) = ko_split.matched {
            finish_ko_branch(
                ctx,
                ko_b,
                atk_side,
                atk_idx,
                target_side,
                target_idx,
                mv,
                opts,
                def_ab,
                innards_elig,
                pre_hp_innards,
                scratch,
                all,
            );
        }
        if let Some(surv_b) = ko_split.unmatched {
            run_surviving_hit_triggers(
                ctx,
                surv_b,
                atk_side,
                atk_idx,
                target_side,
                target_idx,
                mv,
                opts,
                eff_type,
                hit_type_mod,
                is_crit,
                mold_breaker,
                half_elig && was_above_half,
                berserk_elig,
                ee_elig,
                scratch,
                all,
            );
        }
    };

    if hctx.has_joint_coupling {
        let def_reads = poke_reads_exact_damage(ctx, target_side, target_idx);
        let hp_entries: SmallVec<[HpEntry; 16]> =
            match pre_b.state.sides[target_side].pokemon[target_idx].hp_dist {
                Some(ref d) => d.iter().copied().collect(),
                None => {
                    let mut v = SmallVec::new();
                    v.push(HpEntry {
                        hp: pre_b.state.sides[target_side].pokemon[target_idx].hp,
                        prob: 1.0,
                    });
                    v
                }
            };
        let max_heal: i32 = if !pre_b.state.sides[atk_side].pokemon[atk_idx].fainted {
            atk_sp
                .max_hp
                .saturating_sub(hp_min(&pre_b.state.sides[atk_side].pokemon[atk_idx]))
                as i32
        } else {
            0
        };
        let has_big_root =
            is_item_effect_active(
                &pre_b.state,
                atk_sp,
                &pre_b.state.sides[atk_side].pokemon[atk_idx],
            ) && active_item_spec(atk_sp, &pre_b.state.sides[atk_side].pokemon[atk_idx]).archetype
                == ItemArchetype::BigRoot;

        struct JointGroup {
            dealt: u16,
            prob: f64,
            def_hp: FxHashMap<u16, f64>,
        }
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
                    let rec = js_round(
                        (dealt as f64) * (mv.recoil_num as f64) / (mv.recoil_den.max(1) as f64),
                    )
                    .max(1) as i32;
                    atk_delta = -rec;
                } else if mv.drain_num > 0 {
                    let mut heal = js_round(
                        (dealt as f64) * (mv.drain_num as f64) / (mv.drain_den.max(1) as f64),
                    )
                    .max(1);
                    if has_big_root {
                        heal = poke_round(ctx.trunc_bits, heal, 5324.0, 4096.0);
                    }
                    atk_delta = if liquid_ooze {
                        -(heal as i32)
                    } else if !def_reads {
                        (heal as i32).min(max_heal)
                    } else {
                        heal as i32
                    };
                }
                let is_ko = new_hp == 0;
                let key = (
                    atk_delta,
                    sash_used,
                    is_ko,
                    if def_reads { dealt } else { 0 },
                );
                let pr = conditional_product(he.prob, roll_prob, scratch);
                if pr == 0.0 {
                    continue;
                }
                let g = groups.entry(key).or_insert_with(|| JointGroup {
                    dealt,
                    prob: 0.0,
                    def_hp: FxHashMap::default(),
                });
                g.prob += pr;
                if dealt > g.dealt {
                    g.dealt = dealt;
                }
                *g.def_hp.entry(new_hp).or_insert(0.0) += pr;
            }
        }
        for ((atk_delta, sash_used, is_ko, _), g) in groups {
            let mut child = pre_b.clone();
            child.scale_probability(g.prob);
            {
                let dp = &mut child.state.sides[target_side].pokemon[target_idx];
                if is_ko {
                    dp.hp = 0;
                    dp.hp_dist = None;
                    dp.fainted = true;
                } else {
                    let entries: SmallVec<[HpEntry; 16]> = g
                        .def_hp
                        .into_iter()
                        .map(|(hp, w)| HpEntry {
                            hp,
                            prob: w / g.prob,
                        })
                        .collect();
                    set_normalized_hp_dist(dp, &entries, scratch);
                }
                dp.times_attacked = dp.times_attacked.saturating_add(1);
            }
            record_damage_transient(
                &mut child,
                target_side,
                target_idx,
                g.dealt,
                cat_code,
                atk_side,
                opts.target_slot,
            );
            if sash_used {
                consume_item(
                    ctx,
                    &mut child.state,
                    target_side,
                    target_idx,
                    false,
                    scratch,
                );
            }
            if atk_delta < 0 {
                for r in apply_fixed_damage_with_thresholds(
                    ctx,
                    child,
                    atk_side,
                    atk_idx,
                    (-atk_delta) as u16,
                    true,
                    liquid_ooze,
                    scratch,
                ) {
                    finish_tb(r, scratch, all);
                }
            } else if atk_delta > 0 {
                crate::engine::branch::apply_heal_to_hp(
                    &mut child.state.sides[atk_side].pokemon[atk_idx],
                    atk_sp.max_hp,
                    atk_delta as u16,
                    scratch,
                );
                finish_tb(child, scratch, all);
            } else {
                finish_tb(child, scratch, all);
            }
        }
    } else if at_full_hp {
        let mut normal_entries: SmallVec<[HpEntry; 16]> = SmallVec::new();
        let (mut normal_prob, mut sash_prob) = (0.0f64, 0.0f64);
        for &d in rolls {
            if d >= def_sp.max_hp {
                sash_prob += roll_prob;
            } else {
                normal_entries.push(HpEntry {
                    hp: def_sp.max_hp - d,
                    prob: roll_prob,
                });
                normal_prob += roll_prob;
            }
        }
        if normal_prob > 0.0 {
            let mut child = if sash_prob > 0.0 {
                pre_b.clone()
            } else {
                let mut c = pre_b;
                c.scale_probability(normal_prob);
                let dp = &mut c.state.sides[target_side].pokemon[target_idx];
                dp.times_attacked = dp.times_attacked.saturating_add(1);
                set_normalized_hp_dist(dp, &normal_entries, scratch);
                record_damage_transient(
                    &mut c,
                    target_side,
                    target_idx,
                    rolls[rolls_len - 1],
                    cat_code,
                    atk_side,
                    opts.target_slot,
                );
                finish_tb(c, scratch, all);
                return;
            };
            child.scale_probability(normal_prob);
            let dp = &mut child.state.sides[target_side].pokemon[target_idx];
            dp.times_attacked = dp.times_attacked.saturating_add(1);
            set_normalized_hp_dist(dp, &normal_entries, scratch);
            record_damage_transient(
                &mut child,
                target_side,
                target_idx,
                rolls[rolls_len - 1],
                cat_code,
                atk_side,
                opts.target_slot,
            );
            finish_tb(child, scratch, all);
        }
        if sash_prob > 0.0 {
            let mut child = pre_b;
            child.scale_probability(sash_prob);
            {
                let dp = &mut child.state.sides[target_side].pokemon[target_idx];
                dp.hp = 1;
                dp.hp_dist = None;
                dp.fainted = false;
                dp.times_attacked = dp.times_attacked.saturating_add(1);
            }
            record_damage_transient(
                &mut child,
                target_side,
                target_idx,
                def_sp.max_hp.saturating_sub(1),
                cat_code,
                atk_side,
                opts.target_slot,
            );
            if !has_sturdy && has_sash {
                consume_item(
                    ctx,
                    &mut child.state,
                    target_side,
                    target_idx,
                    false,
                    scratch,
                );
            }
            finish_tb(child, scratch, all);
        }
    } else {
        let min_hp = if enduring { 1 } else { 0 };
        if rolls_len == 16 {
            apply_damage_rolls_to_hp(
                &mut pre_b.state.sides[target_side].pokemon[target_idx],
                rolls_buf,
                min_hp,
                scratch,
            );
        } else {
            let dmg = rolls[0];
            let dp = &mut pre_b.state.sides[target_side].pokemon[target_idx];
            match dp.hp_dist {
                Some(ref dist) => {
                    let entries: SmallVec<[HpEntry; 16]> = dist
                        .iter()
                        .map(|e| HpEntry {
                            hp: e.hp.saturating_sub(dmg).max(min_hp),
                            prob: e.prob,
                        })
                        .collect();
                    set_normalized_hp_dist(dp, &entries, scratch);
                }
                None => {
                    dp.hp = dp.hp.saturating_sub(dmg).max(min_hp);
                    dp.fainted = dp.hp == 0;
                }
            }
        }
        pre_b.state.sides[target_side].pokemon[target_idx].times_attacked =
            pre_b.state.sides[target_side].pokemon[target_idx]
                .times_attacked
                .saturating_add(1);
        record_damage_transient(
            &mut pre_b,
            target_side,
            target_idx,
            rolls[0],
            cat_code,
            atk_side,
            opts.target_slot,
        );
        finish_tb(pre_b, scratch, all);
    }
}
