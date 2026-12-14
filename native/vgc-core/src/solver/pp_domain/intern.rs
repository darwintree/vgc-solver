use super::{CanonicalPpDomain as Domain, PpDomainId as Id, PpVector};
use crate::state::{fx_hash, shard_for_hash};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Mutex, OnceLock,
};

type Page<T> = Box<[OnceLock<T>]>;
fn page<T>(n: usize) -> Page<T> {
    (0..n).map(|_| OnceLock::new()).collect()
}

#[derive(Debug)]
struct Entry {
    domain: Domain,
    prev: Id,
}

// Immutable chains of IDs form the reverse map. A bucket head is
// release-published only after the whole entry is initialized.
const BUCKETS: usize = 1 << 15;

/// The first 2^22 IDs need two lookups. Higher IDs add a sparse level
/// so the full u32 range remains available without a huge directory.
/// A published ID always names an initialized slot, even if another shard
/// is still constructing a numerically earlier entry.
#[derive(Debug)]
pub struct PpDomainInterner {
    pub(crate) memory: std::sync::Arc<crate::solver::memory_budget::MemoryBudget>,
    shards: [Mutex<()>; 16],
    heads: Box<[AtomicU32]>,
    pages: Page<Page<Entry>>,
    overflow: Page<Page<Page<Entry>>>,
    next: AtomicU32,
}

impl Default for PpDomainInterner {
    fn default() -> Self {
        Self {
            memory: Default::default(),
            shards: Default::default(),
            heads: (0..BUCKETS).map(|_| AtomicU32::new(0)).collect(),
            pages: page(1024),
            overflow: page(1024),
            next: AtomicU32::new(2),
        }
    }
}

impl PpDomainInterner {
    /// Count full allocated pages but only published domains (excluding both sentinels).
    pub(crate) fn storage(&self) -> (usize, usize) {
        let mut bytes = size_of_val(&*self.heads) + size_of_val(&*self.overflow);
        let mut domains = 0;
        for directory in
            std::iter::once(&self.pages).chain(self.overflow.iter().filter_map(OnceLock::get))
        {
            bytes += size_of_val(&**directory);
            for page in directory.iter().filter_map(OnceLock::get) {
                bytes += size_of_val(&**page);
                domains += page.iter().filter_map(OnceLock::get).count();
            }
        }
        (bytes, domains)
    }

    pub fn intern(&self, domain: Domain) -> Id {
        // Only zero-mask constraints remain. The bucket already checks these.
        if domain.val == [0; 24] {
            return Id::UNIVERSAL;
        }
        let hash = fx_hash(&domain);
        let bucket = shard_for_hash(hash, BUCKETS);
        let head = &self.heads[bucket];
        let lookup = |mut id: Id, stop: Id| {
            while id != stop {
                let entry = self.entry(id);
                if entry.domain == domain {
                    return Some(id);
                }
                id = entry.prev;
            }
            None
        };
        let seen = Id(head.load(Ordering::Acquire));
        if let Some(id) = lookup(seen, Id::SOURCE_ONLY) {
            return id;
        }
        let shard = &self.shards[bucket % self.shards.len()];
        let _guard = shard.lock().unwrap_or_else(|e| e.into_inner());
        // Another writer can have extended the chain while we waited.
        let prev = Id(head.load(Ordering::Relaxed));
        if let Some(id) = lookup(prev, seen) {
            return id;
        }
        // Ensure backing before claiming an ID. Refused optional pages
        // leave the endpoint valid only at its source and consume no IDs.
        let mut n = self.next.load(Ordering::Relaxed);
        loop {
            let Some(next) = n.checked_add(1) else {
                return Id::SOURCE_ONLY;
            };
            let Some(slots) = self.ensure_chunk(n as usize) else {
                return Id::SOURCE_ONLY;
            };
            match self
                .next
                .compare_exchange_weak(n, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => {
                    slots[n as usize & 4095]
                        .set(Entry { domain, prev })
                        .unwrap();
                    break;
                }
                Err(actual) => n = actual,
            }
        }
        head.store(n, Ordering::Release);
        Id(n)
    }

    fn ensure_page<'a, T>(&self, slot: &'a OnceLock<Page<T>>, n: usize) -> Option<&'a Page<T>> {
        if let Some(existing) = slot.get() {
            return Some(existing);
        }
        let bytes = n * size_of::<OnceLock<T>>();
        if !self.memory.admit_cache(bytes) {
            return slot.get();
        }
        if slot.set(page(n)).is_err() {
            // A concurrent first writer won the page.
            self.memory.resize(bytes, 0);
        }
        slot.get()
    }

    fn ensure_chunk(&self, n: usize) -> Option<&Page<Entry>> {
        let directory = if n < 1 << 22 {
            &self.pages
        } else {
            self.ensure_page(&self.overflow[n >> 22], 1024)?
        };
        self.ensure_page(&directory[(n >> 12) & 1023], 4096)
    }

    /// Sentinel IDs are handled by callers, never interpreted as vectors.
    #[inline]
    pub fn get(&self, id: Id) -> Domain {
        self.entry(id).domain
    }

    #[inline]
    fn chunk(&self, n: usize) -> &OnceLock<Page<Entry>> {
        if n < 1 << 22 {
            &self.pages[n >> 12]
        } else {
            &self.overflow[n >> 22].get().unwrap()[(n >> 12) & 1023]
        }
    }

    #[inline]
    fn entry(&self, id: Id) -> &Entry {
        let n = id.0 as usize;
        self.chunk(n).get().unwrap()[n & 4095].get().unwrap()
    }

    #[inline]
    pub fn matches(&self, id: Id, pp: &PpVector) -> bool {
        id == Id::UNIVERSAL || (id != Id::SOURCE_ONLY && self.get(id).matches(pp))
    }

    pub fn subsumes(&self, a: Id, b: Id) -> bool {
        a == b
            || a == Id::UNIVERSAL
            || b == Id::SOURCE_ONLY
            || (a != Id::SOURCE_ONLY && b != Id::UNIVERSAL && self.get(a).subsumes(&self.get(b)))
    }
}

#[test]
fn published_ids_span_the_direct_and_sparse_directories() {
    let pool = PpDomainInterner::default();
    pool.next.store((1 << 22) - 1, Ordering::Relaxed);
    let first = Domain::new(&[8; 24], [2; 24], 0, 1);
    let second = Domain::new(&[8; 24], [3; 24], 0, 1);
    let a = pool.intern(first);
    let b = pool.intern(second);
    assert_eq!(pool.get(a), first);
    assert_eq!(pool.get(b), second);
    assert_eq!(pool.intern(first), a);
    assert_eq!(pool.intern(second), b);
}

#[test]
fn insufficient_page_credit_keeps_proof_local_and_allows_retry() {
    let pool = PpDomainInterner::default();
    let domain = Domain::new(&[8; 24], [2; 24], 0, 1);
    let initial = pool.storage();
    pool.memory.set_cache_limit(4096);
    assert_eq!(pool.intern(domain), Id::SOURCE_ONLY);
    assert_eq!(pool.storage(), initial);
    assert_eq!(pool.memory.bytes(), 0);
    pool.memory.set_cache_limit(0);
    let id = pool.intern(domain);
    assert_eq!(pool.get(id), domain);
    let used = pool.memory.bytes();
    pool.memory.set_cache_limit(used);
    assert_eq!(pool.intern(domain), id);
    let other = Domain::new(&[8; 24], [3; 24], 0, 1);
    assert_eq!(pool.get(pool.intern(other)), other);
    assert_eq!(pool.memory.bytes(), used);
}
