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

fn downgrade_axis(
    a: &MultiHpAxis,
    entries: SmallVec<[HpEntry; 16]>,
    v_lo: bool,
    v_hi: bool,
) -> MultiHpAxis {
    let mut out = a.clone();
    out.entries = entries;
    if v_lo
        && (a.mode == AxisMonoMode::NoDrainOpp
            || (a.mode == AxisMonoMode::SurviveSelf && a.side == 0))
    {
        out.no_lower_cond = true;
    }
    if v_hi
        && (a.mode == AxisMonoMode::NoDrainOpp
            || (a.mode == AxisMonoMode::SurviveSelf && a.side == 1))
    {
        out.no_upper_cond = true;
    }
    out
}

fn axis_total(entries: &[HpEntry]) -> f64 {
    entries.iter().map(|e| e.prob).sum()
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

    pub fn split(
        &self,
        ctx: &StaticContext,
        violated: ViolatedSide,
    ) -> Vec<SolverTransitionOutcome> {
        self.split_for(ctx, violated, SplitTarget::Any)
    }

    pub fn split_for(
        &self,
        ctx: &StaticContext,
        violated: ViolatedSide,
        target_side: SplitTarget,
    ) -> Vec<SolverTransitionOutcome> {
        if let Some(tail) = &self.tail {
            let count = tail.len().min(4);
            let mut out = Vec::with_capacity(count + 1);
            out.extend_from_slice(&tail[..count]);
            if count < tail.len() {
                let mut rest = tail.clone();
                rest.start += count;
                let prob = rest.iter().map(SolverTransitionOutcome::prob).sum();
                out.push(SolverTransitionOutcome::MonotoneBox(Arc::new(Self {
                    prob,
                    tail: Some(rest),
                    ..self.clone()
                })));
            }
            return out;
        }
        let axes = &self.axes;
        let parent_fainted = self.parent_fainted_mask;
        let base = &self.base_state;
        let probability = self.prob;
        let v_lo = matches!(violated, ViolatedSide::Lower | ViolatedSide::Both);
        let v_hi = matches!(violated, ViolatedSide::Upper | ViolatedSide::Both);
        let mut out = Vec::new();

        if !self.can_lower || !self.can_upper || v_lo || v_hi {
            let mut blocking_lo: SmallVec<[usize; 4]> = SmallVec::new();
            let mut blocking_hi: SmallVec<[usize; 4]> = SmallVec::new();
            let mut blocking_any: SmallVec<[usize; 4]> = SmallVec::new();
            for (i, a) in axes.iter().enumerate() {
                if a.entries.len() <= 1 {
                    continue;
                }
                let is_lower_cond = a.mode == AxisMonoMode::NoDrainOpp
                    || (a.mode == AxisMonoMode::SurviveSelf && a.side == 0);
                let is_upper_cond = a.mode == AxisMonoMode::NoDrainOpp
                    || (a.mode == AxisMonoMode::SurviveSelf && a.side == 1);
                let blocks_lower = (!self.can_lower
                    && (a.mode == AxisMonoMode::Opaque
                        || a.no_lower_cond
                        || (a.mode == AxisMonoMode::SurviveSelf && a.side == 1)))
                    || (v_lo && is_lower_cond);
                let blocks_upper = (!self.can_upper
                    && (a.mode == AxisMonoMode::Opaque
                        || a.no_upper_cond
                        || (a.mode == AxisMonoMode::SurviveSelf && a.side == 0)))
                    || (v_hi && is_upper_cond);
                if blocks_lower {
                    blocking_lo.push(i);
                }
                if blocks_upper {
                    blocking_hi.push(i);
                }
                if blocks_lower || blocks_upper {
                    blocking_any.push(i);
                }
            }

            // Direction-aware selection: when proving one side (e.g. Upper), peel ONLY
            // the axes blocking that side so opposite-side SurviveSelf axes stay intact.
            let blocking: &[usize] = match target_side {
                SplitTarget::Lower if !blocking_lo.is_empty() => &blocking_lo,
                SplitTarget::Upper if !blocking_hi.is_empty() => &blocking_hi,
                _ => &blocking_any,
            };

            if blocking.len() >= 2 {
                let mut cur_axes = axes.clone();
                let mut cur_prob = probability;
                for &ax_idx in blocking {
                    let target = &cur_axes[ax_idx];
                    let len = target.entries.len();
                    let total = axis_total(&target.entries);
                    if total <= 0.0 {
                        continue;
                    }
                    let med_idx = len / 2;
                    let med_entry = target.entries[med_idx];
                    let mut rem_entries: SmallVec<[HpEntry; 16]> = SmallVec::new();
                    let mut rem_sum = 0.0;
                    for (i, e) in target.entries.iter().enumerate() {
                        if i != med_idx {
                            rem_entries.push(*e);
                            rem_sum += e.prob;
                        }
                    }
                    if !rem_entries.is_empty() && rem_sum > 0.0 {
                        let mut rem_axes = cur_axes.clone();
                        rem_axes[ax_idx] = downgrade_axis(target, rem_entries, v_lo, v_hi);
                        out.push(make_box_or_singleton(
                            ctx,
                            parent_fainted,
                            base,
                            cur_prob * (rem_sum / total),
                            rem_axes,
                        ));
                    }
                    cur_axes[ax_idx].entries = SmallVec::from_slice(&[med_entry]);
                    cur_prob *= med_entry.prob / total;
                }
                if cur_prob > 0.0 {
                    out.push(make_box_or_singleton(
                        ctx,
                        parent_fainted,
                        base,
                        cur_prob,
                        cur_axes,
                    ));
                }
                return out;
            }

            if blocking.len() == 1 {
                let axis_idx = blocking[0];
                let target = &axes[axis_idx];
                let len = target.entries.len();
                let total = axis_total(&target.entries);
                if total <= 0.0 {
                    return out;
                }
                if len <= 4 {
                    for e in target.entries.iter() {
                        let mut next = axes.clone();
                        let mut single = target.clone();
                        single.entries = SmallVec::from_slice(&[*e]);
                        next[axis_idx] = single;
                        out.push(make_box_or_singleton(
                            ctx,
                            parent_fainted,
                            base,
                            probability * (e.prob / total),
                            next,
                        ));
                    }
                    return out;
                }
                let i0 = 0usize;
                let i1 = len / 3;
                let i2 = (2 * len) / 3;
                let i3 = len - 1;
                let mut rem_entries: SmallVec<[HpEntry; 16]> = SmallVec::new();
                let mut rem_sum = 0.0;
                for (i, e) in target.entries.iter().enumerate() {
                    if i == i0 || i == i1 || i == i2 || i == i3 {
                        let mut next = axes.clone();
                        let mut single = target.clone();
                        single.entries = SmallVec::from_slice(&[*e]);
                        next[axis_idx] = single;
                        out.push(make_box_or_singleton(
                            ctx,
                            parent_fainted,
                            base,
                            probability * (e.prob / total),
                            next,
                        ));
                    } else {
                        rem_entries.push(*e);
                        rem_sum += e.prob;
                    }
                }
                if !rem_entries.is_empty() && rem_sum > 0.0 {
                    let mut rem_axes = axes.clone();
                    rem_axes[axis_idx] = downgrade_axis(target, rem_entries, v_lo, v_hi);
                    out.push(make_box_or_singleton(
                        ctx,
                        parent_fainted,
                        base,
                        probability * (rem_sum / total),
                        rem_axes,
                    ));
                }
                return out;
            }
        }

        let mut split_idx = 0usize;
        let mut best_len = 0usize;
        for (i, a) in axes.iter().enumerate() {
            if a.entries.len() > 1 && a.entries.len() > best_len {
                best_len = a.entries.len();
                split_idx = i;
            }
        }
        if best_len <= 1 {
            return out;
        }
        let target = &axes[split_idx];
        let mid = target.entries.len() / 2;
        let left: SmallVec<[HpEntry; 16]> = target.entries[..mid].iter().copied().collect();
        let right: SmallVec<[HpEntry; 16]> = target.entries[mid..].iter().copied().collect();
        let s_l = axis_total(&left);
        let s_r = axis_total(&right);
        let total = s_l + s_r;
        if total <= 0.0 {
            return out;
        }
        let mut left_axes = axes.clone();
        let mut la = target.clone();
        la.entries = left;
        left_axes[split_idx] = la;
        out.push(make_box_or_singleton(
            ctx,
            parent_fainted,
            base,
            probability * (s_l / total),
            left_axes,
        ));
        let mut right_axes = axes.clone();
        let mut ra = target.clone();
        ra.entries = right;
        right_axes[split_idx] = ra;
        out.push(make_box_or_singleton(
            ctx,
            parent_fainted,
            base,
            probability * (s_r / total),
            right_axes,
        ));
        out
    }
}
