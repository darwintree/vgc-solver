import type {
  DynamicState,
  SideAction,
  SlotAction,
  StaticBattleContext,
  StaticPokemonData,
} from '../engine/types';
import {
  activeAbilitySpec,
  activeItemSpec,
  activeMoves,
  activeStats,
  activeTypes,
  hpMin,
} from '../engine/state';
import {
  loadMetalBackend,
  type MetalBackend,
  type MetalDispatchTiming,
  type MetalSharedBuffer,
} from './metal-backend';
import {buildDexTypeChartInt8, typeNameToId} from './battle-kernel-gpu';
import {GpuMatrixGameSolver} from './matrix-game-gpu';

const MAX_MONS_PER_SIDE = 4;
const MAX_TOTAL_MONS = MAX_MONS_PER_SIDE * 2;
const MAX_MOVES = 4;

// Stride constants (in 32-bit ints) shared with MSL
const FIELD_HEADER_INTS = 16;
const MOVE_INTS = 8;
const MON_BASE_INTS = 20;
const MON_MEGA_INTS = 8;
const MON_TOTAL_INTS = MON_BASE_INTS + MAX_MOVES * MOVE_INTS + MON_MEGA_INTS; // 60 ints = 240 bytes
const MATCH_STATE_INTS = FIELD_HEADER_INTS + MAX_TOTAL_MONS * MON_TOTAL_INTS; // 496 ints = 1984 bytes

// Special move kinds for fast GPU rollout
const SP_NORMAL = 0;
const SP_PROTECT = 1;
const SP_FAKE_OUT = 2;
const SP_SUCKER_PUNCH = 3;
const SP_HELPING_HAND = 4;
const SP_FOLLOW_ME = 5;
const SP_TAILWIND = 6;
const SP_TRICK_ROOM = 7;
const SP_PIVOT = 8;
const SP_HEAL_HALF = 9;
const SP_BOOST_SELF = 10;
const SP_DROP_FOE = 11;
const SP_STATUS = 12;
const SP_DRAIN = 13;
const SP_RECOIL = 14;
const SP_HAZE = 15;

// Item flag bits
const ITEM_SASH = 1 << 0;
const ITEM_LIFE_ORB = 1 << 1;
const ITEM_SITRUS = 1 << 2;
const ITEM_LEFTOVERS = 1 << 3;
const ITEM_CHOICE_BAND = 1 << 4;
const ITEM_CHOICE_SPECS = 1 << 5;
const ITEM_CHOICE_SCARF = 1 << 6;
const ITEM_ASSAULT_VEST = 1 << 7;

// Ability flag bits
const AB_INTIMIDATE = 1 << 0;
const AB_LEVITATE = 1 << 1;
const AB_DISGUISE = 1 << 2;
const AB_STURDY = 1 << 3;
const AB_HUGE_POWER = 1 << 4;
const AB_TECHNICIAN = 1 << 5;
const AB_PRANKSTER = 1 << 6;
const AB_GUTS = 1 << 7;
const AB_MULTISCALE = 1 << 8;
const AB_ADAPTABILITY = 1 << 9;
const AB_IMMUNE_FIRE = 1 << 10;
const AB_IMMUNE_WATER = 1 << 11;
const AB_IMMUNE_ELEC = 1 << 12;
const AB_IMMUNE_GRASS = 1 << 13;
const AB_IMMUNE_GROUND = 1 << 14;
const AB_FRIEND_GUARD = 1 << 15;

// Move flags
const MF_ALWAYS_CRIT = 1 << 0;
const MF_MULTI2 = 1 << 1;
const MF_MULTI3 = 1 << 2;
const MF_SPREAD_FOES = 1 << 3;
const MF_SPREAD_ALL = 1 << 4;
const MF_IGNORE_PROTECT = 1 << 5;
const MF_SELF_DROP = 1 << 6;

const DOUBLES_ROLLOUT_MSL = /* metal */ `
#include <metal_stdlib>
using namespace metal;

constant int MAX_MONS_PER_SIDE = 4;
constant int MAX_TOTAL_MONS = 8;
constant int MAX_MOVES = 4;
constant int FIELD_HEADER_INTS = 16;
constant int MOVE_INTS = 8;
constant int MON_BASE_INTS = 20;
constant int MON_MEGA_OFFSET = 52; // MON_BASE_INTS + MAX_MOVES * MOVE_INTS
constant int MON_TOTAL_INTS = 60;

constant int SP_NORMAL = 0;
constant int SP_PROTECT = 1;
constant int SP_FAKE_OUT = 2;
constant int SP_SUCKER_PUNCH = 3;
constant int SP_HELPING_HAND = 4;
constant int SP_FOLLOW_ME = 5;
constant int SP_TAILWIND = 6;
constant int SP_TRICK_ROOM = 7;
constant int SP_PIVOT = 8;
constant int SP_HEAL_HALF = 9;
constant int SP_BOOST_SELF = 10;
constant int SP_DROP_FOE = 11;
constant int SP_STATUS = 12;
constant int SP_DRAIN = 13;
constant int SP_RECOIL = 14;
constant int SP_HAZE = 15;

constant int ITEM_SASH = 1 << 0;
constant int ITEM_LIFE_ORB = 1 << 1;
constant int ITEM_SITRUS = 1 << 2;
constant int ITEM_LEFTOVERS = 1 << 3;
constant int ITEM_CHOICE_BAND = 1 << 4;
constant int ITEM_CHOICE_SPECS = 1 << 5;
constant int ITEM_CHOICE_SCARF = 1 << 6;
constant int ITEM_ASSAULT_VEST = 1 << 7;

constant int AB_INTIMIDATE = 1 << 0;
constant int AB_LEVITATE = 1 << 1;
constant int AB_DISGUISE = 1 << 2;
constant int AB_STURDY = 1 << 3;
constant int AB_HUGE_POWER = 1 << 4;
constant int AB_TECHNICIAN = 1 << 5;
constant int AB_PRANKSTER = 1 << 6;
constant int AB_GUTS = 1 << 7;
constant int AB_MULTISCALE = 1 << 8;
constant int AB_ADAPTABILITY = 1 << 9;
constant int AB_IMMUNE_FIRE = 1 << 10;
constant int AB_IMMUNE_WATER = 1 << 11;
constant int AB_IMMUNE_ELEC = 1 << 12;
constant int AB_IMMUNE_GRASS = 1 << 13;
constant int AB_IMMUNE_GROUND = 1 << 14;
constant int AB_FRIEND_GUARD = 1 << 15;

constant int MF_ALWAYS_CRIT = 1 << 0;
constant int MF_MULTI2 = 1 << 1;
constant int MF_MULTI3 = 1 << 2;
constant int MF_SPREAD_FOES = 1 << 3;
constant int MF_SPREAD_ALL = 1 << 4;
constant int MF_IGNORE_PROTECT = 1 << 5;
constant int MF_SELF_DROP = 1 << 6;

struct RolloutParams {
  uint m;
  uint n;
  uint rolloutsPerCell;
  uint horizonTurns;
  uint seed;
  uint _pad0;
  uint _pad1;
  uint _pad2;
};

struct DynMon {
  short hp;
  short maxHp;
  short atk;
  short def_;
  short spa;
  short spd;
  short spe;
  char boostAtk;
  char boostDef;
  char boostSpa;
  char boostSpd;
  char boostSpe;
  uchar status;
  uchar protectStreak;
  uchar activeTurns;
  uchar itemFlags;
  ushort abFlags;
  char type0;
  char type1;
  uchar disguiseIntact;
  uchar protecting;
  uchar flinched;
  uchar helpingHand;
  uchar redirect;
  uchar acted;
};

struct DynBattle {
  uchar numSlots;
  uchar teamSize[2];
  char active[2][2]; // team index 0..3 or -1
  uchar weather;
  uchar terrain;
  uchar trickRoom;
  uchar tailwind[2];
  uchar reflect[2];
  uchar lightScreen[2];
  DynMon mons[8];
};

inline uint xorshift32(thread uint &s) {
  uint x = s;
  x ^= x << 13;
  x ^= x >> 17;
  x ^= x << 5;
  s = x;
  return x;
}

inline int pokeRound(int num, int mod) {
  int prod = num * mod;
  int rem = prod & 4095;
  return rem > 2048 ? (prod >> 12) + 1 : (prod >> 12);
}

inline int applyBoostStat(int stat, int stage) {
  int st = clamp(stage, -6, 6);
  if (st >= 0) return (stat * (2 + st)) / 2;
  return (stat * 2) / (2 - st);
}

inline int monOffset(int side, int idx) {
  return FIELD_HEADER_INTS + (side * MAX_MONS_PER_SIDE + idx) * MON_TOTAL_INTS;
}

inline int moveOffset(int side, int idx, int moveIdx) {
  return monOffset(side, idx) + MON_BASE_INTS + moveIdx * MOVE_INTS;
}

inline int effectiveSpe(thread const DynBattle &b, int side, int idx) {
  const thread DynMon &m = b.mons[side * 4 + idx];
  int spe = applyBoostStat((int)m.spe, (int)m.boostSpe);
  if ((m.itemFlags & ITEM_CHOICE_SCARF) != 0) spe = (spe * 3) / 2;
  if (b.tailwind[side] > 0) spe *= 2;
  if (m.status == 2) spe /= 2; // par
  return max(1, spe);
}

inline int computeTypeEff(
  int moveType,
  int defType0,
  int defType1,
  ushort defAbFlags,
  device const int8_t *typeChart
) {
  if (moveType < 0 || moveType >= 18) return 0;
  if (moveType == 4 && ((defAbFlags & AB_LEVITATE) != 0 || (defAbFlags & AB_IMMUNE_GROUND) != 0)) return -100;
  if (moveType == 9 && (defAbFlags & AB_IMMUNE_FIRE) != 0) return -100;
  if (moveType == 10 && (defAbFlags & AB_IMMUNE_WATER) != 0) return -100;
  if (moveType == 11 && (defAbFlags & AB_IMMUNE_GRASS) != 0) return -100;
  if (moveType == 12 && (defAbFlags & AB_IMMUNE_ELEC) != 0) return -100;
  int e0 = (defType0 >= 0 && defType0 < 18) ? (int)typeChart[moveType * 18 + defType0] : 0;
  int e1 = (defType1 >= 0 && defType1 < 18) ? (int)typeChart[moveType * 18 + defType1] : 0;
  if (e0 <= -100 || e1 <= -100) return -100;
  return e0 + e1;
}

inline int calcHitDamage(
  thread const DynBattle &b,
  device const int *matchData,
  device const int8_t *typeChart,
  int atkSide,
  int atkIdx,
  int defSide,
  int defIdx,
  int moveIdx,
  bool isSpread,
  bool isCrit,
  int roll, // 85..100
  bool friendGuard
) {
  int aOff = monOffset(atkSide, atkIdx);
  int mOff = moveOffset(atkSide, atkIdx, moveIdx);
  int bp = matchData[mOff + 0];
  int moveType = matchData[mOff + 1];
  int cat = matchData[mOff + 2];
  if (cat == 2 || bp <= 0) return 0;

  const thread DynMon &am = b.mons[atkSide * 4 + atkIdx];
  const thread DynMon &dm = b.mons[defSide * 4 + defIdx];

  int dType0 = (int)dm.type0;
  int dType1 = (int)dm.type1;
  int eff = computeTypeEff(moveType, dType0, dType1, dm.abFlags, typeChart);
  if (eff <= -100) return 0;

  // Psychic Terrain blocks positive-priority moves against grounded targets
  int pri = matchData[mOff + 3];
  if (b.terrain == 4 && pri > 0 && dType0 != 2 && dType1 != 2 && (dm.abFlags & AB_LEVITATE) == 0) {
    return 0;
  }

  if ((am.abFlags & AB_TECHNICIAN) != 0 && bp <= 60) bp = (bp * 3) / 2;
  if (am.helpingHand > 0) bp = (bp * 3) / 2;
  if (b.terrain == 1 && moveType == 12) bp = (bp * 5325) / 4096; // electric
  else if (b.terrain == 2 && moveType == 11) bp = (bp * 5325) / 4096; // grassy
  else if (b.terrain == 4 && moveType == 13) bp = (bp * 5325) / 4096; // psychic

  int level = matchData[aOff + 7];
  int atkStat, defStat;
  if (cat == 0) {
    int aSt = isCrit && am.boostAtk < 0 ? 0 : (int)am.boostAtk;
    int dSt = isCrit && dm.boostDef > 0 ? 0 : (int)dm.boostDef;
    atkStat = applyBoostStat((int)am.atk, aSt);
    defStat = applyBoostStat((int)dm.def_, dSt);
    if ((am.abFlags & AB_HUGE_POWER) != 0) atkStat *= 2;
    if ((am.itemFlags & ITEM_CHOICE_BAND) != 0) atkStat = (atkStat * 3) / 2;
    if ((am.abFlags & AB_GUTS) != 0 && am.status != 0) atkStat = (atkStat * 3) / 2;
  } else {
    int aSt = isCrit && am.boostSpa < 0 ? 0 : (int)am.boostSpa;
    int dSt = isCrit && dm.boostSpd > 0 ? 0 : (int)dm.boostSpd;
    atkStat = applyBoostStat((int)am.spa, aSt);
    defStat = applyBoostStat((int)dm.spd, dSt);
    if ((am.itemFlags & ITEM_CHOICE_SPECS) != 0) atkStat = (atkStat * 3) / 2;
    if ((dm.itemFlags & ITEM_ASSAULT_VEST) != 0) defStat = (defStat * 3) / 2;
    if (b.weather == 3 && (dType0 == 5 || dType1 == 5)) defStat = (defStat * 3) / 2; // sand rock SpD
  }
  if (cat == 0 && b.weather == 4 && (dType0 == 14 || dType1 == 14)) defStat = (defStat * 3) / 2; // snow ice Def

  int base = (((((2 * level) / 5 + 2) * bp * max(1, atkStat)) / max(1, defStat)) / 50) + 2;
  int dmg = base;
  if (isSpread) dmg = pokeRound(dmg, 3072);
  if (b.weather == 1) {
    if (moveType == 9) dmg = pokeRound(dmg, 6144);
    else if (moveType == 10) dmg = pokeRound(dmg, 2048);
  } else if (b.weather == 2) {
    if (moveType == 10) dmg = pokeRound(dmg, 6144);
    else if (moveType == 9) dmg = pokeRound(dmg, 2048);
  }
  if (isCrit) dmg = pokeRound(dmg, 6144);
  dmg = (dmg * roll) / 100;

  int aType0 = (int)am.type0;
  int aType1 = (int)am.type1;
  if (moveType == aType0 || moveType == aType1) {
    dmg = pokeRound(dmg, (am.abFlags & AB_ADAPTABILITY) != 0 ? 8192 : 6144);
  }
  if (eff > 0) dmg <<= eff;
  else if (eff < 0) dmg >>= (-eff);

  if (cat == 0 && am.status == 1 && (am.abFlags & AB_GUTS) == 0) dmg = pokeRound(dmg, 2048);
  if (!isCrit) {
    int screenMod = b.numSlots > 1 ? 2732 : 2048;
    if (cat == 0 && b.reflect[defSide] > 0) dmg = pokeRound(dmg, screenMod);
    if (cat == 1 && b.lightScreen[defSide] > 0) dmg = pokeRound(dmg, screenMod);
  }
  if ((am.itemFlags & ITEM_LIFE_ORB) != 0) dmg = pokeRound(dmg, 5324);
  if ((dm.abFlags & AB_MULTISCALE) != 0 && dm.hp == dm.maxHp) dmg = pokeRound(dmg, 2048);
  if (friendGuard) dmg = pokeRound(dmg, 3072);

  return max(1, dmg);
}

inline void triggerSwitchIn(thread DynBattle &b, int side, int slot, int idx) {
  b.active[side][slot] = (char)idx;
  thread DynMon &m = b.mons[side * 4 + idx];
  m.activeTurns = 0;
  m.protectStreak = 0;
  m.protecting = 0;
  m.flinched = 0;
  m.helpingHand = 0;
  m.redirect = 0;
  m.boostAtk = 0; m.boostDef = 0; m.boostSpa = 0; m.boostSpd = 0; m.boostSpe = 0;
  if ((m.abFlags & AB_INTIMIDATE) != 0) {
    int opp = 1 - side;
    for (int s = 0; s < (int)b.numSlots; s++) {
      int oi = (int)b.active[opp][s];
      if (oi >= 0 && b.mons[opp * 4 + oi].hp > 0) {
        b.mons[opp * 4 + oi].boostAtk = (char)max(-6, (int)b.mons[opp * 4 + oi].boostAtk - 1);
      }
    }
  }
}

inline void autoFillFainted(thread DynBattle &b) {
  for (int side = 0; side < 2; side++) {
    for (int slot = 0; slot < (int)b.numSlots; slot++) {
      int cur = (int)b.active[side][slot];
      if (cur >= 0 && b.mons[side * 4 + cur].hp > 0) continue;
      b.active[side][slot] = -1;
      int otherSlot = 1 - slot;
      int otherIdx = b.numSlots > 1 ? (int)b.active[side][otherSlot] : -1;
      int bestIdx = -1;
      float bestFrac = -1.0f;
      for (int i = 0; i < (int)b.teamSize[side]; i++) {
        if (i == otherIdx) continue;
        const thread DynMon &cand = b.mons[side * 4 + i];
        if (cand.hp <= 0) continue;
        float frac = (float)cand.hp / (float)max(1, (int)cand.maxHp);
        if (frac > bestFrac) {
          bestFrac = frac;
          bestIdx = i;
        }
      }
      if (bestIdx >= 0) {
        triggerSwitchIn(b, side, slot, bestIdx);
      }
    }
  }
}

inline int checkWinner(thread const DynBattle &b) {
  bool alive0 = false, alive1 = false;
  for (int i = 0; i < (int)b.teamSize[0]; i++) if (b.mons[i].hp > 0) alive0 = true;
  for (int i = 0; i < (int)b.teamSize[1]; i++) if (b.mons[4 + i].hp > 0) alive1 = true;
  if (alive0 && alive1) return -1;
  if (alive0) return 0;
  if (alive1) return 1;
  return 2;
}

inline float evalNonTerminal(thread const DynBattle &b) {
  float score0 = 0.0f, score1 = 0.0f;
  for (int i = 0; i < (int)b.teamSize[0]; i++) {
    if (b.mons[i].hp > 0) score0 += 0.35f + 0.65f * ((float)b.mons[i].hp / (float)max(1, (int)b.mons[i].maxHp));
  }
  for (int i = 0; i < (int)b.teamSize[1]; i++) {
    if (b.mons[4 + i].hp > 0) score1 += 0.35f + 0.65f * ((float)b.mons[4 + i].hp / (float)max(1, (int)b.mons[4 + i].maxHp));
  }
  float denom = score0 + score1;
  if (denom <= 1e-6f) return 0.0f;
  return clamp(0.76f * ((score0 - score1) / denom), -0.76f, 0.76f);
}

inline uint pickGreedySlotAction(
  thread const DynBattle &b,
  device const int *matchData,
  device const int8_t *typeChart,
  int side,
  int slot,
  thread uint &rng
) {
  int idx = (int)b.active[side][slot];
  if (idx < 0 || b.mons[side * 4 + idx].hp <= 0) return 0u;
  int opp = 1 - side;
  int bestMove = 0;
  int bestTargetSlot = 0;
  float bestScore = -1e9f;

  int oppAliveCount = 0;
  int firstOppSlot = 0;
  for (int os = 0; os < (int)b.numSlots; os++) {
    int oi = (int)b.active[opp][os];
    if (oi >= 0 && b.mons[opp * 4 + oi].hp > 0) {
      if (oppAliveCount == 0) firstOppSlot = os;
      oppAliveCount++;
    }
  }
  if (oppAliveCount == 0) return 0u;

  const thread DynMon &am = b.mons[side * 4 + idx];
  for (int mi = 0; mi < MAX_MOVES; mi++) {
    int mOff = moveOffset(side, idx, mi);
    int bp = matchData[mOff + 0];
    int cat = matchData[mOff + 2];
    int acc = matchData[mOff + 4];
    int sp = matchData[mOff + 6];
    int mflags = matchData[mOff + 7];
    if (bp == 0 && sp == SP_NORMAL && cat == 2) continue;
    if (sp == SP_FAKE_OUT && am.activeTurns > 0) continue;

    if (sp == SP_PROTECT) {
      if (am.protectStreak == 0) {
        float sc = (am.hp * 2 < am.maxHp) ? 0.32f : 0.08f;
        sc += ((float)(xorshift32(rng) & 255) / 255.0f) * 0.03f;
        if (sc > bestScore) { bestScore = sc; bestMove = mi; bestTargetSlot = firstOppSlot; }
      }
      continue;
    }
    if (sp == SP_TAILWIND && b.tailwind[side] == 0) {
      float sc = 0.55f + ((float)(xorshift32(rng) & 255) / 255.0f) * 0.03f;
      if (sc > bestScore) { bestScore = sc; bestMove = mi; bestTargetSlot = firstOppSlot; }
      continue;
    }
    if (sp == SP_HEAL_HALF && am.hp * 2 < am.maxHp) {
      float sc = 0.65f + ((float)(xorshift32(rng) & 255) / 255.0f) * 0.03f;
      if (sc > bestScore) { bestScore = sc; bestMove = mi; bestTargetSlot = firstOppSlot; }
      continue;
    }
    if (cat == 2) {
      float accF = acc >= 101 ? 1.0f : (float)acc * 0.01f;
      float sc = (sp == SP_BOOST_SELF ? 0.28f : (sp == SP_STATUS ? (0.24f * accF) : 0.10f)) +
                 ((float)(xorshift32(rng) & 255) / 255.0f) * 0.03f;
      if (sc > bestScore) { bestScore = sc; bestMove = mi; bestTargetSlot = firstOppSlot; }
      continue;
    }

    float accFrac = acc >= 101 ? 1.0f : (float)acc * 0.01f;
    bool isSpreadMove = (mflags & (MF_SPREAD_FOES | MF_SPREAD_ALL)) != 0;
    if (isSpreadMove) {
      float totalSc = 0.0f;
      bool spreadScale = oppAliveCount > 1;
      for (int os = 0; os < (int)b.numSlots; os++) {
        int oi = (int)b.active[opp][os];
        if (oi < 0 || b.mons[opp * 4 + oi].hp <= 0) continue;
        int d = calcHitDamage(b, matchData, typeChart, side, idx, opp, oi, mi, spreadScale, (mflags & MF_ALWAYS_CRIT) != 0, 93, false);
        if ((mflags & MF_MULTI2) != 0) d *= 2;
        else if ((mflags & MF_MULTI3) != 0) d *= 3;
        float frac = min(1.0f, (float)d / (float)max(1, (int)b.mons[opp * 4 + oi].hp));
        totalSc += (frac >= 0.99f ? 1.35f : frac);
      }
      totalSc = totalSc * accFrac + ((float)(xorshift32(rng) & 255) / 255.0f) * 0.03f;
      if (totalSc > bestScore) { bestScore = totalSc; bestMove = mi; bestTargetSlot = firstOppSlot; }
    } else {
      for (int os = 0; os < (int)b.numSlots; os++) {
        int oi = (int)b.active[opp][os];
        if (oi < 0 || b.mons[opp * 4 + oi].hp <= 0) continue;
        int d = calcHitDamage(b, matchData, typeChart, side, idx, opp, oi, mi, false, (mflags & MF_ALWAYS_CRIT) != 0, 93, false);
        if ((mflags & MF_MULTI2) != 0) d *= 2;
        else if ((mflags & MF_MULTI3) != 0) d *= 3;
        float frac = min(1.0f, (float)d / (float)max(1, (int)b.mons[opp * 4 + oi].hp));
        float sc = (frac >= 0.99f ? 1.40f : frac) * accFrac;
        if (sp == SP_FAKE_OUT) sc += 0.55f;
        sc += ((float)(xorshift32(rng) & 255) / 255.0f) * 0.03f;
        if (sc > bestScore) { bestScore = sc; bestMove = mi; bestTargetSlot = os; }
      }
    }
  }
  return 1u | ((uint)bestMove << 2) | ((uint)opp << 6) | ((uint)bestTargetSlot << 7);
}

inline void executeTurn(
  thread DynBattle &b,
  device const int *matchData,
  device const int8_t *typeChart,
  uint act[2][2],
  thread uint &rng,
  int fixedRoll,
  int accThreshold
) {
  // Reset per-turn flags
  for (int s = 0; s < 2; s++) {
    for (int sl = 0; sl < (int)b.numSlots; sl++) {
      int i = (int)b.active[s][sl];
      if (i >= 0) {
        thread DynMon &m = b.mons[s * 4 + i];
        m.protecting = 0;
        m.flinched = 0;
        m.helpingHand = 0;
        m.redirect = 0;
        m.acted = 0;
      }
    }
  }

  // 1. Execute switches first
  for (int s = 0; s < 2; s++) {
    for (int sl = 0; sl < (int)b.numSlots; sl++) {
      uint a = act[s][sl];
      if ((a & 3u) == 2u) {
        int benchIdx = (int)((a >> 2) & 15u);
        if (benchIdx < (int)b.teamSize[s] && b.mons[s * 4 + benchIdx].hp > 0) {
          triggerSwitchIn(b, s, sl, benchIdx);
        }
      }
    }
  }

  // 1.5 Apply Mega Evolution before move ordering
  for (int s = 0; s < 2; s++) {
    for (int sl = 0; sl < (int)b.numSlots; sl++) {
      uint a = act[s][sl];
      if ((a & 3u) == 1u && (a & (1u << 8)) != 0u) {
        int idx = (int)b.active[s][sl];
        if (idx >= 0 && b.mons[s * 4 + idx].hp > 0) {
          int megaOff = monOffset(s, idx) + MON_MEGA_OFFSET;
          if (matchData[megaOff + 0] > 0) {
            thread DynMon &m = b.mons[s * 4 + idx];
            m.atk = (short)matchData[megaOff + 0];
            m.def_ = (short)matchData[megaOff + 1];
            m.spa = (short)matchData[megaOff + 2];
            m.spd = (short)matchData[megaOff + 3];
            m.spe = (short)matchData[megaOff + 4];
            m.type0 = (char)matchData[megaOff + 5];
            m.type1 = (char)matchData[megaOff + 6];
            m.abFlags = (ushort)matchData[megaOff + 7];
          }
        }
      }
    }
  }

  // 2. Build move order (up to 4 active slots)
  int orderSide[4];
  int orderSlot[4];
  int orderPri[4];
  int orderSpe[4];
  int orderCount = 0;

  for (int s = 0; s < 2; s++) {
    for (int sl = 0; sl < (int)b.numSlots; sl++) {
      uint a = act[s][sl];
      if ((a & 3u) != 1u) continue;
      int idx = (int)b.active[s][sl];
      if (idx < 0 || b.mons[s * 4 + idx].hp <= 0) continue;
      int mi = (int)((a >> 2) & 15u);
      if (mi >= MAX_MOVES) mi = 0;
      int mOff = moveOffset(s, idx, mi);
      int pri = matchData[mOff + 3];
      if (matchData[mOff + 2] == 2 && (b.mons[s * 4 + idx].abFlags & AB_PRANKSTER) != 0) pri += 1;
      int spe = effectiveSpe(b, s, idx);
      orderSide[orderCount] = s;
      orderSlot[orderCount] = sl;
      orderPri[orderCount] = pri;
      orderSpe[orderCount] = spe;
      orderCount++;
    }
  }

  // Insertion sort by (priority desc, trickRoom ? spe asc : spe desc, random tie)
  bool tr = b.trickRoom > 0;
  for (int i = 1; i < orderCount; i++) {
    int ks = orderSide[i], ksl = orderSlot[i], kp = orderPri[i], ksp = orderSpe[i];
    int j = i - 1;
    while (j >= 0) {
      bool before = false;
      if (kp != orderPri[j]) before = kp > orderPri[j];
      else if (ksp != orderSpe[j]) before = tr ? (ksp < orderSpe[j]) : (ksp > orderSpe[j]);
      else before = (xorshift32(rng) & 1u) != 0u;
      if (!before) break;
      orderSide[j + 1] = orderSide[j];
      orderSlot[j + 1] = orderSlot[j];
      orderPri[j + 1] = orderPri[j];
      orderSpe[j + 1] = orderSpe[j];
      j--;
    }
    orderSide[j + 1] = ks;
    orderSlot[j + 1] = ksl;
    orderPri[j + 1] = kp;
    orderSpe[j + 1] = ksp;
  }

  // 3. Execute moves in order
  for (int k = 0; k < orderCount; k++) {
    int side = orderSide[k];
    int slot = orderSlot[k];
    int opp = 1 - side;
    int idx = (int)b.active[side][slot];
    if (idx < 0) continue;
    thread DynMon &am = b.mons[side * 4 + idx];
    if (am.hp <= 0 || am.flinched != 0) continue;

    // Sleep / Freeze / Paralysis checks
    if (am.status == 3) { // slp
      if ((xorshift32(rng) % 3u) == 0u) am.status = 0;
      else continue;
    } else if (am.status == 6) { // frz
      if ((xorshift32(rng) % 4u) == 0u) am.status = 0;
      else continue;
    } else if (am.status == 2) { // par (1/8 Champions / 1/4 Gen9 -> use 1/6 approx)
      if ((xorshift32(rng) % 8u) == 0u) continue;
    }

    uint a = act[side][slot];
    int mi = (int)((a >> 2) & 15u);
    if (mi >= MAX_MOVES) mi = 0;
    int mOff = moveOffset(side, idx, mi);
    int bp = matchData[mOff + 0];
    int cat = matchData[mOff + 2];
    int acc = matchData[mOff + 4];
    int sp = matchData[mOff + 6];
    int mflags = matchData[mOff + 7];

    am.acted = 1;
    if (sp != SP_PROTECT) am.protectStreak = 0;

    if (sp == SP_PROTECT) {
      uint denom = am.protectStreak == 0 ? 1u : (am.protectStreak == 1 ? 3u : 9u);
      if ((xorshift32(rng) % denom) == 0u) {
        am.protecting = 1;
        am.protectStreak = (uchar)min(3, (int)am.protectStreak + 1);
      } else {
        am.protectStreak = 0;
      }
      continue;
    }
    if (sp == SP_HELPING_HAND) {
      int allySlot = 1 - slot;
      if (b.numSlots > 1) {
        int ai = (int)b.active[side][allySlot];
        if (ai >= 0 && b.mons[side * 4 + ai].hp > 0) b.mons[side * 4 + ai].helpingHand = 1;
      }
      continue;
    }
    if (sp == SP_FOLLOW_ME) {
      am.redirect = 1;
      continue;
    }
    if (sp == SP_TAILWIND) {
      b.tailwind[side] = 4;
      continue;
    }
    if (sp == SP_TRICK_ROOM) {
      b.trickRoom = b.trickRoom > 0 ? 0 : 5;
      continue;
    }
    if (sp == SP_HEAL_HALF) {
      int heal = max(1, (int)am.maxHp / 2);
      am.hp = (short)min((int)am.maxHp, (int)am.hp + heal);
      continue;
    }
    if (sp == SP_BOOST_SELF) {
      int bMask = matchData[mOff + 5];
      if (bMask == 0) {
        am.boostAtk = (char)min(6, (int)am.boostAtk + 1);
        am.boostSpa = (char)min(6, (int)am.boostSpa + 1);
      } else {
        am.boostAtk = (char)min(6, (int)am.boostAtk + (bMask & 7));
        am.boostDef = (char)min(6, (int)am.boostDef + ((bMask >> 3) & 7));
        am.boostSpa = (char)min(6, (int)am.boostSpa + ((bMask >> 6) & 7));
        am.boostSpd = (char)min(6, (int)am.boostSpd + ((bMask >> 9) & 7));
        am.boostSpe = (char)min(6, (int)am.boostSpe + ((bMask >> 12) & 7));
      }
      continue;
    }
    if (sp == SP_HAZE) {
      for (int ss = 0; ss < 2; ss++) {
        for (int sl2 = 0; sl2 < (int)b.numSlots; sl2++) {
          int pi = (int)b.active[ss][sl2];
          if (pi >= 0) {
            thread DynMon &pm = b.mons[ss * 4 + pi];
            pm.boostAtk = 0; pm.boostDef = 0; pm.boostSpa = 0; pm.boostSpd = 0; pm.boostSpe = 0;
          }
        }
      }
      continue;
    }
    if (sp == SP_FAKE_OUT && am.activeTurns > 0) continue;

    if (cat == 2) {
      // Status / drop foe (respect actual target side so ally-targeting doesn't hit foes)
      int targetSide = (int)((a >> 6) & 1u);
      int tSlot = (int)((a >> 7) & 1u);
      int ti = (int)b.active[targetSide][tSlot];
      if (targetSide == opp && (ti < 0 || b.mons[opp * 4 + ti].hp <= 0)) {
        tSlot = 1 - tSlot;
        ti = b.numSlots > 1 ? (int)b.active[opp][tSlot] : -1;
      }
      if (ti >= 0 && !(targetSide == side && tSlot == slot) &&
          b.mons[targetSide * 4 + ti].hp > 0 && b.mons[targetSide * 4 + ti].protecting == 0) {
        int accRoll = accThreshold >= 0 ? accThreshold : (int)(xorshift32(rng) % 100u);
        if (acc >= 101 || accRoll < acc) {
          thread DynMon &tm = b.mons[targetSide * 4 + ti];
          if (sp == SP_DROP_FOE) {
            int bMask = matchData[mOff + 5];
            if (bMask == 0) {
              tm.boostAtk = (char)max(-6, (int)tm.boostAtk - 1);
              tm.boostSpa = (char)max(-6, (int)tm.boostSpa - 1);
            } else {
              tm.boostAtk = (char)max(-6, (int)tm.boostAtk - (bMask & 7));
              tm.boostDef = (char)max(-6, (int)tm.boostDef - ((bMask >> 3) & 7));
              tm.boostSpa = (char)max(-6, (int)tm.boostSpa - ((bMask >> 6) & 7));
              tm.boostSpd = (char)max(-6, (int)tm.boostSpd - ((bMask >> 9) & 7));
              tm.boostSpe = (char)max(-6, (int)tm.boostSpe - ((bMask >> 12) & 7));
            }
          } else if (sp == SP_STATUS && tm.status == 0) {
            tm.status = 3; // sleep/status approximation
          }
        }
      }
      continue;
    }

    // Attacking move
    bool isSpreadFoes = (mflags & (MF_SPREAD_FOES | MF_SPREAD_ALL)) != 0;
    int tSides[3];
    int tSlots[3];
    int tCount = 0;
    if (isSpreadFoes) {
      for (int os = 0; os < (int)b.numSlots; os++) {
        int oi = (int)b.active[opp][os];
        if (oi >= 0 && b.mons[opp * 4 + oi].hp > 0) {
          tSides[tCount] = opp;
          tSlots[tCount] = os;
          tCount++;
        }
      }
      if ((mflags & MF_SPREAD_ALL) != 0 && b.numSlots > 1) {
        int allySlot = 1 - slot;
        int ai = (int)b.active[side][allySlot];
        if (ai >= 0 && b.mons[side * 4 + ai].hp > 0) {
          tSides[tCount] = side;
          tSlots[tCount] = allySlot;
          tCount++;
        }
      }
    } else {
      int targetSide = (int)((a >> 6) & 1u);
      int tSlot = (int)((a >> 7) & 1u);
      if (targetSide == opp) {
        // Redirection check on opponent
        for (int os = 0; os < (int)b.numSlots; os++) {
          int oi = (int)b.active[opp][os];
          if (oi >= 0 && b.mons[opp * 4 + oi].hp > 0 && b.mons[opp * 4 + oi].redirect != 0) {
            tSlot = os;
            break;
          }
        }
        int ti = (int)b.active[opp][tSlot];
        if (ti < 0 || b.mons[opp * 4 + ti].hp <= 0) {
          if (b.numSlots > 1) {
            tSlot = 1 - tSlot;
            ti = (int)b.active[opp][tSlot];
          }
        }
        if (ti >= 0 && b.mons[opp * 4 + ti].hp > 0) {
          tSides[tCount] = opp;
          tSlots[tCount] = tSlot;
          tCount++;
        }
      } else {
        // Explicit ally targeting: actually hits own ally!
        if (b.numSlots > 1 && tSlot != slot) {
          int ai = (int)b.active[side][tSlot];
          if (ai >= 0 && b.mons[side * 4 + ai].hp > 0) {
            tSides[tCount] = side;
            tSlots[tCount] = tSlot;
            tCount++;
          }
        }
      }
    }

    // Sucker Punch check: fails if target didn't choose damaging move or already acted
    if (sp == SP_SUCKER_PUNCH && tCount == 1) {
      int tsd = tSides[0];
      int ts = tSlots[0];
      int ti = (int)b.active[tsd][ts];
      uint ta = act[tsd][ts];
      bool targetAttacking = false;
      if ((ta & 3u) == 1u && b.mons[tsd * 4 + ti].acted == 0) {
        int tmi = (int)((ta >> 2) & 15u);
        if (tmi < MAX_MOVES && matchData[moveOffset(tsd, ti, tmi) + 2] != 2) targetAttacking = true;
      }
      if (!targetAttacking) continue;
    }

    bool spreadPenalty = isSpreadFoes && tCount > 1;
    int totalDealt = 0;
    int hits = (mflags & MF_MULTI3) != 0 ? 3 : ((mflags & MF_MULTI2) != 0 ? 2 : 1);

    // Check Friend Guard on target's ally
    for (int tiIdx = 0; tiIdx < tCount; tiIdx++) {
      int tsd = tSides[tiIdx];
      int ts = tSlots[tiIdx];
      int ti = (int)b.active[tsd][ts];
      if (ti < 0) continue;
      thread DynMon &dm = b.mons[tsd * 4 + ti];
      if (dm.hp <= 0) continue;
      if (dm.protecting != 0 && (mflags & MF_IGNORE_PROTECT) == 0) continue;
      if (acc < 101) {
        int accRoll = accThreshold >= 0 ? accThreshold : (int)(xorshift32(rng) % 100u);
        if (accRoll >= acc) continue;
      }

      bool fg = false;
      if (tsd == opp && b.numSlots > 1) {
        int oa = (int)b.active[opp][1 - ts];
        if (oa >= 0 && b.mons[opp * 4 + oa].hp > 0 && (b.mons[opp * 4 + oa].abFlags & AB_FRIEND_GUARD) != 0) fg = true;
      }

      for (int h = 0; h < hits && dm.hp > 0; h++) {
        if (dm.disguiseIntact != 0) {
          dm.disguiseIntact = 0;
          int chip = max(1, (int)dm.maxHp / 8);
          dm.hp = (short)max(0, (int)dm.hp - chip);
          totalDealt += chip;
          continue;
        }
        bool isCrit = (mflags & MF_ALWAYS_CRIT) != 0 || (fixedRoll < 0 && (xorshift32(rng) % 24u) == 0u);
        int roll = fixedRoll >= 0 ? fixedRoll : (85 + (int)(xorshift32(rng) & 15u));
        int dmg = calcHitDamage(b, matchData, typeChart, side, idx, tsd, ti, mi, spreadPenalty, isCrit, roll, fg);
        if (dmg <= 0) continue;
        bool fullHp = dm.hp == dm.maxHp;
        int actual = min((int)dm.hp, dmg);
        if (fullHp && actual >= (int)dm.hp && ((dm.itemFlags & ITEM_SASH) != 0 || (dm.abFlags & AB_STURDY) != 0)) {
          actual = (int)dm.hp - 1;
          dm.itemFlags &= ~ITEM_SASH;
        }
        dm.hp = (short)((int)dm.hp - actual);
        totalDealt += actual;
        if (dm.hp > 0 && dm.hp * 2 <= dm.maxHp && (dm.itemFlags & ITEM_SITRUS) != 0) {
          dm.hp = (short)min((int)dm.maxHp, (int)dm.hp + max(1, (int)dm.maxHp / 4));
          dm.itemFlags &= ~ITEM_SITRUS;
        }
      }
      if (sp == SP_FAKE_OUT && dm.hp > 0 && totalDealt > 0) {
        dm.flinched = 1;
      }
    }

    if (totalDealt > 0) {
      if (sp == SP_DRAIN) {
        am.hp = (short)min((int)am.maxHp, (int)am.hp + max(1, totalDealt / 2));
      } else if (sp == SP_RECOIL) {
        am.hp = (short)max(0, (int)am.hp - max(1, totalDealt / 3));
      }
      if ((am.itemFlags & ITEM_LIFE_ORB) != 0 && am.hp > 0) {
        am.hp = (short)max(0, (int)am.hp - max(1, (int)am.maxHp / 10));
      }
      if ((mflags & MF_SELF_DROP) != 0 && am.hp > 0) {
        if (cat == 1) am.boostSpa = (char)max(-6, (int)am.boostSpa - 2);
        else am.boostAtk = (char)max(-6, (int)am.boostAtk - 1);
      }
      // Pivot switch out if bench alive
      if (sp == SP_PIVOT && am.hp > 0) {
        int otherIdx = b.numSlots > 1 ? (int)b.active[side][1 - slot] : -1;
        for (int bi = 0; bi < (int)b.teamSize[side]; bi++) {
          if (bi != idx && bi != otherIdx && b.mons[side * 4 + bi].hp > 0) {
            triggerSwitchIn(b, side, slot, bi);
            break;
          }
        }
      }
    }
    if (checkWinner(b) >= 0) return;
  }

  // 4. End of turn residuals & durations
  for (int s = 0; s < 2; s++) {
    if (b.tailwind[s] > 0) b.tailwind[s]--;
    if (b.reflect[s] > 0) b.reflect[s]--;
    if (b.lightScreen[s] > 0) b.lightScreen[s]--;
    for (int sl = 0; sl < (int)b.numSlots; sl++) {
      int i = (int)b.active[s][sl];
      if (i < 0) continue;
      thread DynMon &m = b.mons[s * 4 + i];
      if (m.hp <= 0) continue;
      m.activeTurns = (uchar)min(255, (int)m.activeTurns + 1);
      if ((m.itemFlags & ITEM_LEFTOVERS) != 0 && m.hp < m.maxHp) {
        m.hp = (short)min((int)m.maxHp, (int)m.hp + max(1, (int)m.maxHp / 16));
      }
      if (m.status == 1) { // brn 1/16
        m.hp = (short)max(0, (int)m.hp - max(1, (int)m.maxHp / 16));
      } else if (m.status == 4 || m.status == 5) { // psn/tox 1/8
        m.hp = (short)max(0, (int)m.hp - max(1, (int)m.maxHp / 8));
      }
    }
  }
  if (b.trickRoom > 0) b.trickRoom--;
  autoFillFainted(b);
}

kernel void eval_matrix_rollout_batch(
  device const int *matchData [[buffer(0)]],
  device const int8_t *typeChart [[buffer(1)]],
  device const uint *actions1 [[buffer(2)]],
  device const uint *actions2 [[buffer(3)]],
  device float *payoffOut [[buffer(4)]],
  constant RolloutParams &params [[buffer(5)]],
  uint gid [[thread_position_in_grid]]
) {
  uint totalCells = params.m * params.n;
  if (gid >= totalCells) return;
  uint i = gid / params.n;
  uint j = gid % params.n;

  // Load initial battle state into registers once
  DynBattle initB;
  initB.numSlots = (uchar)matchData[0];
  initB.teamSize[0] = (uchar)matchData[1];
  initB.teamSize[1] = (uchar)matchData[2];
  initB.active[0][0] = (char)matchData[3];
  initB.active[0][1] = (char)matchData[4];
  initB.active[1][0] = (char)matchData[5];
  initB.active[1][1] = (char)matchData[6];
  initB.weather = (uchar)matchData[7];
  initB.terrain = (uchar)matchData[8];
  initB.trickRoom = (uchar)matchData[9];
  initB.tailwind[0] = (uchar)matchData[10];
  initB.tailwind[1] = (uchar)matchData[11];
  initB.reflect[0] = (uchar)matchData[12];
  initB.lightScreen[0] = (uchar)matchData[13];
  initB.reflect[1] = (uchar)matchData[14];
  initB.lightScreen[1] = (uchar)matchData[15];

  for (int s = 0; s < 2; s++) {
    for (int p = 0; p < MAX_MONS_PER_SIDE; p++) {
      int off = monOffset(s, p);
      thread DynMon &m = initB.mons[s * 4 + p];
      m.hp = (short)matchData[off + 0];
      m.maxHp = (short)matchData[off + 1];
      m.atk = (short)matchData[off + 2];
      m.def_ = (short)matchData[off + 3];
      m.spa = (short)matchData[off + 4];
      m.spd = (short)matchData[off + 5];
      m.spe = (short)matchData[off + 6];
      m.status = (uchar)matchData[off + 10];
      m.itemFlags = (uchar)matchData[off + 11];
      m.abFlags = (ushort)matchData[off + 12];
      m.type0 = (char)matchData[off + 8];
      m.type1 = (char)matchData[off + 9];
      m.boostAtk = (char)matchData[off + 13];
      m.boostDef = (char)matchData[off + 14];
      m.boostSpa = (char)matchData[off + 15];
      m.boostSpd = (char)matchData[off + 16];
      m.boostSpe = (char)matchData[off + 17];
      m.protectStreak = (uchar)matchData[off + 18];
      m.activeTurns = (uchar)matchData[off + 19];
      m.disguiseIntact = ((m.abFlags & AB_DISGUISE) != 0) ? 1 : 0;
      m.protecting = 0;
      m.flinched = 0;
      m.helpingHand = 0;
      m.redirect = 0;
      m.acted = 0;
    }
  }

  uint rootAct[2][2];
  rootAct[0][0] = actions1[i * 2u + 0u];
  rootAct[0][1] = actions1[i * 2u + 1u];
  rootAct[1][0] = actions2[j * 2u + 0u];
  rootAct[1][1] = actions2[j * 2u + 1u];

  float sumVal = 0.0f;
  uint R = max(1u, params.rolloutsPerCell);

  for (uint r = 0; r < R; r++) {
    // Common Random Numbers (CRN): share the per-rollout seed across all cells
    // so identical Turn-2+ states evaluate identically with zero relative variance.
    uint rng = (params.seed ^ ((r + 1u) * 2654435761u + 0x9e3779b9u)) | 1u;
    DynBattle b = initB;
    // Stratified low-variance damage roll & accuracy quantile on root turn
    int stratRoll = 86 + (int)(((r * 15u) + (R >> 1)) / R);
    int stratAcc = (int)(((r * 100u) + 50u) / R);
    executeTurn(b, matchData, typeChart, rootAct, rng, stratRoll, stratAcc);
    int w = checkWinner(b);
    uint turnsUsed = 0u;
    for (uint t = 1; t < params.horizonTurns && w < 0; t++) {
      uint stepAct[2][2];
      stepAct[0][0] = pickGreedySlotAction(b, matchData, typeChart, 0, 0, rng);
      stepAct[0][1] = b.numSlots > 1 ? pickGreedySlotAction(b, matchData, typeChart, 0, 1, rng) : 0u;
      stepAct[1][0] = pickGreedySlotAction(b, matchData, typeChart, 1, 0, rng);
      stepAct[1][1] = b.numSlots > 1 ? pickGreedySlotAction(b, matchData, typeChart, 1, 1, rng) : 0u;
      executeTurn(b, matchData, typeChart, stepAct, rng, 93, -1);
      w = checkWinner(b);
      turnsUsed = t;
    }
    float disc = max(0.80f, 1.0f - 0.04f * (float)turnsUsed);
    if (w == 0) sumVal += disc;
    else if (w == 1) sumVal -= disc;
    else if (w == 2) sumVal += 0.0f;
    else sumVal += evalNonTerminal(b);
  }

  payoffOut[gid] = sumVal / (float)R;
}
`;

export interface GpuOrderingPrior {
  payoff: Float32Array;
  rowPrior: Float32Array;
  colPrior: Float32Array;
  p1Strategy: Float32Array;
  p2Strategy: Float32Array;
  value: number;
  rolloutMs: number;
  matrixMs: number;
  totalMs: number;
}

function encodeStatus(status: string): number {
  switch (status) {
    case 'brn': return 1;
    case 'par': return 2;
    case 'slp': return 3;
    case 'psn': return 4;
    case 'tox': return 5;
    case 'frz': return 6;
    default: return 0;
  }
}

function encodeWeather(w: string): number {
  switch (w) {
    case 'sun': return 1;
    case 'rain': return 2;
    case 'sand': return 3;
    case 'snow': return 4;
    default: return 0;
  }
}

function encodeTerrain(t: string): number {
  switch (t) {
    case 'electric': return 1;
    case 'grassy': return 2;
    case 'misty': return 3;
    case 'psychic': return 4;
    default: return 0;
  }
}

function encodeItemFlags(itemId: string): number {
  let f = 0;
  if (itemId === 'focussash') f |= ITEM_SASH;
  else if (itemId === 'lifeorb') f |= ITEM_LIFE_ORB;
  else if (itemId === 'sitrusberry') f |= ITEM_SITRUS;
  else if (itemId === 'leftovers' || itemId === 'blacksludge') f |= ITEM_LEFTOVERS;
  else if (itemId === 'choiceband') f |= ITEM_CHOICE_BAND;
  else if (itemId === 'choicespecs') f |= ITEM_CHOICE_SPECS;
  else if (itemId === 'choicescarf') f |= ITEM_CHOICE_SCARF;
  else if (itemId === 'assaultvest') f |= ITEM_ASSAULT_VEST;
  return f;
}

function encodeAbilityFlags(abId: string, disguiseIntact: boolean): number {
  let f = 0;
  if (abId === 'intimidate') f |= AB_INTIMIDATE;
  else if (abId === 'levitate') f |= AB_LEVITATE;
  else if (abId === 'disguise' && disguiseIntact) f |= AB_DISGUISE;
  else if (abId === 'sturdy') f |= AB_STURDY;
  else if (abId === 'hugepower' || abId === 'purepower') f |= AB_HUGE_POWER;
  else if (abId === 'technician') f |= AB_TECHNICIAN;
  else if (abId === 'prankster') f |= AB_PRANKSTER;
  else if (abId === 'guts') f |= AB_GUTS;
  else if (abId === 'multiscale' || abId === 'shadowshield') f |= AB_MULTISCALE;
  else if (abId === 'adaptability') f |= AB_ADAPTABILITY;
  else if (abId === 'flashfire' || abId === 'wellbakedbody') f |= AB_IMMUNE_FIRE;
  else if (abId === 'waterabsorb' || abId === 'stormdrain' || abId === 'dryskin') f |= AB_IMMUNE_WATER;
  else if (abId === 'voltabsorb' || abId === 'lightningrod' || abId === 'motordrive') f |= AB_IMMUNE_ELEC;
  else if (abId === 'sapsipper') f |= AB_IMMUNE_GRASS;
  else if (abId === 'eartheater') f |= AB_IMMUNE_GROUND;
  else if (abId === 'friendguard') f |= AB_FRIEND_GUARD;
  return f;
}

function encodeSlotAction(act: SlotAction | undefined, oppSide: number): number {
  if (!act || act.kind === 'pass') return 0;
  if (act.kind === 'switch') {
    return 2 | ((act.benchIndex & 15) << 2);
  }
  const mi = act.moveIndex < 0 ? 0 : (act.moveIndex & 15);
  const ts = (act.targetSide ?? oppSide) & 1;
  const tsl = (act.targetSlot ?? 0) & 1;
  const mega = act.mega ? 1 : 0;
  return 1 | (mi << 2) | (ts << 6) | (tsl << 7) | (mega << 8);
}

/**
 * GPU-accelerated fast 2v2/1v1 rollout heatmap + approximate Nash ordering oracle.
 * Used strictly as a LOSSLESS ordering prior for BoundedSolver (never alters sound bounds).
 */
export class GpuDoublesRolloutOracle {
  readonly backend: MetalBackend;
  readonly matrixSolver: GpuMatrixGameSolver;
  private readonly kernelHandle: number;
  private readonly typeChartBuf: MetalSharedBuffer;
  private readonly matchBuf: MetalSharedBuffer;
  private readonly paramsUniform = new Uint32Array(8);
  private actions1Buf: MetalSharedBuffer | null = null;
  private actions2Buf: MetalSharedBuffer | null = null;
  private payoffBuf: MetalSharedBuffer | null = null;
  private capM = 0;
  private capN = 0;

  constructor(backend?: MetalBackend, matrixSolver?: GpuMatrixGameSolver) {
    const resolved = backend ?? loadMetalBackend();
    if (!resolved) {
      throw new Error('Metal GPU backend unavailable');
    }
    this.backend = resolved;
    this.matrixSolver = matrixSolver ?? new GpuMatrixGameSolver(resolved);
    this.kernelHandle = resolved.compileKernel(
      DOUBLES_ROLLOUT_MSL,
      'eval_matrix_rollout_batch',
    );
    const chart = buildDexTypeChartInt8();
    this.typeChartBuf = resolved.allocSharedBuffer(chart.byteLength);
    new Int8Array(this.typeChartBuf.arrayBuffer).set(chart);
    this.matchBuf = resolved.allocSharedBuffer(MATCH_STATE_INTS * 4);
  }

  private ensureCapacities(m: number, n: number): void {
    if (m > this.capM) {
      this.capM = Math.max(m, 256);
      this.actions1Buf = this.backend.allocSharedBuffer(this.capM * 2 * 4);
    }
    if (n > this.capN) {
      this.capN = Math.max(n, 256);
      this.actions2Buf = this.backend.allocSharedBuffer(this.capN * 2 * 4);
    }
    const cells = m * n;
    if (!this.payoffBuf || this.payoffBuf.byteLength < cells * 4) {
      const allocCells = Math.max(cells, 256 * 256);
      this.payoffBuf = this.backend.allocSharedBuffer(allocCells * 4);
    }
  }

  /**
   * Compute full m×n approximate payoff heatmap via GPU parallel rollouts,
   * followed by GPU PCFR+ approximate Nash solve to derive lossless row/col ordering priors.
   */
  computeOrderingPrior(
    ctx: StaticBattleContext,
    state: DynamicState,
    actions1: readonly SideAction[],
    actions2: readonly SideAction[],
    options: {
      rolloutsPerCell?: number;
      horizonTurns?: number;
      pcfrIterations?: number;
      seed?: number;
    } = {},
  ): GpuOrderingPrior | null {
    const m = actions1.length;
    const n = actions2.length;
    if (m === 0 || n === 0 || m > 256 || n > 256) return null;
    if (state.phase.kind !== 'turn') return null;
    if (state.sides[0].pokemon.length > MAX_MONS_PER_SIDE || state.sides[1].pokemon.length > MAX_MONS_PER_SIDE) {
      return null;
    }

    const totalStart = performance.now();
    this.ensureCapacities(m, n);

    const md = this.matchBuf.i32();
    md.fill(0);
    const numSlots = ctx.gameType === 'doubles' ? 2 : 1;
    md[0] = numSlots;
    md[1] = state.sides[0].pokemon.length;
    md[2] = state.sides[1].pokemon.length;
    md[3] = state.sides[0].active[0] ?? -1;
    md[4] = numSlots > 1 ? (state.sides[0].active[1] ?? -1) : -1;
    md[5] = state.sides[1].active[0] ?? -1;
    md[6] = numSlots > 1 ? (state.sides[1].active[1] ?? -1) : -1;
    md[7] = encodeWeather(state.field.weather);
    md[8] = encodeTerrain(state.field.terrain);
    md[9] = state.field.trickRoomTurns;
    md[10] = state.sides[0].tailwindTurns;
    md[11] = state.sides[1].tailwindTurns;
    md[12] = state.sides[0].reflectTurns;
    md[13] = state.sides[0].lightScreenTurns;
    md[14] = state.sides[1].reflectTurns;
    md[15] = state.sides[1].lightScreenTurns;

    // Pre-scan active field auras and No Guard across both sides
    let anyActiveFairyAura = false;
    let anyActiveNoGuard = false;
    for (let s = 0 as 0 | 1; s < 2; s = (s + 1) as 0 | 1) {
      for (const aIdx of state.sides[s].active) {
        if (aIdx < 0) continue;
        const ap = state.sides[s].pokemon[aIdx];
        if (!ap || ap.fainted || !ap.abilityActive || ap.gastroAcid) continue;
        const aab = activeAbilitySpec(ctx.sides[s].team[aIdx], ap);
        if (aab.fairyAura) anyActiveFairyAura = true;
        if (aab.noGuard) anyActiveNoGuard = true;
      }
    }

    for (let s = 0 as 0 | 1; s < 2; s = (s + 1) as 0 | 1) {
      const sideState = state.sides[s];
      const staticTeam = ctx.sides[s].team;
      for (let p = 0; p < sideState.pokemon.length; p++) {
        const ps = sideState.pokemon[p];
        const sp: StaticPokemonData = staticTeam[p];
        const off = FIELD_HEADER_INTS + (s * MAX_MONS_PER_SIDE + p) * MON_TOTAL_INTS;
        const stats = activeStats(sp, ps);
        const types = activeTypes(sp, ps);
        const ab = activeAbilitySpec(sp, ps);
        const item = activeItemSpec(ctx, sp, ps);
        const moves = activeMoves(sp, ps);
        const abActive = ps.abilityActive && !ps.gastroAcid;
        const isMonGrounded = !types.includes('Flying') && !(abActive && ab.id === 'levitate');

        const curHp = ps.fainted ? 0 : hpMin(ps);
        md[off + 0] = curHp;
        md[off + 1] = sp.maxhp;
        md[off + 2] = stats.atk;
        md[off + 3] = stats.def;
        md[off + 4] = stats.spa;
        md[off + 5] = stats.spd;
        md[off + 6] = stats.spe;
        md[off + 7] = sp.level;
        md[off + 8] = typeNameToId(types[0]);
        md[off + 9] = types.length > 1 ? typeNameToId(types[1]) : -1;
        md[off + 10] = encodeStatus(ps.status);
        md[off + 11] = encodeItemFlags(item ? item.id : '');
        md[off + 12] = encodeAbilityFlags(ab ? ab.id : '', !ps.disguiseBusted);
        md[off + 13] = ps.boosts[0];
        md[off + 14] = ps.boosts[1];
        md[off + 15] = ps.boosts[2];
        md[off + 16] = ps.boosts[3];
        md[off + 17] = ps.boosts[4];
        md[off + 18] = ps.protectStreak;
        md[off + 19] = ps.activeTurns;

        // Pack Mega Evolution overlay if available
        if (sp.megaForme && !ps.megaEvolved && !sideState.megaUsed) {
          const megaOff = off + MON_BASE_INTS + MAX_MOVES * MOVE_INTS;
          const mf = sp.megaForme;
          md[megaOff + 0] = mf.stats.atk;
          md[megaOff + 1] = mf.stats.def;
          md[megaOff + 2] = mf.stats.spa;
          md[megaOff + 3] = mf.stats.spd;
          md[megaOff + 4] = mf.stats.spe;
          md[megaOff + 5] = typeNameToId(mf.types[0]);
          md[megaOff + 6] = mf.types.length > 1 ? typeNameToId(mf.types[1]) : -1;
          md[megaOff + 7] = encodeAbilityFlags(mf.abilityId, false);
        }

        let faintedCount = 0;
        for (let fp = 0; fp < sideState.pokemon.length; fp++) {
          if (sideState.pokemon[fp].fainted) faintedCount++;
        }
        for (let mi = 0; mi < Math.min(MAX_MOVES, moves.length); mi++) {
          const mv = moves[mi];
          const mOff = off + MON_BASE_INTS + mi * MOVE_INTS;
          let effBp = mv.basePower;
          let effType = mv.type;
          let effPri = mv.priority;
          let effAcc = mv.accuracy === true ? 101 : Math.round(mv.accuracy);
          let extraSpread = false;

          if (mv.specialKind === 'last-respects') {
            effBp = 50 + 50 * faintedCount;
          } else if (mv.specialKind === 'facade' && ps.status !== '') {
            effBp = 140;
          } else if (mv.specialKind === 'acrobatics' && !ps.itemActive) {
            effBp = 110;
          } else if (mv.id === 'eruption' || mv.id === 'waterspout') {
            effBp = Math.max(1, Math.floor(150 * curHp / Math.max(1, sp.maxhp)));
          } else if (mv.specialKind === 'body-press') {
            effBp = Math.round((effBp || 80) * stats.def / Math.max(1, stats.atk));
          } else if (mv.id === 'weatherball' && state.field.weather !== '') {
            effBp = 100;
            if (state.field.weather === 'sun') effType = 'Fire';
            else if (state.field.weather === 'rain') effType = 'Water';
            else if (state.field.weather === 'sand') effType = 'Rock';
            else if (state.field.weather === 'snow') effType = 'Ice';
          } else if (mv.specialKind === 'electro-shot' && state.field.weather !== 'rain') {
            effBp = Math.round(effBp * 0.5);
          } else if (mv.specialKind === 'solar-beam' && state.field.weather !== 'sun') {
            effBp = Math.round(effBp * 0.5);
          } else if (mv.category !== 'Status' && effBp <= 0) {
            effBp = 80;
          }

          if (mv.id === 'expandingforce' && state.field.terrain === 'psychic' && isMonGrounded) {
            effBp = Math.round(effBp * 1.5);
            extraSpread = true;
          }
          if (mv.id === 'grassyglide' && state.field.terrain === 'grassy' && isMonGrounded) {
            effPri += 1;
          }

          if (mv.category !== 'Status') {
            if (abActive) {
              if (ab.ateType && effType === 'Normal') {
                effType = ab.ateType;
                effBp = Math.round(effBp * 1.2);
              } else if (ab.liquidVoice && mv.sound) {
                effType = 'Water';
              }
              if (ab.toughClaws && mv.contact) effBp = Math.round(effBp * 1.3);
              if (ab.sharpness && mv.slicing) effBp = Math.round(effBp * 1.5);
              if (ab.strongJaw && mv.bite) effBp = Math.round(effBp * 1.5);
              if (ab.ironFist && mv.punch) effBp = Math.round(effBp * 1.2);
              if (ab.megaLauncher && mv.pulse) effBp = Math.round(effBp * 1.5);
              if (ab.punkRock && mv.sound) effBp = Math.round(effBp * 1.3);
              if (ab.sheerForce && mv.secondaries.length > 0) effBp = Math.round(effBp * 1.3);
              if (ab.reckless && mv.recoil) effBp = Math.round(effBp * 1.2);
              if (ab.waterBubble && effType === 'Water') effBp = Math.round(effBp * 2.0);
            }
            if (item && ps.itemActive && item.archetype === 'type-boost' && item.affectedType === effType) {
              effBp = Math.round(effBp * 1.2);
            }
            if (anyActiveFairyAura && effType === 'Fairy') {
              effBp = Math.round(effBp * 1.33);
            }
          }

          if (anyActiveNoGuard || (abActive && ab.noGuard)) {
            effAcc = 101;
          } else if (mv.id === 'blizzard' && state.field.weather === 'snow') {
            effAcc = 101;
          } else if ((mv.id === 'hurricane' || mv.id === 'thunder') && state.field.weather === 'rain') {
            effAcc = 101;
          }

          let boostMask = 0;
          if (mv.category === 'Status') {
            if (mv.selfBoosts) {
              const sb = mv.selfBoosts;
              boostMask =
                (Math.max(0, Math.min(3, sb.atk || 0))) |
                (Math.max(0, Math.min(3, sb.def || 0)) << 3) |
                (Math.max(0, Math.min(3, sb.spa || 0)) << 6) |
                (Math.max(0, Math.min(3, sb.spd || 0)) << 9) |
                (Math.max(0, Math.min(3, sb.spe || 0)) << 12);
            } else if (mv.targetBoosts) {
              const tb = mv.targetBoosts;
              boostMask =
                (Math.max(0, Math.min(3, -(tb.atk || 0)))) |
                (Math.max(0, Math.min(3, -(tb.def || 0))) << 3) |
                (Math.max(0, Math.min(3, -(tb.spa || 0))) << 6) |
                (Math.max(0, Math.min(3, -(tb.spd || 0))) << 9) |
                (Math.max(0, Math.min(3, -(tb.spe || 0))) << 12);
            }
          }

          md[mOff + 0] = effBp;
          md[mOff + 1] = typeNameToId(effType);
          md[mOff + 2] = mv.category === 'Physical' ? 0 : (mv.category === 'Special' ? 1 : 2);
          md[mOff + 3] = effPri;
          md[mOff + 4] = effAcc;
          md[mOff + 5] = boostMask;

          let spKind = SP_NORMAL;
          if (mv.specialKind === 'protect' || mv.specialKind === 'spiky-shield' ||
              mv.specialKind === 'kings-shield' || mv.specialKind === 'baneful-bunker') {
            spKind = SP_PROTECT;
          } else if (mv.specialKind === 'fake-out') spKind = SP_FAKE_OUT;
          else if (mv.specialKind === 'sucker-punch') spKind = SP_SUCKER_PUNCH;
          else if (mv.id === 'helpinghand') spKind = SP_HELPING_HAND;
          else if (mv.id === 'followme' || mv.id === 'ragepowder') spKind = SP_FOLLOW_ME;
          else if (mv.id === 'tailwind') spKind = SP_TAILWIND;
          else if (mv.id === 'trickroom') spKind = SP_TRICK_ROOM;
          else if (mv.selfSwitch) spKind = SP_PIVOT;
          else if (mv.specialKind === 'heal-half' || mv.specialKind === 'roost' || mv.specialKind === 'heal-weather') {
            spKind = SP_HEAL_HALF;
          } else if (mv.specialKind === 'haze') spKind = SP_HAZE;
          else if (mv.drain && mv.drain[0] > 0) spKind = SP_DRAIN;
          else if (mv.recoil && mv.recoil[0] > 0) spKind = SP_RECOIL;
          else if (mv.category === 'Status') {
            if (mv.selfBoosts && Object.values(mv.selfBoosts).some(v => (v ?? 0) > 0)) spKind = SP_BOOST_SELF;
            else if (mv.targetBoosts && Object.values(mv.targetBoosts).some(v => (v ?? 0) < 0)) spKind = SP_DROP_FOE;
            else if (mv.statusInflict) spKind = SP_STATUS;
          }
          md[mOff + 6] = spKind;

          let mflags = 0;
          if (mv.critRatio >= 4) mflags |= MF_ALWAYS_CRIT;
          if (mv.multihit === 2) mflags |= MF_MULTI2;
          else if (mv.multihit === 3 || Array.isArray(mv.multihit)) mflags |= MF_MULTI3;
          if (extraSpread || mv.target === 'allAdjacentFoes') mflags |= MF_SPREAD_FOES;
          else if (mv.target === 'allAdjacent') mflags |= MF_SPREAD_ALL;
          if (mv.specialKind === 'feint' || !mv.protectable) mflags |= MF_IGNORE_PROTECT;
          if (mv.selfBoosts && Object.values(mv.selfBoosts).some(v => (v ?? 0) < 0)) mflags |= MF_SELF_DROP;
          md[mOff + 7] = mflags;
        }
      }
    }

    const a1u = this.actions1Buf!.u32();
    for (let i = 0; i < m; i++) {
      a1u[i * 2] = encodeSlotAction(actions1[i][0], 1);
      a1u[i * 2 + 1] = numSlots > 1 ? encodeSlotAction(actions1[i][1], 1) : 0;
    }
    const a2u = this.actions2Buf!.u32();
    for (let j = 0; j < n; j++) {
      a2u[j * 2] = encodeSlotAction(actions2[j][0], 0);
      a2u[j * 2 + 1] = numSlots > 1 ? encodeSlotAction(actions2[j][1], 0) : 0;
    }

    const p = this.paramsUniform;
    p[0] = m;
    p[1] = n;
    p[2] = options.rolloutsPerCell ?? 4;
    p[3] = options.horizonTurns ?? 6;
    p[4] = (options.seed ?? 0x51a7c3d1) >>> 0;

    const timing: MetalDispatchTiming = this.backend.dispatch1D(
      this.kernelHandle,
      [
        this.matchBuf,
        this.typeChartBuf,
        this.actions1Buf!,
        this.actions2Buf!,
        this.payoffBuf!,
      ],
      this.paramsUniform,
      m * n,
      128,
    );

    const payoff = new Float32Array(m * n);
    payoff.set(this.payoffBuf!.f32().subarray(0, m * n));

    const matStart = performance.now();
    const solved = this.matrixSolver.solveBatch(1, m, n, payoff, {
      iterations: options.pcfrIterations ?? 96,
      certifyFp64: false,
    });
    const matrixMs = performance.now() - matStart;

    const p1Strategy = new Float32Array(m);
    const p2Strategy = new Float32Array(n);
    p1Strategy.set(solved.p1.subarray(0, m));
    p2Strategy.set(solved.p2.subarray(0, n));

    // Compute rowPrior[i] = 0.7 * E_q[V_hat(i, .)] + 0.3 * min_j V_hat(i, j)
    // and colPrior[j] = 0.7 * E_p[V_hat(., j)] + 0.3 * max_i V_hat(i, j)
    const rowPrior = new Float32Array(m);
    const colPrior = new Float32Array(n);
    for (let i = 0; i < m; i++) {
      const base = i * n;
      let ev = 0;
      let minV = Infinity;
      for (let j = 0; j < n; j++) {
        const v = payoff[base + j];
        ev += v * p2Strategy[j];
        if (v < minV) minV = v;
      }
      rowPrior[i] = 0.7 * ev + 0.3 * minV;
    }
    for (let j = 0; j < n; j++) {
      let ev = 0;
      let maxV = -Infinity;
      for (let i = 0; i < m; i++) {
        const v = payoff[i * n + j];
        ev += v * p1Strategy[i];
        if (v > maxV) maxV = v;
      }
      colPrior[j] = 0.7 * ev + 0.3 * maxV;
    }

    const estVal = 0.5 * (solved.lowerBounds[0] + solved.upperBounds[0]);

    return {
      payoff,
      rowPrior,
      colPrior,
      p1Strategy,
      p2Strategy,
      value: estVal,
      rolloutMs: timing.wallMs,
      matrixMs,
      totalMs: performance.now() - totalStart,
    };
  }
}
