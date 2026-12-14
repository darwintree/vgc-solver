//! Binary signature keys and canonical masked state.
//!
//! Mirrors `canonicalStateKey` masking in `src/engine/state.ts` and the
//! monotone / PP / joint signatures in `src/engine/adapter.ts`.

use smallvec::SmallVec;

use crate::context::StaticContext;
use crate::solver::signatures::analyzer::{AxisMonoMode, MonotoneAnalyzer};
use crate::state::{fx_hash, PersistentState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MonotoneKind {
    H1,
    H2,
    TwoD,
    ND,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MonotoneSignature {
    pub group_key: PersistentState,
    pub group_hash: u64,
    pub kind: MonotoneKind,
    pub h1: Option<i16>,
    pub h2: Option<i16>,
    pub vec: SmallVec<[i16; 12]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PpSignature {
    pub group_key: PersistentState,
    pub group_hash: u64,
    pub pp: SmallVec<[u8; 24]>,
    pub max_pp_loss_per_turn: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct JointGroupKey {
    pub state: PersistentState,
    pub mask_hp_bits: u16,
    pub mode_tag: u32,
    pub turn0_mask: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct JointMonoPpSignature {
    pub group_key: JointGroupKey,
    pub group_hash: u64,
    pub vec: SmallVec<[i16; 12]>,
    pub sides: SmallVec<[u8; 12]>,
    pub bits: SmallVec<[u16; 12]>,
    pub modes: SmallVec<[u8; 12]>,
    pub pp: SmallVec<[u8; 24]>,
    pub max_pp_loss_per_turn: u8,
}

/// Copies `state` into `dst` (reusing `Vec<PokemonState>` buffers), canonicalizes,
/// and applies the same feature masks as `canonicalStateKey`.
#[allow(clippy::too_many_arguments)]
pub fn canonical_masked_state_into(
    ctx: &StaticContext,
    state: &PersistentState,
    dst: &mut PersistentState,
    mask_pp: bool,
    mask_hp_bits: u16,
    mask_protect_bits: u16,
    mask_equal_tailwind: bool,
    mask_inert_terrain: bool,
) {
    dst.copy_from(state);
    dst.canonicalize_in_place(ctx);

    if mask_pp {
        for side in &mut dst.sides {
            for p in side.pokemon.iter_mut() {
                if p.fainted {
                    continue;
                }
                let len = (p.pp_len as usize).min(4);
                for slot in p.pp.iter_mut().take(len) {
                    if *slot >= 3 {
                        *slot = 255;
                    }
                }
            }
        }
    }

    if mask_hp_bits != 0 {
        for (s, side) in dst.sides.iter_mut().enumerate() {
            for (i, p) in side.pokemon.iter_mut().enumerate() {
                if p.fainted {
                    continue;
                }
                if (mask_hp_bits & (1u16 << (s * 6 + i))) != 0 {
                    p.hp = 0;
                    p.hp_dist = None;
                }
            }
        }
    }

    if mask_protect_bits != 0 {
        for (s, side) in dst.sides.iter_mut().enumerate() {
            for (i, p) in side.pokemon.iter_mut().enumerate() {
                if (mask_protect_bits & (1u16 << (s * 6 + i))) != 0 {
                    p.protect_streak = 0;
                }
            }
        }
    }

    if mask_equal_tailwind {
        dst.sides[0].tailwind_turns = 0;
        dst.sides[1].tailwind_turns = 0;
    }
    if mask_inert_terrain {
        dst.field.terrain = crate::context::TerrainId::None;
        dst.field.terrain_turns = 0;
    }
}

/// Clone + canonicalize, then apply the same feature masks as `canonicalStateKey`.
pub fn canonical_masked_state(
    ctx: &StaticContext,
    state: &PersistentState,
    mask_pp: bool,
    mask_hp_bits: u16,
    mask_protect_bits: u16,
    mask_equal_tailwind: bool,
    mask_inert_terrain: bool,
) -> PersistentState {
    let mut st = PersistentState::default();
    canonical_masked_state_into(
        ctx,
        state,
        &mut st,
        mask_pp,
        mask_hp_bits,
        mask_protect_bits,
        mask_equal_tailwind,
        mask_inert_terrain,
    );
    st
}

impl MonotoneAnalyzer {
    /// Mirrors `monotoneSignature` in `src/engine/adapter.ts`.
    pub fn monotone_signature(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
    ) -> Option<MonotoneSignature> {
        if !matches!(state.phase, crate::state::BattlePhase::Turn) {
            return None;
        }
        let mut mask_hp_bits = 0u16;
        let mut vec: SmallVec<[i16; 12]> = SmallVec::new();
        let mut s0_count = 0u8;
        let mut s1_count = 0u8;
        let mut s0_hp = 0u16;
        let mut s1_hp = 0u16;

        for s in 0..2 {
            let team = &state.sides[s].pokemon;
            for (i, p) in team.iter().enumerate() {
                if p.fainted {
                    continue;
                }
                if p.hp_dist.is_some() {
                    return None;
                }
                if self.classify_poke_hp(ctx, state, s, i, p.hp) == AxisMonoMode::Unconditional {
                    mask_hp_bits |= 1u16 << (s * 6 + i);
                    if s == 0 {
                        vec.push(p.hp as i16);
                        s0_count += 1;
                        s0_hp = p.hp;
                    } else {
                        vec.push(-(p.hp as i16));
                        s1_count += 1;
                        s1_hp = p.hp;
                    }
                }
            }
        }
        if vec.is_empty() {
            return None;
        }
        let group_key = canonical_masked_state(ctx, state, false, mask_hp_bits, 0, false, false);
        let group_hash = fx_hash(&group_key);
        if s0_count <= 1 && s1_count <= 1 {
            let h1 = if s0_count == 1 {
                Some(s0_hp as i16)
            } else {
                None
            };
            let h2 = if s1_count == 1 {
                Some(s1_hp as i16)
            } else {
                None
            };
            let kind = match (h1.is_some(), h2.is_some()) {
                (true, true) => MonotoneKind::TwoD,
                (true, false) => MonotoneKind::H1,
                (false, true) => MonotoneKind::H2,
                (false, false) => return None,
            };
            return Some(MonotoneSignature {
                group_key,
                group_hash,
                kind,
                h1,
                h2,
                vec: SmallVec::new(),
            });
        }
        Some(MonotoneSignature {
            group_key,
            group_hash,
            kind: MonotoneKind::ND,
            h1: None,
            h2: None,
            vec,
        })
    }

    /// Mirrors `ppSignature` in `src/engine/adapter.ts`.
    pub fn pp_signature(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
    ) -> Option<PpSignature> {
        if !self.pp_linear_safe || !matches!(state.phase, crate::state::BattlePhase::Turn) {
            return None;
        }
        let mut pp: SmallVec<[u8; 24]> = SmallVec::new();
        for s in 0..2 {
            for p in &state.sides[s].pokemon {
                if p.fainted {
                    continue;
                }
                if p.hp_dist.is_some() {
                    return None;
                }
                let len = (p.pp_len as usize).min(4);
                for &v in &p.pp[..len] {
                    pp.push(v);
                }
            }
        }
        let group_key = canonical_masked_state(ctx, state, true, 0, 0, false, false);
        let group_hash = fx_hash(&group_key);
        Some(PpSignature {
            group_key,
            group_hash,
            pp,
            max_pp_loss_per_turn: self.max_pp_loss_per_turn,
        })
    }

    /// Mirrors `jointMonoPpSignature` in `src/engine/adapter.ts`.
    pub fn joint_mono_pp_signature(
        &self,
        ctx: &StaticContext,
        state: &PersistentState,
    ) -> Option<JointMonoPpSignature> {
        if !self.pp_linear_safe || !matches!(state.phase, crate::state::BattlePhase::Turn) {
            return None;
        }
        let mut pp: SmallVec<[u8; 24]> = SmallVec::new();
        let mut vec: SmallVec<[i16; 12]> = SmallVec::new();
        let mut sides: SmallVec<[u8; 12]> = SmallVec::new();
        let mut bits: SmallVec<[u16; 12]> = SmallVec::new();
        let mut modes: SmallVec<[u8; 12]> = SmallVec::new();
        let mut mask_hp_bits = 0u16;
        let mut mode_tag = 0u32;
        let mut turn0_mask = 0u16;

        for s in 0..2 {
            let side = &state.sides[s];
            for sl in 0..(side.active_len as usize).min(2) {
                let idx = side.active[sl];
                if idx >= 0 {
                    let idx = idx as usize;
                    let has_fake_out = self
                        .mon_has_fake_out
                        .get(s)
                        .and_then(|v| v.get(idx))
                        .copied()
                        .unwrap_or(false);
                    if idx < side.pokemon.len()
                        && !side.pokemon[idx].fainted
                        && side.pokemon[idx].active_turns == 0
                        && has_fake_out
                    {
                        turn0_mask |= 1u16 << (s * 6 + idx);
                    }
                }
            }
            for i in 0..side.pokemon.len() {
                let p = &side.pokemon[i];
                if p.fainted {
                    continue;
                }
                if p.hp_dist.is_some() {
                    return None;
                }
                let len = (p.pp_len as usize).min(4);
                for &v in &p.pp[..len] {
                    pp.push(v);
                }
                let mode = self.classify_poke_hp(ctx, state, s, i, p.hp);
                if mode == AxisMonoMode::Opaque {
                    continue;
                }
                if mode != AxisMonoMode::Unconditional
                    && self
                        .mon_has_endure
                        .get(s)
                        .and_then(|v| v.get(i))
                        .copied()
                        .unwrap_or(false)
                {
                    continue;
                }
                let mode_num = match mode {
                    AxisMonoMode::Unconditional => 0u8,
                    AxisMonoMode::NoDrainOpp => 1u8,
                    AxisMonoMode::NoAllAdjSelf => 3u8,
                    _ => 2u8,
                };
                let bit = 1u16 << (s * 6 + i);
                mask_hp_bits |= bit;
                mode_tag = mode_tag * 5 + (mode_num as u32 + 1);
                vec.push(if s == 0 { p.hp as i16 } else { -(p.hp as i16) });
                sides.push(s as u8);
                bits.push(bit);
                modes.push(mode_num);
            }
        }
        if vec.is_empty() || pp.is_empty() {
            return None;
        }
        let state_key = canonical_masked_state(ctx, state, true, mask_hp_bits, 0, false, false);
        let group_key = JointGroupKey {
            state: state_key,
            mask_hp_bits,
            mode_tag,
            turn0_mask,
        };
        let group_hash = fx_hash(&group_key);
        Some(JointMonoPpSignature {
            group_key,
            group_hash,
            vec,
            sides,
            bits,
            modes,
            pp,
            max_pp_loss_per_turn: self.max_pp_loss_per_turn,
        })
    }
}
