//! Dirty summaries leave the LRU in sorted WAL runs. A miss consults
//! newest runs first, then the compact page file. A run footer is itself
//! a CRC-protected page, so no in-memory directory grows with spill count.
use super::*;

const RUN: u32 = 13;
pub(super) const P: u64 = PAGE as u64;

struct Run {
    start: u64,
    end: u64,
    first: u64,
    last: u64,
}

impl Run {
    fn read(wal: &mut Stream, tail: u64) -> Result<Self> {
        let end = tail.checked_sub(P).ok_or(Error::Corrupt("WAL footer"))?;
        let mut buf = [0; PAGE];
        wal.read(end, &mut buf)?;
        let mut d = Decoder::checked(&buf)?;
        let tag = d.tag()?;
        let start = d.u64()?;
        let first = d.u64()?;
        let last = d.u64()?;
        if tag != RUN || start >= end || !start.is_multiple_of(P) || first == 0 || last < first {
            return Err(Error::Corrupt("WAL run"));
        }
        Ok(Self {
            start,
            end,
            first,
            last,
        })
    }

    fn lower_bound(&self, wal: &mut Stream, id: u64) -> Result<u64> {
        if id <= self.first {
            return Ok(self.start);
        }
        let (mut lo, mut hi) = (self.start, self.end);
        let mut page = [0; PAGE];
        while lo < hi {
            let mid = lo + ((hi - lo) / P / 2) * P;
            wal.read(mid, &mut page)?;
            if NodeSummary::decode(&page)?.id.0 < id {
                lo = mid + P;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }
}

impl Store {
    pub fn save(&mut self, s: NodeSummary) -> Result<()> {
        self.cache_summary(s, true)
    }

    pub(super) fn cache_summary(&mut self, s: NodeSummary, dirty: bool) -> Result<()> {
        if !self.summaries.contains(s.id)
            && self.summaries.full()
            && self
                .summaries
                .oldest()
                .next()
                .is_some_and(|(_, (_, dirty))| *dirty)
        {
            self.flush_dirty((self.summaries.capacity() / 8).max(1))?;
        }
        let already = self
            .summaries
            .peek_mut(s.id)
            .is_some_and(|(_, dirty)| *dirty);
        if dirty && !already {
            self.dirty += 1;
        }
        self.summaries.insert(s.id, (s, dirty || already), 0);
        Ok(())
    }

    pub(super) fn flush_dirty(&mut self, limit: usize) -> Result<()> {
        if self.dirty == 0 {
            return Ok(());
        }
        let mut ids = Vec::with_capacity(limit.min(self.dirty));
        ids.extend(
            self.summaries
                .oldest()
                .take(limit)
                .filter_map(|&(id, (_, dirty))| dirty.then_some(id)),
        );
        if ids.is_empty() {
            return Ok(());
        }
        ids.sort_unstable();
        let mut footer = Encoder::frame(RUN);
        footer.u64(self.head.wal);
        footer.u64(ids[0].0);
        footer.u64(ids.last().unwrap().0);
        for id in ids {
            let (s, dirty) = self.summaries.peek_mut(id).unwrap();
            self.wal
                .append(self.head.wal, &s.encode(), &mut self.written)?;
            self.head.wal += P;
            *dirty = false;
            self.dirty -= 1;
        }
        self.wal
            .append(self.head.wal, &footer.page(), &mut self.written)?;
        self.head.wal += P;
        Ok(())
    }

    pub(super) fn load_summary(&mut self, id: NodeId) -> Result<NodeSummary> {
        let mut page = [0; PAGE];
        let mut end = self.head.wal;
        while end != 0 {
            let run = Run::read(&mut self.wal, end)?;
            end = run.start;
            if id.0 < run.first || id.0 > run.last {
                continue;
            }
            let at = run.lower_bound(&mut self.wal, id.0)?;
            if at < run.end {
                self.wal.read(at, &mut page)?;
                let s = NodeSummary::decode(&page)?;
                if s.id == id {
                    return Ok(s);
                }
            }
        }
        if let Some(slot) = self.rollback {
            let f = self.undo[slot].as_mut().unwrap();
            let (mut lo, mut hi) = (1, f.metadata()?.len() / P);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                read_at(f, mid * P, &mut page)?;
                let s = NodeSummary::decode(&page)?;
                if s.id == id {
                    return Ok(s);
                }
                if s.id < id {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
        }
        read_at(&mut self.pages, (id.0 - 1) * P, &mut page)?;
        let s = NodeSummary::decode(&page)?;
        if s.id != id {
            return Err(Error::Corrupt("misplaced node"));
        }
        Ok(s)
    }
}

// Merge all overlapping runs within a bounded range of NodeIds. An empty
// page starts with zero, a valid page with 'V'. Visit each final image
// exactly once, concatenating adjacent pages for a single output write.
pub(super) fn merged(
    wal: &mut Stream,
    head: Head,
    through: u64,
    window: usize,
    mut emit: impl FnMut(u64, &mut [u8]) -> Result<()>,
) -> Result<()> {
    if head.wal == 0 || through == 0 {
        return Ok(());
    }
    let mut pages = vec![0u8; window];
    let mut input = vec![0u8; window];
    let mut base = 1;
    while base <= through {
        let stop = (base + window as u64 / P).min(through + 1);
        let mut next = u64::MAX;
        pages.fill(0);
        let mut tail = head.wal;
        while tail != 0 {
            let run = Run::read(wal, tail)?;
            tail = run.start;
            if run.last > head.nodes {
                return Err(Error::Corrupt("WAL node range"));
            }
            if run.last < base {
                continue;
            }
            if run.first >= stop {
                next = next.min(run.first);
                continue;
            }
            let start = run.lower_bound(wal, base)?;
            let len = (run.end - start).min(window as u64) as usize;
            wal.read(start, &mut input[..len])?;
            for page in input[..len].chunks_exact(PAGE) {
                let id = NodeSummary::decode(page)?.id.0;
                if id < base || id > run.last {
                    return Err(Error::Corrupt("WAL run order"));
                }
                if id >= stop {
                    next = next.min(id);
                    break;
                }
                let pos = (id - base) as usize * PAGE;
                if pages[pos] == 0 {
                    pages[pos..pos + PAGE].copy_from_slice(page);
                }
            }
            if run.last >= stop && start + (len as u64) < run.end {
                next = next.min(stop);
            }
        }
        let mut at = 0;
        while at < window {
            if pages[at] == 0 {
                at += PAGE;
                continue;
            }
            let begin = at;
            while at < window && pages[at] != 0 {
                at += PAGE;
            }
            emit((base - 1) * P + begin as u64, &mut pages[begin..at])?;
        }
        base = next;
    }
    Ok(())
}
