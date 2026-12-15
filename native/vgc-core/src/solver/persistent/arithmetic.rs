use super::{Error, Result};

pub const S: u64 = 1 << 63;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Score(u64);

impl Score {
    pub const ZERO: Self = Self(0);
    pub const ONE: Self = Self(S);

    pub fn new(ticks: u64) -> Result<Self> {
        if ticks > S {
            return Err(Error::Invalid("score outside grid"));
        }
        Ok(Self(ticks))
    }

    pub fn ticks(self) -> u64 {
        self.0
    }

    // The private representation bounds the product by 2^126.
    pub fn mul_down(self, other: Self) -> Self {
        Self(((self.0 as u128 * other.0 as u128) >> 63) as u64)
    }

    pub fn ratio_down(n: u64, d: u64) -> Result<Self> {
        if d == 0 || n > d {
            return Err(Error::Invalid("ratio"));
        }
        Ok(Self((((n as u128) << 63) / d as u128) as u64))
    }

    /// Leave one ulp for a single correctly rounded probability. This cannot
    /// account for accumulated simulator error. Prefer exact integer ratios.
    pub fn from_f64_down(p: f64) -> Result<Self> {
        if !(0.0..=1.0).contains(&p) {
            return Err(Error::Invalid("probability"));
        }
        if p == 0.0 {
            return Ok(Self::ZERO);
        }
        Ok(Self((f64::from_bits(p.to_bits() - 1) * S as f64) as u64))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval {
    pub lower: Score,
    pub upper: Score,
}

impl Interval {
    pub const UNKNOWN: Self = Self {
        lower: Score::ZERO,
        upper: Score::ONE,
    };

    pub fn new(lower: Score, upper: Score) -> Result<Self> {
        if lower > upper {
            return Err(Error::Contradiction { lower, upper });
        }
        Ok(Self { lower, upper })
    }

    pub fn intersect(self, other: Self) -> Result<Self> {
        Self::new(self.lower.max(other.lower), self.upper.min(other.upper))
    }
}

/// Sum exact products before rounding down each total gain once. Missing
/// probability, including underflow, remains entirely uncommitted.
pub fn cell_backup(outcomes: impl IntoIterator<Item = (Score, Interval)>) -> Result<Interval> {
    let mut gains = CellGains::default();
    for (p, b) in outcomes {
        gains.add(p, b)?;
    }
    gains.bounds()
}

#[derive(Default)]
pub(super) struct CellGains {
    pub mass: u64,
    lo: u128,
    hi: u128,
}

impl CellGains {
    pub fn add(&mut self, p: Score, b: Interval) -> Result<()> {
        Interval::new(b.lower, b.upper)?;
        self.mass = self
            .mass
            .checked_add(p.0)
            .filter(|m| *m <= S)
            .ok_or(Error::Invalid("excess mass"))?;
        self.lo += p.0 as u128 * b.lower.0 as u128;
        self.hi += p.0 as u128 * (S - b.upper.0) as u128;
        Ok(())
    }
    pub fn bounds(self) -> Result<Interval> {
        Interval::new(
            Score((self.lo >> 63) as u64),
            Score(S - (self.hi >> 63) as u64),
        )
    }
}

pub(super) fn total(weights: &[u64]) -> Result<u128> {
    weights
        .iter()
        .try_fold(0u64, |s, &w| s.checked_add(w))
        .filter(|&s| s != 0)
        .map(u128::from)
        .ok_or(Error::Invalid("strategy mass"))
}

/// Each entry in the row-major payoff matrix must be present, including
/// UNKNOWN cells. The caller's candidate weights need not be optimal.
pub fn verify_strategy(matrix: &[Interval], rows: &[u64], cols: &[u64]) -> Result<Interval> {
    let (x, y) = (total(rows)?, total(cols)?);
    if rows.len().checked_mul(cols.len()) != Some(matrix.len()) {
        return Err(Error::Invalid("matrix shape"));
    }
    let mut against_col = vec![0u128; cols.len()];
    let mut gain = S;
    for (&w, row) in rows.iter().zip(matrix.chunks_exact(cols.len())) {
        let mut against_row = 0u128;
        for ((b, &v), sum) in row.iter().zip(cols).zip(&mut against_col) {
            Interval::new(b.lower, b.upper)?;
            *sum += w as u128 * b.lower.0 as u128;
            against_row += v as u128 * (S - b.upper.0) as u128;
        }
        gain = gain.min((against_row / y) as u64);
    }
    let lower = against_col.into_iter().min().unwrap() / x;
    Interval::new(Score(lower as u64), Score(S - gain))
}
