use super::{HpDist, PendingQueuedAction, PersistentState};
use crate::engine::damage::{DamageCacheKey, DamageRollResult};
use crate::engine::invariance::ActionObservation;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

pub type MergeKeyEntry = (
    u64,
    PersistentState,
    [SideTurnTransient; 2],
    SmallVec<[PendingQueuedAction; 4]>,
);

/// Reusable scratch buffers for `merge_active_branches` (eliminates per-call
/// HashMap, Vec, and `PersistentState` heap allocations).
#[derive(Debug, Default)]
pub struct MergeScratch {
    pub keys: Vec<MergeKeyEntry>,
    pub index: FxHashMap<u64, SmallVec<[usize; 2]>>,
    pub exact_map: FxHashMap<[u64; 4], usize>,
    pub group_map: FxHashMap<[u64; 4], SmallVec<[usize; 4]>>,
}

/// Intra-turn transient state for a single active slot (never stored in DAG).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SlotTurnTransient {
    pub protecting: bool,
    /// 0 = none, 1 = protect, 2 = spiky, 3 = kings, 4 = baneful
    pub protect_kind: u8,
    pub enduring: bool,
    pub roosted: bool,
    pub flinched: bool,
    pub moved_this_turn: bool,
    pub switched_in_this_turn: bool,
    pub helping_hand_count: u8,
    /// 0 = none, 1 = followme, 2 = ragepowder
    pub redirect_kind: u8,
    pub focus_punch_ready: bool,
    pub focus_punch_lost: bool,
    pub beak_blast_heating: bool,
    pub electrified: bool,
    pub emergency_exit_triggered: bool,
    pub damaged_this_turn: u16,
    /// 0 = none, 1 = physical, 2 = special
    pub damaged_category: u8,
    pub damaged_by_side: i8,
    pub damaged_by_slot: i8,
    pub stat_lowered_this_turn: bool,
}

/// Intra-turn transient state for one side (never stored in DAG).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SideTurnTransient {
    pub wide_guard: bool,
    pub quick_guard: bool,
    pub round_used_this_turn: bool,
    pub slots: [SlotTurnTransient; 2],
}

/// Thread-local reusable scratch space for stateless `step_battle`.
/// Owned one-per-worker thread and cleared (keeping capacity) between turns.
#[derive(Debug)]
pub struct TurnScratch {
    /// Absolute probability pruned during this turn, before finalization.
    pub(crate) discarded_mass: f64,
    pub(crate) sample: Option<SplitMix64>,
    pub sides: [SideTurnTransient; 2],
    pub obs: ActionObservation,
    /// Arena of immutable inline `HpDist` values created during the current turn.
    pub hp_pool: Vec<HpDist>,
    /// Reusable small scratch buffer for building normalized `HpDist`s.
    pub hp_scratch: HpDist,
    /// Dense flat scratch for O(N) HP normalization (matching TS `hpScratchProb`).
    pub hp_dense_prob: Box<[f64; 1024]>,
    pub hp_dense_idx: Vec<u16>,
    /// Per-turn damage roll cache keyed by binary `DamageCacheKey` (zero string allocations).
    pub damage_cache: FxHashMap<DamageCacheKey, DamageRollResult>,
    pub branch_probs: Vec<f64>,
    /// Reusable state buffers for zero-allocation mid-turn branch key comparison.
    pub mid_turn_state: PersistentState,
    pub mid_turn_state2: PersistentState,
    /// Reusable scratch pool for mid-turn branch merging.
    pub merge: MergeScratch,
}

impl Default for TurnScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl TurnScratch {
    pub fn new() -> Self {
        Self {
            discarded_mass: 0.0,
            sample: None,
            sides: [SideTurnTransient::default(), SideTurnTransient::default()],
            obs: ActionObservation::all_observed(),
            hp_pool: Vec::with_capacity(64),
            hp_scratch: HpDist::new(),
            hp_dense_prob: Box::new([0.0f64; 1024]),
            hp_dense_idx: Vec::with_capacity(32),
            damage_cache: FxHashMap::default(),
            branch_probs: Vec::with_capacity(32),
            mid_turn_state: PersistentState::default(),
            mid_turn_state2: PersistentState::default(),
            merge: MergeScratch::default(),
        }
    }

    pub fn clear(&mut self) {
        self.discarded_mass = 0.0;
        self.sample = None;
        self.sides = [SideTurnTransient::default(), SideTurnTransient::default()];
        self.obs = ActionObservation::all_observed();
        self.hp_pool.clear();
        self.hp_scratch.clear();
        self.hp_dense_idx.clear();
        self.damage_cache.clear();
        self.branch_probs.clear();
    }
}

/// A local random stream for one sampled phase. Never part of a DAG key.
#[derive(Debug)]
pub(crate) struct SplitMix64(pub u64);

impl SplitMix64 {
    pub fn unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        ((z ^ (z >> 31)) >> 11) as f64 / ((1u64 << 53) as f64)
    }
}
