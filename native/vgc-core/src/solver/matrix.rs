//! Exact zero-sum matrix-game LP solver with a warm-started Double-Oracle front end.

use std::cmp::Ordering;
use std::fmt;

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
    pub row_mins: Option<&'a [f64]>,
    pub col_maxs: Option<&'a [f64]>,
    pub row_prior: Option<&'a [f32]>,
    pub col_prior: Option<&'a [f32]>,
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
    sub_matrix: Vec<f64>,
}

impl MatrixScratch {
    pub fn new() -> Self {
        Self::default()
    }
}

struct SimplexCover {
    solution: Vec<f64>,
    dual: Vec<f64>,
    objective: f64,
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

fn solve_augmented(augmented: &mut [f64], n: usize) -> Result<(), MatrixError> {
    let width = n + 1;
    for column in 0..n {
        let mut pivot = column;
        let mut best = augmented[column * width + column].abs();
        for row in column + 1..n {
            let magnitude = augmented[row * width + column].abs();
            if magnitude > best {
                best = magnitude;
                pivot = row;
            }
        }
        if best < 1e-14 {
            return Err(MatrixError("Simplex basis is numerically singular"));
        }
        if pivot != column {
            for j in column..width {
                augmented.swap(column * width + j, pivot * width + j);
            }
        }
        let divisor = augmented[column * width + column];
        for j in column..width {
            augmented[column * width + j] /= divisor;
        }
        for row in 0..n {
            if row == column {
                continue;
            }
            let factor = augmented[row * width + column];
            if factor.abs() < 1e-15 {
                continue;
            }
            for j in column..width {
                let pv = augmented[column * width + j];
                augmented[row * width + j] -= factor * pv;
            }
        }
    }
    Ok(())
}

fn normalize_strategy(strategy: &[f64]) -> Result<Vec<f64>, MatrixError> {
    if strategy.iter().any(|&value| value < -1e-9) {
        return Err(MatrixError("Strategy contains a negative probability"));
    }
    let mut cleaned: Vec<f64> = strategy
        .iter()
        .map(|&v| if v <= SIMPLEX_EPS { 0.0 } else { v })
        .collect();
    let sum: f64 = cleaned.iter().sum();
    if !sum.is_finite() || sum <= SIMPLEX_EPS {
        return Err(MatrixError("Invalid zero-mass strategy"));
    }
    for value in cleaned.iter_mut() {
        *value /= sum;
    }
    Ok(cleaned)
}

impl MatrixScratch {
    fn simplex_positive_cover(
        &mut self,
        matrix: &[f64],
        rows: usize,
        vars: usize,
    ) -> Result<SimplexCover, MatrixError> {
        let total = vars + rows;
        let width = total + 1;
        let rhs = total;
        self.tableau.clear();
        self.tableau.resize(rows * width, 0.0);
        for i in 0..rows {
            let base = i * width;
            self.tableau[base..base + vars].copy_from_slice(&matrix[i * vars..(i + 1) * vars]);
            self.tableau[base + vars + i] = 1.0;
            self.tableau[base + rhs] = 1.0;
        }
        self.objective.clear();
        self.objective.resize(total + 1, 0.0);
        for value in self.objective[..vars].iter_mut() {
            *value = 1.0;
        }
        self.basis.clear();
        self.basis.extend((0..rows).map(|i| vars + i));
        let mut converged = false;
        for _ in 0..(10000 + 100 * rows * vars) {
            let entering = match (0..total).find(|&j| self.objective[j] > PIVOT_EPS) {
                Some(j) => j,
                None => {
                    converged = true;
                    break;
                }
            };
            let mut leaving = usize::MAX;
            let mut best_ratio = f64::INFINITY;
            for i in 0..rows {
                let coefficient = self.tableau[i * width + entering];
                if coefficient <= PIVOT_EPS {
                    continue;
                }
                let ratio = self.tableau[i * width + rhs] / coefficient;
                if ratio < best_ratio - PIVOT_EPS
                    || ((ratio - best_ratio).abs() <= PIVOT_EPS
                        && (leaving == usize::MAX || self.basis[i] < self.basis[leaving]))
                {
                    best_ratio = ratio;
                    leaving = i;
                }
            }
            if leaving == usize::MAX {
                return Err(MatrixError("Positive-cover LP is unbounded"));
            }
            let row = leaving * width;
            let pivot = self.tableau[row + entering];
            for value in self.tableau[row..=row + rhs].iter_mut() {
                *value /= pivot;
            }
            for i in 0..rows {
                if i == leaving {
                    continue;
                }
                let factor = self.tableau[i * width + entering];
                if factor.abs() <= SIMPLEX_EPS {
                    continue;
                }
                for j in 0..=rhs {
                    let pv = self.tableau[row + j];
                    self.tableau[i * width + j] -= factor * pv;
                }
            }
            let objective_factor = self.objective[entering];
            if objective_factor.abs() > SIMPLEX_EPS {
                for j in 0..rhs {
                    let pv = self.tableau[row + j];
                    self.objective[j] -= objective_factor * pv;
                }
                self.objective[rhs] += objective_factor * self.tableau[row + rhs];
            }
            self.basis[leaving] = entering;
        }
        if !converged {
            return Err(MatrixError("Positive-cover LP hit its iteration limit"));
        }

        let n = rows;
        self.basis_matrix.clear();
        self.basis_matrix.resize(n * n, 0.0);
        for r in 0..n {
            for c in 0..n {
                let b = self.basis[c];
                self.basis_matrix[r * n + c] = if b < vars {
                    matrix[r * vars + b]
                } else if b == vars + r {
                    1.0
                } else {
                    0.0
                };
            }
        }
        let lw = n + 1;
        self.linear.clear();
        self.linear.resize(n * lw, 0.0);
        for r in 0..n {
            for c in 0..n {
                self.linear[r * lw + c] = self.basis_matrix[r * n + c];
            }
            self.linear[r * lw + n] = 1.0;
        }
        solve_augmented(&mut self.linear, n)?;
        let basic: Vec<f64> = (0..n).map(|r| self.linear[r * lw + n]).collect();
        if basic.iter().any(|&v| v < -1e-8) {
            return Err(MatrixError("Simplex produced an infeasible basis"));
        }
        let mut solution = vec![0.0; vars];
        for (r, &b) in self.basis.iter().enumerate() {
            if b < vars {
                solution[b] = basic[r].max(0.0);
            }
        }
        let value: f64 = solution.iter().sum();
        if !value.is_finite() || value <= SIMPLEX_EPS {
            return Err(MatrixError("Positive-cover LP has no usable solution"));
        }
        for r in 0..n {
            for c in 0..n {
                self.linear[r * lw + c] = self.basis_matrix[c * n + r];
            }
            self.linear[r * lw + n] = if self.basis[r] < vars { 1.0 } else { 0.0 };
        }
        solve_augmented(&mut self.linear, n)?;
        let mut dual: Vec<f64> = (0..n).map(|r| self.linear[r * lw + n]).collect();
        if dual.iter().any(|&v| v < -1e-8) {
            return Err(MatrixError("Simplex produced an infeasible dual basis"));
        }
        for value in dual.iter_mut() {
            *value = (*value).max(0.0);
        }
        Ok(SimplexCover {
            solution,
            dual,
            objective: value,
        })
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

fn solve_positive_via_simplex(
    matrix: &[f64],
    rows: usize,
    cols: usize,
    scratch: &mut MatrixScratch,
) -> Result<MatrixSolution, MatrixError> {
    let cover = scratch.simplex_positive_cover(matrix, rows, cols)?;
    let p2 = normalize_strategy(&cover.solution)?;
    let p1 = normalize_strategy(&cover.dual)?;
    let column_value = 1.0 / cover.objective;
    let row_value = 1.0 / cover.dual.iter().sum::<f64>();
    let scale = 1.0_f64.max(column_value.abs()).max(row_value.abs());
    if (column_value - row_value).abs() > DUALITY_EPS * scale {
        return Err(MatrixError("LP duality gap is too large"));
    }
    let result = MatrixSolution {
        value: (column_value + row_value) / 2.0,
        p1,
        p2,
    };
    validate_equilibrium(matrix, rows, cols, &result)?;
    Ok(result)
}

struct EnumBest {
    strategy: Vec<f64>,
    value: f64,
}

fn solve_side_by_enumeration(
    payoff: &[f64],
    rows: usize,
    cols: usize,
    maximizing: bool,
) -> Result<EnumBest, MatrixError> {
    let size = if maximizing { rows } else { cols };
    let constraints = rows + cols;
    let n = size + 1;
    let width = n + 1;
    let mut augmented: Vec<f64> = Vec::new();
    let mut active: Vec<usize> = (0..size).collect();
    let mut best: Option<EnumBest> = None;
    loop {
        augmented.clear();
        augmented.resize(n * width, 0.0);
        for value in augmented[..size].iter_mut() {
            *value = 1.0;
        }
        augmented[width - 1] = 1.0;
        for (equation, &constraint) in active.iter().enumerate() {
            let base = (equation + 1) * width;
            if constraint < size {
                augmented[base + constraint] = 1.0;
            } else if maximizing {
                let column = constraint - size;
                for i in 0..rows {
                    augmented[base + i] = payoff[i * cols + column];
                }
                augmented[base + size] = -1.0;
            } else {
                let row = constraint - size;
                for j in 0..cols {
                    augmented[base + j] = payoff[row * cols + j];
                }
                augmented[base + size] = -1.0;
            }
        }
        if solve_augmented(&mut augmented, n).is_ok() {
            let value = augmented[size * width + n];
            let valid = value.is_finite()
                && (0..size).all(|i| {
                    let e = augmented[i * width + n];
                    e.is_finite() && e >= -1e-8
                });
            let feasible = valid
                && if maximizing {
                    (0..cols).all(|j| {
                        (0..rows)
                            .map(|i| augmented[i * width + n] * payoff[i * cols + j])
                            .sum::<f64>()
                            >= value - 1e-7
                    })
                } else {
                    (0..rows).all(|i| {
                        (0..cols)
                            .map(|j| augmented[j * width + n] * payoff[i * cols + j])
                            .sum::<f64>()
                            <= value + 1e-7
                    })
                };
            if feasible {
                let better = best.as_ref().is_none_or(|cur| {
                    if maximizing {
                        value > cur.value + 1e-12
                    } else {
                        value < cur.value - 1e-12
                    }
                });
                if better {
                    let mut strategy: Vec<f64> = (0..size)
                        .map(|i| augmented[i * width + n].max(0.0))
                        .collect();
                    let sum: f64 = strategy.iter().sum();
                    if sum > SIMPLEX_EPS {
                        for e in strategy.iter_mut() {
                            *e /= sum;
                        }
                        best = Some(EnumBest { strategy, value });
                    }
                }
            }
        }
        let mut i = size;
        while i > 0 {
            i -= 1;
            if active[i] < constraints - (size - i) {
                active[i] += 1;
                for k in i + 1..size {
                    active[k] = active[k - 1] + 1;
                }
                break;
            }
            if i == 0 {
                return best.ok_or(MatrixError("Small-matrix fallback could not solve matrix"));
            }
        }
    }
}

pub(super) fn solve_by_enumeration(
    payoff: &[f64],
    rows: usize,
    cols: usize,
) -> Result<MatrixSolution, MatrixError> {
    let row = solve_side_by_enumeration(payoff, rows, cols, true)?;
    let column = solve_side_by_enumeration(payoff, rows, cols, false)?;
    if (row.value - column.value).abs() > 1e-6 {
        return Err(MatrixError("Small-matrix fallback duality gap"));
    }
    let result = MatrixSolution {
        value: (row.value + column.value) / 2.0,
        p1: row.strategy,
        p2: column.strategy,
    };
    validate_equilibrium(payoff, rows, cols, &result)?;
    Ok(result)
}

pub(super) fn solve_reduced_matrix(
    payoff: &[f64],
    rows: usize,
    cols: usize,
    scratch: &mut MatrixScratch,
) -> Result<MatrixSolution, MatrixError> {
    if let Some(pure) = find_pure_saddle(payoff, rows, cols) {
        validate_equilibrium(payoff, rows, cols, &pure)?;
        return Ok(pure);
    }
    if rows == 2 && cols == 2 {
        let (a, b, c, d) = (payoff[0], payoff[1], payoff[2], payoff[3]);
        let denom = (a - b) - (c - d);
        if denom.abs() > PIVOT_EPS {
            let p1_0 = (d - c) / denom;
            let p1_1 = (a - b) / denom;
            let p2_0 = (d - b) / denom;
            let p2_1 = (a - c) / denom;
            if p1_0 > 0.0 && p1_1 > 0.0 && p2_0 > 0.0 && p2_1 > 0.0 {
                let s1 = p1_0 + p1_1;
                let s2 = p2_0 + p2_1;
                let result = MatrixSolution {
                    value: (a * d - b * c) / denom,
                    p1: vec![p1_0 / s1, p1_1 / s1],
                    p2: vec![p2_0 / s2, p2_1 / s2],
                };
                if validate_equilibrium(payoff, 2, 2, &result).is_ok() {
                    return Ok(result);
                }
            }
        }
    }
    let mut scale = 0.0_f64;
    let mut offset = f64::INFINITY;
    for &entry in payoff {
        scale = scale.max(entry.abs());
        offset = offset.min(entry);
    }
    if scale == 0.0 {
        return Err(MatrixError("Matrix game has no usable scale"));
    }
    let normalized_offset = offset / scale;
    let mut positive = std::mem::take(&mut scratch.positive);
    positive.clear();
    positive.reserve(rows * cols);
    for &entry in payoff {
        positive.push(entry / scale - normalized_offset + 1.0);
    }
    if let Ok(solution) = solve_positive_via_simplex(&positive, rows, cols, scratch) {
        let result = MatrixSolution {
            value: scale * (solution.value + normalized_offset - 1.0),
            p1: solution.p1,
            p2: solution.p2,
        };
        if validate_equilibrium(payoff, rows, cols, &result).is_ok() {
            scratch.positive = positive;
            return Ok(result);
        }
    }
    let mut negated = std::mem::take(&mut scratch.reduced);
    negated.clear();
    negated.reserve(rows * cols);
    let mut minimum = f64::INFINITY;
    for j in 0..cols {
        for i in 0..rows {
            let value = -(payoff[i * cols + j] / scale);
            negated.push(value);
            minimum = minimum.min(value);
        }
    }
    for value in negated.iter_mut() {
        *value = *value - minimum + 1.0;
    }
    if let Ok(solution) = solve_positive_via_simplex(&negated, cols, rows, scratch) {
        let result = MatrixSolution {
            value: -scale * (solution.value + minimum - 1.0),
            p1: solution.p2,
            p2: solution.p1,
        };
        if validate_equilibrium(payoff, rows, cols, &result).is_ok() {
            scratch.reduced = negated;
            scratch.positive = positive;
            return Ok(result);
        }
    }
    scratch.reduced = negated;
    if rows.max(cols) <= ENUMERATION_MAX_DIMENSION {
        let fallback = solve_by_enumeration(&positive, rows, cols);
        scratch.positive = positive;
        let fallback = fallback?;
        let result = MatrixSolution {
            value: scale * (fallback.value + normalized_offset - 1.0),
            p1: fallback.p1,
            p2: fallback.p2,
        };
        validate_equilibrium(payoff, rows, cols, &result)?;
        return Ok(result);
    }
    scratch.positive = positive;
    Err(MatrixError(
        "Matrix game LP failed to produce a certified equilibrium",
    ))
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

pub fn solve_matrix_fast(
    matrix: &[f64],
    rows: usize,
    cols: usize,
    hints: FastSolveHints<'_>,
    scratch: &mut MatrixScratch,
) -> Result<MatrixSolution, MatrixError> {
    validate_input(matrix, rows, cols)?;
    let row_mins = hints.row_mins.filter(|mins| mins.len() == rows);
    let col_maxs = hints.col_maxs.filter(|maxs| maxs.len() == cols);
    let row_prior = hints.row_prior.filter(|prior| prior.len() == rows);
    let col_prior = hints.col_prior.filter(|prior| prior.len() == cols);
    let mut best_row = 0;
    let mut best_row_min = f64::NEG_INFINITY;
    let mut best_row_priority = f64::NEG_INFINITY;
    for i in 0..rows {
        let value = row_mins.map_or_else(|| row_min(matrix, cols, i), |mins| mins[i]);
        if value > best_row_min + 1e-12 {
            best_row_min = value;
            best_row = i;
            best_row_priority = row_prior.map_or(0.0, |p| f64::from(p[i]));
        } else if let Some(prior) = row_prior {
            let priority = f64::from(prior[i]);
            if (value - best_row_min).abs() <= 1e-12 && priority > best_row_priority + 0.03 {
                best_row = i;
                best_row_priority = priority;
            }
        }
    }
    let mut best_col = 0;
    let mut best_col_max = f64::INFINITY;
    let mut best_col_priority = f64::INFINITY;
    for j in 0..cols {
        let map_column = || {
            (0..rows)
                .map(|i| matrix[i * cols + j])
                .fold(f64::NEG_INFINITY, f64::max)
        };
        let value = col_maxs.map_or_else(map_column, |maxs| maxs[j]);
        if value < best_col_max - 1e-12 {
            best_col_max = value;
            best_col = j;
            best_col_priority = col_prior.map_or(0.0, |p| f64::from(p[j]));
        } else if let Some(prior) = col_prior {
            let priority = f64::from(prior[j]);
            if (value - best_col_max).abs() <= 1e-12 && priority < best_col_priority - 0.03 {
                best_col = j;
                best_col_priority = priority;
            }
        }
    }
    if best_row_min >= best_col_max - 1e-12 {
        let mut p1 = vec![0.0; rows];
        let mut p2 = vec![0.0; cols];
        p1[best_row] = 1.0;
        p2[best_col] = 1.0;
        return Ok(MatrixSolution {
            value: best_row_min,
            p1,
            p2,
        });
    }
    if rows <= 12 && cols <= 12 {
        return solve_zero_sum_matrix(matrix, rows, cols, scratch);
    }

    let mut active_rows = std::mem::take(&mut scratch.active_rows);
    let mut active_cols = std::mem::take(&mut scratch.active_cols);
    let mut in_rows = std::mem::take(&mut scratch.in_rows);
    let mut in_cols = std::mem::take(&mut scratch.in_cols);
    in_rows.clear();
    in_rows.resize(rows, 0);
    in_cols.clear();
    in_cols.resize(cols, 0);
    active_rows.clear();
    active_cols.clear();
    active_rows.push(best_row);
    active_cols.push(best_col);
    in_rows[best_row] = 1;
    in_cols[best_col] = 1;
    if let Some(previous) = hints.prev_p1.filter(|p| p.len() == rows) {
        let mut added = 0;
        for (i, &weight) in previous.iter().enumerate() {
            if added >= 8 {
                break;
            }
            if weight > 1e-12 && in_rows[i] == 0 {
                in_rows[i] = 1;
                active_rows.push(i);
                added += 1;
            }
        }
    }
    if let Some(previous) = hints.prev_p2.filter(|p| p.len() == cols) {
        let mut added = 0;
        for (j, &weight) in previous.iter().enumerate() {
            if added >= 8 {
                break;
            }
            if weight > 1e-12 && in_cols[j] == 0 {
                in_cols[j] = 1;
                active_cols.push(j);
                added += 1;
            }
        }
    }
    let mut certified: Option<MatrixSolution> = None;
    for _ in 0..(rows + cols).min(64) {
        let (rm, cn) = (active_rows.len(), active_cols.len());
        let mut sub_matrix = std::mem::take(&mut scratch.sub_matrix);
        sub_matrix.clear();
        sub_matrix.reserve(rm * cn);
        for &row in active_rows.iter() {
            for &column in active_cols.iter() {
                sub_matrix.push(matrix[row * cols + column]);
            }
        }
        let sub = solve_zero_sum_matrix(&sub_matrix, rm, cn, scratch);
        scratch.sub_matrix = sub_matrix;
        let sub = match sub {
            Ok(solution) => solution,
            Err(_) => break,
        };
        scratch.sup_r.clear();
        scratch.sup_rw.clear();
        scratch.sup_c.clear();
        scratch.sup_cw.clear();
        for (r, &row) in active_rows.iter().enumerate() {
            if sub.p1[r] > 1e-15 {
                scratch.sup_r.push(row);
                scratch.sup_rw.push(sub.p1[r]);
            }
        }
        for (c, &column) in active_cols.iter().enumerate() {
            if sub.p2[c] > 1e-15 {
                scratch.sup_c.push(column);
                scratch.sup_cw.push(sub.p2[c]);
            }
        }
        let mut br_row = 0;
        let mut br_row_value = f64::NEG_INFINITY;
        let mut br_row_priority = f64::NEG_INFINITY;
        for i in 0..rows {
            let expected: f64 = (0..scratch.sup_c.len())
                .map(|k| matrix[i * cols + scratch.sup_c[k]] * scratch.sup_cw[k])
                .sum();
            if expected > br_row_value + 1e-12 {
                br_row_value = expected;
                br_row = i;
                br_row_priority = row_prior.map_or(0.0, |p| f64::from(p[i]));
            } else if let Some(prior) = row_prior {
                let priority = f64::from(prior[i]);
                if (expected - br_row_value).abs() <= 1e-12 && priority > br_row_priority + 0.03 {
                    br_row = i;
                    br_row_priority = priority;
                }
            }
        }
        let mut br_col = 0;
        let mut br_col_value = f64::INFINITY;
        let mut br_col_priority = f64::INFINITY;
        for j in 0..cols {
            let expected: f64 = (0..scratch.sup_r.len())
                .map(|k| scratch.sup_rw[k] * matrix[scratch.sup_r[k] * cols + j])
                .sum();
            if expected < br_col_value - 1e-12 {
                br_col_value = expected;
                br_col = j;
                br_col_priority = col_prior.map_or(0.0, |p| f64::from(p[j]));
            } else if let Some(prior) = col_prior {
                let priority = f64::from(prior[j]);
                if (expected - br_col_value).abs() <= 1e-12 && priority < br_col_priority - 0.03 {
                    br_col = j;
                    br_col_priority = priority;
                }
            }
        }
        if br_row_value <= sub.value + 1e-11 && br_col_value >= sub.value - 1e-11 {
            let mut p1 = vec![0.0; rows];
            let mut p2 = vec![0.0; cols];
            for (r, &row) in active_rows.iter().enumerate() {
                p1[row] = sub.p1[r];
            }
            for (c, &column) in active_cols.iter().enumerate() {
                p2[column] = sub.p2[c];
            }
            certified = Some(MatrixSolution {
                value: sub.value,
                p1,
                p2,
            });
            break;
        }
        let mut added = false;
        if in_rows[br_row] == 0 {
            in_rows[br_row] = 1;
            active_rows.push(br_row);
            added = true;
        }
        if in_cols[br_col] == 0 {
            in_cols[br_col] = 1;
            active_cols.push(br_col);
            added = true;
        }
        if !added {
            break;
        }
    }
    scratch.active_rows = active_rows;
    scratch.active_cols = active_cols;
    scratch.in_rows = in_rows;
    scratch.in_cols = in_cols;
    match certified {
        Some(solution) => Ok(solution),
        None => solve_zero_sum_matrix(matrix, rows, cols, scratch),
    }
}
