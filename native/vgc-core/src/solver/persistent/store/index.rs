//! Each immutable run is sorted by (fingerprint, id), followed by a
//! checksummed count. Walk footers backwards so even the directory of runs
//! need not fit in memory.
use super::*;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

type Candidates = SmallVec<[NodeId; 1]>;
pub(super) struct Resident<K = u64> {
    buckets: FxHashMap<K, Candidates>,
    count: usize,
    limit: usize,
    pub(super) bytes: usize,
}

impl<K: std::hash::Hash + Eq> Resident<K> {
    pub(super) fn new(bytes: usize) -> Self {
        // Budget the spill sort buffer and worst-case out-of-line collision
        // lists (power-of-two growth), even when every key is unique.
        let scratch = size_of::<(u64, NodeId)>() + 2 * size_of::<NodeId>();
        let (limit, map) = cache::layout::<K, Candidates>(bytes, scratch);
        Self {
            buckets: FxHashMap::with_capacity_and_hasher(limit * 2, Default::default()),
            count: 0,
            limit,
            bytes: map + scratch * limit,
        }
    }
    pub(super) fn pending_bytes(&self) -> u64 {
        self.count as u64 * ENTRY + u64::from(self.count > 0) * FOOTER
    }

    fn candidate(&self, hash: &K, i: usize) -> Option<NodeId> {
        self.buckets.get(hash)?.get(i).copied()
    }

    pub(super) fn insert(&mut self, hash: K, id: NodeId) -> bool {
        self.buckets.entry(hash).or_default().push(id);
        self.count += 1;
        self.count >= self.limit
    }
}

const ENTRY: u64 = 20;
const FOOTER: u64 = 12;

impl Store {
    pub(super) fn spill(&mut self) -> Result<()> {
        if self.table.count == 0 {
            return Ok(());
        }
        let mut entries = Vec::with_capacity(self.table.count);
        for (hash, ids) in self.table.buckets.drain() {
            entries.extend(ids.into_iter().map(|id| (hash, id)));
        }
        entries.sort_unstable();
        for (hash, id) in entries {
            let mut e = Encoder::default();
            e.u64(hash);
            e.u64(id.0);
            self.index
                .append(self.head.index, &e.finish(), &mut self.written)?;
            self.head.index += ENTRY;
        }
        let mut e = Encoder::default();
        e.u64(self.table.count as u64);
        self.index
            .append(self.head.index, &e.finish(), &mut self.written)?;
        self.head.index += FOOTER;
        self.head.runs += 1;
        self.table.count = 0;
        Ok(())
    }

    fn entry(&mut self, offset: u64) -> Result<(u64, NodeId)> {
        let mut buf = [0; ENTRY as usize];
        self.index.read(offset, &mut buf)?;
        let mut d = Decoder::checked(&buf)?;
        Ok((d.u64()?, NodeId(d.u64()?)))
    }

    pub(super) fn lookup(&mut self, hash: u64, region: &Region) -> Result<Option<NodeId>> {
        let mut i = 0;
        while let Some(id) = self.table.candidate(&hash, i) {
            if self.region(id)? == *region {
                return Ok(Some(id));
            }
            i += 1;
        }
        let mut end = self.head.index;
        while end != 0 {
            let mut buf = [0; FOOTER as usize];
            end = end
                .checked_sub(FOOTER)
                .ok_or(Error::Corrupt("run footer"))?;
            self.index.read(end, &mut buf)?;
            let n = Decoder::checked(&buf)?.u64()?;
            if n == 0 || n > end / ENTRY {
                return Err(Error::Corrupt("run size"));
            }
            let start = end - n * ENTRY;
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if self.entry(start + mid * ENTRY)?.0 < hash {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            while lo < n {
                let (h, id) = self.entry(start + lo * ENTRY)?;
                if h != hash {
                    break;
                }
                if self.region(id)? == *region {
                    return Ok(Some(id));
                }
                lo += 1;
            }
            end = start;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COMPARISONS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Copy, Eq)]
    struct Key(u64);
    impl std::hash::Hash for Key {
        fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
            h.write_u64(self.0);
        }
    }
    impl PartialEq for Key {
        fn eq(&self, other: &Self) -> bool {
            COMPARISONS.fetch_add(1, Ordering::Relaxed);
            self.0 == other.0
        }
    }

    #[test]
    fn resident_cache_and_index_take_bounded_probes_per_lookup() {
        // Count key comparisons instead of setting a machine-dependent
        // timeout. Reverse order exercises arbitrary interior LRU hits.
        let mut lru = Lru::new(2 << 20, 0);
        let mut index = Resident::new(2 << 20);
        const N: u64 = 8192;
        for i in 0..N {
            lru.insert(Key(i), i, 0);
            assert!(!index.insert(Key(i), NodeId(i + 1)));
        }
        for i in (0..N).rev() {
            assert_eq!(lru.get(Key(i)), Some(i));
            assert_eq!(index.candidate(&Key(i), 0), Some(NodeId(i + 1)));
            assert_eq!(index.candidate(&Key(i + N), 0), None);
        }
        assert!(COMPARISONS.load(Ordering::Relaxed) < 16 * N as usize);
        index.insert(Key(4), NodeId(N + 1));
        assert_eq!(index.candidate(&Key(4), 1), Some(NodeId(N + 1)));
    }
}
