//! Only a synced WAL fence permits in-place summary updates. Keep that
//! fence through page sync and both compact manifest writes. The previous
//! checkpoint's changed pages also survive one generation, for rollback
//! when a committed segment or schedule tail is subsequently lost.
use super::pending::{merged, P};
use super::*;

const SUMMARY: u32 = 1;
const LEGACY: u32 = 2;
const COMPACT: u32 = 12;
const FENCE: u32 = 14;

impl NodeSummary {
    pub(super) fn encode(self) -> Vec<u8> {
        let mut e = Encoder::frame(SUMMARY);
        e.u64(self.id.0);
        e.reference(self.state);
        e.reference(self.model);
        e.reference(self.parents);
        e.u64(self.proof.0);
        e.bounds(self.bounds);
        e.u32(self.queued as u32);
        // Reserved zero padding in Phase 1A summaries.
        e.u32(self.n_rows);
        e.u32(self.n_cols);
        // Legacy zero/one mean neither/both directions exhausted.
        e.u32(match self.spent {
            [false, false] => 0,
            [true, true] => 1,
            [true, false] => 2,
            [false, true] => 3,
        });
        e.u32(self.origin);
        e.u64(self.visits);
        // Reserved zero padding in earlier pages means check on first use.
        e.u32(self.security_checked as u32);
        e.page()
    }

    pub(super) fn decode(page: &[u8]) -> Result<Self> {
        let mut d = Decoder::checked(page)?;
        if d.tag()? != SUMMARY {
            return Err(Error::Corrupt("summary"));
        }
        Ok(Self {
            id: NodeId(d.u64()?),
            state: d.reference()?,
            model: d.reference()?,
            parents: d.reference()?,
            proof: ProofId(d.u64()?),
            bounds: d.bounds()?,
            queued: d.u32()? != 0,
            n_rows: d.u32()?,
            n_cols: d.u32()?,
            spent: match d.u32()? {
                0 => [false; 2],
                1 => [true; 2],
                2 => [true, false],
                3 => [false, true],
                _ => return Err(Error::Corrupt("spent directions")),
            },
            origin: d.u32()?,
            visits: d.u64()?,
            security_checked: match d.u32()? {
                0 => false,
                1 => true,
                _ => return Err(Error::Corrupt("security marker")),
            },
        })
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Head {
    pub(super) slot: Option<usize>,
    pub epoch: u64,
    pub wal: u64,
    pub ends: [u64; 2],
    pub index: u64,
    pub runs: u64,
    pub front: u64,
    pub back: u64,
    pub nodes: u64,
    pub cells: u64,
    pub generation: Generation,
    schedule_at: u64,
    pub(super) schedule_end: u64,
    written: u64,
}

impl Head {
    // A nonzero format byte distinguishes block stores from every
    // earlier plain-stream manifest and WAL fence.
    fn encode(self, tag: u32) -> Vec<u8> {
        let mut e = Encoder::frame(tag | self.slot.map_or(0, |i| (i as u32 + 1) << 24));
        for field in [
            self.epoch,
            self.wal,
            self.ends[0],
            self.ends[1],
            self.index,
            self.runs,
            self.front,
            self.back,
            self.nodes,
            self.cells,
            self.generation.0,
            self.schedule_at,
            self.schedule_end,
            self.written,
        ] {
            e.u64(field);
        }
        e.page()
    }

    fn decode(page: &[u8], tag: u32) -> Result<Self> {
        let mut d = Decoder::checked(page)?;
        let kind = d.tag()?;
        let slot = match kind >> 24 {
            0 => None,
            n @ 1..=3 if tag != LEGACY => Some(n as usize - 1),
            _ => return Err(Error::Corrupt("segment version")),
        };
        if kind & 0xffffff != tag {
            return Err(Error::Corrupt("commit"));
        }
        Ok(Self {
            slot,
            epoch: d.u64()?,
            wal: d.u64()?,
            ends: [d.u64()?, d.u64()?],
            index: d.u64()?,
            runs: d.u64()?,
            front: d.u64()?,
            back: d.u64()?,
            nodes: d.u64()?,
            cells: d.u64()?,
            generation: Generation(d.u64()?),
            schedule_at: d.u64()?,
            schedule_end: d.u64()?,
            written: d.u64()?,
        })
    }
}

impl Store {
    // Keep scheduling snapshots out of the immutable fact/proof streams:
    // adding checkpoints must never renumber witnesses or change tie breaks.
    pub fn stage_schedule(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.len() > MAX_RECORD {
            return Err(Error::Invalid("schedule size"));
        }
        let f = self
            .schedule
            .as_mut()
            .ok_or(Error::Invalid("read-only schedule"))?;
        let at = self.head.schedule_end;
        write_at(f, at, bytes)?;
        self.written += bytes.len() as u64;
        f.sync_all()?;
        self.head.schedule_at = at;
        self.head.schedule_end = at + bytes.len() as u64;
        Ok(())
    }

    pub fn schedule_bytes(&mut self) -> Result<Vec<u8>> {
        let len = self
            .head
            .schedule_end
            .checked_sub(self.head.schedule_at)
            .filter(|&n| n <= MAX_RECORD as u64)
            .ok_or(Error::Corrupt("schedule extent"))?;
        let mut data = vec![0; len as usize];
        if len > 0 {
            read_at(
                self.schedule
                    .as_mut()
                    .ok_or(Error::Corrupt("missing schedule"))?,
                self.head.schedule_at,
                &mut data,
            )?;
        }
        Ok(data)
    }

    pub(in crate::solver::persistent) fn flush_streams(&mut self) -> Result<()> {
        self.spill()?;
        self.queue.sync(&mut self.written)?;
        self.index.sync(&mut self.written)?;
        let next = self
            .committed
            .slot
            .filter(|_| self.committed.ends != self.head.ends)
            .map(|slot| (slot + 1) % 3);
        for stream in &mut self.segments {
            stream.sync(next, &mut self.written)?;
        }
        self.head.slot = next.or(self.committed.slot);
        self.flush_dirty(self.summaries.capacity())?;
        self.wal.sync(&mut self.written)?;
        Ok(())
    }

    pub(in crate::solver::persistent) fn seal(&mut self) -> Result<()> {
        self.flush_streams()?;
        self.head.epoch += 1;
        let slot = self.head.epoch as usize % 2;
        let old = self.committed;
        let undo = self.undo[slot].as_ref().unwrap().try_clone()?;
        let mut undo = Stream::new(undo, self.wal.capacity())?;
        undo.reset(0)?;
        undo.append(0, &old.encode(COMPACT), &mut self.written)?;
        // New nodes need no before-image. On rollback their page suffix
        // is simply outside the previous node count.
        merged(
            &mut self.wal,
            self.head,
            old.nodes,
            self.window,
            |at, buf| {
                read_at(&mut self.pages, at, buf)?;
                undo.append(undo.len(), buf, &mut self.written)
            },
        )?;
        undo.sync(&mut self.written)?;
        self.undo_bytes[slot] = undo.len();
        self.directory.sync_all()?;
        self.head.written = self.written + P;
        self.wal
            .append(self.head.wal, &self.head.encode(FENCE), &mut self.written)?;
        self.wal.sync(&mut self.written)
    }

    pub(in crate::solver::persistent) fn apply_pages(&mut self) -> Result<()> {
        merged(
            &mut self.wal,
            self.head,
            self.head.nodes,
            self.window,
            |at, buf| {
                write_at(&mut self.pages, at, buf)?;
                self.written += buf.len() as u64;
                Ok(())
            },
        )?;
        self.pages.sync_all()?;
        self.head.wal = 0;
        Ok(())
    }

    pub(in crate::solver::persistent) fn publish(&mut self) -> Result<()> {
        self.mirror(self.head.epoch as usize % 2)
    }

    fn mirror(&mut self, first: usize) -> Result<()> {
        // Once the log is gone either slot must independently recover
        // the current page image, even if its peer is torn.
        self.head.written = self.written + 2 * P;
        let page = self.head.encode(COMPACT);
        for i in [first, 1 - first] {
            write_at(&mut self.manifests[i], 0, &page)?;
            self.written += P;
            self.manifests[i].sync_all()?;
        }
        self.committed = self.head;
        Ok(())
    }

    fn reset_wal(&mut self) -> Result<()> {
        if self.wal.len() != 0 {
            self.wal.reset(0)?;
            self.wal.file.sync_all()?;
        }
        Ok(())
    }

    pub fn checkpoint(&mut self) -> Result<()> {
        self.seal()?;
        self.apply_pages()?;
        self.publish()?;
        self.reset_wal()
    }

    fn fits(&mut self, h: Head, schedule: u64) -> Result<bool> {
        Ok(h.schedule_at <= h.schedule_end
            && h.schedule_end <= schedule
            && self.segments[0].fits(h.ends[0], h.slot)?
            && self.segments[1].fits(h.ends[1], h.slot)?
            && h.index <= self.index.len()
            && h.front <= h.back
            && h.back <= self.queue.len())
    }

    fn restore_previous(&mut self, schedule: u64, read_only: bool) -> Result<()> {
        let slot = self.head.epoch as usize % 2;
        let mut page = [0; PAGE];
        let undo = self.undo[slot]
            .as_mut()
            .ok_or(Error::Corrupt("missing rollback pages"))?;
        read_at(undo, 0, &mut page)?;
        let old = Head::decode(&page, COMPACT)?;
        if old.epoch + 1 != self.head.epoch || old.epoch == 0 || !self.fits(old, schedule)? {
            return Err(Error::Corrupt("no complete checkpoint"));
        }
        self.head = old;
        if read_only {
            self.rollback = Some(slot);
            return Ok(());
        }
        let undo = self.undo[slot].as_mut().unwrap();
        let mut at = P;
        let mut chunk = Vec::with_capacity(self.window);
        let mut start = 0;
        while at < self.undo_bytes[slot] {
            read_at(undo, at, &mut page)?;
            let id = NodeSummary::decode(&page)?.id.0;
            if id == 0 || id > old.nodes {
                return Err(Error::Corrupt("rollback node"));
            }
            let offset = (id - 1) * P;
            if !chunk.is_empty()
                && (offset != start + chunk.len() as u64 || chunk.len() == self.window)
            {
                write_at(&mut self.pages, start, &chunk)?;
                self.written += chunk.len() as u64;
                chunk.clear();
            }
            if chunk.is_empty() {
                start = offset;
            }
            chunk.extend_from_slice(&page);
            at += P;
        }
        if !chunk.is_empty() {
            write_at(&mut self.pages, start, &chunk)?;
            self.written += chunk.len() as u64;
        }
        self.pages.set_len(old.nodes * P)?;
        self.pages.sync_all()?;
        Ok(())
    }

    // Older stores logged every after-image. Replay that format once
    // before publishing the first compact head, or into private scratch
    // for a read-only verifier.
    fn migrate(&mut self, mut old: Head, schedule: u64, read_only: bool) -> Result<()> {
        let mut at = old.wal;
        let mut page = [0; PAGE];
        while at + P <= self.wal.len() {
            self.wal.read(at, &mut page)?;
            at += P;
            if let Ok(h) = Head::decode(&page, LEGACY) {
                if h.wal == at && h.epoch > old.epoch && self.fits(h, schedule)? {
                    old = h;
                }
            }
        }
        if old.epoch == 0 {
            return Err(Error::Corrupt("missing legacy fence"));
        }
        if read_only {
            self.pages = scratch()?;
        }
        for offset in (0..old.wal - P).step_by(PAGE) {
            self.wal.read(offset, &mut page)?;
            match Decoder::checked(&page)?.tag()? {
                SUMMARY => {
                    let id = NodeSummary::decode(&page)?.id.0;
                    if id == 0 || id > old.nodes {
                        return Err(Error::Corrupt("legacy node"));
                    }
                    write_at(&mut self.pages, (id - 1) * P, &page)?;
                    self.written += P;
                }
                LEGACY => (),
                _ => return Err(Error::Corrupt("legacy WAL")),
            }
        }
        self.head = old;
        self.head.wal = 0;
        if !read_only {
            self.pages.set_len(old.nodes * P)?;
            self.pages.sync_all()?;
        }
        Ok(())
    }

    pub(super) fn recover(
        &mut self,
        path: &Path,
        read_only: bool,
        tail: usize,
        pool: usize,
    ) -> Result<()> {
        let size = |file: &Option<File>| -> Result<u64> {
            Ok(match file {
                Some(f) => f.metadata()?.len(),
                None => 0,
            })
        };
        self.undo_bytes = [size(&self.undo[0])?, size(&self.undo[1])?];
        let schedule = size(&self.schedule)?;
        let mut page = [0; PAGE];
        let mut legacy = Head::default();
        let mut initialized = false;
        let mut legacy_slot = 0;
        let mut slots = [0; 2];
        for (i, epoch) in slots.iter_mut().enumerate() {
            let slot = &mut self.manifests[i];
            if slot.metadata()?.len() < P {
                continue;
            }
            initialized = true;
            read_at(slot, 0, &mut page)?;
            if let Ok(h) = Head::decode(&page, COMPACT) {
                *epoch = h.epoch;
                if h.epoch > self.head.epoch {
                    self.head = h;
                }
            } else if let Ok(h) = Head::decode(&page, LEGACY) {
                if h.epoch > legacy.epoch
                    && h.wal >= P
                    && h.wal - P <= self.wal.len()
                    && self.fits(h, schedule)?
                {
                    legacy = h;
                    legacy_slot = i;
                }
            }
        }
        // No subsequent work can start until both manifests are synced
        // and the WAL reset. Thus only the last complete page can commit.
        let mut redo = false;
        let len = self.wal.len();
        if len >= P && len.is_multiple_of(P) {
            self.wal.read(len - P, &mut page)?;
            if let Ok(h) = Head::decode(&page, FENCE) {
                if h.wal == len - P && h.epoch > self.head.epoch {
                    self.head = h;
                    redo = true;
                }
            }
        }
        if self.head.epoch == 0 && !initialized && legacy.epoch == 0 {
            self.head.slot = Some(0);
        }
        if self.head.slot.is_some() {
            let proofs = if pool >= 4 * compress::BLOCK {
                (pool / 8).max(compress::BLOCK + 512)
            } else {
                pool / 2
            };
            for (i, name) in ["facts", "proofs"].into_iter().enumerate() {
                let cache = if i == 0 { pool - proofs } else { proofs };
                self.segments[i].enable(path, name, read_only, tail, cache)?;
            }
        }
        self.written = self.head.written;
        let mut publish = false;
        // Repair a damaged slot before touching the only valid copy.
        let mut first = usize::from(slots[0] == self.head.epoch);
        if self.head.epoch == 0 && (legacy.epoch > 0 || initialized) {
            self.migrate(legacy, schedule, read_only)?;
            first = 1 - legacy_slot;
            publish = true;
        } else if !self.fits(self.head, schedule)? {
            self.restore_previous(schedule, read_only)?;
            publish = true;
            redo = false;
        }
        for (file, end) in self.segments.iter_mut().zip(self.head.ends) {
            file.mount(end, self.head.slot, read_only)?;
        }
        if read_only {
            return Ok(());
        }
        if redo {
            self.apply_pages()?;
            publish = true;
        }
        if publish || slots.iter().any(|&epoch| epoch != self.head.epoch) {
            self.mirror(first)?;
        }
        self.reset_wal()?;
        self.committed = self.head;
        self.index.reset(self.head.index)?;
        self.queue.reset(self.head.back)?;
        if let Some(f) = &self.schedule {
            if schedule != self.head.schedule_end {
                f.set_len(self.head.schedule_end)?;
            }
        }
        Ok(())
    }
}
