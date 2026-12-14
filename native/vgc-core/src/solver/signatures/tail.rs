//! A speculative peel advances a private cursor. The shared backing stays
//! unchanged until the replacement group has been verified and published.
use super::{
    box_outcome::make_box_or_singleton, MonotoneBoxData, MultiHpAxis, SolverTransitionOutcome,
};
use crate::{context::StaticContext, state::PersistentState};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct Tail {
    pub(crate) data: Arc<TailData>,
    start: usize,
}

#[derive(Debug)]
pub(crate) struct TailData {
    pub items: Box<[DeferredItem]>,
    pub axes: Box<[MultiHpAxis]>,
}

#[derive(Debug)]
pub(crate) struct DeferredItem {
    probability: f64,
    pub base: Arc<PersistentState>,
    axis_start: u32,
    axis_count: u16,
    // Concrete faint mask when axis_count == 0, otherwise parent fainted bits.
    mask: u16,
}

fn checked_end(offset: u32, count: usize) -> Option<u32> {
    offset.checked_add(u32::from(u16::try_from(count).ok()?))
}

impl Tail {
    pub(super) fn try_new(
        outcomes: Vec<SolverTransitionOutcome>,
    ) -> Result<Self, Vec<SolverTransitionOutcome>> {
        // Validate all compact ranges before moving any outcome. Even the
        // last range's end must fit so later cursor arithmetic is exact.
        let total = outcomes.iter().try_fold(0u32, |offset, item| match item {
            SolverTransitionOutcome::Concrete { .. } => Some(offset),
            SolverTransitionOutcome::MonotoneBox(b) if b.tail.is_none() && !b.axes.is_empty() => {
                checked_end(offset, b.axes.len())
            }
            _ => None,
        });
        let Some(total) = total.filter(|_| !outcomes.is_empty()) else {
            return Err(outcomes);
        };
        let mut axes = Vec::with_capacity(total as usize);
        let mut items = Vec::with_capacity(outcomes.len());
        for outcome in outcomes {
            let probability = outcome.prob();
            let start = axes.len();
            let (base, mask) = match outcome {
                SolverTransitionOutcome::Concrete {
                    state, faint_mask, ..
                } => (state, faint_mask),
                SolverTransitionOutcome::MonotoneBox(data) => {
                    let data = Arc::unwrap_or_clone(data);
                    axes.extend(data.axes);
                    (data.base_state, data.parent_fainted_mask)
                }
                SolverTransitionOutcome::Terminal { .. } => {
                    unreachable!("terminals stay in the head")
                }
            };
            items.push(DeferredItem {
                probability,
                base,
                mask,
                axis_start: start as u32,
                axis_count: (axes.len() - start) as u16,
            });
        }
        Ok(Self {
            data: Arc::new(TailData {
                items: items.into_boxed_slice(),
                axes: axes.into_boxed_slice(),
            }),
            start: 0,
        })
    }

    pub fn len(&self) -> usize {
        self.data.items.len() - self.start
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(super) fn peel(
        &self,
        ctx: &StaticContext,
        bucket: &MonotoneBoxData,
    ) -> Vec<SolverTransitionOutcome> {
        let end = self.start + self.len().min(4);
        let mut out = Vec::with_capacity(end - self.start + 1);
        for item in &self.data.items[self.start..end] {
            let start = item.axis_start as usize;
            out.push(if item.axis_count == 0 {
                SolverTransitionOutcome::Concrete {
                    prob: item.probability,
                    state: item.base.clone(),
                    faint_mask: item.mask,
                }
            } else {
                make_box_or_singleton(
                    ctx,
                    item.mask,
                    &item.base,
                    item.probability,
                    self.data.axes[start..start + item.axis_count as usize].to_vec(),
                )
            });
        }
        let rest = &self.data.items[end..];
        if !rest.is_empty() {
            out.push(SolverTransitionOutcome::MonotoneBox(Arc::new(
                MonotoneBoxData {
                    prob: rest.iter().map(|item| item.probability).sum(),
                    tail: Some(Self {
                        data: self.data.clone(),
                        start: end,
                    }),
                    ..bucket.clone()
                },
            )));
        }
        out
    }
}

#[test]
fn compact_axis_ranges_accept_only_representable_offsets_and_counts() {
    assert_eq!(checked_end(u32::MAX - 2, 2), Some(u32::MAX));
    assert_eq!(checked_end(u32::MAX - 2, 3), None);
    assert_eq!(checked_end(0, usize::from(u16::MAX) + 1), None);
}
