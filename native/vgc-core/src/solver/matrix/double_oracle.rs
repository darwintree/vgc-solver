//! Warm-started Double-Oracle front end for rectangular zero-sum matrices.

use super::{
    row_min, solve_zero_sum_matrix, validate_input, FastSolveHints, MatrixError, MatrixScratch,
    MatrixSolution,
};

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
    if let Some(sup) = hints.prev_p1_support {
        let mut added = 0;
        for &(i, weight) in sup {
            if added >= 8 {
                break;
            }
            if i < rows && weight > 1e-12 && in_rows[i] == 0 {
                in_rows[i] = 1;
                active_rows.push(i);
                added += 1;
            }
        }
    } else if let Some(previous) = hints.prev_p1.filter(|p| p.len() == rows) {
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
    if let Some(sup) = hints.prev_p2_support {
        let mut added = 0;
        for &(j, weight) in sup {
            if added >= 8 {
                break;
            }
            if j < cols && weight > 1e-12 && in_cols[j] == 0 {
                in_cols[j] = 1;
                active_cols.push(j);
                added += 1;
            }
        }
    } else if let Some(previous) = hints.prev_p2.filter(|p| p.len() == cols) {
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
        // Accumulate expected[j] = sum_k sup_rw[k] * matrix[sup_r[k], j] row-by-row
        // so memory reads stay sequential in row-major order while preserving the exact
        // k = 0..sup_r.len() summation order.
        scratch.col_ev.clear();
        scratch.col_ev.resize(cols, 0.0);
        for k in 0..scratch.sup_r.len() {
            let w = scratch.sup_rw[k];
            let row = &matrix[scratch.sup_r[k] * cols..(scratch.sup_r[k] + 1) * cols];
            for (ev, &val) in scratch.col_ev.iter_mut().zip(row.iter()) {
                *ev += w * val;
            }
        }
        for (j, &expected) in scratch.col_ev.iter().enumerate() {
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
