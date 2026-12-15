//! Work in nonnegative gains V+1. Missing outcomes and unknown replies
//! contribute zero. All positive arithmetic rounds towards the lower bound,
//! denominators towards the upper bound. The native weights are the inputs.
use super::{
    axes,
    transfer::{draws, shifted},
    Axis, HpSetBox,
};
use crate::context::StaticContext;
use crate::engine::StepResult;
use crate::solver::arena::PROBABILITY_SUM_TOLERANCE;
use crate::solver::matrix::{solve_zero_sum_matrix, MatrixScratch};
use crate::state::PersistentState;
use std::sync::Arc;

fn down(v: f64) -> f64 {
    v.next_down().max(0.)
}
pub(super) fn gain(v: f64) -> f64 {
    if (-1.0..=1.0).contains(&v) {
        down(1. + v)
    } else {
        0.
    }
}
pub(super) fn utility(g: f64) -> f64 {
    (g - 1.).next_down().max(-1.)
}

fn upper_sum(weights: impl Iterator<Item = f64>) -> f64 {
    weights.fold(0., |s, w| {
        if w.is_finite() && w >= 0. {
            (s + w).next_up()
        } else {
            f64::INFINITY
        }
    })
}

fn average(pairs: impl Iterator<Item = (f64, f64)>, den: f64) -> f64 {
    if !den.is_finite() || den <= 0. {
        return 0.;
    }
    let sum = pairs.fold(0., |acc, (w, v)| down(acc + down(w * v)));
    down(sum / den).min(2.)
}

pub(super) fn chance(step: &StepResult, gains: &[f64]) -> f64 {
    assert_eq!(step.outcomes.len(), gains.len());
    let total = upper_sum(
        step.outcomes
            .iter()
            .map(|o| o.prob)
            .chain([step.remaining_mass]),
    );
    if (total - 1.).abs() > PROBABILITY_SUM_TOLERANCE {
        return 0.;
    }
    // Reserve the native tolerance for unresolved mass and never scale up.
    let den = if step.remaining_mass == 0. {
        total.max(1.)
    } else {
        (1. + PROBABILITY_SUM_TOLERANCE).next_up()
    };
    average(
        step.outcomes.iter().zip(gains).map(|(o, &g)| (o.prob, g)),
        den,
    )
}

/// The LP only proposes a strategy. Re-certify its security level against
/// every column, even if the LP has trimmed its support or rounded a weight.
pub(super) fn security(cells: &[f64], n: usize) -> f64 {
    if n == 0 || cells.is_empty() {
        return 0.;
    }
    let pure = cells
        .chunks_exact(n)
        .map(|row| row.iter().copied().fold(2., f64::min))
        .fold(0., f64::max);
    let m = cells.len() / n;
    if m == 1 {
        return pure;
    }
    let payoff: Vec<_> = cells.iter().map(|&g| utility(g)).collect();
    let Ok(solution) = solve_zero_sum_matrix(&payoff, m, n, &mut MatrixScratch::new()) else {
        return pure;
    };
    let den = upper_sum(solution.p1.iter().copied());
    let mixed = (0..n)
        .map(|j| {
            average(
                solution
                    .p1
                    .iter()
                    .enumerate()
                    .map(|(i, &p)| (p, cells[i * n + j])),
                den,
            )
        })
        .fold(2., f64::min);
    pure.max(mixed)
}

/// A pointwise certificate over a disjoint cover. Retain cuts in the memo:
/// the same support can have different incoming probabilities.
pub(super) enum Proof {
    Uniform(f64),
    Cut(Axis, u16, [Arc<Proof>; 2]),
}

impl Proof {
    pub(super) fn floor(&self) -> f64 {
        match self {
            Self::Uniform(g) => *g,
            Self::Cut(_, _, [l, r]) => l.floor().min(r.floor()),
        }
    }
}

struct Integral<'a> {
    ctx: &'a StaticContext,
    source: &'a HpSetBox,
    outcome: &'a PersistentState,
    input: [[u16; 6]; 2],
    ranges: [[(u16, u16); 6]; 2],
}

impl Integral<'_> {
    fn worst(&mut self, proof: &Proof, reps: &[(Axis, Vec<u16>)]) -> f64 {
        let Some((&((s, i), ref values), rest)) = reps.split_first() else {
            return self.integrate(proof);
        };
        let mut value = 2_f64;
        for &hp in values {
            self.input[s][i] = hp;
            value = value.min(self.worst(proof, rest));
            if value == 0. {
                break;
            }
        }
        value
    }

    // Each native branch is a product of conditional HP draws. Integrate
    // the disjoint rectangles directly, including repeated cuts on an axis.
    // Recoil groups remain separate native branches throughout.
    fn mass(&self, (s, i): Axis) -> f64 {
        let axis = (s, i);
        let (lo, hi) = self.ranges[s][i];
        let den = upper_sum(draws(self.outcome, axis).map(|(_, p)| p));
        if (den - 1.).abs() > PROBABILITY_SUM_TOLERANCE {
            return 0.;
        }
        let sum = draws(self.outcome, axis)
            .filter(|&(h, _)| {
                let hp = shifted(self.ctx, self.source, axis, h, self.input[s][i]);
                (lo..=hi).contains(&hp)
            })
            .fold(0., |sum, (_, p)| down(sum + p));
        down(sum / den.max(1.))
    }

    fn integrate(&mut self, proof: &Proof) -> f64 {
        match proof {
            Proof::Uniform(g) => {
                if *g == 0. {
                    return 0.;
                }
                axes(self.outcome)
                    .filter(|&(s, i)| self.ranges[s][i] != (0, u16::MAX))
                    .fold(*g, |v, a| down(v * self.mass(a)))
            }
            Proof::Cut((s, i), cut, [l, r]) => {
                let (s, i) = (*s, *i);
                let old = self.ranges[s][i];
                self.ranges[s][i] = (old.0, *cut);
                let left = self.integrate(l);
                self.ranges[s][i] = (*cut + 1, old.1);
                let right = self.integrate(r);
                self.ranges[s][i] = old;
                down(left + right)
            }
        }
    }
}

/// Minimize only AFTER integrating each fixed input. In particular, two
/// possible source HPs mapping to opposite sides of a cut have no 50:50 law.
pub(super) fn conditional(
    ctx: &StaticContext,
    source: &HpSetBox,
    outcome: &PersistentState,
    proof: &Proof,
) -> f64 {
    if let Proof::Uniform(g) = proof {
        return *g;
    }
    let mut integral = Integral {
        ctx,
        source,
        outcome,
        input: [[0; 6]; 2],
        ranges: [[(0, u16::MAX); 6]; 2],
    };
    // Two source HPs are interchangeable for this integral exactly when
    // every roll maps to the same side of every relevant child cut.
    // Pull cuts back through the translation, avoiding a size cutoff and
    // ignoring unaffected axes (e.g. an untouched bench).
    let mut axes_to_check = Vec::new();
    for axis in axes(&source.base) {
        let (s, i) = axis;
        let set = source.set(axis);
        integral.input[s][i] = set[0];
        if set.len() == 1 {
            continue;
        }
        let mut reps = vec![set[0]];
        let mut stack = vec![proof];
        while let Some(p) = stack.pop() {
            if let Proof::Cut(a, cut, children) = p {
                stack.extend(children.iter().map(Arc::as_ref));
                if *a == axis {
                    for (hp, _) in draws(outcome, axis) {
                        let k = set.partition_point(|&input| {
                            shifted(ctx, source, axis, hp, input) <= *cut
                        });
                        if let Some(&input) = set.get(k) {
                            reps.push(input);
                        }
                    }
                }
            }
        }
        reps.sort_unstable();
        reps.dedup();
        if reps.len() > 1 {
            axes_to_check.push((axis, reps));
        }
    }
    integral.worst(proof, &axes_to_check)
}
