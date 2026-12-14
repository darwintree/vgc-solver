//! Certify both endpoint games directly on the coordinate storage. Only an
//! actual LP solve needs a contiguous matrix.
use super::*;
use crate::solver::arena::storage::{CellRead, CellStorage};

pub(super) fn solve_side(
    solver: &SharedSolver,
    node: &SearchNode,
    matrix: &mut NodeMatrix,
    k: usize,
    scratch: &mut BackupScratch,
    non_monotone: bool,
) {
    let result = match &matrix.cells {
        CellStorage::Dense(d) => solve(solver, node, matrix, k, scratch, non_monotone, d),
        CellStorage::Sparse(s) => solve(solver, node, matrix, k, scratch, non_monotone, s),
    };
    if let Some((solution, support)) = result {
        *solution_slot(matrix, k) = Some(solution);
        *support_slot(matrix, k) = support;
    }
}

fn solve(
    solver: &SharedSolver,
    node: &SearchNode,
    matrix: &NodeMatrix,
    k: usize,
    scratch: &mut BackupScratch,
    non_monotone: bool,
    cells: &impl CellRead,
) -> Option<(MatrixSolution, Option<SparseSupport>)> {
    let (m, n) = (matrix.m, matrix.n);
    let previous = [&matrix.lower_solution, &matrix.upper_solution][k].as_ref();
    let prev_sup = [&matrix.lower_support, &matrix.upper_support][k].as_ref();
    let row_mins = [matrix.row_floor.as_slice(), matrix.row_opt_floor.as_slice()][k];
    let col_maxs = [matrix.col_opt_ceil.as_slice(), matrix.col_ceil.as_slice()][k];
    let data = |idx| cells.bounds(idx)[k];
    let changed = if k == LOWER {
        scratch.changed_lower.as_slice()
    } else {
        scratch.changed_upper.as_slice()
    };
    let reused = match (previous, prev_sup) {
        (Some(s), Some(sup)) => certificate::reusable_incremental(
            k,
            s,
            sup,
            data,
            row_mins,
            col_maxs,
            changed,
            non_monotone,
        ),
        (Some(s), None) => certificate::reusable(s, data, row_mins, col_maxs),
        _ => false,
    };
    if reused {
        return None;
    }
    let solution = if let Some(saddle) = certificate::saddle(row_mins, col_maxs) {
        saddle
    } else {
        let hints = FastSolveHints {
            prev_p1: previous.map(|s| s.p1.as_slice()),
            prev_p2: previous.map(|s| s.p2.as_slice()),
            prev_p1_support: prev_sup.map(|s| s.p1.as_slice()),
            prev_p2_support: prev_sup.map(|s| s.p2.as_slice()),
            row_mins: Some(row_mins),
            col_maxs: Some(col_maxs),
            ..FastSolveHints::default()
        };
        solver.stats.matrix_solves.fetch_add(1, Ordering::Relaxed);
        let input = cells.dense_side(k).unwrap_or_else(|| {
            let buf = &mut scratch.payoff;
            buf.clear();
            buf.resize(m * n, [DEFAULT_LOWER, DEFAULT_UPPER][k]);
            cells.for_each_synced(&matrix.populated_coords, n, |i, j, bounds| {
                buf[i * n + j] = bounds[k];
            });
            buf
        });
        solve_matrix_fast(input, m, n, hints, &mut scratch.matrix_scratch).ok()?
    };

    let built_sup = certificate::build_support(&solution, data, row_mins, col_maxs);
    scratch.sup_idx.clear();
    scratch.sup_w.clear();
    if let Some(sup) = &built_sup {
        let entries = if k == LOWER { &sup.p1 } else { &sup.p2 };
        for &(idx, weight) in entries {
            scratch.sup_idx.push(idx);
            scratch.sup_w.push(weight);
        }
    } else {
        let weights = if k == LOWER {
            &solution.p1
        } else {
            &solution.p2
        };
        for (idx, &weight) in weights.iter().enumerate() {
            if weight > 0.0 {
                scratch.sup_idx.push(idx);
                scratch.sup_w.push(weight);
            }
        }
    }

    let replies = [n, m][k];
    let index = |support, other| {
        if k == LOWER {
            matrix.idx(support, other)
        } else {
            matrix.idx(other, support)
        }
    };
    // A unit pure strategy's security is already maintained by the dirty axes.
    let bounded = if scratch.sup_w.as_slice() == [1.0] {
        let a = scratch.sup_idx[0];
        if k == LOWER {
            row_mins[a]
        } else {
            col_maxs[a]
        }
    } else {
        let mut security = [f64::INFINITY, f64::NEG_INFINITY][k];
        for other in 0..replies {
            let mut sum = 0.0;
            for (q, &support) in scratch.sup_idx.iter().enumerate() {
                sum += scratch.sup_w[q] * data(index(support, other));
            }
            security = if k == LOWER {
                security.min(sum)
            } else {
                security.max(sum)
            };
        }

        let slack = if scratch.sup_idx.len() <= 1 {
            0.0
        } else {
            1e-12
        };
        clamp_bound(security + if k == LOWER { -slack } else { slack })
    };
    // A tie can still replace the entire proof with a broader domain or
    // a shorter proof. Only strictly worse candidates are redundant.
    let can_publish = if k == LOWER {
        bounded > DEFAULT_LOWER && bounded >= node.bound.read().lower
    } else {
        bounded < DEFAULT_UPPER && bounded <= node.bound.read().upper
    };
    if can_publish {
        // Proving support against every legal response, including off-equilibrium cells.
        let flags = [node.action_flags1.get(), node.action_flags2.get()][k];
        let (mut depth, mut faint, mut drain) = (0u16, 0u16, false);
        let mut proof = Requirements::default();
        for &support in &scratch.sup_idx {
            if let Some(&(has_drain, action_bits)) = flags.and_then(|f| f.get(support)) {
                drain |= has_drain;
                faint |= action_bits;
            }
            for other in 0..replies {
                let idx = index(support, other);
                let value = data(idx);
                if value == [DEFAULT_LOWER, DEFAULT_UPPER][k] {
                    continue;
                }
                let Some(gid) = cells.group_id(idx, &matrix.populated_coords) else {
                    proof.block();
                    depth = depth.max(1);
                    continue;
                };
                let group = matrix.group(gid);
                proof.join(&group.pp_proofs[k]);
                depth = depth.max([group.lower_depth, group.upper_depth][k].max(1));
                faint |= [group.lower_faint_mask, group.upper_faint_mask][k];
                drain |= [group.lower_used_drain, group.upper_used_drain][k];
            }
        }
        let domain = proof.publish(&solver.arena.domains, node.roster.as_ref());
        let result = node.bound.publish(
            &solver.arena.domains,
            k == LOWER,
            (bounded, depth, faint, drain, domain),
        );
        if result.changed {
            scratch.publications.push(result.snapshot);
        }
    }
    Some((solution, built_sup))
}
