//! Classify on the intact distributional state. For fixed fainted flags,
//! classify_general reads another slot's numerical HP only for a recoil
//! user's threshold ability. Exclude that dependency rather than relying
//! on the representative HP or the last element of a distribution.
//! All other cross-slot reads (bench counts, healing, available moves,
//! allies, etc.) are constant inside a fixed alive/dead partition.
use super::*;
use crate::context::{ability_flag, ItemArchetype};
use crate::engine::damage::{active_ability_spec_ctx, active_item_spec};
use crate::solver::signatures::AxisMonoMode;

pub(super) fn bit(side: usize, index: usize) -> u32 {
    1 << (side * 6 + index)
}

fn dependent_foe(ctx: &StaticContext, state: &PersistentState, side: usize) -> bool {
    state.sides[side].pokemon.iter().enumerate().any(|(i, p)| {
        let sp = &ctx.sides[side].team[i];
        p.hp_dist.as_ref().is_some_and(|d| d.len() > 1)
            && sp.moves.iter().any(|m| m.recoil_den != 0)
            && (sp.ability_spec.opt_hp_threshold != 0
                || active_ability_spec_ctx(ctx, sp, p).opt_hp_threshold != 0
                || sp
                    .mega_forme
                    .as_ref()
                    .is_some_and(|m| m.ability_spec.opt_hp_threshold != 0))
    })
}

fn classify(game: &NativeGame, state: &PersistentState) -> u32 {
    let ctx = &game.ctx;
    // Recoil uses actual damage. A larger victim can make the attacker
    // faint, redirecting the partner's next attack (and its own recoil).
    // With another survivor this can change the continuation in either
    // direction. No action-wise coupling justifies using the HP corners.
    let recoil = ctx.active_count > 1
        && ctx.sides.iter().any(|team| {
            team.team
                .iter()
                .any(|p| p.moves.iter().any(|m| m.recoil_den != 0))
        });
    let mut mask = 0;
    for (s, side) in state.sides.iter().enumerate() {
        if recoil && side.pokemon.iter().filter(|p| !p.fainted).count() > 1 {
            continue;
        }
        if dependent_foe(ctx, state, 1 - s) {
            continue;
        }
        for (i, p) in side.pokemon.iter().enumerate() {
            let Some(dist) = &p.hp_dist else { continue };
            if dist.len() < 2 {
                continue;
            }
            let sp = &ctx.sides[s].team[i];
            // Also guard fixtures without the optional optimizer flags and
            // an Unnerve holder whose KO can release another slot's berry.
            if matches!(
                active_item_spec(sp, p).archetype,
                ItemArchetype::SitrusBerry | ItemArchetype::OranBerry
            ) || (ctx.feature_mask & (1 << 31) != 0
                && active_ability_spec_ctx(ctx, sp, p).has_flag(ability_flag::UNNERVE))
            {
                continue;
            }
            if dist.iter().filter(|e| e.hp > 0).all(|e| {
                game.analyzer.classify_poke_hp(ctx, state, s, i, e.hp)
                    == AxisMonoMode::Unconditional
            }) {
                mask |= bit(s, i);
            }
        }
    }
    mask
}

pub(super) fn mask(game: &NativeGame, state: &PersistentState) -> u32 {
    if !matches!(state.phase, BattlePhase::Turn) || !game.analyzer.any_axis_allowed {
        return 0;
    }
    let mut mixed = Vec::new();
    for (s, side) in state.sides.iter().enumerate() {
        for (i, p) in side.pokemon.iter().enumerate() {
            if let Some(d) = &p.hp_dist {
                let alive = d.iter().any(|e| e.hp > 0);
                if alive && d.iter().any(|e| e.hp == 0) {
                    mixed.push((s, i));
                } else if alive == p.fainted {
                    return 0;
                }
            }
        }
    }
    if mixed.is_empty() {
        return classify(game, state);
    }

    // Usually the engine already split on KO. Otherwise intersect the
    // permissions for all possible faint masks, leaving every dist intact.
    // An axis itself needs permission only in its positive bucket. With
    // these checks every one-coordinate step between the two corners is
    // unconditional, so transitivity bounds the entire Cartesian product.
    let mut allowed = u32::MAX;
    let mut probe = state.clone();
    for flags in 0..1usize << mixed.len() {
        let mut dead = 0;
        for (j, &(s, i)) in mixed.iter().enumerate() {
            let fainted = flags & (1 << j) != 0;
            probe.sides[s].pokemon[i].fainted = fainted;
            if fainted {
                dead |= bit(s, i);
            }
        }
        allowed &= classify(game, &probe) | dead;
        if allowed == 0 {
            break;
        }
    }
    allowed
}
