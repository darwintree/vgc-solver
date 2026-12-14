//! `vgc_core` — Concurrent-native Rust battle engine & bounded game-tree solver core.
//!
//! Milestone 0 provides:
//! - Immutable `StaticContext` (`context`)
//! - Split `PersistentState` vs `TurnScratch` (`state`)
//! - Versioned little-endian binary ABI (`abi`)
//! - Raw Node-API v8 C-ABI FFI bridge (`napi_bridge`)

pub mod abi;
pub mod abi_solver;
pub mod context;
pub mod engine;
pub mod napi_bridge;
pub mod solver;
pub mod state;

#[cfg(test)]
mod tests {
    use crate::abi::{
        decode_persistent_state, decode_static_context, encode_persistent_state,
        encode_static_context, AbiError, ABI_MAGIC, ABI_VERSION, PAYLOAD_PERSISTENT_STATE,
        PAYLOAD_STATIC_CONTEXT,
    };
    use crate::context::{
        ability_flag, check_admission, feature_bit, move_flag, AbilitySpec, GameType,
        ItemArchetype, ItemSpec, MoveCategory, MoveSecondarySpec, MoveSpec, MoveSpecialKind,
        MoveTargetType, RulesetConfig, RulesetId, StaticContext, StaticFormeData,
        StaticPokemonData, StaticSideData, StaticStats, StatusId, TerrainId, TypeId, WeatherId,
    };
    use crate::state::{
        BattlePhase, FieldState, FutureMoveSlot, HpDist, HpEntry, PendingQueuedAction,
        PendingSwitchSlot, PersistentState, PokemonState, SideState, TurnScratch,
    };

    fn sample_ability(id_hash: u64) -> AbilitySpec {
        let mut flags = [0u64; 3];
        flags[0] |= 1u64 << ability_flag::INTIMIDATE;
        flags[1] |= 1u64 << (ability_flag::DEFIANT - 64);
        flags[2] |= 1u64 << (ability_flag::COMMANDER - 128);
        AbilitySpec {
            id_hash,
            supported: true,
            feature_bits: feature_bit::INTIMIDATE | feature_bit::DEFIANT,
            opt_flags: 0b0010_0101,
            opt_hp_threshold: 2,
            sets_weather: WeatherId::Sun,
            sets_terrain: TerrainId::Grassy,
            speed_double_weather: WeatherId::Rain,
            speed_double_terrain: TerrainId::Electric,
            evasion_weather: WeatherId::Sand,
            pinch_type: TypeId::Water,
            offense_type_boost_type: TypeId::Electric,
            offense_type_boost_mult: 5325.0,
            offense_type_boost_den: 4096,
            ate_type: TypeId::Dragon,
            immune_type: TypeId::Ground,
            immune_boost_stat: 2,
            immune_boost_stages: 1,
            embody_aspect_stat: 0,
            contact_status: StatusId::Par,
            contact_status_chance: 30,
            status_immune: 255,
            flags,
        }
    }

    fn sample_item(id_hash: u64) -> ItemSpec {
        ItemSpec {
            id_hash,
            archetype: ItemArchetype::SitrusBerry,
            supported: true,
            removable: true,
            feature_bits: feature_bit::SITRUS_BERRY,
            opt_flags: 0b0000_0001,
            affected_type: TypeId::None,
            cures_status: 0,
            seed_terrain: TerrainId::None,
            seed_stat: 0,
            extended_weather: WeatherId::None,
            is_berry: true,
            fling_power: 10,
            fling_status: StatusId::None,
            fling_volatile: 0,
        }
    }

    fn sample_move(id_hash: u64, special_kind: MoveSpecialKind) -> MoveSpec {
        MoveSpec {
            id_hash,
            move_type: TypeId::Fire,
            category: MoveCategory::Physical,
            base_power: 120,
            accuracy: 100,
            priority: 0,
            pp: 24,
            max_pp: 24,
            crit_ratio: 1,
            target: MoveTargetType::Normal,
            flags: move_flag::CONTACT | move_flag::PROTECTABLE,
            volatile_status: 0,
            fixed_damage_kind: 0,
            fixed_damage_value: 0,
            multihit_min: 0,
            multihit_max: 0,
            has_self_boosts: false,
            self_boosts: [0; 7],
            has_target_boosts: false,
            target_boosts: [0; 7],
            status_inflict: StatusId::None,
            secondaries: vec![MoveSecondarySpec {
                chance: 10,
                status: StatusId::Brn,
                volatile_status: 0,
                has_boosts: false,
                boosts: [0; 7],
                has_self_boosts: false,
                self_boosts: [0; 7],
            }],
            recoil_num: 33,
            recoil_den: 100,
            drain_num: 0,
            drain_den: 0,
            sets_weather: WeatherId::None,
            sets_terrain: TerrainId::None,
            special_kind,
            opt_hp_monotone: 1,
            opt_flags: 0,
        }
    }

    fn sample_context() -> StaticContext {
        let mut type_chart = [0i8; 18 * 18];
        type_chart[(TypeId::Fire as usize) * 18 + (TypeId::Grass as usize)] = 1;
        type_chart[(TypeId::Normal as usize) * 18 + (TypeId::Ghost as usize)] = -99;

        let poke = StaticPokemonData {
            species_id_hash: 0x1111_2222_3333_4444,
            level: 50,
            gender: 1,
            base_atk: 115,
            base_types: [TypeId::Fire, TypeId::Dark],
            weight_hg: 830,
            max_hp: 202,
            stats: StaticStats {
                atk: 135,
                def: 110,
                spa: 90,
                spd: 110,
                spe: 80,
            },
            ability_spec: sample_ability(0xaaaa),
            item_spec: sample_item(0xbbbb),
            item_removable: true,
            mega_forme: Some(StaticFormeData {
                species_id_hash: 0x5555_6666,
                types: [TypeId::Fire, TypeId::Dragon],
                weight_hg: 1105,
                stats: StaticStats {
                    atk: 180,
                    def: 130,
                    spa: 150,
                    spd: 105,
                    spe: 120,
                },
                ability_spec: sample_ability(0xcccc),
            }),
            alt_formes: vec![],
            moves: vec![
                sample_move(0x101, MoveSpecialKind::Standard),
                sample_move(0x102, MoveSpecialKind::Protect),
            ],
        };

        StaticContext {
            ruleset: RulesetConfig {
                id: RulesetId::Champions,
                paralysis_chance: 0.125,
                sleep_duration_count: 2,
                sleep_durations: [(2, 1.0 / 3.0), (3, 2.0 / 3.0), (0, 0.0), (0, 0.0)],
                freeze_thaw_chance: 0.25,
                freeze_max_turns: 3,
                trick_room_negates_speed: true,
                mega_evolution_enabled: true,
                protect_bypass_multiplier: 0.25,
                healer_chance: 0.5,
                flash_fire_persists_on_ability_change: true,
                stalwart_bypasses_sub: true,
                toxic_boost_multiplier: 2.0,
                last_resort_disables_in_selection: true,
                commander_redirects_attacks: true,
            },
            game_type: GameType::Doubles,
            active_count: 2,
            trunc_bits: true,
            feature_mask: feature_bit::PROTECT_STALL | feature_bit::MEGA,
            track_spa_boost: [false, true],
            track_spd_boost: [true, false],
            type_chart,
            sides: [
                StaticSideData {
                    team: vec![poke.clone(), poke.clone()],
                },
                StaticSideData {
                    team: vec![poke.clone(), poke],
                },
            ],
            struggle_move: sample_move(0x999, MoveSpecialKind::Struggle),
        }
    }

    fn sample_state() -> PersistentState {
        let mut hp_dist = HpDist::new();
        hp_dist.push(HpEntry {
            hp: 120,
            prob: 0.25,
        });
        hp_dist.push(HpEntry {
            hp: 135,
            prob: 0.75,
        });

        let p0 = PokemonState {
            hp: 120,
            hp_dist: Some(Box::new(hp_dist)),
            pp_len: 2,
            pp: [16, 10, 0, 0],
            status: StatusId::Brn,
            boosts: [-1, 0, 2, 0, 1, 0, 0],
            item_active: true,
            protect_streak: 1,
            last_move_idx: 0,
            ..PokemonState::default()
        };
        let p1 = PokemonState {
            hp: 202,
            pp_len: 2,
            pp: [24, 16, 0, 0],
            item_active: true,
            ..PokemonState::default()
        };

        let make_side = || SideState {
            active_len: 2,
            active: [0, 1],
            tailwind_turns: 3,
            future_moves: [
                Some(FutureMoveSlot {
                    turns: 2,
                    source_side: 0,
                    source_idx: 1,
                    move_id_hash: 0xdead_beef,
                }),
                None,
            ],
            pokemon: vec![p0.clone(), p1.clone()],
            ..SideState::default()
        };

        PersistentState {
            field: FieldState {
                weather: WeatherId::Sun,
                weather_turns: 4,
                terrain: TerrainId::Grassy,
                terrain_turns: 5,
                trick_room_turns: 3,
                ..FieldState::default()
            },
            sides: [make_side(), make_side()],
            phase: BattlePhase::Switch {
                pending_slots: vec![PendingSwitchSlot {
                    side: 0,
                    slot: 1,
                    revive: false,
                    baton_pass: true,
                    shed_tail_hp: 50,
                }],
                remaining_actions: vec![PendingQueuedAction {
                    side: 1,
                    slot: 0,
                    move_index: 1,
                    mega: true,
                    target_side: Some(0),
                    target_slot: Some(0),
                    priority: 0,
                    speed: 142,
                    sub_order: 0,
                }],
                needs_end_of_turn: true,
            },
        }
    }

    #[test]
    fn abi_round_trip_context_and_state() {
        let ctx = sample_context();
        let ctx_bytes = encode_static_context(&ctx);
        let decoded_ctx = decode_static_context(&ctx_bytes).expect("decode context");
        assert_eq!(ctx, decoded_ctx);
        assert_eq!(ctx_bytes, encode_static_context(&decoded_ctx));
        assert_eq!(
            decoded_ctx.type_effectiveness(TypeId::Fire, TypeId::Grass),
            1
        );
        assert_eq!(
            decoded_ctx.type_effectiveness(TypeId::Normal, TypeId::Ghost),
            -99
        );
        assert!(decoded_ctx.sides[0].team[0]
            .ability_spec
            .has_flag(ability_flag::INTIMIDATE));
        assert!(decoded_ctx.sides[0].team[0]
            .ability_spec
            .has_flag(ability_flag::COMMANDER));

        let state = sample_state();
        let state_bytes = encode_persistent_state(&state);
        let decoded_state = decode_persistent_state(&state_bytes).expect("decode state");
        assert_eq!(state, decoded_state);
        assert_eq!(state_bytes, encode_persistent_state(&decoded_state));

        let adm = check_admission(&decoded_ctx);
        assert!(!adm.supported);
        assert!(!adm.reason.is_empty());

        let mut scratch = TurnScratch::new();
        scratch.sides[0].wide_guard = true;
        scratch.clear();
        assert!(!scratch.sides[0].wide_guard);
    }

    #[test]
    fn canonicalization_zeroes_unobserved_feature_bits() {
        let ctx = sample_context();
        // Note: sample_context has PROTECT_STALL and MEGA set,
        // but SIDE0_LAST_MOVE_IDX, TIMES_ATTACKED, TAUNT, HAZARDS are CLEAR.
        // Also track_spa_boost[0] is false, track_spd_boost[1] is false.
        let base = sample_state();
        let h_base = base.canonical_hash(&ctx);

        let mut mutated_unobserved = base.clone();
        mutated_unobserved.sides[0].pokemon[0].last_move_idx = 3;
        mutated_unobserved.sides[0].pokemon[0].times_attacked = 4;
        mutated_unobserved.sides[0].pokemon[0].taunt_turns = 2;
        mutated_unobserved.sides[0].pokemon[0].boosts[2] = 6; // SpA untracked on side 0
        mutated_unobserved.sides[1].pokemon[0].boosts[3] = -2; // SpD untracked on side 1
        mutated_unobserved.sides[0].stealth_rock = true; // HAZARDS untracked
        assert_eq!(h_base, mutated_unobserved.canonical_hash(&ctx));

        // Mutating an observed field MUST change the canonical hash.
        let mut mutated_hp = base.clone();
        mutated_hp.sides[0].pokemon[1].hp -= 1;
        assert_ne!(h_base, mutated_hp.canonical_hash(&ctx));

        let mut mutated_protect = base.clone();
        mutated_protect.sides[0].pokemon[0].protect_streak = 2;
        assert_ne!(h_base, mutated_protect.canonical_hash(&ctx));

        // Ended states with the same winner hash identically regardless of remaining HP.
        let mut ended1 = base.clone();
        ended1.phase = BattlePhase::Ended { winner: 0 };
        let mut ended2 = mutated_hp;
        ended2.phase = BattlePhase::Ended { winner: 0 };
        assert_eq!(ended1.canonical_hash(&ctx), ended2.canonical_hash(&ctx));
    }

    #[test]
    fn abi_rejects_malformed_buffers_without_panicking() {
        assert_eq!(
            decode_static_context(&[]).unwrap_err(),
            AbiError::UnexpectedEof {
                needed: 4,
                remaining: 0
            }
        );
        assert_eq!(
            decode_static_context(b"BAD!1234").unwrap_err(),
            AbiError::BadMagic
        );

        assert_eq!(ABI_VERSION, 2);
        let mut bad_ver = Vec::new();
        bad_ver.extend_from_slice(&ABI_MAGIC);
        bad_ver.extend_from_slice(&(ABI_VERSION + 1).to_le_bytes());
        bad_ver.push(PAYLOAD_STATIC_CONTEXT);
        bad_ver.push(0);
        assert_eq!(
            decode_static_context(&bad_ver).unwrap_err(),
            AbiError::UnsupportedVersion(ABI_VERSION + 1)
        );

        let ctx_bytes = encode_static_context(&sample_context());
        // Wrong payload kind
        assert_eq!(
            decode_persistent_state(&ctx_bytes).unwrap_err(),
            AbiError::WrongPayloadKind {
                expected: PAYLOAD_PERSISTENT_STATE,
                got: PAYLOAD_STATIC_CONTEXT,
            }
        );

        // Truncated at every single prefix length must return Err, never panic.
        for len in 0..ctx_bytes.len() {
            assert!(decode_static_context(&ctx_bytes[..len]).is_err());
        }

        // Trailing byte rejected
        let mut with_extra = ctx_bytes.clone();
        with_extra.push(0x42);
        assert_eq!(
            decode_static_context(&with_extra).unwrap_err(),
            AbiError::TrailingBytes(1)
        );

        let state_bytes = encode_persistent_state(&sample_state());
        for len in 0..state_bytes.len() {
            assert!(decode_persistent_state(&state_bytes[..len]).is_err());
        }
    }
}
