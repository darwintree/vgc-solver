//! Adaptive root cross + tactical submatrix sampling.
//!
//! Phase 1 runs iterated best-response crosses with common random numbers (CRN)
//! so non-greedy replies (Protect, Fake Out, Helping Hand, Switch, alternate
//! targets) are discovered and cross-tested against the full action space.
//! Phase 2 evaluates the exact non-additive `K x K` submatrix over the top
//! candidates with two independent CRN streams so PCFR+ sees real interactions.

use crate::context::StaticContext;
use crate::engine::{action_order::greedy_action, terminal_utility, turn::sample_phase};
use crate::state::{BattlePhase, PersistentState, SideAction, TurnScratch};
use std::time::Instant;

const PRIMARY_SEED: u64 = 42;
const SECOND_SEED: u64 = 997;
const MAX_CROSSES: usize = 4;
const SUBMATRIX_K: usize = 12;
const DOUBLE_SEED_K: usize = 8;

pub(crate) struct Position<'a> {
    pub ctx: &'a StaticContext,
    pub state: &'a PersistentState,
    pub rows: &'a [SideAction],
    pub cols: &'a [SideAction],
}

fn material(ctx: &StaticContext, state: &PersistentState, side: usize) -> f64 {
    state.sides[side]
        .pokemon
        .iter()
        .zip(&ctx.sides[side].team)
        .filter(|(p, _)| !p.fainted && p.hp > 0)
        .map(|(p, sp)| 0.45 + 0.55 * p.hp as f64 / sp.max_hp.max(1) as f64)
        .sum()
}

pub(super) fn pick_best_unused(scores: &[f32], used: &[bool], maximize: bool) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (idx, (&score, &is_used)) in scores.iter().zip(used.iter()).enumerate() {
        if is_used {
            continue;
        }
        let better = match best {
            None => true,
            Some((_, prev)) => {
                if maximize {
                    score > prev + 1e-6
                } else {
                    score < prev - 1e-6
                }
            }
        };
        if better {
            best = Some((idx, score));
        }
    }
    best.map(|(idx, _)| idx)
}

pub(super) fn top_candidates(anchors: &[usize], sums: &[f32], limit: usize, maximize: bool) -> Vec<usize> {
    let cap = limit.min(sums.len());
    let mut out = Vec::with_capacity(cap);
    let mut in_set = vec![false; sums.len()];
    for &idx in anchors {
        if out.len() < cap && !in_set[idx] {
            in_set[idx] = true;
            out.push(idx);
        }
    }
    if out.len() < cap {
        let mut rest: Vec<usize> = (0..sums.len()).filter(|&i| !in_set[i]).collect();
        rest.sort_by(|&a, &b| {
            let ord = if maximize {
                sums[b].total_cmp(&sums[a])
            } else {
                sums[a].total_cmp(&sums[b])
            };
            ord.then_with(|| a.cmp(&b))
        });
        for idx in rest.into_iter().take(cap - out.len()) {
            out.push(idx);
        }
    }
    out
}

impl Position<'_> {
    fn play(
        &self,
        i: usize,
        j: usize,
        seed: u64,
        scratch: &mut TurnScratch,
        deadline: Instant,
    ) -> Option<f32> {
        let mut state = sample_phase(
            self.ctx,
            self.state,
            [&self.rows[i], &self.cols[j]],
            scratch,
            seed,
        )?;
        let mut turns = 1;
        // A pivot/replacement isn't a turn. Bound the number of resumptions too.
        for phase in 1..=10 {
            if terminal_utility(&state).is_some() || turns == 4 {
                break;
            }
            if Instant::now() >= deadline {
                return None;
            }
            let a = greedy_action(self.ctx, &state, 0)?;
            let b = greedy_action(self.ctx, &state, 1)?;
            turns += usize::from(matches!(state.phase, BattlePhase::Turn));
            let stream = seed ^ (phase as u64).wrapping_mul(0xd1342543de82ef95);
            state = sample_phase(self.ctx, &state, [&a, &b], scratch, stream)?;
        }
        let payoff = terminal_utility(&state).unwrap_or_else(|| {
            let a = material(self.ctx, &state, 0);
            let b = material(self.ctx, &state, 1);
            (a - b) / (a + b).max(0.01)
        });
        Some((payoff * (1. - 0.04 * turns as f64)) as f32)
    }

    fn run_batch(
        &self,
        tasks: &[(usize, usize, u64)],
        out: &mut [f32],
        workers: usize,
        deadline: Instant,
    ) -> Option<()> {
        if tasks.is_empty() {
            return Some(());
        }
        let chunk = tasks.len().div_ceil(workers);
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for (part, slice) in out.chunks_mut(chunk).enumerate() {
                let start = part * chunk;
                let mut task = move || {
                    let mut scratch = TurnScratch::new();
                    for (offset, dst) in slice.iter_mut().enumerate() {
                        if Instant::now() >= deadline {
                            return None;
                        }
                        let (i, j, seed) = tasks[start + offset];
                        *dst = self.play(i, j, seed, &mut scratch, deadline)?;
                    }
                    Some(())
                };
                if workers == 1 {
                    return task();
                }
                handles.push(std::thread::Builder::new().spawn_scoped(scope, task).ok()?);
            }
            for handle in handles {
                handle.join().expect("rollout worker panicked")?;
            }
            Some(())
        })
    }

    pub(crate) fn estimate(&self, threads: usize, deadline: Instant) -> Option<Vec<f32>> {
        let (m, n) = (self.rows.len(), self.cols.len());
        let mut sums = vec![0f32; m * n];
        let mut counts = vec![0u8; m * n];
        let mut row_sums = vec![0f32; m];
        let mut col_sums = vec![0f32; n];
        let mut used_row = vec![false; m];
        let mut used_col = vec![false; n];
        let mut anchor_rows = Vec::with_capacity(MAX_CROSSES);
        let mut anchor_cols = Vec::with_capacity(MAX_CROSSES);
        let mut tasks = Vec::with_capacity(m + n);
        let mut samples = vec![0f32; m + n];
        let workers = threads.clamp(1, 64);

        let mut next_r = 0usize;
        let mut next_c = 0usize;
        for round in 0..MAX_CROSSES {
            if Instant::now() >= deadline {
                break;
            }
            let r = next_r;
            let c = next_c;
            tasks.clear();
            for i in 0..m {
                tasks.push((i, c, PRIMARY_SEED));
            }
            for j in 0..n {
                tasks.push((r, j, PRIMARY_SEED));
            }
            if self
                .run_batch(&tasks, &mut samples[..m + n], workers, deadline)
                .is_none()
            {
                break;
            }
            used_row[r] = true;
            used_col[c] = true;
            anchor_rows.push(r);
            anchor_cols.push(c);
            for i in 0..m {
                let v = samples[i];
                row_sums[i] += v;
                let idx = i * n + c;
                if counts[idx] == 0 {
                    sums[idx] = v;
                    counts[idx] = 1;
                }
            }
            for j in 0..n {
                let v = samples[m + j];
                col_sums[j] += v;
                let idx = r * n + j;
                if counts[idx] == 0 {
                    sums[idx] = v;
                    counts[idx] = 1;
                }
            }
            if round + 1 < MAX_CROSSES {
                // Rounds 1-2: direct best response to the opponent's last anchor.
                // Round 3: highest-mean unsampled candidate across all anchors so far.
                let (r_scores, c_scores) = if round < 2 {
                    (&samples[..m], &samples[m..m + n])
                } else {
                    (&row_sums[..], &col_sums[..])
                };
                match (
                    pick_best_unused(r_scores, &used_row, true),
                    pick_best_unused(c_scores, &used_col, false),
                ) {
                    (Some(nr), Some(nc)) => {
                        next_r = nr;
                        next_c = nc;
                    }
                    _ => break,
                }
            }
        }
        let rounds = anchor_rows.len();
        if rounds == 0 {
            return None;
        }

        // Phase 2: fill the exact non-additive KxK tactical submatrix over top
        // candidates (plus a second CRN stream on the top core) while time allows.
        if Instant::now() < deadline {
            let top_r = top_candidates(&anchor_rows, &row_sums, SUBMATRIX_K, true);
            let top_c = top_candidates(&anchor_cols, &col_sums, SUBMATRIX_K, false);
            tasks.clear();
            for &i in &top_r {
                for &j in &top_c {
                    if counts[i * n + j] == 0 {
                        tasks.push((i, j, PRIMARY_SEED));
                    }
                }
            }
            let core_r = top_r.len().min(DOUBLE_SEED_K);
            let core_c = top_c.len().min(DOUBLE_SEED_K);
            for &i in &top_r[..core_r] {
                for &j in &top_c[..core_c] {
                    tasks.push((i, j, SECOND_SEED));
                }
            }
            if !tasks.is_empty() {
                let mut sub_out = vec![0f32; tasks.len()];
                if self
                    .run_batch(&tasks, &mut sub_out, workers, deadline)
                    .is_some()
                {
                    for (&(i, j, _), &v) in tasks.iter().zip(sub_out.iter()) {
                        let idx = i * n + j;
                        sums[idx] += v;
                        counts[idx] += 1;
                    }
                }
            }
        }

        // Additive completion anchored on the sampled cross intersections.
        // Direct observations (crosses + KxK tactical submatrix) are preserved.
        let scale = 1. / rounds as f32;
        let center = anchor_rows.iter().map(|&r| row_sums[r]).sum::<f32>() * scale * scale;
        for (idx, value) in sums.iter_mut().enumerate() {
            *value = if counts[idx] > 0 {
                *value / counts[idx] as f32
            } else {
                ((row_sums[idx / n] + col_sums[idx % n]) * scale - center).clamp(-1., 1.)
            };
        }
        Some(sums)
    }
}
