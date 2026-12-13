//! Root cross sampling. The rows and columns already have the native engine's
//! tactical ordering. Each completed round sees the same opponent actions and
//! the same random stream for every candidate, independent of worker count.

use crate::context::StaticContext;
use crate::engine::{action_order::greedy_action, terminal_utility, turn::sample_phase};
use crate::state::{BattlePhase, PersistentState, SideAction, TurnScratch};
use std::time::Instant;

// The first four crosses use one common trajectory. Revisit the top two
// replies with another independent stream if there is time.
const CROSSES: [(usize, u64); 6] = [(0, 42), (1, 42), (3, 42), (7, 42), (0, 997), (1, 997)];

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

    pub(crate) fn estimate(&self, threads: usize, deadline: Instant) -> Option<Vec<f32>> {
        let (m, n) = (self.rows.len(), self.cols.len());
        let mut sums = vec![0f32; m * n];
        let mut counts = vec![0u8; m * n];
        let mut rows = vec![0f32; m];
        let mut cols = vec![0f32; n];
        let mut samples = vec![0f32; m + n];
        let workers = threads.clamp(1, 64);
        let mut rounds = 0;
        for (k, seed) in CROSSES {
            if Instant::now() >= deadline {
                break;
            }
            let r = k % m;
            let c = k % n;
            let chunk = (m + n).div_ceil(workers);
            let complete = std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for (part, slice) in samples.chunks_mut(chunk).enumerate() {
                    let mut task = move || {
                        let mut scratch = TurnScratch::new();
                        for (offset, out) in slice.iter_mut().enumerate() {
                            if Instant::now() >= deadline {
                                return None;
                            }
                            let a = part * chunk + offset;
                            let (i, j) = if a < m { (a, c) } else { (r, a - m) };
                            *out = self.play(i, j, seed, &mut scratch, deadline)?;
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
            });
            if complete.is_none() {
                break;
            }
            for i in 0..m {
                rows[i] += samples[i];
                sums[i * n + c] += samples[i];
                counts[i * n + c] += 1;
            }
            for j in 0..n {
                cols[j] += samples[m + j];
                if j != c {
                    sums[r * n + j] += samples[m + j];
                    counts[r * n + j] += 1;
                }
            }
            rounds += 1;
        }
        if rounds == 0 {
            return None;
        }
        // Additive completion anchored on the intersection of the sampled
        // rows and columns. Retain direct observations wherever available.
        let anchors = &CROSSES[..rounds];
        let scale = 1. / rounds as f32;
        let center = anchors.iter().map(|(k, _)| rows[k % m]).sum::<f32>() * scale * scale;
        for (idx, value) in sums.iter_mut().enumerate() {
            *value = if counts[idx] > 0 {
                *value / counts[idx] as f32
            } else {
                ((rows[idx / n] + cols[idx % n]) * scale - center).clamp(-1., 1.)
            };
        }
        Some(sums)
    }
}
