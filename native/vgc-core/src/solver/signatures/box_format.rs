//! HP-distribution chunking and step-outcome formatting.

use smallvec::SmallVec;
use std::sync::Arc;

use crate::context::StaticContext;
use crate::engine::{terminal_utility, StepOutcome};
use crate::state::{BattlePhase, HpEntry, PersistentState};

use super::analyzer::{AxisMonoMode, MonotoneAnalyzer};
use super::box_outcome::{
    compute_faint_mask, fainted_bits, make_box_or_singleton, terminal_or_concrete, MonotoneBoxData,
    MultiHpAxis, SolverTransitionOutcome,
};

pub(crate) fn lazy_tail_bucket(
    tail: Vec<SolverTransitionOutcome>,
    probability: f64,
    base_state: Arc<PersistentState>,
) -> SolverTransitionOutcome {
    SolverTransitionOutcome::MonotoneBox(Arc::new(MonotoneBoxData {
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
        tail: Some(super::box_outcome::Tail {
            outcomes: tail.into(),
            start: 0,
        }),
    }))
}

#[derive(Debug, Clone)]
struct HpAxisChunk {
    entries: SmallVec<[HpEntry; 16]>,
    sum: f64,
    mode: AxisMonoMode,
}

fn partition_monotone_axis(
    ctx: &StaticContext,
    analyzer: &MonotoneAnalyzer,
    state: &PersistentState,
    side: u8,
    poke_idx: u8,
    dist: &[HpEntry],
) -> Vec<HpAxisChunk> {
    let mut chunks: Vec<HpAxisChunk> = Vec::new();
    let mut cur: Option<HpAxisChunk> = None;
    let mut prev_hp: Option<u16> = None;
    for e in dist {
        let mode = analyzer.classify_poke_hp(ctx, state, side as usize, poke_idx as usize, e.hp);
        let split = match &cur {
            None => false,
            Some(c) => {
                mode != c.mode
                    || (mode != AxisMonoMode::Opaque
                        && prev_hp.is_some_and(|p| e.hp.saturating_sub(p) > 6))
            }
        };
        if split {
            if let Some(c) = cur.take() {
                chunks.push(c);
            }
        }
        let c = cur.get_or_insert_with(|| HpAxisChunk {
            entries: SmallVec::new(),
            sum: 0.0,
            mode,
        });
        c.entries.push(*e);
        c.sum += e.prob;
        prev_hp = Some(e.hp);
    }
    if let Some(c) = cur {
        chunks.push(c);
    }
    chunks
}

fn expand_state_hp_dists(state: &PersistentState, probability: f64) -> Vec<(PersistentState, f64)> {
    let mut current: Vec<(PersistentState, f64)> = vec![(state.clone(), probability)];
    for s in 0..2 {
        let team_len = state.sides[s].pokemon.len();
        for i in 0..team_len {
            let mut next: Vec<(PersistentState, f64)> = Vec::new();
            for (mut st, p) in current {
                let dist = st.sides[s].pokemon[i].hp_dist.take();
                match dist {
                    Some(dist) => {
                        for e in dist.iter() {
                            let mut child = st.clone();
                            let pk = &mut child.sides[s].pokemon[i];
                            pk.hp = e.hp;
                            pk.hp_dist = None;
                            pk.fainted = e.hp == 0;
                            next.push((child, p * e.prob));
                        }
                    }
                    None => next.push((st, p)),
                }
            }
            current = next;
        }
    }
    current
}

#[allow(clippy::too_many_arguments)]
fn emit_combos(
    ctx: &StaticContext,
    parent_fainted: u16,
    base: &Arc<PersistentState>,
    metas: &[(u8, u8)],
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
        chosen.push(MultiHpAxis {
            side: metas[depth].0,
            poke_idx: metas[depth].1,
            entries: ch.entries.clone(),
            mode: ch.mode,
            no_lower_cond: false,
            no_upper_cond: false,
        });
        emit_combos(
            ctx,
            parent_fainted,
            base,
            metas,
            chunks,
            depth + 1,
            prob * ch.sum,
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
    let parent_fainted = fainted_bits(parent_state);
    let mut out: Vec<SolverTransitionOutcome> = Vec::new();

    if !use_boxes {
        for o in step_outcomes {
            let faint_mask = compute_faint_mask(parent_state, &o.state);
            out.push(terminal_or_concrete(
                ctx,
                o.prob,
                o.state.clone(),
                faint_mask,
            ));
        }
        return bucket_small_tail(out);
    }

    for o in step_outcomes {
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
        let mut dists: Vec<SmallVec<[HpEntry; 16]>> = Vec::new();
        let mut has_zero_or_neg = false;
        let mut raw_product: u64 = 1;
        for s in 0..2 {
            let team = &o.state.sides[s].pokemon;
            for (idx, p) in team.iter().enumerate() {
                if let Some(dist) = &p.hp_dist {
                    if dist.len() > 1 {
                        metas.push((s as u8, idx as u8));
                        dists.push(dist.iter().copied().collect());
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
            out.push(terminal_or_concrete(
                ctx,
                o.prob,
                o.state.clone(),
                faint_mask,
            ));
            continue;
        }

        if !matches!(o.state.phase, BattlePhase::Turn) || has_zero_or_neg {
            if raw_product <= 16 {
                for (st, p) in expand_state_hp_dists(&o.state, o.prob) {
                    let faint_mask = compute_faint_mask(parent_state, &st);
                    out.push(terminal_or_concrete(ctx, p, st, faint_mask));
                }
            } else {
                let axes: Vec<MultiHpAxis> = metas
                    .iter()
                    .zip(dists.iter())
                    .map(|((side, idx), dist)| MultiHpAxis {
                        side: *side,
                        poke_idx: *idx,
                        entries: dist.clone(),
                        mode: AxisMonoMode::Opaque,
                        no_lower_cond: false,
                        no_upper_cond: false,
                    })
                    .collect();
                out.push(make_box_or_singleton(
                    ctx,
                    parent_fainted,
                    &Arc::new(o.state.clone()),
                    o.prob,
                    axes,
                ));
            }
            continue;
        }

        let mut chunk_lists: Vec<Vec<HpAxisChunk>> = Vec::new();
        let mut total_chunk_product: u64 = 1;
        let mut opaque_eager_product: u64 = 1;
        for (meta, dist) in metas.iter().zip(dists.iter()) {
            let chunks = if analyzer.any_axis_allowed {
                partition_monotone_axis(ctx, analyzer, &o.state, meta.0, meta.1, dist)
            } else {
                vec![HpAxisChunk {
                    entries: dist.clone(),
                    sum: 1.0,
                    mode: AxisMonoMode::Opaque,
                }]
            };
            total_chunk_product = total_chunk_product.saturating_mul(chunks.len() as u64);
            let mut max_opaque = 1u64;
            for c in &chunks {
                if c.mode == AxisMonoMode::Opaque && c.entries.len() as u64 > max_opaque {
                    max_opaque = c.entries.len() as u64;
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
                        if ch.mode != AxisMonoMode::Opaque || ch.entries.len() <= 1 {
                            flat.push(ch);
                        } else {
                            for e in ch.entries {
                                flat.push(HpAxisChunk {
                                    entries: SmallVec::from_slice(&[e]),
                                    sum: e.prob,
                                    mode: AxisMonoMode::Opaque,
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
            &Arc::new(o.state.clone()),
            &metas,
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
    let tail_prob = tail.iter().map(SolverTransitionOutcome::prob).sum();
    let base_state = match &tail[0] {
        SolverTransitionOutcome::Concrete { state, .. } => state.clone(),
        SolverTransitionOutcome::MonotoneBox(b) => b.base_state.clone(),
        SolverTransitionOutcome::Terminal { .. } => unreachable!(),
    };
    kept.extend(non_term);
    kept.push(lazy_tail_bucket(tail, tail_prob, base_state));
    kept
}
