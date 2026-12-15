use rustc_hash::FxHashMap;
use std::hash::Hash;

const NONE: usize = usize::MAX;

// Reserve power-of-two hash buckets, including control bytes and tail.
// Stay below half the usable capacity so tombstone reclamation can rehash
// in place under sustained eviction. Charge the slots before the first hit.
pub(super) fn layout<K, V>(limit: usize, per_entry: usize) -> (usize, usize) {
    let mut buckets = 4;
    let mut result = (0, 0);
    loop {
        let entries = buckets * 7 / 16;
        let bytes = 32 + buckets * (size_of::<(K, V)>() + 1);
        if bytes + entries * per_entry > limit {
            return result;
        }
        result = (entries, bytes);
        buckets *= 2;
    }
}

struct Slot<K, V> {
    entry: Option<(K, V)>,
    bytes: usize,
    prev: usize,
    next: usize,
}

/// Live slots form an intrusive list from oldest to newest. Vacant slots
/// reuse the same links, so moving or evicting one entry never shifts others.
pub(super) struct Lru<K, V> {
    index: FxHashMap<K, usize>,
    slots: Vec<Slot<K, V>>,
    oldest: usize,
    newest: usize,
    free: usize,
    limit: usize,
    payload_limit: usize,
    pub used: usize,
    pub evictions: u64,
    pub misses: u64,
}

impl<K: Copy + Eq + Hash, V: Clone> Lru<K, V> {
    pub fn new(limit: usize, typical_payload: usize) -> Self {
        let size = size_of::<Slot<K, V>>();
        let (n, map) = layout::<K, usize>(limit, size + typical_payload);
        Self {
            index: FxHashMap::with_capacity_and_hasher(2 * n, Default::default()),
            slots: Vec::with_capacity(n),
            oldest: NONE,
            newest: NONE,
            free: NONE,
            limit,
            payload_limit: limit - map - n * size,
            used: map + n * size,
            evictions: 0,
            misses: 0,
        }
    }
    pub fn capacity(&self) -> usize {
        self.slots.capacity()
    }
    pub fn full(&self) -> bool {
        self.index.len() == self.slots.capacity()
    }
    pub fn contains(&self, key: K) -> bool {
        self.index.contains_key(&key)
    }
    pub fn peek_mut(&mut self, key: K) -> Option<&mut V> {
        let &i = self.index.get(&key)?;
        Some(&mut self.slots[i].entry.as_mut()?.1)
    }
    pub fn oldest(&self) -> impl Iterator<Item = &(K, V)> {
        let mut i = self.oldest;
        std::iter::from_fn(move || {
            let slot = self.slots.get(i)?;
            i = slot.next;
            slot.entry.as_ref()
        })
    }
    fn unlink(&mut self, i: usize) {
        let (p, n) = (self.slots[i].prev, self.slots[i].next);
        if p == NONE {
            self.oldest = n;
        } else {
            self.slots[p].next = n;
        }
        if n == NONE {
            self.newest = p;
        } else {
            self.slots[n].prev = p;
        }
    }
    fn push(&mut self, i: usize) {
        self.slots[i].prev = self.newest;
        self.slots[i].next = NONE;
        if self.newest == NONE {
            self.oldest = i;
        } else {
            self.slots[self.newest].next = i;
        }
        self.newest = i;
    }
    fn remove(&mut self, i: usize) -> V {
        self.unlink(i);
        let slot = &mut self.slots[i];
        let (key, value) = slot.entry.take().unwrap();
        self.index.remove(&key);
        self.used -= slot.bytes;
        slot.next = self.free;
        self.free = i;
        value
    }
    // A caller can use the owned buffer without copying it, then return it
    // to the MRU end only if further work remains.
    pub fn take(&mut self, key: K) -> Option<V> {
        let Some(&i) = self.index.get(&key) else {
            self.misses += 1;
            return None;
        };
        Some(self.remove(i))
    }
    pub fn get(&mut self, key: K) -> Option<V> {
        let Some(&i) = self.index.get(&key) else {
            self.misses += 1;
            return None;
        };
        if self.newest != i {
            self.unlink(i);
            self.push(i);
        }
        Some(self.slots[i].entry.as_ref().unwrap().1.clone())
    }
    pub fn insert(&mut self, key: K, value: V, bytes: usize) {
        if let Some(&i) = self.index.get(&key) {
            self.remove(i);
        }
        if self.slots.capacity() == 0 || bytes > self.payload_limit {
            return;
        }
        while self.oldest != NONE
            && (self.index.len() == self.slots.capacity() || bytes > self.limit - self.used)
        {
            self.remove(self.oldest);
            self.evictions += 1;
        }

        let slot = Slot {
            entry: Some((key, value)),
            prev: NONE,
            next: NONE,
            bytes,
        };
        let i = if self.free == NONE {
            self.slots.push(slot);
            self.slots.len() - 1
        } else {
            let i = self.free;
            self.free = self.slots[i].next;
            self.slots[i] = slot;
            i
        };
        self.index.insert(key, i);
        self.push(i);
        self.used += bytes;
    }
}

#[test]
fn recency_and_accounting_survive_replacement_and_slot_reuse() {
    let mut cache = Lru::new(4096, 128);
    let base = cache.used;
    let size = (4096 - base) / 3;
    for i in 0..3 {
        cache.insert(i, i, size);
    }
    assert_eq!(cache.get(0), Some(0));
    cache.insert(1, 42, size);
    cache.insert(3, 3, size);
    assert_eq!(cache.get(2), None);
    assert_eq!(cache.get(1), Some(42));
    assert_eq!(cache.evictions, 1);
    for i in 4..4096 {
        cache.insert(i, i, size);
        assert_eq!(cache.get(i), Some(i));
        assert_eq!(cache.used, base + 3 * size);
    }
}
