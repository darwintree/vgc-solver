import {
  computeDamageRolls,
  effectiveFieldWeather,
  effectiveSpeed,
  rawEffectiveSpeed,
  resolveMoveType,
  typeEffectiveness,
  type DamageRollOptions,
} from '../engine/damage';
import {type CompiledAbilitySpec} from '../engine/effects/abilities';
import {type CompiledItemSpec} from '../engine/effects/items';
import {
  activeAbilitySpec,
  activeItemSpec,
  activeMoves,
  activeStats,
  activeTypes,
  activeWeightHg,
  canSlotMegaEvolve,
  isGrounded,
  isItemEffectActive,
} from '../engine/state';
import type {
  DynamicState,
  MoveAction,
  PokemonState,
  SideAction,
  SlotAction,
  StaticBattleContext,
  StaticMoveData,
  StaticPokemonData,
  StatusId,
} from '../engine/types';

export const FEATURE_SCHEMA_VERSION = 2;
export const ENTITY_COUNT = 9;
export const POKEMON_TYPES = [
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

const TYPE_INDEX_MAP: ReadonlyMap<string, number> = new Map(
  POKEMON_TYPES.map((t, i) => [t, i])
);

const STATUS_INDEX_MAP: ReadonlyMap<StatusId, number> = new Map([
  ['', 0],
  ['par', 1],
  ['brn', 2],
  ['psn', 3],
  ['tox', 4],
  ['slp', 5],
  ['frz', 6],
]);

export const ENTITY_FEATURE_NAMES = [
  // Role & slot flags (7)
  'present',
  'isOwn',
  'isFoe',
  'isFieldToken',
  'isActiveSlot0',
  'isActiveSlot1',
  'isBench',
  // Core Pokemon numeric state (15)
  'alive',
  'hpFrac',
  'hpUncertain',
  'subFrac',
  'maxhpNorm',
  'atkNorm',
  'defNorm',
  'spaNorm',
  'spdNorm',
  'speNorm',
  'effSpeedNorm',
  'isMegaEvolved',
  'canMegaEvolve',
  'isGrounded',
  'weightNorm',
  // Stat boosts (7)
  'boostAtk',
  'boostDef',
  'boostSpa',
  'boostSpd',
  'boostSpe',
  'boostAcc',
  'boostEva',
  // Types multi-hot (18)
  ...POKEMON_TYPES.map(t => `type_${t}`),
  // Status one-hot (7)
  'status_none',
  'status_par',
  'status_brn',
  'status_psn',
  'status_tox',
  'status_slp',
  'status_frz',
  // Volatiles & turn counters (14)
  'protectStreakNorm',
  'activeTurnsZero',
  'activeTurnsNorm',
  'tauntActive',
  'encoreActive',
  'disabledActive',
  'choiceLocked',
  'yawnActive',
  'trapped',
  'confused',
  'leechSeed',
  'perishNorm',
  'mustRechargeOrLocked',
  'focusEnergyOrCharged',
  // Generic item archetype flags (10)
  'hasActiveItem',
  'itemChoiceAny',
  'itemChoiceScarf',
  'itemDamageBoost',
  'itemFocusSash',
  'itemHealingBerryOrLefties',
  'itemDefensive',
  'itemReactiveOrDisrupt',
  'itemMegaAvailableStone',
  'itemExtenderOrOrb',
  // Generic ability mechanic flags (12)
  'abIntimidate',
  'abWeatherOrTerrainSetter',
  'abSpeedBoostCondition',
  'abOffenseBoost',
  'abDefensiveReduction',
  'abTypeImmunityOrAbsorb',
  'abPriorityBlock',
  'abPriorityGrant',
  'abBypassProtectOrSub',
  'abContactPunish',
  'abStatPunishOrTrap',
  'abRecoveryOrPivot',
  // Move-kit summary (8)
  'kitHasProtect',
  'kitHasFakeOut',
  'kitHasPivot',
  'kitHasPriorityAttack',
  'kitHasSpreadAttack',
  'kitHasSpeedControl',
  'kitHasRedirection',
  'kitHasSetupOrRecovery',
  // Symmetric full-team matchup features (12; tokens 0..7 only)
  'offDmgVsOppActive0',
  'offDmgVsOppActive1',
  'offOhkoThreatOppActive',
  'incDmgFromOppActive0',
  'incDmgFromOppActive1',
  'incCombinedActiveThreat',
  'incPriorityThreatFromOppActive',
  'outspeedsOppActiveFrac',
  'offMaxDmgVsOppBench',
  'offMeanDmgVsOppBench',
  'incMaxDmgFromOppBench',
  'outspeedsOppTeamFrac',
  // Global field features (token 8 only; 45)
  'fieldWeatherSun',
  'fieldWeatherRain',
  'fieldWeatherSand',
  'fieldWeatherSnow',
  'fieldWeatherTurnsNorm',
  'fieldTerrainElectric',
  'fieldTerrainGrassy',
  'fieldTerrainMisty',
  'fieldTerrainPsychic',
  'fieldTerrainTurnsNorm',
  'fieldTrickRoomActive',
  'fieldTrickRoomTurnsNorm',
  'fieldGravityActive',
  'fieldMagicRoomActive',
  'fieldWonderRoomActive',
  'ownTailwindActive',
  'ownTailwindTurnsNorm',
  'ownReflectActive',
  'ownLightScreenActive',
  'ownAuroraVeilActive',
  'ownSafeguardActive',
  'ownStealthRock',
  'ownSpikesNorm',
  'ownToxicSpikesNorm',
  'ownStickyWeb',
  'ownMegaAvailable',
  'ownAliveCountNorm',
  'ownTotalHpFrac',
  'foeTailwindActive',
  'foeTailwindTurnsNorm',
  'foeReflectActive',
  'foeLightScreenActive',
  'foeAuroraVeilActive',
  'foeSafeguardActive',
  'foeStealthRock',
  'foeSpikesNorm',
  'foeToxicSpikesNorm',
  'foeStickyWeb',
  'foeMegaAvailable',
  'foeAliveCountNorm',
  'foeTotalHpFrac',
  'phaseTurn',
  'phaseSwitch',
  'rulesetChampions',
  'activeCountNorm',
] as const;

export const SLOT_ACTION_FEATURE_NAMES = [
  // Action kind & targeting (9)
  'isMove',
  'isSwitch',
  'isPass',
  'isMega',
  'isStruggle',
  'targetsFoe0',
  'targetsFoe1',
  'targetsAlly',
  'targetsSelfOrField',
  // Switch-in profile (12)
  'swHpFrac',
  'swSpeedNorm',
  'swOutspeedsFoe0',
  'swOutspeedsFoe1',
  'swBestOffMultNorm',
  'swDefensiveSafety',
  'swMaxDamageFrac',
  'swSwitchInUtility',
  'swHazardRiskFrac',
  'swActiveHpFrac',
  'swActiveNegativeOrTrapped',
  'swIsRevive',
  // Move physical properties (14)
  'catPhysical',
  'catSpecial',
  'catStatus',
  'effectiveBpNorm',
  'accuracy',
  'priorityNorm',
  'hasPositivePriority',
  'isSpread',
  'isContact',
  'isSound',
  'isSpecialFlaggedMove',
  'isBypassProtect',
  'ppLow',
  'isStab',
  // Engine-computed real-time turn expectations (18)
  'expDmgFracFoe0',
  'expDmgFracFoe1',
  'maxDmgFracTarget',
  'ohkoProbFoe0',
  'ohkoProbFoe1',
  'twoHkoTargeted',
  'superEffectiveTargeted',
  'resistedTargeted',
  'blockedOrImmune',
  'foeHasAbsorbOrPunish',
  'foeSashOrSturdyBlocksOhko',
  'failureGuaranteed',
  'protectSuccessProb',
  'outspeedsFoe0',
  'outspeedsFoe1',
  'movesBeforeTarget',
  'speedTieWithFoe',
  'isSuckerPunchRisk',
  // Generic mechanic-family flags (28)
  'mfProtect',
  'mfWideGuard',
  'mfQuickGuard',
  'mfProtectPunish',
  'mfFakeOutOrFlinchPrio',
  'mfRedirect',
  'mfTailwind',
  'mfTrickRoom',
  'mfWeatherSet',
  'mfTerrainSet',
  'mfSpeedDrop',
  'mfAtkOrSpaDrop',
  'mfTauntEncoreDisrupt',
  'mfPivotSwitch',
  'mfForceSwitch',
  'mfRecovery',
  'mfSetupBoost',
  'mfScreenSet',
  'mfScreenBreak',
  'mfItemRemove',
  'mfHazardSetOrClear',
  'mfHelpingHand',
  'mfStatusInflict',
  'mfRecoilOrSelfDrop',
  'mfDefOrSpdDrop',
  'mfSubstitute',
  'mfFieldOrStatReset',
  'mfMultiHitOrFixedOrOhko',
  // Bench-switch & slot-threat awareness features (4)
  'foeBenchMinDmgFrac',
  'foeBenchHasImmunityOrAbsorb',
  'slotIncomingThreatFrac',
  'swBestBenchThreatReduction',
] as const;

export const JOINT_SYNERGY_FEATURE_NAMES = [
  'bothTargetSameFoe',
  'combinedSingleTargetDmgFoe0',
  'combinedSingleTargetDmgFoe1',
  'combinedKoSameFoe',
  'redundantOverkillSameFoe',
  'dualCoverageKo',
  'spreadPlusProtect',
  'directAllyFriendlyFire',
  'spreadHitsVulnerableAlly',
  'dualSwitch',
  'dualProtect',
  'helpingHandOrRedirectSynergy',
  'megaUsedInAction',
] as const;

export const ACTION_FEATURE_NAMES = [
  ...SLOT_ACTION_FEATURE_NAMES.map(n => `s0_${n}`),
  ...SLOT_ACTION_FEATURE_NAMES.map(n => `s1_${n}`),
  ...JOINT_SYNERGY_FEATURE_NAMES.map(n => `joint_${n}`),
] as const;

export const ENTITY_FEATURE_DIM = ENTITY_FEATURE_NAMES.length; // 155
export const SLOT_ACTION_FEATURE_DIM = SLOT_ACTION_FEATURE_NAMES.length; // 85
export const JOINT_SYNERGY_FEATURE_DIM = JOINT_SYNERGY_FEATURE_NAMES.length; // 13
export const ACTION_FEATURE_DIM = 2 * SLOT_ACTION_FEATURE_DIM + JOINT_SYNERGY_FEATURE_DIM; // 183

const MATCHUP_OFFSET = 98; // 12 symmetric matchup features on tokens 0..7.
const FIELD_OFFSET = 110; // First 110 dims on tokens 0..7 are Pokemon features; last 45 dims are field features.

export const PROXY_SIGNAL_NAMES = [
  'deltaAlive',
  'deltaEffectiveHp',
  'deltaFieldControl',
  'deltaResources',
  'underPressureSurvival',
] as const;
export const PROXY_SIGNAL_DIM = PROXY_SIGNAL_NAMES.length;

export interface ExtractedFeatures {
  readonly schemaVersion: number;
  readonly entityCount: number;
  readonly entityFeatureDim: number;
  readonly actionFeatureDim: number;
  readonly actionCount: number;
  /** Flat row-major entity tensor of length ENTITY_COUNT * ENTITY_FEATURE_DIM. */
  readonly entities: Float32Array;
  /** Flat row-major action tensor of length actionCount * ACTION_FEATURE_DIM. */
  readonly actions: Float32Array;
}

export interface ActionPruningPrediction {
  /** Scalar pruning priority per legal action (higher = higher priority), length = actionCount. */
  readonly scores: Float32Array;
  /** Optional multi-dimensional DFP proxy signal predictions (row-major: actionCount * signalDim). */
  readonly signals?: Float32Array;
  readonly signalDim?: number;
}

/**
 * Pluggable synchronous inference interface for action pruning / ordering.
 * Allows swapping a pure Float32Array backend (Phase 1/2) with an ONNX Runtime
 * backend later without changing feature extraction or BoundedSolver wiring.
 */
export interface ActionPruningModel {
  readonly schemaVersion: number;
  readonly entityFeatureDim: number;
  readonly actionFeatureDim: number;
  readonly signalDim: number;
  predict(features: ExtractedFeatures): ActionPruningPrediction;
}

export interface Float32LinearStubWeights {
  /** Optional entity projection weights of shape [signalDim, entityFeatureDim]. */
  readonly entityWeights?: Float32Array;
  /** Action projection weights of shape [signalDim, actionFeatureDim]. */
  readonly actionWeights: Float32Array;
  /** Optional bias vector of shape [signalDim]. */
  readonly bias?: Float32Array;
  /** Optional multi-view weights of shape [numViews, signalDim] aggregated via max/log-sum-exp. */
  readonly viewWeights?: Float32Array;
  readonly signalDim?: number;
}

/**
 * Pure Float32Array synchronous linear / multi-view inference backend for local
 * validation and fast zero-dependency CPU scoring.
 */
export class Float32LinearInferenceStub implements ActionPruningModel {
  readonly schemaVersion = FEATURE_SCHEMA_VERSION;
  readonly entityFeatureDim = ENTITY_FEATURE_DIM;
  readonly actionFeatureDim = ACTION_FEATURE_DIM;
  readonly signalDim: number;
  private readonly entityWeights: Float32Array | null;
  private readonly actionWeights: Float32Array;
  private readonly bias: Float32Array | null;
  private readonly viewWeights: Float32Array;
  private readonly numViews: number;

  constructor(weights: Float32LinearStubWeights) {
    const signalDim = weights.signalDim ?? PROXY_SIGNAL_DIM;
    if (!Number.isInteger(signalDim) || signalDim <= 0) {
      throw new Error(`Invalid signalDim: ${signalDim}`);
    }
    if (weights.actionWeights.length !== signalDim * ACTION_FEATURE_DIM) {
      throw new Error(
        `actionWeights length mismatch: expected ${signalDim * ACTION_FEATURE_DIM}, got ${weights.actionWeights.length}`
      );
    }
    if (weights.entityWeights && weights.entityWeights.length !== signalDim * ENTITY_FEATURE_DIM) {
      throw new Error(
        `entityWeights length mismatch: expected ${signalDim * ENTITY_FEATURE_DIM}, got ${weights.entityWeights.length}`
      );
    }
    if (weights.bias && weights.bias.length !== signalDim) {
      throw new Error(`bias length mismatch: expected ${signalDim}, got ${weights.bias.length}`);
    }
    this.signalDim = signalDim;
    this.entityWeights = weights.entityWeights ?? null;
    this.actionWeights = weights.actionWeights;
    this.bias = weights.bias ?? null;
    if (weights.viewWeights) {
      if (weights.viewWeights.length === 0 || weights.viewWeights.length % signalDim !== 0) {
        throw new Error(`viewWeights length (${weights.viewWeights.length}) must be a positive multiple of signalDim (${signalDim})`);
      }
      this.viewWeights = weights.viewWeights;
      this.numViews = weights.viewWeights.length / signalDim;
    } else {
      // Default uniform balanced view across signal dimensions.
      this.viewWeights = new Float32Array(signalDim).fill(1 / signalDim);
      this.numViews = 1;
    }
  }

  predict(features: ExtractedFeatures): ActionPruningPrediction {
    if (features.schemaVersion !== this.schemaVersion) {
      throw new Error(`Schema version mismatch: expected ${this.schemaVersion}, got ${features.schemaVersion}`);
    }
    if (features.entityFeatureDim !== this.entityFeatureDim || features.actionFeatureDim !== this.actionFeatureDim) {
      throw new Error(
        `Feature dim mismatch: expected (${this.entityFeatureDim}, ${this.actionFeatureDim}), got (${features.entityFeatureDim}, ${features.actionFeatureDim})`
      );
    }

    const n = features.actionCount;
    const S = this.signalDim;
    const scores = new Float32Array(n);
    const signals = new Float32Array(n * S);
    if (n === 0) return {scores, signals, signalDim: S};

    // Mean-pool entity context contribution once per state.
    const entityContrib = new Float32Array(S);
    if (this.entityWeights) {
      for (let s = 0; s < S; s++) {
        let sum = 0;
        const rowOff = s * ENTITY_FEATURE_DIM;
        for (let t = 0; t < ENTITY_COUNT; t++) {
          const entOff = t * ENTITY_FEATURE_DIM;
          for (let j = 0; j < ENTITY_FEATURE_DIM; j++) {
            sum += this.entityWeights[rowOff + j] * features.entities[entOff + j];
          }
        }
        entityContrib[s] = sum / ENTITY_COUNT;
      }
    }

    for (let i = 0; i < n; i++) {
      const actOff = i * ACTION_FEATURE_DIM;
      const sigOff = i * S;
      let bestViewScore = -Infinity;
      for (let s = 0; s < S; s++) {
        let val = entityContrib[s] + (this.bias ? this.bias[s] : 0);
        const wOff = s * ACTION_FEATURE_DIM;
        for (let j = 0; j < ACTION_FEATURE_DIM; j++) {
          val += this.actionWeights[wOff + j] * features.actions[actOff + j];
        }
        signals[sigOff + s] = Number.isFinite(val) ? val : 0;
      }
      for (let v = 0; v < this.numViews; v++) {
        const vwOff = v * S;
        let viewScore = 0;
        for (let s = 0; s < S; s++) {
          viewScore += this.viewWeights[vwOff + s] * signals[sigOff + s];
        }
        if (viewScore > bestViewScore) bestViewScore = viewScore;
      }
      scores[i] = Number.isFinite(bestViewScore) ? bestViewScore : 0;
    }

    return {scores, signals, signalDim: S};
  }
}

function clamp(v: number, lo: number, hi: number): number {
  if (!Number.isFinite(v)) return lo;
  return v < lo ? lo : v > hi ? hi : v;
}

function clamp01(v: number): number {
  return clamp(v, 0, 1);
}

function expectedHp(p: PokemonState): number {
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

function hasAnyProtectSpecial(kind: StaticMoveData['specialKind']): boolean {
  return (
    kind === 'protect' ||
    kind === 'spiky-shield' ||
    kind === 'kings-shield' ||
    kind === 'baneful-bunker' ||
    kind === 'endure'
  );
}

function hasSetupBoost(move: StaticMoveData): boolean {
  if (move.selfBoosts) {
    for (const val of Object.values(move.selfBoosts)) {
      if (val && val > 0) return true;
    }
  }
  for (let i = 0; i < move.secondaries.length; i++) {
    const sb = move.secondaries[i].selfBoosts;
    if (sb) {
      for (const val of Object.values(sb)) {
        if (val && val > 0) return true;
      }
    }
  }
  const sk = move.specialKind;
  return (
    sk === 'belly-drum' ||
    sk === 'clangorous-soul' ||
    sk === 'no-retreat' ||
    sk === 'focus-energy' ||
    sk === 'dragon-cheer' ||
    sk === 'charge' ||
    sk === 'stockpile' ||
    sk === 'acupressure' ||
    sk === 'psych-up' ||
    sk === 'curse'
  );
}

function hasRecoveryMechanic(move: StaticMoveData): boolean {
  if (move.drain !== null) return true;
  const sk = move.specialKind;
  return (
    sk === 'heal-half' ||
    sk === 'roost' ||
    sk === 'heal-weather' ||
    sk === 'rest' ||
    sk === 'wish' ||
    sk === 'heal-pulse' ||
    sk === 'pollen-puff' ||
    sk === 'heal-bell' ||
    sk === 'strength-sap' ||
    sk === 'pain-split' ||
    sk === 'aqua-ring' ||
    sk === 'ingrain' ||
    sk === 'healing-wish' ||
    sk === 'revival-blessing' ||
    sk === 'swallow'
  );
}

function hasTargetStatDrop(move: StaticMoveData, stat: 'atk' | 'def' | 'spa' | 'spd' | 'spe'): boolean {
  if (move.targetBoosts && (move.targetBoosts[stat] ?? 0) < 0) return true;
  for (let i = 0; i < move.secondaries.length; i++) {
    const b = move.secondaries[i].boosts;
    if (b && (b[stat] ?? 0) < 0) return true;
  }
  return false;
}

function hasSelfStatDrop(move: StaticMoveData): boolean {
  if (move.selfBoosts) {
    for (const val of Object.values(move.selfBoosts)) {
      if (val && val < 0) return true;
    }
  }
  for (let i = 0; i < move.secondaries.length; i++) {
    const sb = move.secondaries[i].selfBoosts;
    if (sb) {
      for (const val of Object.values(sb)) {
        if (val && val < 0) return true;
      }
    }
  }
  return false;
}

function hasStatusInflict(move: StaticMoveData): boolean {
  if (move.statusInflict !== null) return true;
  if (move.specialKind === 'yawn' || move.specialKind === 'tri-attack') return true;
  for (let i = 0; i < move.secondaries.length; i++) {
    if (move.secondaries[i].status) return true;
  }
  return false;
}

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

function encodePokemonToken(
  out: Float32Array,
  tokenOffset: number,
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  pokeIdx: number,
  activeSlot: number // 0, 1, or -1 for bench
): void {
  const sp = ctx.sides[sideIdx].team[pokeIdx];
  const p = state.sides[sideIdx].pokemon[pokeIdx];
  const maxhp = Math.max(1, sp.maxhp);
  const expHp = expectedHp(p);
  const alive = !p.fainted && expHp > 0;
  const stats = activeStats(sp, p);
  const types = activeTypes(sp, p);
  const ab = activeAbilitySpec(sp, p);
  const abActive = p.abilityActive && !p.gastroAcid;
  const itemActive = isItemEffectActive(state, sp, p);
  const itemSpec = itemActive ? activeItemSpec(ctx, sp, p) : null;
  const moves = activeMoves(sp, p);

  let o = tokenOffset;
  // Role & slot flags (7) — caller sets isOwn / isFoe explicitly after or we pass perspective
  out[o++] = 1; // present
  out[o++] = 0; // isOwn (filled by caller)
  out[o++] = 0; // isFoe (filled by caller)
  out[o++] = 0; // isFieldToken
  out[o++] = activeSlot === 0 ? 1 : 0;
  out[o++] = activeSlot === 1 ? 1 : 0;
  out[o++] = activeSlot < 0 ? 1 : 0;

  // Core Pokemon numeric state (15)
  out[o++] = alive ? 1 : 0;
  out[o++] = clamp01(expHp / maxhp);
  out[o++] = p.hpDist && p.hpDist.length > 1 ? 1 : 0;
  out[o++] = clamp01(p.substituteHp / maxhp);
  out[o++] = clamp01(maxhp / 300);
  out[o++] = clamp(stats.atk / 250, 0, 2);
  out[o++] = clamp(stats.def / 250, 0, 2);
  out[o++] = clamp(stats.spa / 250, 0, 2);
  out[o++] = clamp(stats.spd / 250, 0, 2);
  out[o++] = clamp(stats.spe / 250, 0, 2);
  out[o++] = alive ? clamp(rawEffectiveSpeed(ctx, state, sideIdx, pokeIdx) / 300, 0, 2) : 0;
  out[o++] = p.megaEvolved ? 1 : 0;
  out[o++] = activeSlot >= 0 && canSlotMegaEvolve(ctx, state, sideIdx, activeSlot) ? 1 : 0;
  out[o++] = isGrounded(sp, p, state) ? 1 : 0;
  out[o++] = clamp01(Math.log1p(activeWeightHg(sp, p)) / 10);

  // Stat boosts (7)
  for (let b = 0; b < 7; b++) {
    out[o++] = clamp(p.boosts[b] / 6, -1, 1);
  }

  // Types multi-hot (18)
  const typeBase = o;
  for (let ti = 0; ti < types.length; ti++) {
    const idx = TYPE_INDEX_MAP.get(types[ti]);
    if (idx !== undefined) out[typeBase + idx] = 1;
  }
  o += POKEMON_TYPES.length;

  // Status one-hot (7)
  const statusBase = o;
  const sIdx = STATUS_INDEX_MAP.get(p.status) ?? 0;
  out[statusBase + (alive ? sIdx : 0)] = 1;
  o += 7;

  // Volatiles & turn counters (14)
  out[o++] = clamp01(p.protectStreak / 3);
  out[o++] = alive && activeSlot >= 0 && p.activeTurns === 0 ? 1 : 0;
  out[o++] = clamp01(p.activeTurns / 5);
  out[o++] = p.tauntTurns > 0 ? 1 : 0;
  out[o++] = p.encoreTurns > 0 ? 1 : 0;
  out[o++] = p.disabledTurns > 0 ? 1 : 0;
  out[o++] = p.choiceLockedMoveIdx >= 0 ? 1 : 0;
  out[o++] = p.yawnTurns > 0 ? 1 : 0;
  out[o++] = (p.trapped || p.partialTrapTurns > 0 || p.ingrain || p.commanded) ? 1 : 0;
  out[o++] = p.confusionTurns > 0 ? 1 : 0;
  out[o++] = p.leechSeedSlot >= 0 ? 1 : 0;
  out[o++] = p.perishTurns > 0 ? clamp01(p.perishTurns / 4) : 0;
  out[o++] = (p.mustRecharge || p.lockedMoveIdx >= 0 || p.chargingMoveIdx >= 0) ? 1 : 0;
  out[o++] = (p.focusEnergy || p.dragonCheer > 0 || p.charged) ? 1 : 0;

  // Generic item archetype flags (10)
  const arch = itemSpec?.archetype ?? 'none';
  out[o++] = itemActive && arch !== 'none' ? 1 : 0;
  out[o++] = (arch === 'choice-band' || arch === 'choice-specs' || arch === 'choice-scarf') ? 1 : 0;
  out[o++] = arch === 'choice-scarf' ? 1 : 0;
  out[o++] = (
    arch === 'life-orb' || arch === 'expert-belt' || arch === 'type-boost' ||
    arch === 'muscle-band' || arch === 'wise-glasses' || arch === 'metronome' ||
    arch === 'normal-gem' || arch === 'light-ball'
  ) ? 1 : 0;
  out[o++] = (arch === 'focus-sash' || arch === 'focus-band') ? 1 : 0;
  out[o++] = (
    arch === 'sitrus-berry' || arch === 'oran-berry' || arch === 'leftovers' ||
    arch === 'shell-bell' || arch === 'status-berry'
  ) ? 1 : 0;
  out[o++] = (
    arch === 'assault-vest' || arch === 'resist-berry' ||
    arch === 'safety-goggles' || arch === 'air-balloon'
  ) ? 1 : 0;
  out[o++] = (
    arch === 'rocky-helmet' || arch === 'eject-button' || arch === 'red-card' ||
    arch === 'weakness-policy' || arch === 'mirror-herb' || arch === 'white-herb' ||
    arch === 'mental-herb' || arch === 'adrenaline-orb' || arch === 'shed-shell'
  ) ? 1 : 0;
  out[o++] = (arch === 'mega-stone' && !p.megaEvolved) ? 1 : 0;
  out[o++] = (
    arch === 'weather-rock' || arch === 'terrain-extender' || arch === 'light-clay' ||
    arch === 'power-herb' || arch === 'flame-orb' || arch === 'toxic-orb' || arch === 'terrain-seed'
  ) ? 1 : 0;

  // Generic ability mechanic flags (12)
  out[o++] = abActive && ab.intimidate ? 1 : 0;
  out[o++] = abActive && (ab.setsWeather || ab.setsTerrain) ? 1 : 0;
  out[o++] = abActive && (ab.speedDoubleWeather || ab.speedDoubleTerrain || ab.unburden || ab.quickFeet || ab.speedBoost) ? 1 : 0;
  out[o++] = abActive && (
    ab.hugePower || ab.toughClaws || ab.technician || ab.sheerForce || ab.sharpness ||
    ab.strongJaw || ab.ironFist || ab.megaLauncher || ab.adaptability || ab.guts ||
    ab.waterBubble || ab.fairyAura || ab.steelySpirit || ab.supremeOverlord || ab.stakeout ||
    ab.offenseTypeBoost || ab.ateType || ab.megaSol || ab.parentalBond
  ) ? 1 : 0;
  out[o++] = abActive && (
    ab.multiscale || ab.teraShell || ab.auraGuard || ab.filter || ab.thickFat ||
    ab.furCoat || ab.fluffy || ab.iceScales || ab.heatproof || ab.purifyingSalt ||
    ab.friendGuard || ab.unaware || ab.disguise || ab.iceFace || ab.sturdy
  ) ? 1 : 0;
  out[o++] = abActive && (
    ab.immuneType || ab.drySkin || ab.flashFire || ab.soundproof ||
    ab.bulletproof || ab.goodAsGold || ab.magicBounce || ab.telepathy
  ) ? 1 : 0;
  out[o++] = abActive && ab.priorityBlock ? 1 : 0;
  out[o++] = abActive && (ab.prankster || ab.galeWings) ? 1 : 0;
  out[o++] = abActive && (ab.protectBypassContact || ab.infiltrator || ab.moldBreaker || ab.stalwart || ab.scrappy) ? 1 : 0;
  out[o++] = abActive && (
    ab.roughSkin || ab.aftermath || ab.innardsOut || ab.contactStatus ||
    ab.effectSpore || ab.gooey || ab.spicyspray || ab.mummy || ab.wanderingSpirit || ab.cursedBody
  ) ? 1 : 0;
  out[o++] = abActive && (
    ab.defiant || ab.competitive || ab.guardDog || ab.mirrorArmor || ab.opportunist ||
    ab.contrary || ab.clearBody || ab.innerFocus || ab.oblivious || ab.aromaVeil || ab.shadowTag
  ) ? 1 : 0;
  out[o++] = abActive && (
    ab.regenerator || ab.naturalCure || ab.hospitality || ab.poisonHeal || ab.emergencyExit || ab.zeroToHero
  ) ? 1 : 0;

  // Move-kit summary (8)
  let kitProtect = 0;
  let kitFakeOut = 0;
  let kitPivot = 0;
  let kitPrioAtk = 0;
  let kitSpread = 0;
  let kitSpeedCtrl = 0;
  let kitRedirect = 0;
  let kitSetupRec = 0;
  for (let mi = 0; mi < moves.length; mi++) {
    if ((p.pp[mi] ?? 0) <= 0) continue;
    const mv = moves[mi];
    if (mv.protect || hasAnyProtectSpecial(mv.specialKind) || mv.specialKind === 'wide-guard' || mv.specialKind === 'quick-guard') {
      kitProtect = 1;
    }
    if (mv.specialKind === 'fake-out') kitFakeOut = 1;
    if (mv.selfSwitch) kitPivot = 1;
    if (mv.category !== 'Status' && (mv.priority > 0 || (abActive && ab.galeWings && mv.type === 'Flying'))) {
      kitPrioAtk = 1;
    }
    if (mv.category !== 'Status' && (mv.target === 'allAdjacentFoes' || mv.target === 'allAdjacent')) {
      kitSpread = 1;
    }
    if (
      mv.specialKind === 'tailwind' ||
      mv.specialKind === 'trick-room' ||
      hasTargetStatDrop(mv, 'spe') ||
      mv.statusInflict === 'par'
    ) {
      kitSpeedCtrl = 1;
    }
    if (mv.specialKind === 'redirect' || mv.specialKind === 'ally-switch') kitRedirect = 1;
    if (hasSetupBoost(mv) || hasRecoveryMechanic(mv)) kitSetupRec = 1;
  }
  out[o++] = kitProtect;
  out[o++] = kitFakeOut;
  out[o++] = kitPivot;
  out[o++] = kitPrioAtk;
  out[o++] = kitSpread;
  out[o++] = kitSpeedCtrl;
  out[o++] = kitRedirect;
  out[o++] = kitSetupRec;
}

function encodeSideSummaryForField(
  out: Float32Array,
  offset: number,
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1
): number {
  const s = state.sides[sideIdx];
  const team = ctx.sides[sideIdx].team;
  let alive = 0;
  let hpSum = 0;
  let maxHpSum = 0;
  let canMegaAny = false;
  for (let i = 0; i < s.pokemon.length; i++) {
    const p = s.pokemon[i];
    const sp = team[i];
    maxHpSum += Math.max(1, sp.maxhp);
    if (!p.fainted && expectedHp(p) > 0) {
      alive++;
      hpSum += expectedHp(p);
      if (!s.megaUsed && !p.megaEvolved && p.itemActive && sp.megaForme) canMegaAny = true;
    }
  }
  let o = offset;
  out[o++] = s.tailwindTurns > 0 ? 1 : 0;
  out[o++] = clamp01(s.tailwindTurns / 4);
  out[o++] = s.reflectTurns > 0 ? 1 : 0;
  out[o++] = s.lightScreenTurns > 0 ? 1 : 0;
  out[o++] = s.auroraVeilTurns > 0 ? 1 : 0;
  out[o++] = s.safeguardTurns > 0 ? 1 : 0;
  out[o++] = s.stealthRock ? 1 : 0;
  out[o++] = clamp01(s.spikes / 3);
  out[o++] = clamp01(s.toxicSpikes / 2);
  out[o++] = s.stickyWeb ? 1 : 0;
  out[o++] = ctx.ruleset.megaEvolutionEnabled && canMegaAny ? 1 : 0;
  out[o++] = clamp01(alive / 4);
  out[o++] = maxHpSum > 0 ? clamp01(hpSum / maxHpSum) : 0;
  return o;
}

function encodeFieldToken(
  out: Float32Array,
  tokenOffset: number,
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1
): void {
  const oppSide: 0 | 1 = sideIdx === 0 ? 1 : 0;
  const f = state.field;
  const weather = effectiveFieldWeather(ctx, state);
  out[tokenOffset + 0] = 1; // present
  out[tokenOffset + 3] = 1; // isFieldToken

  let o = tokenOffset + FIELD_OFFSET;
  out[o++] = weather === 'sun' ? 1 : 0;
  out[o++] = weather === 'rain' ? 1 : 0;
  out[o++] = weather === 'sand' ? 1 : 0;
  out[o++] = weather === 'snow' ? 1 : 0;
  out[o++] = weather !== '' ? clamp01(f.weatherTurns / 5) : 0;

  out[o++] = f.terrain === 'electric' ? 1 : 0;
  out[o++] = f.terrain === 'grassy' ? 1 : 0;
  out[o++] = f.terrain === 'misty' ? 1 : 0;
  out[o++] = f.terrain === 'psychic' ? 1 : 0;
  out[o++] = f.terrain !== '' ? clamp01(f.terrainTurns / 5) : 0;

  out[o++] = f.trickRoomTurns > 0 ? 1 : 0;
  out[o++] = clamp01(f.trickRoomTurns / 5);
  out[o++] = f.gravityTurns > 0 ? 1 : 0;
  out[o++] = f.magicRoomTurns > 0 ? 1 : 0;
  out[o++] = f.wonderRoomTurns > 0 ? 1 : 0;

  o = encodeSideSummaryForField(out, o, ctx, state, sideIdx);
  o = encodeSideSummaryForField(out, o, ctx, state, oppSide);

  out[o++] = state.phase.kind === 'turn' ? 1 : 0;
  out[o++] = state.phase.kind === 'switch' ? 1 : 0;
  out[o++] = ctx.ruleset.id === 'champions' ? 1 : 0;
  out[o++] = clamp01(ctx.activeCount / 2);
}

interface MonSnapshot {
  readonly sideIdx: 0 | 1;
  readonly pokeIdx: number;
  readonly orderIdx: number;
  readonly activeSlot: number; // 0, 1, or -1 for bench
  readonly hp: number;
  readonly maxhp: number;
  readonly alive: boolean;
  readonly speed: number;
  readonly types: readonly string[];
  readonly grounded: boolean;
  readonly ab: CompiledAbilitySpec;
  readonly abActive: boolean;
  readonly itemSpec: CompiledItemSpec | null;
  readonly moves: readonly StaticMoveData[];
  readonly atFullHp: boolean;
  readonly hasSashAtFullHp: boolean;
  readonly hasSturdyAtFullHp: boolean;
  readonly hasSashOrSturdy: boolean;
  readonly hasDisguise: boolean;
  readonly hasIceFace: boolean;
  readonly poke: PokemonState;
  readonly sp: StaticPokemonData;
}

interface SideMatchupView {
  readonly mons: MonSnapshot[];
  readonly activeSlots: Array<MonSnapshot | null>;
  readonly benchMons: MonSnapshot[];
  readonly aliveMons: MonSnapshot[];
  readonly aliveActiveCount: number;
  readonly byPokeIdx: Map<number, MonSnapshot>;
}

interface TeamMatchupContext {
  readonly own: SideMatchupView;
  readonly foe: SideMatchupView;
  /** Row-major [ownOrderIdx * 4 + foeOrderIdx] */
  readonly ownToFoeDmg: Float64Array;
  readonly ownToFoePrio: Float64Array;
  /** Row-major [foeOrderIdx * 4 + ownOrderIdx] */
  readonly foeToOwnDmg: Float64Array;
  readonly foeToOwnPrio: Float64Array;
  readonly ownIncCombinedThreatByPokeIdx: Float64Array;
}

interface SlotEvalResult {
  readonly vec: Float32Array;
  readonly kind: SlotAction['kind'];
  readonly mega: boolean;
  readonly targetsFoe0: boolean;
  readonly targetsFoe1: boolean;
  readonly singleTargetFoeSlot: number; // 0, 1, or -1 if not single-target foe move
  readonly targetsAllyDirectDamaging: boolean;
  readonly isAllAdjacent: boolean;
  readonly expDmgFracFoe0: number;
  readonly expDmgFracFoe1: number;
  readonly ohkoProbFoe0: number;
  readonly ohkoProbFoe1: number;
  readonly isProtectAny: boolean;
  readonly isSpreadMove: boolean;
  readonly isHelpingHand: boolean;
  readonly isRedirect: boolean;
  readonly isSetup: boolean;
  readonly isDamagingMove: boolean;
  readonly effectiveMoveType: string;
}

function createMegaViewState(
  state: DynamicState,
  sideIdx: 0 | 1,
  pokeIdx: number
): DynamicState {
  const side = state.sides[sideIdx];
  const poke = side.pokemon[pokeIdx];
  if (poke.megaEvolved) return state;
  const nextPokemon = side.pokemon.slice();
  nextPokemon[pokeIdx] = {...poke, megaEvolved: true};
  const nextSide = {...side, pokemon: nextPokemon};
  return {
    ...state,
    sides: sideIdx === 0 ? [nextSide, state.sides[1]] : [state.sides[0], nextSide],
  };
}

function isDamagingMoveImmuneToTarget(
  state: DynamicState,
  atkAb: CompiledAbilitySpec,
  atkAbActive: boolean,
  def: MonSnapshot,
  move: StaticMoveData,
  moveType: string,
  effPrio: number,
  terrain: string
): boolean {
  const moldBreaker = atkAbActive && !!atkAb.moldBreaker;
  const fAbActive = def.abActive && !moldBreaker;

  if (effPrio > 0 && terrain === 'psychic' && def.grounded) return true;
  if (effPrio > 0 && fAbActive && def.ab.priorityBlock) return true;

  if (fAbActive) {
    if (move.sound && def.ab.soundproof) return true;
    if (move.bullet && def.ab.bulletproof) return true;
    if (moveType === 'Fire' && def.ab.flashFire) return true;
    if (moveType === 'Water' && def.ab.drySkin) return true;
    if (def.ab.immuneType === moveType) {
      if (moveType !== 'Ground' || !def.grounded || def.ab.immuneHealQuarter) {
        return true;
      }
    }
    if (moveType === 'Ground' && def.ab.eelevate && !def.grounded) return true;
    if (move.specialKind === 'self-ko' && def.ab.damp) return true;
  }

  if (
    moveType === 'Ground' &&
    !def.grounded &&
    state.field.gravityTurns === 0 &&
    (def.itemSpec?.archetype === 'air-balloon' || def.poke.magnetRiseTurns > 0)
  ) {
    return true;
  }

  return false;
}

function evaluateAbilityItemImmunity(
  state: DynamicState,
  move: StaticMoveData,
  moveType: string,
  atkAb: CompiledAbilitySpec,
  atkAbActive: boolean,
  foe: MonSnapshot,
  effPrio: number,
  terrain: string
): {immune: boolean; absorbOrPunish: boolean} {
  const moldBreaker = atkAbActive && !!atkAb.moldBreaker;
  const fAbActive = foe.abActive && !moldBreaker;
  let immune = false;
  let absorbOrPunish = false;

  if (effPrio > 0 && terrain === 'psychic' && foe.grounded) {
    immune = true;
  }
  if (effPrio > 0 && fAbActive && foe.ab.priorityBlock) {
    immune = true;
  }
  if (atkAbActive && atkAb.prankster && move.category === 'Status' && foe.types.includes('Dark')) {
    immune = true;
  }
  if (move.powder && (foe.types.includes('Grass') || (fAbActive && foe.ab.overcoat) || foe.itemSpec?.archetype === 'safety-goggles')) {
    immune = true;
  }

  if (fAbActive) {
    if (move.category === 'Status' && foe.ab.goodAsGold) immune = true;
    if (move.category === 'Status' && move.reflectable && foe.ab.magicBounce) {
      immune = true;
      absorbOrPunish = true;
    }
    if (move.sound && foe.ab.soundproof) immune = true;
    if (move.bullet && foe.ab.bulletproof) immune = true;

    const triggersTypeAbility = move.category !== 'Status' || (moveType === 'Electric' && move.statusInflict === 'par');
    if (triggersTypeAbility) {
      if (foe.ab.immuneType === moveType) {
        if (moveType !== 'Ground' || !foe.grounded || foe.ab.immuneHealQuarter) {
          immune = true;
          if (foe.ab.immuneHealQuarter || foe.ab.immuneBoostStat) absorbOrPunish = true;
        }
      }
      if (moveType === 'Ground' && foe.ab.eelevate && !foe.grounded) immune = true;
      if (moveType === 'Fire' && foe.ab.flashFire) {
        immune = true;
        absorbOrPunish = true;
      }
      if (moveType === 'Water' && foe.ab.drySkin) {
        immune = true;
        absorbOrPunish = true;
      }
    }
  }

  if (
    move.category !== 'Status' &&
    moveType === 'Ground' &&
    !foe.grounded &&
    state.field.gravityTurns === 0 &&
    (foe.itemSpec?.archetype === 'air-balloon' || foe.poke.magnetRiseTurns > 0)
  ) {
    immune = true;
  }

  if (!immune && move.category !== 'Status') {
    if (fAbActive) {
      if (foe.ab.stamina || foe.ab.weakArmor || foe.ab.waterCompaction && moveType === 'Water' ||
          foe.ab.justified && moveType === 'Dark' || foe.ab.thermalExchange && moveType === 'Fire' ||
          foe.ab.rattled && (moveType === 'Bug' || moveType === 'Dark' || moveType === 'Ghost')) {
        absorbOrPunish = true;
      }
      if (move.contact && (foe.ab.roughSkin || foe.ab.contactStatus || foe.ab.effectSpore || foe.ab.gooey || foe.ab.spicyspray)) {
        absorbOrPunish = true;
      }
    }
    if (move.contact && foe.itemSpec?.archetype === 'rocky-helmet') {
      absorbOrPunish = true;
    }
  }
  if (!immune && fAbActive && (foe.ab.defiant || foe.ab.competitive)) {
    if (hasTargetStatDrop(move, 'atk') || hasTargetStatDrop(move, 'spa') ||
        hasTargetStatDrop(move, 'def') || hasTargetStatDrop(move, 'spd') || hasTargetStatDrop(move, 'spe')) {
      absorbOrPunish = true;
    }
  }

  return {immune, absorbOrPunish};
}

function isStatusMoveLikelyBlockedOnFoe(
  ctx: StaticBattleContext,
  state: DynamicState,
  move: StaticMoveData,
  foe: MonSnapshot,
  oppSide: 0 | 1,
  atkAb: CompiledAbilitySpec,
  atkAbActive: boolean
): boolean {
  const fAbActive = foe.abActive && !(atkAbActive && atkAb.moldBreaker);
  if (move.specialKind === 'taunt' && (foe.poke.tauntTurns > 0 || fAbActive && (foe.ab.oblivious || foe.ab.aromaVeil))) {
    return true;
  }
  if (move.specialKind === 'encore' && (foe.poke.encoreTurns > 0 || foe.poke.lastMoveIdx < 0 || fAbActive && foe.ab.aromaVeil)) {
    return true;
  }
  const infStatus = move.statusInflict;
  if (infStatus && move.category === 'Status') {
    if (foe.poke.status !== '') return true;
    if (state.sides[oppSide].safeguardTurns > 0) return true;
    if (state.field.terrain === 'misty' && foe.grounded) return true;
    if (infStatus === 'slp' && (state.field.terrain === 'electric' && foe.grounded || fAbActive && foe.ab.sweetVeil)) {
      return true;
    }
    if (infStatus === 'brn' && (foe.types.includes('Fire') || fAbActive && foe.ab.waterBubble)) return true;
    if (infStatus === 'par') {
      if (foe.types.includes('Electric')) return true;
      const eff = typeEffectiveness(ctx, move.type, foe.types, false, move.specialKind);
      if (eff.immune) return true;
    }
    if ((infStatus === 'psn' || infStatus === 'tox') && !(atkAbActive && atkAb.corrosion)) {
      if (foe.types.includes('Poison') || foe.types.includes('Steel')) return true;
    }
    if (fAbActive && (foe.ab.statusImmune === 'all' || foe.ab.statusImmune === infStatus ||
        foe.ab.purifyingSalt || (foe.ab.leafGuard && effectiveFieldWeather(ctx, state) === 'sun'))) {
      return true;
    }
  }
  return false;
}

function computeEffectiveAccuracy(
  move: StaticMoveData,
  atkAb: CompiledAbilitySpec,
  atkAbActive: boolean,
  weather: string
): number {
  if (atkAbActive && atkAb.noGuard) return 1.0;
  if (move.accuracy === true) return 1.0;
  let rawAcc = move.accuracy;
  const sk = move.specialKind;
  if (sk === 'weather-acc-rain' && weather === 'rain') rawAcc = 100;
  else if (sk === 'weather-acc-rain' && weather === 'sun') rawAcc = 50;
  else if (sk === 'weather-acc-snow' && weather === 'snow') rawAcc = 100;
  if (atkAbActive && atkAb.compoundEyes) rawAcc *= 1.3;
  if (atkAbActive && atkAb.hustle && move.category === 'Physical') rawAcc *= 0.8;
  return clamp01(rawAcc / 100);
}

function computeEffectiveHitCount(
  move: StaticMoveData,
  atkAb: CompiledAbilitySpec,
  atkAbActive: boolean
): number {
  if (!move.multihit) return 1;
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

function estimateSingleDamagingMoveVsSnapshot(
  ctx: StaticBattleContext,
  state: DynamicState,
  atkSide: 0 | 1,
  atkIdx: number,
  atkSp: StaticPokemonData,
  atkPoke: PokemonState,
  atkAb: CompiledAbilitySpec,
  atkAbActive: boolean,
  atkHp: number,
  def: MonSnapshot,
  move: StaticMoveData,
  moveType: string,
  effPrio: number,
  acc: number,
  hitCount: number,
  isSpreadContext: boolean,
  terrain: string
): {dmgFrac: number; immune: boolean} {
  if (!def.alive || move.category === 'Status') {
    return {dmgFrac: 0, immune: false};
  }
  const sk = move.specialKind;
  const scrappy = atkAbActive && !!atkAb.scrappy;
  const typeEff = typeEffectiveness(ctx, moveType, def.types, scrappy, sk);
  const groundedFlyingOverride = moveType === 'Ground' && def.grounded && def.types.includes('Flying');
  if (typeEff.immune && !groundedFlyingOverride) {
    return {dmgFrac: 0, immune: true};
  }
  if (isDamagingMoveImmuneToTarget(state, atkAb, atkAbActive, def, move, moveType, effPrio, terrain)) {
    return {dmgFrac: 0, immune: true};
  }
  if (acc <= 0) return {dmgFrac: 0, immune: false};
  if ((sk === 'fake-out' || sk === 'flinch-only-turn1') && atkPoke.activeTurns > 0) {
    return {dmgFrac: 0, immune: false};
  }
  if (sk === 'counter' || sk === 'mirror-coat' || sk === 'metal-burst') {
    return {dmgFrac: 0, immune: false};
  }
  if (sk === 'half-hp' || sk === 'final-gambit' || sk === 'endeavor' || sk === 'ohko') {
    const rawDmg = sk === 'half-hp'
      ? Math.max(1, Math.floor(def.hp / 2))
      : sk === 'final-gambit'
        ? Math.max(1, atkHp)
        : sk === 'endeavor'
          ? Math.max(0, def.hp - atkHp)
          : def.hp;
    return {dmgFrac: clamp((rawDmg * acc) / Math.max(1, def.hp), 0, 1.5), immune: false};
  }

  const defAbActive = def.abActive && !(atkAbActive && atkAb.moldBreaker);
  const critGuaranteed =
    (move.critRatio >= 4 || (atkAbActive && !!atkAb.merciless && (def.poke.status === 'psn' || def.poke.status === 'tox'))) &&
    !(defAbActive && def.ab.battleArmor);
  const resistBerryActive =
    def.itemSpec?.archetype === 'resist-berry' &&
    def.itemSpec.affectedType === moveType &&
    (moveType === 'Normal' || typeEff.mod > 0);
  const opts: DamageRollOptions = {
    isCrit: critGuaranteed,
    isSpread: isSpreadContext,
    pinchActive: atkHp * 3 <= atkSp.maxhp,
    multiscaleActive: def.atFullHp,
    bypassProtect: false,
    resistBerryActive,
    teraShellActive: defAbActive && !!def.ab.teraShell && def.atFullHp,
  };
  const rolls = computeDamageRolls(ctx, state, atkSide, atkIdx, def.sideIdx, def.pokeIdx, move, opts);
  if (rolls.immune || rolls.rolls.length === 0) {
    return {dmgFrac: 0, immune: rolls.immune};
  }
  let sumDmg = 0;
  for (let r = 0; r < rolls.rolls.length; r++) {
    sumDmg += rolls.rolls[r] * hitCount;
  }
  const meanDmg = sumDmg / rolls.rolls.length;
  return {dmgFrac: clamp((meanDmg * acc) / Math.max(1, def.hp), 0, 1.5), immune: false};
}

function evaluateSlotAction(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  act: SlotAction,
  matchup: TeamMatchupContext
): SlotEvalResult {
  const vec = new Float32Array(SLOT_ACTION_FEATURE_DIM);
  const oppSide: 0 | 1 = sideIdx === 0 ? 1 : 0;
  const mySide = state.sides[sideIdx];
  const oppSideState = state.sides[oppSide];
  const terrain = state.field.terrain;
  const weather = effectiveFieldWeather(ctx, state);
  const foeSlots = matchup.foe.activeSlots;
  const foeBench = matchup.foe.benchMons;
  const aliveFoeCount = matchup.foe.aliveActiveCount;

  const activeMonIdx = act.slot >= 0 && act.slot < mySide.active.length ? mySide.active[act.slot] : -1;
  const activeIncThreat =
    activeMonIdx >= 0 && activeMonIdx < mySide.pokemon.length && !mySide.pokemon[activeMonIdx].fainted
      ? matchup.ownIncCombinedThreatByPokeIdx[activeMonIdx] ?? 0
      : 0;

  if (act.kind === 'pass') {
    vec[2] = 1; // isPass
    return {
      vec,
      kind: 'pass',
      mega: false,
      targetsFoe0: false,
      targetsFoe1: false,
      singleTargetFoeSlot: -1,
      targetsAllyDirectDamaging: false,
      isAllAdjacent: false,
      expDmgFracFoe0: 0,
      expDmgFracFoe1: 0,
      ohkoProbFoe0: 0,
      ohkoProbFoe1: 0,
      isProtectAny: false,
      isSpreadMove: false,
      isHelpingHand: false,
      isRedirect: false,
      isSetup: false,
      isDamagingMove: false,
      effectiveMoveType: 'Normal',
    };
  }

  if (act.kind === 'switch') {
    vec[1] = 1; // isSwitch
    const swPoke = mySide.pokemon[act.benchIndex];
    const swSp = ctx.sides[sideIdx].team[act.benchIndex];
    const swHpFrac = clamp01(expectedHp(swPoke) / Math.max(1, swSp.maxhp));
    const swSpeed = effectiveSpeed(ctx, state, sideIdx, act.benchIndex);
    const swSpeedNorm = clamp(rawEffectiveSpeed(ctx, state, sideIdx, act.benchIndex) / 300, 0, 2);
    const swTypes = activeTypes(swSp, swPoke);
    const swAb = activeAbilitySpec(swSp, swPoke);
    const swAbActive = swPoke.abilityActive && !swPoke.gastroAcid;
    const swGrounded = isGrounded(swSp, swPoke, state);
    const swMoves = activeMoves(swSp, swPoke);

    let out0 = 0;
    let out1 = 0;
    let bestOffMult = 0;
    let worstDefMult = 1;
    let maxDmgFrac = 0;

    for (let fsl = 0; fsl < foeSlots.length; fsl++) {
      const f = foeSlots[fsl];
      if (!f) continue;
      if (fsl === 0 && swSpeed > f.speed) out0 = 1;
      if (fsl === 1 && swSpeed > f.speed) out1 = 1;
      for (let mi = 0; mi < swMoves.length; mi++) {
        if ((swPoke.pp[mi] ?? 0) <= 0) continue;
        const mv = swMoves[mi];
        if (mv.category === 'Status') continue;
        const eff = typeEffectiveness(ctx, mv.type, f.types, swAbActive && !!swAb.scrappy, mv.specialKind);
        if (!eff.immune) {
          const mult = eff.mod >= 0 ? (1 << eff.mod) : 1 / (1 << -eff.mod);
          if (mult > bestOffMult) bestOffMult = mult;
          const rolls = computeDamageRolls(ctx, state, sideIdx, act.benchIndex, oppSide, f.pokeIdx, mv, {
            isCrit: false,
            isSpread: (mv.target === 'allAdjacentFoes' || mv.target === 'allAdjacent') && aliveFoeCount > 1,
            pinchActive: swPoke.hp * 3 <= swSp.maxhp,
            multiscaleActive: f.hp === f.maxhp,
            bypassProtect: false,
            resistBerryActive: false,
          });
          if (!rolls.immune && rolls.rolls.length > 0) {
            let avg = 0;
            for (let r = 0; r < rolls.rolls.length; r++) avg += rolls.rolls[r];
            avg /= rolls.rolls.length;
            maxDmgFrac = Math.max(maxDmgFrac, clamp(avg / Math.max(1, f.hp), 0, 1.5));
          }
        }
      }
      for (let ft = 0; ft < f.types.length; ft++) {
        const effIn = typeEffectiveness(ctx, f.types[ft], swTypes, f.abActive && !!f.ab.scrappy);
        const multIn = effIn.immune ? 0 : effIn.mod >= 0 ? (1 << effIn.mod) : 1 / (1 << -effIn.mod);
        if (multIn > worstDefMult) worstDefMult = multIn;
      }
    }

    // Entry hazard risk on switch-in
    let hazardDmg = 0;
    if (mySide.stealthRock) {
      const rockEff = typeEffectiveness(ctx, 'Rock', swTypes, false);
      const rockMult = rockEff.immune ? 0 : rockEff.mod >= 0 ? (1 << rockEff.mod) : 1 / (1 << -rockEff.mod);
      hazardDmg += 0.125 * rockMult;
    }
    if (swGrounded && mySide.spikes > 0) {
      hazardDmg += mySide.spikes === 1 ? 0.125 : mySide.spikes === 2 ? 1 / 6 : 0.25;
    }

    const curIdx = mySide.active[act.slot];
    const curPoke = curIdx >= 0 ? mySide.pokemon[curIdx] : null;
    const curSp = curIdx >= 0 ? ctx.sides[sideIdx].team[curIdx] : null;
    const curAb = curPoke && curSp && curPoke.abilityActive && !curPoke.gastroAcid ? activeAbilitySpec(curSp, curPoke) : null;
    const curHpFrac = curPoke && curSp && !curPoke.fainted ? clamp01(expectedHp(curPoke) / Math.max(1, curSp.maxhp)) : 0;
    const curNegative = curPoke
      ? (curPoke.boosts[0] < 0 || curPoke.boosts[2] < 0 || curPoke.perishTurns > 0 || curPoke.yawnTurns > 0 || curPoke.choiceLockedMoveIdx >= 0) ? 1 : 0
      : 0;
    const hasUtility = (
      (swAbActive && (swAb.intimidate || swAb.setsWeather || swAb.setsTerrain || swAb.hospitality || swAb.screenCleaner || swAb.curiousMedicine || swAb.download)) ||
      (curAb && (curAb.regenerator || curAb.naturalCure))
    ) ? 1 : 0;
    const isRevive = state.phase.kind === 'switch' &&
      state.phase.pendingSlots.some(ps => ps.side === sideIdx && ps.slot === act.slot && !!ps.revive);

    let o = 9; // switch-in profile offset
    vec[o++] = swHpFrac;
    vec[o++] = swSpeedNorm;
    vec[o++] = out0;
    vec[o++] = out1;
    vec[o++] = clamp01(bestOffMult / 4);
    vec[o++] = clamp01(1 - worstDefMult / 4);
    vec[o++] = clamp(maxDmgFrac, 0, 1.5);
    vec[o++] = hasUtility;
    vec[o++] = clamp01(hazardDmg * 2);
    vec[o++] = curHpFrac;
    vec[o++] = curNegative;
    vec[o++] = isRevive ? 1 : 0;

    // Bench-switch & slot-threat awareness features (offset 81..84)
    const switchInThreat = matchup.ownIncCombinedThreatByPokeIdx[act.benchIndex] ?? 0;
    vec[81] = 0; // foeBenchMinDmgFrac
    vec[82] = 0; // foeBenchHasImmunityOrAbsorb
    vec[83] = activeIncThreat; // slotIncomingThreatFrac
    vec[84] = clamp(activeIncThreat - switchInThreat, -1, 1); // swBestBenchThreatReduction

    return {
      vec,
      kind: 'switch',
      mega: false,
      targetsFoe0: false,
      targetsFoe1: false,
      singleTargetFoeSlot: -1,
      targetsAllyDirectDamaging: false,
      isAllAdjacent: false,
      expDmgFracFoe0: 0,
      expDmgFracFoe1: 0,
      ohkoProbFoe0: 0,
      ohkoProbFoe1: 0,
      isProtectAny: false,
      isSpreadMove: false,
      isHelpingHand: false,
      isRedirect: false,
      isSetup: false,
      isDamagingMove: false,
      effectiveMoveType: 'Normal',
    };
  }

  // MoveAction
  const pokeIdx = mySide.active[act.slot];
  if (pokeIdx < 0) {
    vec[2] = 1;
    return {
      vec,
      kind: 'pass',
      mega: false,
      targetsFoe0: false,
      targetsFoe1: false,
      singleTargetFoeSlot: -1,
      targetsAllyDirectDamaging: false,
      isAllAdjacent: false,
      expDmgFracFoe0: 0,
      expDmgFracFoe1: 0,
      ohkoProbFoe0: 0,
      ohkoProbFoe1: 0,
      isProtectAny: false,
      isSpreadMove: false,
      isHelpingHand: false,
      isRedirect: false,
      isSetup: false,
      isDamagingMove: false,
      effectiveMoveType: 'Normal',
    };
  }

  const sp = ctx.sides[sideIdx].team[pokeIdx];
  const basePoke = mySide.pokemon[pokeIdx];
  const useMega = !!act.mega && !!sp.megaForme && !basePoke.megaEvolved && !mySide.megaUsed;
  const evalState = useMega ? createMegaViewState(state, sideIdx, pokeIdx) : state;
  const poke = evalState.sides[sideIdx].pokemon[pokeIdx];
  const move = act.moveIndex < 0 ? ctx.struggleMove : (activeMoves(sp, poke)[act.moveIndex] ?? ctx.struggleMove);
  const sk = move.specialKind;

  const atkAb = activeAbilitySpec(sp, poke);
  const atkAbActive = poke.abilityActive && !poke.gastroAcid;
  const atkTypes = activeTypes(sp, poke);
  const atkGrounded = isGrounded(sp, poke, evalState);
  const {type: moveType} = resolveMoveType(ctx, evalState, sideIdx, pokeIdx, move);
  const myEffectiveSpeed = effectiveSpeed(ctx, evalState, sideIdx, pokeIdx);

  let effPrio = move.priority;
  if (atkAbActive && atkAb.galeWings && moveType === 'Flying' && poke.hp === sp.maxhp) effPrio += 1;
  if (atkAbActive && atkAb.prankster && move.category === 'Status') effPrio += 1;
  if (sk === 'grassy-glide' && terrain === 'grassy' && atkGrounded) effPrio += 1;

  const isSpread = move.target === 'allAdjacentFoes' || move.target === 'allAdjacent';
  const isAllAdjacent = move.target === 'allAdjacent';
  const allySlot = act.slot === 0 ? 1 : 0;
  const allyIdx = mySide.active[allySlot];
  const allyAlive = ctx.activeCount > 1 && allyIdx >= 0 && !mySide.pokemon[allyIdx].fainted;

  let targetsFoe0 = false;
  let targetsFoe1 = false;
  let targetsAlly = false;
  let targetsSelfOrField = false;
  let singleTargetFoeSlot = -1;

  if (isSpread) {
    if (foeSlots[0]) targetsFoe0 = true;
    if (foeSlots[1]) targetsFoe1 = true;
    if (isAllAdjacent && allyAlive) targetsAlly = true;
  } else if (
    move.target === 'self' ||
    move.target === 'allySide' ||
    move.target === 'foeSide' ||
    move.target === 'scripted' ||
    move.target === 'randomNormal'
  ) {
    targetsSelfOrField = true;
  } else if (act.targetSide === sideIdx) {
    if (act.targetSlot === act.slot) targetsSelfOrField = true;
    else targetsAlly = true;
  } else {
    const tSlot = act.targetSlot ?? (foeSlots[0] ? 0 : 1);
    if (tSlot === 0) targetsFoe0 = true;
    else if (tSlot === 1) targetsFoe1 = true;
    singleTargetFoeSlot = tSlot;
  }

  // Action kind & targeting (9)
  vec[0] = 1; // isMove
  vec[3] = useMega ? 1 : 0;
  vec[4] = act.moveIndex < 0 ? 1 : 0;
  vec[5] = targetsFoe0 ? 1 : 0;
  vec[6] = targetsFoe1 ? 1 : 0;
  vec[7] = targetsAlly ? 1 : 0;
  vec[8] = targetsSelfOrField ? 1 : 0;

  // Move accuracy & effective base power
  const acc = computeEffectiveAccuracy(move, atkAb, atkAbActive, weather);

  let effBp = move.basePower;
  if (sk === 'last-respects') {
    const fainted = mySide.pokemon.filter(pm => pm.fainted).length;
    effBp = 50 + 50 * fainted;
  } else if (sk === 'rage-fist') {
    effBp = 50 + 50 * Math.min(6, poke.timesAttacked);
  } else if (sk === 'stored-power') {
    let pos = 0;
    for (let b = 0; b < 7; b++) if (poke.boosts[b] > 0) pos += poke.boosts[b];
    effBp = 20 + 20 * pos;
  } else if (sk === 'hp-scaled-bp') {
    effBp = Math.max(1, Math.floor((150 * expectedHp(poke)) / Math.max(1, sp.maxhp)));
  } else if (sk === 'weather-ball' && weather !== '') {
    effBp = 100;
  } else if (sk === 'terrain-pulse' && terrain !== '' && atkGrounded) {
    effBp = 100;
  } else if (sk === 'expanding-force' && terrain === 'psychic' && atkGrounded) {
    effBp = Math.round(effBp * 1.5);
  } else if (sk === 'facade' && poke.status !== '') {
    effBp *= 2;
  } else if (sk === 'acrobatics' && !poke.itemActive) {
    effBp *= 2;
  } else if (sk === 'weight-target') {
    effBp = 80;
  }
  const hitCount = computeEffectiveHitCount(move, atkAb, atkAbActive);
  effBp *= hitCount;
  if (move.category === 'Status') effBp = 0;

  const isBypassProtect =
    sk === 'feint' ||
    (!move.protectable && move.category !== 'Status') ||
    move.protect ||
    hasAnyProtectSpecial(sk) ||
    sk === 'wide-guard' ||
    sk === 'quick-guard' ||
    (atkAbActive && !!atkAb.protectBypassContact && move.contact);

  // Move physical properties (14) — starts at offset 21
  let mo = 21;
  vec[mo++] = move.category === 'Physical' ? 1 : 0;
  vec[mo++] = move.category === 'Special' ? 1 : 0;
  vec[mo++] = move.category === 'Status' ? 1 : 0;
  vec[mo++] = clamp(effBp / 150, 0, 2);
  vec[mo++] = acc;
  vec[mo++] = clamp(effPrio / 5, -1, 1);
  vec[mo++] = effPrio > 0 ? 1 : 0;
  vec[mo++] = isSpread ? 1 : 0;
  vec[mo++] = (move.contact && !(atkAbActive && atkAb.longReach)) ? 1 : 0;
  vec[mo++] = move.sound ? 1 : 0;
  vec[mo++] = (move.slicing || move.bite || move.punch || move.pulse || move.bullet) ? 1 : 0;
  vec[mo++] = isBypassProtect ? 1 : 0;
  vec[mo++] = (act.moveIndex >= 0 && (poke.pp[act.moveIndex] ?? 0) <= 2) ? 1 : 0;
  vec[mo++] = (move.category !== 'Status' && atkTypes.includes(moveType)) ? 1 : 0;

  // Real-time engine turn expectations (18) — starts at offset 35
  const targetFoeList: MonSnapshot[] = [];
  if (targetsFoe0 && foeSlots[0]) targetFoeList.push(foeSlots[0]);
  if (targetsFoe1 && foeSlots[1]) targetFoeList.push(foeSlots[1]);

  let expDmg0 = 0;
  let expDmg1 = 0;
  let ohko0 = 0;
  let ohko1 = 0;
  let maxDmgFrac = 0;
  let seAny = 0;
  let resAny = 0;
  let blockedAll = targetFoeList.length > 0 ? 1 : 0;
  let absorbOrPunishAny = 0;
  let sashBlockedAny = 0;
  let movesBeforeAny = effPrio > 0 ? 1 : 0;
  let speedTieAny = 0;
  const outspeeds0 = foeSlots[0] && myEffectiveSpeed > foeSlots[0].speed ? 1 : 0;
  const outspeeds1 = foeSlots[1] && myEffectiveSpeed > foeSlots[1].speed ? 1 : 0;
  if (foeSlots[0] && myEffectiveSpeed === foeSlots[0].speed) speedTieAny = 1;
  if (foeSlots[1] && myEffectiveSpeed === foeSlots[1].speed) speedTieAny = 1;

  for (let ti = 0; ti < targetFoeList.length; ti++) {
    const f = targetFoeList[ti];
    if (effPrio > 0 || myEffectiveSpeed > f.speed) movesBeforeAny = 1;
    const immCheck = evaluateAbilityItemImmunity(evalState, move, moveType, atkAb, atkAbActive, f, effPrio, terrain);
    if (immCheck.absorbOrPunish) absorbOrPunishAny = 1;

    if (move.category === 'Status') {
      const statusBlocked = immCheck.immune || isStatusMoveLikelyBlockedOnFoe(ctx, evalState, move, f, oppSide, atkAb, atkAbActive);
      if (!statusBlocked) blockedAll = 0;
      continue;
    }

    if (immCheck.immune) continue;

    // Reactive / retaliation moves (damage depends on incoming hit, not static BP)
    if (sk === 'counter' || sk === 'mirror-coat' || sk === 'metal-burst') {
      const typeEff = typeEffectiveness(ctx, moveType, f.types, atkAbActive && !!atkAb.scrappy, sk);
      if (!typeEff.immune) blockedAll = 0;
      continue;
    }

    // Special non-standard damage moves
    if (sk === 'half-hp' || sk === 'final-gambit' || sk === 'endeavor' || sk === 'ohko') {
      const typeEff = typeEffectiveness(ctx, moveType, f.types, atkAbActive && !!atkAb.scrappy, sk);
      if (typeEff.immune) continue;
      blockedAll = 0;
      const rawDmg = sk === 'half-hp'
        ? Math.max(1, Math.floor(f.hp / 2))
        : sk === 'final-gambit'
          ? Math.max(1, expectedHp(poke))
          : sk === 'endeavor'
            ? Math.max(0, f.hp - expectedHp(poke))
            : f.hp;
      const dmgFrac = clamp((rawDmg * acc) / Math.max(1, f.hp), 0, 1.5);
      const blocksOhko = f.hasSashOrSturdy || f.hasDisguise || (f.hasIceFace && move.category === 'Physical');
      const koP = (rawDmg >= f.hp && !blocksOhko) ? acc : 0;
      if (rawDmg >= f.hp && blocksOhko) sashBlockedAny = 1;
      maxDmgFrac = Math.max(maxDmgFrac, dmgFrac);
      if (f.activeSlot === 0) {
        expDmg0 = dmgFrac;
        ohko0 = koP;
      } else {
        expDmg1 = dmgFrac;
        ohko1 = koP;
      }
      continue;
    }

    const defAbActive = f.abActive && !(atkAbActive && atkAb.moldBreaker);
    const critGuaranteed = (move.critRatio >= 4 || (atkAbActive && atkAb.merciless && (f.poke.status === 'psn' || f.poke.status === 'tox'))) &&
      !(defAbActive && f.ab.battleArmor);
    const resistBerryActive = f.itemSpec?.archetype === 'resist-berry' &&
      (f.itemSpec.affectedType === moveType) &&
      (moveType === 'Normal' || typeEffectiveness(ctx, moveType, f.types, atkAbActive && !!atkAb.scrappy, sk).mod > 0);
    const opts: DamageRollOptions = {
      isCrit: critGuaranteed,
      isSpread: isSpread && (aliveFoeCount > 1 || (isAllAdjacent && allyAlive)),
      pinchActive: poke.hp * 3 <= sp.maxhp,
      multiscaleActive: f.hp === f.maxhp,
      bypassProtect: false,
      resistBerryActive,
      teraShellActive: defAbActive && !!f.ab.teraShell && f.hp === f.maxhp,
    };
    const rolls = computeDamageRolls(ctx, evalState, sideIdx, pokeIdx, oppSide, f.pokeIdx, move, opts);
    if (rolls.immune || rolls.rolls.length === 0) continue;

    blockedAll = 0;
    if (rolls.typeMod > 0) seAny = 1;
    else if (rolls.typeMod < 0) resAny = 1;

    let sumDmg = 0;
    let koHits = 0;
    const foeHp = Math.max(1, f.hp);
    const blockedBySashOrDisguise =
      f.hasSashOrSturdy ||
      ((f.hasDisguise || (f.hasIceFace && move.category === 'Physical')) && hitCount <= 1);
    for (let r = 0; r < rolls.rolls.length; r++) {
      const dmg = rolls.rolls[r] * hitCount;
      sumDmg += dmg;
      if (dmg >= foeHp) {
        if (blockedBySashOrDisguise) sashBlockedAny = 1;
        else koHits++;
      }
    }
    const meanDmg = sumDmg / rolls.rolls.length;
    const dmgFrac = clamp((meanDmg * acc) / foeHp, 0, 1.5);
    const koProb = clamp01((koHits / rolls.rolls.length) * acc);
    maxDmgFrac = Math.max(maxDmgFrac, dmgFrac);
    if (f.activeSlot === 0) {
      expDmg0 = dmgFrac;
      ohko0 = koProb;
    } else {
      expDmg1 = dmgFrac;
      ohko1 = koProb;
    }
  }

  // Failure-guaranteed / redundant-cast heuristics
  let failureGuaranteed = 0;
  if (sk === 'fake-out' && poke.activeTurns > 0) failureGuaranteed = 1;
  else if (sk === 'tailwind' && mySide.tailwindTurns > 0) failureGuaranteed = 1;
  else if (sk === 'reflect' && (mySide.reflectTurns > 0 || mySide.auroraVeilTurns > 0)) failureGuaranteed = 1;
  else if (sk === 'light-screen' && (mySide.lightScreenTurns > 0 || mySide.auroraVeilTurns > 0)) failureGuaranteed = 1;
  else if (sk === 'aurora-veil' && (weather !== 'snow' || mySide.auroraVeilTurns > 0)) failureGuaranteed = 1;
  else if (sk === 'set-weather' && move.setsWeather && weather === move.setsWeather) failureGuaranteed = 1;
  else if (sk === 'set-terrain' && move.setsTerrain && terrain === move.setsTerrain) failureGuaranteed = 1;
  else if (sk === 'stealth-rock' && oppSideState.stealthRock) failureGuaranteed = 1;
  else if (sk === 'spikes' && oppSideState.spikes >= 3) failureGuaranteed = 1;
  else if (sk === 'toxic-spikes' && oppSideState.toxicSpikes >= 2) failureGuaranteed = 1;
  else if (sk === 'sticky-web' && oppSideState.stickyWeb) failureGuaranteed = 1;
  else if (sk === 'helping-hand' && !allyAlive) failureGuaranteed = 1;
  else if (sk === 'last-resort' && move.specialKind === 'last-resort') {
    const moves = activeMoves(sp, poke);
    for (let mi = 0; mi < moves.length; mi++) {
      if (mi !== act.moveIndex && (poke.usedMovesMask & (1 << mi)) === 0) {
        failureGuaranteed = 1;
        break;
      }
    }
  } else if (targetFoeList.length > 0 && blockedAll === 1) {
    failureGuaranteed = 1;
  }

  const isProtectVariant = move.protect || hasAnyProtectSpecial(sk);
  const isProtectAny = isProtectVariant || sk === 'wide-guard' || sk === 'quick-guard';
  const protectSuccessProb = (sk === 'wide-guard' || sk === 'quick-guard')
    ? 1.0
    : isProtectVariant
      ? 1 / Math.min(729, 3 ** poke.protectStreak)
      : 0;

  let eo = 35;
  vec[eo++] = expDmg0;
  vec[eo++] = expDmg1;
  vec[eo++] = maxDmgFrac;
  vec[eo++] = ohko0;
  vec[eo++] = ohko1;
  vec[eo++] = maxDmgFrac >= 0.5 ? 1 : 0;
  vec[eo++] = seAny;
  vec[eo++] = resAny;
  vec[eo++] = blockedAll;
  vec[eo++] = absorbOrPunishAny;
  vec[eo++] = sashBlockedAny;
  vec[eo++] = failureGuaranteed;
  vec[eo++] = protectSuccessProb;
  vec[eo++] = outspeeds0;
  vec[eo++] = outspeeds1;
  vec[eo++] = movesBeforeAny;
  vec[eo++] = speedTieAny;
  vec[eo++] = sk === 'sucker-punch' ? 1 : 0;

  // Generic mechanic-family flags (28) — starts at offset 53
  const hasFlinchSecondary = move.volatileStatus === 'flinch' || move.secondaries.some(s => s.volatileStatus === 'flinch');
  const mfProtect = isProtectVariant ? 1 : 0;
  const mfWideGuard = sk === 'wide-guard' ? 1 : 0;
  const mfQuickGuard = sk === 'quick-guard' ? 1 : 0;
  const mfProtectPunish = (sk === 'feint' || sk === 'two-turn-invuln' || (move.category !== 'Status' && (!move.protectable || (atkAbActive && !!atkAb.protectBypassContact && move.contact)))) ? 1 : 0;
  const mfFakeOutOrFlinchPrio = (sk === 'fake-out' || sk === 'upper-hand' || (effPrio > 0 && hasFlinchSecondary)) ? 1 : 0;
  const mfRedirect = (sk === 'redirect' || sk === 'ally-switch') ? 1 : 0;
  const mfTailwind = sk === 'tailwind' ? 1 : 0;
  const mfTrickRoom = sk === 'trick-room' ? 1 : 0;
  const mfWeatherSet = (!!move.setsWeather || sk === 'set-weather' || sk === 'chilly-reception') ? 1 : 0;
  const mfTerrainSet = (!!move.setsTerrain || sk === 'set-terrain') ? 1 : 0;
  const mfSpeedDrop = (hasTargetStatDrop(move, 'spe') || sk === 'sticky-web' || sk === 'syrup-bomb' || sk === 'quash' || move.statusInflict === 'par') ? 1 : 0;
  const mfAtkOrSpaDrop = (hasTargetStatDrop(move, 'atk') || hasTargetStatDrop(move, 'spa') || sk === 'parting-shot' || sk === 'strength-sap' || move.statusInflict === 'brn') ? 1 : 0;
  const mfTauntEncoreDisrupt = (sk === 'taunt' || sk === 'encore' || sk === 'disable' || sk === 'torment' || sk === 'imprison' || sk === 'yawn' || sk === 'throat-chop' || sk === 'attract' || sk === 'perish-song') ? 1 : 0;
  const mfPivotSwitch = move.selfSwitch ? 1 : 0;
  const mfForceSwitch = move.forceSwitch ? 1 : 0;
  const mfRecovery = hasRecoveryMechanic(move) ? 1 : 0;
  const mfSetupBoost = hasSetupBoost(move) ? 1 : 0;
  const mfScreenSet = (sk === 'reflect' || sk === 'light-screen' || sk === 'aurora-veil' || sk === 'safeguard') ? 1 : 0;
  const mfScreenBreak = (sk === 'screen-break' || sk === 'raging-bull' || sk === 'court-change' || sk === 'defog') ? 1 : 0;
  const mfItemRemove = (move.knockOff || sk === 'trick' || sk === 'steal-item' || sk === 'steal-berry' || sk === 'corrosive-gas' || sk === 'fling') ? 1 : 0;
  const mfHazardSetOrClear = (sk === 'stealth-rock' || sk === 'spikes' || sk === 'toxic-spikes' || sk === 'sticky-web' || sk === 'ceaseless-edge' || sk === 'stone-axe' || sk === 'hazard-clear-self' || sk === 'defog' || sk === 'tidy-up') ? 1 : 0;
  const mfHelpingHand = (sk === 'helping-hand' || sk === 'after-you' || sk === 'instruct') ? 1 : 0;
  const mfStatusInflict = hasStatusInflict(move) ? 1 : 0;
  const mfRecoilOrSelfDrop = (move.recoil !== null || move.recharge || sk === 'crash-recoil' || sk === 'steel-beam' || sk === 'self-ko' || sk === 'final-gambit' || hasSelfStatDrop(move)) ? 1 : 0;
  const mfDefOrSpdDrop = (hasTargetStatDrop(move, 'def') || hasTargetStatDrop(move, 'spd') || sk === 'grav-apple') ? 1 : 0;
  const mfSubstitute = (sk === 'substitute' || sk === 'shed-tail') ? 1 : 0;
  const mfFieldOrStatReset = (sk === 'haze' || sk === 'clear-smog' || sk === 'topsy-turvy' || sk === 'ice-spinner' || sk === 'steel-roller' || sk === 'gravity' || sk === 'magic-room' || sk === 'wonder-room') ? 1 : 0;
  const mfMultiHitOrFixedOrOhko = (move.multihit !== null || move.fixedDamage !== null || sk === 'ohko' || sk === 'half-hp' || sk === 'endeavor' || sk === 'counter' || sk === 'mirror-coat' || sk === 'metal-burst') ? 1 : 0;

  let mfo = 53;
  vec[mfo++] = mfProtect;
  vec[mfo++] = mfWideGuard;
  vec[mfo++] = mfQuickGuard;
  vec[mfo++] = mfProtectPunish;
  vec[mfo++] = mfFakeOutOrFlinchPrio;
  vec[mfo++] = mfRedirect;
  vec[mfo++] = mfTailwind;
  vec[mfo++] = mfTrickRoom;
  vec[mfo++] = mfWeatherSet;
  vec[mfo++] = mfTerrainSet;
  vec[mfo++] = mfSpeedDrop;
  vec[mfo++] = mfAtkOrSpaDrop;
  vec[mfo++] = mfTauntEncoreDisrupt;
  vec[mfo++] = mfPivotSwitch;
  vec[mfo++] = mfForceSwitch;
  vec[mfo++] = mfRecovery;
  vec[mfo++] = mfSetupBoost;
  vec[mfo++] = mfScreenSet;
  vec[mfo++] = mfScreenBreak;
  vec[mfo++] = mfItemRemove;
  vec[mfo++] = mfHazardSetOrClear;
  vec[mfo++] = mfHelpingHand;
  vec[mfo++] = mfStatusInflict;
  vec[mfo++] = mfRecoilOrSelfDrop;
  vec[mfo++] = mfDefOrSpdDrop;
  vec[mfo++] = mfSubstitute;
  vec[mfo++] = mfFieldOrStatReset;
  vec[mfo++] = mfMultiHitOrFixedOrOhko;

  // Bench-switch & slot-threat awareness features (4) — offset 81..84
  let foeBenchMinDmgFrac = maxDmgFrac;
  let foeBenchHasImmunityOrAbsorb = 0;
  if (move.category !== 'Status' && (targetsFoe0 || targetsFoe1) && foeBench.length > 0) {
    const atkHp = expectedHp(poke);
    const isSpreadContext = isSpread && (aliveFoeCount > 1 || (isAllAdjacent && allyAlive));
    let minBenchDmg = Infinity;
    for (let bi = 0; bi < foeBench.length; bi++) {
      const fb = foeBench[bi];
      const res = estimateSingleDamagingMoveVsSnapshot(
        ctx,
        evalState,
        sideIdx,
        pokeIdx,
        sp,
        poke,
        atkAb,
        atkAbActive,
        atkHp,
        fb,
        move,
        moveType,
        effPrio,
        acc,
        hitCount,
        isSpreadContext,
        terrain
      );
      if (res.immune) {
        foeBenchHasImmunityOrAbsorb = 1;
      }
      if (res.dmgFrac < minBenchDmg) {
        minBenchDmg = res.dmgFrac;
      }
    }
    foeBenchMinDmgFrac = Number.isFinite(minBenchDmg) ? clamp(minBenchDmg, 0, 1.5) : maxDmgFrac;
  }
  vec[mfo++] = foeBenchMinDmgFrac;
  vec[mfo++] = foeBenchHasImmunityOrAbsorb;
  vec[mfo++] = activeIncThreat;
  vec[mfo++] = 0; // swBestBenchThreatReduction (0 for moves)

  const targetsAllyDirectDamaging =
    act.targetSide === sideIdx &&
    act.targetSlot !== act.slot &&
    move.category !== 'Status' &&
    sk !== 'pollen-puff';

  return {
    vec,
    kind: 'move',
    mega: useMega,
    targetsFoe0,
    targetsFoe1,
    singleTargetFoeSlot,
    targetsAllyDirectDamaging,
    isAllAdjacent,
    expDmgFracFoe0: expDmg0,
    expDmgFracFoe1: expDmg1,
    ohkoProbFoe0: ohko0,
    ohkoProbFoe1: ohko1,
    isProtectAny,
    isSpreadMove: isSpread,
    isHelpingHand: mfHelpingHand === 1,
    isRedirect: mfRedirect === 1,
    isSetup: mfSetupBoost === 1 || mfTailwind === 1 || mfTrickRoom === 1,
    isDamagingMove: move.category !== 'Status',
    effectiveMoveType: moveType,
  };
}

function buildSideMatchupView(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  order: readonly number[]
): SideMatchupView {
  const side = state.sides[sideIdx];
  const team = ctx.sides[sideIdx].team;
  const mons: MonSnapshot[] = [];
  const byPokeIdx = new Map<number, MonSnapshot>();
  const benchMons: MonSnapshot[] = [];
  const aliveMons: MonSnapshot[] = [];

  for (let i = 0; i < order.length && i < 4; i++) {
    const pokeIdx = order[i];
    const p = side.pokemon[pokeIdx];
    const sp = team[pokeIdx];
    const rawHp = expectedHp(p);
    const alive = !p.fainted && rawHp > 0;
    const activeSlot = side.active.indexOf(pokeIdx);
    const ab = activeAbilitySpec(sp, p);
    const abActive = p.abilityActive && !p.gastroAcid;
    const itemSpec = isItemEffectActive(state, sp, p) ? activeItemSpec(ctx, sp, p) : null;
    const atFullHp = !p.hpDist && p.hp === sp.maxhp;
    const hasSashAtFullHp = atFullHp && itemSpec?.archetype === 'focus-sash';
    const hasSturdyAtFullHp = atFullHp && abActive && !!ab.sturdy;
    const hasDisguise = abActive && !!ab.disguise && !p.disguiseBusted;
    const hasIceFace = abActive && !!ab.iceFace && !p.formeId;
    const snap: MonSnapshot = {
      sideIdx,
      pokeIdx,
      orderIdx: i,
      activeSlot,
      hp: Math.max(1, rawHp),
      maxhp: Math.max(1, sp.maxhp),
      alive,
      speed: alive ? effectiveSpeed(ctx, state, sideIdx, pokeIdx) : 0,
      types: activeTypes(sp, p),
      grounded: isGrounded(sp, p, state),
      ab,
      abActive,
      itemSpec,
      moves: activeMoves(sp, p),
      atFullHp,
      hasSashAtFullHp,
      hasSturdyAtFullHp,
      hasSashOrSturdy: hasSashAtFullHp || hasSturdyAtFullHp,
      hasDisguise,
      hasIceFace,
      poke: p,
      sp,
    };
    mons.push(snap);
    byPokeIdx.set(pokeIdx, snap);
    if (alive) {
      aliveMons.push(snap);
      if (activeSlot < 0) benchMons.push(snap);
    }
  }

  const activeSlots: Array<MonSnapshot | null> = [];
  let aliveActiveCount = 0;
  for (let sl = 0; sl < ctx.activeCount; sl++) {
    const idx = side.active[sl];
    const snap = idx >= 0 ? byPokeIdx.get(idx) ?? null : null;
    if (snap && snap.alive) {
      activeSlots.push(snap);
      aliveActiveCount++;
    } else {
      activeSlots.push(null);
    }
  }

  return {mons, activeSlots, benchMons, aliveMons, aliveActiveCount, byPokeIdx};
}

function computePairMaxAndPriorityDamage(
  ctx: StaticBattleContext,
  state: DynamicState,
  atk: MonSnapshot,
  def: MonSnapshot,
  aliveDefActiveCount: number,
  aliveAtkPartner: boolean,
  weather: string,
  terrain: string
): {maxDmg: number; maxPrioDmg: number} {
  if (!atk.alive || !def.alive) return {maxDmg: 0, maxPrioDmg: 0};
  const p = atk.poke;
  const moves = atk.moves;
  let maxDmg = 0;
  let maxPrioDmg = 0;

  for (let mi = 0; mi < moves.length; mi++) {
    if ((p.pp[mi] ?? 0) <= 0) continue;
    if (p.choiceLockedMoveIdx >= 0 && p.choiceLockedMoveIdx !== mi) continue;
    if (p.encoreTurns > 0 && p.encoreMoveIdx >= 0 && p.encoreMoveIdx !== mi) continue;
    if (p.disabledTurns > 0 && p.disabledMoveIdx === mi) continue;

    const mv = moves[mi];
    if (mv.category === 'Status') continue;

    const {type: moveType} = resolveMoveType(ctx, state, atk.sideIdx, atk.pokeIdx, mv);
    let effPrio = mv.priority;
    if (atk.abActive && atk.ab.galeWings && moveType === 'Flying' && expectedHp(p) >= atk.maxhp) {
      effPrio += 1;
    }
    if (mv.specialKind === 'grassy-glide' && terrain === 'grassy' && atk.grounded) {
      effPrio += 1;
    }

    const isSpreadMove = mv.target === 'allAdjacentFoes' || mv.target === 'allAdjacent';
    const isSpreadContext = isSpreadMove && (aliveDefActiveCount > 1 || (mv.target === 'allAdjacent' && aliveAtkPartner));
    const acc = computeEffectiveAccuracy(mv, atk.ab, atk.abActive, weather);
    const hitCount = computeEffectiveHitCount(mv, atk.ab, atk.abActive);
    const {dmgFrac} = estimateSingleDamagingMoveVsSnapshot(
      ctx,
      state,
      atk.sideIdx,
      atk.pokeIdx,
      atk.sp,
      p,
      atk.ab,
      atk.abActive,
      expectedHp(p),
      def,
      mv,
      moveType,
      effPrio,
      acc,
      hitCount,
      isSpreadContext,
      terrain
    );
    if (dmgFrac > maxDmg) maxDmg = dmgFrac;
    if (effPrio > 0 && dmgFrac > maxPrioDmg) maxPrioDmg = dmgFrac;
  }

  return {maxDmg, maxPrioDmg};
}

function encodeMonMatchupFeatures(
  out: Float32Array,
  offset: number,
  mon: MonSnapshot,
  oppView: SideMatchupView,
  offDmgMat: Float64Array,
  incDmgMat: Float64Array,
  incPrioMat: Float64Array
): number {
  let o = offset;
  if (!mon.alive) {
    // Already zero-initialized in Float32Array
    return 0;
  }

  const mIdx = mon.orderIdx;
  const opp0 = oppView.activeSlots[0] ?? null;
  const opp1 = oppView.activeSlots[1] ?? null;
  const offDmg0 = opp0 ? offDmgMat[mIdx * 4 + opp0.orderIdx] : 0;
  const offDmg1 = opp1 ? offDmgMat[mIdx * 4 + opp1.orderIdx] : 0;

  const moldBreaker = mon.abActive && !!mon.ab.moldBreaker;
  const capFor = (t: MonSnapshot | null): number => {
    if (!t) return 1;
    const blocked = t.hasSashAtFullHp || (!moldBreaker && (t.hasSturdyAtFullHp || t.hasDisguise));
    return blocked ? 0.85 : 1;
  };
  const ohkoThreat = Math.max(
    opp0 ? Math.min(capFor(opp0), clamp01(offDmg0)) : 0,
    opp1 ? Math.min(capFor(opp1), clamp01(offDmg1)) : 0
  );

  const incDmg0 = opp0 ? incDmgMat[opp0.orderIdx * 4 + mIdx] : 0;
  const incDmg1 = opp1 ? incDmgMat[opp1.orderIdx * 4 + mIdx] : 0;
  const incCombined = clamp(incDmg0 + incDmg1, 0, 2.0) / 2.0;
  const incPrio = Math.max(
    opp0 ? incPrioMat[opp0.orderIdx * 4 + mIdx] : 0,
    opp1 ? incPrioMat[opp1.orderIdx * 4 + mIdx] : 0
  );

  let outspedActive = 0;
  let activeCount = 0;
  for (let sl = 0; sl < oppView.activeSlots.length; sl++) {
    const opp = oppView.activeSlots[sl];
    if (!opp) continue;
    activeCount++;
    if (mon.speed > opp.speed) outspedActive++;
  }
  const outspeedsOppActiveFrac = activeCount > 0 ? outspedActive / activeCount : 0;

  let offBenchMax = 0;
  let offBenchSum = 0;
  let incBenchMax = 0;
  const benchLen = oppView.benchMons.length;
  for (let bi = 0; bi < benchLen; bi++) {
    const ob = oppView.benchMons[bi];
    const od = offDmgMat[mIdx * 4 + ob.orderIdx];
    const id = incDmgMat[ob.orderIdx * 4 + mIdx];
    if (od > offBenchMax) offBenchMax = od;
    offBenchSum += od;
    if (id > incBenchMax) incBenchMax = id;
  }
  const offBenchMean = benchLen > 0 ? offBenchSum / benchLen : 0;

  let outspedTeam = 0;
  const aliveLen = oppView.aliveMons.length;
  for (let ai = 0; ai < aliveLen; ai++) {
    if (mon.speed > oppView.aliveMons[ai].speed) outspedTeam++;
  }
  const outspeedsOppTeamFrac = aliveLen > 0 ? outspedTeam / aliveLen : 0;

  out[o++] = offDmg0;
  out[o++] = offDmg1;
  out[o++] = ohkoThreat;
  out[o++] = incDmg0;
  out[o++] = incDmg1;
  out[o++] = incCombined;
  out[o++] = incPrio;
  out[o++] = outspeedsOppActiveFrac;
  out[o++] = offBenchMax;
  out[o++] = offBenchMean;
  out[o++] = incBenchMax;
  out[o++] = outspeedsOppTeamFrac;

  return incCombined;
}

function buildTeamMatchupContext(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  oppSide: 0 | 1,
  ownOrder: readonly number[],
  foeOrder: readonly number[]
): TeamMatchupContext {
  const own = buildSideMatchupView(ctx, state, sideIdx, ownOrder);
  const foe = buildSideMatchupView(ctx, state, oppSide, foeOrder);
  const ownToFoeDmg = new Float64Array(16);
  const ownToFoePrio = new Float64Array(16);
  const foeToOwnDmg = new Float64Array(16);
  const foeToOwnPrio = new Float64Array(16);
  const weather = effectiveFieldWeather(ctx, state);
  const terrain = state.field.terrain;
  const ownPartnerAlive = own.aliveActiveCount > 1;
  const foePartnerAlive = foe.aliveActiveCount > 1;

  for (let i = 0; i < own.mons.length; i++) {
    const om = own.mons[i];
    for (let j = 0; j < foe.mons.length; j++) {
      const fm = foe.mons[j];
      const o2f = computePairMaxAndPriorityDamage(
        ctx, state, om, fm, foe.aliveActiveCount, ownPartnerAlive, weather, terrain
      );
      ownToFoeDmg[i * 4 + j] = o2f.maxDmg;
      ownToFoePrio[i * 4 + j] = o2f.maxPrioDmg;

      const f2o = computePairMaxAndPriorityDamage(
        ctx, state, fm, om, own.aliveActiveCount, foePartnerAlive, weather, terrain
      );
      foeToOwnDmg[j * 4 + i] = f2o.maxDmg;
      foeToOwnPrio[j * 4 + i] = f2o.maxPrioDmg;
    }
  }

  return {
    own,
    foe,
    ownToFoeDmg,
    ownToFoePrio,
    foeToOwnDmg,
    foeToOwnPrio,
    ownIncCombinedThreatByPokeIdx: new Float64Array(state.sides[sideIdx].pokemon.length),
  };
}

function isAllyVulnerableToSpread(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  allySlot: number,
  moveType: string,
  allyProtecting: boolean
): boolean {
  if (allyProtecting) return false;
  const allyIdx = state.sides[sideIdx].active[allySlot];
  if (allyIdx < 0) return false;
  const allyPoke = state.sides[sideIdx].pokemon[allyIdx];
  if (allyPoke.fainted || expectedHp(allyPoke) <= 0) return false;
  const allySp = ctx.sides[sideIdx].team[allyIdx];
  const allyAb = activeAbilitySpec(allySp, allyPoke);
  const allyAbActive = allyPoke.abilityActive && !allyPoke.gastroAcid;
  if (allyAbActive) {
    if (allyAb.telepathy) return false;
    if (allyAb.immuneType === moveType) return false;
    if (moveType === 'Ground' && allyAb.eelevate) return false;
    if (moveType === 'Fire' && allyAb.flashFire) return false;
    if (moveType === 'Water' && allyAb.drySkin) return false;
  }
  const allyTypes = activeTypes(allySp, allyPoke);
  const eff = typeEffectiveness(ctx, moveType, allyTypes, false);
  return !eff.immune;
}

function slotActionCacheKey(act: SlotAction): string {
  if (act.kind === 'pass') return `P:${act.slot}`;
  if (act.kind === 'switch') return `S:${act.slot}:${act.benchIndex}`;
  return `M:${act.slot}:${act.moveIndex}:${act.targetSide ?? -1}:${act.targetSlot ?? -1}:${act.mega ? 1 : 0}`;
}

/**
 * Extract shared, deterministic, zero-ID entity + joint-action Float32Array tensors
 * directly from the compact engine's (StaticBattleContext, DynamicState, sideIdx, legalActions).
 */
export function extractBattleFeatures(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  legalActions: readonly SideAction[]
): ExtractedFeatures {
  const oppSide: 0 | 1 = sideIdx === 0 ? 1 : 0;
  const entities = new Float32Array(ENTITY_COUNT * ENTITY_FEATURE_DIM);

  const ownOrder = orderedTeamIndices(state, sideIdx);
  const foeOrder = orderedTeamIndices(state, oppSide);
  const matchup = buildTeamMatchupContext(ctx, state, sideIdx, oppSide, ownOrder, foeOrder);

  // Tokens 0..3: Own side Pokemon (active slots first, then bench)
  for (let i = 0; i < matchup.own.mons.length; i++) {
    const mon = matchup.own.mons[i];
    const off = i * ENTITY_FEATURE_DIM;
    encodePokemonToken(entities, off, ctx, state, sideIdx, mon.pokeIdx, mon.activeSlot);
    entities[off + 1] = 1; // isOwn
    entities[off + 2] = 0; // isFoe
    const incCombined = encodeMonMatchupFeatures(
      entities,
      off + MATCHUP_OFFSET,
      mon,
      matchup.foe,
      matchup.ownToFoeDmg,
      matchup.foeToOwnDmg,
      matchup.foeToOwnPrio
    );
    matchup.ownIncCombinedThreatByPokeIdx[mon.pokeIdx] = incCombined;
  }

  // Tokens 4..7: Opponent side Pokemon (active slots first, then bench)
  for (let i = 0; i < matchup.foe.mons.length; i++) {
    const mon = matchup.foe.mons[i];
    const off = (4 + i) * ENTITY_FEATURE_DIM;
    encodePokemonToken(entities, off, ctx, state, oppSide, mon.pokeIdx, mon.activeSlot);
    entities[off + 1] = 0; // isOwn
    entities[off + 2] = 1; // isFoe
    encodeMonMatchupFeatures(
      entities,
      off + MATCHUP_OFFSET,
      mon,
      matchup.own,
      matchup.foeToOwnDmg,
      matchup.ownToFoeDmg,
      matchup.ownToFoePrio
    );
  }

  // Token 8: Global field token
  encodeFieldToken(entities, 8 * ENTITY_FEATURE_DIM, ctx, state, sideIdx);

  const actionCount = legalActions.length;
  const actions = new Float32Array(actionCount * ACTION_FEATURE_DIM);
  if (actionCount === 0) {
    return {
      schemaVersion: FEATURE_SCHEMA_VERSION,
      entityCount: ENTITY_COUNT,
      entityFeatureDim: ENTITY_FEATURE_DIM,
      actionFeatureDim: ACTION_FEATURE_DIM,
      actionCount: 0,
      entities,
      actions,
    };
  }

  const aliveFoeCount = matchup.foe.aliveActiveCount;
  const slotEvalCache = new Map<string, SlotEvalResult>();
  const getSlotEval = (act: SlotAction): SlotEvalResult => {
    const k = slotActionCacheKey(act);
    let cached = slotEvalCache.get(k);
    if (!cached) {
      cached = evaluateSlotAction(ctx, state, sideIdx, act, matchup);
      slotEvalCache.set(k, cached);
    }
    return cached;
  };

  const emptyPass: SlotAction = {kind: 'pass', slot: 1};

  for (let i = 0; i < actionCount; i++) {
    const sa = legalActions[i];
    const a0 = sa[0] ?? {kind: 'pass', slot: 0};
    const a1 = sa[1] ?? emptyPass;
    const e0 = getSlotEval(a0);
    const e1 = getSlotEval(a1);

    const base = i * ACTION_FEATURE_DIM;
    actions.set(e0.vec, base);
    actions.set(e1.vec, base + SLOT_ACTION_FEATURE_DIM);

    // Joint slot-synergy features (13)
    let j = base + 2 * SLOT_ACTION_FEATURE_DIM;
    const sameSingleFoe =
      ctx.activeCount > 1 &&
      e0.singleTargetFoeSlot >= 0 &&
      e0.singleTargetFoeSlot === e1.singleTargetFoeSlot;
    const comb0 = clamp((e0.expDmgFracFoe0 + e1.expDmgFracFoe0) / 2, 0, 1.5);
    const comb1 = clamp((e0.expDmgFracFoe1 + e1.expDmgFracFoe1) / 2, 0, 1.5);
    const sumTargetDmg = e0.singleTargetFoeSlot === 0
      ? e0.expDmgFracFoe0 + e1.expDmgFracFoe0
      : e0.singleTargetFoeSlot === 1
        ? e0.expDmgFracFoe1 + e1.expDmgFracFoe1
        : 0;
    const singleOhkoAlready = e0.singleTargetFoeSlot === 0
      ? (e0.ohkoProbFoe0 >= 0.95 || e1.ohkoProbFoe0 >= 0.95)
      : e0.singleTargetFoeSlot === 1
        ? (e0.ohkoProbFoe1 >= 0.95 || e1.ohkoProbFoe1 >= 0.95)
        : false;
    const cov0 = 1 - (1 - e0.ohkoProbFoe0) * (1 - e1.ohkoProbFoe0);
    const cov1 = 1 - (1 - e0.ohkoProbFoe1) * (1 - e1.ohkoProbFoe1);
    const spreadPlusProtect =
      (e0.isSpreadMove && e1.isProtectAny) || (e1.isSpreadMove && e0.isProtectAny) ? 1 : 0;
    const directFriendlyFire =
      e0.targetsAllyDirectDamaging || e1.targetsAllyDirectDamaging ? 1 : 0;
    const spreadHitsAlly =
      ctx.activeCount > 1 && (
        (e0.isAllAdjacent && e0.isDamagingMove && isAllyVulnerableToSpread(ctx, state, sideIdx, 1, e0.effectiveMoveType, e1.isProtectAny)) ||
        (e1.isAllAdjacent && e1.isDamagingMove && isAllyVulnerableToSpread(ctx, state, sideIdx, 0, e1.effectiveMoveType, e0.isProtectAny))
      ) ? 1 : 0;
    const dualSwitch = e0.kind === 'switch' && e1.kind === 'switch' ? 1 : 0;
    const dualProtect = e0.isProtectAny && e1.isProtectAny ? 1 : 0;
    const supportSynergy =
      (e0.isHelpingHand && e1.isDamagingMove) ||
      (e1.isHelpingHand && e0.isDamagingMove) ||
      (e0.isRedirect && (e1.isSetup || e1.isDamagingMove)) ||
      (e1.isRedirect && (e0.isSetup || e0.isDamagingMove))
        ? 1
        : 0;
    const megaUsed = e0.mega || e1.mega ? 1 : 0;

    actions[j++] = sameSingleFoe ? 1 : 0;
    actions[j++] = comb0;
    actions[j++] = comb1;
    actions[j++] = sameSingleFoe && sumTargetDmg >= 0.98 ? 1 : 0;
    actions[j++] = sameSingleFoe && aliveFoeCount > 1 && singleOhkoAlready ? 1 : 0;
    actions[j++] = aliveFoeCount > 1 ? clamp01(cov0 * cov1) : clamp01(Math.max(cov0, cov1));
    actions[j++] = spreadPlusProtect;
    actions[j++] = directFriendlyFire;
    actions[j++] = spreadHitsAlly;
    actions[j++] = dualSwitch;
    actions[j++] = dualProtect;
    actions[j++] = supportSynergy;
    actions[j++] = megaUsed;
  }

  return {
    schemaVersion: FEATURE_SCHEMA_VERSION,
    entityCount: ENTITY_COUNT,
    entityFeatureDim: ENTITY_FEATURE_DIM,
    actionFeatureDim: ACTION_FEATURE_DIM,
    actionCount,
    entities,
    actions,
  };
}
