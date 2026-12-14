//! Validated parent box bound inheritance across HP-box subset splits.
//!
//! When a monotone HP box `B` has a validated bound `V*(s) >= L_B` (or `<= U_B`)
//! with provenance `(depth, faint_mask, used_drain)` holding for every concrete
//! state `s` in `B`, every sub-box `B_r` partitioning `B` inherits that bound
//! and provenance soundly (Lemma L3).

use crate::solver::arena::{
    faint_req_violated, BoundedOutcome, ChunkedArena, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON,
};
#[cfg(test)]
use crate::solver::pp_domain::PpDomainId;

pub(super) type ValidBound = crate::solver::arena::seqlock::Endpoint;

/// Returns a validated `(value, depth, faint_mask, used_drain)` bound on one
/// side of a monotone HP box that holds for every concrete state in the box.
pub(super) fn validated_box_bound(
    arena: &ChunkedArena,
    outcome: &BoundedOutcome,
    lower: bool,
) -> Option<ValidBound> {
    let mut best = if lower {
        outcome
            .valid_box_lower
            .filter(|&v| v > DEFAULT_LOWER + EPSILON)
            .map(|v| {
                (
                    v,
                    outcome.valid_box_lower_depth,
                    outcome.valid_box_lower_faint_mask,
                    outcome.valid_box_lower_used_drain,
                    outcome.valid_box_lower_pp_domain,
                )
            })
    } else {
        outcome
            .valid_box_upper
            .filter(|&v| v < DEFAULT_UPPER - EPSILON)
            .map(|v| {
                (
                    v,
                    outcome.valid_box_upper_depth,
                    outcome.valid_box_upper_faint_mask,
                    outcome.valid_box_upper_used_drain,
                    outcome.valid_box_upper_pp_domain,
                )
            })
    };

    if let Some((val, depth, faint, drain, domain)) = corner_state_full(arena, outcome, lower) {
        let (req_faint, req_drain, tightened) = if lower {
            (
                outcome.lower_req_no_faint_mask,
                outcome.lower_req_no_drain,
                val > DEFAULT_LOWER + EPSILON,
            )
        } else {
            (
                outcome.upper_req_no_faint_mask,
                outcome.upper_req_no_drain,
                val < DEFAULT_UPPER - EPSILON,
            )
        };
        let valid = !faint_req_violated(lower, faint, req_faint) && (!req_drain || !drain);
        if valid && tightened {
            let better = match best {
                None => true,
                Some((prev, _, _, _, _)) => {
                    if lower {
                        val > prev + EPSILON
                    } else {
                        val < prev - EPSILON
                    }
                }
            };
            if better {
                best = Some((val, depth, faint, drain, domain));
            }
        }
    }
    best
}

pub(super) fn corner_state_full(
    arena: &ChunkedArena,
    outcome: &BoundedOutcome,
    lower: bool,
) -> Option<ValidBound> {
    let child = if lower {
        outcome.child
    } else {
        outcome.upper_child
    };
    if let Some(id) = child {
        let s = arena.get(id).bound.read();
        return Some(if lower {
            (
                s.lower,
                s.lower_depth,
                s.lower_faint_mask,
                s.lower_used_drain,
                s.lower_pp_domain,
            )
        } else {
            (
                s.upper,
                s.upper_depth,
                s.upper_faint_mask,
                s.upper_used_drain,
                s.upper_pp_domain,
            )
        });
    }
    let lazy_present = if lower {
        outcome.lazy_lower_snapshot.is_some()
    } else {
        outcome.lazy_upper_snapshot.is_some()
    };
    lazy_present.then(|| {
        if lower {
            (
                outcome.lazy_lower.unwrap_or(DEFAULT_LOWER),
                outcome.lazy_lower_depth,
                outcome.lazy_lower_faint_mask,
                outcome.lazy_lower_used_drain,
                outcome.lazy_lower_pp_domain,
            )
        } else {
            (
                outcome.lazy_upper.unwrap_or(DEFAULT_UPPER),
                outcome.lazy_upper_depth,
                outcome.lazy_upper_faint_mask,
                outcome.lazy_upper_used_drain,
                outcome.lazy_upper_pp_domain,
            )
        }
    })
}

pub(super) fn apply_inherited_bounds(
    bo: &mut BoundedOutcome,
    lo: Option<ValidBound>,
    hi: Option<ValidBound>,
) {
    if bo.box_data.is_some() {
        if let Some((v, d, f, dr, domain)) = lo {
            if v > bo.valid_box_lower.unwrap_or(DEFAULT_LOWER) + EPSILON {
                bo.valid_box_lower = Some(v);
                bo.valid_box_lower_depth = d;
                bo.valid_box_lower_faint_mask = f;
                bo.valid_box_lower_used_drain = dr;
                bo.valid_box_lower_pp_domain = domain;
            }
        }
        if let Some((v, d, f, dr, domain)) = hi {
            if v < bo.valid_box_upper.unwrap_or(DEFAULT_UPPER) - EPSILON {
                bo.valid_box_upper = Some(v);
                bo.valid_box_upper_depth = d;
                bo.valid_box_upper_faint_mask = f;
                bo.valid_box_upper_used_drain = dr;
                bo.valid_box_upper_pp_domain = domain;
            }
        }
    } else if bo.child.is_none() && bo.lazy_snapshot.is_some() {
        if let Some((v, d, f, dr, domain)) = lo {
            if v > bo.lazy_lower.unwrap_or(DEFAULT_LOWER) + EPSILON {
                bo.lazy_lower = Some(v);
                bo.lazy_lower_depth = d;
                bo.lazy_lower_faint_mask = f;
                bo.lazy_lower_used_drain = dr;
                bo.lazy_lower_pp_domain = domain;
            }
        }
        if let Some((v, d, f, dr, domain)) = hi {
            if v < bo.lazy_upper.unwrap_or(DEFAULT_UPPER) - EPSILON {
                bo.lazy_upper = Some(v);
                bo.lazy_upper_depth = d;
                bo.lazy_upper_faint_mask = f;
                bo.lazy_upper_used_drain = dr;
                bo.lazy_upper_pp_domain = domain;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use smallvec::SmallVec;

    use super::*;
    use crate::solver::arena::ChunkedArena;
    use crate::solver::signatures::{AxisMonoMode, MonotoneBoxData, MultiHpAxis};
    use crate::state::{HpEntry, PersistentState, PokemonState};

    fn dummy_state() -> Arc<PersistentState> {
        let mut st = PersistentState::default();
        for side in &mut st.sides {
            side.pokemon.push(PokemonState {
                hp: 100,
                ..PokemonState::default()
            });
            side.active = [0, -1];
            side.active_len = 1;
        }
        Arc::new(st)
    }

    fn dummy_box(base: Arc<PersistentState>) -> BoundedOutcome {
        let axis = MultiHpAxis {
            side: 0,
            poke_idx: 0,
            entries: SmallVec::from_slice(&[
                HpEntry { hp: 80, prob: 0.5 },
                HpEntry { hp: 90, prob: 0.5 },
            ]),
            mode: AxisMonoMode::Unconditional,
            no_lower_cond: false,
            no_upper_cond: false,
        };
        BoundedOutcome::monotone_box(Arc::new(MonotoneBoxData {
            prob: 1.0,
            faint_mask: 0,
            lower_req_no_faint_mask: 0,
            lower_req_no_drain: false,
            upper_req_no_faint_mask: 0,
            upper_req_no_drain: false,
            base_state: base,
            parent_fainted_mask: 0,
            axes: vec![axis],
            can_lower: true,
            can_upper: true,
            tail: None,
        }))
    }

    #[test]
    fn validated_bound_rejects_violated_corner_but_keeps_cached_bound() {
        let arena = ChunkedArena::new();
        let base = dummy_state();
        let mut parent = dummy_box(base.clone());
        parent.lower_req_no_faint_mask = 1;
        parent.lazy_lower_snapshot = Some(base.clone());
        parent.lazy_lower = Some(0.8);
        parent.lazy_lower_depth = 3;
        parent.lazy_lower_faint_mask = 1; // violates lower_req_no_faint_mask
        assert!(validated_box_bound(&arena, &parent, true).is_none());

        parent.valid_box_lower = Some(0.4);
        parent.valid_box_lower_pp_domain = PpDomainId::UNIVERSAL;
        parent.valid_box_lower_depth = 2;
        parent.valid_box_lower_faint_mask = 0;
        parent.valid_box_lower_used_drain = false;
        assert_eq!(
            validated_box_bound(&arena, &parent, true),
            Some((0.4, 2, 0, false, PpDomainId::UNIVERSAL))
        );

        let mut child_box = dummy_box(base.clone());
        apply_inherited_bounds(
            &mut child_box,
            Some((0.4, 2, 0, false, PpDomainId::UNIVERSAL)),
            Some((0.7, 4, 0, true, PpDomainId::UNIVERSAL)),
        );
        assert_eq!(child_box.valid_box_lower, Some(0.4));
        assert_eq!(child_box.valid_box_lower_depth, 2);
        assert_eq!(child_box.valid_box_upper, Some(0.7));
        assert_eq!(child_box.valid_box_upper_depth, 4);
        assert!(child_box.valid_box_upper_used_drain);

        let mut lazy_leaf = BoundedOutcome::concrete_lazy(0.5, base, 0);
        apply_inherited_bounds(
            &mut lazy_leaf,
            Some((0.4, 2, 0, false, PpDomainId::UNIVERSAL)),
            Some((0.7, 4, 0, true, PpDomainId::UNIVERSAL)),
        );
        assert_eq!(lazy_leaf.lazy_lower, Some(0.4));
        assert_eq!(lazy_leaf.lazy_upper, Some(0.7));
        assert!(lazy_leaf.lazy_upper_used_drain);
        assert_eq!(lazy_leaf.lazy_upper_pp_domain, PpDomainId::UNIVERSAL);
        assert_eq!(child_box.valid_box_lower_pp_domain, PpDomainId::UNIVERSAL);
    }
}
