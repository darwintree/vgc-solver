//! Each term is one base state with independent, conditional HP axes.
//! Mixed-radix indexing partitions expand_state_hp_dists without allocating
//! its Cartesian product. Absolute step and axis masses are never rescaled up.
use super::*;
use crate::engine::StepResult;
use crate::solver::arena::PROBABILITY_SUM_TOLERANCE;
use codec::{Decoder, Encoder};
use std::{borrow::Cow, collections::BTreeMap};

// Some effects split HP distributions before the end of the turn. Keep
// one ABI template per width and store sparse byte replacements for such
// siblings. Offsets always point directly to literals, never patch chains.
fn encode_term(e: &mut Encoder, templates: &mut BTreeMap<usize, u32>, bytes: &[u8]) -> Result<()> {
    if bytes.len() > 1 && bytes.len() <= u16::MAX as usize {
        if let Some(&offset) = templates.get(&bytes.len()) {
            let template = Decoder(&e.0[offset as usize..]).bytes()?;
            let mut changes = vec![];
            for (idx, (&a, &b)) in template.iter().zip(bytes).enumerate() {
                if a != b {
                    changes.extend((idx as u16).to_le_bytes());
                    changes.push(b);
                }
            }
            if changes.len() < bytes.len() {
                e.u32(offset);
                e.count(changes.len())?;
                e.0.extend(changes);
                return Ok(());
            }
        }
    }
    e.u32(0);
    templates.insert(
        bytes.len(),
        e.0.len()
            .try_into()
            .map_err(|_| Error::Invalid("cursor size"))?,
    );
    e.count(bytes.len())?;
    e.0.extend(bytes);
    Ok(())
}

fn decode_term<'a>(data: &'a [u8], offset: usize, bytes: &'a [u8]) -> Result<Cow<'a, [u8]>> {
    if offset == 0 {
        return Ok(Cow::Borrowed(bytes));
    }
    let template = data
        .get(offset..)
        .ok_or(Error::Corrupt("cursor template"))?;
    let mut state = Decoder(template).bytes()?.to_vec();
    if !bytes.len().is_multiple_of(3) {
        return Err(Error::Corrupt("cursor patch"));
    }
    for edit in bytes.chunks_exact(3) {
        let i = u16::from_le_bytes([edit[0], edit[1]]) as usize;
        *state
            .get_mut(i)
            .ok_or(Error::Corrupt("cursor patch index"))? = edit[2];
    }
    Ok(Cow::Owned(state))
}

fn scale(weights: impl Iterator<Item = f64>, unknown: f64) -> Result<f64> {
    if !(0.0..=1.0).contains(&unknown) {
        return Err(Error::Invalid("unknown mass"));
    }
    let mut sum = unknown;
    let mut upper = unknown;
    for p in weights {
        if !p.is_finite() || p < 0.0 {
            return Err(Error::Invalid("branch probability"));
        }
        sum += p;
        upper = (upper + p).next_up();
    }
    if (sum - 1.0).abs() > PROBABILITY_SUM_TOLERANCE {
        return Err(Error::Invalid("transition mass"));
    }
    Ok(upper.max(1.0))
}

fn weight(p: f64, denom: f64, single: bool) -> Result<Score> {
    if single && p == 1.0 {
        Ok(Score::ONE)
    } else {
        Score::from_f64_down(p / denom)
    }
}

#[derive(Clone, Copy)]
struct Bucket {
    min: u16,
    max: u16,
    mass: Score,
}

struct Axis {
    side: usize,
    index: usize,
    buckets: Vec<Bucket>,
}

// Unopened terms need only a width. Defer converting and sorting the
// bucket weights until a batch actually intersects this term.
fn width(st: &PersistentState, mask: u32) -> Result<u64> {
    let mut count = 1u64;
    for (side, team) in st.sides.iter().enumerate() {
        for (index, pk) in team.pokemon.iter().enumerate() {
            let Some(dist) = &pk.hp_dist else { continue };
            scale(dist.iter().map(|e| e.prob), 0.0)?;
            let n = if mask & folding::bit(side, index) == 0 {
                dist.len()
            } else {
                usize::from(dist.iter().any(|e| e.hp == 0))
                    + usize::from(dist.iter().any(|e| e.hp > 0))
            };
            count = count
                .checked_mul(n as u64)
                .ok_or(Error::Invalid("HP product"))?;
        }
    }
    Ok(count)
}

fn axes(st: &PersistentState, mask: u32) -> Result<(u64, Vec<Axis>)> {
    let mut count = 1u64;
    let mut axes = vec![];
    for (side, team) in st.sides.iter().enumerate() {
        for (index, pk) in team.pokemon.iter().enumerate() {
            let Some(dist) = &pk.hp_dist else { continue };
            let denom = scale(dist.iter().map(|e| e.prob), 0.0)?;
            let fold = mask & folding::bit(side, index) != 0;
            let mut buckets: Vec<Bucket> = Vec::with_capacity(if fold { 2 } else { dist.len() });
            for entry in dist.iter() {
                let hp = entry.hp;
                // Convert every conditional mass down before adding it.
                // A floating sum rounded just once could over-credit a box.
                let mass = weight(entry.prob, denom, dist.len() == 1)?;
                if fold {
                    if let Some(b) = buckets.iter_mut().find(|b| (b.min == 0) == (hp == 0)) {
                        b.min = b.min.min(hp);
                        b.max = b.max.max(hp);
                        b.mass = Score::new(
                            b.mass
                                .ticks()
                                .checked_add(mass.ticks())
                                .ok_or(Error::Invalid("HP mass"))?,
                        )?;
                        continue;
                    }
                }
                buckets.push(Bucket {
                    min: hp,
                    max: hp,
                    mass,
                });
            }
            buckets.sort_by_key(|b| std::cmp::Reverse(b.mass));
            count = count
                .checked_mul(buckets.len() as u64)
                .ok_or(Error::Invalid("HP product"))?;
            axes.push(Axis {
                side,
                index,
                buckets,
            });
        }
    }
    Ok((count, axes))
}

fn corner(
    game: &NativeGame,
    state: &PersistentState,
    axes: &[Axis],
    mut n: u64,
    mut mass: Score,
) -> Result<Outcome> {
    let mut lower = state.clone();
    let mut upper = None;
    for axis in axes.iter().rev() {
        let radix = axis.buckets.len() as u64;
        let b = axis.buckets[(n % radix) as usize];
        n /= radix;
        mass = mass.mul_down(b.mass);
        let (lo, hi) = if axis.side == 0 {
            (b.min, b.max)
        } else {
            (b.max, b.min)
        };
        let set = |st: &mut PersistentState, hp| {
            let p = &mut st.sides[axis.side].pokemon[axis.index];
            p.hp = hp;
            p.fainted = hp == 0;
        };
        if lo != hi || upper.is_some() {
            set(upper.get_or_insert_with(|| lower.clone()), hi);
        }
        set(&mut lower, lo);
    }
    Ok(Outcome {
        successor: game.region(lower)?,
        upper_successor: upper.map(|s| game.region(s)).transpose()?,
        probability_lower: mass,
    })
}

pub(super) fn build(
    game: &NativeGame,
    step: StepResult,
    scratch: &mut TurnScratch,
) -> Result<(u64, Vec<u8>)> {
    let ctx = &game.ctx;
    // Collect only factored leaves. A forced replacement can itself
    // produce a terminal, so order globally after following those edges.
    let mut terms = Vec::new();
    let mut stack = vec![(step, Score::ONE, 0)];
    while let Some((step, prior, depth)) = stack.pop() {
        let denom = scale(step.outcomes.iter().map(|o| o.prob), step.remaining_mass)?;
        let single = step.outcomes.len() == 1 && step.remaining_mass == 0.0;
        for o in step.outcomes {
            let mass = prior.mul_down(weight(o.prob, denom, single)?);
            if mass == Score::ZERO {
                continue;
            }
            let st = o.state;
            if matches!(st.phase, BattlePhase::Switch { .. }) {
                let rows = legal_side_actions(ctx, &st, 0);
                let cols = legal_side_actions(ctx, &st, 1);
                if let ([a], [b]) = (rows.as_slice(), cols.as_slice()) {
                    if depth == 32 {
                        return Err(Error::Invalid("forced switch cycle"));
                    }
                    let next = step_battle_dist(ctx, &st, a, b, scratch);
                    stack.push((next, mass, depth + 1));
                    continue;
                }
            }
            let (count, bytes, material, mask) = if let BattlePhase::Ended { winner } = st.phase {
                (1, vec![winner], None, 0)
            } else {
                let [ours, foes] = st.sides.each_ref().map(|side| {
                    side.pokemon
                        .iter()
                        .filter(|p| !p.fainted && p.hp > 0)
                        .count()
                });
                let mask = folding::mask(game, &st);
                (
                    width(&st, mask)?,
                    encode_persistent_state(&st),
                    Some((ours + foes, foes)),
                    mask,
                )
            };
            terms.push((material, mass, count, bytes, mask));
        }
    }
    // Stable ties keep native order. The score and HP axes were computed
    // in native order as well, so scheduling cannot change the normalizer.
    terms.sort_by_key(|(material, mass, ..)| (*material, std::cmp::Reverse(*mass)));
    let mut e = Encoder::default();
    let mut templates = BTreeMap::new();
    let mut total = 0u64;
    for (_, mass, count, bytes, mask) in terms {
        total = total
            .checked_add(count)
            .ok_or(Error::Invalid("cursor count"))?;
        e.u64(total);
        e.u64(mass.ticks());
        e.u32(mask);
        encode_term(&mut e, &mut templates, &bytes)?;
        if e.0.len() > codec::MAX_RECORD - 16 {
            return Err(Error::Invalid("oversized cursor"));
        }
    }
    Ok((total, e.0))
}

pub(super) fn materialize(
    game: &NativeGame,
    data: &[u8],
    start: u64,
    count: usize,
) -> Result<Vec<Outcome>> {
    let stop = start
        .checked_add(count as u64)
        .ok_or(Error::Invalid("cursor range"))?;
    let mut d = Decoder(data);
    let mut out = vec![];
    let mut base = 0;
    while base < stop {
        let end = d.u64()?;
        let mass = d.score()?;
        let mask = d.u32()?;
        let offset = d.u32()? as usize;
        let bytes = d.bytes()?;
        if end <= base {
            return Err(Error::Corrupt("cursor order"));
        }
        if end > start {
            let term = decode_term(data, offset, bytes)?;
            let bytes = term.as_ref();
            if let [winner] = bytes {
                if end != base + 1 {
                    return Err(Error::Corrupt("terminal count"));
                }
                let mut key = game.key.to_vec();
                key.push(*winner);
                out.push(Outcome {
                    successor: Region::exact(key),
                    upper_successor: None,
                    probability_lower: mass,
                });
            } else {
                let mut state =
                    decode_persistent_state(bytes).map_err(|_| Error::Corrupt("cursor state"))?;
                let (width, axes) = axes(&state, mask)?;
                if width != end - base {
                    return Err(Error::Corrupt("axis width"));
                }
                for axis in &axes {
                    state.sides[axis.side].pokemon[axis.index].hp_dist = None;
                }
                for index in start.max(base)..end.min(stop) {
                    out.push(corner(game, &state, &axes, index - base, mass)?);
                }
            }
        }
        base = end;
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
