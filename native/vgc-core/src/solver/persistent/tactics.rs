//! Small one-sided strategy trees inline in a proof. Commit to one action
//! before examining any reply. Missing events and truncated subtrees guarantee
//! zero gain. A later ordinary sparse publication can cite this as its prior.
use super::{
    codec::*,
    store::{Store, PROOF},
    *,
};

// Sparse dependency lengths are multiples of eight, with bit 0 reserved.
pub(super) const TREE: u64 = 2;
const DECISIONS: usize = 5;
const PREFIX: usize = 6;
pub(super) const REPLIES: usize = 12;

fn pair(side: usize, own: usize, reply: usize) -> (usize, usize) {
    if side == 0 {
        (own, reply)
    } else {
        (reply, own)
    }
}

fn terminal(side: usize, value: Score) -> Score {
    if side == 0 {
        value
    } else {
        Score::new(S - value.ticks()).unwrap()
    }
}

fn interval(side: usize, gain: Score) -> Result<Interval> {
    if side == 0 {
        Interval::new(gain, Score::ONE)
    } else {
        Interval::new(Score::ZERO, Score::new(S - gain.ticks())?)
    }
}

// Work limits only affect the search. The checker consumes the recorded
// tree, with separate bounds on total decisions and on path length.
const DEPTH: usize = 5;
const DEEP_DECISIONS: usize = 40;
const DEEP_PREFIX: usize = 34;

struct Builder<'a, G> {
    game: &'a G,
    side: usize,
    left: usize,
    trials: usize,
    deep: bool,
}

impl<G: Game> Builder<'_, G> {
    fn best(
        &mut self,
        region: &Region,
        dims: [usize; 2],
        depth: usize,
    ) -> Result<(Score, Encoder)> {
        let mut best = (Score::ZERO, Encoder::default());
        if depth == 0
            || self.left == 0
            || self.trials == 0
            || dims[1 - self.side] > REPLIES
            || dims.contains(&0)
        {
            return Ok(best);
        }
        let candidates = if self.deep && depth >= DEPTH - 1 {
            4
        } else {
            1
        };
        let order = self.game.action_order(region, self.side, dims[self.side])?;
        // Only the selected candidate is stored. Failed attempts consume
        // search time but do not take space away from the winning tree.
        let start = self.left;
        let mut remaining = start;
        for choice in order.into_iter().take(candidates) {
            if self.trials == 0 || best.0.ticks() >= S - S / 1024 {
                break;
            }
            self.trials -= 1;
            self.left = start - 1;
            let mut out = Encoder::default();
            out.count(dims[0])?;
            out.count(dims[1])?;
            out.count(choice)?;
            let mut floor = Score::ONE;
            for reply in 0..dims[1 - self.side] {
                // A single replacement after two KOs can enter either slot.
                let pending = dims[1 - self.side] - 1 - reply;
                let reserve = if dims[self.side] == 1 && dims[1 - self.side] == 2 && reply == 0 {
                    self.left / 2
                } else if self.deep {
                    // Protect may be last. Leave room for a continuation
                    // there even when an earlier attack has many damage rolls.
                    (2 * pending).min(self.left / 2)
                } else {
                    0
                };
                self.left -= reserve;
                let held_trials = reserve.min(self.trials / 2);
                self.trials -= held_trials;
                let (r, c) = pair(self.side, choice, reply);
                let law = self.game.open_cell(region, r, c)?;
                let prefix = if self.deep { DEEP_PREFIX } else { PREFIX };
                let n = law.total.min(prefix as u64) as usize;
                let events = self.game.materialize(region, &law.data, 0, n)?;
                if events.len() != n {
                    return Err(Error::Corrupt("short tactical prefix"));
                }
                let gain = self.reply(events, depth, floor, &mut out)?;
                self.left += reserve;
                self.trials += held_trials;
                floor = floor.min(gain);
                if floor <= best.0 {
                    break;
                }
            }
            if floor > best.0 {
                best = (floor, out);
                remaining = self.left;
            }
        }
        self.left = remaining;
        Ok(best)
    }

    fn reply(
        &mut self,
        events: Vec<Outcome>,
        depth: usize,
        floor: Score,
        out: &mut Encoder,
    ) -> Result<Score> {
        // The stored order can begin with a long tail of low-mass critical
        // hits. Spend the larger budget on likely outcomes first. Restore
        // the exact cursor order, including every gap, before publication.
        let mut order: Vec<_> = (0..events.len()).collect();
        if self.deep {
            order.sort_unstable_by_key(|&i| (std::cmp::Reverse(events[i].probability_lower), i));
        }
        let mut certificates: Vec<_> = (0..events.len()).map(|_| Encoder::default()).collect();
        let mut gain = 0u64;
        let mut count = 0;
        for i in order {
            if gain >= floor.ticks() {
                break;
            }
            let event = &events[i];
            let p = event.probability_lower;
            let child = if self.side == 1 {
                event.upper_successor.as_ref().unwrap_or(&event.successor)
            } else {
                &event.successor
            };
            let proof = &mut certificates[i].0;
            let min_mass = if self.deep { S / 2048 } else { S / 32 };
            let value = match self.game.expand(child)? {
                Expansion::Terminal(v) => {
                    proof.push(1);
                    proof.extend(v.ticks().to_le_bytes());
                    terminal(self.side, v)
                }
                Expansion::Sparse { n_rows, n_cols } if p.ticks() >= min_mass => {
                    let (v, tree) = self.best(child, [n_rows, n_cols], depth - 1)?;
                    if v > Score::ZERO {
                        proof.push(2);
                        proof.extend(tree.0);
                    }
                    v
                }
                _ => Score::ZERO,
            };
            if value > Score::ZERO {
                count = count.max(i + 1);
            }
            gain = gain
                .checked_add(p.mul_down(value).ticks())
                .ok_or(Error::Corrupt("tactical mass"))?;
        }
        out.count(count)?;
        for (event, proof) in events.iter().zip(certificates).take(count) {
            out.u64(event.probability_lower.ticks());
            if proof.0.is_empty() {
                out.0.push(0);
            } else {
                out.0.extend(proof.0);
            }
        }
        Score::new(gain)
    }
}

pub(super) fn try_publish(
    store: &mut Store,
    game: &impl Game,
    node: NodeSummary,
    side: usize,
) -> Result<bool> {
    if node.proof.0 != 0 {
        return Ok(false);
    }
    publish(store, game, node, side, false)
}

pub(super) fn deepen(
    store: &mut Store,
    game: &impl Game,
    node: NodeSummary,
    side: usize,
) -> Result<bool> {
    publish(store, game, node, side, true)
}

fn publish(
    store: &mut Store,
    game: &impl Game,
    mut node: NodeSummary,
    side: usize,
    deep: bool,
) -> Result<bool> {
    let dims = [node.n_rows as usize, node.n_cols as usize];
    if dims.contains(&0) || dims[1 - side] > REPLIES || node.bounds.lower == node.bounds.upper {
        return Ok(false);
    }
    let region = store.region(node.id)?;
    let mut builder = Builder {
        game,
        side,
        deep,
        left: if deep { DEEP_DECISIONS } else { DECISIONS },
        trials: if deep { 2 * DEEP_DECISIONS } else { DECISIONS },
    };
    let (gain, tree) = builder.best(&region, dims, DEPTH)?;
    let proved = interval(side, gain)?;
    let tighter = node.bounds.intersect(proved)?;
    if tighter == node.bounds {
        return Ok(false);
    }
    let mut e = Encoder::default();
    e.u64(node.id.0);
    e.u64(store.generation().0);
    e.u64(node.witness().unwrap().0);
    node.bounds = tighter;
    e.bounds(tighter);
    e.u64(if tighter == proved { 0 } else { node.proof.0 });
    e.u64(TREE);
    e.0.push(side as u8);
    e.0.extend(tree.0);
    node.proof = ProofId(store.append(PROOF, &e.0)?.offset + 1);
    store.save(node)?;
    store.wake(node.parents)?;
    Ok(true)
}

// Verification follows recorded choices, never the heuristic or its ranking.
// With the native game, reconstruct each chance prefix from the action pair.
fn check(
    d: &mut Decoder<'_>,
    side: usize,
    left: &mut usize,
    depth: usize,
    expected: Option<[usize; 2]>,
    native: Option<(&dyn Game, &Region)>,
) -> Result<Score> {
    let depth = depth
        .checked_sub(1)
        .ok_or(Error::Corrupt("tactical depth"))?;
    *left = left
        .checked_sub(1)
        .ok_or(Error::Corrupt("tactical depth"))?;
    let dims = [d.u32()? as usize, d.u32()? as usize];
    let action = d.u32()? as usize;
    if dims.contains(&0)
        || dims[1 - side] > REPLIES
        || action >= dims[side]
        || expected.is_some_and(|v| v != dims)
    {
        return Err(Error::Corrupt("tactical actions"));
    }
    if let Some((game, region)) = native {
        if !matches!(game.expand(region)?, Expansion::Sparse{n_rows,n_cols} if dims == [n_rows,n_cols])
        {
            return Err(Error::Corrupt("tactical model"));
        }
    }
    let mut floor = S;
    for j in 0..dims[1 - side] {
        let count = d.count(9)?;
        if count > DEEP_PREFIX {
            return Err(Error::Corrupt("tactical prefix"));
        }
        let outcomes = if let Some((game, region)) = native {
            let (r, c) = pair(side, action, j);
            let chance = game.open_cell(region, r, c)?;
            if count as u64 > chance.total {
                return Err(Error::Corrupt("tactical width"));
            }
            let values = game.materialize(region, &chance.data, 0, count)?;
            if values.len() != count {
                return Err(Error::Corrupt("tactical count"));
            }
            values
        } else {
            vec![]
        };
        let mut mass = 0;
        let mut sum = 0;
        let mut outcomes = outcomes.iter();
        for _ in 0..count {
            let p = d.score()?;
            if p.ticks() > S - mass {
                return Err(Error::Corrupt("tactical probability"));
            }
            mass += p.ticks();
            let next = if let Some((game, _)) = native {
                let o = outcomes
                    .next()
                    .ok_or(Error::Corrupt("missing tactical event"))?;
                if p != o.probability_lower {
                    return Err(Error::Corrupt("tactical probability"));
                }
                let upper = o.upper_successor.as_ref().unwrap_or(&o.successor);
                Some((game, if side == 0 { &o.successor } else { upper }))
            } else {
                None
            };
            let gain = match d.u8()? {
                0 => Score::ZERO,
                1 => {
                    let value = d.score()?;
                    if let Some((game, child)) = next {
                        if !matches!(game.expand(child)?, Expansion::Terminal(t) if t == value) {
                            return Err(Error::Corrupt("tactical payoff"));
                        }
                    }
                    terminal(side, value)
                }
                2 => check(d, side, left, depth, None, next)?,
                _ => return Err(Error::Corrupt("tactical tag")),
            };
            sum += p.mul_down(gain).ticks();
        }
        floor = floor.min(sum);
    }
    Score::new(floor)
}

pub(super) fn verify(
    mut d: Decoder<'_>,
    node: NodeSummary,
    native: Option<(&dyn Game, &Region)>,
) -> Result<Interval> {
    if d.u64()? != TREE {
        return Err(Error::Corrupt("tactical proof"));
    }
    let side = d.u8()? as usize;
    if side > 1 {
        return Err(Error::Corrupt("tactical side"));
    }
    let mut left = DEEP_DECISIONS;
    let gain = check(
        &mut d,
        side,
        &mut left,
        DEPTH,
        Some([node.n_rows as usize, node.n_cols as usize]),
        native,
    )?;
    d.end()?;
    interval(side, gain)
}

#[test]
fn high_mass_first_proof_replays_in_cursor_order_across_unproved_gaps() -> Result<()> {
    struct Rolls;
    impl Game for Rolls {
        fn expand(&self, region: &Region) -> Result<Expansion> {
            Ok(match region.canonical[0] {
                0 => Expansion::Sparse {
                    n_rows: 1,
                    n_cols: 2,
                },
                1 => Expansion::Terminal(Score::ratio_down(1, 2)?),
                2 => Expansion::Terminal(Score::ONE),
                _ => Expansion::Terminal(Score::ZERO),
            })
        }
        fn open_cell(&self, _: &Region, r: usize, c: usize) -> Result<Chance> {
            Ok(Chance {
                rows: vec![r],
                cols: vec![c],
                total: if c == 0 { 1 } else { 4 },
                data: vec![c as u8],
            })
        }
        fn materialize(
            &self,
            _: &Region,
            data: &[u8],
            from: u64,
            count: usize,
        ) -> Result<Vec<Outcome>> {
            let law: &[(u8, u64)] = if data[0] == 0 {
                &[(1, 16)]
            } else {
                &[(3, 1), (3, 2), (2, 11), (3, 2)]
            };
            law.iter()
                .skip(from as usize)
                .take(count)
                .map(|&(id, mass)| {
                    Ok(Outcome {
                        probability_lower: Score::ratio_down(mass, 16)?,
                        successor: Region::exact([id]),
                        upper_successor: None,
                    })
                })
                .collect()
        }
    }
    let root = Region::exact([0]);
    let mut builder = Builder {
        game: &Rolls,
        side: 0,
        left: 1,
        trials: 1,
        deep: true,
    };
    let (score, proof) = builder.best(&root, [1, 2], DEPTH)?;
    assert_eq!(score, Score::ratio_down(1, 2)?);
    let mut d = Decoder(&proof.0);
    let mut left = 1;
    assert_eq!(
        check(
            &mut d,
            0,
            &mut left,
            DEPTH,
            Some([1, 2]),
            Some((&Rolls, &root))
        )?,
        score
    );
    d.end()
}
