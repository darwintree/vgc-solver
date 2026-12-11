import {Dex} from '@pkmn/sim';
import {loadMetalBackend, type MetalBackend, type MetalDispatchTiming, type MetalSharedBuffer} from './metal-backend';

export const TYPE_NAMES = [
  'Normal',
  'Fire',
  'Water',
  'Electric',
  'Grass',
  'Ice',
  'Fighting',
  'Poison',
  'Ground',
  'Flying',
  'Psychic',
  'Bug',
  'Rock',
  'Ghost',
  'Dragon',
  'Dark',
  'Steel',
  'Fairy',
] as const;

export const TYPE_NONE = 255;

const TYPE_TO_ID = new Map<string, number>(TYPE_NAMES.map((t, i) => [t, i]));

export function typeNameToId(name: string | undefined | null): number {
  if (!name) return TYPE_NONE;
  return TYPE_TO_ID.get(name) ?? TYPE_NONE;
}

export const WEATHER_NONE = 0;
export const WEATHER_SUN = 1;
export const WEATHER_RAIN = 2;
export const WEATHER_SAND = 3;
export const WEATHER_SNOW = 4;

export const TERRAIN_NONE = 0;
export const TERRAIN_ELECTRIC = 1;
export const TERRAIN_GRASSY = 2;
export const TERRAIN_MISTY = 3;
export const TERRAIN_PSYCHIC = 4;

export const DMG_FLAG_PHYSICAL = 1 << 0;
export const DMG_FLAG_CRIT = 1 << 1;
export const DMG_FLAG_SPREAD = 1 << 2;
export const DMG_FLAG_BURNED_PHYS = 1 << 3;
export const DMG_FLAG_SCREEN = 1 << 4;
export const DMG_FLAG_DOUBLES = 1 << 5;
export const DMG_FLAG_MULTISCALE = 1 << 6;
export const DMG_FLAG_FILTER = 1 << 7;
export const DMG_FLAG_SNIPER = 1 << 8;
export const DMG_FLAG_TINTED_LENS = 1 << 9;
export const DMG_FLAG_ADAPTABILITY = 1 << 10;
export const DMG_FLAG_LIFE_ORB = 1 << 11;
export const DMG_FLAG_EXPERT_BELT = 1 << 12;
export const DMG_FLAG_RESIST_BERRY = 1 << 13;
export const DMG_FLAG_ATK_GROUNDED = 1 << 14;
export const DMG_FLAG_DEF_GROUNDED = 1 << 15;
export const DMG_FLAG_HUGE_POWER = 1 << 16;
export const DMG_FLAG_GUTS = 1 << 17;
export const DMG_FLAG_CHOICE_OFFENSE = 1 << 18;
export const DMG_FLAG_ASSAULT_VEST = 1 << 19;
export const DMG_FLAG_THICK_FAT = 1 << 20;
export const DMG_FLAG_FUR_COAT = 1 << 21;
export const DMG_FLAG_ICE_SCALES = 1 << 22;
export const DMG_FLAG_BYPASS_PROTECT_QUARTER = 1 << 23;
export const DMG_FLAG_PINCH_BOOST = 1 << 24;
export const DMG_FLAG_SCRAPPY = 1 << 25;

// Struct layout for DamageQuery (16 x uint32 = 64 bytes per query, 16-byte aligned):
// [0] level
// [1] basePower
// [2] atkStat (raw base/computed stat before boost)
// [3] defStat (raw base/computed stat before boost)
// [4] atkBoost (int32: -6..+6)
// [5] defBoost (int32: -6..+6)
// [6] moveType (0..17) | (atkType1 << 8) | (atkType2 << 16) | (defType1 << 24)
// [7] defType2 (0..17 or 255) | (weather << 8) | (terrain << 16) | (friendGuardCount << 24)
// [8] flags (DMG_FLAG_*)
// [9..15] reserved
export const DAMAGE_QUERY_U32_STRIDE = 16;

// Struct layout for DamageOut (10 x uint32 = 40 bytes -> padded to 12 x uint32 = 48 bytes):
// [0] immune (0 or 1)
// [1] typeMod (int32: -6..+6)
// [2..9] 16 x uint16 rolls packed into 8 x uint32 (roll[2k] in low 16, roll[2k+1] in high 16)
export const DAMAGE_OUT_U32_STRIDE = 12;

// Struct layout for FlatBattleState (32 x uint32 = 128 bytes per 1v1 battle):
// P1 (words 0..11):
//   [0]  hp | (maxhp << 16)
//   [1]  atk | (def << 16)
//   [2]  spa | (spd << 16)
//   [3]  spe | (level << 16) | (status << 24)   // status: 0=none,1=par,2=brn,3=psn,4=tox
//   [4]  type1 | (type2 << 8) | (protectStreak << 16) | (toxicCounter << 24)
//   [5]  packed boosts: atkB(+6) | (defB(+6)<<4) | (spaB(+6)<<8) | (spdB(+6)<<12) | (speB(+6)<<16)
//   [6]  itemAndAbilityFlags: bit0=leftovers, bit1=lifeOrb, bit2=sitrus, bit3=focusSash, bit4=choiceBand, bit5=choiceSpecs, bit6=choiceScarf, bit7=assaultVest, bit8=itemActive, bit9=grounded
//   [7]  move0 packed: bp | (type << 10) | (cat << 15) | (acc << 17) | (prio+7 << 24) | (flags << 28)
//   [8]  move1 packed (same; flags bit0=isProtect, bit1=highCrit, bit2=swordsDance/+2Atk, bit3=recover50%)
//   [9]  move2 packed
//   [10] move3 packed
//   [11] pp0 | (pp1 << 8) | (pp2 << 16) | (pp3 << 24)
// P2 (words 12..23): identical layout
// Field & Control (words 24..31):
//   [24] weather | (weatherTurns << 8) | (terrain << 16) | (terrainTurns << 24)
//   [25] trickRoomTurns | (p1Tailwind << 8) | (p2Tailwind << 16) | (turnCount << 24)
//   [26] rngState (uint32 xorshift32)
//   [27] p1MoveIdx | (p2MoveIdx << 8) | (outcomeCode << 16)  // outcome: 0=ongoing, 1=p1Win, 2=p2Win, 3=tie
//   [28..31] reserved
export const FLAT_BATTLE_U32_STRIDE = 32;

export const FLAT_STATUS_NONE = 0;
export const FLAT_STATUS_PAR = 1;
export const FLAT_STATUS_BRN = 2;
export const FLAT_STATUS_PSN = 3;
export const FLAT_STATUS_TOX = 4;

export const FLAT_ITEM_LEFTOVERS = 1 << 0;
export const FLAT_ITEM_LIFE_ORB = 1 << 1;
export const FLAT_ITEM_SITRUS = 1 << 2;
export const FLAT_ITEM_FOCUS_SASH = 1 << 3;
export const FLAT_ITEM_CHOICE_BAND = 1 << 4;
export const FLAT_ITEM_CHOICE_SPECS = 1 << 5;
export const FLAT_ITEM_CHOICE_SCARF = 1 << 6;
export const FLAT_ITEM_ASSAULT_VEST = 1 << 7;
export const FLAT_ITEM_ACTIVE = 1 << 8;
export const FLAT_FLAG_GROUNDED = 1 << 9;

export const FLAT_MOVE_PROTECT = 1 << 0;
export const FLAT_MOVE_HIGH_CRIT = 1 << 1;
export const FLAT_MOVE_BOOST_ATK2 = 1 << 2;
export const FLAT_MOVE_RECOVER_HALF = 1 << 3;

export function packFlatMove(
  bp: number,
  typeId: number,
  category: 0 | 1 | 2, // 0=Physical, 1=Special, 2=Status
  accuracy: number, // 0 = always hits, else 1..100
  priority: number, // -7..+7
  flags = 0
): number {
  const bpClamped = Math.max(0, Math.min(1023, bp | 0));
  const t = typeId & 31;
  const cat = category & 3;
  const acc = Math.max(0, Math.min(127, accuracy | 0));
  const prio = Math.max(0, Math.min(15, (priority | 0) + 7));
  const fl = flags & 15;
  return (bpClamped | (t << 10) | (cat << 15) | (acc << 17) | (prio << 24) | (fl << 28)) >>> 0;
}

export function packFlatBoosts(atk = 0, def = 0, spa = 0, spd = 0, spe = 0): number {
  const c = (v: number) => Math.max(0, Math.min(12, (v | 0) + 6));
  return (c(atk) | (c(def) << 4) | (c(spa) << 8) | (c(spd) << 12) | (c(spe) << 16)) >>> 0;
}

const BATTLE_KERNEL_MSL = /* msl */ `
#include <metal_stdlib>
using namespace metal;

constant uint TYPE_NONE = 255;

inline uint trunc32(uint64_t x) {
  return uint(x & 0xFFFFFFFFull);
}

inline uint poke_round_ratio(uint value, uint num, uint den) {
  uint modifier = uint((uint64_t(num) * 4096ull) / uint64_t(den));
  uint64_t prod = uint64_t(value) * uint64_t(modifier);
  return uint((prod + 2047ull) / 4096ull);
}

inline uint poke_round_4096(uint value, uint mod4096) {
  uint64_t prod = uint64_t(value) * uint64_t(mod4096);
  return uint((prod + 2047ull) / 4096ull);
}

inline uint apply_boost_stat(uint baseStat, int boost) {
  int c = clamp(boost, -6, 6);
  if (c >= 0) {
    // 1, 1.5, 2, 2.5, 3, 3.5, 4 -> (2 + c) / 2
    return (baseStat * uint(2 + c)) / 2u;
  } else {
    return (baseStat * 2u) / uint(2 - c);
  }
}

struct TypeEffResult {
  bool immune;
  int mod;
};

inline TypeEffResult calc_type_eff(
  device const char* typeChart,
  uint moveType,
  uint defType1,
  uint defType2,
  bool scrappy
) {
  TypeEffResult r;
  r.immune = false;
  r.mod = 0;
  if (moveType >= 18u) return r;
  uint dtypes[2] = {defType1, defType2};
  for (uint i = 0; i < 2; i++) {
    uint dt = dtypes[i];
    if (dt >= 18u) continue;
    // Ghost = 13, Normal = 0, Fighting = 6
    if (scrappy && dt == 13u && (moveType == 0u || moveType == 6u)) continue;
    int e = int(typeChart[moveType * 18u + dt]);
    if (e == -99) {
      r.immune = true;
      r.mod = 0;
      return r;
    }
    r.mod += e;
  }
  r.mod = clamp(r.mod, -6, 6);
  return r;
}

struct DamageUniforms {
  uint count;
};

// Exact Showdown Gen 9 / Champions 16-roll damage kernel
kernel void compute_damage_rolls_batch(
  device const uint* queries   [[buffer(0)]],
  device uint* outs            [[buffer(1)]],
  device const char* typeChart [[buffer(2)]],
  constant DamageUniforms& u   [[buffer(3)]],
  uint gid [[thread_position_in_grid]]
) {
  if (gid >= u.count) return;
  device const uint* q = queries + gid * 16u;
  device uint* o = outs + gid * 12u;

  uint level = q[0];
  uint basePower = max(1u, q[1]);
  uint rawAtk = q[2];
  uint rawDef = q[3];
  int atkBoost = int(q[4]);
  int defBoost = int(q[5]);

  uint packedTypes = q[6];
  uint moveType = packedTypes & 0xFFu;
  uint atkType1 = (packedTypes >> 8) & 0xFFu;
  uint atkType2 = (packedTypes >> 16) & 0xFFu;
  uint defType1 = (packedTypes >> 24) & 0xFFu;

  uint packedEnv = q[7];
  uint defType2 = packedEnv & 0xFFu;
  uint weather = (packedEnv >> 8) & 0xFFu;
  uint terrain = (packedEnv >> 16) & 0xFFu;
  uint friendGuardCount = (packedEnv >> 24) & 0xFFu;

  uint flags = q[8];
  bool isPhys        = (flags & (1u << 0)) != 0u;
  bool isCrit        = (flags & (1u << 1)) != 0u;
  bool isSpread      = (flags & (1u << 2)) != 0u;
  bool isBurnedPhys  = (flags & (1u << 3)) != 0u;
  bool hasScreen     = (flags & (1u << 4)) != 0u;
  bool isDoubles     = (flags & (1u << 5)) != 0u;
  bool multiscale    = (flags & (1u << 6)) != 0u;
  bool filterAb      = (flags & (1u << 7)) != 0u;
  bool sniper        = (flags & (1u << 8)) != 0u;
  bool tintedLens    = (flags & (1u << 9)) != 0u;
  bool adaptability  = (flags & (1u << 10)) != 0u;
  bool hasLifeOrb    = (flags & (1u << 11)) != 0u;
  bool hasExpertBelt = (flags & (1u << 12)) != 0u;
  bool resistBerry   = (flags & (1u << 13)) != 0u;
  bool atkGrounded   = (flags & (1u << 14)) != 0u;
  bool defGrounded   = (flags & (1u << 15)) != 0u;
  bool hugePower     = (flags & (1u << 16)) != 0u;
  bool guts          = (flags & (1u << 17)) != 0u;
  bool choiceOffense = (flags & (1u << 18)) != 0u;
  bool assaultVest   = (flags & (1u << 19)) != 0u;
  bool thickFat      = (flags & (1u << 20)) != 0u;
  bool furCoat       = (flags & (1u << 21)) != 0u;
  bool iceScales     = (flags & (1u << 22)) != 0u;
  bool bypassProtQtr = (flags & (1u << 23)) != 0u;
  bool pinchBoost    = (flags & (1u << 24)) != 0u;
  bool scrappy       = (flags & (1u << 25)) != 0u;

  TypeEffResult eff = calc_type_eff(typeChart, moveType, defType1, defType2, scrappy);
  if (eff.immune) {
    o[0] = 1u;
    o[1] = 0u;
    for (uint k = 2; k < 10; k++) o[k] = 0u;
    return;
  }
  int typeMod = eff.mod;

  // Terrain base power modifiers
  // Types: Electric=3, Grass=4, Psychic=10, Dragon=14
  if (atkGrounded) {
    if (terrain == 1u && moveType == 3u) basePower = poke_round_4096(basePower, 5325u);
    else if (terrain == 2u && moveType == 4u) basePower = poke_round_4096(basePower, 5325u);
    else if (terrain == 4u && moveType == 10u) basePower = poke_round_4096(basePower, 5325u);
  }
  if (defGrounded) {
    if (terrain == 3u && moveType == 14u) basePower = poke_round_4096(basePower, 2048u);
  }
  basePower = max(1u, basePower);

  if (isCrit) {
    if (atkBoost < 0) atkBoost = 0;
    if (defBoost > 0) defBoost = 0;
  }

  uint attack = apply_boost_stat(rawAtk, atkBoost);
  uint defense = apply_boost_stat(rawDef, defBoost);

  if (pinchBoost) attack = poke_round_4096(attack, 6144u);
  if (hugePower && isPhys) attack = poke_round_4096(attack, 8192u);
  if (guts && isPhys) attack = poke_round_4096(attack, 6144u);
  if (choiceOffense) attack = poke_round_4096(attack, 6144u);
  // Fire=1, Ice=5
  if (thickFat && (moveType == 1u || moveType == 5u)) attack = poke_round_4096(attack, 2048u);
  if (furCoat && isPhys) defense = poke_round_4096(defense, 8192u);
  if (assaultVest && !isPhys) defense = poke_round_4096(defense, 6144u);

  // Sand=3 (+50% Rock=12 SpD), Snow=4 (+50% Ice=5 Def)
  if (weather == 3u && !isPhys && (defType1 == 12u || defType2 == 12u)) {
    defense = poke_round_4096(defense, 6144u);
  }
  if (weather == 4u && isPhys && (defType1 == 5u || defType2 == 5u)) {
    defense = poke_round_4096(defense, 6144u);
  }

  uint levelTerm = (2u * level) / 5u + 2u;
  uint64_t step1 = uint64_t(levelTerm) * uint64_t(basePower) * uint64_t(attack);
  uint baseDamage = uint((step1 / uint64_t(max(1u, defense))) / 50ull) + 2u;

  if (isSpread) baseDamage = poke_round_4096(baseDamage, 3072u);
  // Sun=1, Rain=2; Fire=1, Water=2
  if (weather == 1u) {
    if (moveType == 1u) baseDamage = poke_round_4096(baseDamage, 6144u);
    else if (moveType == 2u) baseDamage = poke_round_4096(baseDamage, 2048u);
  } else if (weather == 2u) {
    if (moveType == 2u) baseDamage = poke_round_4096(baseDamage, 6144u);
    else if (moveType == 1u) baseDamage = poke_round_4096(baseDamage, 2048u);
  }
  if (isCrit) {
    baseDamage = (baseDamage * 3u) / 2u;
  }

  bool isSTAB = (moveType < 18u) && (moveType == atkType1 || moveType == atkType2);
  uint stabMod = adaptability ? 8192u : 6144u;
  uint screenMod = isDoubles ? 2732u : 2048u;

  o[0] = 0u;
  o[1] = uint(typeMod);

  for (uint pair = 0; pair < 8u; pair++) {
    uint r0 = pair * 2u;
    uint r1 = r0 + 1u;
    uint packed = 0u;
    for (uint lane = 0; lane < 2u; lane++) {
      uint r = (lane == 0u) ? r0 : r1;
      uint d = (baseDamage * (100u - r)) / 100u;
      if (isSTAB) d = poke_round_4096(d, stabMod);
      if (typeMod > 0) {
        d <<= uint(typeMod);
      } else if (typeMod < 0) {
        d >>= uint(-typeMod);
      }
      if (isBurnedPhys) d = poke_round_4096(d, 2048u);
      if (hasScreen && !isCrit) d = poke_round_4096(d, screenMod);
      if (multiscale) d = poke_round_4096(d, 2048u);
      if (filterAb && typeMod > 0) d = poke_round_4096(d, 3072u);
      if (iceScales && !isPhys) d = poke_round_4096(d, 2048u);
      for (uint fg = 0; fg < friendGuardCount; fg++) {
        d = poke_round_4096(d, 3072u);
      }
      if (sniper && isCrit) d = poke_round_4096(d, 6144u);
      if (tintedLens && typeMod < 0) d = poke_round_4096(d, 8192u);
      if (hasExpertBelt && typeMod > 0) d = poke_round_4096(d, 4915u);
      if (hasLifeOrb) d = poke_round_4096(d, 5324u);
      if (resistBerry) d = poke_round_4096(d, 2048u);
      if (bypassProtQtr) d = poke_round_4096(d, 1024u);
      if (d == 0u) d = 1u;
      d &= 0xFFFFu;
      if (lane == 0u) packed = d;
      else packed |= (d << 16);
    }
    o[2u + pair] = packed;
  }
}

inline uint xorshift32(thread uint& state) {
  uint x = state ? state : 0x9E3779B9u;
  x ^= x << 13;
  x ^= x >> 17;
  x ^= x << 5;
  state = x;
  return x;
}

inline int unpack_boost(uint packed, uint idx) {
  return int((packed >> (idx * 4u)) & 0xFu) - 6;
}

inline uint set_boost(uint packed, uint idx, int val) {
  uint c = uint(clamp(val, -6, 6) + 6);
  uint shift = idx * 4u;
  return (packed & ~(0xFu << shift)) | (c << shift);
}

struct RolloutUniforms {
  uint count;
  uint maxTurns;
  uint randomPolicy; // 0 = use state's fixed p1MoveIdx/p2MoveIdx, 1 = random legal move per turn
};

inline uint calc_eff_speed(
  uint rawSpe,
  int speBoost,
  uint status,
  uint itemFlags,
  uint tailwindTurns
) {
  uint spe = apply_boost_stat(rawSpe, speBoost);
  bool itemActive = (itemFlags & (1u << 8)) != 0u;
  if (itemActive && (itemFlags & (1u << 6)) != 0u) {
    spe = poke_round_4096(spe, 6144u); // Choice Scarf
  }
  if (status == 1u) {
    spe = poke_round_4096(spe, 2048u); // Paralysis 0.5x
  }
  if (tailwindTurns > 0u) {
    spe = poke_round_4096(spe, 8192u); // Tailwind 2x
  }
  return spe;
}

inline uint calc_single_roll_damage(
  device const char* typeChart,
  uint level,
  uint bp,
  uint moveType,
  uint cat, // 0=Phys, 1=Spec
  uint atkRawStat,
  uint defRawStat,
  int atkBoost,
  int defBoost,
  uint atkType1,
  uint atkType2,
  uint defType1,
  uint defType2,
  uint atkStatus,
  uint atkItemFlags,
  uint defItemFlags,
  uint weather,
  uint terrain,
  bool isCrit,
  uint rollIdx // 0..15
) {
  TypeEffResult eff = calc_type_eff(typeChart, moveType, defType1, defType2, false);
  if (eff.immune) return 0u;
  int typeMod = eff.mod;
  bool isPhys = (cat == 0u);
  bool atkItemOn = (atkItemFlags & (1u << 8)) != 0u;
  bool defItemOn = (defItemFlags & (1u << 8)) != 0u;
  bool atkGrounded = (atkItemFlags & (1u << 9)) != 0u;
  bool defGrounded = (defItemFlags & (1u << 9)) != 0u;

  uint basePower = max(1u, bp);
  if (atkGrounded) {
    if (terrain == 1u && moveType == 3u) basePower = poke_round_4096(basePower, 5325u);
    else if (terrain == 2u && moveType == 4u) basePower = poke_round_4096(basePower, 5325u);
    else if (terrain == 4u && moveType == 10u) basePower = poke_round_4096(basePower, 5325u);
  }
  if (defGrounded && terrain == 3u && moveType == 14u) {
    basePower = poke_round_4096(basePower, 2048u);
  }
  basePower = max(1u, basePower);

  if (isCrit) {
    if (atkBoost < 0) atkBoost = 0;
    if (defBoost > 0) defBoost = 0;
  }

  uint attack = apply_boost_stat(atkRawStat, atkBoost);
  uint defense = apply_boost_stat(defRawStat, defBoost);

  if (atkItemOn) {
    if (isPhys && (atkItemFlags & (1u << 4)) != 0u) attack = poke_round_4096(attack, 6144u);
    if (!isPhys && (atkItemFlags & (1u << 5)) != 0u) attack = poke_round_4096(attack, 6144u);
  }
  if (defItemOn && !isPhys && (defItemFlags & (1u << 7)) != 0u) {
    defense = poke_round_4096(defense, 6144u);
  }
  if (weather == 3u && !isPhys && (defType1 == 12u || defType2 == 12u)) {
    defense = poke_round_4096(defense, 6144u);
  }
  if (weather == 4u && isPhys && (defType1 == 5u || defType2 == 5u)) {
    defense = poke_round_4096(defense, 6144u);
  }

  uint levelTerm = (2u * level) / 5u + 2u;
  uint64_t step1 = uint64_t(levelTerm) * uint64_t(basePower) * uint64_t(attack);
  uint baseDamage = uint((step1 / uint64_t(max(1u, defense))) / 50ull) + 2u;

  if (weather == 1u) {
    if (moveType == 1u) baseDamage = poke_round_4096(baseDamage, 6144u);
    else if (moveType == 2u) baseDamage = poke_round_4096(baseDamage, 2048u);
  } else if (weather == 2u) {
    if (moveType == 2u) baseDamage = poke_round_4096(baseDamage, 6144u);
    else if (moveType == 1u) baseDamage = poke_round_4096(baseDamage, 2048u);
  }
  if (isCrit) baseDamage = (baseDamage * 3u) / 2u;

  uint d = (baseDamage * (100u - rollIdx)) / 100u;
  bool isSTAB = (moveType < 18u) && (moveType == atkType1 || moveType == atkType2);
  if (isSTAB) d = poke_round_4096(d, 6144u);
  if (typeMod > 0) d <<= uint(typeMod);
  else if (typeMod < 0) d >>= uint(-typeMod);
  if (atkStatus == 2u && isPhys) d = poke_round_4096(d, 2048u);
  if (atkItemOn && (atkItemFlags & (1u << 1)) != 0u) d = poke_round_4096(d, 5324u); // Life Orb
  if (d == 0u) d = 1u;
  return d & 0xFFFFu;
}

// Flat-struct SIMT 1v1 battle transition / multi-turn rollout kernel
kernel void step_flat_battle_batch(
  device uint* states          [[buffer(0)]],
  device const char* typeChart [[buffer(1)]],
  constant RolloutUniforms& u  [[buffer(2)]],
  uint gid [[thread_position_in_grid]]
) {
  if (gid >= u.count) return;
  device uint* st = states + gid * 32u;

  // Load state into registers (zero memory traffic inside multi-turn rollout!)
  uint hp[2], maxhp[2], atk[2], def[2], spa[2], spd[2], spe[2], lvl[2], status[2];
  uint type1[2], type2[2], protStreak[2], toxCnt[2], boosts[2], itemFlags[2];
  uint moves[2][4];
  uint pp[2];

  for (uint s = 0; s < 2u; s++) {
    uint base = s * 12u;
    hp[s] = st[base + 0] & 0xFFFFu;
    maxhp[s] = st[base + 0] >> 16;
    atk[s] = st[base + 1] & 0xFFFFu;
    def[s] = st[base + 1] >> 16;
    spa[s] = st[base + 2] & 0xFFFFu;
    spd[s] = st[base + 2] >> 16;
    spe[s] = st[base + 3] & 0xFFFFu;
    lvl[s] = (st[base + 3] >> 16) & 0xFFu;
    status[s] = (st[base + 3] >> 24) & 0xFFu;
    type1[s] = st[base + 4] & 0xFFu;
    type2[s] = (st[base + 4] >> 8) & 0xFFu;
    protStreak[s] = (st[base + 4] >> 16) & 0xFFu;
    toxCnt[s] = (st[base + 4] >> 24) & 0xFFu;
    boosts[s] = st[base + 5];
    itemFlags[s] = st[base + 6];
    for (uint m = 0; m < 4u; m++) moves[s][m] = st[base + 7 + m];
    pp[s] = st[base + 11];
  }

  uint f0 = st[24];
  uint weather = f0 & 0xFFu;
  uint weatherTurns = (f0 >> 8) & 0xFFu;
  uint terrain = (f0 >> 16) & 0xFFu;
  uint terrainTurns = (f0 >> 24) & 0xFFu;

  uint f1 = st[25];
  uint trickRoom = f1 & 0xFFu;
  uint tw[2];
  tw[0] = (f1 >> 8) & 0xFFu;
  tw[1] = (f1 >> 16) & 0xFFu;
  uint turnCount = (f1 >> 24) & 0xFFu;

  uint rng = st[26];
  uint ctrl = st[27];
  uint chosen[2];
  chosen[0] = ctrl & 0xFFu;
  chosen[1] = (ctrl >> 8) & 0xFFu;
  uint outcome = (ctrl >> 16) & 0xFFu;

  for (uint t = 0; t < u.maxTurns && outcome == 0u; t++) {
    if (hp[0] == 0u || hp[1] == 0u) break;

    if (u.randomPolicy != 0u) {
      for (uint s = 0; s < 2u; s++) {
        uint avail = 0u;
        uint idxs[4];
        for (uint m = 0; m < 4u; m++) {
          uint mpp = (pp[s] >> (m * 8u)) & 0xFFu;
          if (moves[s][m] != 0u && mpp > 0u) idxs[avail++] = m;
        }
        chosen[s] = avail > 0u ? idxs[xorshift32(rng) % avail] : 0u;
      }
    }

    uint mv[2];
    int prio[2];
    uint effSpe[2];
    for (uint s = 0; s < 2u; s++) {
      mv[s] = moves[s][chosen[s] & 3u];
      prio[s] = int((mv[s] >> 24) & 0xFu) - 7;
      effSpe[s] = calc_eff_speed(spe[s], unpack_boost(boosts[s], 4u), status[s], itemFlags[s], tw[s]);
    }

    // Determine action order
    uint first = 0u;
    if (prio[1] > prio[0]) {
      first = 1u;
    } else if (prio[0] == prio[1]) {
      bool p1Faster = (trickRoom > 0u) ? (effSpe[0] < effSpe[1]) : (effSpe[0] > effSpe[1]);
      bool p2Faster = (trickRoom > 0u) ? (effSpe[1] < effSpe[0]) : (effSpe[1] > effSpe[0]);
      if (p2Faster) first = 1u;
      else if (!p1Faster) first = xorshift32(rng) & 1u;
    }

    bool protectedThisTurn[2] = {false, false};

    for (uint step = 0; step < 2u; step++) {
      uint a = (step == 0u) ? first : (1u - first);
      uint d = 1u - a;
      if (hp[a] == 0u || hp[d] == 0u) break;

      // Champions paralysis full-para chance: 1/8
      if (status[a] == 1u && (xorshift32(rng) & 7u) == 0u) {
        protStreak[a] = 0u;
        continue;
      }

      // Decrement PP
      uint mIdx = chosen[a] & 3u;
      uint curPp = (pp[a] >> (mIdx * 8u)) & 0xFFu;
      if (curPp > 0u) {
        pp[a] = (pp[a] & ~(0xFFu << (mIdx * 8u))) | ((curPp - 1u) << (mIdx * 8u));
      }

      uint mWord = mv[a];
      uint bp = mWord & 0x3FFu;
      uint mType = (mWord >> 10) & 0x1Fu;
      uint cat = (mWord >> 15) & 0x3u;
      uint acc = (mWord >> 17) & 0x7Fu;
      uint mFlags = (mWord >> 28) & 0xFu;

      // Protect
      if ((mFlags & 1u) != 0u) {
        uint denom = 1u;
        for (uint k = 0; k < min(protStreak[a], 6u); k++) denom *= 3u;
        bool ok = (denom == 1u) || ((xorshift32(rng) % denom) == 0u);
        if (ok) {
          protectedThisTurn[a] = true;
          protStreak[a] = min(protStreak[a] + 1u, 6u);
        } else {
          protStreak[a] = 0u;
        }
        continue;
      }
      protStreak[a] = 0u;

      // Status moves (Swords Dance +2 Atk, Recover 50%)
      if (cat == 2u) {
        if ((mFlags & 4u) != 0u) {
          boosts[a] = set_boost(boosts[a], 0u, unpack_boost(boosts[a], 0u) + 2);
        } else if ((mFlags & 8u) != 0u) {
          uint heal = max(1u, (maxhp[a] + 1u) / 2u);
          hp[a] = min(maxhp[a], hp[a] + heal);
        }
        continue;
      }

      // Blocked by Protect
      if (protectedThisTurn[d]) continue;

      // Accuracy check
      if (acc > 0u && acc < 100u) {
        if ((xorshift32(rng) % 100u) >= acc) continue;
      }

      // Crit check (1/24 normal, 1/8 high-crit)
      uint critDenom = ((mFlags & 2u) != 0u) ? 8u : 24u;
      bool isCrit = (xorshift32(rng) % critDenom) == 0u;
      uint rollIdx = xorshift32(rng) & 15u;

      uint atkStat = (cat == 0u) ? atk[a] : spa[a];
      uint defStat = (cat == 0u) ? def[d] : spd[d];
      int atkB = unpack_boost(boosts[a], cat == 0u ? 0u : 2u);
      int defB = unpack_boost(boosts[d], cat == 0u ? 1u : 3u);

      uint dmg = calc_single_roll_damage(
        typeChart, lvl[a], bp, mType, cat,
        atkStat, defStat, atkB, defB,
        type1[a], type2[a], type1[d], type2[d],
        status[a], itemFlags[a], itemFlags[d],
        weather, terrain, isCrit, rollIdx
      );

      if (dmg > 0u) {
        // Focus Sash check (full HP -> survive at 1 HP and consume item)
        bool defItemOn = (itemFlags[d] & (1u << 8)) != 0u;
        if (dmg >= hp[d] && hp[d] == maxhp[d] && defItemOn && (itemFlags[d] & (1u << 3)) != 0u) {
          hp[d] = 1u;
          itemFlags[d] &= ~(1u << 8);
        } else {
          hp[d] = (dmg >= hp[d]) ? 0u : (hp[d] - dmg);
        }

        // Sitrus Berry check (<= 50% HP and alive)
        if (hp[d] > 0u && hp[d] * 2u <= maxhp[d] && (itemFlags[d] & (1u << 8)) != 0u && (itemFlags[d] & (1u << 2)) != 0u) {
          uint heal = max(1u, maxhp[d] / 4u);
          hp[d] = min(maxhp[d], hp[d] + heal);
          itemFlags[d] &= ~(1u << 8);
        }

        // Life Orb 1/10 recoil
        if ((itemFlags[a] & (1u << 8)) != 0u && (itemFlags[a] & (1u << 1)) != 0u) {
          uint recoil = max(1u, maxhp[a] / 10u);
          hp[a] = (recoil >= hp[a]) ? 0u : (hp[a] - recoil);
        }
      }
    }

    // End of turn residual (Leftovers + Burn/Poison/Toxic)
    if (hp[0] > 0u && hp[1] > 0u) {
      for (uint s = 0; s < 2u; s++) {
        if ((itemFlags[s] & (1u << 8)) != 0u && (itemFlags[s] & 1u) != 0u && hp[s] < maxhp[s]) {
          hp[s] = min(maxhp[s], hp[s] + max(1u, maxhp[s] / 16u));
        }
        if (status[s] == 2u) {
          uint tick = max(1u, maxhp[s] / 16u);
          hp[s] = (tick >= hp[s]) ? 0u : (hp[s] - tick);
        } else if (status[s] == 3u) {
          uint tick = max(1u, maxhp[s] / 8u);
          hp[s] = (tick >= hp[s]) ? 0u : (hp[s] - tick);
        } else if (status[s] == 4u) {
          toxCnt[s] = min(15u, toxCnt[s] + 1u);
          uint tick = max(1u, (maxhp[s] * toxCnt[s]) / 16u);
          hp[s] = (tick >= hp[s]) ? 0u : (hp[s] - tick);
        }
      }
    }

    if (weatherTurns > 0u) { weatherTurns--; if (weatherTurns == 0u) weather = 0u; }
    if (terrainTurns > 0u) { terrainTurns--; if (terrainTurns == 0u) terrain = 0u; }
    if (trickRoom > 0u) trickRoom--;
    if (tw[0] > 0u) tw[0]--;
    if (tw[1] > 0u) tw[1]--;
    turnCount++;

    if (hp[0] == 0u && hp[1] == 0u) outcome = 3u;
    else if (hp[1] == 0u) outcome = 1u;
    else if (hp[0] == 0u) outcome = 2u;
  }

  // Write back registers
  for (uint s = 0; s < 2u; s++) {
    uint base = s * 12u;
    st[base + 0] = (hp[s] & 0xFFFFu) | (maxhp[s] << 16);
    st[base + 4] = (type1[s] & 0xFFu) | ((type2[s] & 0xFFu) << 8) | ((protStreak[s] & 0xFFu) << 16) | ((toxCnt[s] & 0xFFu) << 24);
    st[base + 5] = boosts[s];
    st[base + 6] = itemFlags[s];
    st[base + 11] = pp[s];
  }
  st[24] = weather | (weatherTurns << 8) | (terrain << 16) | (terrainTurns << 24);
  st[25] = trickRoom | (tw[0] << 8) | (tw[1] << 16) | ((turnCount & 0xFFu) << 24);
  st[26] = rng;
  st[27] = (chosen[0] & 0xFFu) | ((chosen[1] & 0xFFu) << 8) | (outcome << 16);
}
`;

/**
 * Compile the 18x18 Gen 9 / Champions type effectiveness table directly from
 * @pkmn/sim Dex so GPU type effectiveness is 100% aligned with the ruleset truth source.
 * Encoding matches src/engine/context.ts: 0 = neutral, +1 = 2x, -1 = 0.5x, -99 = immune.
 */
export function buildDexTypeChartInt8(): Int8Array {
  const chart = new Int8Array(18 * 18);
  const dex = Dex.forGen(9);
  for (let atk = 0; atk < 18; atk++) {
    const atkName = TYPE_NAMES[atk];
    for (let def = 0; def < 18; def++) {
      const defType = dex.types.get(TYPE_NAMES[def]);
      const dt = defType.damageTaken[atkName];
      // Showdown damageTaken: 0=neutral, 1=super-effective(+1), 2=resisted(-1), 3=immune(-99)
      let code = 0;
      if (dt === 1) code = 1;
      else if (dt === 2) code = -1;
      else if (dt === 3) code = -99;
      chart[atk * 18 + def] = code;
    }
  }
  return chart;
}

export interface GpuDamageQuery {
  level: number;
  basePower: number;
  atkStat: number;
  defStat: number;
  atkBoost: number;
  defBoost: number;
  moveType: number;
  atkType1: number;
  atkType2?: number;
  defType1: number;
  defType2?: number;
  weather?: number;
  terrain?: number;
  friendGuardCount?: number;
  flags: number;
}

export interface GpuDamageResult {
  immune: boolean;
  typeMod: number;
  rolls: number[];
}

export class GpuBattleKernel {
  private readonly backend: MetalBackend;
  private readonly damagePso: number;
  private readonly rolloutPso: number;
  private readonly typeChartBuf: MetalSharedBuffer;

  private dmgQueryBuf: MetalSharedBuffer | null = null;
  private dmgOutBuf: MetalSharedBuffer | null = null;
  private battleStateBuf: MetalSharedBuffer | null = null;

  private readonly dmgUniformU32 = new Uint32Array(1);
  private readonly rolloutUniformU32 = new Uint32Array(3);

  constructor(backend?: MetalBackend) {
    const b = backend ?? loadMetalBackend();
    if (!b) {
      throw new Error('Metal GPU backend is not available on this host');
    }
    this.backend = b;
    this.damagePso = this.backend.compileKernel(BATTLE_KERNEL_MSL, 'compute_damage_rolls_batch');
    this.rolloutPso = this.backend.compileKernel(BATTLE_KERNEL_MSL, 'step_flat_battle_batch');

    const chart = buildDexTypeChartInt8();
    this.typeChartBuf = this.backend.allocSharedBuffer(chart.byteLength);
    new Int8Array(this.typeChartBuf.arrayBuffer).set(chart);
  }

  private ensureDamageBuffers(count: number): void {
    const qBytes = Math.max(64, count * DAMAGE_QUERY_U32_STRIDE * 4);
    const oBytes = Math.max(64, count * DAMAGE_OUT_U32_STRIDE * 4);
    if (!this.dmgQueryBuf || this.dmgQueryBuf.byteLength < qBytes) {
      this.dmgQueryBuf = this.backend.allocSharedBuffer(qBytes);
    }
    if (!this.dmgOutBuf || this.dmgOutBuf.byteLength < oBytes) {
      this.dmgOutBuf = this.backend.allocSharedBuffer(oBytes);
    }
  }

  acquireDamageQueryBuffer(count: number): Uint32Array {
    this.ensureDamageBuffers(count);
    return this.dmgQueryBuf!.u32().subarray(0, count * DAMAGE_QUERY_U32_STRIDE);
  }

  acquireDamageOutBuffer(count: number): Uint32Array {
    this.ensureDamageBuffers(count);
    return this.dmgOutBuf!.u32().subarray(0, count * DAMAGE_OUT_U32_STRIDE);
  }

  dispatchDamageBatch(count: number): MetalDispatchTiming {
    this.ensureDamageBuffers(count);
    this.dmgUniformU32[0] = count;
    return this.backend.dispatch1D(
      this.damagePso,
      [this.dmgQueryBuf!, this.dmgOutBuf!, this.typeChartBuf],
      this.dmgUniformU32,
      count,
      256
    );
  }

  computeDamageBatch(queries: readonly GpuDamageQuery[]): {
    results: GpuDamageResult[];
    timing: MetalDispatchTiming;
  } {
    const n = queries.length;
    if (n === 0) return {results: [], timing: {gpuMs: 0, wallMs: 0}};
    const qBuf = this.acquireDamageQueryBuffer(n);
    const qI32 = new Int32Array(this.dmgQueryBuf!.arrayBuffer);
    for (let i = 0; i < n; i++) {
      const q = queries[i];
      const off = i * DAMAGE_QUERY_U32_STRIDE;
      qBuf[off + 0] = q.level >>> 0;
      qBuf[off + 1] = q.basePower >>> 0;
      qBuf[off + 2] = q.atkStat >>> 0;
      qBuf[off + 3] = q.defStat >>> 0;
      qI32[off + 4] = q.atkBoost | 0;
      qI32[off + 5] = q.defBoost | 0;
      qBuf[off + 6] =
        ((q.moveType & 0xff) |
          ((q.atkType1 & 0xff) << 8) |
          (((q.atkType2 ?? TYPE_NONE) & 0xff) << 16) |
          ((q.defType1 & 0xff) << 24)) >>> 0;
      qBuf[off + 7] =
        (((q.defType2 ?? TYPE_NONE) & 0xff) |
          (((q.weather ?? WEATHER_NONE) & 0xff) << 8) |
          (((q.terrain ?? TERRAIN_NONE) & 0xff) << 16) |
          (((q.friendGuardCount ?? 0) & 0xff) << 24)) >>> 0;
      qBuf[off + 8] = q.flags >>> 0;
    }

    const timing = this.dispatchDamageBatch(n);
    const oU32 = this.acquireDamageOutBuffer(n);
    const oI32 = new Int32Array(this.dmgOutBuf!.arrayBuffer);
    const results = new Array<GpuDamageResult>(n);
    for (let i = 0; i < n; i++) {
      const off = i * DAMAGE_OUT_U32_STRIDE;
      const immune = oU32[off + 0] !== 0;
      const typeMod = oI32[off + 1];
      if (immune) {
        results[i] = {immune: true, typeMod: 0, rolls: []};
      } else {
        const rolls = new Array<number>(16);
        for (let p = 0; p < 8; p++) {
          const w = oU32[off + 2 + p];
          rolls[p * 2] = w & 0xffff;
          rolls[p * 2 + 1] = (w >>> 16) & 0xffff;
        }
        results[i] = {immune: false, typeMod, rolls};
      }
    }
    return {results, timing};
  }

  acquireBattleStateBuffer(count: number): Uint32Array {
    const bytes = Math.max(128, count * FLAT_BATTLE_U32_STRIDE * 4);
    if (!this.battleStateBuf || this.battleStateBuf.byteLength < bytes) {
      this.battleStateBuf = this.backend.allocSharedBuffer(bytes);
    }
    return this.battleStateBuf.u32().subarray(0, count * FLAT_BATTLE_U32_STRIDE);
  }

  dispatchFlatBattleBatch(
    count: number,
    maxTurns: number,
    randomPolicy: boolean
  ): MetalDispatchTiming {
    if (!this.battleStateBuf || this.battleStateBuf.byteLength < count * FLAT_BATTLE_U32_STRIDE * 4) {
      throw new Error('Call acquireBattleStateBuffer(count) before dispatchFlatBattleBatch');
    }
    this.rolloutUniformU32[0] = count >>> 0;
    this.rolloutUniformU32[1] = maxTurns >>> 0;
    this.rolloutUniformU32[2] = randomPolicy ? 1 : 0;
    return this.backend.dispatch1D(
      this.rolloutPso,
      [this.battleStateBuf, this.typeChartBuf],
      this.rolloutUniformU32,
      count,
      256
    );
  }
}
