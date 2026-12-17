use std::{cmp::Ordering, ops::*};
#[derive(Debug, Clone, Copy, Default)]
pub struct P {
    pub f: f64,
    pub l: f64,
    pub h: f64,
}
impl P {
    pub fn to_bits(self) -> u64 {
        self.f.to_bits()
    }
    pub fn exact(f: f64) -> Self {
        Self { f, l: f, h: f }
    }
    fn new(f: f64, l: f64, h: f64) -> Self {
        assert!(l >= 0.0 && l <= f && f <= h && h.is_finite());
        Self {
            f,
            l: l.next_down().max(0.),
            h: h.next_up(),
        }
    }
}
thread_local! {
    pub static COLLISIONS:std::cell::Cell<u128>=const {std::cell::Cell::new(0)};
}
impl P {
    // Equality can lead to merging conditional distributions. Charge the
    // entire interval discrepancy even if the comparison never causes a merge.
    pub fn same(self, b: Self) -> bool {
        if self.to_bits() != b.to_bits() {
            return false;
        }
        let width = self.h.max(b.h) - self.l.min(b.l);
        if width > 0. {
            let extra = (width.next_up() * (1u64 << 63) as f64).ceil() as u128;
            COLLISIONS.set(COLLISIONS.get() + extra);
        }
        true
    }
    // Upper bound on the fraction of this nominal factor that may lack
    // support, in units of 2^-63. Conversion by a power of two is exact.
    pub fn deficit(self) -> u128 {
        if self.l >= self.f {
            return 0;
        }
        let rel = ((self.f - self.l).next_up() / self.f).next_up();
        (rel * (1u64 << 63) as f64).ceil() as u128
    }
}
impl From<f64> for P {
    fn from(f: f64) -> Self {
        if f == 0. || f == 1. {
            return P::exact(f);
        }
        // Primitive probabilities in this fixture have denominators <=729.
        // Test candidate integer ratios, allowing only a tiny representation
        // error. Distinct reduced candidates are separated by >= 1 / 729^2.
        assert!(f > 0. && f <= 4.);
        for d in [100, 24, 16, 3, 9, 27, 81, 243, 729, 4, 6, 8, 12, 32, 48, 64] {
            let n = (f * d as f64).round();
            let q = n / d as f64;
            if n > 0. && q.to_bits().abs_diff(f.to_bits()) <= 64 {
                return P::new(f, q.min(f), q.max(f));
            }
        }
        panic!("unclassified primitive probability {f:?}");
    }
}
impl PartialEq for P {
    fn eq(&self, b: &Self) -> bool {
        self.f == b.f
    }
}
impl PartialOrd for P {
    fn partial_cmp(&self, b: &Self) -> Option<Ordering> {
        self.f.partial_cmp(&b.f)
    }
}
impl PartialEq<f64> for P {
    fn eq(&self, b: &f64) -> bool {
        self.f == *b
    }
}
impl PartialOrd<f64> for P {
    fn partial_cmp(&self, b: &f64) -> Option<Ordering> {
        self.f.partial_cmp(b)
    }
}
impl<T: Into<P>> Add<T> for P {
    type Output = P;
    fn add(self, b: T) -> P {
        let b = b.into();
        P::new(self.f + b.f, self.l + b.l, self.h + b.h)
    }
}
impl<T: Into<P>> Mul<T> for P {
    type Output = P;
    fn mul(self, b: T) -> P {
        let b = b.into();
        P::new(self.f * b.f, self.l * b.l, self.h * b.h)
    }
}
impl<T: Into<P>> Div<T> for P {
    type Output = P;
    fn div(self, b: T) -> P {
        let b = b.into();
        assert!(b.l > 0.);
        P::new(self.f / b.f, self.l / b.h, self.h / b.l)
    }
}
impl Div<P> for f64 {
    type Output = P;
    fn div(self, b: P) -> P {
        P::from(self) / b
    }
}
impl<T: Into<P>> AddAssign<T> for P {
    fn add_assign(&mut self, b: T) {
        *self = *self + b;
    }
}
impl std::iter::Sum for P {
    fn sum<I: Iterator<Item = P>>(iter: I) -> Self {
        iter.fold(P::exact(0.), |a, b| a + b)
    }
}
