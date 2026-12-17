//! Rebuild the cited prefix from its original action pair. The record
//! checksum alone cannot establish what event or probability it represents.
use super::*;

impl Revision {
    pub(in crate::solver::persistent) fn replay_transitions(
        &self,
        store: &mut Store,
        game: &dyn Game,
        region: &Region,
        scope: evidence::Scope,
    ) -> Result<()> {
        let n = self.cols.len();
        for g in &self.groups {
            if scope == evidence::Scope::Support
                && g.coordinates
                    .iter()
                    .all(|&k| self.rows[k as usize / n] == 0 && self.cols[k as usize % n] == 0)
            {
                continue;
            }
            let CursorSource::Opening { key, .. } = g.cursor else {
                return Err(Error::Invalid("missing opening coordinate"));
            };
            let chance = game.open_cell(region, key as usize / n, key as usize % n)?;
            if g.total != chance.total
                || g.coordinates.iter().any(|&k| {
                    k != key
                        && !(chance.rows.contains(&(k as usize / n))
                            && chance.cols.contains(&(k as usize % n)))
                })
            {
                return Err(Error::Corrupt("native action group"));
            }
            // Stored batches are newest first. Decode at most 32 events at a time.
            let mut window = Vec::new();
            let mut offset = None;
            g.scan(store, |store, id, p, sides, index| {
                let start = index / 32 * 32;
                if offset != Some(start) {
                    let count = (g.done - start).min(32) as usize;
                    window = game.materialize(region, &chance.data, start, count)?;
                    offset = Some(start);
                }
                let out = window
                    .get((index - start) as usize)
                    .ok_or(Error::Corrupt("native batch length"))?;
                let expected = match (sides, &out.upper_successor) {
                    ([true, true], None) | ([true, false], Some(_)) => &out.successor,
                    ([false, true], Some(upper)) => upper,
                    _ => return Err(Error::Corrupt("native corner selection")),
                };
                if p != out.probability_lower || store.region(id)? != *expected {
                    return Err(Error::Corrupt("native transition mismatch"));
                }
                Ok(Interval::UNKNOWN)
            })?;
        }
        Ok(())
    }
}
