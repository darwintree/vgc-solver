//! Concrete / monotone-box child selection mirroring `selectCellChild`.

use crate::solver::arena::{
    faint_req_violated, BoundedOutcome, ChunkedArena, NodeId, NodeMatrix, SearchNode,
    DEFAULT_LOWER, DEFAULT_UPPER, EPSILON,
};
use crate::solver::residual::Allocation;

use super::groups;
use super::scratch::{ChildSelectScratch, GroupEntry, GroupMember};
use super::{ChildSelection, FULL_SPREAD, KIND_SNAPSHOT};

const TARGET_LOWER_BITS: u16 = 0x0fc0;
const TARGET_UPPER_BITS: u16 = 0x003f;

pub(crate) struct Ctx<'a> {
    pub(crate) arena: &'a ChunkedArena,
    pub(crate) node: &'a SearchNode,
    pub(crate) large: bool,
    pub(crate) prefer_lower: bool,
    pub(crate) min_gap: f64,
    prefer_knockouts: bool,
}

pub(crate) fn realized_lower(outcome: &BoundedOutcome, arena: &ChunkedArena) -> (f64, u16, bool) {
    match outcome.child {
        Some(id) => {
            let snap = arena.get(id).bound.read();
            (snap.lower, snap.lower_faint_mask, snap.lower_used_drain)
        }
        None => (
            outcome.lazy_lower.unwrap_or(DEFAULT_LOWER),
            outcome.lazy_lower_faint_mask,
            outcome.lazy_lower_used_drain,
        ),
    }
}

pub(crate) fn realized_upper(outcome: &BoundedOutcome, arena: &ChunkedArena) -> (f64, u16, bool) {
    match outcome.upper_child {
        Some(id) => {
            let snap = arena.get(id).bound.read();
            (snap.upper, snap.upper_faint_mask, snap.upper_used_drain)
        }
        None => (
            outcome.lazy_upper.unwrap_or(DEFAULT_UPPER),
            outcome.lazy_upper_faint_mask,
            outcome.lazy_upper_used_drain,
        ),
    }
}

pub(crate) fn lower_violated(outcome: &BoundedOutcome, val: f64, faint: u16, drain: bool) -> bool {
    val > DEFAULT_LOWER + EPSILON
        && (faint_req_violated(true, faint, outcome.lower_req_no_faint_mask)
            || (outcome.lower_req_no_drain && drain))
}

pub(crate) fn upper_violated(outcome: &BoundedOutcome, val: f64, faint: u16, drain: bool) -> bool {
    val < DEFAULT_UPPER - EPSILON
        && (faint_req_violated(false, faint, outcome.upper_req_no_faint_mask)
            || (outcome.upper_req_no_drain && drain))
}

pub(super) fn corner_lo(outcome: &BoundedOutcome, arena: &ChunkedArena) -> f64 {
    let (val, faint, drain) = realized_lower(outcome, arena);
    let base = if outcome.has_corner(true) && !lower_violated(outcome, val, faint, drain) {
        val
    } else {
        DEFAULT_LOWER
    };
    base.max(outcome.valid_box_lower.unwrap_or(DEFAULT_LOWER))
}

pub(super) fn corner_hi(outcome: &BoundedOutcome, arena: &ChunkedArena) -> f64 {
    let (val, faint, drain) = realized_upper(outcome, arena);
    let base = if outcome.has_corner(false) && !upper_violated(outcome, val, faint, drain) {
        val
    } else {
        DEFAULT_UPPER
    };
    base.min(outcome.valid_box_upper.unwrap_or(DEFAULT_UPPER))
}

fn action_count(actions: Option<&Vec<crate::state::SideAction>>) -> usize {
    actions.map_or(1, |a| a.len()).max(1)
}

fn eff_score(ctx: &Ctx<'_>, raw: f64, child: Option<NodeId>, faint: u16) -> f64 {
    if !ctx.large {
        return raw;
    }
    let mut est = if ctx.prefer_lower {
        action_count(ctx.node.actions2.get())
    } else {
        action_count(ctx.node.actions1.get())
    };
    if let Some(n) = child
        .map(|id| ctx.arena.get(id))
        .filter(|n| n.is_initialized())
    {
        est = if ctx.prefer_lower {
            action_count(n.actions2.get())
        } else {
            action_count(n.actions1.get())
        };
    } else {
        let bits = if ctx.prefer_lower {
            TARGET_LOWER_BITS
        } else {
            TARGET_UPPER_BITS
        };
        if faint & bits != 0 {
            est = est.div_ceil(8).max(4);
        }
    }
    let score = raw / (est as f64).sqrt();
    if !ctx.prefer_knockouts {
        return score;
    }
    // Rank only. A net KO removes a future combatant even when a forced
    // replacement keeps both active slots occupied. In wide doubles that
    // saves roughly a slot's move/target combinations on a later turn.
    // Keep raw probability * gap for mass comparisons and L6 backups.
    let net = (faint & TARGET_LOWER_BITS).count_ones() as i32
        - (faint & TARGET_UPPER_BITS).count_ones() as i32;
    score * 12_f64.powi(if ctx.prefer_lower { net } else { -net })
}

pub(crate) fn child_gap(arena: &ChunkedArena, id: NodeId) -> f64 {
    let snap = arena.get(id).bound.read();
    snap.upper - snap.lower
}

pub(crate) fn corner_gap(
    ctx: &Ctx<'_>,
    scratch: &ChildSelectScratch,
    outcome: &BoundedOutcome,
    lower: bool,
) -> f64 {
    let (node, lazy, violated, val) = if lower {
        let (val, faint, drain) = realized_lower(outcome, ctx.arena);
        (
            outcome.child,
            outcome.has_lazy_corner(true),
            lower_violated(outcome, val, faint, drain),
            val,
        )
    } else {
        let (val, faint, drain) = realized_upper(outcome, ctx.arena);
        (
            outcome.upper_child,
            outcome.has_lazy_corner(false),
            upper_violated(outcome, val, faint, drain),
            val,
        )
    };
    if violated {
        return 0.0;
    }
    if let Some(id) = node {
        if scratch.path.contains(&id) {
            return 0.0;
        }
        return child_gap(ctx.arena, id);
    }
    if lazy && !scratch.limit_reached {
        return if lower {
            (DEFAULT_UPPER - val).max(0.0)
        } else {
            (val - DEFAULT_LOWER).max(0.0)
        };
    }
    0.0
}

fn descendable(ctx: &Ctx<'_>, limit_reached: bool, outcome: &BoundedOutcome, lower: bool) -> bool {
    let (node, lazy, violated) = if lower {
        let (val, faint, drain) = realized_lower(outcome, ctx.arena);
        (
            outcome.child,
            outcome.has_lazy_corner(true) && !limit_reached,
            lower_violated(outcome, val, faint, drain),
        )
    } else {
        let (val, faint, drain) = realized_upper(outcome, ctx.arena);
        (
            outcome.upper_child,
            outcome.has_lazy_corner(false) && !limit_reached,
            upper_violated(outcome, val, faint, drain),
        )
    };
    if violated {
        return false;
    }
    match node {
        Some(id) => child_gap(ctx.arena, id) > ctx.min_gap,
        None => lazy,
    }
}

/// Runs `selectCellChild` over one cell's outcomes.
#[allow(clippy::too_many_arguments)]
pub(super) fn select(
    arena: &ChunkedArena,
    node: &SearchNode,
    matrix: &NodeMatrix,
    outcomes: &[BoundedOutcome],
    prefer_lower: bool,
    prefer_knockouts: bool,
    min_gap: f64,
    allocation: Option<Allocation>,
    scratch: &mut ChildSelectScratch,
) -> (ChildSelection, Option<usize>) {
    let ctx = Ctx {
        arena,
        node,
        large: matrix.m * matrix.n > 25,
        prefer_knockouts: prefer_knockouts
            && node
                .state
                .sides
                .iter()
                .all(|side| side.pokemon.iter().filter(|p| !p.fainted).nth(2).is_some()),
        prefer_lower,
        min_gap,
    };
    // Cap only the ranking score. Keep raw mass for the untouched and
    // opaque guards and for the caller's max_single_score.
    let rank = |raw, child, faint| {
        let useful = allocation.map_or(raw, |plan| plan.useful(raw));
        eff_score(&ctx, useful, child, faint)
    };
    let limit_reached = scratch.limit_reached;
    scratch.groups.clear();
    let mut best_single = None;
    let mut best_single_score = -1.0;
    let mut best_lazy: Option<usize> = None;
    let mut best_lazy_score = -1.0;
    let mut best_corner: Option<usize> = None;
    let mut best_corner_score = -1.0;
    let mut best_opaque: Option<usize> = None;
    let mut best_opaque_score = -1.0;
    let mut best_opaque_prob = 0.0;
    let mut best_opaque_violated = false;
    let mut best_untouched = 0.0;
    let mut max_single = -1.0f64;

    for (idx, outcome) in outcomes.iter().enumerate() {
        if outcome.utility.is_some() {
            continue;
        }
        if outcome.box_data.is_some() {
            let lo = corner_lo(outcome, arena);
            let hi = corner_hi(outcome, arena);
            let box_gap = hi - lo;
            if box_gap <= min_gap {
                continue;
            }
            let raw = outcome.probability * box_gap;
            max_single = max_single.max(raw);
            let ref_child = if prefer_lower {
                outcome.child.or(outcome.upper_child)
            } else {
                outcome.upper_child.or(outcome.child)
            };
            let score = rank(raw, ref_child, outcome.faint_mask);
            let lo_can = descendable(&ctx, limit_reached, outcome, true);
            let hi_can = descendable(&ctx, limit_reached, outcome, false);
            let (lo_val, lo_faint, lo_drain) = realized_lower(outcome, arena);
            let (hi_val, hi_faint, hi_drain) = realized_upper(outcome, arena);
            let lo_bad =
                outcome.has_corner(true) && lower_violated(outcome, lo_val, lo_faint, lo_drain);
            let hi_bad =
                outcome.has_corner(false) && upper_violated(outcome, hi_val, hi_faint, hi_drain);
            let lo_ok = outcome.has_corner(true) && !lo_bad;
            let hi_ok = outcome.has_corner(false) && !hi_bad;
            let has_wanted = if prefer_lower { lo_ok } else { hi_ok };
            if has_wanted || (limit_reached && (lo_ok || hi_ok)) {
                if score > best_corner_score + EPSILON {
                    best_corner_score = score;
                    best_corner = Some(idx);
                }
                let wanted_can = if prefer_lower { lo_can } else { hi_can };
                if wanted_can
                    && box_gap >= FULL_SPREAD - EPSILON
                    && outcome.probability > best_untouched
                {
                    best_untouched = outcome.probability;
                }
            } else if score > best_opaque_score + EPSILON {
                best_opaque_score = score;
                best_opaque = Some(idx);
                best_opaque_prob = outcome.probability;
                best_opaque_violated = if prefer_lower { lo_bad } else { hi_bad };
            }
            continue;
        }
        if outcome.child.is_none() && outcome.lazy_snapshot.is_some() {
            let gap = outcome.lazy_upper.unwrap_or(DEFAULT_UPPER)
                - outcome.lazy_lower.unwrap_or(DEFAULT_LOWER);
            if gap <= min_gap {
                continue;
            }
            let raw = outcome.probability * gap;
            max_single = max_single.max(raw);
            if gap >= FULL_SPREAD - EPSILON && outcome.probability > best_untouched {
                best_untouched = outcome.probability;
            }
            if limit_reached {
                continue;
            }
            let score = rank(raw, None, outcome.faint_mask);
            if score > best_lazy_score + EPSILON {
                best_lazy = Some(idx);
                best_lazy_score = score;
            }
            continue;
        }
        let Some(child) = outcome.child else {
            continue;
        };
        let gap = child_gap(arena, child);
        if gap <= min_gap {
            continue;
        }
        let raw = outcome.probability * gap;
        max_single = max_single.max(raw);
        if scratch.path.contains(&child) {
            continue;
        }
        if gap >= FULL_SPREAD - EPSILON && outcome.probability > best_untouched {
            best_untouched = outcome.probability;
        }
        let score = rank(raw, Some(child), outcome.faint_mask);
        match arena.get(child).mono_sig.get().and_then(|s| s.as_ref()) {
            None => {
                if score > best_single_score {
                    best_single = Some((child, idx));
                    best_single_score = score;
                }
            }
            Some(sig) => {
                let g = scratch
                    .groups
                    .iter()
                    .position(|entry| {
                        entry.hash == sig.group_hash
                            && entry.kind == sig.kind
                            && entry.members.first().is_some_and(|m| {
                                arena
                                    .get(m.child)
                                    .mono_sig
                                    .get()
                                    .and_then(|s| s.as_ref())
                                    .is_some_and(|s| s.group_key == sig.group_key)
                            })
                    })
                    .unwrap_or_else(|| {
                        let idx = scratch.groups.len();
                        scratch.groups.push(GroupEntry {
                            hash: sig.group_hash,
                            kind: sig.kind,
                            score: 0.0,
                            members: Default::default(),
                        });
                        idx
                    });
                scratch.groups[g].score += score;
                scratch.groups[g].members.push(GroupMember {
                    outcome_idx: idx,
                    child,
                    prob: outcome.probability,
                });
            }
        }
    }

    let mut best_group: Option<usize> = None;
    let mut best_group_score = -1.0f64;
    for (idx, entry) in scratch.groups.iter().enumerate() {
        if entry.score > best_group_score + EPSILON {
            best_group_score = entry.score;
            best_group = Some(idx);
        }
    }
    let best_concrete = best_corner_score
        .max(best_group_score)
        .max(best_single_score)
        .max(best_lazy_score);
    // A tiny unresolved branch must not indefinitely defer a larger
    // unknown mass. Prefer a fresh concrete branch of comparable mass.
    let defer_opaque = ctx.large
        && !best_opaque_violated
        && best_concrete > 0.0
        && best_untouched >= best_opaque_prob;
    let split = |outcome_idx| ChildSelection::Split {
        outcome_idx,
        max_single_score: max_single,
    };
    let materialize = |outcome_idx| ChildSelection::MaterializeLazy {
        outcome_idx,
        kind: KIND_SNAPSHOT,
        max_single_score: max_single,
    };
    let descend = |node_id| ChildSelection::Child {
        node_id,
        max_single_score: max_single,
    };
    if let Some(idx) = best_opaque {
        if !limit_reached && !defer_opaque && best_opaque_score >= best_concrete - EPSILON {
            return (split(idx), None);
        }
    }
    if let Some(idx) = best_corner {
        if best_corner_score >= best_group_score - EPSILON
            && best_corner_score >= best_single_score - EPSILON
            && best_corner_score >= best_lazy_score - EPSILON
        {
            let choice = super::corner::resolve_corner_box(
                &ctx,
                scratch,
                limit_reached,
                &outcomes[idx],
                idx,
                max_single,
            );
            return (choice, Some(idx));
        }
    }
    if let Some(idx) = best_lazy {
        if best_lazy_score >= best_group_score - EPSILON
            && best_lazy_score >= best_single_score - EPSILON
        {
            return (materialize(idx), None);
        }
    }
    if best_group.is_none() || best_single_score > best_group_score + EPSILON {
        if let Some((node_id, idx)) = best_single {
            return (descend(node_id), Some(idx));
        }
        if let Some(idx) = best_lazy {
            return (materialize(idx), None);
        }
        if let Some(idx) = best_opaque {
            if !limit_reached {
                return (split(idx), None);
            }
        }
        return (
            ChildSelection::None {
                max_single_score: max_single,
            },
            None,
        );
    }
    let group = &scratch.groups[best_group.unwrap()];
    let member = groups::pick(arena, group, prefer_lower);
    (descend(member.child), Some(member.outcome_idx))
}
