//! Binary 64-way sharded PP template cache.
//!
//! Mirrors the template cache in src/engine/adapter.ts (storePpTemplate /
//! instantiatePpState). Only PP is masked in the key, so cached transitions are
//! replayed by adding the recorded per-Pokemon PP deltas.

use std::hash::{Hash, Hasher};
use std::sync::RwLock;

use rustc_hash::FxHasher;
use smallvec::SmallVec;

use crate::context::StaticContext;
use crate::engine::{terminal_utility, ActionObservation, StepOutcome, StepResult};
use crate::solver::signatures::canonical_masked_state;
use crate::state::{shard_for_hash, BattlePhase, PersistentState, PreHashedBucketMap, SideAction};

/// Per-Pokemon PP deltas. None means "leave the template slot untouched".
pub type PpDelta = Option<[i8; 4]>;

/// Cache key: PP-masked canonical state plus both side actions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PpTemplateKey {
    pub masked_state: PersistentState,
    pub p1: SideAction,
    pub p2: SideAction,
}

impl PpTemplateKey {
    pub fn new(
        ctx: &StaticContext,
        state: &PersistentState,
        p1: &SideAction,
        p2: &SideAction,
    ) -> Self {
        Self {
            masked_state: canonical_masked_state(ctx, state, true, 0, 0, false, false),
            p1: p1.clone(),
            p2: p2.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PpTemplateOutcome {
    pub state: PersistentState,
    pub probability: f64,
    pub dpp: [SmallVec<[PpDelta; 6]>; 2],
}

#[derive(Debug, Clone)]
pub struct PpTemplateEntry {
    pub entries: Vec<PpTemplateOutcome>,
    pub remaining_mass: f64,
    pub complete: bool,
    pub obs: ActionObservation,
}

/// Sharded template store with a per-shard cap.
#[derive(Debug)]
pub struct PpTemplateCache {
    pub(crate) memory: std::sync::Arc<crate::solver::memory_budget::MemoryBudget>,
    shards: Box<[RwLock<PreHashedBucketMap<PpTemplateKey, PpTemplateEntry>>]>,
}

impl PpTemplateCache {
    pub const NUM_SHARDS: usize = 64;
    pub const PER_SHARD_LIMIT: usize = 256;

    pub fn new() -> Self {
        let shards = (0..Self::NUM_SHARDS)
            .map(|_| RwLock::new(PreHashedBucketMap::new()))
            .collect();
        Self {
            shards,
            memory: Default::default(),
        }
    }

    pub(crate) fn heap_bytes(
        &self,
        counts: &mut crate::solver::memory_report::MemoryCounts,
    ) -> usize {
        crate::solver::memory_report::shard_bytes(&self.shards, |key, template| {
            counts.pp_cache_entries += 1;
            counts.pp_cache_outcomes += template.entries.len();
            Self::entry_bytes(key, template)
        })
    }

    fn entry_bytes(key: &PpTemplateKey, template: &PpTemplateEntry) -> usize {
        use crate::solver::memory_report::{spill, state_bytes, vec_bytes};
        let mut bytes = state_bytes(&key.masked_state)
            + spill(&key.p1)
            + spill(&key.p2)
            + vec_bytes(&template.entries);
        for outcome in &template.entries {
            bytes += state_bytes(&outcome.state) + outcome.dpp.iter().map(spill).sum::<usize>();
        }
        bytes
    }

    fn clear_shard(&self, map: &mut PreHashedBucketMap<PpTemplateKey, PpTemplateEntry>) {
        let before = map.heap_bytes(Self::entry_bytes);
        map.clear();
        self.memory.resize(before, map.storage_at(0));
    }

    pub fn clear(&self) {
        for shard in &self.shards {
            self.clear_shard(&mut shard.write().unwrap_or_else(|e| e.into_inner()));
        }
    }

    #[inline]
    pub fn hash_parts(masked_state: &PersistentState, p1: &SideAction, p2: &SideAction) -> u64 {
        let mut h = FxHasher::default();
        masked_state.hash(&mut h);
        p1.hash(&mut h);
        p2.hash(&mut h);
        h.finish()
    }

    /// Replays a cached transition against in_state without allocating a key.
    pub fn lookup_by_ref(
        &self,
        masked_state: &PersistentState,
        p1: &SideAction,
        p2: &SideAction,
        in_state: &PersistentState,
    ) -> Option<StepResult> {
        let hash = Self::hash_parts(masked_state, p1, p2);
        let shard = self.shards[shard_for_hash(hash, Self::NUM_SHARDS)]
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let entry = shard.get_by(hash, |k| {
            k.p1 == *p1 && k.p2 == *p2 && k.masked_state == *masked_state
        })?;
        let mut outcomes = Vec::with_capacity(entry.entries.len());
        for cached in &entry.entries {
            let state = instantiate_state(&cached.state, in_state, &cached.dpp)?;
            outcomes.push(StepOutcome {
                prob: cached.probability,
                terminal: terminal_utility(&state),
                state,
            });
        }
        Some(StepResult {
            outcomes,
            remaining_mass: entry.remaining_mass,
            branches_evaluated: 0,
            obs: entry.obs,
        })
    }

    /// Replays a cached transition against in_state. Returns None when the key is
    /// missing or when any applied PP step would leave the u8 range.
    pub fn lookup_and_instantiate(
        &self,
        key: &PpTemplateKey,
        in_state: &PersistentState,
    ) -> Option<StepResult> {
        self.lookup_by_ref(&key.masked_state, &key.p1, &key.p2, in_state)
    }

    /// Stores a template entry from borrowed key parts.
    pub fn store_by_ref(
        &self,
        masked_state: &PersistentState,
        p1: &SideAction,
        p2: &SideAction,
        in_state: &PersistentState,
        result: &StepResult,
        complete: bool,
    ) {
        self.store(
            PpTemplateKey {
                masked_state: masked_state.clone(),
                p1: p1.clone(),
                p2: p2.clone(),
            },
            in_state,
            result,
            complete,
        );
    }

    pub fn store(
        &self,
        key: PpTemplateKey,
        in_state: &PersistentState,
        result: &StepResult,
        complete: bool,
    ) {
        self.store_limited(key, in_state, result, complete, 0);
    }

    pub(crate) fn store_limited(
        &self,
        key: PpTemplateKey,
        in_state: &PersistentState,
        result: &StepResult,
        complete: bool,
        cap: usize,
    ) -> bool {
        let hash = Self::hash_parts(&key.masked_state, &key.p1, &key.p2);
        let shard = &self.shards[shard_for_hash(hash, Self::NUM_SHARDS)];
        // The uncapped fast path clones the transition outside the shard lock.
        let entries = if cap == 0 {
            let Some(entries) = build_entries(in_state, result) else {
                return true;
            };
            Some(entries)
        } else {
            None
        };
        let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
        if !complete
            && map
                .get(hash, &key)
                .is_some_and(|existing| existing.complete)
        {
            return true;
        }
        if map.len() >= Self::PER_SHARD_LIMIT {
            self.clear_shard(&mut map);
        }
        let before = map.storage_at(hash);
        let existing = map.get(hash, &key);
        let old = existing.map_or(0, |v| Self::entry_bytes(&key, v));
        // Reserve both the map and the cloned transition before building it.
        // A cache miss must not prevent publication of the actual transition.
        let credit = if cap == 0 {
            0
        } else {
            use crate::solver::memory_report::{spill, state_bytes};
            let table = if existing.is_some() {
                0
            } else {
                map.insertion_growth(hash)
            };
            let bytes = state_bytes(&key.masked_state)
                + spill(&key.p1)
                + spill(&key.p2)
                + result
                    .outcomes
                    .iter()
                    .map(|o| size_of::<PpTemplateOutcome>() + state_bytes(&o.state))
                    .sum::<usize>();
            let credit = (table + bytes).saturating_sub(old);
            if !self.memory.admit(credit, cap) {
                return false;
            }
            credit
        };
        let Some(entries) = entries.or_else(|| build_entries(in_state, result)) else {
            self.memory.resize(credit, 0);
            return true;
        };
        let entry = PpTemplateEntry {
            entries,
            remaining_mass: result.remaining_mass,
            complete,
            obs: result.obs,
        };
        let bytes = Self::entry_bytes(&key, &entry);
        map.insert(hash, key, entry);
        self.memory
            .resize(before + old + credit, map.storage_at(hash) + bytes);
        true
    }

    pub fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|shard| shard.read().unwrap_or_else(|e| e.into_inner()).len())
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for PpTemplateCache {
    fn default() -> Self {
        Self::new()
    }
}

fn build_entries(
    in_state: &PersistentState,
    result: &StepResult,
) -> Option<Vec<PpTemplateOutcome>> {
    let mut entries = Vec::with_capacity(result.outcomes.len());
    for outcome in &result.outcomes {
        let mut dpp: [SmallVec<[PpDelta; 6]>; 2] = [SmallVec::new(), SmallVec::new()];
        if !matches!(outcome.state.phase, BattlePhase::Ended { .. }) {
            for (s, side_dpp) in dpp.iter_mut().enumerate() {
                let in_team = &in_state.sides[s].pokemon;
                let out_team = &outcome.state.sides[s].pokemon;
                for (i, out_p) in out_team.iter().enumerate() {
                    let delta = match in_team.get(i) {
                        Some(in_p) if !in_p.fainted && !out_p.fainted => {
                            let mut delta = [0i8; 4];
                            for ((dst, out_slot), in_slot) in
                                delta.iter_mut().zip(out_p.pp).zip(in_p.pp)
                            {
                                *dst = i8::try_from(out_slot as i16 - in_slot as i16).ok()?;
                            }
                            Some(delta)
                        }
                        _ => None,
                    };
                    side_dpp.push(delta);
                }
            }
        }
        entries.push(PpTemplateOutcome {
            state: outcome.state.clone(),
            probability: outcome.prob,
            dpp,
        });
    }
    Some(entries)
}

fn instantiate_state(
    template: &PersistentState,
    in_state: &PersistentState,
    dpp: &[SmallVec<[PpDelta; 6]>; 2],
) -> Option<PersistentState> {
    if matches!(template.phase, BattlePhase::Ended { .. }) {
        return Some(template.clone());
    }
    let mut out = template.clone();
    for (s, side_dpp) in dpp.iter().enumerate() {
        for (i, delta) in side_dpp.iter().enumerate() {
            let Some(delta) = delta else {
                continue;
            };
            let pokemon = out.sides[s].pokemon.get_mut(i)?;
            let in_pp = &in_state.sides[s].pokemon.get(i)?.pp;
            let len = (pokemon.pp_len as usize).min(4);
            for slot in 0..len {
                pokemon.pp[slot] = u8::try_from(in_pp[slot] as i16 + delta[slot] as i16).ok()?;
            }
        }
    }
    Some(out)
}
