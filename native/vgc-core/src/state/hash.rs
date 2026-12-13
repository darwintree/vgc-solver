//! Word-packed `Hash` and branchless word-packed `PartialEq` for `PokemonState`,
//! `FieldState`, and `SideState`.
//!
//! All implementations are 100% safe Rust (zero `unsafe`) and destructure every
//! field exhaustively so adding a field causes a compile-time error until updated.

use std::hash::{Hash, Hasher};

use super::{FieldState, PokemonState, SideState};

impl PokemonState {
    #[inline(always)]
    fn pack_words(&self) -> [u64; 18] {
        let Self {
            hp_dist,
            item_override_hash,
            last_item_id_hash,
            cudchew_berry_hash,
            ability_override_hash,
            last_move_id_hash,
            hp,
            substitute_hp,
            stat_override,
            fainted,
            pp_len,
            pp,
            status,
            status_turns,
            boosts,
            item_active,
            item_override_kind,
            ate_berry,
            cudchew_turns,
            ability_active,
            gastro_acid,
            ability_used,
            mega_evolved,
            forme_idx,
            bond_triggered,
            illusion_active,
            disguise_busted,
            protean_used,
            flash_fire_active,
            unburden_active,
            types_override,
            protect_streak,
            must_recharge,
            confusion_turns,
            attract_side,
            attract_slot,
            magnet_rise_turns,
            lock_on_turns,
            lock_on_side,
            lock_on_slot,
            stockpile_layers,
            stockpile_def,
            stockpile_spd,
            power_trick,
            stat_override_mask,
            used_moves_mask,
            imprison,
            octolock_side,
            octolock_slot,
            uproar_turns,
            encore_move_idx,
            encore_turns,
            taunt_turns,
            throat_chop_turns,
            choice_locked_move_idx,
            disabled_move_idx,
            disabled_turns,
            tormented,
            leech_seed_slot,
            yawn_turns,
            cursed,
            perish_turns,
            trapped,
            partial_trap_turns,
            aqua_ring,
            ingrain,
            smacked_down,
            focus_energy,
            dragon_cheer,
            charged,
            glaive_rush,
            syrup_bomb_turns,
            destiny_bond,
            no_retreat_used,
            times_attacked,
            last_move_failed,
            charging_move_idx,
            locked_move_idx,
            locked_move_duration,
            locked_move_true_duration,
            invulnerable,
            last_move_idx,
            last_move_used_type,
            slow_start_turns,
            commanding,
            commanded,
            commanded_source_idx,
            active_turns,
        } = self;

        let w0 = u64::from_ne_bytes([
            *fainted as u8,
            *pp_len,
            pp[0],
            pp[1],
            pp[2],
            pp[3],
            *status as u8,
            *status_turns,
        ]);
        let w1 = u64::from_ne_bytes([
            boosts[0] as u8,
            boosts[1] as u8,
            boosts[2] as u8,
            boosts[3] as u8,
            boosts[4] as u8,
            boosts[5] as u8,
            boosts[6] as u8,
            *item_active as u8,
        ]);
        let w2 = u64::from_ne_bytes([
            *item_override_kind,
            *ate_berry as u8,
            *cudchew_turns,
            *ability_active as u8,
            *gastro_acid as u8,
            *ability_used as u8,
            *mega_evolved as u8,
            *forme_idx as u8,
        ]);
        let w3 = u64::from_ne_bytes([
            *bond_triggered as u8,
            *illusion_active as u8,
            *disguise_busted as u8,
            *protean_used as u8,
            *flash_fire_active as u8,
            *unburden_active as u8,
            types_override[0] as u8,
            types_override[1] as u8,
        ]);
        let w4 = u64::from_ne_bytes([
            *protect_streak,
            *must_recharge as u8,
            *confusion_turns,
            *attract_side as u8,
            *attract_slot as u8,
            *magnet_rise_turns,
            *lock_on_turns,
            *lock_on_side as u8,
        ]);
        let w5 = u64::from_ne_bytes([
            *lock_on_slot as u8,
            *stockpile_layers,
            *stockpile_def as u8,
            *stockpile_spd as u8,
            *power_trick as u8,
            *stat_override_mask,
            *used_moves_mask,
            *imprison as u8,
        ]);
        let w6 = u64::from_ne_bytes([
            *octolock_side as u8,
            *octolock_slot as u8,
            *uproar_turns,
            *encore_move_idx as u8,
            *encore_turns,
            *taunt_turns,
            *throat_chop_turns,
            *choice_locked_move_idx as u8,
        ]);
        let w7 = u64::from_ne_bytes([
            *disabled_move_idx as u8,
            *disabled_turns,
            *tormented as u8,
            *leech_seed_slot as u8,
            *yawn_turns,
            *cursed as u8,
            *perish_turns,
            *trapped as u8,
        ]);
        let w8 = u64::from_ne_bytes([
            *partial_trap_turns,
            *aqua_ring as u8,
            *ingrain as u8,
            *smacked_down as u8,
            *focus_energy as u8,
            *dragon_cheer,
            *charged as u8,
            *glaive_rush as u8,
        ]);
        let w9 = u64::from_ne_bytes([
            *syrup_bomb_turns,
            *destiny_bond as u8,
            *no_retreat_used as u8,
            *times_attacked,
            *last_move_failed as u8,
            *charging_move_idx as u8,
            *locked_move_idx as u8,
            *locked_move_duration,
        ]);
        let w10 = u64::from_ne_bytes([
            *locked_move_true_duration,
            *invulnerable,
            *last_move_idx as u8,
            *last_move_used_type as u8,
            *slow_start_turns,
            *commanding as u8,
            *commanded as u8,
            *commanded_source_idx as u8,
        ]);
        let w11 = (*hp as u64)
            | ((*substitute_hp as u64) << 16)
            | ((stat_override[0] as u64) << 32)
            | ((*active_turns as u64) << 48)
            | ((hp_dist.is_some() as u64) << 56);
        let w12 = (stat_override[1] as u64)
            | ((stat_override[2] as u64) << 16)
            | ((stat_override[3] as u64) << 32)
            | ((stat_override[4] as u64) << 48);

        [
            w0,
            w1,
            w2,
            w3,
            w4,
            w5,
            w6,
            w7,
            w8,
            w9,
            w10,
            w11,
            w12,
            *item_override_hash,
            *last_item_id_hash,
            *cudchew_berry_hash,
            *ability_override_hash,
            *last_move_id_hash,
        ]
    }
}

impl Hash for PokemonState {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        if self.fainted {
            // Canonical fainted Pokemon all share identical default fields.
            // Satisfies `a == b => hash(a) == hash(b)` unconditionally.
            state.write_u8(1);
            return;
        }
        for w in self.pack_words() {
            state.write_u64(w);
        }
        if let Some(dist) = &self.hp_dist {
            dist.hash(state);
        }
    }
}

impl PartialEq for PokemonState {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        // Fast-reject on high-entropy fields first before scanning rarely-set flags.
        if self.fainted != other.fainted
            || self.hp != other.hp
            || self.pp != other.pp
            || self.status != other.status
            || self.boosts != other.boosts
            || self.protect_streak != other.protect_streak
            || self.item_active != other.item_active
            || self.ability_active != other.ability_active
        {
            return false;
        }
        // Exhaustive destructure in struct field order so LLVM can merge adjacent
        // scalar comparisons into wide 64/128-bit loads without byte-packing overhead.
        let Self {
            hp_dist,
            item_override_hash,
            last_item_id_hash,
            cudchew_berry_hash,
            ability_override_hash,
            last_move_id_hash,
            hp: _,
            substitute_hp,
            stat_override,
            fainted: _,
            pp_len,
            pp: _,
            status: _,
            status_turns,
            boosts: _,
            item_active: _,
            item_override_kind,
            ate_berry,
            cudchew_turns,
            ability_active: _,
            gastro_acid,
            ability_used,
            mega_evolved,
            forme_idx,
            bond_triggered,
            illusion_active,
            disguise_busted,
            protean_used,
            flash_fire_active,
            unburden_active,
            types_override,
            protect_streak: _,
            must_recharge,
            confusion_turns,
            attract_side,
            attract_slot,
            magnet_rise_turns,
            lock_on_turns,
            lock_on_side,
            lock_on_slot,
            stockpile_layers,
            stockpile_def,
            stockpile_spd,
            power_trick,
            stat_override_mask,
            used_moves_mask,
            imprison,
            octolock_side,
            octolock_slot,
            uproar_turns,
            encore_move_idx,
            encore_turns,
            taunt_turns,
            throat_chop_turns,
            choice_locked_move_idx,
            disabled_move_idx,
            disabled_turns,
            tormented,
            leech_seed_slot,
            yawn_turns,
            cursed,
            perish_turns,
            trapped,
            partial_trap_turns,
            aqua_ring,
            ingrain,
            smacked_down,
            focus_energy,
            dragon_cheer,
            charged,
            glaive_rush,
            syrup_bomb_turns,
            destiny_bond,
            no_retreat_used,
            times_attacked,
            last_move_failed,
            charging_move_idx,
            locked_move_idx,
            locked_move_duration,
            locked_move_true_duration,
            invulnerable,
            last_move_idx,
            last_move_used_type,
            slow_start_turns,
            commanding,
            commanded,
            commanded_source_idx,
            active_turns,
        } = self;

        *item_override_hash == other.item_override_hash
            && *last_item_id_hash == other.last_item_id_hash
            && *cudchew_berry_hash == other.cudchew_berry_hash
            && *ability_override_hash == other.ability_override_hash
            && *last_move_id_hash == other.last_move_id_hash
            && *substitute_hp == other.substitute_hp
            && *stat_override == other.stat_override
            && *pp_len == other.pp_len
            && *status_turns == other.status_turns
            && *item_override_kind == other.item_override_kind
            && *ate_berry == other.ate_berry
            && *cudchew_turns == other.cudchew_turns
            && *gastro_acid == other.gastro_acid
            && *ability_used == other.ability_used
            && *mega_evolved == other.mega_evolved
            && *forme_idx == other.forme_idx
            && *bond_triggered == other.bond_triggered
            && *illusion_active == other.illusion_active
            && *disguise_busted == other.disguise_busted
            && *protean_used == other.protean_used
            && *flash_fire_active == other.flash_fire_active
            && *unburden_active == other.unburden_active
            && *types_override == other.types_override
            && *must_recharge == other.must_recharge
            && *confusion_turns == other.confusion_turns
            && *attract_side == other.attract_side
            && *attract_slot == other.attract_slot
            && *magnet_rise_turns == other.magnet_rise_turns
            && *lock_on_turns == other.lock_on_turns
            && *lock_on_side == other.lock_on_side
            && *lock_on_slot == other.lock_on_slot
            && *stockpile_layers == other.stockpile_layers
            && *stockpile_def == other.stockpile_def
            && *stockpile_spd == other.stockpile_spd
            && *power_trick == other.power_trick
            && *stat_override_mask == other.stat_override_mask
            && *used_moves_mask == other.used_moves_mask
            && *imprison == other.imprison
            && *octolock_side == other.octolock_side
            && *octolock_slot == other.octolock_slot
            && *uproar_turns == other.uproar_turns
            && *encore_move_idx == other.encore_move_idx
            && *encore_turns == other.encore_turns
            && *taunt_turns == other.taunt_turns
            && *throat_chop_turns == other.throat_chop_turns
            && *choice_locked_move_idx == other.choice_locked_move_idx
            && *disabled_move_idx == other.disabled_move_idx
            && *disabled_turns == other.disabled_turns
            && *tormented == other.tormented
            && *leech_seed_slot == other.leech_seed_slot
            && *yawn_turns == other.yawn_turns
            && *cursed == other.cursed
            && *perish_turns == other.perish_turns
            && *trapped == other.trapped
            && *partial_trap_turns == other.partial_trap_turns
            && *aqua_ring == other.aqua_ring
            && *ingrain == other.ingrain
            && *smacked_down == other.smacked_down
            && *focus_energy == other.focus_energy
            && *dragon_cheer == other.dragon_cheer
            && *charged == other.charged
            && *glaive_rush == other.glaive_rush
            && *syrup_bomb_turns == other.syrup_bomb_turns
            && *destiny_bond == other.destiny_bond
            && *no_retreat_used == other.no_retreat_used
            && *times_attacked == other.times_attacked
            && *last_move_failed == other.last_move_failed
            && *charging_move_idx == other.charging_move_idx
            && *locked_move_idx == other.locked_move_idx
            && *locked_move_duration == other.locked_move_duration
            && *locked_move_true_duration == other.locked_move_true_duration
            && *invulnerable == other.invulnerable
            && *last_move_idx == other.last_move_idx
            && *last_move_used_type == other.last_move_used_type
            && *slow_start_turns == other.slow_start_turns
            && *commanding == other.commanding
            && *commanded == other.commanded
            && *commanded_source_idx == other.commanded_source_idx
            && *active_turns == other.active_turns
            && *hp_dist == other.hp_dist
    }
}

impl FieldState {
    #[inline(always)]
    fn pack_words(&self) -> (u64, u64, u8) {
        let Self {
            weather,
            weather_turns,
            terrain,
            terrain_turns,
            trick_room_turns,
            gravity_turns,
            magic_room_turns,
            wonder_room_turns,
            fairy_lock_turns,
            last_move_id_hash,
        } = self;
        let w0 = u64::from_ne_bytes([
            *weather as u8,
            *weather_turns,
            *terrain as u8,
            *terrain_turns,
            *trick_room_turns,
            *gravity_turns,
            *magic_room_turns,
            *wonder_room_turns,
        ]);
        (w0, *last_move_id_hash, *fairy_lock_turns)
    }
}

impl Hash for FieldState {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let (w0, last_move_id_hash, fairy_lock_turns) = self.pack_words();
        state.write_u64(w0);
        state.write_u8(fairy_lock_turns);
        state.write_u64(last_move_id_hash);
    }
}

impl SideState {
    #[inline(always)]
    fn pack_words(&self) -> [u64; 3] {
        let Self {
            active_len,
            active,
            mega_used,
            stealth_rock,
            spikes,
            toxic_spikes,
            sticky_web,
            tailwind_turns,
            reflect_turns,
            light_screen_turns,
            aurora_veil_turns,
            safeguard_turns,
            wish_turns,
            wish_hp,
            healing_wish,
            future_moves,
            pokemon,
        } = self;
        let w0 = u64::from_ne_bytes([
            *active_len,
            active[0] as u8,
            active[1] as u8,
            *mega_used as u8,
            *stealth_rock as u8,
            *spikes,
            *toxic_spikes,
            *sticky_web as u8,
        ]);
        let w1 = u64::from_ne_bytes([
            *tailwind_turns,
            *reflect_turns,
            *light_screen_turns,
            *aurora_veil_turns,
            *safeguard_turns,
            wish_turns[0],
            wish_turns[1],
            ((healing_wish[0] as u8) | ((healing_wish[1] as u8) << 1))
                | ((future_moves[0].is_some() as u8) << 2)
                | ((future_moves[1].is_some() as u8) << 3),
        ]);
        let w2 = (wish_hp[0] as u64)
            | ((wish_hp[1] as u64) << 16)
            | ((pokemon.len() as u64) << 32);
        [w0, w1, w2]
    }
}

impl Hash for SideState {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        for w in self.pack_words() {
            state.write_u64(w);
        }
        if let Some(fm) = &self.future_moves[0] {
            fm.hash(state);
        }
        if let Some(fm) = &self.future_moves[1] {
            fm.hash(state);
        }
        for p in &self.pokemon {
            p.hash(state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::HpEntry;
    use rustc_hash::FxHasher;

    fn hash_of<T: Hash>(v: &T) -> u64 {
        let mut h = FxHasher::default();
        v.hash(&mut h);
        h.finish()
    }

    #[test]
    fn word_packed_eq_detects_single_field_changes_and_matches_hash() {
        let base = PokemonState::default();
        let mut changed = base.clone();
        assert_eq!(base, changed);
        assert_eq!(hash_of(&base), hash_of(&changed));

        // Flip fields spread across different packed words (w0..w12 + hashes + hp_dist).
        changed.slow_start_turns = 2;
        assert_ne!(base, changed);
        changed.slow_start_turns = 0;
        changed.stat_override[4] = 150;
        assert_ne!(base, changed);
        changed.stat_override[4] = 0;
        changed.last_move_id_hash = 42;
        assert_ne!(base, changed);
        changed.last_move_id_hash = 0;
        changed.hp_dist = Some(Box::new(smallvec::smallvec![HpEntry { hp: 50, prob: 1.0 }]));
        assert_ne!(base, changed);

        let f0 = FieldState::default();
        let mut f1 = f0;
        assert_eq!(f0, f1);
        f1.fairy_lock_turns = 1;
        assert_ne!(f0, f1);

        let s0 = SideState::default();
        let mut s1 = s0.clone();
        assert_eq!(s0, s1);
        s1.wish_hp[1] = 80;
        assert_ne!(s0, s1);
    }
}
