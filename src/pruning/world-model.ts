import {
  activeAbilitySpec,
  activeItemSpec,
  activeMoves,
  activeStats,
  activeTypes,
  DamageBatchCache,
  effectiveFieldWeather,
  effectiveSpeed,
  isGrounded,
  isItemEffectActive,
  legalSideActions,
  resolveMoveType,
  stepBattle,
  typeEffectiveness,
  createDoublesActionScorer,
  type DynamicState,
  type PokemonState,
  type SideAction,
  type SlotAction,
  type StaticBattleContext,
  type StaticMoveData,
} from '../engine';
import {applyBoostToStat, type DamageRollOptions} from '../engine/damage';
import {legalBenchSwitches} from '../engine/state';
import {extractBattleFeatures, type ActionPruningModel} from './features';

export const WORLD_ENTITY_COUNT = 9;
export const WORLD_ENTITY_DIM = 16;

export const WORLD_MON_FIELD_NAMES = [
  'deltaHpFrac',
  'hpFracAfter',
  'aliveAfter',
  'deltaAlive',
  'onFieldAfter',
  'switchedThisTurn',
  'subHpFracAfter',
  'postMaxOffense',
  'postMaxThreat',
  'postSpeedAdv',
  'deltaAtkSpaBoost',
  'deltaDefSpdSpeBoost',
  'statusAfflictedAfter',
  'volatileLockedAfter',
  'assetIntactAfter',
  'underPressureHpAfter',
] as const;

export const WORLD_GLOBAL_FIELD_NAMES = [
  'ownTailwindAfter',
  'foeTailwindAfter',
  'trickRoomAfter',
  'deltaOwnTailwind',
  'deltaFoeTailwind',
  'deltaTrickRoom',
  'weatherSunAfter',
  'weatherRainAfter',
  'weatherSandSnowAfter',
  'terrainElecGrassAfter',
  'terrainPsyMistyAfter',
  'ownScreensAfter',
  'foeScreensAfter',
  'ownHazardsAfter',
  'foeHazardsAfter',
  'terminalOutcome',
] as const;

export type WorldMonFieldName = (typeof WORLD_MON_FIELD_NAMES)[number];
export type WorldGlobalFieldName = (typeof WORLD_GLOBAL_FIELD_NAMES)[number];

export type CounterPoolCategory =
  | 'attackSpread'
  | 'protectAttack'
  | 'speedCtrlSupport'
  | 'switch';

export const STRATIFIED_CATEGORY_BUDGETS: Readonly<Record<CounterPoolCategory, number>> = {
  attackSpread: 0.55,
  protectAttack: 0.20,
  speedCtrlSupport: 0.15,
  switch: 0.10,
};

export interface StratifiedCounterPoolEntry {
  readonly action: SideAction;
  readonly weight: number;
  readonly category: CounterPoolCategory;
  readonly isThreat: boolean;
}

export interface WorldModelOptions {
  /** Target compact opponent counter-pool size (default 10, clamped to legal actions). */
  counterPoolSize?: number;
  /** Deterministic base seed for compute-mode rollouts. */
  seed?: number;
  /** Optional symmetric opponent pruning model for counter-pool selection & weighting. */
  opponentModel?: ActionPruningModel;
}

export type ObjectiveWorldModelOptions = WorldModelOptions;

export interface WorldModelMatrixResult {
  readonly matrix: Float32Array;
  readonly numActions: number;
  readonly entityCount: number;
  readonly entityDim: number;
  readonly counterPoolSize: number;
}

const PROTECT_SPECIAL_KINDS = new Set([
  'protect',
  'spiky-shield',
  'kings-shield',
  'baneful-bunker',
  'endure',
  'wide-guard',
  'quick-guard',
]);

const SPEED_CTRL_SUPPORT_SPECIAL_KINDS = new Set([
  'tailwind',
  'trick-room',
  'fake-out',
  'redirect',
  'helping-hand',
  'quash',
  'after-you',
  'parting-shot',
  'chilly-reception',
  'reflect',
  'light-screen',
  'aurora-veil',
  'set-weather',
  'set-terrain',
  'taunt',
  'encore',
  'haze',
  'clear-smog',
  'heal-pulse',
  'pollen-puff',
  'ally-switch',
  'follow-me',
  'instruct',
  'safeguard',
  'disable',
  'yawn',
  'perish-song',
]);

function clamp(v: number, lo: number, hi: number): number {
  if (!Number.isFinite(v)) return lo;
  return v < lo ? lo : v > hi ? hi : v;
}

function clamp01(v: number): number {
  return clamp(v, 0, 1);
}

function createSplitMixRng(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x9e3779b9) >>> 0;
    let z = state;
    z = Math.imul(z ^ (z >>> 16), 0x85ebca6b) >>> 0;
    z = Math.imul(z ^ (z >>> 13), 0xc2b2ae35) >>> 0;
    return ((z ^ (z >>> 16)) >>> 0) / 4294967296;
  };
}

function hashPairSeed(baseSeed: number, a: number, b: number): number {
  let h = baseSeed >>> 0;
  h ^= Math.imul((a + 1) >>> 0, 0x9e3779b1);
  h = Math.imul(h ^ (h >>> 15), 0x85ebca77) >>> 0;
  h ^= Math.imul((b + 1) >>> 0, 0xc2b2ae3d);
  h = Math.imul(h ^ (h >>> 13), 0x27d4eb2f) >>> 0;
  return h >>> 0;
}

function expectedPokemonHp(p: PokemonState): number {
  if (p.fainted || p.hp <= 0) return 0;
  if (p.hpDist && p.hpDist.length > 0) {
    let sum = 0;
    for (let i = 0; i < p.hpDist.length; i++) {
      sum += p.hpDist[i].hp * p.hpDist[i].prob;
    }
    return sum;
  }
  return p.hp;
}

function isPokemonAlive(p: PokemonState): boolean {
  return !p.fainted && expectedPokemonHp(p) > 0;
}

function isMoveDamaging(m: StaticMoveData): boolean {
  return m.category !== 'Status' && (m.basePower > 0 || m.fixedDamage !== null);
}

/**
 * Match `src/pruning/features.ts` orderedTeamIndices 100%:
 * slot 0 active, slot 1 active, then bench in team order (up to 4).
 */
function orderedTeamIndices(state: DynamicState, sideIdx: 0 | 1): number[] {
  const side = state.sides[sideIdx];
  const order: number[] = [];
  const used = new Set<number>();
  for (let sl = 0; sl < side.active.length && sl < 2; sl++) {
    const idx = side.active[sl];
    if (idx >= 0 && idx < side.pokemon.length && !used.has(idx)) {
      order.push(idx);
      used.add(idx);
    }
  }
  for (let i = 0; i < side.pokemon.length && order.length < 4; i++) {
    if (!used.has(i)) {
      order.push(i);
      used.add(i);
    }
  }
  return order;
}

function effectiveMoveAccuracy(
  ctx: StaticBattleContext,
  state: DynamicState,
  atkSide: 0 | 1,
  atkIdx: number,
  defSide: 0 | 1,
  defIdx: number,
  move: StaticMoveData
): number {
  if (move.accuracy === true) return 1.0;
  const atkSp = ctx.sides[atkSide].team[atkIdx];
  const atkP = state.sides[atkSide].pokemon[atkIdx];
  const defSp = ctx.sides[defSide].team[defIdx];
  const defP = state.sides[defSide].pokemon[defIdx];
  const atkAb = activeAbilitySpec(atkSp, atkP);
  const defAb = activeAbilitySpec(defSp, defP);
  const atkAbActive = atkP.abilityActive && !atkP.gastroAcid;
  const defAbActive = defP.abilityActive && !defP.gastroAcid;
  if ((atkAbActive && atkAb.noGuard) || (defAbActive && defAb.noGuard)) return 1.0;

  const weather = effectiveFieldWeather(ctx, state);
  let rawAcc = move.accuracy;
  if (move.specialKind === 'weather-acc-rain') {
    if (weather === 'rain') rawAcc = 100;
    else if (weather === 'sun') rawAcc = 50;
  } else if (move.specialKind === 'weather-acc-snow' && weather === 'snow') {
    rawAcc = 100;
  }
  if (atkAbActive && atkAb.compoundEyes) rawAcc *= 1.3;
  if (atkAbActive && atkAb.hustle && move.category === 'Physical') rawAcc *= 0.8;
  return clamp01(rawAcc / 100);
}

function effectiveHitCount(
  ctx: StaticBattleContext,
  state: DynamicState,
  atkSide: 0 | 1,
  atkIdx: number,
  move: StaticMoveData
): number {
  if (!move.multihit) return 1;
  const atkSp = ctx.sides[atkSide].team[atkIdx];
  const atkP = state.sides[atkSide].pokemon[atkIdx];
  const atkAb = activeAbilitySpec(atkSp, atkP);
  const atkAbActive = atkP.abilityActive && !atkP.gastroAcid;
  if (atkAbActive && atkAb.skillLink) {
    return Array.isArray(move.multihit) ? move.multihit[1] : move.multihit;
  }
  if (Array.isArray(move.multihit)) {
    return move.multihit[0] === 2 && move.multihit[1] === 5
      ? 3.1
      : (move.multihit[0] + move.multihit[1]) / 2;
  }
  return move.multihit;
}

function isMoveAbilityOrTerrainImmune(
  ctx: StaticBattleContext,
  state: DynamicState,
  atkSide: 0 | 1,
  atkIdx: number,
  defSide: 0 | 1,
  defIdx: number,
  move: StaticMoveData,
  moveType: string
): boolean {
  const atkSp = ctx.sides[atkSide].team[atkIdx];
  const atkP = state.sides[atkSide].pokemon[atkIdx];
  const defSp = ctx.sides[defSide].team[defIdx];
  const defP = state.sides[defSide].pokemon[defIdx];
  const atkAb = activeAbilitySpec(atkSp, atkP);
  const defAb = activeAbilitySpec(defSp, defP);
  const atkAbActive = atkP.abilityActive && !atkP.gastroAcid;
  const moldBreaker = atkAbActive && !!atkAb.moldBreaker;
  const defAbActive = defP.abilityActive && !defP.gastroAcid && !moldBreaker;

  const terrain = state.field.terrain;
  const atkGrounded = isGrounded(atkSp, atkP, state);
  const defGrounded = isGrounded(defSp, defP, state);

  let prio = move.priority;
  if (atkAbActive && atkAb.galeWings && moveType === 'Flying' && expectedPokemonHp(atkP) >= atkSp.maxhp) {
    prio += 1;
  }
  if (move.specialKind === 'grassy-glide' && terrain === 'grassy' && atkGrounded) {
    prio += 1;
  }
  if (prio > 0 && terrain === 'psychic' && defGrounded) return true;
  if (prio > 0 && defAbActive && defAb.priorityBlock) return true;

  if (defAbActive) {
    if (move.sound && defAb.soundproof) return true;
    if (move.bullet && defAb.bulletproof) return true;
    if (moveType === 'Fire' && defAb.flashFire) return true;
    if (moveType === 'Water' && defAb.drySkin) return true;
    if (defAb.immuneType === moveType) {
      if (moveType !== 'Ground' || !defGrounded || defAb.immuneHealQuarter) {
        return true;
      }
    }
    if (moveType === 'Ground' && defAb.eelevate && !defGrounded) return true;
  }

  return false;
}

function estimateSingleMoveExpectedDmgFrac(
  ctx: StaticBattleContext,
  state: DynamicState,
  atkSide: 0 | 1,
  atkIdx: number,
  defSide: 0 | 1,
  defIdx: number,
  move: StaticMoveData,
  isSpreadContext: boolean,
  damageCache: DamageBatchCache
): number {
  const atkSp = ctx.sides[atkSide].team[atkIdx];
  const atkP = state.sides[atkSide].pokemon[atkIdx];
  const defSp = ctx.sides[defSide].team[defIdx];
  const defP = state.sides[defSide].pokemon[defIdx];
  const defHp = expectedPokemonHp(defP);
  if (defP.fainted || defHp <= 0) return 0;
  if (!isMoveDamaging(move)) return 0;
  if (move.specialKind === 'fake-out' && atkP.activeTurns > 0) return 0;
  if (move.specialKind === 'flinch-only-turn1' && atkP.activeTurns > 0) return 0;

  const atkAb = activeAbilitySpec(atkSp, atkP);
  const defAb = activeAbilitySpec(defSp, defP);
  const atkAbActive = atkP.abilityActive && !atkP.gastroAcid;
  const moldBreaker = atkAbActive && !!atkAb.moldBreaker;
  const defAbActive = defP.abilityActive && !defP.gastroAcid && !moldBreaker;

  const {type: moveType} = resolveMoveType(ctx, state, atkSide, atkIdx, move);

  const defTypes = activeTypes(defSp, defP);
  const acc = effectiveMoveAccuracy(ctx, state, atkSide, atkIdx, defSide, defIdx, move);
  if (acc <= 0) return 0;

  const sk = move.specialKind;
  if (sk === 'counter' || sk === 'mirror-coat' || sk === 'metal-burst') {
    return 0;
  }
  if (sk === 'half-hp' || sk === 'final-gambit' || sk === 'endeavor' || sk === 'ohko') {
    const eff = typeEffectiveness(ctx, moveType, defTypes, atkAbActive && !!atkAb.scrappy, sk);
    if (eff.immune) return 0;
    if (isMoveAbilityOrTerrainImmune(ctx, state, atkSide, atkIdx, defSide, defIdx, move, moveType)) {
      return 0;
    }
    const atkHp = expectedPokemonHp(atkP);
    const rawDmg = sk === 'half-hp'
      ? Math.max(1, Math.floor(defHp / 2))
      : sk === 'final-gambit'
        ? Math.max(1, atkHp)
        : sk === 'endeavor'
          ? Math.max(0, defHp - atkHp)
          : defHp;
    return clamp((rawDmg * acc) / Math.max(1, defHp), 0, 1.5);
  }

  const defItemSpec = isItemEffectActive(state, defSp, defP) ? activeItemSpec(ctx, defSp, defP) : null;
  const critGuaranteed =
    (move.critRatio >= 4 || (atkAbActive && !!atkAb.merciless && (defP.status === 'psn' || defP.status === 'tox'))) &&
    !(defAbActive && defAb.battleArmor);
  const resistBerryActive =
    defItemSpec?.archetype === 'resist-berry' &&
    defItemSpec.affectedType === moveType &&
    (moveType === 'Normal' || typeEffectiveness(ctx, moveType, defTypes, atkAbActive && !!atkAb.scrappy, sk).mod > 0);
  const atFullHp = !defP.hpDist && defP.hp === defSp.maxhp;

  const opts: DamageRollOptions = {
    isCrit: critGuaranteed,
    isSpread: isSpreadContext,
    pinchActive: expectedPokemonHp(atkP) * 3 <= atkSp.maxhp,
    multiscaleActive: atFullHp,
    bypassProtect: false,
    resistBerryActive,
    teraShellActive: defAbActive && !!defAb.teraShell && atFullHp,
  };

  const rolls = damageCache.getOrCompute(ctx, state, atkSide, atkIdx, defSide, defIdx, move, opts);
  if (rolls.immune || rolls.rolls.length === 0) return 0;
  if (isMoveAbilityOrTerrainImmune(ctx, state, atkSide, atkIdx, defSide, defIdx, move, rolls.effectiveType)) {
    return 0;
  }

  const hitCount = effectiveHitCount(ctx, state, atkSide, atkIdx, move);
  let sumDmg = 0;
  for (let r = 0; r < rolls.rolls.length; r++) {
    sumDmg += rolls.rolls[r] * hitCount;
  }
  const meanDmg = sumDmg / rolls.rolls.length;
  return clamp((meanDmg * acc) / Math.max(1, defHp), 0, 1.5);
}

function maxExpectedDamageBetweenPokemon(
  ctx: StaticBattleContext,
  state: DynamicState,
  atkSide: 0 | 1,
  atkIdx: number,
  defSide: 0 | 1,
  defIdx: number,
  aliveDefActiveCount: number,
  aliveAtkPartner: boolean,
  damageCache: DamageBatchCache
): number {
  const atkSp = ctx.sides[atkSide].team[atkIdx];
  const atkP = state.sides[atkSide].pokemon[atkIdx];
  if (!isPokemonAlive(atkP)) return 0;
  const moves = activeMoves(atkSp, atkP);

  let bestDmg = 0;
  for (let mi = 0; mi < moves.length; mi++) {
    if ((atkP.pp[mi] ?? 0) <= 0) continue;
    if (atkP.choiceLockedMoveIdx >= 0 && atkP.choiceLockedMoveIdx !== mi) continue;
    if (atkP.encoreTurns > 0 && atkP.encoreMoveIdx >= 0 && atkP.encoreMoveIdx !== mi) continue;
    if (atkP.disabledTurns > 0 && atkP.disabledMoveIdx === mi) continue;

    const mv = moves[mi];
    if (!isMoveDamaging(mv)) continue;
    const isSpreadMove = mv.target === 'allAdjacentFoes' || mv.target === 'allAdjacent';
    const isSpreadContext = isSpreadMove && (aliveDefActiveCount > 1 || (mv.target === 'allAdjacent' && aliveAtkPartner));
    const dmg = estimateSingleMoveExpectedDmgFrac(
      ctx,
      state,
      atkSide,
      atkIdx,
      defSide,
      defIdx,
      mv,
      isSpreadContext,
      damageCache
    );
    if (dmg > bestDmg) bestDmg = dmg;
  }
  return bestDmg;
}

function quickExpectedDamageFrac(
  ctx: StaticBattleContext,
  state: DynamicState,
  atkSide: 0 | 1,
  atkIdx: number,
  defSide: 0 | 1,
  defIdx: number,
  move: StaticMoveData
): number {
  const atkSp = ctx.sides[atkSide].team[atkIdx];
  const atkP = state.sides[atkSide].pokemon[atkIdx];
  const defSp = ctx.sides[defSide].team[defIdx];
  const defP = state.sides[defSide].pokemon[defIdx];
  const defHp = expectedPokemonHp(defP);
  if (defP.fainted || defHp <= 0) return 0;
  if (!isMoveDamaging(move)) return 0;

  const atkStats = activeStats(atkSp, atkP);
  const defStats = activeStats(defSp, defP);
  const atkAb = activeAbilitySpec(atkSp, atkP);
  const defAb = activeAbilitySpec(defSp, defP);
  const atkAbActive = atkP.abilityActive && !atkP.gastroAcid;
  const defAbActive = defP.abilityActive && !defP.gastroAcid && !(atkAbActive && atkAb.moldBreaker);
  const atkTypes = activeTypes(atkSp, atkP);
  const defTypes = activeTypes(defSp, defP);

  if (defAbActive) {
    if (move.sound && defAb.soundproof) return 0;
    if (move.bullet && defAb.bulletproof) return 0;
    if (move.type === 'Fire' && defAb.flashFire) return 0;
    if (move.type === 'Water' && defAb.drySkin) return 0;
    if (defAb.immuneType === move.type) {
      if (move.type !== 'Ground' || !isGrounded(defSp, defP, state) || defAb.immuneHealQuarter) {
        return 0;
      }
    }
    if (move.type === 'Ground' && defAb.eelevate && !isGrounded(defSp, defP, state)) return 0;
  }

  const eff = typeEffectiveness(ctx, move.type, defTypes, atkAbActive && !!atkAb.scrappy, move.specialKind);
  if (eff.immune) return 0;
  const typeMult = eff.mod >= 0 ? (1 << eff.mod) : (1 / (1 << -eff.mod));
  const isPhys = move.category === 'Physical';
  let offStat = Math.max(1, applyBoostToStat(isPhys ? atkStats.atk : atkStats.spa, atkP.boosts[isPhys ? 0 : 2]));
  if (isPhys && atkP.status === 'brn' && !(atkAbActive && atkAb.guts)) offStat *= 0.5;
  if (isPhys && atkAbActive && atkAb.hugePower) offStat *= 2;
  const defStat = Math.max(1, applyBoostToStat(isPhys ? defStats.def : defStats.spd, defP.boosts[isPhys ? 1 : 3]));
  let bp = move.basePower || 60;
  if (move.multihit) bp *= Array.isArray(move.multihit) ? 3.1 : move.multihit;
  const isSpread = move.target === 'allAdjacentFoes' || move.target === 'allAdjacent';
  const stab = atkTypes.includes(move.type) ? 1.5 : 1.0;
  const weather = effectiveFieldWeather(ctx, state);
  let mod = stab * typeMult * (isSpread ? 0.75 : 1.0);
  if (weather === 'rain' && move.type === 'Water') mod *= 1.5;
  else if (weather === 'sun' && move.type === 'Fire') mod *= 1.5;
  const rawDmg = (((22 * bp * offStat) / defStat) / 50 + 2) * mod;
  const acc = move.accuracy === true ? 1 : Math.min(1, move.accuracy / 100);
  return clamp((rawDmg / Math.max(1, defHp)) * acc, 0, 1.5);
}

/**
 * Score a bench switch/revive candidate by quick post-switch offense, defensive safety,
 * hazard survival, status condition, and entry utility (Intimidate/weather/terrain/Hospitality).
 */
export function scoreBenchCandidateMatchup(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  benchIdx: number,
  isRevive = false
): number {
  const oppSide: 0 | 1 = sideIdx === 0 ? 1 : 0;
  const mySide = state.sides[sideIdx];
  const foeSide = state.sides[oppSide];
  const sp = ctx.sides[sideIdx].team[benchIdx];
  const p = mySide.pokemon[benchIdx];
  const maxhp = Math.max(1, sp.maxhp);
  const rawHpFrac = isRevive ? 0.5 : clamp01(expectedPokemonHp(p) / maxhp);

  const types = activeTypes(sp, p);
  const ab = activeAbilitySpec(sp, p);
  const abActive = p.abilityActive && !p.gastroAcid;
  const grounded = isGrounded(sp, p, state);
  const moves = activeMoves(sp, p);
  const stats = activeStats(sp, p);

  // Entry hazard cost on switch-in (not applicable if reviving onto bench/active at 50% without hazard check, though switch-in hits hazards)
  let hazardFrac = 0;
  if (!isRevive) {
    if (mySide.stealthRock) {
      const rockEff = typeEffectiveness(ctx, 'Rock', types, false);
      const rockMult = rockEff.immune ? 0 : rockEff.mod >= 0 ? (1 << rockEff.mod) : (1 / (1 << -rockEff.mod));
      hazardFrac += 0.125 * rockMult;
    }
    if (grounded && mySide.spikes > 0) {
      hazardFrac += mySide.spikes === 1 ? 0.125 : mySide.spikes === 2 ? (1 / 6) : 0.25;
    }
  }
  const effHpFrac = Math.max(0.01, rawHpFrac - hazardFrac * 0.8);
  const hazardLethalPen = (!isRevive && hazardFrac >= rawHpFrac) ? -1.0 : 0;

  const myEffSpeed = effectiveSpeed(ctx, state, sideIdx, benchIdx);
  let bestOffScore = 0;
  let worstThreatFrac = 0;
  let hasPhysFoe = false;
  let foeBlocksIntimidate = false;

  for (let fsl = 0; fsl < foeSide.active.length; fsl++) {
    const fIdx = foeSide.active[fsl];
    if (fIdx < 0) continue;
    const fp = foeSide.pokemon[fIdx];
    if (!isPokemonAlive(fp)) continue;
    const fSp = ctx.sides[oppSide].team[fIdx];
    const fStats = activeStats(fSp, fp);
    const fAb = activeAbilitySpec(fSp, fp);
    const fAbActive = fp.abilityActive && !fp.gastroAcid;
    const fMoves = activeMoves(fSp, fp);
    const fSpeed = effectiveSpeed(ctx, state, oppSide, fIdx);

    if (fStats.atk >= fStats.spa * 0.9 || fMoves.some(m => m.category === 'Physical')) {
      hasPhysFoe = true;
    }
    if (fAbActive && (fAb.defiant || fAb.competitive)) {
      foeBlocksIntimidate = true;
    }

    // Offense from candidate -> foe active
    let maxVsFoe = 0;
    for (let mi = 0; mi < moves.length; mi++) {
      if (!isRevive && (p.pp[mi] ?? 0) <= 0) continue;
      const mv = moves[mi];
      if (!isMoveDamaging(mv)) continue;
      const dmg = quickExpectedDamageFrac(ctx, state, sideIdx, benchIdx, oppSide, fIdx, mv);
      if (dmg > maxVsFoe) maxVsFoe = dmg;
    }
    const speedBonus = myEffSpeed > fSpeed ? 0.15 : 0;
    const matchOff = maxVsFoe + (maxVsFoe > 0 ? speedBonus : 0);
    if (matchOff > bestOffScore) bestOffScore = matchOff;

    // Incoming threat from foe active -> candidate
    let foeHasDamaging = false;
    for (let mi = 0; mi < fMoves.length; mi++) {
      if ((fp.pp[mi] ?? 0) <= 0) continue;
      const fmv = fMoves[mi];
      if (!isMoveDamaging(fmv)) continue;
      foeHasDamaging = true;
      const inDmg = quickExpectedDamageFrac(ctx, state, oppSide, fIdx, sideIdx, benchIdx, fmv);
      if (inDmg > worstThreatFrac) worstThreatFrac = inDmg;
    }
    if (!foeHasDamaging) {
      // Fallback STAB type check
      const fTypes = activeTypes(fSp, fp);
      for (let ti = 0; ti < fTypes.length; ti++) {
        const eff = typeEffectiveness(ctx, fTypes[ti], types, fAbActive && !!fAb.scrappy);
        const mult = eff.immune ? 0 : eff.mod >= 0 ? (1 << eff.mod) : (1 / (1 << -eff.mod));
        worstThreatFrac = Math.max(worstThreatFrac, mult * 0.35);
      }
    }
  }

  const defSafety = 1 - Math.min(1.5, worstThreatFrac) / 1.5;

  // Entry utility
  let entryUtility = 0;
  if (abActive) {
    if (ab.intimidate && hasPhysFoe) {
      entryUtility += foeBlocksIntimidate ? -0.10 : 0.30;
    }
    if (ab.setsWeather && effectiveFieldWeather(ctx, state) !== ab.setsWeather) {
      entryUtility += 0.20;
    }
    if (ab.setsTerrain && state.field.terrain !== ab.setsTerrain) {
      entryUtility += 0.20;
    }
    if (ab.hospitality) {
      for (let asl = 0; asl < mySide.active.length; asl++) {
        const aIdx = mySide.active[asl];
        if (aIdx >= 0 && aIdx !== benchIdx) {
          const ap = mySide.pokemon[aIdx];
          if (isPokemonAlive(ap) && expectedPokemonHp(ap) < ctx.sides[sideIdx].team[aIdx].maxhp) {
            entryUtility += 0.18;
            break;
          }
        }
      }
    }
    if (ab.screenCleaner && (foeSide.reflectTurns > 0 || foeSide.lightScreenTurns > 0 || foeSide.auroraVeilTurns > 0)) {
      entryUtility += 0.15;
    }
    if (ab.curiousMedicine || ab.download) {
      entryUtility += 0.10;
    }
  }

  // Status penalty
  let statusPen = 0;
  if (!isRevive && p.status !== '') {
    if (p.status === 'slp' || p.status === 'frz') statusPen = 0.30;
    else if (p.status === 'brn') {
      const hasPhys = moves.some(m => m.category === 'Physical');
      statusPen = (abActive && ab.guts) ? -0.05 : (hasPhys && stats.atk >= stats.spa * 0.85 ? 0.22 : 0.08);
    } else if (p.status === 'par') statusPen = 0.15;
    else if (p.status === 'psn' || p.status === 'tox') statusPen = 0.10;
  }

  return 0.65 * effHpFrac + 0.55 * Math.min(1.5, bestOffScore) + 0.50 * defSafety + entryUtility - statusPen + hazardLethalPen;
}

/**
 * Matchup-aware forced-replacement picker when resolving `phase.kind === 'switch'`.
 */
export function pickMatchupReplacementAction(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1
): SideAction {
  if (state.phase.kind !== 'switch') return [];
  const side = state.sides[sideIdx];
  const pending = state.phase.pendingSlots.filter(p => p.side === sideIdx);
  const usedBench = new Set<number>();
  const out: SlotAction[] = [];

  for (let slot = 0; slot < ctx.activeCount; slot++) {
    const ps = pending.find(p => p.slot === slot);
    if (!ps) {
      out.push({kind: 'pass', slot});
      continue;
    }
    let bestIdx = -1;
    let bestScore = -Infinity;
    for (let i = 0; i < side.pokemon.length; i++) {
      if (usedBench.has(i) || side.active.includes(i)) continue;
      const p = side.pokemon[i];
      if (ps.revive ? !p.fainted : p.fainted) continue;
      const sc = scoreBenchCandidateMatchup(ctx, state, sideIdx, i, !!ps.revive);
      if (sc > bestScore) {
        bestScore = sc;
        bestIdx = i;
      }
    }
    if (bestIdx >= 0) {
      usedBench.add(bestIdx);
      out.push({kind: 'switch', slot, benchIndex: bestIdx});
    } else {
      out.push({kind: 'pass', slot});
    }
  }
  return out;
}

function resolveSwitchPhaseCompute(
  ctx: StaticBattleContext,
  state: DynamicState,
  rng: () => number
): DynamicState {
  let cur = state;
  for (let iter = 0; iter < 4 && cur.phase.kind === 'switch'; iter++) {
    const a0 = pickMatchupReplacementAction(ctx, cur, 0);
    const a1 = pickMatchupReplacementAction(ctx, cur, 1);
    const step = stepBattle(ctx, cur, a0, a1, {
      mode: 'compute',
      hpOutputMode: 'discrete',
      rng,
    });
    if (step.outcomes.length === 0) break;
    cur = step.outcomes[0].state;
  }
  return cur;
}

interface SlotSummary {
  action: SlotAction;
  heurScore: number;
  dmgToFoe0: number;
  dmgToFoe1: number;
  isSpread: boolean;
  isProtect: boolean;
  isSpeedCtrlOrSupport: boolean;
  isSwitch: boolean;
  isAttack: boolean;
  switchMatchupScore: number;
}

function classifySlotAction(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  act: SlotAction,
  scorer: (sa: SideAction) => number,
  benchScoreCache: Map<number, number>
): SlotSummary {
  const heurScore = state.phase.kind === 'turn' ? scorer([act]) : 0;
  if (act.kind === 'switch') {
    let swScore = benchScoreCache.get(act.benchIndex);
    if (swScore === undefined) {
      const isRevive = state.phase.kind === 'switch' &&
        state.phase.pendingSlots.some(ps => ps.side === sideIdx && ps.slot === act.slot && !!ps.revive);
      swScore = scoreBenchCandidateMatchup(ctx, state, sideIdx, act.benchIndex, isRevive);
      benchScoreCache.set(act.benchIndex, swScore);
    }
    return {
      action: act,
      heurScore,
      dmgToFoe0: 0,
      dmgToFoe1: 0,
      isSpread: false,
      isProtect: false,
      isSpeedCtrlOrSupport: false,
      isSwitch: true,
      isAttack: false,
      switchMatchupScore: swScore,
    };
  }
  if (act.kind !== 'move') {
    return {
      action: act,
      heurScore,
      dmgToFoe0: 0,
      dmgToFoe1: 0,
      isSpread: false,
      isProtect: false,
      isSpeedCtrlOrSupport: false,
      isSwitch: false,
      isAttack: false,
      switchMatchupScore: 0,
    };
  }

  const oppSide: 0 | 1 = sideIdx === 0 ? 1 : 0;
  const pokeIdx = state.sides[sideIdx].active[act.slot];
  if (pokeIdx < 0 || act.moveIndex < 0) {
    return {
      action: act,
      heurScore,
      dmgToFoe0: 0,
      dmgToFoe1: 0,
      isSpread: false,
      isProtect: false,
      isSpeedCtrlOrSupport: false,
      isSwitch: false,
      isAttack: act.moveIndex < 0,
      switchMatchupScore: 0,
    };
  }
  const sp = ctx.sides[sideIdx].team[pokeIdx];
  const p = state.sides[sideIdx].pokemon[pokeIdx];
  const move = activeMoves(sp, p)[act.moveIndex];
  if (!move) {
    return {
      action: act,
      heurScore,
      dmgToFoe0: 0,
      dmgToFoe1: 0,
      isSpread: false,
      isProtect: false,
      isSpeedCtrlOrSupport: false,
      isSwitch: false,
      isAttack: false,
      switchMatchupScore: 0,
    };
  }

  const sk = move.specialKind;
  const isProtect = move.protect || PROTECT_SPECIAL_KINDS.has(sk);
  const isSpread = (move.target === 'allAdjacentFoes' || move.target === 'allAdjacent') && isMoveDamaging(move);
  const isSpeedCtrlOrSupport =
    !isProtect && (
      move.category === 'Status' ||
      SPEED_CTRL_SUPPORT_SPECIAL_KINDS.has(sk) ||
      (move.targetBoosts?.spe ?? 0) < 0 ||
      (move.targetBoosts?.atk ?? 0) < 0 ||
      (move.targetBoosts?.spa ?? 0) < 0 ||
      move.statusInflict !== null ||
      move.secondaries.some(sec =>
        sec.chance >= 100 && (
          (sec.boosts?.spe ?? 0) < 0 ||
          (sec.boosts?.atk ?? 0) < 0 ||
          (sec.boosts?.spa ?? 0) < 0 ||
          sec.status === 'par' ||
          sec.status === 'slp' ||
          sec.status === 'brn'
        )
      )
    );

  const isAllyHit =
    act.targetSide === sideIdx &&
    act.targetSlot !== act.slot &&
    move.category !== 'Status' &&
    sk !== 'pollen-puff';

  let dmgToFoe0 = 0;
  let dmgToFoe1 = 0;
  if (!isAllyHit && isMoveDamaging(move) && !(sk === 'fake-out' && p.activeTurns > 0)) {
    const f0 = state.sides[oppSide].active[0];
    const f1 = state.sides[oppSide].active[1];
    if (f0 !== undefined && f0 >= 0 && (isSpread || (act.targetSide === oppSide && act.targetSlot === 0))) {
      dmgToFoe0 = quickExpectedDamageFrac(ctx, state, sideIdx, pokeIdx, oppSide, f0, move);
    }
    if (f1 !== undefined && f1 >= 0 && (isSpread || (act.targetSide === oppSide && act.targetSlot === 1))) {
      dmgToFoe1 = quickExpectedDamageFrac(ctx, state, sideIdx, pokeIdx, oppSide, f1, move);
    }
  }
  const isAttack = !isProtect && !isAllyHit && isMoveDamaging(move) && !(sk === 'fake-out' && p.activeTurns > 0);

  return {
    action: act,
    heurScore,
    dmgToFoe0,
    dmgToFoe1,
    isSpread,
    isProtect,
    isSpeedCtrlOrSupport,
    isSwitch: false,
    isAttack,
    switchMatchupScore: 0,
  };
}

function assignStratifiedPoolWeights(
  items: Array<{
    action: SideAction;
    heurScore: number;
    category: CounterPoolCategory;
    isThreat: boolean;
  }>
): StratifiedCounterPoolEntry[] {
  if (items.length === 0) return [];

  const byCat = new Map<CounterPoolCategory, number[]>();
  for (let i = 0; i < items.length; i++) {
    const cat = items[i].category;
    let list = byCat.get(cat);
    if (!list) {
      list = [];
      byCat.set(cat, list);
    }
    list.push(i);
  }

  let totalPresentBudget = 0;
  for (const cat of byCat.keys()) {
    totalPresentBudget += STRATIFIED_CATEGORY_BUDGETS[cat];
  }
  if (totalPresentBudget <= 0) totalPresentBudget = 1;

  const weights = new Float64Array(items.length);
  const temp = 120;

  for (const [cat, indices] of byCat.entries()) {
    const catBudget = STRATIFIED_CATEGORY_BUDGETS[cat] / totalPresentBudget;
    let minScore = Infinity;
    for (const idx of indices) {
      if (items[idx].heurScore < minScore) minScore = items[idx].heurScore;
    }

    const rawW = new Float64Array(indices.length);
    let rawSum = 0;
    for (let j = 0; j < indices.length; j++) {
      const score = items[indices[j]].heurScore;
      const w = Math.exp(Math.max(-8, Math.min(0, (minScore - score) / temp)));
      rawW[j] = w;
      rawSum += w;
    }

    const floor = 0.05 / indices.length;
    let normSum = 0;
    const catW = new Float64Array(indices.length);
    for (let j = 0; j < indices.length; j++) {
      catW[j] = floor + (1 - 0.05) * (rawW[j] / (rawSum > 0 ? rawSum : 1));
      normSum += catW[j];
    }

    for (let j = 0; j < indices.length; j++) {
      weights[indices[j]] = catBudget * (catW[j] / (normSum > 0 ? normSum : 1));
    }
  }

  // Final safety normalization to exact sum = 1
  let totalW = 0;
  for (let i = 0; i < weights.length; i++) totalW += weights[i];
  const invTotal = totalW > 0 ? 1 / totalW : 1 / items.length;

  return items.map((it, i) => ({
    action: it.action,
    weight: weights[i] * invTotal,
    category: it.category,
    isThreat: it.isThreat,
  }));
}

const MODEL_POOL_DIVERSITY_FLOOR_MASS = 0.20;

function assignModelPoolWeights(
  items: Array<{
    action: SideAction;
    modelScore: number;
    category: CounterPoolCategory;
    isThreat: boolean;
  }>
): StratifiedCounterPoolEntry[] {
  if (items.length === 0) return [];

  let maxScore = -Infinity;
  const catCounts = new Map<CounterPoolCategory, number>();
  for (let i = 0; i < items.length; i++) {
    const it = items[i];
    if (it.modelScore > maxScore) maxScore = it.modelScore;
    catCounts.set(it.category, (catCounts.get(it.category) ?? 0) + 1);
  }
  if (!Number.isFinite(maxScore)) maxScore = 0;

  const softRaw = new Float64Array(items.length);
  let softSum = 0;
  for (let i = 0; i < items.length; i++) {
    const s = Number.isFinite(items[i].modelScore) ? items[i].modelScore : 0;
    const w = Math.exp(Math.max(-20, Math.min(0, s - maxScore)));
    softRaw[i] = w;
    softSum += w;
  }
  const invSoftSum = softSum > 0 ? 1 / softSum : 1 / items.length;
  const numPresentCats = Math.max(1, catCounts.size);

  const weights = new Float64Array(items.length);
  let totalW = 0;
  for (let i = 0; i < items.length; i++) {
    const p = softRaw[i] * invSoftSum;
    const catCount = catCounts.get(items[i].category) ?? 1;
    const floor = MODEL_POOL_DIVERSITY_FLOOR_MASS / (numPresentCats * catCount);
    const w = (1 - MODEL_POOL_DIVERSITY_FLOOR_MASS) * p + floor;
    weights[i] = w;
    totalW += w;
  }
  const invTotal = totalW > 0 ? 1 / totalW : 1 / items.length;

  return items.map((it, i) => ({
    action: it.action,
    weight: weights[i] * invTotal,
    category: it.category,
    isThreat: it.isThreat,
  }));
}

/**
 * Build stratified 8-12 opponent counter-pool with explicit category weight budgets
 * (`attackSpread ~55%`, `protectAttack ~20%`, `speedCtrlSupport ~15%`, `switch ~10%`)
 * normalized over present categories, preventing heuristic penalties from crushing
 * Protect/Switch to 1-3%.
 *
 * When `opponentModel` is provided, extracts features from `oppSide`'s perspective,
 * scores all opponent legal actions, and selects the pool using model top predictions
 * + softmax weights plus a mandatory category diversity floor.
 */
export function buildStratifiedCounterPool(
  ctx: StaticBattleContext,
  state: DynamicState,
  oppSide: 0 | 1,
  targetSize = 10,
  opponentModel?: ActionPruningModel
): StratifiedCounterPoolEntry[] {
  const oppLegal = legalSideActions(ctx, state, oppSide);
  if (oppLegal.length === 0) return [];
  const cap = Math.max(1, Math.min(targetSize, oppLegal.length));
  const scorer = createDoublesActionScorer(ctx, state, oppSide);
  const benchScoreCache = new Map<number, number>();
  const slotCache = new Map<string, SlotSummary>();

  const getSummary = (act: SlotAction): SlotSummary => {
    const key = act.kind === 'move'
      ? `m:${act.slot}:${act.moveIndex}:${act.targetSide ?? -1}:${act.targetSlot ?? -1}:${act.mega ? 1 : 0}`
      : act.kind === 'switch'
        ? `s:${act.slot}:${act.benchIndex}`
        : `p:${act.slot}`;
    let s = slotCache.get(key);
    if (!s) {
      s = classifySlotAction(ctx, state, oppSide, act, scorer, benchScoreCache);
      slotCache.set(key, s);
    }
    return s;
  };

  interface ScoredCandidate {
    idx: number;
    action: SideAction;
    heurScore: number;
    category: CounterPoolCategory;
    dmg0: number;
    dmg1: number;
    hasSpread: boolean;
    prot0Atk1: boolean;
    atk0Prot1: boolean;
    oneSwitch: boolean;
    isThreat: boolean;
  }

  const candidates: ScoredCandidate[] = new Array(oppLegal.length);
  for (let i = 0; i < oppLegal.length; i++) {
    const sa = oppLegal[i];
    const s0 = getSummary(sa[0]);
    const s1 = sa.length > 1 ? getSummary(sa[1]) : null;
    const baseHeur = state.phase.kind === 'turn' ? scorer(sa) : 0;

    const hasSwitch = s0.isSwitch || (!!s1 && s1.isSwitch);
    const hasProtect = s0.isProtect || (!!s1 && s1.isProtect);
    const hasSpeedCtrlSupport = s0.isSpeedCtrlOrSupport || (!!s1 && s1.isSpeedCtrlOrSupport);

    let category: CounterPoolCategory;
    if (hasSwitch) {
      category = 'switch';
    } else if (hasProtect) {
      category = 'protectAttack';
    } else if (hasSpeedCtrlSupport) {
      category = 'speedCtrlSupport';
    } else {
      category = 'attackSpread';
    }

    // Refine switch ranking using matchup-aware switch quality instead of flat penalty
    const switchBonus = hasSwitch
      ? (s0.isSwitch ? s0.switchMatchupScore : 0) + (s1 && s1.isSwitch ? s1.switchMatchupScore : 0)
      : 0;
    const heurScore = baseHeur - switchBonus * 100;

    const dmg0 = s0.dmgToFoe0 + (s1 ? s1.dmgToFoe0 : 0);
    const dmg1 = s0.dmgToFoe1 + (s1 ? s1.dmgToFoe1 : 0);
    const hasSpread = s0.isSpread || (!!s1 && s1.isSpread);
    const prot0Atk1 = s0.isProtect && !!s1 && s1.isAttack;
    const atk0Prot1 = s0.isAttack && !!s1 && s1.isProtect;
    const oneSwitch = (s0.isSwitch && (!s1 || !s1.isSwitch)) || (!!s1 && s1.isSwitch && !s0.isSwitch);
    const isThreat = s0.isAttack || (!!s1 && s1.isAttack);

    candidates[i] = {
      idx: i,
      action: sa,
      heurScore,
      category,
      dmg0,
      dmg1,
      hasSpread,
      prot0Atk1,
      atk0Prot1,
      oneSwitch,
      isThreat,
    };
  }

  if (opponentModel) {
    const oppFeats = extractBattleFeatures(ctx, state, oppSide, oppLegal);
    const pred = opponentModel.predict(oppFeats);
    if (pred.scores.length !== oppLegal.length) {
      throw new Error(
        `opponentModel returned ${pred.scores.length} scores for ${oppLegal.length} opponent actions`
      );
    }

    interface ModelScoredCandidate extends ScoredCandidate {
      modelScore: number;
    }
    const modelCands: ModelScoredCandidate[] = candidates.map((c, i) => ({
      ...c,
      modelScore: Number.isFinite(pred.scores[i]) ? pred.scores[i] : 0,
    }));
    const byModel = modelCands.slice().sort((a, b) => (b.modelScore - a.modelScore) || (a.idx - b.idx));

    if (oppLegal.length <= cap) {
      return assignModelPoolWeights(
        byModel.map(c => ({
          action: c.action,
          modelScore: c.modelScore,
          category: c.category,
          isThreat: c.isThreat,
        }))
      );
    }

    const picked = new Set<number>();
    const selected: Array<{
      action: SideAction;
      modelScore: number;
      category: CounterPoolCategory;
      isThreat: boolean;
    }> = [];
    const addModelCand = (c: ModelScoredCandidate | undefined): boolean => {
      if (!c || picked.has(c.idx) || selected.length >= cap) return false;
      picked.add(c.idx);
      selected.push({
        action: c.action,
        modelScore: c.modelScore,
        category: c.category,
        isThreat: c.isThreat,
      });
      return true;
    };

    // Mandatory category diversity floor (1 per legal category)
    addModelCand(byModel.find(c => c.category === 'attackSpread'));
    addModelCand(
      byModel.find(c => !picked.has(c.idx) && c.category === 'protectAttack' && (c.prot0Atk1 || c.atk0Prot1)) ??
      byModel.find(c => !picked.has(c.idx) && c.category === 'protectAttack')
    );
    addModelCand(byModel.find(c => !picked.has(c.idx) && c.category === 'speedCtrlSupport'));
    addModelCand(byModel.find(c => !picked.has(c.idx) && c.category === 'switch'));

    // Fill remaining slots with top model predictions
    for (const c of byModel) {
      if (selected.length >= cap) break;
      addModelCand(c);
    }

    return assignModelPoolWeights(selected);
  }

  if (oppLegal.length <= cap) {
    const sorted = candidates.slice().sort((a, b) => a.heurScore - b.heurScore || a.idx - b.idx);
    return assignStratifiedPoolWeights(
      sorted.map(c => ({
        action: c.action,
        heurScore: c.heurScore,
        category: c.category,
        isThreat: c.isThreat,
      }))
    );
  }

  const byHeur = candidates.slice().sort((a, b) => a.heurScore - b.heurScore || a.idx - b.idx);
  const picked = new Set<number>();
  const selected: Array<{
    action: SideAction;
    heurScore: number;
    category: CounterPoolCategory;
    isThreat: boolean;
  }> = [];

  const addCand = (c: ScoredCandidate | undefined): boolean => {
    if (!c || picked.has(c.idx) || selected.length >= cap) return false;
    picked.add(c.idx);
    selected.push({
      action: c.action,
      heurScore: c.heurScore,
      category: c.category,
      isThreat: c.isThreat,
    });
    return true;
  };

  // Allocate stratified category representation first
  const mySide: 0 | 1 = oppSide === 0 ? 1 : 0;
  const attackTargetQuota = Math.max(1, Math.round(cap * STRATIFIED_CATEGORY_BUDGETS.attackSpread));
  const protectTargetQuota = Math.max(1, Math.round(cap * STRATIFIED_CATEGORY_BUDGETS.protectAttack));
  const supportTargetQuota = Math.max(1, Math.round(cap * STRATIFIED_CATEGORY_BUDGETS.speedCtrlSupport));
  const switchTargetQuota = Math.max(1, Math.round(cap * STRATIFIED_CATEGORY_BUDGETS.switch));

  // 1. Protect + Attack (prefer asymmetric protect+attack configurations)
  let protAdded = 0;
  if (addCand(byHeur.find(c => !picked.has(c.idx) && c.category === 'protectAttack' && c.prot0Atk1))) protAdded++;
  if (protAdded < protectTargetQuota && addCand(byHeur.find(c => !picked.has(c.idx) && c.category === 'protectAttack' && c.atk0Prot1))) protAdded++;
  for (const c of byHeur) {
    if (protAdded >= protectTargetQuota || selected.length >= cap) break;
    if (c.category === 'protectAttack' && addCand(c)) protAdded++;
  }

  // 2. SpeedCtrl / Support
  let supAdded = 0;
  for (const c of byHeur) {
    if (supAdded >= supportTargetQuota || selected.length >= cap) break;
    if (c.category === 'speedCtrlSupport' && addCand(c)) supAdded++;
  }

  // 3. Switch (prefer single defensive/pivot switch + partner action)
  let swAdded = 0;
  if (addCand(byHeur.find(c => !picked.has(c.idx) && c.category === 'switch' && c.oneSwitch))) swAdded++;
  for (const c of byHeur) {
    if (swAdded >= switchTargetQuota || selected.length >= cap) break;
    if (c.category === 'switch' && addCand(c)) swAdded++;
  }

  // 4. Attack / Spread (top overall, strongest on slot 0, strongest on slot 1, strongest spread)
  let atkAdded = 0;
  for (const c of byHeur) {
    if (atkAdded >= Math.min(2, attackTargetQuota) || selected.length >= cap) break;
    if (c.category === 'attackSpread' && addCand(c)) atkAdded++;
  }
  if (atkAdded < attackTargetQuota && state.sides[mySide].active[0] >= 0 && isPokemonAlive(state.sides[mySide].pokemon[state.sides[mySide].active[0]])) {
    let best0: ScoredCandidate | undefined;
    for (const c of candidates) {
      if (picked.has(c.idx) || c.category !== 'attackSpread' || c.dmg0 <= 0) continue;
      if (!best0 || c.dmg0 > best0.dmg0 || (c.dmg0 === best0.dmg0 && c.heurScore < best0.heurScore)) best0 = c;
    }
    if (addCand(best0)) atkAdded++;
  }
  if (atkAdded < attackTargetQuota && state.sides[mySide].active.length > 1 && state.sides[mySide].active[1] >= 0 && isPokemonAlive(state.sides[mySide].pokemon[state.sides[mySide].active[1]])) {
    let best1: ScoredCandidate | undefined;
    for (const c of candidates) {
      if (picked.has(c.idx) || c.category !== 'attackSpread' || c.dmg1 <= 0) continue;
      if (!best1 || c.dmg1 > best1.dmg1 || (c.dmg1 === best1.dmg1 && c.heurScore < best1.heurScore)) best1 = c;
    }
    if (addCand(best1)) atkAdded++;
  }
  if (atkAdded < attackTargetQuota) {
    if (addCand(byHeur.find(c => !picked.has(c.idx) && c.category === 'attackSpread' && c.hasSpread))) atkAdded++;
  }
  for (const c of byHeur) {
    if (atkAdded >= attackTargetQuota || selected.length >= cap) break;
    if (c.category === 'attackSpread' && addCand(c)) atkAdded++;
  }

  // 5. Fill any remaining capacity up to cap by heuristic score
  for (const c of byHeur) {
    if (selected.length >= cap) break;
    addCand(c);
  }

  return assignStratifiedPoolWeights(selected);
}

function isVolatileLocked(p: PokemonState): boolean {
  return (
    p.tauntTurns > 0 ||
    p.encoreTurns > 0 ||
    p.yawnTurns > 0 ||
    p.perishTurns > 0 ||
    p.choiceLockedMoveIdx >= 0 ||
    p.trapped ||
    p.partialTrapTurns > 0 ||
    p.ingrain ||
    p.commanded
  );
}

function computeAssetIntact(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  pokeIdx: number
): number {
  const sp = ctx.sides[sideIdx].team[pokeIdx];
  const p = state.sides[sideIdx].pokemon[pokeIdx];
  if (!isPokemonAlive(p)) return 0;
  const itemActive = isItemEffectActive(state, sp, p) ? 1 : 0;
  const ab = activeAbilitySpec(sp, p);
  const abActive = p.abilityActive && !p.gastroAcid;
  const formAsset = p.megaEvolved || (abActive && !!ab.disguise && !p.disguiseBusted) ? 1 : 0;
  return 0.5 * itemActive + 0.5 * formAsset;
}

function computeTerminalUtility(state: DynamicState, sideIdx: 0 | 1): number {
  if (state.phase.kind !== 'ended') return 0;
  if (state.phase.winner === sideIdx) return 1;
  if (state.phase.winner === 2) return 0;
  return -1;
}

/**
 * Compute objective `9x16` physical entity transition matrix of shape
 * `[legalActions.length * 9 * 16]` with ZERO manual value weights.
 *
 * Rows `0..3`: own Pokemon in exact `features.ts` pre-turn `s0` identity order (zero-padded if <4).
 * Rows `4..7`: foe Pokemon in exact `features.ts` pre-turn `s0` identity order (zero-padded if <4).
 * Row `8`: global field state & terminal outcome.
 */
export function computeObjectiveEntityMatrix(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  legalActions: readonly SideAction[],
  options: WorldModelOptions = {}
): WorldModelMatrixResult {
  const targetPoolSize = Math.max(1, options.counterPoolSize ?? 10);
  const baseSeed = options.seed ?? 0x574f524c;
  const numActions = legalActions.length;
  const stride = WORLD_ENTITY_COUNT * WORLD_ENTITY_DIM;
  const matrix = new Float32Array(numActions * stride);

  if (numActions === 0 || state.phase.kind === 'ended') {
    return {
      matrix,
      numActions,
      entityCount: WORLD_ENTITY_COUNT,
      entityDim: WORLD_ENTITY_DIM,
      counterPoolSize: 0,
    };
  }

  const oppSide: 0 | 1 = sideIdx === 0 ? 1 : 0;
  const counterPool = buildStratifiedCounterPool(
    ctx,
    state,
    oppSide,
    targetPoolSize,
    options.opponentModel
  );
  if (counterPool.length === 0) {
    return {
      matrix,
      numActions,
      entityCount: WORLD_ENTITY_COUNT,
      entityDim: WORLD_ENTITY_DIM,
      counterPoolSize: 0,
    };
  }

  // Capture exact pre-turn s0 entity identity order matching features.ts
  const ownOrder = orderedTeamIndices(state, sideIdx);
  const foeOrder = orderedTeamIndices(state, oppSide);

  interface PreTurnMonMeta {
    rowIdx: number;
    side: 0 | 1;
    pokeIdx: number;
    maxhp: number;
    hp0: number;
    alive0: number;
    onField0: number;
    atkSpa0: number;
    defSpdSpe0: number;
  }

  const trackedMons: PreTurnMonMeta[] = [];
  for (let i = 0; i < ownOrder.length && i < 4; i++) {
    const pokeIdx = ownOrder[i];
    const sp = ctx.sides[sideIdx].team[pokeIdx];
    const p0 = state.sides[sideIdx].pokemon[pokeIdx];
    const hp0 = expectedPokemonHp(p0);
    const alive0 = !p0.fainted && hp0 > 0 ? 1 : 0;
    const onField0 = alive0 && state.sides[sideIdx].active.includes(pokeIdx) ? 1 : 0;
    trackedMons.push({
      rowIdx: i,
      side: sideIdx,
      pokeIdx,
      maxhp: Math.max(1, sp.maxhp),
      hp0,
      alive0,
      onField0,
      atkSpa0: p0.boosts[0] + p0.boosts[2],
      defSpdSpe0: p0.boosts[1] + p0.boosts[3] + p0.boosts[4],
    });
  }
  for (let i = 0; i < foeOrder.length && i < 4; i++) {
    const pokeIdx = foeOrder[i];
    const sp = ctx.sides[oppSide].team[pokeIdx];
    const p0 = state.sides[oppSide].pokemon[pokeIdx];
    const hp0 = expectedPokemonHp(p0);
    const alive0 = !p0.fainted && hp0 > 0 ? 1 : 0;
    const onField0 = alive0 && state.sides[oppSide].active.includes(pokeIdx) ? 1 : 0;
    trackedMons.push({
      rowIdx: 4 + i,
      side: oppSide,
      pokeIdx,
      maxhp: Math.max(1, sp.maxhp),
      hp0,
      alive0,
      onField0,
      atkSpa0: p0.boosts[0] + p0.boosts[2],
      defSpdSpe0: p0.boosts[1] + p0.boosts[3] + p0.boosts[4],
    });
  }

  const ownTailwind0 = state.sides[sideIdx].tailwindTurns;
  const foeTailwind0 = state.sides[oppSide].tailwindTurns;
  const trickRoom0 = state.field.trickRoomTurns;

  const K = counterPool.length;
  const threatHpPerMon = Array.from({length: 8}, () => new Float64Array(K));
  const allHpPerMon = Array.from({length: 8}, () => new Float64Array(K));
  const accum = new Float64Array(stride);
  const damageCache = new DamageBatchCache();

  // Per-s1 active slot lookup buffers (reused across iterations)
  const ownActiveAlive: number[] = [];
  const foeActiveAlive: number[] = [];
  const ownEffSpeeds = new Float64Array(2);
  const foeEffSpeeds = new Float64Array(2);
  const maxOffenseByRow = new Float64Array(8);
  const maxThreatByRow = new Float64Array(8);
  const speedAdvByRow = new Float64Array(8);

  // Lookup map from (side, pokeIdx) -> tracked rowIdx (0..7)
  const monRowLookup = new Int8Array(2 * 8).fill(-1);
  for (const m of trackedMons) {
    monRowLookup[m.side * 8 + m.pokeIdx] = m.rowIdx;
  }

  for (let aIdx = 0; aIdx < numActions; aIdx++) {
    const action = legalActions[aIdx];
    accum.fill(0);
    let threatCount = 0;

    for (let k = 0; k < K; k++) {
      const oppEntry = counterPool[k];
      const rng = createSplitMixRng(hashPairSeed(baseSeed, aIdx, k));
      const p1Act = sideIdx === 0 ? action : oppEntry.action;
      const p2Act = sideIdx === 0 ? oppEntry.action : action;

      const step1 = stepBattle(ctx, state, p1Act, p2Act, {
        mode: 'compute',
        hpOutputMode: 'discrete',
        rng,
      });
      const rawS1 = step1.outcomes[0]?.state ?? state;
      const s1 = resolveSwitchPhaseCompute(ctx, rawS1, rng);
      const w = oppEntry.weight;

      // Compute active-mon post-turn combat geometry (offense, threat, speed advantage) once per s1
      maxOffenseByRow.fill(0);
      maxThreatByRow.fill(0);
      speedAdvByRow.fill(0);
      ownActiveAlive.length = 0;
      foeActiveAlive.length = 0;

      if (s1.phase.kind !== 'ended') {
        for (let sl = 0; sl < s1.sides[sideIdx].active.length && sl < 2; sl++) {
          const idx = s1.sides[sideIdx].active[sl];
          if (idx >= 0 && isPokemonAlive(s1.sides[sideIdx].pokemon[idx])) {
            ownEffSpeeds[ownActiveAlive.length] = effectiveSpeed(ctx, s1, sideIdx, idx);
            ownActiveAlive.push(idx);
          }
        }
        for (let sl = 0; sl < s1.sides[oppSide].active.length && sl < 2; sl++) {
          const idx = s1.sides[oppSide].active[sl];
          if (idx >= 0 && isPokemonAlive(s1.sides[oppSide].pokemon[idx])) {
            foeEffSpeeds[foeActiveAlive.length] = effectiveSpeed(ctx, s1, oppSide, idx);
            foeActiveAlive.push(idx);
          }
        }

        const ownAliveActCnt = ownActiveAlive.length;
        const foeAliveActCnt = foeActiveAlive.length;

        if (ownAliveActCnt > 0 && foeAliveActCnt > 0) {
          for (let oi = 0; oi < ownAliveActCnt; oi++) {
            const oIdx = ownActiveAlive[oi];
            const oRow = monRowLookup[sideIdx * 8 + oIdx];
            const oSpeed = ownEffSpeeds[oi];
            let spdSum = 0;

            for (let fi = 0; fi < foeAliveActCnt; fi++) {
              const fIdx = foeActiveAlive[fi];
              const fRow = monRowLookup[oppSide * 8 + fIdx];
              const fSpeed = foeEffSpeeds[fi];

              if (oSpeed > fSpeed) spdSum += 1;
              else if (oSpeed < fSpeed) spdSum -= 1;

              const dmgOwnToFoe = maxExpectedDamageBetweenPokemon(
                ctx, s1, sideIdx, oIdx, oppSide, fIdx, foeAliveActCnt, ownAliveActCnt > 1, damageCache
              );
              const dmgFoeToOwn = maxExpectedDamageBetweenPokemon(
                ctx, s1, oppSide, fIdx, sideIdx, oIdx, ownAliveActCnt, foeAliveActCnt > 1, damageCache
              );

              if (oRow >= 0) {
                if (dmgOwnToFoe > maxOffenseByRow[oRow]) maxOffenseByRow[oRow] = dmgOwnToFoe;
                if (dmgFoeToOwn > maxThreatByRow[oRow]) maxThreatByRow[oRow] = dmgFoeToOwn;
              }
              if (fRow >= 0) {
                if (dmgFoeToOwn > maxOffenseByRow[fRow]) maxOffenseByRow[fRow] = dmgFoeToOwn;
                if (dmgOwnToFoe > maxThreatByRow[fRow]) maxThreatByRow[fRow] = dmgOwnToFoe;
              }
            }

            if (oRow >= 0) {
              speedAdvByRow[oRow] = spdSum / foeAliveActCnt;
            }
          }

          for (let fi = 0; fi < foeAliveActCnt; fi++) {
            const fIdx = foeActiveAlive[fi];
            const fRow = monRowLookup[oppSide * 8 + fIdx];
            if (fRow < 0) continue;
            const fSpeed = foeEffSpeeds[fi];
            let spdSum = 0;
            for (let oi = 0; oi < ownAliveActCnt; oi++) {
              const oSpeed = ownEffSpeeds[oi];
              if (fSpeed > oSpeed) spdSum += 1;
              else if (fSpeed < oSpeed) spdSum -= 1;
            }
            speedAdvByRow[fRow] = spdSum / ownAliveActCnt;
          }
        }
      }

      // Accumulate Pokemon rows 0..7 in s0 identity order
      for (let m = 0; m < trackedMons.length; m++) {
        const meta = trackedMons[m];
        const r = meta.rowIdx;
        const p1 = s1.sides[meta.side].pokemon[meta.pokeIdx];
        const hp1 = expectedPokemonHp(p1);
        const hpFrac1 = clamp01(hp1 / meta.maxhp);
        const alive1 = !p1.fainted && hp1 > 0 ? 1 : 0;
        const onField1 = alive1 && s1.sides[meta.side].active.includes(meta.pokeIdx) ? 1 : 0;

        const atkSpa1 = alive1 ? p1.boosts[0] + p1.boosts[2] : 0;
        const defSpdSpe1 = alive1 ? p1.boosts[1] + p1.boosts[3] + p1.boosts[4] : 0;

        const base = r * WORLD_ENTITY_DIM;
        accum[base + 0] += w * clamp((hp1 - meta.hp0) / meta.maxhp, -1, 1);
        accum[base + 1] += w * hpFrac1;
        accum[base + 2] += w * alive1;
        accum[base + 3] += w * (alive1 - meta.alive0);
        accum[base + 4] += w * onField1;
        accum[base + 5] += w * (onField1 - meta.onField0);
        accum[base + 6] += w * clamp01(alive1 ? p1.substituteHp / meta.maxhp : 0);
        accum[base + 7] += w * (onField1 ? clamp(maxOffenseByRow[r], 0, 1.5) : 0);
        accum[base + 8] += w * (onField1 ? clamp(maxThreatByRow[r], 0, 1.5) : 0);
        accum[base + 9] += w * (onField1 ? clamp(speedAdvByRow[r], -1, 1) : 0);
        accum[base + 10] += w * clamp((atkSpa1 - meta.atkSpa0) / 12, -1, 1);
        accum[base + 11] += w * clamp((defSpdSpe1 - meta.defSpdSpe0) / 18, -1, 1);
        accum[base + 12] += w * (alive1 && p1.status !== '' ? 1 : 0);
        accum[base + 13] += w * (alive1 && isVolatileLocked(p1) ? 1 : 0);
        accum[base + 14] += w * computeAssetIntact(ctx, s1, meta.side, meta.pokeIdx);

        allHpPerMon[r][k] = hpFrac1;
        if (oppEntry.isThreat) {
          threatHpPerMon[r][threatCount] = hpFrac1;
        }
      }

      if (oppEntry.isThreat) {
        threatCount++;
      }

      // Accumulate Global Field row 8
      const own1 = s1.sides[sideIdx];
      const foe1 = s1.sides[oppSide];
      const f1 = s1.field;
      const w1 = effectiveFieldWeather(ctx, s1);
      const wNorm = w1 !== '' ? clamp01(f1.weatherTurns / 5) : 0;
      const tNorm = f1.terrain !== '' ? clamp01(f1.terrainTurns / 5) : 0;

      const fBase = 8 * WORLD_ENTITY_DIM;
      accum[fBase + 0] += w * clamp01(own1.tailwindTurns / 4);
      accum[fBase + 1] += w * clamp01(foe1.tailwindTurns / 4);
      accum[fBase + 2] += w * clamp01(f1.trickRoomTurns / 5);
      accum[fBase + 3] += w * clamp((own1.tailwindTurns - ownTailwind0) / 4, -1, 1);
      accum[fBase + 4] += w * clamp((foe1.tailwindTurns - foeTailwind0) / 4, -1, 1);
      accum[fBase + 5] += w * clamp((f1.trickRoomTurns - trickRoom0) / 5, -1, 1);
      accum[fBase + 6] += w * (w1 === 'sun' ? wNorm : 0);
      accum[fBase + 7] += w * (w1 === 'rain' ? wNorm : 0);
      accum[fBase + 8] += w * (w1 === 'sand' || w1 === 'snow' ? wNorm : 0);
      accum[fBase + 9] += w * ((f1.terrain === 'electric' ? 1 : f1.terrain === 'grassy' ? -1 : 0) * tNorm);
      accum[fBase + 10] += w * ((f1.terrain === 'psychic' ? 1 : f1.terrain === 'misty' ? -1 : 0) * tNorm);
      accum[fBase + 11] += w * clamp01((own1.reflectTurns + own1.lightScreenTurns + own1.auroraVeilTurns) / 15);
      accum[fBase + 12] += w * clamp01((foe1.reflectTurns + foe1.lightScreenTurns + foe1.auroraVeilTurns) / 15);
      accum[fBase + 13] += w * clamp01((own1.stealthRock ? 0.5 : 0) + own1.spikes / 6);
      accum[fBase + 14] += w * clamp01((foe1.stealthRock ? 0.5 : 0) + foe1.spikes / 6);
      accum[fBase + 15] += w * computeTerminalUtility(s1, sideIdx);
    }

    // Compute dim 15 (underPressureHpAfter CVaR: 0.65 * worst + 0.35 * 2ndWorst) per tracked mon
    const useThreat = threatCount > 0;
    const cvarLen = useThreat ? threatCount : K;
    for (let m = 0; m < trackedMons.length; m++) {
      const r = trackedMons[m].rowIdx;
      const arr = useThreat ? threatHpPerMon[r] : allHpPerMon[r];
      let cvar = 0;
      if (cvarLen === 1) {
        cvar = arr[0];
      } else if (cvarLen >= 2) {
        let min1 = Infinity;
        let min2 = Infinity;
        for (let t = 0; t < cvarLen; t++) {
          const v = arr[t];
          if (v < min1) {
            min2 = min1;
            min1 = v;
          } else if (v < min2) {
            min2 = v;
          }
        }
        cvar = 0.65 * min1 + 0.35 * min2;
      }
      accum[r * WORLD_ENTITY_DIM + 15] = clamp01(cvar);
    }

    const outOff = aIdx * stride;
    for (let idx = 0; idx < stride; idx++) {
      const val = accum[idx];
      matrix[outOff + idx] = Number.isFinite(val) ? val : 0;
    }
  }

  return {
    matrix,
    numActions,
    entityCount: WORLD_ENTITY_COUNT,
    entityDim: WORLD_ENTITY_DIM,
    counterPoolSize: K,
  };
}
