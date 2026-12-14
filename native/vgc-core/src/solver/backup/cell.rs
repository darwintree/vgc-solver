//! Probability-weighted cell bounds and their provenance.

use crate::solver::arena::{
    faint_req_violated, BoundedOutcome, CellCoord, CellEquivClass, ChunkedArena, DEFAULT_LOWER,
    DEFAULT_UPPER, EPSILON,
};
use crate::solver::arena::{seqlock::Endpoint, SearchNode};
use crate::solver::pp_domain::{debit, PpDomainId, Requirements, Roster};
use crate::solver::search::SharedSolver;

use super::{clamp_bound, tightened, LOWER, UPPER};

/// Value and complete endpoint provenance for one side of a monotone box.
pub(crate) fn box_side(arena: &ChunkedArena, o: &mut BoundedOutcome, k: usize) -> Endpoint {
    let default = [DEFAULT_LOWER, DEFAULT_UPPER][k];
    let (lz_lo, lz_hi) = (
        o.lazy_lower.unwrap_or(DEFAULT_LOWER),
        o.lazy_upper.unwrap_or(DEFAULT_UPPER),
    );
    let raw = match [o.child, o.upper_child][k] {
        Some(id) => {
            let s = arena.get(id).bound.read();
            Some((
                [s.lower, s.upper][k],
                [s.lower_depth, s.upper_depth][k],
                [s.lower_faint_mask, s.upper_faint_mask][k],
                [s.lower_used_drain, s.upper_used_drain][k],
                [s.lower_pp_domain, s.upper_pp_domain][k],
            ))
        }
        None => {
            let lazy = (
                [lz_lo, lz_hi][k],
                [o.lazy_lower_depth, o.lazy_upper_depth][k],
                [o.lazy_lower_faint_mask, o.lazy_upper_faint_mask][k],
                [o.lazy_lower_used_drain, o.lazy_upper_used_drain][k],
                [o.lazy_lower_pp_domain, o.lazy_upper_pp_domain][k],
            );
            o.has_lazy_corner(k == LOWER).then_some(lazy)
        }
    };
    if let Some((value, depth, faint, drain, domain)) = raw {
        let req_faint = [o.lower_req_no_faint_mask, o.upper_req_no_faint_mask][k];
        let req_drain = [o.lower_req_no_drain, o.upper_req_no_drain][k];
        let valid = !faint_req_violated(k == LOWER, faint, req_faint) && (!req_drain || !drain);
        let stored = [o.valid_box_lower, o.valid_box_upper][k];
        let better = if k == LOWER {
            value > stored.unwrap_or(DEFAULT_LOWER) + EPSILON
        } else {
            value < stored.unwrap_or(DEFAULT_UPPER) - EPSILON
        };
        if valid && tightened(k, value) && better {
            if k == LOWER {
                o.valid_box_lower = Some(value);
                o.valid_box_lower_depth = depth;
                o.valid_box_lower_faint_mask = faint;
                o.valid_box_lower_used_drain = drain;
                o.valid_box_lower_pp_domain = domain;
            } else {
                o.valid_box_upper = Some(value);
                o.valid_box_upper_depth = depth;
                o.valid_box_upper_faint_mask = faint;
                o.valid_box_upper_used_drain = drain;
                o.valid_box_upper_pp_domain = domain;
            }
        }
    }
    let cache = [o.valid_box_lower, o.valid_box_upper][k].map(|stored| {
        (
            stored,
            [o.valid_box_lower_depth, o.valid_box_upper_depth][k],
            [o.valid_box_lower_faint_mask, o.valid_box_upper_faint_mask][k],
            [o.valid_box_lower_used_drain, o.valid_box_upper_used_drain][k],
            [o.valid_box_lower_pp_domain, o.valid_box_upper_pp_domain][k],
        )
    });
    match cache {
        Some(proof) if tightened(k, proof.0) => proof,
        _ => (default, 0, 0, false, PpDomainId::UNIVERSAL),
    }
}

/// Bounds and provenance of both sides of one outcome.
struct Pair {
    lo: f64,
    hi: f64,
    meta: [(u16, u16, bool, PpDomainId); 2],
}

fn outcome_pair(arena: &ChunkedArena, o: &mut BoundedOutcome) -> Pair {
    let flat = |value: f64| Pair {
        lo: value,
        hi: value,
        meta: [(0, 0, false, PpDomainId::UNIVERSAL); 2],
    };
    if let Some(utility) = o.utility {
        return flat(utility);
    }
    if o.box_data.is_some() {
        let lo = box_side(arena, o, LOWER);
        let hi = box_side(arena, o, UPPER);
        return Pair {
            lo: lo.0,
            hi: hi.0,
            meta: [(lo.1, lo.2, lo.3, lo.4), (hi.1, hi.2, hi.3, hi.4)],
        };
    }
    if let Some(id) = o.child {
        let s = arena.get(id).bound.read();
        return Pair {
            lo: s.lower,
            hi: s.upper,
            meta: [
                (
                    s.lower_depth,
                    s.lower_faint_mask,
                    s.lower_used_drain,
                    s.lower_pp_domain,
                ),
                (
                    s.upper_depth,
                    s.upper_faint_mask,
                    s.upper_used_drain,
                    s.upper_pp_domain,
                ),
            ],
        };
    }
    if o.lazy_snapshot.is_some() {
        return Pair {
            lo: o.lazy_lower.unwrap_or(DEFAULT_LOWER),
            hi: o.lazy_upper.unwrap_or(DEFAULT_UPPER),
            meta: [
                (
                    o.lazy_lower_depth,
                    o.lazy_lower_faint_mask,
                    o.lazy_lower_used_drain,
                    o.lazy_lower_pp_domain,
                ),
                (
                    o.lazy_upper_depth,
                    o.lazy_upper_faint_mask,
                    o.lazy_upper_used_drain,
                    o.lazy_upper_pp_domain,
                ),
            ],
        };
    }
    Pair {
        lo: DEFAULT_LOWER,
        hi: DEFAULT_UPPER,
        meta: [(0, 0, false, PpDomainId::UNIVERSAL); 2],
    }
}

// HP corners, lazy snapshots, and their materialized nodes all describe
// the same live moves. Only cache that mask. The endpoint IDs can change.
#[inline]
fn live_slots(arena: &ChunkedArena, o: &mut BoundedOutcome, k: usize) -> Option<u32> {
    if let Some(alive) = o.pp_alive {
        return Some(alive);
    }
    let child = if k == LOWER || o.box_data.is_none() {
        o.child
    } else {
        o.upper_child
    };
    let roster = match child {
        Some(id) => arena.get(id).roster,
        None => o
            .box_data
            .as_ref()
            .map(|b| b.base_state.as_ref())
            .or(o.lazy_snapshot.as_deref())
            .and_then(Roster::read),
    }?;
    o.pp_alive = Some(roster.alive);
    o.pp_alive
}

/// Recomputes one equivalence group's interval, mirroring _cellBounds.
pub(super) fn compute_cell_bounds(
    solver: &SharedSolver,
    node: &SearchNode,
    group: &mut CellEquivClass,
) -> (f64, f64) {
    let arena = &solver.arena;
    let mut proofs = [Requirements::default(); 2];
    let Some(outcomes) = group.outcomes.as_mut() else {
        return (group.lower, group.upper);
    };
    let (mut lower, mut upper) = (-group.remaining_probability, group.remaining_probability);
    let (mut depth, mut faint, mut drain) = ([0u16; 2], [0u16; 2], [false; 2]);
    let outcomes_len = outcomes.len();
    let mut previous = [None; 2];
    for outcome in outcomes.iter_mut() {
        let pair = outcome_pair(arena, outcome);
        let o_faint = outcome.faint_mask;
        for k in [LOWER, UPPER] {
            let value = [pair.lo, pair.hi][k];
            let (d, f, dr, id) = pair.meta[k];
            if value != [DEFAULT_LOWER, DEFAULT_UPPER][k] {
                if node.roster.is_some() && id != PpDomainId::UNIVERSAL && !proofs[k].blocked() {
                    if let Some(alive) = live_slots(arena, outcome, k) {
                        // Intersection is idempotent, including for repeated
                        // rolls. Exact zero can represent either KO or depletion.
                        if previous[k] != Some((id, alive)) {
                            proofs[k].include_alive(&arena.domains, id, alive);
                            previous[k] = Some((id, alive));
                        }
                    } else {
                        proofs[k].block();
                    }
                }
                depth[k] = depth[k].max(d.saturating_add(1));
                faint[k] |= o_faint | f;
                drain[k] |= dr;
            }
        }
        // A fused weighted sum has one rounding. Enclose it on both
        // sides, keeping deterministic unit-mass transitions exact.
        let p = outcome.probability;
        if p == 1.0 && outcomes_len == 1 && group.remaining_probability == 0.0 {
            (lower, upper) = (pair.lo, pair.hi);
        } else {
            lower = p.mul_add(pair.lo, lower).next_down();
            upper = p.mul_add(pair.hi, upper).next_up();
        }
    }

    let next_lower = clamp_bound(lower);
    let next_upper = clamp_bound(upper);
    let cost_invalidated = group.pp_cost.is_none();
    if cost_invalidated || next_lower > group.lower || next_upper < group.upper {
        if node.roster.is_none() {
            proofs = [Requirements::BLOCKED; 2];
            if cost_invalidated {
                group.pp_proofs = [Requirements::BLOCKED; 2];
            }
        } else {
            let cost = *group
                .pp_cost
                .get_or_insert_with(|| cell_debit(solver, node, &group.coords));
            if cost_invalidated {
                for existing in &mut group.pp_proofs {
                    existing.charge(&cost);
                }
            }
            for proof in &mut proofs {
                proof.charge(&cost);
            }
        }
        if next_lower > group.lower {
            group.pp_proofs[LOWER] = proofs[LOWER];
            group.lower = group.upper.min(next_lower);
            group.lower_depth = if next_lower > group.upper {
                depth[LOWER].max(group.upper_depth)
            } else {
                depth[LOWER]
            };
            group.lower_faint_mask = faint[LOWER];
            group.lower_used_drain = drain[LOWER];
        }
        if next_upper < group.upper {
            group.pp_proofs[UPPER] = proofs[UPPER];
            group.upper = group.lower.max(next_upper);
            group.upper_depth = if next_upper < group.lower {
                depth[UPPER].max(group.lower_depth)
            } else {
                depth[UPPER]
            };
            group.upper_faint_mask = faint[UPPER];
            group.upper_used_drain = drain[UPPER];
        }
    }
    (group.lower, group.upper)
}

// Equivalence can fold several actions into one group. Charge the union
// so its endpoint is applicable to every coordinate referencing the group.
fn cell_debit(solver: &SharedSolver, node: &SearchNode, coords: &[CellCoord]) -> [u8; 24] {
    let mut result = [0; 24];
    let (Some(a), Some(b)) = (node.actions1.get(), node.actions2.get()) else {
        return [255; 24];
    };
    for coord in coords {
        let cost = debit(
            &solver.ctx,
            &node.state,
            [&a[coord.i as usize], &b[coord.j as usize]],
            solver.analyzer.move_loss,
        );
        for (x, d) in result.iter_mut().zip(cost) {
            *x = (*x).max(d);
        }
    }
    result
}
