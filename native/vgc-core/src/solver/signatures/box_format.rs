//! HP-distribution chunking and step-outcome formatting.

use std::sync::Arc;

use crate::context::StaticContext;
use crate::engine::branch::{expand_state_hp_dists, probability_product};
use crate::engine::{terminal_utility, StepOutcome};
use crate::state::{BattlePhase, PersistentState};

use super::analyzer::{AxisMonoMode, MonotoneAnalyzer};
use super::box_outcome::{
    compute_faint_mask, fainted_bits, make_box_or_singleton, terminal_or_concrete,
    terminal_or_concrete_canonical, MonotoneBoxData, MultiHpAxis, SolverTransitionOutcome,
};

pub(crate) fn lazy_tail_bucket(
    tail: Vec<SolverTransitionOutcome>,
) -> Result<SolverTransitionOutcome, Vec<SolverTransitionOutcome>> {
    let probability = tail.iter().map(SolverTransitionOutcome::prob).sum();
    let tail = super::tail::Tail::try_new(tail)?;
    let base_state = tail.data.items[0].base.clone();
    Ok(SolverTransitionOutcome::MonotoneBox(Arc::new(
        MonotoneBoxData {
            prob: probability,
            faint_mask: 0,
            lower_req_no_faint_mask: 0,
            lower_req_no_drain: false,
            upper_req_no_faint_mask: 0,
            upper_req_no_drain: false,
            base_state,
            parent_fainted_mask: 0,
            axes: Vec::new(),
            can_lower: false,
            can_upper: false,
            tail: Some(tail),
        },
    )))
}

struct HpAxisChunk {
    axis: MultiHpAxis,
    sum: f64,
}

fn partition_monotone_axis(axis: MultiHpAxis, modes: Option<&[AxisMonoMode]>) -> Vec<HpAxisChunk> {
    let Some(modes) = modes else {
        return vec![HpAxisChunk { axis, sum: 1.0 }];
    };
    let mut chunks = Vec::new();
    let dist = axis.entries();
    let mut start = 0;
    let mut sum = 0.0;
    let mut mode = AxisMonoMode::Opaque;
    for (i, e) in dist.iter().enumerate() {
        let next = modes[i];
        if i > 0
            && (mode != next
                || (mode != AxisMonoMode::Opaque && e.hp.saturating_sub(dist[i - 1].hp) > 6))
        {
            let mut chunk = axis.subrange(start, i - start);
            chunk.mode = mode;
            chunks.push(HpAxisChunk { axis: chunk, sum });
            start = i;
            sum = 0.0;
        }
        mode = next;
        sum += e.prob;
    }
    let mut chunk = axis.subrange(start, dist.len() - start);
    chunk.mode = mode;
    chunks.push(HpAxisChunk { axis: chunk, sum });
    chunks
}

#[allow(clippy::too_many_arguments)]
fn emit_combos(
    ctx: &StaticContext,
    parent_fainted: u16,
    base: &Arc<PersistentState>,
    chunks: &[Vec<HpAxisChunk>],
    depth: usize,
    prob: f64,
    chosen: &mut Vec<MultiHpAxis>,
    out: &mut Vec<SolverTransitionOutcome>,
) {
    if prob <= 0.0 {
        return;
    }
    if depth == chunks.len() {
        out.push(make_box_or_singleton(
            ctx,
            parent_fainted,
            base,
            prob,
            chosen.clone(),
        ));
        return;
    }
    for ch in &chunks[depth] {
        chosen.push(ch.axis.clone());
        emit_combos(
            ctx,
            parent_fainted,
            base,
            chunks,
            depth + 1,
            probability_product(prob, ch.sum),
            chosen,
            out,
        );
        chosen.pop();
    }
}

pub fn format_step_outcomes(
    ctx: &StaticContext,
    analyzer: &MonotoneAnalyzer,
    parent_state: &PersistentState,
    step_outcomes: &[StepOutcome],
    use_boxes: bool,
) -> Vec<SolverTransitionOutcome> {
    format_step_outcomes_owned(
        ctx,
        analyzer,
        parent_state,
        step_outcomes.to_vec(),
        use_boxes,
        false,
    )
}

/// Owned version of `format_step_outcomes` that moves `StepOutcome.state`
/// directly into `Arc<PersistentState>` without cloning and skips redundant
/// canonicalization when `already_canonical` is true.
pub fn format_step_outcomes_owned(
    ctx: &StaticContext,
    analyzer: &MonotoneAnalyzer,
    parent_state: &PersistentState,
    step_outcomes: Vec<StepOutcome>,
    use_boxes: bool,
    already_canonical: bool,
) -> Vec<SolverTransitionOutcome> {
    let parent_fainted = fainted_bits(parent_state);
    let mut out: Vec<SolverTransitionOutcome> = Vec::with_capacity(step_outcomes.len());

    let to_concrete = |prob: f64, st: PersistentState, faint_mask: u16| {
        if already_canonical {
            terminal_or_concrete_canonical(prob, st, faint_mask)
        } else {
            terminal_or_concrete(ctx, prob, st, faint_mask)
        }
    };

    if !use_boxes {
        for o in step_outcomes {
            let faint_mask = compute_faint_mask(parent_state, &o.state);
            out.push(to_concrete(o.prob, o.state, faint_mask));
        }
        return bucket_small_tail(out);
    }

    for mut o in step_outcomes {
        if let Some(utility) = terminal_utility(&o.state) {
            let faint_mask = compute_faint_mask(parent_state, &o.state);
            out.push(SolverTransitionOutcome::Terminal {
                prob: o.prob,
                utility,
                faint_mask,
            });
            continue;
        }

        let mut metas: Vec<(u8, u8)> = Vec::new();
        let mut has_zero_or_neg = false;
        let mut raw_product: u64 = 1;
        for s in 0..2 {
            let team = &o.state.sides[s].pokemon;
            for (idx, p) in team.iter().enumerate() {
                if let Some(dist) = &p.hp_dist {
                    if dist.len() > 1 {
                        metas.push((s as u8, idx as u8));
                        raw_product = raw_product.saturating_mul(dist.len() as u64);
                        if !has_zero_or_neg && dist.iter().any(|e| e.hp == 0) {
                            has_zero_or_neg = true;
                        }
                    }
                }
            }
        }

        if metas.is_empty() {
            let faint_mask = compute_faint_mask(parent_state, &o.state);
            out.push(to_concrete(o.prob, o.state, faint_mask));
            continue;
        }

        let opaque = !matches!(o.state.phase, BattlePhase::Turn) || has_zero_or_neg;
        if opaque && raw_product <= 16 {
            for (st, p) in expand_state_hp_dists(o.state, o.prob) {
                let faint_mask = compute_faint_mask(parent_state, &st);
                out.push(terminal_or_concrete(ctx, p, st, faint_mask));
            }
            continue;
        }

        // Classification reads other Pokémon's HP distributions (e.g. recoil
        // thresholds). Compute every mode before detaching any distribution.
        let classifications: Vec<Vec<_>> = if !opaque && analyzer.any_axis_allowed {
            metas
                .iter()
                .map(|&(side, idx)| {
                    let dist = o.state.sides[side as usize].pokemon[idx as usize]
                        .hp_dist
                        .as_ref()
                        .unwrap();
                    dist.iter()
                        .map(|e| {
                            analyzer.classify_poke_hp(
                                ctx,
                                &o.state,
                                side as usize,
                                idx as usize,
                                e.hp,
                            )
                        })
                        .collect()
                })
                .collect()
        } else {
            Vec::new()
        };
        let axes: Vec<_> = metas
            .into_iter()
            .map(|(side, idx)| {
                let dist = o.state.sides[side as usize].pokemon[idx as usize]
                    .hp_dist
                    .take()
                    .unwrap();
                MultiHpAxis::new(side, idx, *dist, AxisMonoMode::Opaque, false, false)
            })
            .collect();
        if opaque {
            out.push(make_box_or_singleton(
                ctx,
                parent_fainted,
                &Arc::new(o.state),
                o.prob,
                axes,
            ));
            continue;
        }

        let mut chunk_lists: Vec<Vec<HpAxisChunk>> = Vec::new();
        let mut total_chunk_product: u64 = 1;
        let mut opaque_eager_product: u64 = 1;
        for (i, axis) in axes.into_iter().enumerate() {
            let chunks = partition_monotone_axis(axis, classifications.get(i).map(Vec::as_slice));
            total_chunk_product = total_chunk_product.saturating_mul(chunks.len() as u64);
            let mut max_opaque = 1u64;
            for c in &chunks {
                if c.axis.mode == AxisMonoMode::Opaque && c.axis.entries().len() as u64 > max_opaque
                {
                    max_opaque = c.axis.entries().len() as u64;
                }
            }
            opaque_eager_product = opaque_eager_product.saturating_mul(max_opaque);
            chunk_lists.push(chunks);
        }

        let expand_opaque_eagerly = opaque_eager_product <= 16
            && total_chunk_product.saturating_mul(opaque_eager_product) <= 32;
        let final_chunks: Vec<Vec<HpAxisChunk>> = if expand_opaque_eagerly {
            chunk_lists
                .into_iter()
                .map(|chs| {
                    let mut flat = Vec::new();
                    for ch in chs {
                        if ch.axis.mode != AxisMonoMode::Opaque || ch.axis.entries().len() <= 1 {
                            flat.push(ch);
                        } else {
                            for (i, e) in ch.axis.entries().iter().enumerate() {
                                flat.push(HpAxisChunk {
                                    axis: ch.axis.singleton(i),
                                    sum: e.prob,
                                });
                            }
                        }
                    }
                    flat
                })
                .collect()
        } else {
            chunk_lists
        };

        let mut chosen: Vec<MultiHpAxis> = Vec::new();
        emit_combos(
            ctx,
            parent_fainted,
            &Arc::new(o.state),
            &final_chunks,
            0,
            o.prob,
            &mut chosen,
            &mut out,
        );
    }

    bucket_small_tail(out)
}

fn bucket_small_tail(outcomes: Vec<SolverTransitionOutcome>) -> Vec<SolverTransitionOutcome> {
    if outcomes.len() <= 8 {
        return outcomes;
    }
    // A stable descending sort leaves max(4, count >= .005) in the head.
    // Decide before moving anything so unbucketed outcomes retain their order.
    let mut count = 0;
    let mut head = 0;
    for o in &outcomes {
        // Keep underflowed products visible to the cell's mass accounting.
        if o.prob().is_subnormal() {
            return outcomes;
        }
        if !matches!(o, SolverTransitionOutcome::Terminal { .. }) {
            count += 1;
            head += usize::from(o.prob() >= 0.005);
        }
    }
    let split_at = head.max(4);
    if count <= 8 || count < split_at + 4 {
        return outcomes;
    }
    let mut kept = Vec::new();
    let mut non_term = Vec::new();
    for o in outcomes {
        if matches!(o, SolverTransitionOutcome::Terminal { .. }) {
            kept.push(o);
        } else {
            non_term.push(o);
        }
    }
    non_term.sort_by(|a, b| b.prob().total_cmp(&a.prob()));
    let tail = non_term.split_off(split_at);
    kept.extend(non_term);
    match lazy_tail_bucket(tail) {
        Ok(bucket) => kept.push(bucket),
        Err(items) => kept.extend(items),
    }
    kept
}
