//! Monotone HP-box transitions mirroring `makeMultiBoxOrSingleton` and
//! `formatStepOutcomes` in `src/engine/adapter.ts`.

use smallvec::SmallVec;
use std::sync::Arc;

use crate::context::StaticContext;
use crate::engine::terminal_utility;
use crate::state::{HpEntry, PersistentState};

use super::analyzer::AxisMonoMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViolatedSide {
    None,
    Lower,
    Upper,
    Both,
}

/// Exact provenance violations observed on a monotone box's corners so a split
/// targets only the axis whose condition actually failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ViolationInfo {
    pub lo_faint: u16,
    pub lo_drain: bool,
    pub hi_faint: u16,
    pub hi_drain: bool,
}

impl ViolationInfo {
    #[inline]
    pub fn any(self) -> bool {
        self.lo_faint != 0 || self.lo_drain || self.hi_faint != 0 || self.hi_drain
    }

    pub fn from_box_side(b: &MonotoneBoxData, side: ViolatedSide) -> Self {
        let v_lo = matches!(side, ViolatedSide::Lower | ViolatedSide::Both);
        let v_hi = matches!(side, ViolatedSide::Upper | ViolatedSide::Both);
        Self {
            lo_faint: if v_lo {
                (b.lower_req_no_faint_mask & 0x003F) | ((b.lower_req_no_faint_mask >> 6) & 0x003F)
            } else {
                0
            },
            lo_drain: v_lo && b.lower_req_no_drain,
            hi_faint: if v_hi {
                (b.upper_req_no_faint_mask & 0x0FC0) | ((b.upper_req_no_faint_mask & 0x003F) << 6)
            } else {
                0
            },
            hi_drain: v_hi && b.upper_req_no_drain,
        }
    }
}

/// Which proof endpoint a box split is trying to unlock first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitTarget {
    Any,
    Lower,
    Upper,
}

#[derive(Debug, Clone)]
pub struct MultiHpAxis {
    pub side: u8,
    pub poke_idx: u8,
    pub entries: SmallVec<[HpEntry; 16]>,
    pub mode: AxisMonoMode,
    pub no_lower_cond: bool,
    pub no_upper_cond: bool,
}

#[derive(Debug, Clone)]
pub struct MonotoneBoxData {
    pub prob: f64,
    pub faint_mask: u16,
    pub lower_req_no_faint_mask: u16,
    pub lower_req_no_drain: bool,
    pub upper_req_no_faint_mask: u16,
    pub upper_req_no_drain: bool,
    pub base_state: Arc<PersistentState>,
    pub parent_fainted_mask: u16,
    pub axes: Vec<MultiHpAxis>,
    pub can_lower: bool,
    pub can_upper: bool,
    #[doc(hidden)]
    pub tail: Option<Tail>,
}

/// A cursor over immutable outcomes. A speculative split copies at most four
/// handles and keeps the original available until publication succeeds.
#[derive(Debug, Clone)]
pub struct Tail {
    pub(super) outcomes: Arc<[SolverTransitionOutcome]>,
    pub(super) start: usize,
}

impl Tail {
    /// Even the consumed prefix is retained by this cursor.
    pub(crate) fn backing_slice(&self) -> &Arc<[SolverTransitionOutcome]> {
        &self.outcomes
    }
}

impl std::ops::Deref for Tail {
    type Target = [SolverTransitionOutcome];
    fn deref(&self) -> &Self::Target {
        &self.outcomes[self.start..]
    }
}

#[derive(Debug, Clone)]
pub enum SolverTransitionOutcome {
    Terminal {
        prob: f64,
        utility: f64,
        faint_mask: u16,
    },
    Concrete {
        prob: f64,
        state: Arc<PersistentState>,
        faint_mask: u16,
    },
    MonotoneBox(Arc<MonotoneBoxData>),
}

pub fn compute_faint_mask(parent: &PersistentState, child: &PersistentState) -> u16 {
    let mut mask = 0u16;
    for s in 0..2 {
        let p_team = &parent.sides[s].pokemon;
        let c_team = &child.sides[s].pokemon;
        for i in 0..p_team.len().min(c_team.len()) {
            if !p_team[i].fainted && c_team[i].fainted {
                mask |= 1u16 << (s * 6 + i);
            }
        }
    }
    mask
}

impl SolverTransitionOutcome {
    /// Products rounded to zero are carried as the smallest subnormal.
    /// Bound the entire subnormal range as unknown, never as an exact leaf.
    pub(crate) fn defer_subnormal(&self, remaining: &mut f64) -> bool {
        if !self.prob().is_subnormal() {
            return false;
        }
        crate::engine::branch::add_unknown_mass(remaining, f64::MIN_POSITIVE);
        true
    }

    pub(crate) fn prob(&self) -> f64 {
        match self {
            Self::Terminal { prob, .. } | Self::Concrete { prob, .. } => *prob,
            Self::MonotoneBox(b) => b.prob,
        }
    }
}

pub(crate) fn fainted_bits(state: &PersistentState) -> u16 {
    let mut mask = 0u16;
    for s in 0..2 {
        for (i, p) in state.sides[s].pokemon.iter().enumerate().take(6) {
            if p.fainted {
                mask |= 1u16 << (s * 6 + i);
            }
        }
    }
    mask
}

fn faint_from_parent_bits(parent_fainted: u16, child: &PersistentState) -> u16 {
    let mut mask = 0u16;
    for s in 0..2 {
        for (i, p) in child.sides[s].pokemon.iter().enumerate().take(6) {
            let bit = 1u16 << (s * 6 + i);
            if p.fainted && parent_fainted & bit == 0 {
                mask |= bit;
            }
        }
    }
    mask
}

fn materialize_hp_vector(
    base_state: &PersistentState,
    axes: &[MultiHpAxis],
    pick_max: Option<bool>,
) -> PersistentState {
    let mut st = base_state.clone();
    for a in axes {
        if a.entries.is_empty() {
            continue;
        }
        let hp = match pick_max {
            None => a.entries[0].hp,
            Some(true) if a.side == 0 => a.entries[a.entries.len() - 1].hp,
            Some(false) if a.side == 1 => a.entries[a.entries.len() - 1].hp,
            Some(_) => a.entries[0].hp,
        };
        let p = &mut st.sides[a.side as usize].pokemon[a.poke_idx as usize];
        p.hp = hp;
        p.hp_dist = None;
        p.fainted = hp == 0;
    }
    st
}

pub(crate) fn terminal_or_concrete(
    ctx: &StaticContext,
    prob: f64,
    mut state: PersistentState,
    faint_mask: u16,
) -> SolverTransitionOutcome {
    match terminal_utility(&state) {
        Some(utility) => SolverTransitionOutcome::Terminal {
            prob,
            utility,
            faint_mask,
        },
        None => {
            // Canonicalize before sharing a concrete state with the tail and
            // its lazy watchers. Both can then retain the same allocation.
            state.canonicalize_in_place(ctx);
            SolverTransitionOutcome::Concrete {
                prob,
                state: Arc::new(state),
                faint_mask,
            }
        }
    }
}

/// Like `terminal_or_concrete`, but skips redundant canonicalization when the
/// caller guarantees non-terminal `state` is already canonical (e.g. directly
/// from `step_battle_dist` / `PpTemplateCache`).
pub(crate) fn terminal_or_concrete_canonical(
    prob: f64,
    state: PersistentState,
    faint_mask: u16,
) -> SolverTransitionOutcome {
    match terminal_utility(&state) {
        Some(utility) => SolverTransitionOutcome::Terminal {
            prob,
            utility,
            faint_mask,
        },
        None => SolverTransitionOutcome::Concrete {
            prob,
            state: Arc::new(state),
            faint_mask,
        },
    }
}

pub(crate) fn make_box_or_singleton(
    ctx: &StaticContext,
    parent_fainted: u16,
    base_state: &Arc<PersistentState>,
    probability: f64,
    axes: Vec<MultiHpAxis>,
) -> SolverTransitionOutcome {
    let mut any_varying = false;
    let mut can_lower = true;
    let mut can_upper = true;
    let mut lower_req_no_faint_mask = 0u16;
    let mut lower_req_no_drain = false;
    let mut upper_req_no_faint_mask = 0u16;
    let mut upper_req_no_drain = false;

    for a in &axes {
        if a.entries.len() <= 1 {
            continue;
        }
        any_varying = true;
        match a.mode {
            AxisMonoMode::Unconditional => {}
            AxisMonoMode::NoDrainOpp => {
                if a.no_lower_cond {
                    can_lower = false;
                } else if a.side == 1 {
                    lower_req_no_drain = true;
                } else {
                    lower_req_no_faint_mask |= 1u16 << a.poke_idx;
                }
                if a.no_upper_cond {
                    can_upper = false;
                } else if a.side == 1 {
                    upper_req_no_faint_mask |= 1u16 << (6 + a.poke_idx);
                } else {
                    upper_req_no_drain = true;
                }
            }
            AxisMonoMode::SurviveSelf => {
                if a.side == 0 {
                    if a.no_lower_cond {
                        can_lower = false;
                    } else {
                        lower_req_no_faint_mask |= 1u16 << a.poke_idx;
                    }
                    can_upper = false;
                } else {
                    can_lower = false;
                    if a.no_upper_cond {
                        can_upper = false;
                    } else {
                        upper_req_no_faint_mask |= 1u16 << (6 + a.poke_idx);
                    }
                }
            }
            AxisMonoMode::NoAllAdjSelf => {
                if a.side == 0 {
                    if a.no_lower_cond {
                        can_lower = false;
                    } else {
                        lower_req_no_faint_mask |= 1u16 << (6 + a.poke_idx);
                    }
                    can_upper = false;
                } else {
                    can_lower = false;
                    if a.no_upper_cond {
                        can_upper = false;
                    } else {
                        upper_req_no_faint_mask |= 1u16 << a.poke_idx;
                    }
                }
            }
            AxisMonoMode::Opaque => {
                can_lower = false;
                can_upper = false;
            }
        }
    }

    if !any_varying {
        let snap = materialize_hp_vector(base_state, &axes, None);
        let faint_mask = faint_from_parent_bits(parent_fainted, &snap);
        return terminal_or_concrete(ctx, probability, snap, faint_mask);
    }

    let faint_mask = faint_from_parent_bits(parent_fainted, base_state);
    SolverTransitionOutcome::MonotoneBox(Arc::new(MonotoneBoxData {
        prob: probability,
        faint_mask,
        lower_req_no_faint_mask: if can_lower {
            lower_req_no_faint_mask
        } else {
            0
        },
        lower_req_no_drain: can_lower && lower_req_no_drain,
        upper_req_no_faint_mask: if can_upper {
            upper_req_no_faint_mask
        } else {
            0
        },
        upper_req_no_drain: can_upper && upper_req_no_drain,
        base_state: base_state.clone(),
        parent_fainted_mask: parent_fainted,
        axes,
        can_lower,
        can_upper,
        tail: None,
    }))
}

impl MonotoneBoxData {
    // Deferred boxes in a tail do not need corner states until selected.
    pub fn lower_state(&self) -> Option<PersistentState> {
        self.can_lower
            .then(|| materialize_hp_vector(&self.base_state, &self.axes, Some(false)))
    }

    pub fn upper_state(&self) -> Option<PersistentState> {
        self.can_upper
            .then(|| materialize_hp_vector(&self.base_state, &self.axes, Some(true)))
    }
}
