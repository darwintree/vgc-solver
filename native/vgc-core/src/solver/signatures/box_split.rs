//! Monotone HP-box splitting strategies: direction-aware blocking axis selection,
//! exact per-axis provenance violation targeting, and contiguous binary-search
//! splitting without premature monotonicity downgrade.

use smallvec::SmallVec;
use std::sync::Arc;

use crate::context::StaticContext;
use crate::engine::branch::probability_product;
use crate::state::{HpEntry, PersistentState};

use super::analyzer::AxisMonoMode;
use super::box_outcome::{
    make_box_or_singleton, MonotoneBoxData, MultiHpAxis, SolverTransitionOutcome, SplitTarget,
    ViolatedSide, ViolationInfo,
};

fn axis_total(entries: &[HpEntry]) -> f64 {
    entries.iter().map(|e| e.prob).sum()
}

fn axis_violated(a: &MultiHpAxis, viol: ViolationInfo) -> (bool, bool) {
    let v_lo = !a.no_lower_cond
        && match a.mode {
            AxisMonoMode::NoDrainOpp if a.side == 1 => viol.lo_drain,
            AxisMonoMode::NoDrainOpp | AxisMonoMode::SurviveSelf | AxisMonoMode::NoAllAdjSelf
                if a.side == 0 =>
            {
                (viol.lo_faint & (1u16 << a.poke_idx)) != 0
            }
            _ => false,
        };
    let v_hi = !a.no_upper_cond
        && match a.mode {
            AxisMonoMode::NoDrainOpp if a.side == 0 => viol.hi_drain,
            AxisMonoMode::NoDrainOpp | AxisMonoMode::SurviveSelf | AxisMonoMode::NoAllAdjSelf
                if a.side == 1 =>
            {
                (viol.hi_faint & (1u16 << (6 + a.poke_idx))) != 0
            }
            _ => false,
        };
    (v_lo, v_hi)
}

#[allow(clippy::too_many_arguments)]
fn emit_axis_slice(
    ctx: &StaticContext,
    parent_fainted: u16,
    base: &Arc<PersistentState>,
    axes: &[MultiHpAxis],
    axis_idx: usize,
    slice: &[HpEntry],
    probability: f64,
    total: f64,
    out: &mut Vec<SolverTransitionOutcome>,
) {
    if slice.is_empty() {
        return;
    }
    let sub_prob = axis_total(slice);
    if sub_prob <= 0.0 {
        return;
    }
    let mut next = axes.to_vec();
    next[axis_idx].entries = SmallVec::from_slice(slice);
    out.push(make_box_or_singleton(
        ctx,
        parent_fainted,
        base,
        probability_product(probability, sub_prob / total),
        next,
    ));
}

#[allow(clippy::too_many_arguments)]
fn emit_singletons(
    ctx: &StaticContext,
    parent_fainted: u16,
    base: &Arc<PersistentState>,
    axes: &[MultiHpAxis],
    axis_idx: usize,
    entries: &[HpEntry],
    probability: f64,
    total: f64,
    out: &mut Vec<SolverTransitionOutcome>,
) {
    for i in 0..entries.len() {
        emit_axis_slice(
            ctx,
            parent_fainted,
            base,
            axes,
            axis_idx,
            &entries[i..i + 1],
            probability,
            total,
            out,
        );
    }
}

impl MonotoneBoxData {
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
        self.split_with_violation(
            ctx,
            ViolationInfo::from_box_side(self, violated),
            target_side,
        )
    }

    pub fn split_with_violation(
        &self,
        ctx: &StaticContext,
        viol: ViolationInfo,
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
        let mut out = Vec::new();

        if !self.can_lower || !self.can_upper || viol.any() {
            let mut blocking_lo: SmallVec<[usize; 4]> = SmallVec::new();
            let mut blocking_hi: SmallVec<[usize; 4]> = SmallVec::new();
            let mut blocking_any: SmallVec<[usize; 4]> = SmallVec::new();
            for (i, a) in axes.iter().enumerate() {
                if a.entries.len() <= 1 {
                    continue;
                }
                let (a_v_lo, a_v_hi) = axis_violated(a, viol);
                let blocks_lower = (!self.can_lower
                    && (a.mode == AxisMonoMode::Opaque
                        || a.no_lower_cond
                        || (matches!(a.mode, AxisMonoMode::SurviveSelf | AxisMonoMode::NoAllAdjSelf)
                            && a.side == 1)))
                    || a_v_lo;
                let blocks_upper = (!self.can_upper
                    && (a.mode == AxisMonoMode::Opaque
                        || a.no_upper_cond
                        || (matches!(a.mode, AxisMonoMode::SurviveSelf | AxisMonoMode::NoAllAdjSelf)
                            && a.side == 0)))
                    || a_v_hi;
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
                self.split_multi_blocking(ctx, viol, target_side, blocking, &mut out);
                return out;
            }

            if blocking.len() == 1 {
                self.split_single_blocking(ctx, viol, target_side, blocking[0], &mut out);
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
        let total = axis_total(&target.entries);
        if total <= 0.0 {
            return out;
        }
        emit_axis_slice(
            ctx,
            parent_fainted,
            base,
            axes,
            split_idx,
            &target.entries[..mid],
            probability,
            total,
            &mut out,
        );
        emit_axis_slice(
            ctx,
            parent_fainted,
            base,
            axes,
            split_idx,
            &target.entries[mid..],
            probability,
            total,
            &mut out,
        );
        out
    }

    fn split_multi_blocking(
        &self,
        ctx: &StaticContext,
        viol: ViolationInfo,
        target_side: SplitTarget,
        blocking: &[usize],
        out: &mut Vec<SolverTransitionOutcome>,
    ) {
        let parent_fainted = self.parent_fainted_mask;
        let base = &self.base_state;
        let mut cur_axes = self.axes.clone();
        let mut cur_prob = self.prob;
        for &ax_idx in blocking {
            let target = &cur_axes[ax_idx];
            let len = target.entries.len();
            let total = axis_total(&target.entries);
            if total <= 0.0 {
                continue;
            }
            let (a_v_lo, a_v_hi) = axis_violated(target, viol);
            let active_lo = a_v_lo && target_side != SplitTarget::Upper;
            let active_hi = a_v_hi && target_side != SplitTarget::Lower;
            let peel_low = (active_lo && target.side == 0) || (active_hi && target.side == 1);
            let peel_high = (active_lo && target.side == 1) || (active_hi && target.side == 0);
            if peel_low || peel_high {
                let peel_idx = if peel_low { 0 } else { len - 1 };
                let peel_entry = target.entries[peel_idx];
                if peel_low && peel_high {
                    emit_axis_slice(
                        ctx,
                        parent_fainted,
                        base,
                        &cur_axes,
                        ax_idx,
                        &target.entries[len - 1..len],
                        cur_prob,
                        total,
                        out,
                    );
                }
                let lo = usize::from(peel_low);
                let hi = len - usize::from(peel_high);
                let rem = &target.entries[lo..hi];
                if rem.len() >= 4 {
                    let mid = rem.len() / 2;
                    emit_axis_slice(
                        ctx,
                        parent_fainted,
                        base,
                        &cur_axes,
                        ax_idx,
                        &rem[..mid],
                        cur_prob,
                        total,
                        out,
                    );
                    emit_axis_slice(
                        ctx,
                        parent_fainted,
                        base,
                        &cur_axes,
                        ax_idx,
                        &rem[mid..],
                        cur_prob,
                        total,
                        out,
                    );
                } else if !rem.is_empty() {
                    emit_axis_slice(
                        ctx,
                        parent_fainted,
                        base,
                        &cur_axes,
                        ax_idx,
                        rem,
                        cur_prob,
                        total,
                        out,
                    );
                }
                cur_axes[ax_idx].entries = SmallVec::from_slice(&[peel_entry]);
                cur_prob = probability_product(cur_prob, peel_entry.prob / total);
            } else {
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
                    rem_axes[ax_idx].entries = rem_entries;
                    out.push(make_box_or_singleton(
                        ctx,
                        parent_fainted,
                        base,
                        probability_product(cur_prob, rem_sum / total),
                        rem_axes,
                    ));
                }
                cur_axes[ax_idx].entries = SmallVec::from_slice(&[med_entry]);
                cur_prob = probability_product(cur_prob, med_entry.prob / total);
            }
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
    }

    fn split_single_blocking(
        &self,
        ctx: &StaticContext,
        viol: ViolationInfo,
        target_side: SplitTarget,
        axis_idx: usize,
        out: &mut Vec<SolverTransitionOutcome>,
    ) {
        let axes = &self.axes;
        let parent_fainted = self.parent_fainted_mask;
        let base = &self.base_state;
        let probability = self.prob;
        let target = &axes[axis_idx];
        let len = target.entries.len();
        let total = axis_total(&target.entries);
        if total <= 0.0 {
            return;
        }
        if len <= 4 {
            emit_singletons(
                ctx,
                parent_fainted,
                base,
                axes,
                axis_idx,
                &target.entries,
                probability,
                total,
                out,
            );
            return;
        }
        let (a_v_lo, a_v_hi) = axis_violated(target, viol);
        let active_lo = a_v_lo && target_side != SplitTarget::Upper;
        let active_hi = a_v_hi && target_side != SplitTarget::Lower;
        let peel_low = (active_lo && target.side == 0) || (active_hi && target.side == 1);
        let peel_high = (active_lo && target.side == 1) || (active_hi && target.side == 0);
        // When a conditional axis failed only at its tested corner, peel the
        // already-solved corner and bisect the contiguous remainder without
        // downgrading so surviving higher-HP (or drain-free lower-HP) sub-boxes
        // still fold into a single proof, while keeping worst-case split count
        // low when every HP in the box violates.
        if peel_low || peel_high {
            if peel_low {
                emit_axis_slice(
                    ctx,
                    parent_fainted,
                    base,
                    axes,
                    axis_idx,
                    &target.entries[0..1],
                    probability,
                    total,
                    out,
                );
            }
            if peel_high {
                emit_axis_slice(
                    ctx,
                    parent_fainted,
                    base,
                    axes,
                    axis_idx,
                    &target.entries[len - 1..len],
                    probability,
                    total,
                    out,
                );
            }
            let lo = usize::from(peel_low);
            let hi = len - usize::from(peel_high);
            let rem = &target.entries[lo..hi];
            let mid = rem.len() / 2;
            let left = &rem[..mid];
            let right = &rem[mid..];
            if peel_low && !peel_high && left.len() <= 3 {
                emit_singletons(
                    ctx,
                    parent_fainted,
                    base,
                    axes,
                    axis_idx,
                    left,
                    probability,
                    total,
                    out,
                );
            } else {
                emit_axis_slice(
                    ctx,
                    parent_fainted,
                    base,
                    axes,
                    axis_idx,
                    left,
                    probability,
                    total,
                    out,
                );
            }
            if peel_high && !peel_low && right.len() <= 3 {
                emit_singletons(
                    ctx,
                    parent_fainted,
                    base,
                    axes,
                    axis_idx,
                    right,
                    probability,
                    total,
                    out,
                );
            } else {
                emit_axis_slice(
                    ctx,
                    parent_fainted,
                    base,
                    axes,
                    axis_idx,
                    right,
                    probability,
                    total,
                    out,
                );
            }
            return;
        }
        let i0 = 0usize;
        let i1 = len / 3;
        let i2 = (2 * len) / 3;
        let i3 = len - 1;
        let mut rem_entries: SmallVec<[HpEntry; 16]> = SmallVec::new();
        let mut rem_sum = 0.0;
        for (i, e) in target.entries.iter().enumerate() {
            if i == i0 || i == i1 || i == i2 || i == i3 {
                emit_axis_slice(
                    ctx,
                    parent_fainted,
                    base,
                    axes,
                    axis_idx,
                    &target.entries[i..i + 1],
                    probability,
                    total,
                    out,
                );
            } else {
                rem_entries.push(*e);
                rem_sum += e.prob;
            }
        }
        if !rem_entries.is_empty() && rem_sum > 0.0 {
            let mut rem_axes = axes.clone();
            rem_axes[axis_idx].entries = rem_entries;
            out.push(make_box_or_singleton(
                ctx,
                parent_fainted,
                base,
                probability_product(probability, rem_sum / total),
                rem_axes,
            ));
        }
    }
}
