//! Zero-allocation state copy helpers that reuse `Vec<PokemonState>` and
//! `Box<HpDist>` heap allocations and skip cloning `hp_dist` when active HP is
//! about to be masked.
//!
//! Uses exhaustive struct destructuring so the compiler catches any newly added
//! field on `PokemonState` or `SideState`.

use super::{BattlePhase, PersistentState, PokemonState, SideState};

impl PokemonState {
    #[inline]
    fn copy_scalars_from(&mut self, src: &Self) {
        let Self {
            hp_dist: _,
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
        } = src;
        self.item_override_hash = *item_override_hash;
        self.last_item_id_hash = *last_item_id_hash;
        self.cudchew_berry_hash = *cudchew_berry_hash;
        self.ability_override_hash = *ability_override_hash;
        self.last_move_id_hash = *last_move_id_hash;
        self.hp = *hp;
        self.substitute_hp = *substitute_hp;
        self.stat_override = *stat_override;
        self.fainted = *fainted;
        self.pp_len = *pp_len;
        self.pp = *pp;
        self.status = *status;
        self.status_turns = *status_turns;
        self.boosts = *boosts;
        self.item_active = *item_active;
        self.item_override_kind = *item_override_kind;
        self.ate_berry = *ate_berry;
        self.cudchew_turns = *cudchew_turns;
        self.ability_active = *ability_active;
        self.gastro_acid = *gastro_acid;
        self.ability_used = *ability_used;
        self.mega_evolved = *mega_evolved;
        self.forme_idx = *forme_idx;
        self.bond_triggered = *bond_triggered;
        self.illusion_active = *illusion_active;
        self.disguise_busted = *disguise_busted;
        self.protean_used = *protean_used;
        self.flash_fire_active = *flash_fire_active;
        self.unburden_active = *unburden_active;
        self.types_override = *types_override;
        self.protect_streak = *protect_streak;
        self.must_recharge = *must_recharge;
        self.confusion_turns = *confusion_turns;
        self.attract_side = *attract_side;
        self.attract_slot = *attract_slot;
        self.magnet_rise_turns = *magnet_rise_turns;
        self.lock_on_turns = *lock_on_turns;
        self.lock_on_side = *lock_on_side;
        self.lock_on_slot = *lock_on_slot;
        self.stockpile_layers = *stockpile_layers;
        self.stockpile_def = *stockpile_def;
        self.stockpile_spd = *stockpile_spd;
        self.power_trick = *power_trick;
        self.stat_override_mask = *stat_override_mask;
        self.used_moves_mask = *used_moves_mask;
        self.imprison = *imprison;
        self.octolock_side = *octolock_side;
        self.octolock_slot = *octolock_slot;
        self.uproar_turns = *uproar_turns;
        self.encore_move_idx = *encore_move_idx;
        self.encore_turns = *encore_turns;
        self.taunt_turns = *taunt_turns;
        self.throat_chop_turns = *throat_chop_turns;
        self.choice_locked_move_idx = *choice_locked_move_idx;
        self.disabled_move_idx = *disabled_move_idx;
        self.disabled_turns = *disabled_turns;
        self.tormented = *tormented;
        self.leech_seed_slot = *leech_seed_slot;
        self.yawn_turns = *yawn_turns;
        self.cursed = *cursed;
        self.perish_turns = *perish_turns;
        self.trapped = *trapped;
        self.partial_trap_turns = *partial_trap_turns;
        self.aqua_ring = *aqua_ring;
        self.ingrain = *ingrain;
        self.smacked_down = *smacked_down;
        self.focus_energy = *focus_energy;
        self.dragon_cheer = *dragon_cheer;
        self.charged = *charged;
        self.glaive_rush = *glaive_rush;
        self.syrup_bomb_turns = *syrup_bomb_turns;
        self.destiny_bond = *destiny_bond;
        self.no_retreat_used = *no_retreat_used;
        self.times_attacked = *times_attacked;
        self.last_move_failed = *last_move_failed;
        self.charging_move_idx = *charging_move_idx;
        self.locked_move_idx = *locked_move_idx;
        self.locked_move_duration = *locked_move_duration;
        self.locked_move_true_duration = *locked_move_true_duration;
        self.invulnerable = *invulnerable;
        self.last_move_idx = *last_move_idx;
        self.last_move_used_type = *last_move_used_type;
        self.slow_start_turns = *slow_start_turns;
        self.commanding = *commanding;
        self.commanded = *commanded;
        self.commanded_source_idx = *commanded_source_idx;
        self.active_turns = *active_turns;
    }

    /// Copies `src` into `self`, reusing `self.hp_dist`'s `Box` allocation when both are `Some`.
    #[inline]
    pub fn copy_from(&mut self, src: &Self) {
        self.copy_scalars_from(src);
        match (&mut self.hp_dist, &src.hp_dist) {
            (Some(dst_box), Some(src_box)) => dst_box.clone_from(src_box),
            (dst, Some(src_box)) => *dst = Some(src_box.clone()),
            (dst, None) => {
                if dst.is_some() {
                    *dst = None;
                }
            }
        }
    }

    /// Copies all scalar fields of `src` into `self` and clears `hp_dist` without allocating.
    #[inline]
    pub fn copy_from_without_hp_dist(&mut self, src: &Self) {
        self.copy_scalars_from(src);
        if self.hp_dist.is_some() {
            self.hp_dist = None;
        }
    }
}

impl SideState {
    /// Copies `src` into `self`, reusing `self.pokemon`'s heap buffer. When
    /// `mask_active_hp` is true, alive active slots skip cloning `hp_dist` and
    /// have `hp` zeroed immediately.
    #[inline]
    pub fn copy_from_masked(&mut self, src: &Self, mask_active_hp: bool) {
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
        } = src;
        self.active_len = *active_len;
        self.active = *active;
        self.mega_used = *mega_used;
        self.stealth_rock = *stealth_rock;
        self.spikes = *spikes;
        self.toxic_spikes = *toxic_spikes;
        self.sticky_web = *sticky_web;
        self.tailwind_turns = *tailwind_turns;
        self.reflect_turns = *reflect_turns;
        self.light_screen_turns = *light_screen_turns;
        self.aurora_veil_turns = *aurora_veil_turns;
        self.safeguard_turns = *safeguard_turns;
        self.wish_turns = *wish_turns;
        self.wish_hp = *wish_hp;
        self.healing_wish = *healing_wish;
        self.future_moves = *future_moves;

        let active_n = (*active_len as usize).min(2);
        let a0 = if active_n > 0 { active[0] } else { -1 };
        let a1 = if active_n > 1 { active[1] } else { -1 };
        let n = pokemon.len();
        if self.pokemon.len() > n {
            self.pokemon.truncate(n);
        } else if self.pokemon.len() < n {
            self.pokemon.resize_with(n, PokemonState::default);
        }
        for (i, (dst, src_p)) in self.pokemon.iter_mut().zip(pokemon.iter()).enumerate() {
            let is_active = mask_active_hp && !src_p.fainted && (i as i8 == a0 || i as i8 == a1);
            if is_active {
                dst.copy_from_without_hp_dist(src_p);
                dst.hp = 0;
            } else {
                dst.copy_from(src_p);
            }
        }
    }
}

impl PersistentState {
    /// Copies `src` into `self`, reusing both sides' `pokemon` buffers and
    /// optionally masking alive active HP/HpDist without allocating `Box<HpDist>`.
    #[inline]
    pub fn copy_from_masked(&mut self, src: &Self, mask_active_hp: bool) {
        let mask = mask_active_hp && !matches!(src.phase, BattlePhase::Ended { .. });
        self.field = src.field;
        self.sides[0].copy_from_masked(&src.sides[0], mask);
        self.sides[1].copy_from_masked(&src.sides[1], mask);
        self.phase.clone_from(&src.phase);
    }
}
