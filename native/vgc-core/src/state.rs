//! Persistent vs Transient battle state separation.
//!
//! `PersistentState` contains ONLY cross-turn persistent fields and implements
//! `Clone + Eq + PartialEq + Hash` directly so that after `canonicalize_in_place`
//! it serves as an exact, collision-free canonical DAG / transposition-table key.
//!
//! Intra-turn transient fields live exclusively in thread-local `TurnScratch`.

use std::hash::{Hash, Hasher};

use rustc_hash::{FxHashMap, FxHasher};
use smallvec::SmallVec;

use crate::context::{feature_bit, StaticContext, StatusId, TerrainId, TypeId, WeatherId};
use crate::engine::damage::{DamageCacheKey, DamageRollResult};
use crate::engine::invariance::ActionObservation;

/// Sparse HP distribution entry.
/// `PartialEq`, `Eq`, and `Hash` quantize `prob` at `1e-9` matching `hpDistKey` in TS.
#[derive(Debug, Clone, Copy)]
pub struct HpEntry {
    pub hp: u16,
    pub prob: f64,
}

impl HpEntry {
    #[inline]
    fn quantized_prob(&self) -> u64 {
        (self.prob * 1e9).round() as u64
    }
}

impl PartialEq for HpEntry {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.hp == other.hp && self.quantized_prob() == other.quantized_prob()
    }
}

impl Eq for HpEntry {}

impl Hash for HpEntry {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hp.hash(state);
        self.quantized_prob().hash(state);
    }
}

/// Sentinel index meaning a working turn branch Pokemon has deterministic HP (no `HpDist` in `TurnScratch.hp_pool`).
pub const NONE_DIST: u32 = u32::MAX;

/// Inline small-vector HP distribution (zero heap allocation for <= 16 unique HP outcomes).
pub type HpDist = SmallVec<[HpEntry; 16]>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FutureMoveSlot {
    pub turns: u8,
    pub source_side: u8,
    pub source_idx: u8,
    pub move_id_hash: u64,
}

/// Persistent cross-turn state for a single Pokemon.
/// Zero intra-turn transient fields (`protecting`, `roosted`, `flinched`, etc.).
/// `hp_dist` is boxed (`Option<Box<HpDist>>` = 8 bytes when `None`) so `PersistentState`
/// stays ~3x smaller in the DAG and transposition table.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PokemonState {
    pub hp: u16,
    pub hp_dist: Option<Box<HpDist>>,
    pub fainted: bool,
    pub pp_len: u8,
    pub pp: [u8; 4],
    pub status: StatusId,
    pub status_turns: u8,
    pub boosts: [i8; 7],
    pub item_active: bool,
    /// 0 = original (`null` in TS), 1 = empty (`''` in TS), 2 = custom override hash
    pub item_override_kind: u8,
    pub item_override_hash: u64,
    pub last_item_id_hash: u64,
    pub ate_berry: bool,
    pub cudchew_berry_hash: u64,
    pub cudchew_turns: u8,
    pub ability_active: bool,
    /// 0 = base/mega/forme ability (`null` in TS), else FNV-1a hash of overridden ability ID
    pub ability_override_hash: u64,
    pub gastro_acid: bool,
    pub ability_used: bool,
    pub mega_evolved: bool,
    /// -1 = none (`null` in TS), else index into `StaticPokemonData.alt_formes`
    pub forme_idx: i8,
    pub bond_triggered: bool,
    pub illusion_active: bool,
    pub disguise_busted: bool,
    pub protean_used: bool,
    pub flash_fire_active: bool,
    pub unburden_active: bool,
    pub substitute_hp: u16,
    /// `[TypeId::None, TypeId::None]` means no type override (`null` in TS).
    pub types_override: [TypeId; 2],
    pub protect_streak: u8,
    pub must_recharge: bool,
    pub confusion_turns: u8,
    pub attract_side: i8,
    pub attract_slot: i8,
    pub magnet_rise_turns: u8,
    pub lock_on_turns: u8,
    pub lock_on_side: i8,
    pub lock_on_slot: i8,
    pub stockpile_layers: u8,
    pub stockpile_def: i8,
    pub stockpile_spd: i8,
    pub power_trick: bool,
    /// Bitmask for `stat_override`: bit 0=atk, 1=def, 2=spa, 3=spd, 4=spe
    pub stat_override_mask: u8,
    pub stat_override: [u16; 5],
    pub used_moves_mask: u8,
    pub imprison: bool,
    pub octolock_side: i8,
    pub octolock_slot: i8,
    pub uproar_turns: u8,
    pub encore_move_idx: i8,
    pub encore_turns: u8,
    pub taunt_turns: u8,
    pub throat_chop_turns: u8,
    pub choice_locked_move_idx: i8,
    pub disabled_move_idx: i8,
    pub disabled_turns: u8,
    pub tormented: bool,
    pub leech_seed_slot: i8,
    pub yawn_turns: u8,
    pub cursed: bool,
    pub perish_turns: u8,
    pub trapped: bool,
    pub partial_trap_turns: u8,
    pub aqua_ring: bool,
    pub ingrain: bool,
    pub smacked_down: bool,
    pub focus_energy: bool,
    pub dragon_cheer: u8,
    pub charged: bool,
    pub glaive_rush: bool,
    pub syrup_bomb_turns: u8,
    pub destiny_bond: bool,
    pub no_retreat_used: bool,
    pub times_attacked: u8,
    pub last_move_failed: bool,
    pub charging_move_idx: i8,
    pub locked_move_idx: i8,
    pub locked_move_duration: u8,
    pub locked_move_true_duration: u8,
    /// 0 = none, 1 = fly, 2 = dig, 3 = dive, 4 = shadow
    pub invulnerable: u8,
    pub last_move_idx: i8,
    pub last_move_id_hash: u64,
    pub last_move_used_type: TypeId,
    pub slow_start_turns: u8,
    pub commanding: bool,
    pub commanded: bool,
    pub commanded_source_idx: i8,
    pub active_turns: u8,
}

impl Default for PokemonState {
    fn default() -> Self {
        Self {
            hp: 0,
            hp_dist: None,
            fainted: false,
            pp_len: 0,
            pp: [0; 4],
            status: StatusId::None,
            status_turns: 0,
            boosts: [0; 7],
            item_active: false,
            item_override_kind: 0,
            item_override_hash: 0,
            last_item_id_hash: 0,
            ate_berry: false,
            cudchew_berry_hash: 0,
            cudchew_turns: 0,
            ability_active: false,
            ability_override_hash: 0,
            gastro_acid: false,
            ability_used: false,
            mega_evolved: false,
            forme_idx: -1,
            bond_triggered: false,
            illusion_active: false,
            disguise_busted: false,
            protean_used: false,
            flash_fire_active: false,
            unburden_active: false,
            substitute_hp: 0,
            types_override: [TypeId::None, TypeId::None],
            protect_streak: 0,
            must_recharge: false,
            confusion_turns: 0,
            attract_side: -1,
            attract_slot: -1,
            magnet_rise_turns: 0,
            lock_on_turns: 0,
            lock_on_side: -1,
            lock_on_slot: -1,
            stockpile_layers: 0,
            stockpile_def: 0,
            stockpile_spd: 0,
            power_trick: false,
            stat_override_mask: 0,
            stat_override: [0; 5],
            used_moves_mask: 0,
            imprison: false,
            octolock_side: -1,
            octolock_slot: -1,
            uproar_turns: 0,
            encore_move_idx: -1,
            encore_turns: 0,
            taunt_turns: 0,
            throat_chop_turns: 0,
            choice_locked_move_idx: -1,
            disabled_move_idx: -1,
            disabled_turns: 0,
            tormented: false,
            leech_seed_slot: -1,
            yawn_turns: 0,
            cursed: false,
            perish_turns: 0,
            trapped: false,
            partial_trap_turns: 0,
            aqua_ring: false,
            ingrain: false,
            smacked_down: false,
            focus_energy: false,
            dragon_cheer: 0,
            charged: false,
            glaive_rush: false,
            syrup_bomb_turns: 0,
            destiny_bond: false,
            no_retreat_used: false,
            times_attacked: 0,
            last_move_failed: false,
            charging_move_idx: -1,
            locked_move_idx: -1,
            locked_move_duration: 0,
            locked_move_true_duration: 0,
            invulnerable: 0,
            last_move_idx: -1,
            last_move_id_hash: 0,
            last_move_used_type: TypeId::None,
            slow_start_turns: 0,
            commanding: false,
            commanded: false,
            commanded_source_idx: -1,
            active_turns: 0,
        }
    }
}

/// Persistent cross-turn state for one side.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct SideState {
    pub active_len: u8,
    pub active: [i8; 2],
    pub mega_used: bool,
    pub stealth_rock: bool,
    pub spikes: u8,
    pub toxic_spikes: u8,
    pub sticky_web: bool,
    pub tailwind_turns: u8,
    pub reflect_turns: u8,
    pub light_screen_turns: u8,
    pub aurora_veil_turns: u8,
    pub safeguard_turns: u8,
    pub wish_turns: [u8; 2],
    pub wish_hp: [u16; 2],
    pub healing_wish: [bool; 2],
    pub future_moves: [Option<FutureMoveSlot>; 2],
    pub pokemon: Vec<PokemonState>,
}

/// Persistent cross-turn field state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FieldState {
    pub weather: WeatherId,
    pub weather_turns: u8,
    pub terrain: TerrainId,
    pub terrain_turns: u8,
    pub trick_room_turns: u8,
    pub gravity_turns: u8,
    pub magic_room_turns: u8,
    pub wonder_room_turns: u8,
    pub fairy_lock_turns: u8,
    pub last_move_id_hash: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlotAction {
    Move {
        slot: u8,
        move_index: i8,
        mega: bool,
        target_side: Option<u8>,
        target_slot: Option<u8>,
    },
    Switch {
        slot: u8,
        bench_index: u8,
    },
    Pass {
        slot: u8,
    },
}

pub type SideAction = SmallVec<[SlotAction; 2]>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PendingSwitchSlot {
    pub side: u8,
    pub slot: u8,
    pub revive: bool,
    pub baton_pass: bool,
    pub shed_tail_hp: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PendingQueuedAction {
    pub side: u8,
    pub slot: u8,
    pub move_index: i8,
    pub mega: bool,
    pub target_side: Option<u8>,
    pub target_slot: Option<u8>,
    pub priority: i8,
    pub speed: i32,
    pub sub_order: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum BattlePhase {
    #[default]
    Turn,
    Switch {
        pending_slots: Vec<PendingSwitchSlot>,
        remaining_actions: Vec<PendingQueuedAction>,
        needs_end_of_turn: bool,
    },
    Ended {
        winner: u8, // 0 = p1, 1 = p2, 2 = draw
    },
}

/// Exact cross-turn persistent state.
/// After `canonicalize_in_place`, this struct IS its own collision-free DAG key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct PersistentState {
    pub field: FieldState,
    pub sides: [SideState; 2],
    pub phase: BattlePhase,
}

impl PersistentState {
    /// Zeroes all fields omitted by `canonicalStateKey` in `src/engine/state.ts`
    /// based on `ctx.feature_mask`, `ctx.track_spa_boost`, and `ctx.track_spd_boost`.
    pub fn canonicalize_in_place(&mut self, ctx: &StaticContext) {
        if let BattlePhase::Ended { winner } = self.phase {
            self.field = FieldState::default();
            self.sides = [SideState::default(), SideState::default()];
            self.phase = BattlePhase::Ended { winner };
            return;
        }

        let fm = ctx.feature_mask;
        let track_field_last_move = (fm & feature_bit::FIELD_LAST_MOVE) != 0;
        let track_last_move_id = (fm & feature_bit::LAST_MOVE_ID) != 0;
        let track_last_move_failed = (fm & feature_bit::LAST_MOVE_FAILED) != 0;
        let track_last_item = (fm & feature_bit::LAST_ITEM) != 0;
        let track_ate_berry = (fm & feature_bit::ATE_BERRY) != 0;
        let track_times_attacked = (fm & feature_bit::TIMES_ATTACKED) != 0;
        let track_stall = (fm & feature_bit::PROTECT_STALL) != 0;
        let track_encore = (fm & feature_bit::ENCORE) != 0;
        let track_disguise = (fm & feature_bit::DISGUISE) != 0;
        let track_recharge = (fm & feature_bit::RECHARGE) != 0;
        let track_mega = (fm & feature_bit::MEGA) != 0;
        let track_sub = (fm & feature_bit::SUBSTITUTE) != 0;
        let track_taunt = (fm & feature_bit::TAUNT) != 0;
        let track_choice = (fm & feature_bit::CHOICE_LOCK) != 0;
        let track_hazards = (fm & feature_bit::HAZARDS) != 0;

        if !track_field_last_move {
            self.field.last_move_id_hash = 0;
        }

        if let BattlePhase::Switch {
            ref mut remaining_actions,
            ..
        } = self.phase
        {
            for a in remaining_actions.iter_mut() {
                a.sub_order = 0;
                if ctx.active_count <= 1 {
                    a.target_side = None;
                    a.target_slot = None;
                }
            }
        }

        for s in 0..2 {
            let side = &mut self.sides[s];
            let track_side_last_move_idx = if s == 0 {
                (fm & feature_bit::SIDE0_LAST_MOVE_IDX) != 0
            } else {
                (fm & feature_bit::SIDE1_LAST_MOVE_IDX) != 0
            };

            if !track_mega {
                side.mega_used = false;
            }
            if !track_hazards {
                side.stealth_rock = false;
                side.spikes = 0;
                side.toxic_spikes = 0;
                side.sticky_web = false;
            }
            for sl in (side.active_len as usize)..2 {
                side.active[sl] = -1;
                side.wish_turns[sl] = 0;
                side.wish_hp[sl] = 0;
                side.healing_wish[sl] = false;
                side.future_moves[sl] = None;
            }

            let static_team = &ctx.sides[s].team;
            for (i, p) in side.pokemon.iter_mut().enumerate() {
                if p.fainted {
                    *p = PokemonState {
                        fainted: true,
                        ..PokemonState::default()
                    };
                    continue;
                }

                // Clear unused PP slots
                for m in (p.pp_len as usize)..4 {
                    p.pp[m] = 0;
                }
                if p.status == StatusId::None {
                    p.status_turns = 0;
                }
                if !ctx.track_spa_boost[s] {
                    p.boosts[2] = 0;
                }
                if !ctx.track_spd_boost[s] {
                    p.boosts[3] = 0;
                }

                // Normalize item_active when base species has no item
                let has_static_item = static_team
                    .get(i)
                    .map(|sp| sp.item_spec.id_hash != 0)
                    .unwrap_or(false);
                if !has_static_item && p.item_override_kind != 2 {
                    p.item_active = false;
                }
                if p.item_override_kind != 2 {
                    p.item_override_hash = 0;
                    p.item_override_kind = 0;
                }

                if !track_last_item {
                    p.last_item_id_hash = 0;
                }
                if !track_ate_berry {
                    p.ate_berry = false;
                }
                if p.cudchew_berry_hash == 0 {
                    p.cudchew_turns = 0;
                }
                if !track_mega {
                    p.mega_evolved = false;
                }
                if !track_disguise {
                    p.disguise_busted = false;
                }
                if !track_sub {
                    p.substitute_hp = 0;
                }
                if !track_stall {
                    p.protect_streak = 0;
                }
                if !track_encore || p.encore_move_idx < 0 {
                    p.encore_move_idx = -1;
                    p.encore_turns = 0;
                }
                if !track_taunt {
                    p.taunt_turns = 0;
                }
                if !track_choice {
                    p.choice_locked_move_idx = -1;
                }
                if !track_side_last_move_idx {
                    p.last_move_idx = -1;
                }
                if !track_last_move_id {
                    p.last_move_id_hash = 0;
                    p.last_move_used_type = TypeId::None;
                }
                if !track_last_move_failed {
                    p.last_move_failed = false;
                }
                if !track_times_attacked {
                    p.times_attacked = 0;
                }
                if !track_recharge {
                    p.must_recharge = false;
                }
                if !p.commanded {
                    p.commanded_source_idx = -1;
                }
                if p.attract_side < 0 {
                    p.attract_side = -1;
                    p.attract_slot = -1;
                }
                if p.lock_on_turns == 0 {
                    p.lock_on_side = -1;
                    p.lock_on_slot = -1;
                }
                if p.stockpile_layers == 0 {
                    p.stockpile_def = 0;
                    p.stockpile_spd = 0;
                }
                if p.octolock_side < 0 {
                    p.octolock_side = -1;
                    p.octolock_slot = -1;
                }
                if p.disabled_move_idx < 0 || p.disabled_turns == 0 {
                    p.disabled_move_idx = -1;
                    p.disabled_turns = 0;
                }
                if p.charging_move_idx < 0 {
                    p.invulnerable = 0;
                }
                if p.locked_move_idx < 0 {
                    p.locked_move_duration = 0;
                    p.locked_move_true_duration = 0;
                }
                // Preserve live ability_active (only suppressed when gastro_acid is active).
                if p.gastro_acid {
                    p.ability_active = false;
                }
                let has_turn0_move = static_team.get(i).is_some_and(|sp| {
                    sp.moves
                        .iter()
                        .any(|m| m.special_kind == crate::context::MoveSpecialKind::FakeOut)
                });
                p.active_turns = if has_turn0_move {
                    p.active_turns.min(1)
                } else {
                    0
                };
                let has_last_resort = static_team.get(i).is_some_and(|sp| {
                    sp.moves
                        .iter()
                        .any(|m| m.special_kind == crate::context::MoveSpecialKind::LastResort)
                });
                if !has_last_resort {
                    p.used_moves_mask = 0;
                }
            }
        }
    }

    /// Computes a deterministic 64-bit FxHash of this `PersistentState`.
    /// Call `canonicalize_in_place` first for a canonical DAG key hash.
    pub fn canonical_hash(&self, ctx: &StaticContext) -> u64 {
        let mut canon = self.clone();
        canon.canonicalize_in_place(ctx);
        let mut hasher = FxHasher::default();
        canon.hash(&mut hasher);
        hasher.finish()
    }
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
}

impl Default for TurnScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl TurnScratch {
    pub fn new() -> Self {
        Self {
            sides: [SideTurnTransient::default(), SideTurnTransient::default()],
            obs: ActionObservation::all_observed(),
            hp_pool: Vec::with_capacity(64),
            hp_scratch: HpDist::new(),
            hp_dense_prob: Box::new([0.0f64; 1024]),
            hp_dense_idx: Vec::with_capacity(32),
            damage_cache: FxHashMap::default(),
            branch_probs: Vec::with_capacity(32),
        }
    }

    pub fn clear(&mut self) {
        self.sides = [SideTurnTransient::default(), SideTurnTransient::default()];
        self.obs = ActionObservation::all_observed();
        self.hp_pool.clear();
        self.hp_scratch.clear();
        self.hp_dense_idx.clear();
        self.damage_cache.clear();
        self.branch_probs.clear();
    }
}
