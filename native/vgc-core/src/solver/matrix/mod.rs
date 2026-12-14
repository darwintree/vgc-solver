//! Exact zero-sum matrix-game LP solver with a warm-started Double-Oracle front end.

mod double_oracle;
mod simplex;

use std::cmp::Ordering;
use std::fmt;

pub use double_oracle::solve_matrix_fast;
#[cfg(test)]
pub(super) use simplex::solve_by_enumeration;
pub(super) use simplex::solve_reduced_matrix;

const SIMPLEX_EPS: f64 = 1e-15;
const PIVOT_EPS: f64 = 1e-12;
const DUALITY_EPS: f64 = 1e-9;
const ENUMERATION_MAX_DIMENSION: usize = 8;

#[derive(Debug, Clone)]
pub struct MatrixSolution {
    pub value: f64,
    pub p1: Vec<f64>,
    pub p2: Vec<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatrixError(pub &'static str);

impl fmt::Display for MatrixError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for MatrixError {}

#[derive(Default, Clone, Copy)]
pub struct FastSolveHints<'a> {
    pub prev_p1: Option<&'a [f64]>,
    pub prev_p2: Option<&'a [f64]>,
    pub prev_p1_support: Option<&'a [(usize, f64)]>,
    pub prev_p2_support: Option<&'a [(usize, f64)]>,
    pub row_mins: Option<&'a [f64]>,
    pub col_maxs: Option<&'a [f64]>,
    pub row_prior: Option<&'a [f64]>,
    pub col_prior: Option<&'a [f64]>,
}

#[derive(Default)]
pub struct MatrixScratch {
    tableau: Vec<f64>,
    objective: Vec<f64>,
    basis: Vec<usize>,
    basis_matrix: Vec<f64>,
    linear: Vec<f64>,
    reduced: Vec<f64>,
    positive: Vec<f64>,
    pub(super) red_rows: Vec<usize>,
    pub(super) red_cols: Vec<usize>,
    kept_rows: Vec<usize>,
    kept_cols: Vec<usize>,
    active_rows: Vec<usize>,
    active_cols: Vec<usize>,
    in_rows: Vec<u8>,
    in_cols: Vec<u8>,
    sup_r: Vec<usize>,
    sup_rw: Vec<f64>,
    sup_c: Vec<usize>,
    sup_cw: Vec<f64>,
    pub(super) col_ev: Vec<f64>,
    sub_matrix: Vec<f64>,
}

impl MatrixScratch {
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn reduce_dominated(&mut self, matrix: &[f64], rows: usize, cols: usize) {
        self.red_rows.clear();
        self.red_rows.extend(0..rows);
        self.red_cols.clear();
        self.red_cols.extend(0..cols);
        let mut changed = true;
        while changed && (self.red_rows.len() > 1 || self.red_cols.len() > 1) {
            changed = false;
            if self.red_rows.len() > 1 {
                self.kept_rows.clear();
                for (a, &ra) in self.red_rows.iter().enumerate() {
                    let mut dominated = false;
                    for (b, &rb) in self.red_rows.iter().enumerate() {
                        if a == b {
                            continue;
                        }
                        let mut all_le = true;
                        let mut any_lt = false;
                        for &c in self.red_cols.iter() {
                            let (va, vb) = (matrix[ra * cols + c], matrix[rb * cols + c]);
                            if va > vb {
                                all_le = false;
                                break;
                            }
                            if va < vb {
                                any_lt = true;
                            }
                        }
                        if all_le && (any_lt || ra > rb) {
                            dominated = true;
                            break;
                        }
                    }
                    if dominated {
                        changed = true;
                    } else {
                        self.kept_rows.push(ra);
                    }
                }
                if !self.kept_rows.is_empty() {
                    std::mem::swap(&mut self.red_rows, &mut self.kept_rows);
                    self.kept_rows.clear();
                }
            }
            if self.red_cols.len() > 1 {
                self.kept_cols.clear();
                for (a, &ca) in self.red_cols.iter().enumerate() {
                    let mut dominated = false;
                    for (b, &cb) in self.red_cols.iter().enumerate() {
                        if a == b {
                            continue;
                        }
                        let mut all_ge = true;
                        let mut any_gt = false;
                        for &r in self.red_rows.iter() {
                            let (va, vb) = (matrix[r * cols + ca], matrix[r * cols + cb]);
                            if va < vb {
                                all_ge = false;
                                break;
                            }
                            if va > vb {
                                any_gt = true;
                            }
                        }
                        if all_ge && (any_gt || ca > cb) {
                            dominated = true;
                            break;
                        }
                    }
                    if dominated {
                        changed = true;
                    } else {
                        self.kept_cols.push(ca);
                    }
                }
                if !self.kept_cols.is_empty() {
                    std::mem::swap(&mut self.red_cols, &mut self.kept_cols);
                    self.kept_cols.clear();
                }
            }
        }
        self.reduced.clear();
        self.reduced
            .reserve(self.red_rows.len() * self.red_cols.len());
        for &r in self.red_rows.iter() {
            for &c in self.red_cols.iter() {
                self.reduced.push(matrix[r * cols + c]);
            }
        }
    }
}

fn validate_input(matrix: &[f64], rows: usize, cols: usize) -> Result<(), MatrixError> {
    if rows == 0 || cols == 0 {
        return Err(MatrixError("Payoff matrix must be non-empty"));
    }
    if matrix.len() != rows * cols {
        return Err(MatrixError("Payoff matrix must be rectangular"));
    }
    if matrix.iter().any(|entry| !entry.is_finite()) {
        return Err(MatrixError("Payoff matrix must be finite"));
    }
    Ok(())
}

fn row_min(matrix: &[f64], cols: usize, row: usize) -> f64 {
    let start = row * cols;
    matrix[start + 1..start + cols]
        .iter()
        .fold(matrix[start], |a, &b| a.min(b))
}

fn find_pure_saddle(matrix: &[f64], rows: usize, cols: usize) -> Option<MatrixSolution> {
    let lower = (0..rows)
        .map(|i| row_min(matrix, cols, i))
        .fold(f64::NEG_INFINITY, f64::max);
    let column_max = |j: usize| {
        (0..rows)
            .map(|i| matrix[i * cols + j])
            .fold(f64::NEG_INFINITY, f64::max)
    };
    let upper = (0..cols).map(column_max).fold(f64::INFINITY, f64::min);
    // Exact equality, matching the reference: an almost-saddle must go through the LP.
    if lower.partial_cmp(&upper) != Some(Ordering::Equal) {
        return None;
    }
    let row = (0..rows)
        .find(|&i| row_min(matrix, cols, i).partial_cmp(&lower) == Some(Ordering::Equal))
        .unwrap_or(0);
    let column = (0..cols)
        .find(|&j| column_max(j).partial_cmp(&upper) == Some(Ordering::Equal))
        .unwrap_or(0);
    let mut p1 = vec![0.0; rows];
    let mut p2 = vec![0.0; cols];
    p1[row] = 1.0;
    p2[column] = 1.0;
    Some(MatrixSolution {
        value: lower,
        p1,
        p2,
    })
}

/// Returns `(row_guarantee, col_upper)` so callers can build security certificates.
pub fn verify_security_bounds(
    matrix: &[f64],
    rows: usize,
    cols: usize,
    p1: &[f64],
    p2: &[f64],
) -> (f64, f64) {
    let mut row_guarantee = f64::INFINITY;
    for j in 0..cols {
        row_guarantee = row_guarantee.min((0..rows).map(|i| p1[i] * matrix[i * cols + j]).sum());
    }
    let mut col_upper = f64::NEG_INFINITY;
    for i in 0..rows {
        col_upper = col_upper.max((0..cols).map(|j| matrix[i * cols + j] * p2[j]).sum());
    }
    (row_guarantee, col_upper)
}

fn validate_equilibrium(
    matrix: &[f64],
    rows: usize,
    cols: usize,
    result: &MatrixSolution,
) -> Result<(), MatrixError> {
    let (row_guarantee, col_upper) =
        verify_security_bounds(matrix, rows, cols, &result.p1, &result.p2);
    let scale = matrix.iter().fold(0.0_f64, |a, &e| a.max(e.abs()));
    let tolerance = (1e-8 * scale).max(f64::MIN_POSITIVE);
    let (low, high) = (result.value - tolerance, result.value + tolerance);
    if !row_guarantee.is_finite()
        || !col_upper.is_finite()
        || row_guarantee < low
        || row_guarantee > high
        || col_upper < low
        || col_upper > high
        || col_upper - row_guarantee > 4.0 * tolerance
    {
        return Err(MatrixError("Invalid equilibrium certificate"));
    }
    Ok(())
}

pub fn solve_zero_sum_matrix(
    matrix: &[f64],
    rows: usize,
    cols: usize,
    scratch: &mut MatrixScratch,
) -> Result<MatrixSolution, MatrixError> {
    validate_input(matrix, rows, cols)?;
    if let Some(pure) = find_pure_saddle(matrix, rows, cols) {
        validate_equilibrium(matrix, rows, cols, &pure)?;
        return Ok(pure);
    }
    scratch.reduce_dominated(matrix, rows, cols);
    let (reduced_rows, reduced_cols) = (scratch.red_rows.len(), scratch.red_cols.len());
    let reduced = std::mem::take(&mut scratch.reduced);
    let sub = solve_reduced_matrix(&reduced, reduced_rows, reduced_cols, scratch);
    scratch.reduced = reduced;
    let sub = sub?;
    let mut p1 = vec![0.0; rows];
    let mut p2 = vec![0.0; cols];
    for (i, &row) in scratch.red_rows.iter().enumerate() {
        p1[row] = sub.p1[i];
    }
    for (j, &column) in scratch.red_cols.iter().enumerate() {
        p2[column] = sub.p2[j];
    }
    let result = MatrixSolution {
        value: sub.value,
        p1,
        p2,
    };
    validate_equilibrium(matrix, rows, cols, &result)?;
    Ok(result)
}
