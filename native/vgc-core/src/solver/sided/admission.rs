//! Admission for a fixed-slot turn template built with the root PP vector.
//! The caller has already checked the two active pairs and absence of reserves.

use crate::context::{
    ability_flag, move_flag, ItemArchetype, MoveCategory, MoveSpecialKind as Move, RulesetId,
    StaticContext,
};
use crate::engine::check_admission;
use crate::solver::signatures::MonotoneAnalyzer;
use crate::state::{PersistentState, PokemonState};

// A delayed attack can read the stats of a source even after fainting.
// Native canonical keys discard those fields. Check forced indices before
// generating legal actions, including in the unfactored fallback.
pub(super) fn valid_history(ctx: &StaticContext, s: &PersistentState) -> bool {
    ctx.sides.iter().zip(&s.sides).all(|(spec, side)| {
        side.future_moves.iter().all(Option::is_none)
            && spec.team.iter().zip(&side.pokemon).all(|(mon, p)| {
                !mon.moves
                    .iter()
                    .any(|m| m.special_kind == Move::FutureSight)
                    && [
                        p.charging_move_idx,
                        p.locked_move_idx,
                        p.encore_move_idx,
                        p.choice_locked_move_idx,
                        p.disabled_move_idx,
                    ]
                    .into_iter()
                    .all(|k| k == -1 || (k as usize) < mon.moves.len())
            })
    })
}

// A mid-battle input may still carry effects whose source has gone.
fn has_incompatible_effect(p: &PokemonState) -> bool {
    p.ability_override_hash != 0
        || p.item_override_kind > 1
        || p.cudchew_berry_hash != 0
        || p.commanding
        || p.commanded
        || p.must_recharge
        || p.locked_move_idx >= 0
        || p.uproar_turns > 0
        || p.encore_move_idx >= 0
        || p.choice_locked_move_idx >= 0
        || p.disabled_move_idx >= 0
        || p.tormented
        || p.imprison
}

/// For every reachable turn, filtering the template's ordinary actions by
/// positive PP must give the native action set. A forced charge continuation
/// bypasses that filter and never pays a second time.
pub(super) fn can_factor(ctx: &StaticContext, s: &PersistentState, depth: u8) -> bool {
    if depth == 0 || !check_admission(ctx).supported {
        return false;
    }
    let mut canon = s.clone();
    canon.canonicalize_in_place(ctx);
    if canon.sides.iter().zip(&s.sides).any(|(a, b)| {
        a.pokemon.iter().zip(&b.pokemon).any(|(x, y)| {
            x.taunt_turns != y.taunt_turns
                || x.substitute_hp != y.substitute_hp
                || x.protect_streak != y.protect_streak
                || x.mega_evolved != y.mega_evolved
                || x.disguise_busted != y.disguise_busted
        })
    }) {
        return false;
    }
    let analyzer = MonotoneAnalyzer::new(ctx);
    // The general cache also supports two-point costs and distinguishes low
    // PP counts. Here each move has just one debit bit per turn.
    if !analyzer.can_use_pp_template_cache
        || analyzer.max_pp_loss_per_turn != 1
        || analyzer.battle_has_pp_restorer
        || analyzer.battle_has_mid_turn_switch
    {
        return false;
    }

    let mut can_taunt = false;
    let mut can_silence = false;
    for mon in ctx.sides.iter().flat_map(|side| &side.team) {
        // Check possible abilities before and after Mega Evolution. Native
        // admission already excludes alternate formes.
        if mon.item_spec.archetype.is_choice()
            || mon.ability_spec.has_flag(ability_flag::CURSED_BODY)
            || mon
                .mega_forme
                .as_ref()
                .is_some_and(|f| f.ability_spec.has_flag(ability_flag::CURSED_BODY))
        {
            return false;
        }
        for mv in &mon.moves {
            if mv.flags & (move_flag::SELF_LOCKED_MOVE | move_flag::RECHARGE) != 0 {
                return false;
            }
            match mv.special_kind {
                // Both inspect the previous move's live PP during execution.
                Move::Encore | Move::Disable => return false,
                // Other forced actions or restrictions can introduce Struggle
                // even with PP remaining in unrelated slots.
                Move::Uproar | Move::Torment | Move::Imprison | Move::Struggle => return false,
                Move::Taunt => can_taunt = true,
                Move::ThroatChop => can_silence = true,
                _ => {}
            }
        }
    }

    for (spec, side) in ctx.sides.iter().zip(&s.sides) {
        for (mon, p) in spec.team.iter().zip(&side.pokemon) {
            if usize::from(p.pp_len) != mon.moves.len() || has_incompatible_effect(p) {
                return false;
            }
            let charging = p.charging_move_idx >= 0;
            if charging && p.charging_move_idx as usize >= mon.moves.len() {
                return false;
            }

            // Count only PP that can always be selected on ordinary turns.
            // Other moves stay in the template. Protect and conditional
            // priority attacks may fail after selection, which is harmless.
            let block_status = can_taunt
                || p.taunt_turns > 0
                || mon.item_spec.archetype == ItemArchetype::AssaultVest;
            let block_sound = can_silence || p.throat_chop_turns > 0;
            // A charge already in progress covers the first decision even
            // when its last PP was spent before this search started.
            let mut reserve = u16::from(charging);
            for (mv, &pp) in mon.moves.iter().zip(&p.pp) {
                if (block_status && mv.category == MoveCategory::Status)
                    || (block_sound && mv.flags & move_flag::SOUND != 0)
                    || (ctx.ruleset.id == RulesetId::Champions && mv.special_kind == Move::FakeOut)
                    || (ctx.ruleset.last_resort_disables_in_selection
                        && mv.special_kind == Move::LastResort)
                {
                    continue;
                }
                reserve += u16::from(pp);
            }
            // One point at most is spent before the next decision. Equality
            // permits the last point to be spent on the final searched turn.
            if reserve < u16::from(depth) {
                return false;
            }
        }
    }
    true
}
