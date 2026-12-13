//! Simplex positive-cover solver, small-matrix vertex enumeration fallback,
//! and reduced-matrix dispatch (including closed-form 2x2).

use super::{
    find_pure_saddle, validate_equilibrium, MatrixError, MatrixScratch, MatrixSolution,
    DUALITY_EPS, ENUMERATION_MAX_DIMENSION, PIVOT_EPS, SIMPLEX_EPS,
};

struct SimplexCover {
    solution: Vec<f64>,
    dual: Vec<f64>,
    objective: f64,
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

fn simplex_positive_cover(
    scratch: &mut MatrixScratch,
    matrix: &[f64],
    rows: usize,
    vars: usize,
) -> Result<SimplexCover, MatrixError> {
    let total = vars + rows;
    let width = total + 1;
    let rhs = total;
    scratch.tableau.clear();
    scratch.tableau.resize(rows * width, 0.0);
    for i in 0..rows {
        let base = i * width;
        scratch.tableau[base..base + vars].copy_from_slice(&matrix[i * vars..(i + 1) * vars]);
        scratch.tableau[base + vars + i] = 1.0;
        scratch.tableau[base + rhs] = 1.0;
    }
    scratch.objective.clear();
    scratch.objective.resize(total + 1, 0.0);
    for value in scratch.objective[..vars].iter_mut() {
        *value = 1.0;
    }
    scratch.basis.clear();
    scratch.basis.extend((0..rows).map(|i| vars + i));
    let mut converged = false;
    for _ in 0..(10000 + 100 * rows * vars) {
        let entering = match (0..total).find(|&j| scratch.objective[j] > PIVOT_EPS) {
            Some(j) => j,
            None => {
                converged = true;
                break;
            }
        };
        let mut leaving = usize::MAX;
        let mut best_ratio = f64::INFINITY;
        for i in 0..rows {
            let coefficient = scratch.tableau[i * width + entering];
            if coefficient <= PIVOT_EPS {
                continue;
            }
            let ratio = scratch.tableau[i * width + rhs] / coefficient;
            if ratio < best_ratio - PIVOT_EPS
                || ((ratio - best_ratio).abs() <= PIVOT_EPS
                    && (leaving == usize::MAX || scratch.basis[i] < scratch.basis[leaving]))
            {
                best_ratio = ratio;
                leaving = i;
            }
        }
        if leaving == usize::MAX {
            return Err(MatrixError("Positive-cover LP is unbounded"));
        }
        let row = leaving * width;
        let pivot = scratch.tableau[row + entering];
        for value in scratch.tableau[row..=row + rhs].iter_mut() {
            *value /= pivot;
        }
        for i in 0..rows {
            if i == leaving {
                continue;
            }
            let factor = scratch.tableau[i * width + entering];
            if factor.abs() <= SIMPLEX_EPS {
                continue;
            }
            for j in 0..=rhs {
                let pv = scratch.tableau[row + j];
                scratch.tableau[i * width + j] -= factor * pv;
            }
        }
        let objective_factor = scratch.objective[entering];
        if objective_factor.abs() > SIMPLEX_EPS {
            for j in 0..rhs {
                let pv = scratch.tableau[row + j];
                scratch.objective[j] -= objective_factor * pv;
            }
            scratch.objective[rhs] += objective_factor * scratch.tableau[row + rhs];
        }
        scratch.basis[leaving] = entering;
    }
    if !converged {
        return Err(MatrixError("Positive-cover LP hit its iteration limit"));
    }

    let n = rows;
    scratch.basis_matrix.clear();
    scratch.basis_matrix.resize(n * n, 0.0);
    for r in 0..n {
        for c in 0..n {
            let b = scratch.basis[c];
            scratch.basis_matrix[r * n + c] = if b < vars {
                matrix[r * vars + b]
            } else if b == vars + r {
                1.0
            } else {
                0.0
            };
        }
    }
    let lw = n + 1;
    scratch.linear.clear();
    scratch.linear.resize(n * lw, 0.0);
    for r in 0..n {
        for c in 0..n {
            scratch.linear[r * lw + c] = scratch.basis_matrix[r * n + c];
        }
        scratch.linear[r * lw + n] = 1.0;
    }
    solve_augmented(&mut scratch.linear, n)?;
    let basic: Vec<f64> = (0..n).map(|r| scratch.linear[r * lw + n]).collect();
    if basic.iter().any(|&v| v < -1e-8) {
        return Err(MatrixError("Simplex produced an infeasible basis"));
    }
    let mut solution = vec![0.0; vars];
    for (r, &b) in scratch.basis.iter().enumerate() {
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
            scratch.linear[r * lw + c] = scratch.basis_matrix[c * n + r];
        }
        scratch.linear[r * lw + n] = if scratch.basis[r] < vars { 1.0 } else { 0.0 };
    }
    solve_augmented(&mut scratch.linear, n)?;
    let mut dual: Vec<f64> = (0..n).map(|r| scratch.linear[r * lw + n]).collect();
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

fn solve_positive_via_simplex(
    matrix: &[f64],
    rows: usize,
    cols: usize,
    scratch: &mut MatrixScratch,
) -> Result<MatrixSolution, MatrixError> {
    let cover = simplex_positive_cover(scratch, matrix, rows, cols)?;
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

pub(crate) fn solve_by_enumeration(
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

pub(crate) fn solve_reduced_matrix(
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
