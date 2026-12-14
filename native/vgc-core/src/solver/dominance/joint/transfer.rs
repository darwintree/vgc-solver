//! Joint HPxPP transfer rules, mirroring src/bounded/dominance.ts lines 48-175.
//!
//! These are pure functions over a joint group's static axis metadata.

use crate::solver::arena::{ALL_ADJ_P1_BIT, ALL_ADJ_P2_BIT, EPSILON};

use super::{JointGroupView, JointWitness};
use crate::solver::dominance::pp::pp_vectors_compatible;

/// Conservative faint mask after certifying `target.lower >= w.val`, or None.
#[inline]
pub fn joint_transfer_lower_mask(
    w: &JointWitness,
    t_vec: &[i16],
    t_pp: &[u8],
    group: &JointGroupView,
) -> Option<u16> {
    let mut out_faint = w.faint_mask;
    for (c, (&tv, &wv)) in t_vec.iter().zip(w.vec.iter()).enumerate() {
        if tv < wv {
            return None;
        }
        if tv > wv {
            let mode = group.modes[c];
            if group.sides[c] == 0 {
                // P1 HP increased: conditional modes need a never-fainted P1 mon
                // (or no AllAdjacent move used for NoAllAdjSelf mode == 3).
                if mode == 3 {
                    if (w.faint_mask & group.bits[c]) != 0 && (w.faint_mask & ALL_ADJ_P1_BIT) != 0
                    {
                        return None;
                    }
                } else if mode != 0 && (w.faint_mask & group.bits[c]) != 0 {
                    return None;
                }
            } else {
                // P2 HP decreased: survive-self / no-all-adj-self forbids it,
                // no-drain-opp needs !usedDrain.
                if mode == 2 || mode == 3 {
                    return None;
                }
                if mode == 1 && w.used_drain {
                    return None;
                }
                out_faint |= group.bits[c];
            }
        }
    }
    let thr = group.max_pp_loss_per_turn as u16 * w.depth;
    if !pp_vectors_compatible(t_pp, &w.pp, thr) {
        return None;
    }
    Some(out_faint)
}

/// Conservative faint mask after certifying `target.upper <= w.val`, or None.
#[inline]
pub fn joint_transfer_upper_mask(
    w: &JointWitness,
    t_vec: &[i16],
    t_pp: &[u8],
    group: &JointGroupView,
) -> Option<u16> {
    let mut out_faint = w.faint_mask;
    for (c, (&tv, &wv)) in t_vec.iter().zip(w.vec.iter()).enumerate() {
        if tv > wv {
            return None;
        }
        if tv < wv {
            let mode = group.modes[c];
            if group.sides[c] == 1 {
                // P2 HP increased: conditional modes need a never-fainted P2 mon
                // (or no AllAdjacent move used for NoAllAdjSelf mode == 3).
                if mode == 3 {
                    if (w.faint_mask & group.bits[c]) != 0 && (w.faint_mask & ALL_ADJ_P2_BIT) != 0
                    {
                        return None;
                    }
                } else if mode != 0 && (w.faint_mask & group.bits[c]) != 0 {
                    return None;
                }
            } else {
                // P1 HP decreased: survive-self / no-all-adj-self forbids it,
                // no-drain-opp needs !usedDrain.
                if mode == 2 || mode == 3 {
                    return None;
                }
                if mode == 1 && w.used_drain {
                    return None;
                }
                out_faint |= group.bits[c];
            }
        }
    }
    let thr = group.max_pp_loss_per_turn as u16 * w.depth;
    if !pp_vectors_compatible(t_pp, &w.pp, thr) {
        return None;
    }
    Some(out_faint)
}

/// True when lower witness e covers every target c covers, within `val_eps`.
pub(crate) fn joint_lower_witness_dominates_eps(
    e: &JointWitness,
    c: &JointWitness,
    group: &JointGroupView,
    val_eps: f64,
) -> bool {
    if e.val < c.val - val_eps || e.depth > c.depth {
        return false;
    }
    if (e.faint_mask & !c.faint_mask) != 0 {
        return false;
    }
    if e.used_drain && !c.used_drain {
        return false;
    }
    for (k, (&ev, &cv)) in e.vec.iter().zip(c.vec.iter()).enumerate() {
        if ev > cv {
            return false;
        }
        if ev < cv {
            let mode = group.modes[k];
            if group.sides[k] == 0 {
                if mode == 3 {
                    if (e.faint_mask & group.bits[k]) != 0 && (e.faint_mask & ALL_ADJ_P1_BIT) != 0
                    {
                        return false;
                    }
                } else if mode != 0 && (e.faint_mask & group.bits[k]) != 0 {
                    return false;
                }
            } else {
                if mode == 2 || mode == 3 {
                    return false;
                }
                if mode == 1 && e.used_drain {
                    return false;
                }
            }
        }
    }
    let margin = (group.max_pp_loss_per_turn as u16 * e.depth + 1).max(3);
    pp_vectors_compatible(&e.pp, &c.pp, margin - 1)
}

/// True when lower witness e covers every target c covers, no stronger.
pub fn joint_lower_witness_dominates(
    e: &JointWitness,
    c: &JointWitness,
    group: &JointGroupView,
) -> bool {
    joint_lower_witness_dominates_eps(e, c, group, EPSILON)
}

/// True when upper witness e covers every target c covers, within `val_eps`.
pub(crate) fn joint_upper_witness_dominates_eps(
    e: &JointWitness,
    c: &JointWitness,
    group: &JointGroupView,
    val_eps: f64,
) -> bool {
    if e.val > c.val + val_eps || e.depth > c.depth {
        return false;
    }
    if (e.faint_mask & !c.faint_mask) != 0 {
        return false;
    }
    if e.used_drain && !c.used_drain {
        return false;
    }
    for (k, (&ev, &cv)) in e.vec.iter().zip(c.vec.iter()).enumerate() {
        if ev < cv {
            return false;
        }
        if ev > cv {
            let mode = group.modes[k];
            if group.sides[k] == 1 {
                if mode == 3 {
                    if (e.faint_mask & group.bits[k]) != 0 && (e.faint_mask & ALL_ADJ_P2_BIT) != 0
                    {
                        return false;
                    }
                } else if mode != 0 && (e.faint_mask & group.bits[k]) != 0 {
                    return false;
                }
            } else {
                if mode == 2 || mode == 3 {
                    return false;
                }
                if mode == 1 && e.used_drain {
                    return false;
                }
            }
        }
    }
    let margin = (group.max_pp_loss_per_turn as u16 * e.depth + 1).max(3);
    pp_vectors_compatible(&e.pp, &c.pp, margin - 1)
}

/// True when upper witness e covers every target c covers, no weaker.
pub fn joint_upper_witness_dominates(
    e: &JointWitness,
    c: &JointWitness,
    group: &JointGroupView,
) -> bool {
    joint_upper_witness_dominates_eps(e, c, group, EPSILON)
}
