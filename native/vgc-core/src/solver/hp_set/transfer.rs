//! Couple draws at minimum HP until the first HP-dependent observation.
//! By admission this is a KO or Sitrus checkpoint. Neither can be undone,
//! and Grassy healing is last. A surviving, unconsumed minimum therefore
//! translates for every larger input, even on a joint recoil branch.
//!
//! For each other outcome, hold just its witness axes concrete. Intersect
//! native laws over their Cartesian product, translating the remaining
//! survivors as above. Different witness masks are disjoint (faint/item
//! flags); terminal merging hides all witnesses, so check the whole box.
//! This compares final laws, never assumes equal KO timing or targets.
use super::{axes, mon, Axis, HpSetBox};
use crate::context::{ItemArchetype, MoveCategory, MoveSpecialKind, MoveTargetType, StaticContext};
use crate::engine::{speed::get_move_for_action, step_battle_dist, StepOutcome, StepResult};
use crate::state::{BattlePhase, PersistentState, SideAction, SlotAction, TurnScratch};
use rustc_hash::FxHashMap;

#[derive(Debug)]
pub(super) struct Transfer {
    pub step: StepResult,
    pub loss: [[f64; 6]; 2],
}

// Any possible target of actual-damage recoil is ineligible for KO
// collapse. Include ally hits, switches into a slot, and redirected hits.
// Admission excludes drain and exact damage readers even on the bench.
fn recoil_sides(ctx: &StaticContext, b: &HpSetBox, actions: [&SideAction; 2]) -> [bool; 2] {
    if matches!(&b.base.phase, BattlePhase::Switch { remaining_actions, .. } if !remaining_actions.is_empty())
    {
        return [true; 2];
    }
    let mut risk = [false; 2];
    for (s, side) in actions.iter().enumerate() {
        for &action in *side {
            let SlotAction::Move {
                slot,
                move_index,
                target_side,
                ..
            } = action
            else {
                continue;
            };
            let i = b.base.sides[s].active[slot as usize] as usize;
            let p = mon(&b.base, (s, i));
            for index in [
                move_index,
                p.charging_move_idx,
                p.locked_move_idx,
                p.encore_move_idx,
                -1,
            ] {
                let m = get_move_for_action(ctx, s, i, index);
                if m.recoil_num != 0 || m.drain_num != 0 {
                    if matches!(m.target, MoveTargetType::Normal | MoveTargetType::Any) {
                        risk[target_side.map_or(1 - s, usize::from)] = true;
                    } else {
                        return [true; 2];
                    }
                }
            }
        }
    }
    risk
}

// A useful large-box shortcut. Each witness can take damage from at most
// one action, once. With no early heal, threshold or self damage, a KO at
// maximum HP is then a KO at the same instant for every smaller input.
// In particular, no earlier KO can cause a different target selection.
fn single_hit<'a>(
    ctx: &StaticContext,
    b: &HpSetBox,
    actions: [&SideAction; 2],
    witnesses: &[Axis],
    mut outcomes: impl Iterator<Item = &'a StepOutcome>,
) -> bool {
    let side = witnesses[0].0;
    if !matches!(b.base.phase, BattlePhase::Turn)
        || witnesses.iter().any(|&(s, i)| {
            let p = mon(&b.base, (s, i));
            s != side
                || p.confusion_turns != 0
                || p.item_active
                    && matches!(
                        ctx.sides[s].team[i].item_spec.archetype,
                        ItemArchetype::SitrusBerry | ItemArchetype::LifeOrb
                    )
        })
    {
        return false;
    }
    let mut attacks = 0;
    for (s, row) in actions.iter().enumerate() {
        for &act in *row {
            let SlotAction::Move {
                slot,
                move_index,
                target_side,
                ..
            } = act
            else {
                continue;
            };
            let i = b.base.sides[s].active[slot as usize] as usize;
            let p = mon(&b.base, (s, i));
            if move_index < 0
                || p.charging_move_idx >= 0
                || p.locked_move_idx >= 0
                || p.encore_move_idx >= 0
                || p.pp[move_index as usize] == 0
            {
                return false;
            }
            let m = get_move_for_action(ctx, s, i, move_index);
            if m.category == MoveCategory::Status
                && matches!(
                    m.special_kind,
                    MoveSpecialKind::Protect | MoveSpecialKind::Tailwind
                )
            {
                continue;
            }
            if m.special_kind == MoveSpecialKind::Struggle
                || m.multihit_max > 0
                || m.recoil_num > 0
                || m.drain_num > 0
                || m.volatile_status != 0
                || m.secondaries.iter().any(|x| x.volatile_status != 0)
                || !matches!(
                    m.target,
                    MoveTargetType::Normal
                        | MoveTargetType::Any
                        | MoveTargetType::AdjacentFoe
                        | MoveTargetType::AllAdjacentFoes
                )
                || target_side == Some(s as u8)
            {
                return false;
            }
            attacks += usize::from(s != side);
        }
    }
    attacks == 1
        && outcomes.all(|o| match o.terminal {
            Some(t) => t == if side == 1 { 1. } else { -1. },
            None => witnesses.iter().all(|&axis| mon(&o.state, axis).fainted),
        })
}

pub(super) fn transfer(
    ctx: &StaticContext,
    b: &HpSetBox,
    a: &SideAction,
    d: &SideAction,
    scratch: &mut TurnScratch,
) -> Transfer {
    let mut step = step_battle_dist(ctx, &b.base, a, d, scratch);
    let mut loss = [[0.; 6]; 2];
    let varying: Vec<_> = b.varying().collect();
    if varying.is_empty() {
        return Transfer { step, loss };
    }
    let recoil = recoil_sides(ctx, b, [a, d]);
    let mut groups = FxHashMap::<Vec<Axis>, Vec<usize>>::default();
    let mut keep: Vec<_> = step.outcomes.iter().map(|o| o.prob).collect();
    for (j, o) in step.outcomes.iter().enumerate() {
        let mut witnesses = Vec::new();
        for &axis in &varying {
            if o.terminal.is_some() || mon(&o.state, axis).fainted {
                if recoil[axis.0] {
                    keep[j] = 0.;
                }
                witnesses.push(axis);
            } else if mon(&b.base, axis).item_active && !mon(&o.state, axis).item_active {
                witnesses.push(axis);
            }
        }
        if !witnesses.is_empty() {
            groups.entry(witnesses).or_default().push(j);
        }
    }
    for (axes, indices) in groups {
        // A replay limit controls work only. Never accept a sample as proof.
        let size = axes
            .iter()
            .fold(1usize, |n, &axis| n.saturating_mul(b.set(axis).len()));
        let one_hit = single_hit(
            ctx,
            b,
            [a, d],
            &axes,
            indices.iter().map(|&j| &step.outcomes[j]),
        );
        if !one_hit && size > 64 {
            for &j in &indices {
                keep[j] = 0.;
            }
        } else {
            let mut input = b.base.clone();
            let first = if one_hit { size - 1 } else { 1 };
            for mut rank in (first..size).rev() {
                if indices.iter().all(|&j| keep[j] == 0.) {
                    break;
                }
                for &(s, i) in &axes {
                    let set = b.set((s, i));
                    input.sides[s].pokemon[i].hp = if one_hit {
                        *set.last().unwrap()
                    } else {
                        set[rank % set.len()]
                    };
                    rank /= set.len();
                }
                let replay = step_battle_dist(ctx, &input, a, d, scratch);
                intersect(
                    ctx,
                    b,
                    &input,
                    &axes,
                    replay,
                    indices.iter().map(|&j| (j, &step.outcomes[j])),
                    &mut keep,
                );
            }
        }
        for j in indices {
            let o = &mut step.outcomes[j];
            let lost = o.prob - keep[j];
            if lost > 0. {
                crate::engine::branch::add_unknown_mass(&mut step.remaining_mass, lost);
                o.prob = keep[j];
                for &(s, i) in &axes {
                    loss[s][i] += lost / axes.len() as f64;
                }
            }
        }
    }
    step.outcomes.retain(|o| o.prob > 0.);
    Transfer { step, loss }
}

fn intersect<'a>(
    ctx: &StaticContext,
    b: &HpSetBox,
    input: &PersistentState,
    axes: &[Axis],
    replay: StepResult,
    outcomes: impl Iterator<Item = (usize, &'a StepOutcome)>,
    keep: &mut [f64],
) {
    // Canonical terminal keys only encode winner. Exact nonterminal
    // keys include all conditional HP weights and joint grouping.
    let mut law = FxHashMap::default();
    for mut o in replay.outcomes {
        if o.terminal.is_some() {
            o.state.canonicalize_in_place(ctx);
        }
        law.insert(o.state, o.prob);
    }
    for (j, outcome) in outcomes {
        if keep[j] == 0. {
            continue;
        }
        let mut key = outcome.state.clone();
        if outcome.terminal.is_some() {
            key.canonicalize_in_place(ctx);
        } else {
            for &(s, i) in axes {
                let p = &mut key.sides[s].pokemon[i];
                if p.fainted {
                    continue;
                }
                // Spent berry: demand the translated distribution
                // itself. A cap collision can only lose credit.
                let shift = |h| shifted(ctx, b, (s, i), h, mon(input, (s, i)).hp);
                p.hp = shift(p.hp);
                if let Some(dist) = &mut p.hp_dist {
                    for entry in dist.iter_mut() {
                        entry.hp = shift(entry.hp);
                    }
                }
            }
        }
        // Consume each mass at most once even if keys collide.
        keep[j] = keep[j].min(law.remove(&key).unwrap_or(0.));
    }
}

pub(super) fn shifted(ctx: &StaticContext, b: &HpSetBox, axis: Axis, hp: u16, input: u16) -> u16 {
    let (s, i) = axis;
    if hp == 0 {
        return 0;
    }
    hp.saturating_add(input - b.set(axis)[0])
        .min(ctx.sides[s].team[i].max_hp)
}

/// The native outcome is kept intact for the later probability integral.
/// Only its support is projected here, without mixing distinct joint groups.
pub(super) fn image(
    ctx: &StaticContext,
    b: &HpSetBox,
    o: &StepOutcome,
) -> Result<HpSetBox, &'static str> {
    let mut base = o.state.clone();
    for side in &mut base.sides {
        for p in &mut side.pokemon {
            p.hp_dist = None;
        }
    }
    let mut child = HpSetBox::new(ctx, base)?;
    for axis in axes(&o.state) {
        let mut set = Vec::new();
        for (hp, _) in draws(&o.state, axis) {
            for &input in b.set(axis) {
                set.push(shifted(ctx, b, axis, hp, input));
            }
        }
        child.replace(ctx, axis, set)?;
    }
    Ok(child)
}

pub(super) fn draws(state: &PersistentState, axis: Axis) -> impl Iterator<Item = (u16, f64)> + '_ {
    let p = mon(state, axis);
    p.hp_dist
        .iter()
        .flat_map(|d| d.iter().map(|e| (e.hp, e.prob)))
        .chain(p.hp_dist.is_none().then_some((p.hp, 1.)))
}
