//! Zero-double-hash pre-hashed bucket map and shard helpers.
//!
//! Stores keys under their precomputed 64-bit FxHash with an identity `HashMap`
//! hasher while always verifying exact `Eq` equality on hits (handling rare
//! 64-bit hash collisions in `Bucket::Many`). 100% safe Rust (zero `unsafe`).

use std::borrow::Borrow;
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hash, Hasher};

use rustc_hash::FxHasher;

/// Computes a deterministic 64-bit FxHash for any `Hash` key.
#[inline]
pub fn fx_hash<K: Hash + ?Sized>(key: &K) -> u64 {
    let mut h = FxHasher::default();
    key.hash(&mut h);
    h.finish()
}

/// Maps a 64-bit precomputed hash to a shard index for power-of-two `num_shards`.
/// Uses middle-high bits `[32..38]` so both the low bucket bits and top 7
/// SwissTable H2 control tag bits remain uncorrelated inside each shard map.
#[inline]
pub fn shard_for_hash(hash: u64, num_shards: usize) -> usize {
    debug_assert!(num_shards.is_power_of_two());
    ((hash >> 32) as usize) & (num_shards - 1)
}

/// Identity hasher for already-hashed `u64` keys (zero re-hashing inside shard maps).
#[derive(Default)]
pub struct IdentityHasher(u64);

impl Hasher for IdentityHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = FxHasher::default();
        h.write(bytes);
        self.0 = h.finish();
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = i;
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct IdentityBuildHasher;

impl BuildHasher for IdentityBuildHasher {
    type Hasher = IdentityHasher;

    #[inline]
    fn build_hasher(&self) -> IdentityHasher {
        IdentityHasher(0)
    }
}

#[derive(Debug)]
enum Bucket<K, V> {
    Single(K, V),
    Many(Vec<(K, V)>),
}

/// Exact collision-free map keyed by a precomputed 64-bit hash plus full `Eq` check.
/// Eliminates double-hashing across shard selection and map lookup/insert, and avoids
/// cloning owned keys on existing-entry updates.
#[derive(Debug)]
pub struct PreHashedBucketMap<K, V> {
    inner: HashMap<u64, Bucket<K, V>, IdentityBuildHasher>,
    count: usize,
}

impl<K, V> Default for PreHashedBucketMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> PreHashedBucketMap<K, V> {
    pub fn new() -> Self {
        Self {
            inner: HashMap::with_hasher(IdentityBuildHasher),
            count: 0,
        }
    }

    /// Table capacity and the one collision buffer an insertion/removal
    /// can change. Differences give the allocation delta without a shard scan.
    pub(crate) fn storage_at(&self, hash: u64) -> usize {
        self.inner.capacity() * size_of::<(u64, Bucket<K, V>)>()
            + match self.inner.get(&hash) {
                Some(Bucket::Many(items)) => items.capacity() * size_of::<(K, V)>(),
                _ => 0,
            }
    }

    /// Reservation for a missing key. Include table growth (or reuse of a
    /// deleted slot), plus any collision vector. Settle against storage_at
    /// after insertion, since the table can also reuse existing capacity.
    pub(crate) fn insertion_growth(&self, hash: u64) -> usize {
        let capacity = self.inner.capacity();
        let slots = if self.inner.len() == capacity {
            // Allow for doubling the bucket array even with tombstones.
            if capacity == 0 {
                3
            } else {
                (capacity + 1).next_power_of_two() * 2 - capacity
            }
        } else {
            1
        };
        let collisions = match self.inner.get(&hash) {
            Some(Bucket::Single(..)) => 2,
            Some(Bucket::Many(v)) if v.len() == v.capacity() => v.capacity().max(4),
            _ => 0,
        };
        slots * size_of::<(u64, Bucket<K, V>)>() + collisions * size_of::<(K, V)>()
    }

    /// Capacity of the hash/bucket pairs and collision buffers, plus the
    /// allocations owned by each live entry. The map header lives in its shard.
    pub(crate) fn heap_bytes(&self, mut entry: impl FnMut(&K, &V) -> usize) -> usize {
        let mut bytes = self.inner.capacity() * size_of::<(u64, Bucket<K, V>)>();
        for bucket in self.inner.values() {
            bytes += match bucket {
                Bucket::Single(k, v) => entry(k, v),
                Bucket::Many(items) => {
                    items.capacity() * size_of::<(K, V)>()
                        + items.iter().map(|(k, v)| entry(k, v)).sum::<usize>()
                }
            };
        }
        bytes
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

impl<K: Eq, V> PreHashedBucketMap<K, V> {
    #[inline]
    pub fn get<Q>(&self, hash: u64, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        match self.inner.get(&hash)? {
            Bucket::Single(k, v) => (k.borrow() == key).then_some(v),
            Bucket::Many(items) => items
                .iter()
                .find(|(k, _)| k.borrow() == key)
                .map(|(_, v)| v),
        }
    }

    #[inline]
    pub fn get_by<F: FnMut(&K) -> bool>(&self, hash: u64, mut eq: F) -> Option<&V> {
        match self.inner.get(&hash)? {
            Bucket::Single(k, v) => eq(k).then_some(v),
            Bucket::Many(items) => items.iter().find(|(k, _)| eq(k)).map(|(_, v)| v),
        }
    }

    #[inline]
    pub fn get_mut<Q>(&mut self, hash: u64, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        match self.inner.get_mut(&hash)? {
            Bucket::Single(k, v) => (Borrow::<Q>::borrow(&*k) == key).then_some(v),
            Bucket::Many(items) => items
                .iter_mut()
                .find(|(k, _)| Borrow::<Q>::borrow(k) == key)
                .map(|(_, v)| v),
        }
    }

    #[inline]
    pub fn insert(&mut self, hash: u64, key: K, val: V) -> Option<V> {
        match self.inner.entry(hash) {
            Entry::Vacant(e) => {
                e.insert(Bucket::Single(key, val));
                self.count += 1;
                None
            }
            Entry::Occupied(mut e) => match e.get_mut() {
                Bucket::Single(existing_k, existing_v) => {
                    if *existing_k == key {
                        return Some(std::mem::replace(existing_v, val));
                    }
                    let prev = std::mem::replace(e.get_mut(), Bucket::Many(Vec::with_capacity(2)));
                    if let Bucket::Single(pk, pv) = prev {
                        if let Bucket::Many(vec) = e.get_mut() {
                            vec.push((pk, pv));
                            vec.push((key, val));
                        }
                    }
                    self.count += 1;
                    None
                }
                Bucket::Many(vec) => {
                    for (existing_k, existing_v) in vec.iter_mut() {
                        if *existing_k == key {
                            return Some(std::mem::replace(existing_v, val));
                        }
                    }
                    vec.push((key, val));
                    self.count += 1;
                    None
                }
            },
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.inner.clear();
        self.count = 0;
    }

    #[inline]
    pub fn get_or_insert_with<Q, FK, FV>(
        &mut self,
        hash: u64,
        key: &Q,
        make_key: FK,
        make_val: FV,
    ) -> &mut V
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
        FK: FnOnce() -> K,
        FV: FnOnce() -> V,
    {
        match self.inner.entry(hash) {
            Entry::Vacant(e) => {
                self.count += 1;
                match e.insert(Bucket::Single(make_key(), make_val())) {
                    Bucket::Single(_, v) => v,
                    Bucket::Many(_) => unreachable!(),
                }
            }
            Entry::Occupied(e) => {
                let bucket = e.into_mut();
                let need_upgrade =
                    matches!(bucket, Bucket::Single(k, _) if Borrow::<Q>::borrow(&*k) != key);
                if need_upgrade {
                    let prev = std::mem::replace(bucket, Bucket::Many(Vec::with_capacity(2)));
                    if let Bucket::Single(pk, pv) = prev {
                        if let Bucket::Many(vec) = bucket {
                            vec.push((pk, pv));
                            vec.push((make_key(), make_val()));
                            self.count += 1;
                            return &mut vec.last_mut().unwrap().1;
                        }
                    }
                    unreachable!()
                }
                match bucket {
                    Bucket::Single(_, v) => v,
                    Bucket::Many(vec) => {
                        if let Some(pos) = vec
                            .iter()
                            .position(|(k, _)| Borrow::<Q>::borrow(k) == key)
                        {
                            return &mut vec[pos].1;
                        }
                        vec.push((make_key(), make_val()));
                        self.count += 1;
                        &mut vec.last_mut().unwrap().1
                    }
                }
            }
        }
    }

    #[inline]
    pub fn remove<Q>(&mut self, hash: u64, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        let Entry::Occupied(mut e) = self.inner.entry(hash) else {
            return None;
        };
        let remove_single = matches!(e.get(), Bucket::Single(k, _) if k.borrow() == key);
        if remove_single {
            self.count -= 1;
            return match e.remove() {
                Bucket::Single(_, v) => Some(v),
                Bucket::Many(_) => unreachable!(),
            };
        }
        match e.get_mut() {
            Bucket::Single(_, _) => None,
            Bucket::Many(vec) => {
                let pos = vec.iter().position(|(k, _)| k.borrow() == key)?;
                let (_, v) = vec.swap_remove(pos);
                self.count -= 1;
                if vec.is_empty() {
                    e.remove();
                } else if vec.len() == 1 {
                    let (lk, lv) = vec.pop().unwrap();
                    *e.get_mut() = Bucket::Single(lk, lv);
                }
                Some(v)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_map_handles_forced_hash_collisions_losslessly() {
        let mut map: PreHashedBucketMap<String, u32> = PreHashedBucketMap::new();
        let h = 0xdead_beef_cafe_babe;
        assert_eq!(map.insert(h, "alpha".to_string(), 1), None);
        assert_eq!(map.insert(h, "beta".to_string(), 2), None);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(h, "alpha"), Some(&1));
        assert_eq!(map.get(h, "beta"), Some(&2));
        assert_eq!(map.get(h, "gamma"), None);

        let v = map.get_or_insert_with(h, "gamma", || "gamma".to_string(), || 3);
        assert_eq!(*v, 3);
        *map.get_mut(h, "beta").unwrap() = 20;
        assert_eq!(map.get(h, "beta"), Some(&20));

        assert_eq!(map.remove(h, "alpha"), Some(1));
        assert_eq!(map.remove(h, "gamma"), Some(3));
        assert_eq!(map.len(), 1);
        assert_eq!(map.get(h, "beta"), Some(&20));
        assert_eq!(map.remove(h, "beta"), Some(20));
        assert!(map.is_empty());

        map.insert(h, "delta".to_string(), 9);
        map.clear();
        assert!(map.is_empty());
        assert_eq!(map.get(h, "delta"), None);
    }

    #[test]
    fn persistent_state_copy_from_reuses_buffers_and_matches_clone() {
        let mut src = crate::state::PersistentState::default();
        src.field.weather_turns = 4;
        src.field.trick_room_turns = 3;
        src.sides[0].tailwind_turns = 2;
        src.sides[0].pokemon = vec![
            crate::state::PokemonState {
                hp: 111,
                protect_streak: 2,
                ..crate::state::PokemonState::default()
            },
            crate::state::PokemonState {
                hp: 0,
                fainted: true,
                ..crate::state::PokemonState::default()
            },
        ];
        src.sides[1].pokemon = vec![crate::state::PokemonState {
            hp: 87,
            ..crate::state::PokemonState::default()
        }];

        let mut dst = src.clone();
        let ptr0 = dst.sides[0].pokemon.as_ptr();
        let ptr1 = dst.sides[1].pokemon.as_ptr();
        src.sides[0].pokemon[0].hp = 42;
        src.sides[1].pokemon[0].hp = 19;
        src.sides[1].reflect_turns = 5;

        dst.copy_from(&src);
        assert_eq!(dst, src);
        assert_eq!(dst.sides[0].pokemon.as_ptr(), ptr0);
        assert_eq!(dst.sides[1].pokemon.as_ptr(), ptr1);
    }

    #[test]
    fn copy_from_masked_clears_active_hp_dist_without_affecting_bench() {
        let mut src = crate::state::PersistentState::default();
        src.sides[0].active_len = 1;
        src.sides[0].active = [0, -1];
        let mut dist = crate::state::HpDist::new();
        dist.push(crate::state::HpEntry { hp: 50, prob: 0.5 });
        dist.push(crate::state::HpEntry { hp: 60, prob: 0.5 });
        src.sides[0].pokemon = vec![
            crate::state::PokemonState {
                hp: 50,
                hp_dist: Some(Box::new(dist.clone())),
                ..crate::state::PokemonState::default()
            },
            crate::state::PokemonState {
                hp: 90,
                hp_dist: Some(Box::new(dist)),
                ..crate::state::PokemonState::default()
            },
        ];

        let mut dst = crate::state::PersistentState::default();
        dst.copy_from_masked(&src, true);
        assert_eq!(dst.sides[0].pokemon[0].hp, 0);
        assert!(dst.sides[0].pokemon[0].hp_dist.is_none());
        assert_eq!(dst.sides[0].pokemon[1].hp, 90);
        assert_eq!(dst.sides[0].pokemon[1].hp_dist.as_ref().unwrap().len(), 2);
    }
}
