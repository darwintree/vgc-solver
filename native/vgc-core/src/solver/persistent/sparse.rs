//! Sparse matrix revisions. A revision records its full strategy dimensions
//! and only opened groups. New batches prepend immutable links. Old proofs
//! retain their original list heads, aliases, and witness weights.
use super::{
    codec::*,
    store::{Store, BATCH, LEGACY_CURSOR, MODEL},
    *,
};
use rustc_hash::FxHashMap;
use std::collections::hash_map::Entry;

mod replay;

/// Adapter-owned immutable factorization. Coordinates outside the exact
/// equivalence rectangle keep their independent, initially unknown values.
pub struct Chance {
    pub rows: Vec<usize>,
    pub cols: Vec<usize>,
    pub total: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellInfo {
    pub id: CellId,
    pub materialized: u64,
    pub total: u64,
    pub mass: Score,
    /// Encoded cursor size, independent of whether the cache holds it.
    pub cursor_bytes: u32,
}

// Aliases need not generate the same enumeration order. Only the pair
// that opened a group can safely resume an already credited prefix.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CursorSource {
    Opening { key: u32, bytes: u32, checksum: u32 },
    // Old models sorted their aliases without retaining the original pair.
    // Honor their immutable ordering when widening a pre-existing group.
    Legacy(RecordRef),
}

impl CursorSource {
    fn encode(self, e: &mut Encoder) {
        match self {
            Self::Opening {
                key,
                bytes,
                checksum,
            } => {
                // One-based row-major key. A legacy facts reference always
                // starts with segment zero. The legal area fits in u32.
                e.u32(key + 1);
                e.u32(bytes);
                e.u32(checksum);
            }
            Self::Legacy(r) => e.reference(r),
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Result<Self> {
        let code = d.u32()?;
        Ok(if code == 0 {
            Self::Legacy(RecordRef {
                segment: 0,
                offset: d.u64()?,
                len: d.u32()?,
            })
        } else {
            Self::Opening {
                key: code - 1,
                bytes: d.u32()?,
                checksum: d.u32()?,
            }
        })
    }
}

// Summary pages have 128-byte offsets in a u64 address space, so a
// valid NodeId never uses bit 63. Exact entries retain the original
// (mass, child) layout. Only a split entry has a third u64.
const SPLIT: u64 = 1 << 63;

struct Group {
    id: CellId,
    coordinates: Vec<u32>,
    cursor: CursorSource,
    total: u64,
    done: u64,
    mass: Score,
    head: RecordRef,
}

impl Group {
    fn encode(&self, e: &mut Encoder) -> Result<()> {
        e.u64(self.id.0);
        self.cursor.encode(e);
        e.u64(self.total);
        e.u64(self.done);
        e.u64(self.mass.ticks());
        e.reference(self.head);
        e.count(self.coordinates.len())?;
        for &k in &self.coordinates {
            e.u32(k);
        }

        Ok(())
    }
    fn decode(d: &mut Decoder<'_>, area: u64) -> Result<Self> {
        let id = CellId(d.u64()?);
        let cursor = CursorSource::decode(d)?;
        let total = d.u64()?;
        let done = d.u64()?;
        let mass = d.score()?;
        let head = d.reference()?;
        let n = d.count(4)?;
        if n == 0 || done > total || id.0 == 0 {
            return Err(Error::Corrupt("cell revision"));
        }
        let mut coordinates = Vec::with_capacity(n);
        for _ in 0..n {
            let k = d.u32()?;
            if k as u64 >= area {
                return Err(Error::Corrupt("overlapping cell"));
            }
            coordinates.push(k);
        }
        if let CursorSource::Opening { key, .. } = cursor {
            if !coordinates.contains(&key) {
                return Err(Error::Corrupt("cursor opening coordinate"));
            }
        }
        Ok(Self {
            id,
            cursor,
            total,
            done,
            mass,
            head,
            coordinates,
        })
    }

    fn check_extension(&self, latest: &Self) -> Result<()> {
        if self.id != latest.id
            || self.coordinates != latest.coordinates
            || self.cursor != latest.cursor
            || self.total != latest.total
            || self.done > latest.done
            || self.mass > latest.mass
        {
            return Err(Error::Corrupt("delta group binding"));
        }
        Ok(())
    }

    fn cursor_data(
        &self,
        store: &mut Store,
        game: &impl Game,
        region: &Region,
        cols: usize,
    ) -> Result<Box<[u8]>> {
        if let Some(data) = store.take_cursor(self.id) {
            return Ok(data);
        }
        let (key, bytes, checksum) = match self.cursor {
            CursorSource::Opening {
                key,
                bytes,
                checksum,
            } => (key as usize, bytes, checksum),
            CursorSource::Legacy(r) => return store.payload(LEGACY_CURSOR, r),
        };
        let chance = game.open_cell(region, key / cols, key % cols)?;
        if chance.total != self.total {
            return Err(Error::Invalid("rebuilt cursor outcome count"));
        }
        if chance.data.len() != bytes as usize || crc(&chance.data) != checksum {
            return Err(Error::Invalid("rebuilt cursor contents"));
        }
        Ok(chance.data.into_boxed_slice())
    }

    fn scan(
        &self,
        store: &mut Store,
        mut child: impl FnMut(&mut Store, NodeId, Score, [bool; 2], u64) -> Result<Interval>,
    ) -> Result<Interval> {
        let mut head = self.head;
        let mut end = self.done;
        let mut gains = arithmetic::CellGains::default();
        while head.len != 0 {
            let data = store.payload(BATCH, head)?;
            let mut d = Decoder(&data);
            let id = d.u64()?;
            let prev = d.reference()?;
            let start = d.u64()?;
            let n = d.count(16)?;
            if id != self.id.0
                || n == 0
                || start.checked_add(n as u64) != Some(end)
                || (prev.len != 0 && prev.offset >= head.offset)
            {
                return Err(Error::Corrupt("batch chain"));
            }
            for index in start..end {
                let p = d.score()?;
                let word = d.u64()?;
                let lower = NodeId(word & !SPLIT);
                let bounds = if word & SPLIT == 0 {
                    child(store, lower, p, [true, true], index)?
                } else {
                    let upper = NodeId(d.u64()?);
                    if upper == lower || upper.0 >= SPLIT {
                        return Err(Error::Corrupt("corner pair"));
                    }
                    // Dependency order is immutable, including on replay.
                    let lo = child(store, lower, p, [true, false], index)?;
                    let hi = child(store, upper, p, [false, true], index)?;
                    Interval::new(lo.lower, hi.upper)?
                };
                gains.add(p, bounds)?;
            }
            d.end()?;
            head = prev;
            end = start;
        }
        if end != 0 || gains.mass != self.mass.ticks() {
            return Err(Error::Corrupt("batch coverage"));
        }
        gains.bounds()
    }
    fn info(&self) -> CellInfo {
        CellInfo {
            id: self.id,
            materialized: self.done,
            total: self.total,
            mass: self.mass,
            cursor_bytes: match self.cursor {
                CursorSource::Opening { bytes, .. } => bytes,
                CursorSource::Legacy(r) => r.len,
            },
        }
    }
}

// Only the ID and initialization status need to stay in the root view.
pub(super) type Candidate = (NodeId, bool);

pub(super) struct Selection<'a> {
    pub keys: &'a [u32],
    pub bounds: Interval,
    pub more: bool,
    pub best: [Option<Candidate>; 2],
    pub overdue: [Option<Candidate>; 3],
    pub blocked: [bool; 2],
    pub multiple: [bool; 3],
    pub split: bool,
}

// MODEL kinds 0 and 1 belong to terminal and dense game expansions.
const LEGACY_SNAPSHOT: u32 = 2;
const DELTA: u32 = 3;
const SNAPSHOT: u32 = 4;
const WEIGHTS_DELTA: u32 = 5;

enum Delta {
    Group(usize),
    Weights,
}

// Keep dimensions explicit so each historical witness independently
// binds the complete legal axes, including actions of weight zero.
fn encode_axis(e: &mut Encoder, weights: &[u64]) -> Result<()> {
    e.count(weights.len())?;
    if weights.iter().all(|&w| w == 1) {
        e.0.push(0);
        return Ok(());
    }
    let count = weights.iter().filter(|&&w| w != 0).count();
    if 4 + 12 * count < 8 * weights.len() {
        e.0.push(1);
        e.count(count)?;
        for (i, &weight) in weights.iter().enumerate() {
            if weight != 0 {
                e.count(i)?;
                e.u64(weight);
            }
        }
    } else {
        e.0.push(2);
        for &weight in weights {
            e.u64(weight);
        }
    }
    Ok(())
}

fn decode_axis(d: &mut Decoder<'_>, width: u32, kind: u32) -> Result<Vec<u64>> {
    if width == 0 || d.u32()? != width {
        return Err(Error::Corrupt("witness dimensions"));
    }
    let n = width as usize;
    let mode = if kind == LEGACY_SNAPSHOT { 2 } else { d.u8()? };
    match mode {
        0 => Ok(vec![1; n]),
        1 => {
            let count = d.count(12)?;
            if count == 0 || count > n {
                return Err(Error::Corrupt("sparse weight count"));
            }
            let mut weights = vec![0; n];
            let mut next = 0;
            for _ in 0..count {
                let i = d.u32()? as usize;
                let w = d.u64()?;
                if i < next || i >= n || w == 0 {
                    return Err(Error::Corrupt("sparse weight"));
                }
                weights[i] = w;
                next = i + 1;
            }
            Ok(weights)
        }
        2 => (0..n).map(|_| d.u64()).collect(),
        _ => Err(Error::Corrupt("weight mode")),
    }
}

pub(super) struct Revision {
    deltas: usize,
    owner: NodeId,
    rows: Vec<u64>,
    cols: Vec<u64>,
    groups: Vec<Group>,
    indices: FxHashMap<u32, usize>,
}

fn coordinate(rows: usize, cols: usize, r: usize, c: usize) -> Result<u32> {
    if r >= rows || c >= cols {
        return Err(Error::Invalid("cell coordinate"));
    }
    Ok((r * cols + c) as u32)
}

impl Revision {
    pub fn initialize(store: &mut Store, id: NodeId, rows: usize, cols: usize) -> Result<()> {
        if rows == 0
            || cols == 0
            || rows.checked_mul(cols).is_none_or(|n| n > u32::MAX as usize)
            || rows + cols > MAX_RECORD / 8
        {
            return Err(Error::Invalid("matrix dimensions"));
        }
        let mut rev = Self {
            deltas: 0,
            owner: id,
            rows: vec![1; rows],
            cols: vec![1; cols],
            groups: vec![],
            indices: FxHashMap::default(),
        };
        rev.save(store)?;
        if !store.directed {
            store.enqueue(id)?;
        }
        Ok(())
    }

    pub fn load(store: &mut Store, node: NodeSummary) -> Result<Self> {
        // Check dimensions before decoding any axis, even when the head
        // is a weights delta and the base snapshot has not been read yet.
        let rows = u64::from(node.n_rows);
        let cols = u64::from(node.n_cols);
        if rows + cols > (MAX_RECORD / 8) as u64 || rows * cols > u32::MAX as u64 {
            return Err(Error::Corrupt("sparse model binding"));
        }
        // Walk backwards from the precise head cited by a proof or live
        // summary. Axes and group indices are independent last-write wins.
        // Count every edit so restarting never changes compaction cadence.
        let mut weights = None;
        let mut head = node.model;
        let mut deltas = 0;
        let mut changes = FxHashMap::default();
        let mut rev = loop {
            let data = store.payload(MODEL, head)?;
            let mut d = Decoder(&data);
            let kind = d.u32()?;
            if d.u64()? != node.id.0 {
                return Err(Error::Corrupt("sparse model owner"));
            }
            if !matches!(kind, DELTA | WEIGHTS_DELTA) {
                break Self::snapshot(node, kind, d)?;
            }
            let prev = d.reference()?;
            if prev
                .offset
                .checked_add(prev.len as u64)
                .is_none_or(|end| end > head.offset)
                || prev.len == 0
            {
                return Err(Error::Corrupt("model delta chain"));
            }
            if kind == WEIGHTS_DELTA {
                let x = decode_axis(&mut d, node.n_rows, kind)?;
                let y = decode_axis(&mut d, node.n_cols, kind)?;
                arithmetic::total(&x)?;
                arithmetic::total(&y)?;
                weights.get_or_insert((x, y));
            } else {
                let idx = d.u32()? as usize;
                let group = Group::decode(&mut d, rows * cols)?;
                match changes.entry(idx) {
                    Entry::Occupied(entry) => group.check_extension(entry.get())?,
                    Entry::Vacant(entry) => {
                        entry.insert(group);
                    }
                }
            }
            d.end()?;
            deltas += 1;
            head = prev;
        };
        rev.deltas = deltas;
        if let Some((x, y)) = weights {
            rev.rows = x;
            rev.cols = y;
        }
        for (i, g) in rev.groups.iter_mut().enumerate() {
            if let Some(latest) = changes.remove(&i) {
                g.check_extension(&latest)?;
                *g = latest;
            }
        }
        while let Some(g) = changes.remove(&rev.groups.len()) {
            rev.push(g)?;
        }
        if !changes.is_empty() {
            return Err(Error::Corrupt("delta group index"));
        }
        Ok(rev)
    }

    fn snapshot(node: NodeSummary, kind: u32, mut d: Decoder<'_>) -> Result<Self> {
        if !matches!(kind, LEGACY_SNAPSHOT | SNAPSHOT) {
            return Err(Error::Corrupt("sparse model binding"));
        }
        let rows = decode_axis(&mut d, node.n_rows, kind)?;
        let cols = decode_axis(&mut d, node.n_cols, kind)?;
        let mut rev = Self {
            deltas: 0,
            owner: node.id,
            rows,
            cols,
            groups: Vec::new(),
            indices: FxHashMap::default(),
        };
        for _ in 0..d.count(68)? {
            let group = Group::decode(&mut d, u64::from(node.n_rows) * u64::from(node.n_cols))?;
            rev.push(group)?;
        }
        d.end()?;
        Ok(rev)
    }

    fn push(&mut self, g: Group) -> Result<()> {
        for &k in &g.coordinates {
            if self.indices.insert(k, self.groups.len()).is_some() {
                return Err(Error::Corrupt("overlapping cell"));
            }
        }
        self.groups.push(g);
        Ok(())
    }

    // The resident root is rarely reloaded and can be much wider. Amortize
    // its snapshots over more edits. Checkpoints never change the cadence.
    fn save_delta(&mut self, store: &mut Store, delta: Delta) -> Result<()> {
        let limit = if self.owner == PersistentGraph::ROOT {
            256
        } else {
            64
        };
        if self.deltas >= limit {
            return self.save(store);
        }
        let mut node = store.summary(self.owner)?;
        let mut e = Encoder::default();
        e.u32(match delta {
            Delta::Group(_) => DELTA,
            Delta::Weights => WEIGHTS_DELTA,
        });
        e.u64(self.owner.0);
        e.reference(node.model);
        match delta {
            Delta::Group(i) => {
                e.count(i)?;
                self.groups[i].encode(&mut e)?;
            }
            Delta::Weights => self.encode_weights(&mut e)?,
        }
        node.model = store.append(MODEL, &e.0)?;
        node.security_checked = false;
        store.save(node)?;
        self.deltas += 1;
        Ok(())
    }

    pub fn save_weights(&mut self, store: &mut Store) -> Result<()> {
        self.save_delta(store, Delta::Weights)
    }

    fn encode_weights(&self, e: &mut Encoder) -> Result<()> {
        encode_axis(e, &self.rows)?;
        encode_axis(e, &self.cols)
    }

    fn save(&mut self, store: &mut Store) -> Result<()> {
        let mut e = Encoder::default();
        e.u32(SNAPSHOT);
        e.u64(self.owner.0);
        self.encode_weights(&mut e)?;
        e.count(self.groups.len())?;
        for g in &self.groups {
            g.encode(&mut e)?;
        }
        let mut node = store.summary(self.owner)?;
        node.n_rows = self.rows.len() as u32;
        node.n_cols = self.cols.len() as u32;
        node.model = store.append(MODEL, &e.0)?;
        node.security_checked = false;
        store.save(node)?;
        self.deltas = 0;
        Ok(())
    }

    pub fn update(&mut self, rows: Vec<u64>, cols: Vec<u64>) -> Result<()> {
        if rows.len() != self.rows.len() || cols.len() != self.cols.len() {
            return Err(Error::Invalid("witness dimensions"));
        }
        arithmetic::total(&rows)?;
        arithmetic::total(&cols)?;
        self.rows = rows;
        self.cols = cols;
        Ok(())
    }

    fn find(&self, k: u32) -> Option<usize> {
        self.indices.get(&k).copied()
    }

    pub fn info(&self, r: usize, c: usize) -> Result<Option<CellInfo>> {
        let k = coordinate(self.rows.len(), self.cols.len(), r, c)?;
        Ok(self.find(k).map(|i| self.groups[i].info()))
    }

    // Inspection addresses the stored cursor, including zero-mass events.
    // Batch order, aliases and split corners must not renumber an event.
    pub fn event_corner(
        &self,
        store: &mut Store,
        r: usize,
        c: usize,
        event: u64,
        side: usize,
    ) -> Result<NodeId> {
        if side > 1 {
            return Err(Error::Invalid("path corner must be 0 or 1"));
        }
        let k = coordinate(self.rows.len(), self.cols.len(), r, c)?;
        let i = self.find(k).ok_or(Error::Invalid("unopened path cell"))?;
        let group = &self.groups[i];
        if event >= group.done {
            return Err(Error::Invalid("path event not materialized"));
        }
        let mut child = None;
        group.scan(store, |_, id, _, sides, index| {
            if index == event && sides[side] {
                child = Some(id);
            }
            Ok(Interval::UNKNOWN)
        })?;
        child.ok_or(Error::Corrupt("missing stored event corner"))
    }

    // Collect one corner per event in cursor order. Batch links
    // run backwards, so retain the absolute index even on resumed cells.
    pub fn corner_prefix(
        &self,
        store: &mut Store,
        r: usize,
        c: usize,
        side: usize,
        limit: usize,
    ) -> Result<Vec<NodeId>> {
        Ok(self
            .corner_events(store, r, c, side, limit)?
            .into_iter()
            .map(|(id, _)| id)
            .collect())
    }

    pub fn corner_events(
        &self,
        store: &mut Store,
        r: usize,
        c: usize,
        side: usize,
        limit: usize,
    ) -> Result<Vec<(NodeId, Score)>> {
        let mut events = self.stored_events(store, r, c, side, limit)?;
        events.retain(|&(_, p)| p != Score::ZERO);
        Ok(events)
    }

    // Absolute path indices count zero-mass events, too.
    pub fn stored_events(
        &self,
        store: &mut Store,
        r: usize,
        c: usize,
        side: usize,
        limit: usize,
    ) -> Result<Vec<(NodeId, Score)>> {
        if side > 1 {
            return Err(Error::Invalid("event corner must be 0 or 1"));
        }
        let k = coordinate(self.rows.len(), self.cols.len(), r, c)?;
        let i = self.find(k).ok_or(Error::Invalid("unopened event cell"))?;
        let mut children = vec![];
        self.groups[i].scan(store, |_, id, p, sides, index| {
            if sides[side] && index < limit as u64 {
                children.push((index, (id, p)));
            }
            Ok(Interval::UNKNOWN)
        })?;
        children.sort_unstable();
        Ok(children.into_iter().map(|(_, event)| event).collect())
    }

    pub fn weights(&self) -> (&[u64], &[u64]) {
        (&self.rows, &self.cols)
    }

    pub fn keys(&self) -> impl Iterator<Item = u32> + '_ {
        self.groups.iter().map(|g| g.coordinates[0])
    }

    pub fn inspect_group(
        &self,
        store: &mut Store,
        key: u32,
        allowed: impl Fn(NodeId) -> bool,
    ) -> Result<Selection<'_>> {
        let g = &self.groups[self
            .find(key)
            .ok_or(Error::Corrupt("root link coordinate"))?];
        let mut blocked = [false; 2];
        let mut first = [None; 3];
        let mut multiple = [false; 3];
        let mut split = false;
        let mut overdue = [None; 3];
        let mut least = [None; 3];
        let mut best = [None; 2];
        let mut priority = [None; 2];
        let bounds = g.scan(store, |store, id, p, mut sides, _| {
            split |= sides != [true; 2];
            let child = store.summary(id)?;
            let b = child.bounds;
            for (live, spent) in sides.iter_mut().zip(child.spent) {
                *live &= !spent;
            }
            if p > Score::ZERO && b.lower < b.upper && sides.contains(&true) && id != self.owner {
                for (i, live) in sides.into_iter().chain([true]).enumerate() {
                    if live {
                        multiple[i] |= *first[i].get_or_insert(id) != id;
                    }
                }
                if !allowed(id) {
                    for (flag, live) in blocked.iter_mut().zip(sides) {
                        *flag |= live;
                    }
                    return Ok(b);
                }
                let gain = (p.ticks() as u128) * (b.upper.ticks() - b.lower.ticks()) as u128;
                let rank = (
                    gain / (child.visits as u128 + 1),
                    child.model.len == 0,
                    std::cmp::Reverse(id),
                );
                let fair = (std::cmp::Reverse(child.visits), rank);
                // Directional probes use their own least-visited child.
                // Fair (index 2) ranges over the union of both endpoints.
                for (i, live) in sides.into_iter().chain([true]).enumerate() {
                    if live && least[i].is_none_or(|old| fair > old) {
                        least[i] = Some(fair);
                        overdue[i] = Some((id, child.model.len == 0));
                    }
                }
                for (i, live) in sides.into_iter().enumerate() {
                    if live && priority[i].is_none_or(|old| rank > old) {
                        priority[i] = Some(rank);
                        best[i] = Some((id, child.model.len == 0));
                    }
                }
            }
            Ok(b)
        })?;
        Ok(Selection {
            keys: &g.coordinates,
            more: g.done < g.total,
            bounds,
            best,
            overdue,
            blocked,
            multiple,
            split,
        })
    }

    pub fn group_count(&self) -> usize {
        self.groups.len()
    }
    pub fn next(&self) -> Option<(usize, usize)> {
        let cols = self.cols.len();
        let k = if let Some(g) = self.groups.iter().find(|g| g.done < g.total) {
            g.coordinates[0] as usize
        } else {
            (0..self.rows.len() * cols).find(|&k| !self.indices.contains_key(&(k as u32)))?
        };
        Some((k / cols, k % cols))
    }

    pub fn widen(
        &mut self,
        store: &mut Store,
        game: &impl Game,
        row: usize,
        col: usize,
        limit: usize,
    ) -> Result<CellInfo> {
        if limit == 0 {
            return Err(Error::Invalid("empty batch"));
        }
        let k = coordinate(self.rows.len(), self.cols.len(), row, col)?;
        let region = store.region(self.owner)?;
        let (idx, data) = if let Some(i) = self.find(k) {
            let g = &self.groups[i];
            if g.done == g.total {
                return Ok(g.info());
            }
            (i, g.cursor_data(store, game, &region, self.cols.len())?)
        } else {
            let chance = game.open_cell(&region, row, col)?;
            let mut coordinates = vec![k];
            for r in chance.rows {
                for &c in &chance.cols {
                    let other = coordinate(self.rows.len(), self.cols.len(), r, c)?;
                    if self.find(other).is_none() {
                        coordinates.push(other);
                    }
                }
            }
            coordinates.sort_unstable();
            coordinates.dedup();
            let cursor = CursorSource::Opening {
                key: k,
                bytes: chance
                    .data
                    .len()
                    .try_into()
                    .map_err(|_| Error::Invalid("cursor size"))?,
                checksum: crc(&chance.data),
            };
            self.push(Group {
                id: store.reserve_cells(1)?,
                coordinates,
                cursor,
                total: chance.total,
                done: 0,
                mass: Score::ZERO,
                head: RecordRef::default(),
            })?;
            (self.groups.len() - 1, chance.data.into_boxed_slice())
        };
        let g = &mut self.groups[idx];
        let count = (g.total - g.done).min(limit as u64) as usize;
        if count > 0 {
            let outcomes = game.materialize(&region, &data, g.done, count)?;
            if outcomes.len() != count {
                return Err(Error::Invalid("cursor batch size"));
            }
            let mut e = Encoder::default();
            e.u64(g.id.0);
            e.reference(g.head);
            e.u64(g.done);
            e.count(count)?;
            for out in outcomes {
                let p = out.probability_lower;
                g.mass = Score::new(
                    g.mass
                        .ticks()
                        .checked_add(p.ticks())
                        .ok_or(Error::Invalid("mass overflow"))?,
                )?;
                let lower = store.intern(&out.successor)?;
                let upper = match out.upper_successor {
                    Some(region) => store.intern(&region)?,
                    None => lower,
                };
                store.link(lower, self.owner, Some(g.coordinates[0]))?;
                e.u64(p.ticks());
                if lower == upper {
                    e.u64(lower.0);
                } else {
                    store.link(upper, self.owner, Some(g.coordinates[0]))?;
                    e.u64(lower.0 | SPLIT);
                    e.u64(upper.0);
                }
            }
            g.done += count as u64;
            g.head = store.append(BATCH, &e.0)?;
            if g.done < g.total {
                store.cache_cursor(g.id, data);
            }
        }
        let info = g.info();
        self.save_delta(store, Delta::Group(idx))?;
        if self.owner == PersistentGraph::ROOT {
            store.dirty_root.insert(self.groups[idx].coordinates[0]);
        }
        Ok(info)
    }

    // Missing coordinates add zero gain. A pure action's guarantee is zero
    // unless every opposing reply was covered. Only axis-sized scratch is
    // needed for the mixed and pure security checks.
    pub fn derive(
        &self,
        store: &mut Store,
        scope: evidence::Scope,
        mut child: impl FnMut(&mut Store, NodeId) -> Result<Interval>,
    ) -> Result<Interval> {
        let (x, y) = (
            arithmetic::total(&self.rows)?,
            arithmetic::total(&self.cols)?,
        );
        let mut row_gains = vec![Gains::default(); self.rows.len()];
        let mut col_gains = vec![Gains::default(); self.cols.len()];
        for group in &self.groups {
            // The union of the two supports needs every opposing reply.
            // A shared group is scanned once if any alias contributes.
            // Omitted coordinates never count toward a pure guarantee.
            if scope == evidence::Scope::Support
                && group.coordinates.iter().all(|&k| {
                    let k = k as usize;
                    self.rows[k / self.cols.len()] == 0 && self.cols[k % self.cols.len()] == 0
                })
            {
                continue;
            }
            let b = group.scan(store, |store, id, _, _, _| child(store, id))?;
            for &k in &group.coordinates {
                let (i, j) = (k as usize / self.cols.len(), k as usize % self.cols.len());
                let (lo, hi) = (b.lower.ticks(), S - b.upper.ticks());
                row_gains[i].add(lo, hi, self.cols[j]);
                col_gains[j].add(hi, lo, self.rows[i]);
            }
        }
        let lower = security(&row_gains, &col_gains, x);
        let upper = S - security(&col_gains, &row_gains, y);
        Interval::new(Score::new(lower)?, Score::new(upper)?)
    }
}

#[derive(Default, Clone)]
struct Gains {
    count: usize,
    pure: u64,
    mixed: u128,
}
impl Gains {
    fn add(&mut self, pure: u64, other: u64, weight: u64) {
        self.pure = if self.count == 0 {
            pure
        } else {
            self.pure.min(pure)
        };
        self.count += 1;
        self.mixed += other as u128 * weight as u128;
    }
}
fn security(own: &[Gains], opposing: &[Gains], total: u128) -> u64 {
    let pure = own
        .iter()
        .filter(|g| g.count == opposing.len())
        .map(|g| g.pure)
        .max()
        .unwrap_or(0);
    let mixed = opposing.iter().map(|g| g.mixed).min().unwrap_or(0) / total;
    pure.max(mixed as u64)
}
