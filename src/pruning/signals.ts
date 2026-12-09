import {
  activeAbilitySpec,
  activeItemSpec,
  activeMoves,
  activeStats,
  activeTypes,
  canSlotMegaEvolve,
  effectiveFieldWeather,
  effectiveSpeed,
  isGrounded,
  isItemEffectActive,
  legalSideActions,
  rawEffectiveSpeed,
  resolveMoveType,
  stepBattle,
  typeEffectiveness,
  createDoublesActionScorer,
  type DynamicState,
  type MoveAction,
  type PokemonState,
  type SideAction,
  type SlotAction,
  type StaticBattleContext,
  type StaticMoveData,
} from '../engine';
import {applyBoostToStat} from '../engine/damage';
import {legalBenchSwitches} from '../engine/state';

export const SIGNAL_NAMES = [
  'deltaAlive',
  'deltaEffectiveHp',
  'deltaFieldControl',
  'deltaResources',
  'underPressureSurvival',
] as const;

export type SignalName = (typeof SIGNAL_NAMES)[number];
export const SIGNAL_DIM = SIGNAL_NAMES.length;

const PROTECT_KINDS = new Set([
  'protect',
  'spiky-shield',
  'kings-shield',
  'baneful-bunker',
  'endure',
  'wide-guard',
  'quick-guard',
]);

const CONSUMABLE_ITEM_ARCHETYPES = new Set([
  'focus-sash',
  'sitrus-berry',
  'oran-berry',
  'pinch-berry',
  'lum-berry',
  'weakness-policy',
  'white-herb',
  'air-balloon',
  'mental-herb',
  'mirror-herb',
  'eject-button',
  'eject-pack',
  'red-card',
  'booster-energy',
  'power-herb',
  'throat-spray',
  'blunder-policy',
  'focus-band',
  'custap-berry',
  'resist-berry',
]);

const NATURAL_SCALE_FLOORS: readonly [number, number, number, number, number] = [
  0.25, // deltaAlive
  0.20, // deltaEffectiveHp
  0.15, // deltaFieldControl
  0.15, // deltaResources
  0.25, // underPressureSurvival
];

export interface SignalMatrixOptions {
  /** Rollout horizon in turns: 1 (fast default) or 2 (lightweight 2-turn rollout). */
  horizon?: 1 | 2;
  /** Target compact opponent counter-pool size (default 10, clamped to available legal actions). */
  counterPoolSize?: number;
  /** Deterministic base seed for compute-mode rollouts. */
  seed?: number;
}

export interface SignalMatrixResult {
  matrix: Float32Array;
  numActions: number;
  signalDim: number;
  names: readonly SignalName[];
  horizon: 1 | 2;
  counterPoolSize: number;
  rolloutsPerAction: number;
}

export interface TacticalView {
  name: string;
  weights: readonly [number, number, number, number, number];
}

export const DEFAULT_TACTICAL_VIEWS: readonly TacticalView[] = [
  {name: 'aggressive', weights: [0.48, 0.44, 0.04, 0.04, 0.00]},
  {name: 'defensive', weights: [0.25, 0.15, 0.05, 0.05, 0.50]},
  {name: 'control', weights: [0.15, 0.15, 0.40, 0.25, 0.05]},
  {name: 'balanced', weights: [0.30, 0.30, 0.15, 0.10, 0.15]},
];

export interface LinearViewScorer {
  readonly name: string;
  scoreMatrix(
    signalMatrix: Float32Array,
    numActions: number,
    signalDim?: number
  ): Float32Array;
}

export interface MultiViewRankOptions {
  views?: readonly TacticalView[];
  scaleFloors?: readonly number[];
}

export interface RankedActionEntry {
  index: number;
  action: SideAction;
  score: number;
  bestView: string;
  viewRanks: Record<string, number>;
}

export interface SignalMatrixPruner {
  readonly name: string;
  rank(
    signalMatrix: Float32Array | SignalMatrixResult,
    legalActions: readonly SideAction[],
    options?: MultiViewRankOptions
  ): RankedActionEntry[];
  selectTopK(
    signalMatrix: Float32Array | SignalMatrixResult,
    legalActions: readonly SideAction[],
    k: number,
    options?: MultiViewRankOptions
  ): SideAction[];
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
  if (p.fainted) return 0;
  if (!p.hpDist) return p.hp;
  let sum = 0;
  for (let i = 0; i < p.hpDist.length; i++) {
    sum += p.hpDist[i].hp * p.hpDist[i].prob;
  }
  return sum;
}

function sideAliveCount(state: DynamicState, sideIdx: 0 | 1): number {
  const pokes = state.sides[sideIdx].pokemon;
  let alive = 0;
  for (let i = 0; i < pokes.length; i++) {
    if (!pokes[i].fainted && pokes[i].hp > 0) alive++;
  }
  return alive;
}

function sideHpFracSum(ctx: StaticBattleContext, state: DynamicState, sideIdx: 0 | 1): number {
  const pokes = state.sides[sideIdx].pokemon;
  const team = ctx.sides[sideIdx].team;
  let sum = 0;
  for (let i = 0; i < pokes.length; i++) {
    const p = pokes[i];
    if (p.fainted || p.hp <= 0) continue;
    const maxhp = Math.max(1, team[i].maxhp);
    const frac = expectedPokemonHp(p) / maxhp;
    sum += frac < 0 ? 0 : frac > 1 ? 1 : frac;
  }
  return sum;
}

function isMoveDamaging(m: StaticMoveData): boolean {
  return m.category !== 'Status' && (m.basePower > 0 || m.fixedDamage !== null);
}

function sideWeatherSynergy(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  weather: string
): number {
  if (!weather) return 0;
  const side = state.sides[sideIdx];
  const team = ctx.sides[sideIdx].team;
  let syn = 0;
  for (let i = 0; i < side.pokemon.length; i++) {
    const p = side.pokemon[i];
    if (p.fainted || p.hp <= 0) continue;
    const sp = team[i];
    const ab = activeAbilitySpec(sp, p);
    const abActive = p.abilityActive && !p.gastroAcid;
    const types = activeTypes(sp, p);
    const moves = activeMoves(sp, p);
    const w = side.active.includes(i) ? 1.0 : 0.4;

    if (abActive && ab.speedDoubleWeather === weather) syn += 0.20 * w;
    if (weather === 'sun') {
      if (moves.some(m => isMoveDamaging(m) && (m.type === 'Fire' || m.specialKind === 'weather-ball' || m.specialKind === 'solar-beam'))) {
        syn += 0.12 * w;
      }
      if (moves.some(m => isMoveDamaging(m) && m.type === 'Water')) syn -= 0.08 * w;
    } else if (weather === 'rain') {
      if (moves.some(m => isMoveDamaging(m) && (m.type === 'Water' || m.specialKind === 'weather-ball' || m.specialKind === 'electro-shot' || m.specialKind === 'weather-acc-rain'))) {
        syn += 0.12 * w;
      }
      if (moves.some(m => isMoveDamaging(m) && m.type === 'Fire')) syn -= 0.08 * w;
    } else if (weather === 'sand') {
      if (types.includes('Rock')) syn += 0.10 * w;
    } else if (weather === 'snow') {
      if (types.includes('Ice')) syn += 0.10 * w;
      if (moves.some(m => m.specialKind === 'weather-acc-snow' || m.specialKind === 'aurora-veil')) syn += 0.08 * w;
    }
  }
  return syn;
}

function sideTerrainSynergy(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  terrain: string
): number {
  if (!terrain) return 0;
  const side = state.sides[sideIdx];
  const team = ctx.sides[sideIdx].team;
  let syn = 0;
  for (let i = 0; i < side.pokemon.length; i++) {
    const p = side.pokemon[i];
    if (p.fainted || p.hp <= 0) continue;
    const sp = team[i];
    const ab = activeAbilitySpec(sp, p);
    const abActive = p.abilityActive && !p.gastroAcid;
    const grounded = isGrounded(sp, p, state);
    const moves = activeMoves(sp, p);
    const w = side.active.includes(i) ? 1.0 : 0.4;

    if (abActive && ab.speedDoubleTerrain === terrain) syn += 0.18 * w;
    if (terrain === 'electric' && grounded) {
      if (moves.some(m => isMoveDamaging(m) && (m.type === 'Electric' || m.specialKind === 'rising-voltage'))) syn += 0.12 * w;
    } else if (terrain === 'grassy' && grounded) {
      if (moves.some(m => isMoveDamaging(m) && (m.type === 'Grass' || m.specialKind === 'grassy-glide'))) syn += 0.12 * w;
    } else if (terrain === 'psychic') {
      if (grounded && moves.some(m => isMoveDamaging(m) && (m.type === 'Psychic' || m.specialKind === 'expanding-force'))) syn += 0.12 * w;
      if (grounded) syn += 0.05 * w;
    } else if (terrain === 'misty' && grounded) {
      syn += 0.04 * w;
    }
  }
  return syn;
}

function fieldControlScore(ctx: StaticBattleContext, state: DynamicState, sideIdx: 0 | 1): number {
  const oppSide: 0 | 1 = sideIdx === 0 ? 1 : 0;
  const own = state.sides[sideIdx];
  const foe = state.sides[oppSide];

  // 1. Active pairwise effective speed advantage (already respects Tailwind & Trick Room)
  let pairCount = 0;
  let pairSum = 0;
  for (let i = 0; i < own.active.length; i++) {
    const oi = own.active[i];
    if (oi < 0 || own.pokemon[oi].fainted || own.pokemon[oi].hp <= 0) continue;
    const myEff = effectiveSpeed(ctx, state, sideIdx, oi);
    for (let j = 0; j < foe.active.length; j++) {
      const fi = foe.active[j];
      if (fi < 0 || foe.pokemon[fi].fainted || foe.pokemon[fi].hp <= 0) continue;
      const foeEff = effectiveSpeed(ctx, state, oppSide, fi);
      pairCount++;
      if (myEff > foeEff) pairSum += 1;
      else if (myEff < foeEff) pairSum -= 1;
    }
  }
  let score = pairCount > 0 ? 0.45 * (pairSum / pairCount) : 0;

  // 2. Tailwind remaining turn duration
  score += 0.22 * ((own.tailwindTurns / 4) - (foe.tailwindTurns / 4));

  // 3. Trick Room alignment with remaining alive team speeds
  if (state.field.trickRoomTurns > 0) {
    let ownRawSum = 0;
    let ownW = 0;
    for (let i = 0; i < own.pokemon.length; i++) {
      const p = own.pokemon[i];
      if (p.fainted || p.hp <= 0) continue;
      const w = own.active.includes(i) ? 1.0 : 0.5;
      ownRawSum += rawEffectiveSpeed(ctx, state, sideIdx, i) * w;
      ownW += w;
    }
    let foeRawSum = 0;
    let foeW = 0;
    for (let i = 0; i < foe.pokemon.length; i++) {
      const p = foe.pokemon[i];
      if (p.fainted || p.hp <= 0) continue;
      const w = foe.active.includes(i) ? 1.0 : 0.5;
      foeRawSum += rawEffectiveSpeed(ctx, state, oppSide, i) * w;
      foeW += w;
    }
    const ownAvg = ownW > 0 ? ownRawSum / ownW : 100;
    const foeAvg = foeW > 0 ? foeRawSum / foeW : 100;
    const slownessEdge = (foeAvg - ownAvg) / (foeAvg + ownAvg + 1);
    score += 0.35 * slownessEdge * (state.field.trickRoomTurns / 5);
  }

  // 4. Screens
  score += 0.14 * ((own.reflectTurns / 5) - (foe.reflectTurns / 5));
  score += 0.14 * ((own.lightScreenTurns / 5) - (foe.lightScreenTurns / 5));
  score += 0.22 * ((own.auroraVeilTurns / 5) - (foe.auroraVeilTurns / 5));

  // 5. Weather and Terrain net team synergy
  const weather = effectiveFieldWeather(ctx, state);
  if (weather) {
    const wScale = Math.min(1, Math.max(0.2, state.field.weatherTurns / 5));
    score += wScale * (sideWeatherSynergy(ctx, state, sideIdx, weather) - sideWeatherSynergy(ctx, state, oppSide, weather));
  }
  const terrain = state.field.terrain;
  if (terrain) {
    const tScale = Math.min(1, Math.max(0.2, state.field.terrainTurns / 5));
    score += tScale * (sideTerrainSynergy(ctx, state, sideIdx, terrain) - sideTerrainSynergy(ctx, state, oppSide, terrain));
  }

  // 6. Hazards (weighted when bench alive Pokemon remain)
  const ownBenchAlive = legalBenchSwitches(own).length;
  const foeBenchAlive = legalBenchSwitches(foe).length;
  const ownHazardCost = (own.stealthRock ? 0.08 : 0) + own.spikes * 0.04 + (own.stickyWeb ? 0.06 : 0) + own.toxicSpikes * 0.04;
  const foeHazardGain = (foe.stealthRock ? 0.08 : 0) + foe.spikes * 0.04 + (foe.stickyWeb ? 0.06 : 0) + foe.toxicSpikes * 0.04;
  score += (foeBenchAlive > 0 ? foeHazardGain : 0) - (ownBenchAlive > 0 ? ownHazardCost : 0);

  return score;
}

function sideResourceScore(ctx: StaticBattleContext, state: DynamicState, sideIdx: 0 | 1): number {
  const side = state.sides[sideIdx];
  const team = ctx.sides[sideIdx].team;
  let score = 0;
  let unusedMegaAvailable = false;

  for (let i = 0; i < side.pokemon.length; i++) {
    const p = side.pokemon[i];
    if (p.fainted || p.hp <= 0) continue;
    const sp = team[i];
    const isActive = side.active.includes(i);
    const moves = activeMoves(sp, p);
    const stats = activeStats(sp, p);
    const ab = activeAbilitySpec(sp, p);
    const abActive = p.abilityActive && !p.gastroAcid;

    // Item retention
    if (p.itemActive && isItemEffectActive(state, sp, p)) {
      const it = activeItemSpec(ctx, sp, p);
      if (it.archetype === 'focus-sash') {
        score += expectedPokemonHp(p) >= sp.maxhp - 0.5 ? 0.30 : 0.06;
      } else if (CONSUMABLE_ITEM_ARCHETYPES.has(it.archetype)) {
        score += 0.16;
      } else {
        score += 0.10;
      }
    }

    // Irreversible status affliction
    if (p.status === 'slp' || p.status === 'frz') {
      score -= isActive ? 0.35 : 0.25;
    } else if (p.status === 'brn') {
      const hasPhys = moves.some(m => m.category === 'Physical');
      if (abActive && ab.guts) {
        score += 0.05;
      } else {
        score -= (hasPhys && stats.atk >= stats.spa * 0.85) ? 0.28 : 0.12;
      }
    } else if (p.status === 'par') {
      score -= 0.22;
    } else if (p.status === 'tox' || p.status === 'psn') {
      score -= 0.18;
    }

    // Active stat boosts & volatiles
    if (isActive) {
      const hasPhys = moves.some(m => m.category === 'Physical');
      const hasSpec = moves.some(m => m.category === 'Special');
      if (hasPhys) score += 0.08 * p.boosts[0];
      if (hasSpec) score += 0.08 * p.boosts[2];
      score += 0.07 * p.boosts[1]; // Def
      score += 0.07 * p.boosts[3]; // SpD
      score += 0.09 * p.boosts[4]; // Spe
      if (p.substituteHp > 0) score += 0.22;
      if (p.protectStreak > 0) score -= 0.03 * Math.min(3, p.protectStreak);
    }

    // Disguise / Mega availability
    if (abActive && ab.disguise && !p.disguiseBusted) score += 0.22;
    if (p.megaEvolved) score += 0.18;
    else if (!side.megaUsed && sp.megaForme && p.itemActive) unusedMegaAvailable = true;
  }

  if (unusedMegaAvailable) score += 0.12;
  return score;
}

function resourceDelta(ctx: StaticBattleContext, state: DynamicState, sideIdx: 0 | 1): number {
  const oppSide: 0 | 1 = sideIdx === 0 ? 1 : 0;
  return sideResourceScore(ctx, state, sideIdx) - sideResourceScore(ctx, state, oppSide);
}

interface CounterPoolEntry {
  action: SideAction;
  weight: number;
  isThreat: boolean;
}

interface SlotThreatSummary {
  action: SlotAction;
  heurScore: number;
  dmgToFoe0: number;
  dmgToFoe1: number;
  isSpread: boolean;
  isProtect: boolean;
  isSpeedControl: boolean;
  isSwitch: boolean;
  isAttack: boolean;
}

function estimateSingleSlotDamageFrac(
  ctx: StaticBattleContext,
  state: DynamicState,
  atkSide: 0 | 1,
  pokeIdx: number,
  act: MoveAction,
  targetSlot: number
): number {
  const defSide: 0 | 1 = atkSide === 0 ? 1 : 0;
  const defIdx = state.sides[defSide].active[targetSlot];
  if (defIdx < 0) return 0;
  const defP = state.sides[defSide].pokemon[defIdx];
  if (defP.fainted || defP.hp <= 0) return 0;
  const atkP = state.sides[atkSide].pokemon[pokeIdx];
  const atkSp = ctx.sides[atkSide].team[pokeIdx];
  if (act.moveIndex < 0) return 0;
  const move = activeMoves(atkSp, atkP)[act.moveIndex];
  if (!move || !isMoveDamaging(move)) return 0;
  if (move.specialKind === 'fake-out' && atkP.activeTurns > 0) return 0;

  const isSpread = move.target === 'allAdjacentFoes' || move.target === 'allAdjacent';
  if (!isSpread && (act.targetSide !== defSide || act.targetSlot !== targetSlot)) return 0;

  const useMega = !!act.mega && !!atkSp.megaForme && !atkP.megaEvolved && !state.sides[atkSide].megaUsed;
  const atkStats = useMega ? atkSp.megaForme!.stats : activeStats(atkSp, atkP);
  const atkAb = useMega ? atkSp.megaForme!.abilitySpec : activeAbilitySpec(atkSp, atkP);
  const atkAbActive = useMega || (atkP.abilityActive && !atkP.gastroAcid);
  const atkTypes = useMega ? atkSp.megaForme!.types : activeTypes(atkSp, atkP);

  const defSp = ctx.sides[defSide].team[defIdx];
  const defStats = activeStats(defSp, defP);
  const defAb = activeAbilitySpec(defSp, defP);
  const defAbActive = defP.abilityActive && !defP.gastroAcid;
  const defTypes = activeTypes(defSp, defP);

  const terrain = state.field.terrain;
  const weather = effectiveFieldWeather(ctx, state);
  let prio = move.priority;
  if (atkAbActive && atkAb.galeWings && move.type === 'Flying' && atkP.hp >= atkSp.maxhp) prio += 1;
  if (move.specialKind === 'grassy-glide' && terrain === 'grassy' && isGrounded(atkSp, atkP, state)) prio += 1;
  if (prio > 0 && terrain === 'psychic' && isGrounded(defSp, defP, state)) return 0;

  const {type: moveType, ateBoosted} = resolveMoveType(ctx, state, atkSide, pokeIdx, move);
  if (defAbActive && !atkAb.moldBreaker) {
    if (defAb.immuneType === moveType) return 0;
    if (moveType === 'Ground' && defAb.eelevate) return 0;
    if (moveType === 'Fire' && defAb.flashFire) return 0;
    if (moveType === 'Water' && defAb.drySkin) return 0;
    if (move.sound && defAb.soundproof) return 0;
    if (move.bullet && defAb.bulletproof) return 0;
  }

  const eff = typeEffectiveness(ctx, moveType, defTypes, atkAbActive && !!atkAb.scrappy, move.specialKind);
  if (eff.immune) return 0;
  const typeMult = eff.mod >= 0 ? (1 << eff.mod) : (1 / (1 << -eff.mod));
  const isPhys = move.category === 'Physical';
  const offStat = Math.max(1, applyBoostToStat(isPhys ? atkStats.atk : atkStats.spa, atkP.boosts[isPhys ? 0 : 2]));
  const defStat = Math.max(1, applyBoostToStat(isPhys ? defStats.def : defStats.spd, defP.boosts[isPhys ? 1 : 3]));
  let bp = move.basePower || 60;
  if (move.multihit) bp *= Array.isArray(move.multihit) ? 3.1 : move.multihit;
  if (ateBoosted) bp *= 1.2;
  const stab = atkTypes.includes(moveType) ? 1.5 : 1.0;
  let mod = stab * typeMult * (isSpread ? 0.75 : 1.0);
  if (weather === 'rain' && moveType === 'Water') mod *= 1.5;
  else if (weather === 'sun' && moveType === 'Fire') mod *= 1.5;
  const rawDmg = (((22 * bp * offStat) / defStat) / 50 + 2) * mod;
  const acc = move.accuracy === true ? 1 : Math.min(1, move.accuracy / 100);
  const hp = Math.max(1, expectedPokemonHp(defP));
  return Math.min(1.5, (rawDmg / hp) * acc);
}

function classifySlotAction(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  act: SlotAction,
  scorer: (sa: SideAction) => number
): SlotThreatSummary {
  const heurScore = scorer([act]);
  if (act.kind !== 'move') {
    return {
      action: act,
      heurScore,
      dmgToFoe0: 0,
      dmgToFoe1: 0,
      isSpread: false,
      isProtect: false,
      isSpeedControl: false,
      isSwitch: act.kind === 'switch',
      isAttack: false,
    };
  }
  const pokeIdx = state.sides[sideIdx].active[act.slot];
  if (pokeIdx < 0 || act.moveIndex < 0) {
    return {
      action: act,
      heurScore,
      dmgToFoe0: 0,
      dmgToFoe1: 0,
      isSpread: false,
      isProtect: false,
      isSpeedControl: false,
      isSwitch: false,
      isAttack: act.moveIndex < 0,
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
      isSpeedControl: false,
      isSwitch: false,
      isAttack: false,
    };
  }
  const sk = move.specialKind;
  const isProtect = PROTECT_KINDS.has(sk);
  const isSpread = (move.target === 'allAdjacentFoes' || move.target === 'allAdjacent') && isMoveDamaging(move);
  const isSpeedControl =
    sk === 'tailwind' ||
    sk === 'trick-room' ||
    sk === 'fake-out' ||
    sk === 'redirect' ||
    sk === 'quash' ||
    sk === 'after-you' ||
    move.id === 'icywind' ||
    move.id === 'electroweb' ||
    move.id === 'thunderwave' ||
    !!move.targetBoosts?.spe ||
    move.secondaries.some(sec => (sec.boosts?.spe ?? 0) < 0 || sec.status === 'par' || sec.status === 'slp');

  const isAllyHit =
    act.targetSide === sideIdx &&
    act.targetSlot !== act.slot &&
    move.category !== 'Status' &&
    sk !== 'pollen-puff';

  const dmgToFoe0 = isAllyHit ? 0 : estimateSingleSlotDamageFrac(ctx, state, sideIdx, pokeIdx, act, 0);
  const dmgToFoe1 = isAllyHit ? 0 : estimateSingleSlotDamageFrac(ctx, state, sideIdx, pokeIdx, act, 1);
  const isAttack = !isProtect && !isAllyHit && isMoveDamaging(move) && !(sk === 'fake-out' && p.activeTurns > 0);

  return {
    action: act,
    heurScore,
    dmgToFoe0,
    dmgToFoe1,
    isSpread,
    isProtect,
    isSpeedControl,
    isSwitch: false,
    isAttack,
  };
}

function buildOpponentCounterPool(
  ctx: StaticBattleContext,
  state: DynamicState,
  oppSide: 0 | 1,
  targetSize: number
): CounterPoolEntry[] {
  const oppLegal = legalSideActions(ctx, state, oppSide);
  if (oppLegal.length === 0) return [];
  const cap = Math.max(1, Math.min(targetSize, oppLegal.length));
  const scorer = createDoublesActionScorer(ctx, state, oppSide);

  if (state.phase.kind !== 'turn' || oppLegal.length <= cap) {
    const scored = oppLegal.map((action, idx) => ({
      action,
      idx,
      heurScore: state.phase.kind === 'turn' ? scorer(action) : 0,
    }));
    scored.sort((a, b) => a.heurScore - b.heurScore || a.idx - b.idx);
    return assignPoolWeights(ctx, state, oppSide, scored.slice(0, cap).map(s => ({
      action: s.action,
      heurScore: s.heurScore,
      isThreat: state.phase.kind !== 'turn' || s.action.some(a => a.kind === 'move'),
    })));
  }

  // Classify unique slot actions once
  const slotCache = new Map<string, SlotThreatSummary>();
  const getSummary = (act: SlotAction): SlotThreatSummary => {
    const key = act.kind === 'move'
      ? `m:${act.slot}:${act.moveIndex}:${act.targetSide ?? -1}:${act.targetSlot ?? -1}:${act.mega ? 1 : 0}`
      : act.kind === 'switch'
        ? `s:${act.slot}:${act.benchIndex}`
        : `p:${act.slot}`;
    let s = slotCache.get(key);
    if (!s) {
      s = classifySlotAction(ctx, state, oppSide, act, scorer);
      slotCache.set(key, s);
    }
    return s;
  };

  interface ScoredCandidate {
    idx: number;
    action: SideAction;
    heurScore: number;
    dmg0: number;
    dmg1: number;
    hasSpread: boolean;
    hasSpeedCtrl: boolean;
    prot0Atk1: boolean;
    atk0Prot1: boolean;
    oneSwitch: boolean;
    isThreat: boolean;
  }

  const candidates: ScoredCandidate[] = new Array(oppLegal.length);
  for (let i = 0; i < oppLegal.length; i++) {
    const sa = oppLegal[i];
    const heurScore = scorer(sa);
    const s0 = getSummary(sa[0]);
    const s1 = sa.length > 1 ? getSummary(sa[1]) : null;
    const dmg0 = s0.dmgToFoe0 + (s1 ? s1.dmgToFoe0 : 0);
    const dmg1 = s0.dmgToFoe1 + (s1 ? s1.dmgToFoe1 : 0);
    const hasSpread = s0.isSpread || (!!s1 && s1.isSpread);
    const hasSpeedCtrl = s0.isSpeedControl || (!!s1 && s1.isSpeedControl);
    const prot0Atk1 = s0.isProtect && !!s1 && s1.isAttack;
    const atk0Prot1 = s0.isAttack && !!s1 && s1.isProtect;
    const oneSwitch = (s0.isSwitch && (!s1 || !s1.isSwitch)) || (!!s1 && s1.isSwitch && !s0.isSwitch);
    const isThreat =
      s0.isAttack ||
      s0.isSpeedControl ||
      (!!s1 && (s1.isAttack || s1.isSpeedControl));

    candidates[i] = {
      idx: i,
      action: sa,
      heurScore,
      dmg0,
      dmg1,
      hasSpread,
      hasSpeedCtrl,
      prot0Atk1,
      atk0Prot1,
      oneSwitch,
      isThreat,
    };
  }

  const byHeur = candidates.slice().sort((a, b) => a.heurScore - b.heurScore || a.idx - b.idx);
  const picked = new Set<number>();
  const selected: Array<{action: SideAction; heurScore: number; isThreat: boolean}> = [];

  const addCand = (c: ScoredCandidate | undefined) => {
    if (!c || picked.has(c.idx) || selected.length >= cap) return;
    picked.add(c.idx);
    selected.push({action: c.action, heurScore: c.heurScore, isThreat: c.isThreat});
  };

  // 1. Top 2 realistic overall offensive / heuristic actions
  addCand(byHeur[0]);
  addCand(byHeur[1]);

  // 2. Strongest double-target on our slot 0 (which is foe's target slot 0)
  const mySide: 0 | 1 = oppSide === 0 ? 1 : 0;
  if (state.sides[mySide].active[0] >= 0 && !state.sides[mySide].pokemon[state.sides[mySide].active[0]].fainted) {
    let best0: ScoredCandidate | undefined;
    for (const c of candidates) {
      if (picked.has(c.idx) || c.dmg0 <= 0) continue;
      if (!best0 || c.dmg0 > best0.dmg0 || (c.dmg0 === best0.dmg0 && c.heurScore < best0.heurScore)) best0 = c;
    }
    addCand(best0);
  }

  // 3. Strongest double-target on our slot 1
  if (state.sides[mySide].active.length > 1 && state.sides[mySide].active[1] >= 0 && !state.sides[mySide].pokemon[state.sides[mySide].active[1]].fainted) {
    let best1: ScoredCandidate | undefined;
    for (const c of candidates) {
      if (picked.has(c.idx) || c.dmg1 <= 0) continue;
      if (!best1 || c.dmg1 > best1.dmg1 || (c.dmg1 === best1.dmg1 && c.heurScore < best1.heurScore)) best1 = c;
    }
    addCand(best1);
  }

  // 4. Strongest spread action
  addCand(byHeur.find(c => !picked.has(c.idx) && c.hasSpread));

  // 5. Speed control / Fake Out / Disruption
  addCand(byHeur.find(c => !picked.has(c.idx) && c.hasSpeedCtrl));

  // 6. Protect + attack (both slot configurations)
  addCand(byHeur.find(c => !picked.has(c.idx) && c.prot0Atk1));
  addCand(byHeur.find(c => !picked.has(c.idx) && c.atk0Prot1));

  // 7. Key defensive / pivot switch + partner action
  addCand(byHeur.find(c => !picked.has(c.idx) && c.oneSwitch));

  // 8. Fill remaining slots by heuristic order
  for (const c of byHeur) {
    if (selected.length >= cap) break;
    addCand(c);
  }

  return assignPoolWeights(ctx, state, oppSide, selected);
}

function assignPoolWeights(
  _ctx: StaticBattleContext,
  _state: DynamicState,
  _oppSide: 0 | 1,
  items: Array<{action: SideAction; heurScore: number; isThreat: boolean}>
): CounterPoolEntry[] {
  if (items.length === 0) return [];
  let minScore = Infinity;
  for (const it of items) {
    if (it.heurScore < minScore) minScore = it.heurScore;
  }
  const temp = 120;
  const rawW = new Array<number>(items.length);
  let sum = 0;
  for (let i = 0; i < items.length; i++) {
    const expVal = Math.exp(Math.max(-10, Math.min(0, (minScore - items[i].heurScore) / temp)));
    rawW[i] = expVal;
    sum += expVal;
  }
  const floor = 0.03 / items.length;
  let normSum = 0;
  const weights = new Array<number>(items.length);
  for (let i = 0; i < items.length; i++) {
    weights[i] = floor + (1 - 0.03) * (rawW[i] / (sum > 0 ? sum : 1));
    normSum += weights[i];
  }
  return items.map((it, i) => ({
    action: it.action,
    weight: weights[i] / normSum,
    isThreat: it.isThreat,
  }));
}

function pickBestReplacementAction(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1
): SideAction {
  if (state.phase.kind !== 'switch') return [];
  const side = state.sides[sideIdx];
  const team = ctx.sides[sideIdx].team;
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
      const hpFrac = ps.revive ? 1 : expectedPokemonHp(p) / Math.max(1, team[i].maxhp);
      const statusPen = p.status ? 0.2 : 0;
      const sc = hpFrac - statusPen;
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
    const a0 = pickBestReplacementAction(ctx, cur, 0);
    const a1 = pickBestReplacementAction(ctx, cur, 1);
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

function pickFastGreedySideAction(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1
): SideAction {
  const legal = legalSideActions(ctx, state, sideIdx);
  if (legal.length <= 1) return legal[0] ?? [];
  const scorer = createDoublesActionScorer(ctx, state, sideIdx);
  let best = legal[0];
  let bestScore = scorer(best);
  for (let i = 1; i < legal.length; i++) {
    const s = scorer(legal[i]);
    if (s < bestScore) {
      bestScore = s;
      best = legal[i];
    }
  }
  return best;
}

function survivalScore(
  ctx: StaticBattleContext,
  s0: DynamicState,
  s1: DynamicState,
  sideIdx: 0 | 1,
  ownAlive0: number,
  ownHp0: number
): number {
  const oppSide: 0 | 1 = sideIdx === 0 ? 1 : 0;
  const dOwnAlive = sideAliveCount(s1, sideIdx) - ownAlive0;
  const dOwnHp = sideHpFracSum(ctx, s1, sideIdx) - ownHp0;
  let val = 0.65 * dOwnAlive + 0.35 * dOwnHp;
  if (s1.phase.kind === 'ended') {
    if (s1.phase.winner === sideIdx) val += 0.25;
    else if (s1.phase.winner === oppSide) val -= 0.50;
  }
  return val;
}

/**
 * Compute a DFP-style multi-dimensional future proxy signal matrix of shape
 * `[legalActions.length, SIGNAL_DIM]` using fast compact-engine `compute` rollouts
 * against a compact 8–12 high-threat opponent counter-pool.
 */
export function computeActionSignalMatrix(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  legalActions: readonly SideAction[],
  options: SignalMatrixOptions = {}
): SignalMatrixResult {
  const horizon: 1 | 2 = options.horizon === 2 ? 2 : 1;
  const targetPoolSize = Math.max(1, options.counterPoolSize ?? 10);
  const baseSeed = options.seed ?? 0x51a71c51;
  const numActions = legalActions.length;
  const matrix = new Float32Array(numActions * SIGNAL_DIM);

  if (numActions === 0 || state.phase.kind === 'ended') {
    return {
      matrix,
      numActions,
      signalDim: SIGNAL_DIM,
      names: SIGNAL_NAMES,
      horizon,
      counterPoolSize: 0,
      rolloutsPerAction: 0,
    };
  }

  const oppSide: 0 | 1 = sideIdx === 0 ? 1 : 0;
  const counterPool = buildOpponentCounterPool(ctx, state, oppSide, targetPoolSize);
  if (counterPool.length === 0) {
    return {
      matrix,
      numActions,
      signalDim: SIGNAL_DIM,
      names: SIGNAL_NAMES,
      horizon,
      counterPoolSize: 0,
      rolloutsPerAction: 0,
    };
  }

  const ownAlive0 = sideAliveCount(state, sideIdx);
  const foeAlive0 = sideAliveCount(state, oppSide);
  const baseAliveDiff = ownAlive0 - foeAlive0;
  const ownHp0 = sideHpFracSum(ctx, state, sideIdx);
  const foeHp0 = sideHpFracSum(ctx, state, oppSide);
  const baseHpDiff = ownHp0 - foeHp0;
  const baseField = fieldControlScore(ctx, state, sideIdx);
  const baseRes = resourceDelta(ctx, state, sideIdx);

  const threatSurvivals = new Float64Array(counterPool.length);

  for (let aIdx = 0; aIdx < numActions; aIdx++) {
    const action = legalActions[aIdx];
    let expAlive = 0;
    let expHp = 0;
    let expField = 0;
    let expRes = 0;
    let threatCount = 0;

    for (let k = 0; k < counterPool.length; k++) {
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

      const dAlive1 = (sideAliveCount(s1, sideIdx) - sideAliveCount(s1, oppSide)) - baseAliveDiff;
      const dHp1 = (sideHpFracSum(ctx, s1, sideIdx) - sideHpFracSum(ctx, s1, oppSide)) - baseHpDiff;
      const dField1 = fieldControlScore(ctx, s1, sideIdx) - baseField;
      const dRes1 = resourceDelta(ctx, s1, sideIdx) - baseRes;
      const surv1 = survivalScore(ctx, state, s1, sideIdx, ownAlive0, ownHp0);

      let finalAlive = dAlive1;
      let finalHp = dHp1;
      let finalField = dField1;
      let finalRes = dRes1;
      let finalSurv = surv1;

      if (horizon === 2) {
        if (s1.phase.kind === 'turn') {
          const ownNext = pickFastGreedySideAction(ctx, s1, sideIdx);
          const oppNext = pickFastGreedySideAction(ctx, s1, oppSide);
          const n1 = sideIdx === 0 ? ownNext : oppNext;
          const n2 = sideIdx === 0 ? oppNext : ownNext;
          const step2 = stepBattle(ctx, s1, n1, n2, {
            mode: 'compute',
            hpOutputMode: 'discrete',
            rng,
          });
          const rawS2 = step2.outcomes[0]?.state ?? s1;
          const s2 = resolveSwitchPhaseCompute(ctx, rawS2, rng);

          const dAlive2 = (sideAliveCount(s2, sideIdx) - sideAliveCount(s2, oppSide)) - baseAliveDiff;
          const dHp2 = (sideHpFracSum(ctx, s2, sideIdx) - sideHpFracSum(ctx, s2, oppSide)) - baseHpDiff;
          const dField2 = fieldControlScore(ctx, s2, sideIdx) - baseField;
          const dRes2 = resourceDelta(ctx, s2, sideIdx) - baseRes;
          const surv2 = survivalScore(ctx, state, s2, sideIdx, ownAlive0, ownHp0);

          finalAlive = 0.35 * dAlive1 + 0.65 * dAlive2;
          finalHp = 0.35 * dHp1 + 0.65 * dHp2;
          finalField = 0.35 * dField1 + 0.65 * dField2;
          finalRes = 0.35 * dRes1 + 0.65 * dRes2;
          finalSurv = 0.60 * surv1 + 0.40 * surv2;
        }
      }

      const w = oppEntry.weight;
      expAlive += w * finalAlive;
      expHp += w * finalHp;
      expField += w * finalField;
      expRes += w * finalRes;

      if (oppEntry.isThreat) {
        threatSurvivals[threatCount++] = finalSurv;
      }
    }

    let underPressure = 0;
    if (threatCount === 0) {
      // Fallback if pool had only non-threat switches
      underPressure = 0;
    } else if (threatCount === 1) {
      underPressure = threatSurvivals[0];
    } else {
      // Find lowest two threat outcomes (CVaR low-quantile)
      let min1 = Infinity;
      let min2 = Infinity;
      for (let t = 0; t < threatCount; t++) {
        const v = threatSurvivals[t];
        if (v < min1) {
          min2 = min1;
          min1 = v;
        } else if (v < min2) {
          min2 = v;
        }
      }
      underPressure = 0.65 * min1 + 0.35 * min2;
    }

    const rowOffset = aIdx * SIGNAL_DIM;
    matrix[rowOffset + 0] = Number.isFinite(expAlive) ? expAlive : 0;
    matrix[rowOffset + 1] = Number.isFinite(expHp) ? expHp : 0;
    matrix[rowOffset + 2] = Number.isFinite(expField) ? expField : 0;
    matrix[rowOffset + 3] = Number.isFinite(expRes) ? expRes : 0;
    matrix[rowOffset + 4] = Number.isFinite(underPressure) ? underPressure : 0;
  }

  return {
    matrix,
    numActions,
    signalDim: SIGNAL_DIM,
    names: SIGNAL_NAMES,
    horizon,
    counterPoolSize: counterPool.length,
    rolloutsPerAction: counterPool.length * horizon,
  };
}

function normalizeSignalColumns(
  signalMatrix: Float32Array,
  numActions: number,
  signalDim: number,
  scaleFloors: readonly number[]
): Float32Array {
  const norm = new Float32Array(numActions * signalDim);
  if (numActions === 0) return norm;
  for (let d = 0; d < signalDim; d++) {
    let mean = 0;
    for (let i = 0; i < numActions; i++) {
      const v = signalMatrix[i * signalDim + d];
      if (Number.isFinite(v)) mean += v;
    }
    mean /= numActions;

    let varSum = 0;
    for (let i = 0; i < numActions; i++) {
      const v = signalMatrix[i * signalDim + d];
      const diff = (Number.isFinite(v) ? v : mean) - mean;
      varSum += diff * diff;
    }
    const std = Math.sqrt(varSum / numActions);
    const floor = d < scaleFloors.length ? scaleFloors[d] : 0.2;
    const scale = Math.max(std, floor);

    for (let i = 0; i < numActions; i++) {
      const v = signalMatrix[i * signalDim + d];
      norm[i * signalDim + d] = ((Number.isFinite(v) ? v : mean) - mean) / scale;
    }
  }
  return norm;
}

export function createLinearViewScorer(
  view: TacticalView,
  scaleFloors: readonly number[] = NATURAL_SCALE_FLOORS
): LinearViewScorer {
  return {
    name: view.name,
    scoreMatrix(
      signalMatrix: Float32Array,
      numActions: number,
      signalDim = SIGNAL_DIM
    ): Float32Array {
      const norm = normalizeSignalColumns(signalMatrix, numActions, signalDim, scaleFloors);
      const out = new Float32Array(numActions);
      const dims = Math.min(signalDim, view.weights.length);
      for (let i = 0; i < numActions; i++) {
        let s = 0;
        const base = i * signalDim;
        for (let d = 0; d < dims; d++) {
          s += view.weights[d] * norm[base + d];
        }
        out[i] = Number.isFinite(s) ? s : 0;
      }
      return out;
    },
  };
}

/**
 * Rank legal actions via round-robin multi-view union over normalized signal columns.
 * Zero learned weights: each tactical view contributes its top candidates fairly in
 * round-robin tiers, with ties inside a tier ordered by consensus reciprocal rank.
 */
export function rankActionsMultiViewUnion(
  signalMatrix: Float32Array | SignalMatrixResult,
  legalActions: readonly SideAction[],
  options: MultiViewRankOptions = {}
): RankedActionEntry[] {
  const numActions = legalActions.length;
  if (numActions === 0) return [];

  const rawMat = signalMatrix instanceof Float32Array ? signalMatrix : signalMatrix.matrix;
  const signalDim = signalMatrix instanceof Float32Array ? SIGNAL_DIM : signalMatrix.signalDim;
  const views = options.views && options.views.length > 0 ? options.views : DEFAULT_TACTICAL_VIEWS;
  const scaleFloors = options.scaleFloors ?? NATURAL_SCALE_FLOORS;
  const norm = normalizeSignalColumns(rawMat, numActions, signalDim, scaleFloors);

  const numViews = views.length;
  const viewOrders: number[][] = new Array(numViews);
  const viewRanksPerAction: number[][] = Array.from({length: numActions}, () => new Array(numViews).fill(numActions));
  const bestViewName = new Array<string>(numActions).fill(views[0].name);
  const bestViewRank = new Int32Array(numActions).fill(numActions);
  const rrfScores = new Float64Array(numActions);

  for (let v = 0; v < numViews; v++) {
    const w = views[v].weights;
    const dims = Math.min(signalDim, w.length);
    const vScores = new Float64Array(numActions);
    const order = new Array<number>(numActions);
    for (let i = 0; i < numActions; i++) {
      let s = 0;
      const base = i * signalDim;
      for (let d = 0; d < dims; d++) s += w[d] * norm[base + d];
      vScores[i] = Number.isFinite(s) ? s : 0;
      order[i] = i;
    }
    order.sort((a, b) => (vScores[b] - vScores[a]) || (a - b));
    viewOrders[v] = order;

    for (let r = 0; r < numActions; r++) {
      const idx = order[r];
      viewRanksPerAction[idx][v] = r;
      rrfScores[idx] += 1 / (r + 2);
      if (r < bestViewRank[idx]) {
        bestViewRank[idx] = r;
        bestViewName[idx] = views[v].name;
      }
    }
  }

  // Round-robin across view rank tiers r = 0 .. numActions - 1
  const selected = new Uint8Array(numActions);
  const finalOrder: number[] = [];
  for (let r = 0; r < numActions && finalOrder.length < numActions; r++) {
    const tier: number[] = [];
    for (let v = 0; v < numViews; v++) {
      const idx = viewOrders[v][r];
      if (!selected[idx]) {
        selected[idx] = 1;
        tier.push(idx);
      }
    }
    // Within the same round-robin rank tier, order by consensus reciprocal-rank sum
    tier.sort((a, b) => (rrfScores[b] - rrfScores[a]) || (a - b));
    for (let t = 0; t < tier.length; t++) {
      finalOrder.push(tier[t]);
    }
  }

  return finalOrder.map((idx, pos) => {
    const viewRanks: Record<string, number> = {};
    for (let v = 0; v < numViews; v++) {
      viewRanks[views[v].name] = viewRanksPerAction[idx][v];
    }
    return {
      index: idx,
      action: legalActions[idx],
      score: numActions - pos,
      bestView: bestViewName[idx],
      viewRanks,
    };
  });
}

export function createMultiViewPruner(defaultOptions: MultiViewRankOptions = {}): SignalMatrixPruner {
  return {
    name: 'MultiViewUnionPruner',
    rank(signalMatrix, legalActions, options) {
      return rankActionsMultiViewUnion(signalMatrix, legalActions, {...defaultOptions, ...options});
    },
    selectTopK(signalMatrix, legalActions, k, options) {
      const ranked = rankActionsMultiViewUnion(signalMatrix, legalActions, {...defaultOptions, ...options});
      return ranked.slice(0, Math.max(0, k)).map(r => r.action);
    },
  };
}
