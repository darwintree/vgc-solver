//! One descent's scheduling hints. Neither a witness nor a child's target
//! constitutes a bound. Only backup can publish progress on the pair.
use super::frontier::FocusGoal;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ResidualGoal(pub FocusGoal);

impl ResidualGoal {
    pub fn lower(self) -> bool {
        matches!(self.0, FocusGoal::LowerAtLeast(_))
    }

    pub fn satisfied(self, lo: f64, hi: f64) -> bool {
        match self.0 {
            FocusGoal::UpperAtMost(t) => hi <= t,
            FocusGoal::LowerAtLeast(t) => lo >= t,
        }
    }

    pub fn refuted(self, lo: f64, hi: f64) -> bool {
        match self.0 {
            FocusGoal::UpperAtMost(t) => lo > t,
            FocusGoal::LowerAtLeast(t) => hi < t,
        }
    }

    pub fn pending(self, lo: f64, hi: f64) -> bool {
        !self.satisfied(lo, hi) && !self.refuted(lo, hi)
    }
}

/// A witness reply or chance distribution. Unretained mass widens the
/// endpoints but cannot absorb any of the work allocated to open terms.
#[derive(Default)]
pub(super) struct WeightedSum {
    pub lo: f64,
    pub hi: f64,
    capacity: f64,
    positive_terms: usize,
    reserve: f64,
}

impl WeightedSum {
    pub fn with_reserve(reserve: f64) -> Option<Self> {
        (reserve.is_finite() && reserve >= 0.).then_some(Self {
            lo: -reserve,
            hi: reserve,
            reserve,
            ..Self::default()
        })
    }

    pub fn add(&mut self, weight: f64, lo: f64, hi: f64) -> Option<()> {
        if weight < 0. || lo > hi {
            return None;
        }
        self.positive_terms += usize::from(weight > 0.);
        self.lo = weight.mul_add(lo, self.lo);
        self.hi = weight.mul_add(hi, self.hi);
        self.capacity += weight * (hi - lo);
        (self.lo.is_finite() && self.hi.is_finite() && self.capacity.is_finite()).then_some(())
    }

    pub fn allocate(self, goal: ResidualGoal) -> Option<Allocation> {
        let deficit = match goal.0 {
            FocusGoal::UpperAtMost(t) => self.hi - t,
            FocusGoal::LowerAtLeast(t) => t - self.lo,
        };
        (deficit.is_finite()
            && deficit > 0.
            && self.capacity > 0.
            && !goal.refuted(self.lo, self.hi))
        .then_some(Allocation {
            goal,
            deficit,
            capacity: self.capacity,
            single_term: self.positive_terms == 1 && self.reserve == 0.,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Allocation {
    goal: ResidualGoal,
    deficit: f64,
    single_term: bool,
    capacity: f64,
}

impl Allocation {
    pub fn useful(self, capacity: f64) -> f64 {
        self.deficit.min(capacity)
    }

    pub fn target(self, weight: f64, lo: f64, hi: f64) -> Option<ResidualGoal> {
        let width = hi - lo;
        let capacity = weight * width;
        if weight <= 0. || capacity <= 0. || !capacity.is_finite() {
            return None;
        }
        let delta = if self.deficit <= capacity {
            self.deficit / weight
        } else if self.deficit >= self.capacity {
            width
        } else {
            width * (self.deficit / self.capacity)
        };
        let endpoint = if self.goal.lower() { lo } else { hi };
        // A deterministic edge can pass through the exact threshold,
        // avoiding cancellation in e - (e - T).
        let mut target = if self.single_term && weight == 1. {
            self.goal.0.target()
        } else if self.goal.lower() {
            lo + delta
        } else {
            hi - delta
        };
        if !target.is_finite() {
            return None;
        }
        if target == endpoint {
            target = if self.goal.lower() {
                lo.next_up()
            } else {
                hi.next_down()
            };
        }
        let target = target.clamp(lo, hi);
        Some(ResidualGoal(if self.goal.lower() {
            FocusGoal::LowerAtLeast(target)
        } else {
            FocusGoal::UpperAtMost(target)
        }))
    }
}
