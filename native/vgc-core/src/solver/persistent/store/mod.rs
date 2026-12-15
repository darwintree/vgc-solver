mod blocks;
mod cache;
mod compress;
use blocks::Segment;
mod index;
mod journal;
mod pending;
mod state;
mod stream;
use stream::Stream;

use self::{cache::Lru, journal::Head};
use super::{codec::*, *};
use std::{
    fs::{self, File},
    path::Path,
};

pub(super) const STATE: u32 = 3;
pub(super) const MODEL: u32 = 4;
pub(super) const LINK: u32 = 5;
pub(super) const PROOF: u32 = 6;
// Read compatibility for groups created before cursor reconstruction.
pub(super) const LEGACY_CURSOR: u32 = 7;
pub(super) const BATCH: u32 = 8;
const TASK: u64 = 12;

#[derive(Clone, Copy)]
enum Change {
    Visit,
    Spent,
    Bounds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeSummary {
    pub id: NodeId,
    pub state: RecordRef,
    pub model: RecordRef,
    pub parents: RecordRef,
    pub proof: ProofId,
    pub bounds: Interval,
    pub queued: bool,
    pub n_rows: u32,
    pub n_cols: u32,
    // Scheduling only. A spent node has no fresh work, not necessarily an exact proof.
    pub spent: [bool; 2],
    pub origin: u32,
    pub visits: u64,
    /// Scheduling hint only. Cleared by model edits and child publications.
    pub security_checked: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct CacheStats {
    pub summary_bytes: usize,
    /// Cold frames and disposable chance cursors, including LRU metadata.
    pub payload_bytes: usize,
    pub index_bytes: usize,
    pub buffer_bytes: usize,
    pub disk_written_bytes: u64,
    pub summary_evictions: u64,
    pub payload_evictions: u64,
    pub summary_misses: u64,
    pub payload_misses: u64,
    pub disk_runs: u64,
}

pub(super) struct Store {
    directory: File,
    manifests: [File; 2],
    wal: Stream,
    undo: [Option<File>; 2],
    undo_bytes: [u64; 2],
    rollback: Option<usize>,
    committed: Head,
    written: u64,
    fixed_size: u64,
    window: usize,
    codec_scratch: usize,
    dirty: usize,
    pages: File,
    segments: [Segment; 2],
    queue: Stream,
    index: Stream,
    table: index::Resident,
    summaries: Lru<NodeId, (NodeSummary, bool)>,
    cold: Lru<RecordRef, Box<[u8]>>,
    cursors: Lru<CellId, Box<[u8]>>,
    head: Head,
    pub directed: bool,
    pub origin: u32,
    pub dirty_root: rustc_hash::FxHashSet<u32>,
    schedule: Option<File>,
}

/// Staged evidence and standalone audit files are private to this process.
/// Unlink the newly-created scratch file while its handle is live.
pub(super) fn scratch() -> Result<File> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = format!(
        "vgc-audit-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let path = std::env::temp_dir().join(name);
    let file = File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)?;
    fs::remove_file(path)?;
    Ok(file)
}

impl Store {
    pub fn open(path: &Path, bytes: usize) -> Result<Self> {
        Self::load(path, bytes, false)
    }

    pub fn snapshot(path: &Path, bytes: usize) -> Result<Self> {
        Self::load(path, bytes, true)
    }

    fn load(path: &Path, bytes: usize, read_only: bool) -> Result<Self> {
        if bytes < 1024 {
            return Err(Error::Invalid("cache budget"));
        }
        if !read_only {
            fs::create_dir_all(path)?;
        }
        let file = |name: &str| {
            File::options()
                .read(true)
                .write(!read_only)
                .create(!read_only)
                .truncate(false)
                .open(path.join(name))
        };
        let wal = file("wal")?;
        if read_only {
            wal.try_lock_shared().map_err(std::io::Error::from)?;
        } else {
            wal.try_lock().map_err(std::io::Error::from)?;
        }
        // Five append tails, one undo buffer, two page-merge windows and the dirty-key
        // sort scratch all come out of the supplied cache budget.
        let capacity = (bytes / 64).min(2 << 20);
        let window = (bytes / 32 / PAGE * PAGE).clamp(PAGE, 2 << 20);
        // Reserve both active tails and decoded-block pools up front.
        // Tiny caches use the staging slots for overflow, with small
        // locality windows instead of resident full blocks. Codec scratch lasts one call only.
        let tail = if bytes >= 1 << 20 {
            compress::BLOCK
        } else {
            bytes / 32
        };
        let pool = if bytes >= 1 << 20 {
            bytes / 4
        } else {
            bytes / 8
        };
        // Include transient codec input/output and hash storage for
        // CLI budgets. Sub-MiB test budgets cap retained cache only.
        let codec_scratch = if bytes >= 1 << 20 {
            3 * compress::BLOCK + 1024
        } else {
            0
        };
        let available = bytes - 6 * capacity - 2 * window - 2 * tail - pool - codec_scratch;
        let index = (available / 4).max(208);
        let summary = available / 2;
        let payload = available - summary - index;
        // Cursors compete only with cold frames. Inspection and proof
        // replay never materialize outcomes, so need no cursor pool.
        let cursor_budget = if read_only {
            0
        } else {
            (payload / 2).min(32 << 20)
        };
        let optional = |name: &str| -> Result<Option<File>> {
            if read_only && !path.join(name).exists() {
                Ok(None)
            } else {
                Ok(Some(file(name)?))
            }
        };
        let mut store = Self {
            directory: File::open(path)?,
            manifests: [file("manifest.0")?, file("manifest.1")?],
            wal: Stream::new(wal, capacity)?,
            undo: [optional("undo.0")?, optional("undo.1")?],
            undo_bytes: [0; 2],
            rollback: None,
            committed: Head::default(),
            written: 0,
            fixed_size: 0,
            window,
            codec_scratch,
            dirty: 0,
            pages: file("summary.pages")?,
            segments: [
                Segment::new(file("facts.seg")?, capacity)?,
                Segment::new(file("proofs.seg")?, capacity)?,
            ],
            queue: Stream::new(file("queue")?, capacity)?,
            index: Stream::new(file("index")?, capacity)?,
            table: index::Resident::new(index),
            summaries: Lru::new(summary, size_of::<NodeId>()),
            cold: Lru::new(payload - cursor_budget, 128),
            cursors: Lru::new(cursor_budget, 4096),
            head: Head::default(),
            directed: false,
            origin: 0,
            dirty_root: Default::default(),
            schedule: optional("schedule.seg")?,
        };
        if store.summaries.capacity() == 0 {
            return Err(Error::Invalid("summary cache budget"));
        }
        store.recover(path, read_only, tail, pool)?;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            if !meta.is_file() {
                continue;
            }
            match entry.file_name().to_str() {
                Some(
                    "facts.blocks" | "proofs.blocks" | "facts.tail.0" | "facts.tail.1"
                    | "facts.tail.2" | "proofs.tail.0" | "proofs.tail.1" | "proofs.tail.2",
                ) if store.head.slot.is_some() => (),
                Some(
                    "facts.seg" | "proofs.seg" | "queue" | "wal" | "index" | "summary.pages"
                    | "schedule.seg" | "undo.0" | "undo.1" | "manifest.0" | "manifest.1",
                ) => (),
                name => {
                    store.fixed_size += meta.len();
                    if name == Some("ctx.bin") && store.head.epoch == 0 {
                        store.written += meta.len();
                    }
                }
            }
        }
        Ok(store)
    }

    #[cfg(test)]
    pub fn logical(&mut self, i: usize) -> Result<Vec<u8>> {
        let mut bytes = vec![0; self.head.ends[i] as usize];
        self.segments[i].read(0, &mut bytes)?;
        Ok(bytes)
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            summary_bytes: self.summaries.used,
            payload_bytes: self.cold.used + self.cursors.used,
            index_bytes: self.table.bytes,
            buffer_bytes: self.segments.iter().map(Segment::memory).sum::<usize>()
                + self.codec_scratch
                + self.window * 2
                + 6 * self.wal.capacity()
                + self.summaries.capacity() * size_of::<NodeId>(),
            disk_written_bytes: self.written,
            summary_evictions: self.summaries.evictions,
            payload_evictions: self.cold.evictions + self.cursors.evictions,
            summary_misses: self.summaries.misses,
            payload_misses: self.cold.misses + self.cursors.misses,
            disk_runs: self.head.runs,
        }
    }

    // Include the unflushed tails and the eventual index and page extents
    // without walking the directory on every solver unit.
    pub fn disk_bytes(&self) -> u64 {
        self.fixed_size
            + 2 * PAGE as u64
            + self.undo_bytes.iter().sum::<u64>()
            + self
                .segments
                .iter()
                .map(|s| s.disk_bytes(self.head.ends != self.committed.ends))
                .sum::<u64>()
            + self.head.back
            + self.head.index
            + self.head.wal
            + self.head.schedule_end
            + self.head.nodes * PAGE as u64
            + self.table.pending_bytes()
    }

    pub fn generation(&self) -> Generation {
        self.head.generation
    }
    pub fn nodes(&self) -> u64 {
        self.head.nodes
    }

    pub fn summary(&mut self, id: NodeId) -> Result<NodeSummary> {
        if id.0 == 0 || id.0 > self.head.nodes {
            return Err(Error::Invalid("node id"));
        }
        if let Some((s, _)) = self.summaries.get(id) {
            return Ok(s);
        }
        let s = self.load_summary(id)?;
        self.cache_summary(s, false)?;
        Ok(s)
    }

    // Variable frames: magic/version, type, total length, payload, CRC32.
    pub fn append(&mut self, tag: u32, data: &[u8]) -> Result<RecordRef> {
        if data.len() > MAX_RECORD - 16 {
            return Err(Error::Invalid("record too large"));
        }
        let segment = usize::from(tag == PROOF);
        let offset = self.head.ends[segment];
        let len = (data.len() + 16) as u32;
        let mut e = Encoder::frame(tag);
        e.u32(len);
        e.0.extend(data);
        self.segments[segment].append(offset, &e.finish(), &mut self.written)?;
        self.head.ends[segment] += u64::from(len);
        Ok(RecordRef {
            segment: segment as u32,
            offset,
            len,
        })
    }

    pub fn payload(&mut self, tag: u32, r: RecordRef) -> Result<Box<[u8]>> {
        let segment = usize::from(tag == PROOF);
        if r.segment as usize != segment
            || !(16..=MAX_RECORD).contains(&(r.len as usize))
            || r.offset
                .checked_add(r.len as u64)
                .is_none_or(|end| end > self.head.ends[segment])
        {
            return Err(Error::Corrupt("record extent"));
        }
        let bytes = if let Some(hit) = self.cold.get(r) {
            hit
        } else {
            let mut buf = vec![0; r.len as usize].into_boxed_slice();
            self.segments[segment].read(r.offset, &mut buf)?;
            self.cold.insert(r, buf.clone(), buf.len());
            buf
        };
        let mut d = Decoder::checked(&bytes)?;
        if d.tag()? != tag || d.u32()? != r.len {
            return Err(Error::Corrupt("frame header"));
        }
        Ok(d.0.into())
    }

    // ProofId is the one-based offset in the proof stream. Zero is the
    // universal [0,S] axiom. Edges can only point to earlier frames.
    pub fn proof_bytes(&mut self, id: ProofId) -> Result<Box<[u8]>> {
        let r = self.reference_by_id(PROOF, id.0)?;
        self.payload(PROOF, r)
    }

    pub fn reference_by_id(&mut self, tag: u32, id: u64) -> Result<RecordRef> {
        let offset = id.checked_sub(1).ok_or(Error::Corrupt("record id"))?;
        let segment = usize::from(tag == PROOF);
        if self.head.ends[segment].saturating_sub(offset) < 16 {
            return Err(Error::Corrupt("record offset"));
        }
        let mut len = [0; 4];
        self.segments[segment].read(offset + 8, &mut len)?;
        Ok(RecordRef {
            segment: segment as u32,
            offset,
            len: u32::from_le_bytes(len),
        })
    }

    pub fn region(&mut self, id: NodeId) -> Result<Region> {
        let r = self.summary(id)?.state;
        let b = self.payload(STATE, r)?;
        state::decode(&b)
    }

    pub fn intern(&mut self, region: &Region) -> Result<NodeId> {
        if region.kind != RegionKind::Exact {
            return Err(Error::Invalid("unsupported region"));
        }
        let hash = region.fingerprint();
        if let Some(id) = self.lookup(hash, region)? {
            return Ok(id);
        }
        let data = state::encode(region)?;
        let state = self.append(STATE, &data)?;
        self.head.nodes += 1;
        let id = NodeId(self.head.nodes);
        self.save(NodeSummary {
            id,
            state,
            model: RecordRef::default(),
            parents: RecordRef::default(),
            proof: ProofId(0),
            bounds: Interval::UNKNOWN,
            queued: false,
            n_rows: 0,
            n_cols: 0,
            spent: [false; 2],
            origin: 0,
            visits: 0,
            security_checked: false,
        })?;
        if !self.directed {
            self.enqueue(id)?;
        }
        if self.table.insert(hash, id) {
            self.spill()?;
        }
        Ok(id)
    }

    pub fn take_cursor(&mut self, id: CellId) -> Option<Box<[u8]>> {
        self.cursors.take(id)
    }

    pub fn cache_cursor(&mut self, id: CellId, data: Box<[u8]>) {
        let bytes = data.len();
        self.cursors.insert(id, data, bytes);
    }

    pub fn reserve_cells(&mut self, n: usize) -> Result<CellId> {
        let old = self.head.cells;
        self.head.cells = old
            .checked_add(n as u64)
            .ok_or(Error::Invalid("cell count"))?;
        Ok(CellId(old + 1))
    }

    pub fn link(&mut self, child: NodeId, parent: NodeId, key: Option<u32>) -> Result<()> {
        let mut s = self.summary(child)?;
        // An exact interval cannot tighten again. The forward outcome
        // still cites this child and its proof, even without a wakeup.
        if s.bounds.lower == s.bounds.upper {
            return Ok(());
        }
        let mut e = Encoder::default();
        e.u64(parent.0);
        e.reference(s.parents);
        if parent == PersistentGraph::ROOT {
            if let Some(k) = key {
                e.u32(k);
            }
        }
        s.parents = self.append(LINK, &e.0)?;
        self.save(s)
    }

    pub fn wake(&mut self, link: RecordRef) -> Result<()> {
        self.notify(link, Change::Bounds)
    }

    pub fn wake_spent(&mut self, link: RecordRef) -> Result<()> {
        self.notify(link, Change::Spent)
    }

    pub fn visit(&mut self, mut child: NodeSummary) -> Result<()> {
        child.visits += 1;
        self.save(child)?;
        self.notify(child.parents, Change::Visit)
    }

    // A transposition can affect several root groups, even when its wake
    // is coalesced. Visits change the chance ranking without requiring backup.
    fn notify(&mut self, mut link: RecordRef, change: Change) -> Result<()> {
        while link.len != 0 {
            let data = self.payload(LINK, link)?;
            let mut d = Decoder(&data);
            let parent = NodeId(d.u64()?);
            if !matches!(change, Change::Visit) {
                self.queue_parent(parent, matches!(change, Change::Bounds))?;
            }
            let next = d.reference()?;
            if self.directed && parent == PersistentGraph::ROOT {
                // Older links did not record coordinates.
                self.dirty_root
                    .insert(if d.0.is_empty() { u32::MAX } else { d.u32()? });
            }
            d.end()?;
            if next.len != 0 && next.offset >= link.offset {
                return Err(Error::Corrupt("parent chain"));
            }
            link = next;
        }
        Ok(())
    }

    pub fn enqueue(&mut self, id: NodeId) -> Result<()> {
        self.queue_parent(id, false)
    }

    fn queue_parent(&mut self, id: NodeId, bounds_changed: bool) -> Result<()> {
        let mut s = self.summary(id)?;
        // Even a coalesced wake can carry fresh proof evidence.
        if s.queued && !(bounds_changed && s.security_checked) {
            return Ok(());
        }
        if bounds_changed {
            s.security_checked = false;
        }
        if !s.queued {
            let mut e = Encoder::default();
            e.u64(id.0);
            self.queue
                .append(self.head.back, &e.finish(), &mut self.written)?;
            self.head.back += TASK;
            s.queued = true;
            s.origin = self.origin;
        }
        self.save(s)
    }

    pub fn pending(&self) -> bool {
        self.head.front < self.head.back
    }
    pub fn groups(&self) -> u64 {
        self.head.cells
    }

    pub fn tick(&mut self) {
        self.head.generation.0 += 1;
    }

    pub fn pop(&mut self) -> Result<Option<NodeId>> {
        if self.head.front == self.head.back {
            return Ok(None);
        }
        let mut data = [0; TASK as usize];
        self.queue.read(self.head.front, &mut data)?;
        let id = NodeId(Decoder::checked(&data)?.u64()?);
        let mut s = self.summary(id)?;
        if !s.queued {
            return Err(Error::Corrupt("queue"));
        }
        s.queued = false;
        self.save(s)?;
        self.head.front += TASK;
        self.tick();
        Ok(Some(id))
    }
}
