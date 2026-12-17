//! Offline experiment. Reconstruct a local public decision from canonical
//! input, sample its full turn distribution and check continuations on demand.
#![forbid(unsafe_code)]

use std::{collections::BTreeMap, env, fs, io::Read, path::Path};
use vgc_core::{
    abi::{decode_persistent_state, decode_static_context},
    solver::{
        matrix::{solve_zero_sum_matrix, MatrixScratch},
        persistent::{
            Chance, Error, Expansion, Game, NativeGame, Outcome, Region, RegionKind, Result, Score,
            S,
        },
    },
};

struct Sample {
    mass: u64,
    indices: Vec<Option<u64>>,
    // Start, state and end of each hit interval. One entry per event,
    // not per ticket, in cursor order.
    states: BTreeMap<u64, (u64, Region, u64)>,
}

fn corner(o: Outcome, side: usize) -> Region {
    if side == 1 {
        o.upper_successor.unwrap_or(o.successor)
    } else {
        o.successor
    }
}

fn sample(
    game: &impl Game,
    root: &Region,
    law: &Chance,
    side: usize,
    tickets: &[u64],
) -> Result<Sample> {
    if side > 1 || tickets.is_empty() || tickets.iter().any(|&t| t >= S) {
        return Err(Error::Invalid("tickets or side"));
    }
    let mut order: Vec<_> = (0..tickets.len()).collect();
    order.sort_unstable_by_key(|&i| tickets[i]);
    let mut out = Sample {
        mass: 0,
        indices: vec![None; tickets.len()],
        states: BTreeMap::new(),
    };
    let mut next = 0;
    let mut start = 0;
    while start < law.total {
        let count = (law.total - start).min(512) as usize;
        let batch = game.materialize(root, &law.data, start, count)?;
        if batch.len() != count {
            return Err(Error::Corrupt("short sample batch"));
        }
        for (j, event) in batch.into_iter().enumerate() {
            let index = start + j as u64;
            let before = out.mass;
            out.mass = before
                .checked_add(event.probability_lower.ticks())
                .filter(|&m| m <= S)
                .ok_or(Error::Corrupt("excess mass"))?;
            let first = next;
            while next < order.len() && tickets[order[next]] < out.mass {
                out.indices[order[next]] = Some(index);
                next += 1;
            }
            if next != first {
                out.states
                    .insert(index, (before, corner(event, side), out.mass));
            }
        }
        start += count as u64;
    }
    Ok(out)
}

// A proposal can omit any of our choices. Every opposing reply stays in
// the matrix. Replay the resulting commitment against all columns in ticks.
fn mix(gains: &[u64], replies: usize) -> Result<Score> {
    let mut floor = gains
        .chunks_exact(replies)
        .map(|r| *r.iter().min().unwrap())
        .max()
        .unwrap();
    let rows = gains.len() / replies;
    if rows > 1 && (0..replies).all(|c| gains[c..].iter().step_by(replies).any(|&x| x > floor)) {
        let matrix: Vec<_> = gains.iter().map(|&v| v as f64 / S as f64).collect();
        if let Ok(sol) = solve_zero_sum_matrix(&matrix, rows, replies, &mut MatrixScratch::new()) {
            let weights: Vec<_> = sol
                .p1
                .iter()
                .map(|p| (p.clamp(0.0, 1.0) * (1u64 << 40) as f64).round() as u128)
                .collect();
            let total: u128 = weights.iter().sum();
            if total > 0 && weights.len() == rows {
                let security = (0..replies)
                    .map(|c| {
                        weights
                            .iter()
                            .enumerate()
                            .map(|(r, w)| w * u128::from(gains[r * replies + c]))
                            .sum::<u128>()
                            / total
                    })
                    .min()
                    .unwrap();
                floor = floor.max(security as u64);
            }
        }
    }
    Score::new(floor)
}

struct Search<'a, G> {
    game: &'a G,
    side: usize,
    spent: usize,
    balanced: bool,
}

impl<G: Game> Search<'_, G> {
    // Cost is bounded by the number of opened action pairs. Keep the gain
    // of each distinct successor independent of its probability and charge
    // each source cell only its own original mass.
    fn balanced(
        &mut self,
        region: &Region,
        actions: &[usize],
        replies: usize,
        depth: usize,
        limit: usize,
    ) -> Result<Score> {
        let mut gains = vec![0u128; actions.len() * replies];
        let mut pending = BTreeMap::<Vec<u8>, Vec<(usize, u64)>>::new();
        for (i, &act) in actions.iter().enumerate() {
            for reply in 0..replies {
                let cell = i * replies + reply;
                self.spent += 1;
                let (row, col) = if self.side == 0 {
                    (act, reply)
                } else {
                    (reply, act)
                };
                let law = self.game.open_cell(region, row, col)?;
                let events =
                    self.game
                        .materialize(region, &law.data, 0, law.total.min(16) as usize)?;
                let mut mass = 0u128;
                for event in events {
                    let p = event.probability_lower.ticks();
                    mass += u128::from(p);
                    if mass > u128::from(S) {
                        return Err(Error::Corrupt("subgame event mass"));
                    }
                    let child = corner(event, self.side);
                    if child.kind != RegionKind::Exact {
                        return Err(Error::Invalid("non-concrete state"));
                    }
                    if p != 0 {
                        pending.entry(child.canonical).or_default().push((cell, p));
                    }
                }
            }
        }
        let mut todo = vec![];
        for (key, sources) in pending {
            let child = Region::exact(key);
            match self.game.expand(&child)? {
                Expansion::Terminal(v) => {
                    let gain = if self.side == 0 {
                        v.ticks()
                    } else {
                        S - v.ticks()
                    };
                    for (cell, p) in sources {
                        gains[cell] += u128::from(p) * u128::from(gain);
                    }
                }
                Expansion::Sparse { n_rows, n_cols } if depth > 1 => {
                    let cost = [n_cols, n_rows][self.side].max(1);
                    todo.push((cost, child, sources));
                }
                Expansion::Sparse { .. } => {}
                _ => return Err(Error::Invalid("unsupported decision")),
            }
        }
        // First serve the replies with the smallest current guarantee
        // against our best pure candidate, preferring shared, cheap draws.
        let best: Vec<_> = (0..replies)
            .map(|c| *gains[c..].iter().step_by(replies).max().unwrap())
            .collect();
        todo.sort_by_cached_key(|(cost, _, sources)| {
            let floor = sources
                .iter()
                .map(|(cell, _)| best[cell % replies])
                .min()
                .unwrap();
            let benefit = sources.iter().map(|(_, p)| u128::from(*p)).sum::<u128>();
            (floor, std::cmp::Reverse(benefit / (*cost as u128)))
        });
        let mut remaining = todo.len();
        for (cost, child, sources) in todo {
            let budget = limit - self.spent;
            if budget == 0 {
                break;
            }
            let allowance = cost.max(budget / remaining);
            remaining -= 1;
            if cost > budget {
                continue;
            }
            let value = self
                .visit(&child, depth - 1, self.spent + allowance)?
                .ticks();
            for (cell, p) in sources {
                gains[cell] += u128::from(p) * u128::from(value);
            }
        }
        let ticks: Vec<_> = gains.into_iter().map(|x| (x >> 63) as u64).collect();
        mix(&ticks, replies)
    }

    fn visit(&mut self, region: &Region, depth: usize, limit: usize) -> Result<Score> {
        let dims = match self.game.expand(region)? {
            Expansion::Terminal(v) => {
                return if self.side == 0 {
                    Ok(v)
                } else {
                    Score::new(S - v.ticks())
                }
            }
            Expansion::Sparse { n_rows, n_cols } => [n_rows, n_cols],
            _ => return Err(Error::Invalid("unsupported decision")),
        };
        let replies = dims[1 - self.side];
        let available = limit.saturating_sub(self.spent);
        if depth == 0 || dims.contains(&0) || available < replies {
            return Ok(Score::ZERO);
        }
        let actions = self.game.action_order(region, self.side, dims[self.side])?;
        let count = actions.len().min(2).min(available / replies);
        if self.balanced {
            return self.balanced(region, &actions[..count], replies, depth, limit);
        }
        let mut gains = vec![0; count * replies];
        let mut remaining = count * replies;
        for (i, &act) in actions.iter().take(count).enumerate() {
            for reply in 0..replies {
                remaining -= 1;
                self.spent += 1;
                let (r, c) = if self.side == 0 {
                    (act, reply)
                } else {
                    (reply, act)
                };
                let law = self.game.open_cell(region, r, c)?;
                let events =
                    self.game
                        .materialize(region, &law.data, 0, law.total.min(16) as usize)?;
                let mut parts = Vec::with_capacity(events.len());
                for event in events {
                    let p = event.probability_lower;
                    let child = corner(event, self.side);
                    parts.push((p, child));
                }
                parts.sort_by_key(|(p, _)| std::cmp::Reverse(*p));
                let mut gain = 0u128;
                let mut mass = 0u128;
                for (p, child) in parts {
                    // Reserve one opening for each pending opponent response.
                    let value = self.visit(&child, depth - 1, limit - remaining)?;
                    gain += u128::from(p.ticks()) * u128::from(value.ticks());
                    mass += u128::from(p.ticks());
                    if mass > u128::from(S) {
                        return Err(Error::Corrupt("subgame event mass"));
                    }
                }
                gains[i * replies + reply] = (gain >> 63) as u64;
            }
        }
        mix(&gains, replies)
    }
}

fn guarantee(
    game: &impl Game,
    region: &Region,
    side: usize,
    budget: usize,
    balanced: bool,
) -> Result<(Score, usize)> {
    let mut search = Search {
        game,
        side,
        spent: 0,
        balanced,
    };
    let gain = search.visit(region, 4, budget)?;
    Ok((gain, search.spent))
}

fn parse(s: &str) -> Result<usize> {
    s.parse().map_err(|_| Error::Invalid("invalid integer"))
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [input, route, limit, mode] = &args[..] else {
        return Err(Error::Invalid(
            "INPUT [r,c,event,side:...]r,c,side LIMIT MODE",
        ));
    };
    let balanced = match mode.as_str() {
        "fair" => true,
        "sequential" => false,
        _ => return Err(Error::Invalid("expected fair or sequential")),
    };
    let budget = parse(limit)?;
    let path = Path::new(input);
    let context = decode_static_context(&fs::read(path.join("ctx.bin"))?)
        .map_err(|_| Error::Invalid("context ABI"))?;
    let game = NativeGame::new(context)?;
    let mut region = game.region(
        decode_persistent_state(&fs::read(path.join("state.bin"))?)
            .map_err(|_| Error::Invalid("state ABI"))?,
    )?;
    let mut parts = route.split(':');
    let last = parts.next_back().ok_or(Error::Invalid("path"))?;
    let coords = |s: &str| s.split(',').map(parse).collect::<Result<Vec<_>>>();
    for part in parts {
        let [r, c, i, side] = coords(part)?
            .as_slice()
            .try_into()
            .map_err(|_| Error::Invalid("path step"))?;
        let law = game.open_cell(&region, r, c)?;
        if side > 1 || i as u64 >= law.total {
            return Err(Error::Invalid("path event"));
        }
        let event = game
            .materialize(&region, &law.data, i as u64, 1)?
            .pop()
            .ok_or(Error::Invalid("missing event"))?;
        region = corner(event, side);
    }
    let [r, c, side] = coords(last)?
        .as_slice()
        .try_into()
        .map_err(|_| Error::Invalid("final cell"))?;
    let law = game.open_cell(&region, r, c)?;
    let mut bytes = vec![];
    std::io::stdin().take(8193).read_to_end(&mut bytes)?;
    if bytes.is_empty() || !bytes.len().is_multiple_of(8) || budget > 8192 {
        return Err(Error::Invalid("input length or budget"));
    }
    let tickets: Vec<_> = bytes
        .chunks_exact(8)
        .map(|b| u64::from_le_bytes(b.try_into().unwrap()) >> 1)
        .collect();
    let draws = sample(&game, &region, &law, side, &tickets)?;
    let mut work = 0;
    let mut lines = String::new();
    for (index, (start, state, end)) in draws.states {
        let (m, n) = match game.expand(&state)? {
            Expansion::Sparse { n_rows, n_cols } => (n_rows, n_cols),
            Expansion::Terminal(_) => (0, 0),
            _ => return Err(Error::Invalid("unsupported decision")),
        };
        let (gain, spent) = guarantee(&game, &state, side, budget, balanced)?;
        work += spent;
        lines.push_str(&format!("{index} {start} {end} {m} {n} {}\n", gain.ticks()));
    }
    println!(
        "{} {} {} {work}",
        law.total,
        draws.mass,
        draws.indices.iter().flatten().count()
    );
    print!("{lines}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Uneven;
    impl Game for Uneven {
        fn expand(&self, _: &Region) -> Result<Expansion> {
            unreachable!()
        }

        fn materialize(
            &self,
            _: &Region,
            _: &[u8],
            start: u64,
            count: usize,
        ) -> Result<Vec<Outcome>> {
            Ok((start..start + count as u64)
                .map(|i| Outcome {
                    probability_lower: match i {
                        0 => Score::new(S / 4).unwrap(),
                        1024 => Score::new(S / 2).unwrap(),
                        _ => Score::ZERO,
                    },
                    successor: Region::exact([1]),
                    upper_successor: Some(Region::exact([2])),
                })
                .collect())
        }
    }

    #[test]
    fn tickets_use_absolute_mass_past_an_empty_batch_and_keep_duplicates_and_gaps() -> Result<()> {
        let law = Chance {
            total: 1025,
            rows: vec![0],
            cols: vec![0],
            data: vec![],
        };
        let tickets = [S / 4, 0, S - 1, S / 4, S / 4 - 1, 3 * (S / 4)];
        let draws = sample(&Uneven, &Region::exact([]), &law, 1, &tickets)?;
        assert_eq!(draws.mass, 3 * (S / 4));
        assert_eq!(
            draws.indices,
            [Some(1024), Some(0), None, Some(1024), Some(0), None]
        );
        assert_eq!(draws.states.len(), 2);
        assert_eq!(draws.states[&1024].1.canonical, [2]);
        Ok(())
    }

    // Each side has two actions. The diagonal wins and the off-diagonal loses.
    // Selecting after seeing the opposing action would incorrectly score one.
    struct Matching;

    impl Game for Matching {
        fn expand(&self, r: &Region) -> Result<Expansion> {
            Ok(match r.canonical[0] {
                1 => Expansion::Terminal(Score::ONE),
                2 => Expansion::Terminal(Score::ZERO),
                _ => Expansion::Sparse {
                    n_rows: 2,
                    n_cols: 2,
                },
            })
        }

        fn open_cell(&self, _: &Region, r: usize, c: usize) -> Result<Chance> {
            Ok(Chance {
                rows: vec![r],
                cols: vec![c],
                total: 1,
                data: vec![if r == c { 1 } else { 2 }],
            })
        }

        fn materialize(&self, _: &Region, data: &[u8], _: u64, _: usize) -> Result<Vec<Outcome>> {
            Ok(vec![Outcome {
                probability_lower: Score::ONE,
                successor: Region::exact(data),
                upper_successor: None,
            }])
        }
    }

    #[test]
    fn sampled_subgame_checks_every_reply_before_choosing_a_guarantee() -> Result<()> {
        let root = Region::exact([0]);
        for side in 0..=1 {
            for balanced in [true, false] {
                assert_eq!(
                    guarantee(&Matching, &root, side, 1, balanced)?.0,
                    Score::ZERO
                );
                assert_eq!(
                    guarantee(&Matching, &root, side, 4, balanced)?.0.ticks(),
                    S / 2
                );
            }
        }
        Ok(())
    }

    // Both replies lead to separate forced wins. At the second decision
    // either of two actions works, so one opening in each continuation is enough.
    #[test]
    fn all_replies_can_receive_a_continuation_within_four_openings() -> Result<()> {
        struct Fork;
        impl Game for Fork {
            fn expand(&self, region: &Region) -> Result<Expansion> {
                Ok(match region.canonical[0] {
                    0 => Expansion::Sparse {
                        n_rows: 1,
                        n_cols: 2,
                    },
                    1 | 2 => Expansion::Sparse {
                        n_rows: 2,
                        n_cols: 1,
                    },
                    3 => Expansion::Terminal(Score::ONE),
                    _ => unreachable!(),
                })
            }
            fn open_cell(&self, region: &Region, r: usize, c: usize) -> Result<Chance> {
                let next = if region.canonical[0] == 0 {
                    1 + c as u8
                } else {
                    3
                };
                Ok(Chance {
                    rows: vec![r],
                    cols: vec![c],
                    data: vec![next],
                    total: 1,
                })
            }
            fn materialize(
                &self,
                region: &Region,
                data: &[u8],
                start: u64,
                count: usize,
            ) -> Result<Vec<Outcome>> {
                Matching.materialize(region, data, start, count)
            }
        }
        let root = Region::exact([0]);
        assert_eq!(guarantee(&Fork, &root, 0, 3, true)?.0, Score::ZERO);
        assert_eq!(guarantee(&Fork, &root, 0, 4, true)?, (Score::ONE, 4));
        Ok(())
    }
}
