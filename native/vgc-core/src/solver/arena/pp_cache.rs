//! Binary 64-way sharded PP template cache.
//!
//! Mirrors the template cache in src/engine/adapter.ts (storePpTemplate /
//! instantiatePpState). Only PP is masked in the key, so cached transitions are
//! replayed by adding the recorded per-Pokemon PP deltas.

use std::hash::{Hash, Hasher};
use std::sync::RwLock;

use rustc_hash::{FxHashMap, FxHasher};
use smallvec::SmallVec;

use crate::context::StaticContext;
use crate::engine::{terminal_utility, ActionObservation, StepOutcome, StepResult};
use crate::solver::signatures::canonical_masked_state;
use crate::state::{BattlePhase, PersistentState, SideAction};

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
    shards: Box<[RwLock<FxHashMap<PpTemplateKey, PpTemplateEntry>>]>,
}

impl PpTemplateCache {
    pub const NUM_SHARDS: usize = 64;
    pub const PER_SHARD_LIMIT: usize = 256;

    pub fn new() -> Self {
        let shards = (0..Self::NUM_SHARDS)
            .map(|_| RwLock::new(FxHashMap::default()))
            .collect();
        Self { shards }
    }

    #[inline]
    fn shard_index(key: &PpTemplateKey) -> usize {
        let mut hasher = FxHasher::default();
        key.hash(&mut hasher);
        (hasher.finish() as usize) % Self::NUM_SHARDS
    }

    /// Replays a cached transition against in_state. Returns None when the key is
    /// missing or when any applied PP step would leave the u8 range.
    pub fn lookup_and_instantiate(
        &self,
        key: &PpTemplateKey,
        in_state: &PersistentState,
    ) -> Option<StepResult> {
        let shard = self.shards[Self::shard_index(key)]
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let entry = shard.get(key)?;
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

    pub fn store(
        &self,
        key: PpTemplateKey,
        in_state: &PersistentState,
        result: &StepResult,
        complete: bool,
    ) {
        let Some(entries) = build_entries(in_state, result) else {
            return;
        };
        let shard = &self.shards[Self::shard_index(&key)];
        let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&key) {
            if existing.complete && !complete {
                return;
            }
        }
        if map.len() >= Self::PER_SHARD_LIMIT {
            map.clear();
        }
        map.insert(
            key,
            PpTemplateEntry {
                entries,
                remaining_mass: result.remaining_mass,
                complete,
                obs: result.obs,
            },
        );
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
            for ((dst, in_slot), d) in pokemon.pp.iter_mut().zip(in_pp).zip(delta.iter()) {
                *dst = u8::try_from(*in_slot as i16 + *d as i16).ok()?;
            }
        }
    }
    Some(out)
}
