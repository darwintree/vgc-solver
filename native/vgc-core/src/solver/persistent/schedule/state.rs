//! Checkpoint metadata is a checksummed side stream referenced by the
//! same commit fence as the summaries, work queue and proof segments.
use super::*;
use crate::solver::persistent::codec::{Decoder, Encoder};

const LEGACY: u32 = 10;
const TRAILS: u32 = 11;
const SHARED: u32 = 12;
const LANES: u32 = 13;
const TAG: u32 = 14;

impl Scheduler {
    fn encode(&self, cache: [u64; 2]) -> Result<Vec<u8>> {
        let mut e = Encoder::frame(TAG);
        e.u64(self.target.ticks());
        e.u32(self.fixed as u32);
        e.u64(self.round);
        e.u64(self.max_depth);
        e.u64(self.backups);
        e.u64(self.elapsed_ms);
        e.u64(self.selections);
        e.u64(self.fair_turns);
        for v in self.charged.iter().chain(&cache) {
            e.u64(*v);
        }
        for d in self.debt {
            e.u64(d as u64);
        }
        for order in [&self.order, &self.replies] {
            e.count(order.len())?;
            for &i in order {
                e.count(i)?;
            }
        }
        for &w in &self.best {
            e.u64(w);
        }
        for row in &self.rows {
            for value in [row.units, row.parks, row.until, row.cold] {
                e.u64(value);
            }
        }
        e.count(self.accounts.len())?;
        let mut accounts: Vec<_> = self.accounts.iter().collect();
        accounts.sort_unstable_by_key(|(&k, _)| k);
        for (&k, a) in accounts {
            e.count(k)?;
            for n in [a.units, a.deep, a.last, a.cold, a.until, a.parks] {
                e.u64(n);
            }

            e.u64(a.probe);
            for n in a.by_class {
                e.u64(n);
            }
            e.bounds(a.seen);
            let lanes = [0, 1, 2, SHARED_LANE].map(|lane| self.trails.get(&(k, lane)));
            let mask = lanes
                .iter()
                .enumerate()
                .fold(0, |mask, (i, t)| mask | ((t.is_some() as u32) << i));
            e.u32(mask);
            for trail in lanes.into_iter().flatten() {
                e.u64(trail.horizon);
                e.u64(trail.raise_at);
                e.count(trail.frames().len())?;
                for &(id, fork) in trail.frames() {
                    e.u64(id.0);
                    e.u32(fork as u32);
                }
                for turns in [trail.active.as_slice(), trail.history.as_slice()] {
                    e.count(turns.len())?;
                    for turn in turns {
                        e.u64(turn.id.0);
                        e.u32(turn.group);
                        e.u64(turn.units);
                        e.u32(turn.rounds);
                    }
                }
                let mut deferred: Vec<_> = trail.deferred.iter().copied().collect();
                deferred.sort_unstable();
                e.count(deferred.len())?;
                for id in deferred {
                    e.u64(id.0);
                }
            }
        }
        Ok(e.finish())
    }

    pub(in crate::solver::persistent) fn restore(store: &mut Store) -> Result<Self> {
        let data = store.schedule_bytes()?;
        if data.is_empty() {
            return Ok(Self::default());
        }
        let mut d = Decoder::checked(&data)?;
        let tag = d.tag()?;
        if !matches!(tag, TAG | LANES | SHARED | TRAILS | LEGACY) {
            return Err(Error::Corrupt("schedule version"));
        }
        let mut state = Self {
            target: d.score()?,
            fixed: d.u32()? != 0,
            round: d.u64()?,
            max_depth: d.u64()?,
            backups: d.u64()?,
            elapsed_ms: d.u64()?,
            ..Self::default()
        };
        if tag >= SHARED {
            state.selections = d.u64()?;
            state.fair_turns = d.u64()?;
            if state.fair_turns > state.selections || state.selections > state.round {
                return Err(Error::Corrupt("fair selection counters"));
            }
        }
        for dst in state.charged.iter_mut().chain(&mut state.cache) {
            *dst = d.u64()?;
        }
        for debt in &mut state.debt {
            *debt = d.u64()? as i64;
        }
        for order in [&mut state.order, &mut state.replies] {
            let n = d.count(4)?;
            for _ in 0..n {
                order.push(d.u32()? as usize);
            }
            validate(order, n)?;
        }
        let root = store.summary(ROOT)?;
        if state.target == Score::ZERO
            || (!state.order.is_empty()
                && (state.order.len() != root.n_rows as usize
                    || state.replies.len() != root.n_cols as usize))
        {
            return Err(Error::Corrupt("schedule dimensions"));
        }
        for _ in &state.order {
            state.best.push(d.u64()?);
        }
        if !state.best.is_empty() {
            arithmetic::total(&state.best)?;
        }
        for _ in &state.order {
            state.rows.push(Hypothesis {
                units: d.u64()?,
                parks: d.u64()?,
                until: d.u64()?,
                cold: d.u64()?,
            });
        }
        for _ in 0..d.count(112)? {
            let k = d.u32()? as usize;
            let account = Account {
                units: d.u64()?,
                deep: d.u64()?,
                last: d.u64()?,
                cold: d.u64()?,
                until: d.u64()?,
                parks: d.u64()?,
                probe: {
                    // The original format retained only the tip and branch.
                    // Restart that descent at ROOT without guessing ancestors.
                    if tag == LEGACY {
                        if d.u64()? > store.nodes() {
                            return Err(Error::Corrupt("schedule focus"));
                        }
                        d.u64()?;
                        d.u64()?;
                    }
                    d.u64()?
                },
                by_class: [d.u64()?, d.u64()?, d.u64()?, d.u64()?],
                seen: d.bounds()?,
            };
            let mask = match tag {
                LEGACY => 0,
                TAG | LANES => d.u32()?,
                _ => 1 << SHARED_LANE,
            };
            if mask > 15 {
                return Err(Error::Corrupt("trail lanes"));
            }
            for lane in 0..=SHARED_LANE {
                if mask & (1 << lane) == 0 {
                    continue;
                }
                let mut trail = Trail::default();
                trail.horizon = d.u64()?;
                trail.raise_at = d.u64()?;
                let n = d.count(12)?;
                if trail.horizon < 3 || n as u64 >= trail.horizon {
                    return Err(Error::Corrupt("descent horizon"));
                }
                for _ in 0..n {
                    let id = NodeId(d.u64()?);
                    let fork = d.u32()?;
                    if id <= ROOT || id.0 > store.nodes() || !trail.allows(id) || fork > 1 {
                        return Err(Error::Corrupt("descent path"));
                    }
                    trail.push(id, fork != 0);
                }
                if tag >= TAG {
                    let mut frames = trail.frames().iter().map(|&(id, _)| id);
                    let mut active = Vec::new();
                    for _ in 0..d.count(24)? {
                        let turn = decode_turn(&mut d, store.nodes())?;
                        if !frames.any(|id| id == turn.id) {
                            return Err(Error::Corrupt("decision stack"));
                        }
                        active.push(turn);
                    }
                    trail.active = active;
                    let count = d.count(24)?;
                    if count > trail::HISTORY {
                        return Err(Error::Corrupt("decision history"));
                    }
                    for _ in 0..count {
                        trail.history.push(decode_turn(&mut d, store.nodes())?);
                    }
                }
                for _ in 0..d.count(8)? {
                    let id = NodeId(d.u64()?);
                    if id <= ROOT
                        || id.0 > store.nodes()
                        || !trail.allows(id)
                        || !trail.deferred.insert(id)
                    {
                        return Err(Error::Corrupt("deferred child"));
                    }
                }
                if tag < TAG {
                    // Old paths lack the selected internal actions.
                    // Re-enter from ROOT at the saved horizon.
                    trail.rewind();
                }
                state.trails.insert((k, lane), trail);
            }
            if k >= state.order.len() * state.replies.len()
                || state.accounts.insert(k, account).is_some()
            {
                return Err(Error::Corrupt("schedule account"));
            }
        }
        d.end()?;
        Ok(state)
    }

    pub(in crate::solver::persistent) fn save(&self, store: &mut Store) -> Result<()> {
        store.stage_schedule(&self.encode(self.counters(store))?)
    }
}

fn decode_turn(d: &mut Decoder<'_>, nodes: u64) -> Result<trail::Turn> {
    let id = NodeId(d.u64()?);
    if id <= ROOT || id.0 > nodes {
        return Err(Error::Corrupt("decision node"));
    }
    Ok(trail::Turn {
        id,
        group: d.u32()?,
        units: d.u64()?,
        rounds: d.u32()?,
    })
}
