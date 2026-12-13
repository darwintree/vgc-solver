//! Pure finite-horizon Protect/Endure Markov-chain helpers.
//!
//! Success probability of extending a streak `s` is `1 / min(729, 3^s)`,
//! so a streak of 6 or more can no longer be extended. Each step of the chain
//! either advances two slot streaks together (`p0 * p1`), advances exactly one
//! (`p0 * q1 + q0 * p1`) or fails both (`q0 * q1`).

use crate::solver::arena::{DEFAULT_LOWER, DEFAULT_UPPER};

/// Exact per-slot success probability for a protect streak of `streak`.
pub fn streak_success_prob(streak: u8) -> f64 {
    if streak >= 6 {
        return 1.0 / 729.0;
    }
    1.0 / 3u32.pow(streak as u32) as f64
}

/// Inputs for the upper-bound chain (P1 stalling side proving `node.upper`).
#[derive(Debug, Clone, Copy)]
pub struct StreakContract {
    pub s0: u8,
    pub s1: u8,
    pub one_slot: bool,
    pub steps: u32,
    pub non_stall: f64,
    pub self_fail: f64,
    pub self_at_k_base: f64,
    pub has_single0: bool,
    pub single0_fail: f64,
    pub single0_at_k: f64,
    pub has_single1: bool,
    pub single1_fail: f64,
    pub single1_at_k: f64,
    pub has_mix: bool,
    pub mix_fail: f64,
    pub mix_at_k: f64,
}

/// Rolls the upper chain backwards from `DEFAULT_UPPER` and returns the root value.
pub fn contract_streak_upper(p: &StreakContract) -> f64 {
    let mut next = DEFAULT_UPPER;
    for step in (0..p.steps).rev() {
        let p0 = streak_success_prob(p.s0.saturating_add(step as u8));
        let q0 = 1.0 - p0;
        let v_self;
        let mut v_single0 = DEFAULT_LOWER;
        let mut v_single1 = DEFAULT_LOWER;
        let mut v_mix = DEFAULT_LOWER;
        if p.one_slot {
            v_self = q0 * p.self_fail + p0 * next;
            if p.has_mix {
                let cons = q0 * p.mix_fail + p0 * DEFAULT_UPPER;
                v_mix = if step == 0 {
                    p.mix_at_k.min(cons)
                } else {
                    cons
                };
            }
        } else {
            let p1 = streak_success_prob(p.s1.saturating_add(step as u8));
            let q1 = 1.0 - p1;
            let self_cons =
                (q0 * q1) * p.self_fail + (p0 * q1 + q0 * p1) * DEFAULT_UPPER + (p0 * p1) * next;
            v_self = if step == 0 {
                (p.self_at_k_base + (p0 * p1) * next).min(self_cons)
            } else {
                self_cons
            };
            if p.has_single0 {
                let cons = q0 * p.single0_fail + p0 * DEFAULT_UPPER;
                v_single0 = if step == 0 {
                    p.single0_at_k.min(cons)
                } else {
                    cons
                };
            }
            if p.has_single1 {
                let cons = q1 * p.single1_fail + p1 * DEFAULT_UPPER;
                v_single1 = if step == 0 {
                    p.single1_at_k.min(cons)
                } else {
                    cons
                };
            }
            if p.has_mix {
                let cons = (q0 * q1) * p.mix_fail + (1.0 - q0 * q1) * DEFAULT_UPPER;
                v_mix = if step == 0 {
                    p.mix_at_k.min(cons)
                } else {
                    cons
                };
            }
        }
        next = p
            .non_stall
            .max(v_self)
            .max(v_single0)
            .max(v_single1)
            .max(v_mix);
    }
    next
}

/// Rolls the lower chain forwards from `DEFAULT_LOWER` and returns the root value.
pub fn contract_streak_lower(p: &StreakContract) -> f64 {
    let mut next = DEFAULT_LOWER;
    for step in (0..p.steps).rev() {
        let p0 = streak_success_prob(p.s0.saturating_add(step as u8));
        let q0 = 1.0 - p0;
        let v_self;
        let mut v_single0 = DEFAULT_UPPER;
        let mut v_single1 = DEFAULT_UPPER;
        let mut v_mix = DEFAULT_UPPER;
        if p.one_slot {
            v_self = q0 * p.self_fail + p0 * next;
            if p.has_mix {
                let cons = q0 * p.mix_fail + p0 * DEFAULT_LOWER;
                v_mix = if step == 0 {
                    p.mix_at_k.max(cons)
                } else {
                    cons
                };
            }
        } else {
            let p1 = streak_success_prob(p.s1.saturating_add(step as u8));
            let q1 = 1.0 - p1;
            let self_cons =
                (q0 * q1) * p.self_fail + (p0 * q1 + q0 * p1) * DEFAULT_LOWER + (p0 * p1) * next;
            v_self = if step == 0 {
                (p.self_at_k_base + (p0 * p1) * next).max(self_cons)
            } else {
                self_cons
            };
            if p.has_single0 {
                let cons = q0 * p.single0_fail + p0 * DEFAULT_LOWER;
                v_single0 = if step == 0 {
                    p.single0_at_k.max(cons)
                } else {
                    cons
                };
            }
            if p.has_single1 {
                let cons = q1 * p.single1_fail + p1 * DEFAULT_LOWER;
                v_single1 = if step == 0 {
                    p.single1_at_k.max(cons)
                } else {
                    cons
                };
            }
            if p.has_mix {
                let cons = (q0 * q1) * p.mix_fail + (1.0 - q0 * q1) * DEFAULT_LOWER;
                v_mix = if step == 0 {
                    p.mix_at_k.max(cons)
                } else {
                    cons
                };
            }
        }
        next = p
            .non_stall
            .min(v_self)
            .min(v_single0)
            .min(v_single1)
            .min(v_mix);
    }
    next
}
