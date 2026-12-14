//! Check reconstruction against independently materialized states and weights.
use super::box_format::lazy_tail_bucket;
use super::box_outcome::make_box_or_singleton;
use super::tests_support::*;
use super::*;
use crate::context::{GameType, MoveCategory, MoveSpecialKind, StaticContext, TypeId};
use crate::engine::branch::probability_product;
use crate::state::{fx_hash, HpDist, HpEntry};
use std::sync::Arc;

fn context() -> StaticContext {
    let tackle = mv(
        b"tackle",
        TypeId::Normal,
        MoveCategory::Physical,
        MoveSpecialKind::Standard,
    );
    let mon = poke(empty_ability(), empty_item(), vec![tackle]);
    make_ctx(GameType::Doubles, vec![mon.clone(); 2], vec![mon; 2])
}

fn dist(hps: &[u16]) -> HpDist {
    let total = hps.len() * (hps.len() + 1) / 2;
    hps.iter()
        .enumerate()
        .map(|(i, &hp)| HpEntry {
            hp,
            prob: (i + 1) as f64 / total as f64,
        })
        .collect()
}

fn boxed(o: &SolverTransitionOutcome) -> &Arc<MonotoneBoxData> {
    let SolverTransitionOutcome::MonotoneBox(data) = o else {
        panic!("expected a box")
    };
    data
}

#[test]
fn canonical_corners_match_direct_hp_assignments() {
    let ctx = context();
    let mut base = make_state(&ctx);
    base.field.last_move_id_hash = 37;
    base.sides[0].pokemon[0].pp = [7, 3, 2, 1];
    base.sides[1].pokemon[1].protect_streak = 2;
    base.sides[1].pokemon[1].hp_dist = Some(Box::new(dist(&[200])));
    let axes = [
        MultiHpAxis::new(
            0,
            0,
            dist(&[0, 52, 67]),
            AxisMonoMode::NoDrainOpp,
            false,
            false,
        ),
        MultiHpAxis::new(
            1,
            0,
            dist(&[23, 79, 82]),
            AxisMonoMode::NoDrainOpp,
            false,
            false,
        ),
        MultiHpAxis::new(
            0,
            1,
            dist(&[10, 19]),
            AxisMonoMode::Unconditional,
            false,
            false,
        ),
    ];
    for n in 1..=3 {
        let o = make_box_or_singleton(&ctx, 0, &base.clone().into(), 1.0, axes[..n].to_vec());
        let data = boxed(&o);
        assert!(data.upper_req_no_drain);
        assert_eq!(data.lower_req_no_drain, n >= 2);
        for lower in [true, false] {
            let mut direct = base.clone();
            direct.sides[0].pokemon[0].hp = if lower { 0 } else { 67 };
            direct.sides[0].pokemon[0].fainted = lower;
            if n >= 2 {
                direct.sides[1].pokemon[0].hp = if lower { 82 } else { 23 };
            }
            if n == 3 {
                direct.sides[0].pokemon[1].hp = if lower { 10 } else { 19 };
            }
            direct.canonicalize_in_place(&ctx);
            let corner = data.canonical_corner(&ctx, lower).unwrap();
            assert_eq!(corner, direct);
            assert_eq!(fx_hash(&corner), fx_hash(&direct));
        }
    }
}

#[test]
fn products_and_contiguous_splits_share_full_distributions() {
    let ctx = context();
    let parent = make_state(&ctx);
    let mut state = parent.clone();
    state.sides[0].pokemon[0].hp_dist = Some(Box::new(dist(&[60, 61, 62, 63, 81, 82, 83, 84])));
    state.sides[1].pokemon[0].hp_dist = Some(Box::new(dist(&[70, 71, 90, 91])));
    state.sides[0].pokemon[1].hp_dist = Some(Box::new(dist(&[200])));
    let outs = format_step_outcomes(
        &ctx,
        &MonotoneAnalyzer::new(&ctx),
        &parent,
        &[deal(1.0, state.clone())],
        true,
    );
    assert_eq!(outs.len(), 4);
    let first = boxed(&outs[0]);
    for side in &mut state.sides {
        side.pokemon[0].hp_dist = None;
    }
    assert_eq!(*first.base_state, state);
    for o in &outs {
        let b = boxed(o);
        assert!(Arc::ptr_eq(&first.base_state, &b.base_state));
        for (a, original) in b.axes.iter().zip(&first.axes) {
            assert!(Arc::ptr_eq(a.backing(), original.backing()));
        }
        for (i, piece) in b.split(&ctx, ViolatedSide::None).iter().enumerate() {
            let axis = &boxed(piece).axes[0];
            assert!(Arc::ptr_eq(axis.backing(), first.axes[0].backing()));
            assert_eq!(axis.entries(), &b.axes[0].entries()[2 * i..2 * i + 2]);
        }
    }
}

fn opaque(side: u8) -> MultiHpAxis {
    MultiHpAxis::new(
        side,
        0,
        dist(&[41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52]),
        AxisMonoMode::Opaque,
        true,
        false,
    )
    .subrange(1, 10)
}

fn check_remainder(
    o: &SolverTransitionOutcome,
    i: usize,
    source: &MultiHpAxis,
    removed: &[usize],
    parent: f64,
) {
    let selected: Vec<_> = source
        .entries()
        .iter()
        .enumerate()
        .filter_map(|(i, e)| (!removed.contains(&i)).then_some(*e))
        .collect();
    let rem = &boxed(o).axes[i];
    assert_eq!(rem.entries(), selected);
    assert_eq!(rem.backing().len(), selected.len());
    assert_eq!(rem.mode, source.mode);
    assert!(rem.no_lower_cond() && !rem.no_upper_cond());
    let mass: f64 = selected.iter().map(|e| e.prob).sum();
    let total: f64 = source.entries().iter().map(|e| e.prob).sum();
    assert_eq!(
        o.prob().to_bits(),
        probability_product(parent, mass / total).to_bits()
    );
}

#[test]
fn single_blocking_samples_and_disjoint_remainder_preserve_weights() {
    let ctx = context();
    let a = opaque(0);
    let o = make_box_or_singleton(&ctx, 0, &make_state(&ctx).into(), 0.73, vec![a.clone()]);
    let parts = boxed(&o).split(&ctx, ViolatedSide::None);
    assert_eq!(parts.len(), 5);
    let indices = [0, 3, 6, 9];
    let total: f64 = a.entries().iter().map(|e| e.prob).sum();
    for (piece, i) in parts.iter().zip(indices) {
        let SolverTransitionOutcome::Concrete { state, prob, .. } = piece else {
            panic!()
        };
        assert_eq!(state.sides[0].pokemon[0].hp, a.entries()[i].hp);
        assert_eq!(
            prob.to_bits(),
            probability_product(0.73, a.entries()[i].prob / total).to_bits()
        );
    }
    check_remainder(&parts[4], 0, &a, &indices, 0.73);
}

#[test]
fn multi_blocking_peels_each_median_from_the_remaining_product() {
    let ctx = context();
    let axes = vec![opaque(0), opaque(1)];
    let o = make_box_or_singleton(&ctx, 0, &make_state(&ctx).into(), 0.73, axes.clone());
    let parts = boxed(&o).split(&ctx, ViolatedSide::None);
    assert_eq!(parts.len(), 3);
    let mut prob = 0.73;
    for (i, a) in axes.iter().enumerate() {
        check_remainder(&parts[i], i, a, &[5], prob);
        let total: f64 = a.entries().iter().map(|e| e.prob).sum();
        prob = probability_product(prob, a.entries()[5].prob / total);
    }
    assert_eq!(boxed(&parts[0]).axes[1].entries(), axes[1].entries());
    assert_eq!(boxed(&parts[1]).axes[0].entries(), &axes[0].entries()[5..6]);
    let SolverTransitionOutcome::Concrete { state, .. } = &parts[2] else {
        panic!()
    };
    assert_eq!(parts[2].prob().to_bits(), prob.to_bits());
    for (i, side) in state.sides.iter().enumerate() {
        assert_eq!(side.pokemon[0].hp, axes[i].entries()[5].hp);
    }
}

#[test]
fn tail_peels_stable_mixed_items_four_at_a_time_without_consuming_source() {
    let ctx = context();
    let base = Arc::new(make_state(&ctx));
    let mut items = Vec::new();
    for i in 0..11 {
        let prob = (i / 2 + 1) as f64 / 36.0;
        if i % 2 == 0 {
            items.push(SolverTransitionOutcome::Concrete {
                prob,
                state: base.clone(),
                faint_mask: 1 << i,
            });
        } else {
            let mut axes = vec![MultiHpAxis::new(
                0,
                0,
                dist(&[45, 55]),
                AxisMonoMode::NoAllAdjSelf,
                false,
                false,
            )];
            if i % 4 == 3 {
                axes.push(opaque(1));
            }
            items.push(make_box_or_singleton(&ctx, 1 << i, &base, prob, axes));
        }
    }
    let bucket = lazy_tail_bucket(items.clone()).unwrap();
    let mut current = boxed(&bucket).clone();
    for offset in [0, 4, 8] {
        assert!(!current.can_lower && !current.can_upper);
        assert_eq!(
            current.prob.to_bits(),
            items[offset..]
                .iter()
                .map(SolverTransitionOutcome::prob)
                .sum::<f64>()
                .to_bits()
        );
        let parts = current.split(&ctx, ViolatedSide::None);
        let expected = &items[offset..items.len().min(offset + 4)];
        assert_eq!(
            parts.len(),
            expected.len() + usize::from(offset + 4 < items.len())
        );
        for (actual, original) in parts.iter().zip(expected) {
            assert_eq!(actual.prob().to_bits(), original.prob().to_bits());
            match (actual, original) {
                (
                    SolverTransitionOutcome::Concrete {
                        state, faint_mask, ..
                    },
                    SolverTransitionOutcome::Concrete {
                        state: before,
                        faint_mask: mask,
                        ..
                    },
                ) => {
                    assert!(Arc::ptr_eq(state, before));
                    assert_eq!(faint_mask, mask);
                }
                (
                    SolverTransitionOutcome::MonotoneBox(a),
                    SolverTransitionOutcome::MonotoneBox(b),
                ) => {
                    assert!(Arc::ptr_eq(&a.base_state, &b.base_state));
                    assert_eq!(a.parent_fainted_mask, b.parent_fainted_mask);
                    assert_eq!(a.lower_req_no_faint_mask, b.lower_req_no_faint_mask);
                    assert_eq!(a.axes.len(), b.axes.len());
                    for (x, y) in a.axes.iter().zip(&b.axes) {
                        assert_eq!(x.entries(), y.entries());
                        assert!(Arc::ptr_eq(x.backing(), y.backing()));
                    }
                    for lower in [true, false] {
                        assert_eq!(
                            a.canonical_corner(&ctx, lower),
                            b.canonical_corner(&ctx, lower)
                        );
                    }
                }
                _ => panic!("tail order changed"),
            }
        }
        if parts.len() > 4 {
            current = boxed(&parts[4]).clone();
        }
    }
    assert_eq!(boxed(&bucket).tail.as_ref().unwrap().len(), items.len());
}

#[test]
fn oversized_tail_returns_the_original_outcome_intact() {
    let ctx = context();
    let outcome = make_box_or_singleton(&ctx, 0, &make_state(&ctx).into(), 1.0, vec![opaque(0)]);
    let mut huge = (**boxed(&outcome)).clone();
    huge.axes = vec![opaque(0); usize::from(u16::MAX) + 1];
    let original = Arc::new(huge);
    let items =
        lazy_tail_bucket(vec![SolverTransitionOutcome::MonotoneBox(original.clone())]).unwrap_err();
    assert_eq!(items.len(), 1);
    assert!(Arc::ptr_eq(boxed(&items[0]), &original));
}
