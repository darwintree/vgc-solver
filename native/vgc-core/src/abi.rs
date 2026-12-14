//! Versioned little-endian binary ABI (`ABI_VERSION = 2`, magic `b"VGCN"`).
//! All decoders perform strict bounds and enum validation and never panic on malformed input.

use std::fmt;

use crate::context::{
    AbilitySpec, GameType, ItemArchetype, ItemSpec, MoveCategory, MoveSecondarySpec, MoveSpec,
    MoveSpecialKind, MoveTargetType, RulesetConfig, RulesetId, StaticContext, StaticFormeData,
    StaticPokemonData, StaticSideData, StaticStats, StatusId, TerrainId, TypeId, WeatherId,
};
use crate::state::{
    BattlePhase, FieldState, FutureMoveSlot, HpDist, HpEntry, PendingQueuedAction,
    PendingSwitchSlot, PersistentState, PokemonState, SideAction, SideState, SlotAction,
};

pub const ABI_MAGIC: [u8; 4] = *b"VGCN";
pub const ABI_VERSION: u16 = 2;

pub const PAYLOAD_STATIC_CONTEXT: u8 = 1;
pub const PAYLOAD_PERSISTENT_STATE: u8 = 2;
pub const PAYLOAD_SIDE_ACTION: u8 = 3;
pub const PAYLOAD_SIDE_ACTION_LIST: u8 = 4;

const MAX_TEAM_SIZE: usize = 6;
const MAX_MOVES: usize = 4;
const MAX_ALT_FORMES: usize = 16;
const MAX_SECONDARIES: usize = 16;
const MAX_HP_DIST: usize = 1024;
const MAX_PENDING_SLOTS: usize = 8;
const MAX_PENDING_ACTIONS: usize = 16;
const MAX_SIDE_ACTION_SLOTS: usize = 2;
const MAX_SIDE_ACTION_LIST: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiError {
    InvalidValue(&'static str),
    BadMagic,
    UnsupportedVersion(u16),
    WrongPayloadKind {
        expected: u8,
        got: u8,
    },
    UnexpectedEof {
        needed: usize,
        remaining: usize,
    },
    InvalidEnum {
        field: &'static str,
        value: u32,
    },
    LimitExceeded {
        field: &'static str,
        value: usize,
        max: usize,
    },
    TrailingBytes(usize),
}

impl fmt::Display for AbiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidValue(field) => write!(f, "Invalid value for {field}"),
            Self::BadMagic => write!(f, "Invalid ABI magic (expected VGCN)"),
            Self::UnsupportedVersion(v) => {
                write!(
                    f,
                    "Unsupported ABI version {} (expected {})",
                    v, ABI_VERSION
                )
            }
            Self::WrongPayloadKind { expected, got } => {
                write!(f, "Wrong payload kind: expected {}, got {}", expected, got)
            }
            Self::UnexpectedEof { needed, remaining } => {
                write!(
                    f,
                    "Unexpected EOF: needed {} bytes, {} remaining",
                    needed, remaining
                )
            }
            Self::InvalidEnum { field, value } => {
                write!(f, "Invalid enum value {} for {}", value, field)
            }
            Self::LimitExceeded { field, value, max } => {
                write!(f, "Limit exceeded for {}: {} > {}", field, value, max)
            }
            Self::TrailingBytes(n) => write!(f, "Unexpected {} trailing bytes", n),
        }
    }
}

impl std::error::Error for AbiError {}

pub struct BinaryWriter {
    buf: Vec<u8>,
}

impl BinaryWriter {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.buf
    }

    #[inline]
    pub fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    #[inline]
    pub fn write_i8(&mut self, v: i8) {
        self.buf.push(v as u8);
    }

    #[inline]
    pub fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    #[inline]
    pub fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub(crate) fn write_header(&mut self, payload_kind: u8) {
        self.write_bytes(&ABI_MAGIC);
        self.write_u16(ABI_VERSION);
        self.write_u8(payload_kind);
        self.write_u8(0); // reserved
    }
}

pub struct BinaryReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinaryReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    #[inline]
    fn take(&mut self, n: usize) -> Result<&'a [u8], AbiError> {
        let rem = self.remaining();
        if rem < n {
            return Err(AbiError::UnexpectedEof {
                needed: n,
                remaining: rem,
            });
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    #[inline]
    pub fn read_u8(&mut self) -> Result<u8, AbiError> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], AbiError> {
        self.take(n)
    }

    #[inline]
    pub fn read_i8(&mut self) -> Result<i8, AbiError> {
        Ok(self.read_u8()? as i8)
    }

    #[inline]
    pub fn read_bool(&mut self) -> Result<bool, AbiError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(AbiError::InvalidEnum {
                field: "bool",
                value: v as u32,
            }),
        }
    }

    #[inline]
    pub fn read_u16(&mut self) -> Result<u16, AbiError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    pub fn read_i32(&mut self) -> Result<i32, AbiError> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn read_u32(&mut self) -> Result<u32, AbiError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn read_u64(&mut self) -> Result<u64, AbiError> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    pub fn read_f32(&mut self) -> Result<f32, AbiError> {
        let b = self.take(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn read_f64(&mut self) -> Result<f64, AbiError> {
        let b = self.take(8)?;
        Ok(f64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub(crate) fn read_header(&mut self, expected_kind: u8) -> Result<(), AbiError> {
        let magic = self.take(4)?;
        if magic != ABI_MAGIC {
            return Err(AbiError::BadMagic);
        }
        let ver = self.read_u16()?;
        if ver != ABI_VERSION {
            return Err(AbiError::UnsupportedVersion(ver));
        }
        let kind = self.read_u8()?;
        if kind != expected_kind {
            return Err(AbiError::WrongPayloadKind {
                expected: expected_kind,
                got: kind,
            });
        }
        let _reserved = self.read_u8()?;
        Ok(())
    }

    pub(crate) fn ensure_eof(&self) -> Result<(), AbiError> {
        let rem = self.remaining();
        if rem != 0 {
            return Err(AbiError::TrailingBytes(rem));
        }
        Ok(())
    }
}

fn read_type_id(r: &mut BinaryReader, field: &'static str) -> Result<TypeId, AbiError> {
    let v = r.read_u8()?;
    TypeId::from_u8(v).ok_or(AbiError::InvalidEnum {
        field,
        value: v as u32,
    })
}

fn read_status_id(r: &mut BinaryReader, field: &'static str) -> Result<StatusId, AbiError> {
    let v = r.read_u8()?;
    StatusId::from_u8(v).ok_or(AbiError::InvalidEnum {
        field,
        value: v as u32,
    })
}

fn read_weather_id(r: &mut BinaryReader, field: &'static str) -> Result<WeatherId, AbiError> {
    let v = r.read_u8()?;
    WeatherId::from_u8(v).ok_or(AbiError::InvalidEnum {
        field,
        value: v as u32,
    })
}

fn read_terrain_id(r: &mut BinaryReader, field: &'static str) -> Result<TerrainId, AbiError> {
    let v = r.read_u8()?;
    TerrainId::from_u8(v).ok_or(AbiError::InvalidEnum {
        field,
        value: v as u32,
    })
}

fn write_stats(w: &mut BinaryWriter, s: &StaticStats) {
    w.write_u16(s.atk);
    w.write_u16(s.def);
    w.write_u16(s.spa);
    w.write_u16(s.spd);
    w.write_u16(s.spe);
}

fn read_stats(r: &mut BinaryReader) -> Result<StaticStats, AbiError> {
    Ok(StaticStats {
        atk: r.read_u16()?,
        def: r.read_u16()?,
        spa: r.read_u16()?,
        spd: r.read_u16()?,
        spe: r.read_u16()?,
    })
}

fn write_ruleset(w: &mut BinaryWriter, rs: &RulesetConfig) {
    w.write_u8(rs.id as u8);
    w.write_f64(rs.paralysis_chance);
    w.write_u8(rs.sleep_duration_count);
    for i in 0..(rs.sleep_duration_count as usize).min(4) {
        w.write_u8(rs.sleep_durations[i].0);
        w.write_f64(rs.sleep_durations[i].1);
    }
    w.write_f64(rs.freeze_thaw_chance);
    w.write_u8(rs.freeze_max_turns);
    w.write_bool(rs.trick_room_negates_speed);
    w.write_bool(rs.mega_evolution_enabled);
    w.write_f64(rs.protect_bypass_multiplier);
    w.write_f64(rs.healer_chance);
    w.write_bool(rs.flash_fire_persists_on_ability_change);
    w.write_bool(rs.stalwart_bypasses_sub);
    w.write_f64(rs.toxic_boost_multiplier);
    w.write_bool(rs.last_resort_disables_in_selection);
    w.write_bool(rs.commander_redirects_attacks);
}

fn read_ruleset(r: &mut BinaryReader) -> Result<RulesetConfig, AbiError> {
    let id_raw = r.read_u8()?;
    let id = RulesetId::from_u8(id_raw).ok_or(AbiError::InvalidEnum {
        field: "ruleset.id",
        value: id_raw as u32,
    })?;
    let paralysis_chance = r.read_f64()?;
    let sleep_duration_count = r.read_u8()?;
    if sleep_duration_count as usize > 4 {
        return Err(AbiError::LimitExceeded {
            field: "ruleset.sleep_duration_count",
            value: sleep_duration_count as usize,
            max: 4,
        });
    }
    let mut sleep_durations = [(0u8, 0.0f64); 4];
    for item in sleep_durations
        .iter_mut()
        .take(sleep_duration_count as usize)
    {
        let turns = r.read_u8()?;
        let prob = r.read_f64()?;
        *item = (turns, prob);
    }
    Ok(RulesetConfig {
        id,
        paralysis_chance,
        sleep_duration_count,
        sleep_durations,
        freeze_thaw_chance: r.read_f64()?,
        freeze_max_turns: r.read_u8()?,
        trick_room_negates_speed: r.read_bool()?,
        mega_evolution_enabled: r.read_bool()?,
        protect_bypass_multiplier: r.read_f64()?,
        healer_chance: r.read_f64()?,
        flash_fire_persists_on_ability_change: r.read_bool()?,
        stalwart_bypasses_sub: r.read_bool()?,
        toxic_boost_multiplier: r.read_f64()?,
        last_resort_disables_in_selection: r.read_bool()?,
        commander_redirects_attacks: r.read_bool()?,
    })
}

fn write_ability_spec(w: &mut BinaryWriter, ab: &AbilitySpec) {
    w.write_u64(ab.id_hash);
    w.write_bool(ab.supported);
    w.write_u64(ab.feature_bits);
    w.write_u8(ab.opt_flags);
    w.write_u8(ab.opt_hp_threshold);
    w.write_u8(ab.sets_weather as u8);
    w.write_u8(ab.sets_terrain as u8);
    w.write_u8(ab.speed_double_weather as u8);
    w.write_u8(ab.speed_double_terrain as u8);
    w.write_u8(ab.evasion_weather as u8);
    w.write_u8(ab.pinch_type as u8);
    w.write_u8(ab.offense_type_boost_type as u8);
    w.write_f32(ab.offense_type_boost_mult);
    w.write_u16(ab.offense_type_boost_den);
    w.write_u8(ab.ate_type as u8);
    w.write_u8(ab.immune_type as u8);
    w.write_u8(ab.immune_boost_stat);
    w.write_i8(ab.immune_boost_stages);
    w.write_u8(ab.embody_aspect_stat);
    w.write_u8(ab.contact_status as u8);
    w.write_u8(ab.contact_status_chance);
    w.write_u8(ab.status_immune);
    w.write_u64(ab.flags[0]);
    w.write_u64(ab.flags[1]);
    w.write_u64(ab.flags[2]);
}

fn read_ability_spec(r: &mut BinaryReader) -> Result<AbilitySpec, AbiError> {
    Ok(AbilitySpec {
        id_hash: r.read_u64()?,
        supported: r.read_bool()?,
        feature_bits: r.read_u64()?,
        opt_flags: r.read_u8()?,
        opt_hp_threshold: r.read_u8()?,
        sets_weather: read_weather_id(r, "ability.sets_weather")?,
        sets_terrain: read_terrain_id(r, "ability.sets_terrain")?,
        speed_double_weather: read_weather_id(r, "ability.speed_double_weather")?,
        speed_double_terrain: read_terrain_id(r, "ability.speed_double_terrain")?,
        evasion_weather: read_weather_id(r, "ability.evasion_weather")?,
        pinch_type: read_type_id(r, "ability.pinch_type")?,
        offense_type_boost_type: read_type_id(r, "ability.offense_type_boost_type")?,
        offense_type_boost_mult: r.read_f32()?,
        offense_type_boost_den: r.read_u16()?,
        ate_type: read_type_id(r, "ability.ate_type")?,
        immune_type: read_type_id(r, "ability.immune_type")?,
        immune_boost_stat: r.read_u8()?,
        immune_boost_stages: r.read_i8()?,
        embody_aspect_stat: r.read_u8()?,
        contact_status: read_status_id(r, "ability.contact_status")?,
        contact_status_chance: r.read_u8()?,
        status_immune: r.read_u8()?,
        flags: [r.read_u64()?, r.read_u64()?, r.read_u64()?],
    })
}

fn write_item_spec(w: &mut BinaryWriter, it: &ItemSpec) {
    w.write_u64(it.id_hash);
    w.write_u8(it.archetype as u8);
    w.write_bool(it.supported);
    w.write_bool(it.removable);
    w.write_u64(it.feature_bits);
    w.write_u8(it.opt_flags);
    w.write_u8(it.affected_type as u8);
    w.write_u8(it.cures_status);
    w.write_u8(it.seed_terrain as u8);
    w.write_u8(it.seed_stat);
    w.write_u8(it.extended_weather as u8);
    w.write_bool(it.is_berry);
    w.write_u8(it.fling_power);
    w.write_u8(it.fling_status as u8);
    w.write_u8(it.fling_volatile);
}

fn read_item_spec(r: &mut BinaryReader) -> Result<ItemSpec, AbiError> {
    let id_hash = r.read_u64()?;
    let arch_raw = r.read_u8()?;
    let archetype = ItemArchetype::from_u8(arch_raw).ok_or(AbiError::InvalidEnum {
        field: "item.archetype",
        value: arch_raw as u32,
    })?;
    Ok(ItemSpec {
        id_hash,
        archetype,
        supported: r.read_bool()?,
        removable: r.read_bool()?,
        feature_bits: r.read_u64()?,
        opt_flags: r.read_u8()?,
        affected_type: read_type_id(r, "item.affected_type")?,
        cures_status: r.read_u8()?,
        seed_terrain: read_terrain_id(r, "item.seed_terrain")?,
        seed_stat: r.read_u8()?,
        extended_weather: read_weather_id(r, "item.extended_weather")?,
        is_berry: r.read_bool()?,
        fling_power: r.read_u8()?,
        fling_status: read_status_id(r, "item.fling_status")?,
        fling_volatile: r.read_u8()?,
    })
}

fn write_move_spec(w: &mut BinaryWriter, m: &MoveSpec) {
    w.write_u64(m.id_hash);
    w.write_u8(m.move_type as u8);
    w.write_u8(m.category as u8);
    w.write_u16(m.base_power);
    w.write_u8(m.accuracy);
    w.write_i8(m.priority);
    w.write_u8(m.pp);
    w.write_u8(m.max_pp);
    w.write_u8(m.crit_ratio);
    w.write_u8(m.target as u8);
    w.write_u32(m.flags);
    w.write_u8(m.volatile_status);
    w.write_u8(m.fixed_damage_kind);
    w.write_u16(m.fixed_damage_value);
    w.write_u8(m.multihit_min);
    w.write_u8(m.multihit_max);
    w.write_bool(m.has_self_boosts);
    if m.has_self_boosts {
        for b in m.self_boosts {
            w.write_i8(b);
        }
    }
    w.write_bool(m.has_target_boosts);
    if m.has_target_boosts {
        for b in m.target_boosts {
            w.write_i8(b);
        }
    }
    w.write_u8(m.status_inflict as u8);
    w.write_u8(m.secondaries.len() as u8);
    for sec in &m.secondaries {
        w.write_u8(sec.chance);
        w.write_u8(sec.status as u8);
        w.write_u8(sec.volatile_status);
        w.write_bool(sec.has_boosts);
        if sec.has_boosts {
            for b in sec.boosts {
                w.write_i8(b);
            }
        }
        w.write_bool(sec.has_self_boosts);
        if sec.has_self_boosts {
            for b in sec.self_boosts {
                w.write_i8(b);
            }
        }
    }
    w.write_u8(m.recoil_num);
    w.write_u8(m.recoil_den);
    w.write_u8(m.drain_num);
    w.write_u8(m.drain_den);
    w.write_u8(m.sets_weather as u8);
    w.write_u8(m.sets_terrain as u8);
    w.write_u16(m.special_kind as u16);
    w.write_u8(m.opt_hp_monotone);
    w.write_u8(m.opt_flags);
}

fn read_move_spec(r: &mut BinaryReader) -> Result<MoveSpec, AbiError> {
    let id_hash = r.read_u64()?;
    let move_type = read_type_id(r, "move.type")?;
    let cat_raw = r.read_u8()?;
    let category = MoveCategory::from_u8(cat_raw).ok_or(AbiError::InvalidEnum {
        field: "move.category",
        value: cat_raw as u32,
    })?;
    let base_power = r.read_u16()?;
    let accuracy = r.read_u8()?;
    let priority = r.read_i8()?;
    let pp = r.read_u8()?;
    let max_pp = r.read_u8()?;
    let crit_ratio = r.read_u8()?;
    let tgt_raw = r.read_u8()?;
    let target = MoveTargetType::from_u8(tgt_raw).ok_or(AbiError::InvalidEnum {
        field: "move.target",
        value: tgt_raw as u32,
    })?;
    let flags = r.read_u32()?;
    let volatile_status = r.read_u8()?;
    let fixed_damage_kind = r.read_u8()?;
    let fixed_damage_value = r.read_u16()?;
    let multihit_min = r.read_u8()?;
    let multihit_max = r.read_u8()?;
    let has_self_boosts = r.read_bool()?;
    let mut self_boosts = [0i8; 7];
    if has_self_boosts {
        for b in self_boosts.iter_mut() {
            *b = r.read_i8()?;
        }
    }
    let has_target_boosts = r.read_bool()?;
    let mut target_boosts = [0i8; 7];
    if has_target_boosts {
        for b in target_boosts.iter_mut() {
            *b = r.read_i8()?;
        }
    }
    let status_inflict = read_status_id(r, "move.status_inflict")?;
    let sec_len = r.read_u8()? as usize;
    if sec_len > MAX_SECONDARIES {
        return Err(AbiError::LimitExceeded {
            field: "move.secondaries",
            value: sec_len,
            max: MAX_SECONDARIES,
        });
    }
    let mut secondaries = Vec::with_capacity(sec_len);
    for _ in 0..sec_len {
        let chance = r.read_u8()?;
        let status = read_status_id(r, "secondary.status")?;
        let sec_volatile = r.read_u8()?;
        let has_b = r.read_bool()?;
        let mut b_arr = [0i8; 7];
        if has_b {
            for b in b_arr.iter_mut() {
                *b = r.read_i8()?;
            }
        }
        let has_sb = r.read_bool()?;
        let mut sb_arr = [0i8; 7];
        if has_sb {
            for b in sb_arr.iter_mut() {
                *b = r.read_i8()?;
            }
        }
        secondaries.push(MoveSecondarySpec {
            chance,
            status,
            volatile_status: sec_volatile,
            has_boosts: has_b,
            boosts: b_arr,
            has_self_boosts: has_sb,
            self_boosts: sb_arr,
        });
    }
    let recoil_num = r.read_u8()?;
    let recoil_den = r.read_u8()?;
    let drain_num = r.read_u8()?;
    let drain_den = r.read_u8()?;
    let sets_weather = read_weather_id(r, "move.sets_weather")?;
    let sets_terrain = read_terrain_id(r, "move.sets_terrain")?;
    let sk_raw = r.read_u16()?;
    let special_kind = MoveSpecialKind::from_u16(sk_raw).ok_or(AbiError::InvalidEnum {
        field: "move.special_kind",
        value: sk_raw as u32,
    })?;
    let opt_hp_monotone = r.read_u8()?;
    let opt_flags = r.read_u8()?;

    Ok(MoveSpec {
        id_hash,
        move_type,
        category,
        base_power,
        accuracy,
        priority,
        pp,
        max_pp,
        crit_ratio,
        target,
        flags,
        volatile_status,
        fixed_damage_kind,
        fixed_damage_value,
        multihit_min,
        multihit_max,
        has_self_boosts,
        self_boosts,
        has_target_boosts,
        target_boosts,
        status_inflict,
        secondaries,
        recoil_num,
        recoil_den,
        drain_num,
        drain_den,
        sets_weather,
        sets_terrain,
        special_kind,
        opt_hp_monotone,
        opt_flags,
    })
}

fn write_forme(w: &mut BinaryWriter, f: &StaticFormeData) {
    w.write_u64(f.species_id_hash);
    w.write_u8(f.types[0] as u8);
    w.write_u8(f.types[1] as u8);
    w.write_u16(f.weight_hg);
    write_stats(w, &f.stats);
    write_ability_spec(w, &f.ability_spec);
}

fn read_forme(r: &mut BinaryReader) -> Result<StaticFormeData, AbiError> {
    Ok(StaticFormeData {
        species_id_hash: r.read_u64()?,
        types: [
            read_type_id(r, "forme.types[0]")?,
            read_type_id(r, "forme.types[1]")?,
        ],
        weight_hg: r.read_u16()?,
        stats: read_stats(r)?,
        ability_spec: read_ability_spec(r)?,
    })
}

fn write_static_pokemon(w: &mut BinaryWriter, p: &StaticPokemonData) {
    w.write_u64(p.species_id_hash);
    w.write_u8(p.level);
    w.write_u8(p.gender);
    w.write_u16(p.base_atk);
    w.write_u8(p.base_types[0] as u8);
    w.write_u8(p.base_types[1] as u8);
    w.write_u16(p.weight_hg);
    w.write_u16(p.max_hp);
    write_stats(w, &p.stats);
    write_ability_spec(w, &p.ability_spec);
    write_item_spec(w, &p.item_spec);
    w.write_bool(p.item_removable);
    w.write_bool(p.mega_forme.is_some());
    if let Some(ref mf) = p.mega_forme {
        write_forme(w, mf);
    }
    w.write_u8(p.alt_formes.len() as u8);
    for af in &p.alt_formes {
        write_forme(w, af);
    }
    w.write_u8(p.moves.len() as u8);
    for mv in &p.moves {
        write_move_spec(w, mv);
    }
}

fn read_static_pokemon(r: &mut BinaryReader) -> Result<StaticPokemonData, AbiError> {
    let species_id_hash = r.read_u64()?;
    let level = r.read_u8()?;
    let gender = r.read_u8()?;
    let base_atk = r.read_u16()?;
    let base_types = [
        read_type_id(r, "pokemon.base_types[0]")?,
        read_type_id(r, "pokemon.base_types[1]")?,
    ];
    let weight_hg = r.read_u16()?;
    let max_hp = r.read_u16()?;
    let stats = read_stats(r)?;
    let ability_spec = read_ability_spec(r)?;
    let item_spec = read_item_spec(r)?;
    let item_removable = r.read_bool()?;
    let has_mega = r.read_bool()?;
    let mega_forme = if has_mega { Some(read_forme(r)?) } else { None };
    let alt_len = r.read_u8()? as usize;
    if alt_len > MAX_ALT_FORMES {
        return Err(AbiError::LimitExceeded {
            field: "pokemon.alt_formes",
            value: alt_len,
            max: MAX_ALT_FORMES,
        });
    }
    let mut alt_formes = Vec::with_capacity(alt_len);
    for _ in 0..alt_len {
        alt_formes.push(read_forme(r)?);
    }
    let moves_len = r.read_u8()? as usize;
    if moves_len > MAX_MOVES {
        return Err(AbiError::LimitExceeded {
            field: "pokemon.moves",
            value: moves_len,
            max: MAX_MOVES,
        });
    }
    let mut moves = Vec::with_capacity(moves_len);
    for _ in 0..moves_len {
        moves.push(read_move_spec(r)?);
    }
    Ok(StaticPokemonData {
        species_id_hash,
        level,
        gender,
        base_atk,
        base_types,
        weight_hg,
        max_hp,
        stats,
        ability_spec,
        item_spec,
        item_removable,
        mega_forme,
        alt_formes,
        moves,
    })
}

pub fn encode_static_context(ctx: &StaticContext) -> Vec<u8> {
    let mut w = BinaryWriter::with_capacity(4096);
    w.write_header(PAYLOAD_STATIC_CONTEXT);
    write_ruleset(&mut w, &ctx.ruleset);
    w.write_u8(ctx.game_type as u8);
    w.write_u8(ctx.active_count);
    w.write_bool(ctx.trunc_bits);
    w.write_u64(ctx.feature_mask);
    w.write_bool(ctx.track_spa_boost[0]);
    w.write_bool(ctx.track_spa_boost[1]);
    w.write_bool(ctx.track_spd_boost[0]);
    w.write_bool(ctx.track_spd_boost[1]);
    for &entry in &ctx.type_chart {
        w.write_i8(entry);
    }
    for side in &ctx.sides {
        w.write_u8(side.team.len() as u8);
        for poke in &side.team {
            write_static_pokemon(&mut w, poke);
        }
    }
    write_move_spec(&mut w, &ctx.struggle_move);
    w.into_vec()
}

pub fn decode_static_context(data: &[u8]) -> Result<StaticContext, AbiError> {
    let mut r = BinaryReader::new(data);
    r.read_header(PAYLOAD_STATIC_CONTEXT)?;
    let ruleset = read_ruleset(&mut r)?;
    let gt_raw = r.read_u8()?;
    let game_type = GameType::from_u8(gt_raw).ok_or(AbiError::InvalidEnum {
        field: "ctx.game_type",
        value: gt_raw as u32,
    })?;
    let active_count = r.read_u8()?;
    if active_count != 1 && active_count != 2 {
        return Err(AbiError::InvalidEnum {
            field: "ctx.active_count",
            value: active_count as u32,
        });
    }
    let trunc_bits = r.read_bool()?;
    let feature_mask = r.read_u64()?;
    let track_spa_boost = [r.read_bool()?, r.read_bool()?];
    let track_spd_boost = [r.read_bool()?, r.read_bool()?];

    let mut type_chart = [0i8; 18 * 18];
    for entry in type_chart.iter_mut() {
        *entry = r.read_i8()?;
    }

    let mut sides_vec = Vec::with_capacity(2);
    for _ in 0..2 {
        let team_len = r.read_u8()? as usize;
        if team_len > MAX_TEAM_SIZE {
            return Err(AbiError::LimitExceeded {
                field: "side.team",
                value: team_len,
                max: MAX_TEAM_SIZE,
            });
        }
        let mut team = Vec::with_capacity(team_len);
        for _ in 0..team_len {
            team.push(read_static_pokemon(&mut r)?);
        }
        sides_vec.push(StaticSideData { team });
    }
    let sides: [StaticSideData; 2] = sides_vec.try_into().expect("2 sides");
    let struggle_move = read_move_spec(&mut r)?;
    r.ensure_eof()?;

    Ok(StaticContext {
        ruleset,
        game_type,
        active_count,
        trunc_bits,
        feature_mask,
        track_spa_boost,
        track_spd_boost,
        type_chart,
        sides,
        struggle_move,
    })
}

fn write_pokemon_state(w: &mut BinaryWriter, p: &PokemonState) {
    w.write_u16(p.hp);
    match &p.hp_dist {
        None => w.write_u16(0),
        Some(dist) => {
            w.write_u16(dist.len() as u16);
            for e in dist.iter() {
                w.write_u16(e.hp);
                w.write_f64(e.prob);
            }
        }
    }
    w.write_bool(p.fainted);
    w.write_u8(p.pp_len);
    for i in 0..(p.pp_len as usize).min(4) {
        w.write_u8(p.pp[i]);
    }
    w.write_u8(p.status as u8);
    w.write_u8(p.status_turns);
    for b in p.boosts {
        w.write_i8(b);
    }
    w.write_bool(p.item_active);
    w.write_u8(p.item_override_kind);
    if p.item_override_kind == 2 {
        w.write_u64(p.item_override_hash);
    }
    w.write_u64(p.last_item_id_hash);
    w.write_bool(p.ate_berry);
    w.write_u64(p.cudchew_berry_hash);
    w.write_u8(p.cudchew_turns);
    w.write_bool(p.ability_active);
    w.write_u64(p.ability_override_hash);
    w.write_bool(p.gastro_acid);
    w.write_bool(p.ability_used);
    w.write_bool(p.mega_evolved);
    w.write_i8(p.forme_idx);
    w.write_bool(p.bond_triggered);
    w.write_bool(p.illusion_active);
    w.write_bool(p.disguise_busted);
    w.write_bool(p.protean_used);
    w.write_bool(p.flash_fire_active);
    w.write_bool(p.unburden_active);
    w.write_u16(p.substitute_hp);
    w.write_u8(p.types_override[0] as u8);
    w.write_u8(p.types_override[1] as u8);
    w.write_u8(p.protect_streak);
    w.write_bool(p.must_recharge);
    w.write_u8(p.confusion_turns);
    w.write_i8(p.attract_side);
    w.write_i8(p.attract_slot);
    w.write_u8(p.magnet_rise_turns);
    w.write_u8(p.lock_on_turns);
    w.write_i8(p.lock_on_side);
    w.write_i8(p.lock_on_slot);
    w.write_u8(p.stockpile_layers);
    w.write_i8(p.stockpile_def);
    w.write_i8(p.stockpile_spd);
    w.write_bool(p.power_trick);
    w.write_u8(p.stat_override_mask);
    if p.stat_override_mask != 0 {
        for i in 0..5 {
            if (p.stat_override_mask & (1 << i)) != 0 {
                w.write_u16(p.stat_override[i]);
            }
        }
    }
    w.write_u8(p.used_moves_mask);
    w.write_bool(p.imprison);
    w.write_i8(p.octolock_side);
    w.write_i8(p.octolock_slot);
    w.write_u8(p.uproar_turns);
    w.write_i8(p.encore_move_idx);
    w.write_u8(p.encore_turns);
    w.write_u8(p.taunt_turns);
    w.write_u8(p.throat_chop_turns);
    w.write_i8(p.choice_locked_move_idx);
    w.write_i8(p.disabled_move_idx);
    w.write_u8(p.disabled_turns);
    w.write_bool(p.tormented);
    w.write_i8(p.leech_seed_slot);
    w.write_u8(p.yawn_turns);
    w.write_bool(p.cursed);
    w.write_u8(p.perish_turns);
    w.write_bool(p.trapped);
    w.write_u8(p.partial_trap_turns);
    w.write_bool(p.aqua_ring);
    w.write_bool(p.ingrain);
    w.write_bool(p.smacked_down);
    w.write_bool(p.focus_energy);
    w.write_u8(p.dragon_cheer);
    w.write_bool(p.charged);
    w.write_bool(p.glaive_rush);
    w.write_u8(p.syrup_bomb_turns);
    w.write_bool(p.destiny_bond);
    w.write_bool(p.no_retreat_used);
    w.write_u8(p.times_attacked);
    w.write_bool(p.last_move_failed);
    w.write_i8(p.charging_move_idx);
    w.write_i8(p.locked_move_idx);
    w.write_u8(p.locked_move_duration);
    w.write_u8(p.locked_move_true_duration);
    w.write_u8(p.invulnerable);
    w.write_i8(p.last_move_idx);
    w.write_u64(p.last_move_id_hash);
    w.write_u8(p.last_move_used_type as u8);
    w.write_u8(p.slow_start_turns);
    w.write_bool(p.commanding);
    w.write_bool(p.commanded);
    w.write_i8(p.commanded_source_idx);
    w.write_u8(p.active_turns);
}

fn read_pokemon_state(r: &mut BinaryReader) -> Result<PokemonState, AbiError> {
    let hp = r.read_u16()?;
    let dist_len = r.read_u16()? as usize;
    if dist_len > MAX_HP_DIST {
        return Err(AbiError::LimitExceeded {
            field: "pokemon.hp_dist",
            value: dist_len,
            max: MAX_HP_DIST,
        });
    }
    let hp_dist = if dist_len == 0 {
        None
    } else {
        let mut d = HpDist::with_capacity(dist_len);
        for _ in 0..dist_len {
            let e_hp = r.read_u16()?;
            let e_prob = r.read_f64()?;
            d.push(HpEntry {
                hp: e_hp,
                prob: e_prob,
            });
        }
        Some(Box::new(d))
    };
    let fainted = r.read_bool()?;
    let pp_len = r.read_u8()?;
    if pp_len as usize > MAX_MOVES {
        return Err(AbiError::LimitExceeded {
            field: "pokemon.pp",
            value: pp_len as usize,
            max: MAX_MOVES,
        });
    }
    let mut pp = [0u8; 4];
    for slot in pp.iter_mut().take(pp_len as usize) {
        *slot = r.read_u8()?;
    }
    let status = read_status_id(r, "pokemon.status")?;
    let status_turns = r.read_u8()?;
    let mut boosts = [0i8; 7];
    for b in boosts.iter_mut() {
        *b = r.read_i8()?;
    }
    let item_active = r.read_bool()?;
    let item_override_kind = r.read_u8()?;
    if item_override_kind > 2 {
        return Err(AbiError::InvalidEnum {
            field: "pokemon.item_override_kind",
            value: item_override_kind as u32,
        });
    }
    let item_override_hash = if item_override_kind == 2 {
        r.read_u64()?
    } else {
        0
    };
    let last_item_id_hash = r.read_u64()?;
    let ate_berry = r.read_bool()?;
    let cudchew_berry_hash = r.read_u64()?;
    let cudchew_turns = r.read_u8()?;
    let ability_active = r.read_bool()?;
    let ability_override_hash = r.read_u64()?;
    let gastro_acid = r.read_bool()?;
    let ability_used = r.read_bool()?;
    let mega_evolved = r.read_bool()?;
    let forme_idx = r.read_i8()?;
    let bond_triggered = r.read_bool()?;
    let illusion_active = r.read_bool()?;
    let disguise_busted = r.read_bool()?;
    let protean_used = r.read_bool()?;
    let flash_fire_active = r.read_bool()?;
    let unburden_active = r.read_bool()?;
    let substitute_hp = r.read_u16()?;
    let types_override = [
        read_type_id(r, "pokemon.types_override[0]")?,
        read_type_id(r, "pokemon.types_override[1]")?,
    ];
    let protect_streak = r.read_u8()?;
    let must_recharge = r.read_bool()?;
    let confusion_turns = r.read_u8()?;
    let attract_side = r.read_i8()?;
    let attract_slot = r.read_i8()?;
    let magnet_rise_turns = r.read_u8()?;
    let lock_on_turns = r.read_u8()?;
    let lock_on_side = r.read_i8()?;
    let lock_on_slot = r.read_i8()?;
    let stockpile_layers = r.read_u8()?;
    let stockpile_def = r.read_i8()?;
    let stockpile_spd = r.read_i8()?;
    let power_trick = r.read_bool()?;
    let stat_override_mask = r.read_u8()?;
    let mut stat_override = [0u16; 5];
    if stat_override_mask != 0 {
        for (i, slot) in stat_override.iter_mut().enumerate() {
            if (stat_override_mask & (1 << i)) != 0 {
                *slot = r.read_u16()?;
            }
        }
    }
    let used_moves_mask = r.read_u8()?;
    let imprison = r.read_bool()?;
    let octolock_side = r.read_i8()?;
    let octolock_slot = r.read_i8()?;
    let uproar_turns = r.read_u8()?;
    let encore_move_idx = r.read_i8()?;
    let encore_turns = r.read_u8()?;
    let taunt_turns = r.read_u8()?;
    let throat_chop_turns = r.read_u8()?;
    let choice_locked_move_idx = r.read_i8()?;
    let disabled_move_idx = r.read_i8()?;
    let disabled_turns = r.read_u8()?;
    let tormented = r.read_bool()?;
    let leech_seed_slot = r.read_i8()?;
    let yawn_turns = r.read_u8()?;
    let cursed = r.read_bool()?;
    let perish_turns = r.read_u8()?;
    let trapped = r.read_bool()?;
    let partial_trap_turns = r.read_u8()?;
    let aqua_ring = r.read_bool()?;
    let ingrain = r.read_bool()?;
    let smacked_down = r.read_bool()?;
    let focus_energy = r.read_bool()?;
    let dragon_cheer = r.read_u8()?;
    let charged = r.read_bool()?;
    let glaive_rush = r.read_bool()?;
    let syrup_bomb_turns = r.read_u8()?;
    let destiny_bond = r.read_bool()?;
    let no_retreat_used = r.read_bool()?;
    let times_attacked = r.read_u8()?;
    let last_move_failed = r.read_bool()?;
    let charging_move_idx = r.read_i8()?;
    let locked_move_idx = r.read_i8()?;
    let locked_move_duration = r.read_u8()?;
    let locked_move_true_duration = r.read_u8()?;
    let invulnerable = r.read_u8()?;
    if invulnerable > 4 {
        return Err(AbiError::InvalidEnum {
            field: "pokemon.invulnerable",
            value: invulnerable as u32,
        });
    }
    let last_move_idx = r.read_i8()?;
    let last_move_id_hash = r.read_u64()?;
    let last_move_used_type = read_type_id(r, "pokemon.last_move_used_type")?;
    let slow_start_turns = r.read_u8()?;
    let commanding = r.read_bool()?;
    let commanded = r.read_bool()?;
    let commanded_source_idx = r.read_i8()?;
    let active_turns = r.read_u8()?;

    Ok(PokemonState {
        hp,
        hp_dist,
        fainted,
        pp_len,
        pp,
        status,
        status_turns,
        boosts,
        item_active,
        item_override_kind,
        item_override_hash,
        last_item_id_hash,
        ate_berry,
        cudchew_berry_hash,
        cudchew_turns,
        ability_active,
        ability_override_hash,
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
        substitute_hp,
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
        stat_override,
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
        last_move_id_hash,
        last_move_used_type,
        slow_start_turns,
        commanding,
        commanded,
        commanded_source_idx,
        active_turns,
    })
}

pub fn encode_persistent_state(state: &PersistentState) -> Vec<u8> {
    let mut w = BinaryWriter::with_capacity(1024);
    w.write_header(PAYLOAD_PERSISTENT_STATE);

    // Field
    let f = &state.field;
    w.write_u8(f.weather as u8);
    w.write_u8(f.weather_turns);
    w.write_u8(f.terrain as u8);
    w.write_u8(f.terrain_turns);
    w.write_u8(f.trick_room_turns);
    w.write_u8(f.gravity_turns);
    w.write_u8(f.magic_room_turns);
    w.write_u8(f.wonder_room_turns);
    w.write_u8(f.fairy_lock_turns);
    w.write_u64(f.last_move_id_hash);

    // Sides
    for side in &state.sides {
        w.write_u8(side.active_len);
        for sl in 0..(side.active_len as usize).min(2) {
            w.write_i8(side.active[sl]);
        }
        w.write_bool(side.mega_used);
        w.write_bool(side.stealth_rock);
        w.write_u8(side.spikes);
        w.write_u8(side.toxic_spikes);
        w.write_bool(side.sticky_web);
        w.write_u8(side.tailwind_turns);
        w.write_u8(side.reflect_turns);
        w.write_u8(side.light_screen_turns);
        w.write_u8(side.aurora_veil_turns);
        w.write_u8(side.safeguard_turns);
        for sl in 0..(side.active_len as usize).min(2) {
            w.write_u8(side.wish_turns[sl]);
            w.write_u16(side.wish_hp[sl]);
            w.write_bool(side.healing_wish[sl]);
            match side.future_moves[sl] {
                None => w.write_bool(false),
                Some(fm) => {
                    w.write_bool(true);
                    w.write_u8(fm.turns);
                    w.write_u8(fm.source_side);
                    w.write_u8(fm.source_idx);
                    w.write_u64(fm.move_id_hash);
                }
            }
        }
        w.write_u8(side.pokemon.len() as u8);
        for p in &side.pokemon {
            write_pokemon_state(&mut w, p);
        }
    }

    // Phase
    match &state.phase {
        BattlePhase::Turn => w.write_u8(0),
        BattlePhase::Switch {
            pending_slots,
            remaining_actions,
            needs_end_of_turn,
        } => {
            w.write_u8(1);
            w.write_u8(pending_slots.len() as u8);
            for ps in pending_slots {
                w.write_u8(ps.side);
                w.write_u8(ps.slot);
                w.write_bool(ps.revive);
                w.write_bool(ps.baton_pass);
                w.write_u16(ps.shed_tail_hp);
            }
            w.write_u8(remaining_actions.len() as u8);
            for ra in remaining_actions {
                w.write_u8(ra.side);
                w.write_u8(ra.slot);
                w.write_i8(ra.move_index);
                w.write_bool(ra.mega);
                w.write_i8(ra.target_side.map(|v| v as i8).unwrap_or(-1));
                w.write_i8(ra.target_slot.map(|v| v as i8).unwrap_or(-1));
                w.write_i8(ra.priority);
                w.write_i32(ra.speed);
                w.write_u8(ra.sub_order);
            }
            w.write_bool(*needs_end_of_turn);
        }
        BattlePhase::Ended { winner } => {
            w.write_u8(2);
            w.write_u8(*winner);
        }
    }

    w.into_vec()
}

pub fn decode_persistent_state(data: &[u8]) -> Result<PersistentState, AbiError> {
    let mut r = BinaryReader::new(data);
    r.read_header(PAYLOAD_PERSISTENT_STATE)?;

    let field = FieldState {
        weather: read_weather_id(&mut r, "field.weather")?,
        weather_turns: r.read_u8()?,
        terrain: read_terrain_id(&mut r, "field.terrain")?,
        terrain_turns: r.read_u8()?,
        trick_room_turns: r.read_u8()?,
        gravity_turns: r.read_u8()?,
        magic_room_turns: r.read_u8()?,
        wonder_room_turns: r.read_u8()?,
        fairy_lock_turns: r.read_u8()?,
        last_move_id_hash: r.read_u64()?,
    };

    let mut sides_vec = Vec::with_capacity(2);
    for _ in 0..2 {
        let active_len = r.read_u8()?;
        if active_len != 1 && active_len != 2 {
            return Err(AbiError::InvalidEnum {
                field: "side.active_len",
                value: active_len as u32,
            });
        }
        let mut active = [-1i8; 2];
        for slot in active.iter_mut().take(active_len as usize) {
            *slot = r.read_i8()?;
        }
        let mega_used = r.read_bool()?;
        let stealth_rock = r.read_bool()?;
        let spikes = r.read_u8()?;
        let toxic_spikes = r.read_u8()?;
        let sticky_web = r.read_bool()?;
        let tailwind_turns = r.read_u8()?;
        let reflect_turns = r.read_u8()?;
        let light_screen_turns = r.read_u8()?;
        let aurora_veil_turns = r.read_u8()?;
        let safeguard_turns = r.read_u8()?;

        let mut wish_turns = [0u8; 2];
        let mut wish_hp = [0u16; 2];
        let mut healing_wish = [false; 2];
        let mut future_moves = [None; 2];
        for sl in 0..active_len as usize {
            wish_turns[sl] = r.read_u8()?;
            wish_hp[sl] = r.read_u16()?;
            healing_wish[sl] = r.read_bool()?;
            let has_fm = r.read_bool()?;
            if has_fm {
                future_moves[sl] = Some(FutureMoveSlot {
                    turns: r.read_u8()?,
                    source_side: r.read_u8()?,
                    source_idx: r.read_u8()?,
                    move_id_hash: r.read_u64()?,
                });
            }
        }

        let team_len = r.read_u8()? as usize;
        if team_len > MAX_TEAM_SIZE {
            return Err(AbiError::LimitExceeded {
                field: "side.pokemon",
                value: team_len,
                max: MAX_TEAM_SIZE,
            });
        }
        let mut pokemon = Vec::with_capacity(team_len);
        for _ in 0..team_len {
            pokemon.push(read_pokemon_state(&mut r)?);
        }

        sides_vec.push(SideState {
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
        });
    }
    let sides: [SideState; 2] = sides_vec.try_into().expect("2 sides");

    let phase_kind = r.read_u8()?;
    let phase = match phase_kind {
        0 => BattlePhase::Turn,
        1 => {
            let ps_len = r.read_u8()? as usize;
            if ps_len > MAX_PENDING_SLOTS {
                return Err(AbiError::LimitExceeded {
                    field: "phase.pending_slots",
                    value: ps_len,
                    max: MAX_PENDING_SLOTS,
                });
            }
            let mut pending_slots = Vec::with_capacity(ps_len);
            for _ in 0..ps_len {
                pending_slots.push(PendingSwitchSlot {
                    side: r.read_u8()?,
                    slot: r.read_u8()?,
                    revive: r.read_bool()?,
                    baton_pass: r.read_bool()?,
                    shed_tail_hp: r.read_u16()?,
                });
            }
            let ra_len = r.read_u8()? as usize;
            if ra_len > MAX_PENDING_ACTIONS {
                return Err(AbiError::LimitExceeded {
                    field: "phase.remaining_actions",
                    value: ra_len,
                    max: MAX_PENDING_ACTIONS,
                });
            }
            let mut remaining_actions = Vec::with_capacity(ra_len);
            for _ in 0..ra_len {
                let side = r.read_u8()?;
                let slot = r.read_u8()?;
                let move_index = r.read_i8()?;
                let mega = r.read_bool()?;
                let ts_raw = r.read_i8()?;
                let tsl_raw = r.read_i8()?;
                let priority = r.read_i8()?;
                let speed = r.read_i32()?;
                let sub_order = r.read_u8()?;
                remaining_actions.push(PendingQueuedAction {
                    side,
                    slot,
                    move_index,
                    mega,
                    target_side: if ts_raw >= 0 {
                        Some(ts_raw as u8)
                    } else {
                        None
                    },
                    target_slot: if tsl_raw >= 0 {
                        Some(tsl_raw as u8)
                    } else {
                        None
                    },
                    priority,
                    speed,
                    sub_order,
                });
            }
            let needs_end_of_turn = r.read_bool()?;
            BattlePhase::Switch {
                pending_slots,
                remaining_actions,
                needs_end_of_turn,
            }
        }
        2 => {
            let winner = r.read_u8()?;
            if winner > 2 {
                return Err(AbiError::InvalidEnum {
                    field: "phase.winner",
                    value: winner as u32,
                });
            }
            BattlePhase::Ended { winner }
        }
        v => {
            return Err(AbiError::InvalidEnum {
                field: "phase.kind",
                value: v as u32,
            })
        }
    };

    r.ensure_eof()?;

    Ok(PersistentState {
        field,
        sides,
        phase,
    })
}

pub(crate) fn write_side_action_body(w: &mut BinaryWriter, action: &SideAction) {
    w.write_u8(action.len() as u8);
    for slot_act in action.iter() {
        match *slot_act {
            SlotAction::Move {
                slot,
                move_index,
                mega,
                target_side,
                target_slot,
            } => {
                w.write_u8(0);
                w.write_u8(slot);
                w.write_i8(move_index);
                w.write_bool(mega);
                w.write_i8(target_side.map(|v| v as i8).unwrap_or(-1));
                w.write_i8(target_slot.map(|v| v as i8).unwrap_or(-1));
            }
            SlotAction::Switch { slot, bench_index } => {
                w.write_u8(1);
                w.write_u8(slot);
                w.write_u8(bench_index);
            }
            SlotAction::Pass { slot } => {
                w.write_u8(2);
                w.write_u8(slot);
            }
        }
    }
}

pub(crate) fn read_side_action_body(r: &mut BinaryReader) -> Result<SideAction, AbiError> {
    let count = r.read_u8()? as usize;
    if count > MAX_SIDE_ACTION_SLOTS {
        return Err(AbiError::LimitExceeded {
            field: "side_action.slots",
            value: count,
            max: MAX_SIDE_ACTION_SLOTS,
        });
    }
    let mut out = SideAction::new();
    for _ in 0..count {
        let kind = r.read_u8()?;
        let slot = r.read_u8()?;
        match kind {
            0 => {
                let move_index = r.read_i8()?;
                let mega = r.read_bool()?;
                let ts_raw = r.read_i8()?;
                let tsl_raw = r.read_i8()?;
                out.push(SlotAction::Move {
                    slot,
                    move_index,
                    mega,
                    target_side: if ts_raw >= 0 {
                        Some(ts_raw as u8)
                    } else {
                        None
                    },
                    target_slot: if tsl_raw >= 0 {
                        Some(tsl_raw as u8)
                    } else {
                        None
                    },
                });
            }
            1 => {
                let bench_index = r.read_u8()?;
                out.push(SlotAction::Switch { slot, bench_index });
            }
            2 => {
                out.push(SlotAction::Pass { slot });
            }
            v => {
                return Err(AbiError::InvalidEnum {
                    field: "slot_action.kind",
                    value: v as u32,
                });
            }
        }
    }
    Ok(out)
}

pub fn encode_side_action(action: &SideAction) -> Vec<u8> {
    let mut w = BinaryWriter::with_capacity(32);
    w.write_header(PAYLOAD_SIDE_ACTION);
    write_side_action_body(&mut w, action);
    w.into_vec()
}

pub fn decode_side_action(data: &[u8]) -> Result<SideAction, AbiError> {
    let mut r = BinaryReader::new(data);
    r.read_header(PAYLOAD_SIDE_ACTION)?;
    let action = read_side_action_body(&mut r)?;
    r.ensure_eof()?;
    Ok(action)
}

pub fn encode_side_action_list(actions: &[SideAction]) -> Vec<u8> {
    let mut w = BinaryWriter::with_capacity(16 + actions.len() * 14);
    w.write_header(PAYLOAD_SIDE_ACTION_LIST);
    w.write_u16(actions.len() as u16);
    for act in actions {
        write_side_action_body(&mut w, act);
    }
    w.into_vec()
}

pub fn decode_side_action_list(data: &[u8]) -> Result<Vec<SideAction>, AbiError> {
    let mut r = BinaryReader::new(data);
    r.read_header(PAYLOAD_SIDE_ACTION_LIST)?;
    let len = r.read_u16()? as usize;
    if len > MAX_SIDE_ACTION_LIST {
        return Err(AbiError::LimitExceeded {
            field: "side_action_list.len",
            value: len,
            max: MAX_SIDE_ACTION_LIST,
        });
    }
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        out.push(read_side_action_body(&mut r)?);
    }
    r.ensure_eof()?;
    Ok(out)
}
