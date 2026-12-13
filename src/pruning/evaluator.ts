import * as fs from 'node:fs';
import * as path from 'node:path';
import {performance} from 'node:perf_hooks';
import {Teams, toID, type PokemonSet} from '@pkmn/sim';
import {BoundedSolver} from '../bounded-solver';
import {
  activeMoves,
  canRunInEngine,
  cloneState,
  compileContextFromBattle,
  createChampionsModBattle,
  createDoublesActionScorer,
  legalSideActions,
  stateFromBattle,
  type DynamicState,
  type EngineActionEntry,
  type SideAction,
  type SlotAction,
  type StaticBattleContext,
  type StatusId,
} from '../engine';
import {extractBattleFeatures} from './features';
import {
  createPruningBackend,
  rerankWithSlotDiversity,
  type PruningBackend,
} from './inference';
import {
  computeActionSignalMatrix,
  rankActionsMultiViewUnion,
  type MultiViewRankOptions,
  type SignalMatrixOptions,
} from './signals';

export type ActionCategory = 'Protect' | 'Switch' | 'SpeedControl/Support' | 'Attack';

export const DEFAULT_K_VALUES = [5, 8, 12, 16, 24] as const;

const PROTECT_SPECIAL_KINDS = new Set([
  'protect',
  'spiky-shield',
  'kings-shield',
  'baneful-bunker',
  'wide-guard',
  'quick-guard',
  'endure',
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
]);

const PIVOT_MOVE_IDS = new Set([
  'uturn',
  'voltswitch',
  'flipturn',
  'partingshot',
  'batonpass',
  'chillyreception',
  'shedtail',
]);

export interface ActionScorerBaseline {
  readonly name: string;
  lastInferenceMs?: number;
  rank(
    ctx: StaticBattleContext,
    state: DynamicState,
    sideIdx: 0 | 1,
    legalActions: readonly SideAction[]
  ): SideAction[];
}

export interface LatencySummary {
  msPerState: number;
  p50Ms: number;
  p95Ms: number;
}

export interface ReplayTurnSample {
  replayId: string;
  turn: number;
  sideIdx: 0 | 1;
  ctx: StaticBattleContext;
  state: DynamicState;
  legalActions: SideAction[];
  humanAction: SideAction;
  humanActionKey: string;
  category: ActionCategory;
  completeRoster: boolean;
}

export interface ReplayEndgameCase {
  id: string;
  shortId: string;
  targetTurn: number;
  finalTurn: number;
  rem: number;
  shape: string;
  battle: ReturnType<typeof createChampionsModBattle>;
}

export interface CategoryRecallRow {
  count: number;
  recallAtK: Record<number, number>;
}

export interface ReplayBaselineStats {
  name: string;
  samples: number;
  totalMs: number;
  msPerState: number;
  p50Ms: number;
  p95Ms: number;
  inferenceStats?: LatencySummary;
  overallRecallAtK: Record<number, number>;
  byCategory: Record<ActionCategory, CategoryRecallRow>;
}

export interface EndgameSideGroundTruth {
  caseId: string;
  shape: string;
  sideIdx: 0 | 1;
  ctx: StaticBattleContext;
  state: DynamicState;
  legalActions: SideAction[];
  actionKeys: string[];
  eqWeights: number[];
  eqSupportIndices: number[];
  oracleBrIndices: number[];
  evMid: number[];
}

export interface EndgameBaselineStats {
  name: string;
  sideStates: number;
  nonDegenerateSideStates: number;
  nonTrivialSideStates: number;
  totalMs: number;
  msPerState: number;
  p50Ms: number;
  p95Ms: number;
  inferenceStats?: LatencySummary;
  eqSetRecallAtK: Record<number, number>;
  eqWeightRecallAtK: Record<number, number>;
  oracleBrRecallAtK: Record<number, number>;
  falseSafeRateAtK: Record<number, number>;
  nonDegenerateEqSetRecallAtK: Record<number, number>;
  nonDegenerateEqWeightRecallAtK: Record<number, number>;
  nonDegenerateOracleBrRecallAtK: Record<number, number>;
  nonDegenerateFalseSafeRateAtK: Record<number, number>;
  nonTrivialEqWeightRecallAtK: Record<number, number>;
  nonTrivialOracleBrRecallAtK: Record<number, number>;
  nonTrivialFalseSafeRateAtK: Record<number, number>;
}

export interface Phase1GoNoGoCheck {
  label: string;
  passed: boolean;
  proxyValue: number;
  heuristicValue: number;
  detail: string;
}

export interface Phase1EvalReport {
  replaysScanned: number;
  replaysSupported: number;
  replayTurnSamples: number;
  endgameCasesChecked: number;
  endgameConverged: number;
  endgameSideStates: number;
  kValues: number[];
  brTolerance: number;
  replayResults: ReplayBaselineStats[];
  endgameResults: EndgameBaselineStats[];
  goNoGoChecks: Phase1GoNoGoCheck[];
  allPassed: boolean;
}

export function sideActionKey(sa: readonly SlotAction[]): string {
  return sa
    .map(a => {
      if (a.kind === 'pass') return `${a.slot}:P`;
      if (a.kind === 'switch') return `${a.slot}:S:${a.benchIndex}`;
      return `${a.slot}:M:${a.moveIndex}:${a.mega ? 1 : 0}:${a.targetSide ?? ''}:${a.targetSlot ?? ''}`;
    })
    .join('|');
}

export function categorizeSideAction(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  sa: readonly SlotAction[]
): ActionCategory {
  let hasProtect = false;
  let hasSwitch = false;
  let hasSpeedOrSupport = false;

  for (const act of sa) {
    if (act.kind === 'switch') {
      hasSwitch = true;
      continue;
    }
    if (act.kind !== 'move' || act.moveIndex < 0) continue;
    const pokeIdx = state.sides[sideIdx].active[act.slot];
    if (pokeIdx < 0) continue;
    const sp = ctx.sides[sideIdx].team[pokeIdx];
    const p = state.sides[sideIdx].pokemon[pokeIdx];
    const move = activeMoves(sp, p)[act.moveIndex];
    if (!move) continue;
    if (PROTECT_SPECIAL_KINDS.has(move.specialKind)) {
      hasProtect = true;
    } else if (
      move.category === 'Status' ||
      SPEED_CTRL_SUPPORT_SPECIAL_KINDS.has(move.specialKind) ||
      (move.targetBoosts?.spe ?? 0) < 0 ||
      (move.targetBoosts?.atk ?? 0) < 0 ||
      (move.targetBoosts?.spa ?? 0) < 0 ||
      move.secondaries.some(sec =>
        (sec.boosts?.spe ?? 0) < 0 ||
        (sec.boosts?.atk ?? 0) < 0 ||
        (sec.boosts?.spa ?? 0) < 0
      )
    ) {
      hasSpeedOrSupport = true;
    }
  }

  if (hasProtect) return 'Protect';
  if (hasSwitch) return 'Switch';
  if (hasSpeedOrSupport) return 'SpeedControl/Support';
  return 'Attack';
}

export function createHeuristicBaseline(): ActionScorerBaseline {
  return {
    name: 'HeuristicBaseline',
    rank(ctx, state, sideIdx, legalActions) {
      if (legalActions.length <= 1) return legalActions.slice();
      if (state.phase.kind !== 'turn') return legalActions.slice();
      const scorer = createDoublesActionScorer(ctx, state, sideIdx);
      const decorated = legalActions.map((sa, idx) => ({sa, idx, score: scorer(sa)}));
      decorated.sort((a, b) => a.score - b.score || a.idx - b.idx);
      return decorated.map(d => d.sa);
    },
  };
}

export function createProxySignalMultiViewBaseline(
  options: SignalMatrixOptions & MultiViewRankOptions & {name?: string} = {}
): ActionScorerBaseline {
  const label = options.name ?? `ProxySignalMultiView(h=${options.horizon ?? 1})`;
  return {
    name: label,
    rank(ctx, state, sideIdx, legalActions) {
      if (legalActions.length <= 1) return legalActions.slice();
      const sig = computeActionSignalMatrix(ctx, state, sideIdx, legalActions, options);
      const ranked = rankActionsMultiViewUnion(sig, legalActions, options);
      return ranked.map(r => r.action);
    },
  };
}

export function createNeuralDfpMultiViewBaseline(
  model: PruningBackend,
  options: MultiViewRankOptions & {name?: string} = {}
): ActionScorerBaseline {
  if (!model.hasSignalHead) {
    throw new Error('Cannot create NeuralDFP(MultiView) baseline: model has hasSignalHead=false');
  }
  const baseline: ActionScorerBaseline = {
    name: options.name ?? 'NeuralDFP(MultiView)',
    rank(ctx, state, sideIdx, legalActions) {
      if (legalActions.length <= 1) {
        baseline.lastInferenceMs = 0;
        return legalActions.slice();
      }
      const features = extractBattleFeatures(ctx, state, sideIdx, legalActions);
      const t0 = performance.now();
      const {signals} = model.predictSignalsAndScores(features);
      baseline.lastInferenceMs = performance.now() - t0;
      const ranked = rankActionsMultiViewUnion(signals, legalActions, options);
      return ranked.map(r => r.action);
    },
  };
  return baseline;
}

export function createNeuralDfpLearnedHeadBaseline(
  model: PruningBackend,
  options: {name?: string; slotCap?: number; topWindow?: number} = {}
): ActionScorerBaseline {
  if (!model.hasPruneHead) {
    throw new Error('Cannot create NeuralDFP(LearnedHead) baseline: model has hasPruneHead=false');
  }
  const slotCap = options.slotCap;
  const topWindow = options.topWindow;
  const baseline: ActionScorerBaseline = {
    name: options.name ?? 'NeuralDFP(LearnedHead)',
    rank(ctx, state, sideIdx, legalActions) {
      if (legalActions.length <= 1) {
        baseline.lastInferenceMs = 0;
        return legalActions.slice();
      }
      const features = extractBattleFeatures(ctx, state, sideIdx, legalActions);
      const t0 = performance.now();
      const {pruneScores} = model.predictSignalsAndScores(features);
      baseline.lastInferenceMs = performance.now() - t0;
      if (!pruneScores) {
        throw new Error('Model returned null pruneScores despite hasPruneHead=true');
      }
      const indices = new Array<number>(legalActions.length);
      for (let i = 0; i < legalActions.length; i++) indices[i] = i;
      indices.sort((a, b) => (pruneScores[b] - pruneScores[a]) || (a - b));
      const ranked = indices.map(i => legalActions[i]);
      if (slotCap !== undefined && slotCap > 0) {
        return rerankWithSlotDiversity(ranked, {maxPerSlot: slotCap, topWindow});
      }
      return ranked;
    },
  };
  return baseline;
}

export function createRandomBaseline(baseSeed = 0x13579bdf): ActionScorerBaseline {
  return {
    name: 'RandomBaseline',
    rank(_ctx, state, sideIdx, legalActions) {
      if (legalActions.length <= 1) return legalActions.slice();
      // Deterministic Fisher-Yates shuffle seeded by state active/hp + side
      let h = (baseSeed ^ (sideIdx * 0x9e3779b9)) >>> 0;
      for (const s of [0, 1] as const) {
        for (const p of state.sides[s].pokemon) {
          h = Math.imul(h ^ (p.hp + 17), 0x85ebca6b) >>> 0;
        }
      }
      const arr = legalActions.slice();
      for (let i = arr.length - 1; i > 0; i--) {
        h = (h + 0x9e3779b9) >>> 0;
        let z = Math.imul(h ^ (h >>> 16), 0x85ebca6b) >>> 0;
        z = Math.imul(z ^ (z >>> 13), 0xc2b2ae35) >>> 0;
        const j = ((z ^ (z >>> 16)) >>> 0) % (i + 1);
        const tmp = arr[i];
        arr[i] = arr[j];
        arr[j] = tmp;
      }
      return arr;
    },
  };
}

function speciesBase(details: string): string {
  return details.split(',')[0].trim();
}

function parseHpFraction(hpStr: string | undefined): {pct: number; status: StatusId | 'fnt' | ''} {
  if (!hpStr) return {pct: 100, status: ''};
  const parts = hpStr.trim().split(/\s+/);
  const rawStatus = (parts[1] || '') as StatusId | 'fnt' | '';
  if (parts[0] === '0' || parts[0].startsWith('0/')) return {pct: 0, status: 'fnt'};
  const m = parts[0].match(/^(\d+)\/(\d+)[gyr]?$/);
  if (!m || Number(m[2]) <= 0) return {pct: 100, status: rawStatus};
  return {pct: (Number(m[1]) / Number(m[2])) * 100, status: rawStatus};
}

function findSetBySpecies(team: PokemonSet[], speciesName: string): PokemonSet | null {
  const id = toID(speciesName);
  const exact = team.find(s => toID(s.species) === id);
  if (exact) return exact;
  return team.find(s => id.startsWith(toID(s.species)) || toID(s.species).startsWith(id)) || null;
}

function parseSlotToken(token: string | undefined): {sideKey: 'p1' | 'p2'; sideIdx: 0 | 1; slot: number} | null {
  if (!token) return null;
  const m = token.match(/^(p1|p2)([ab]):/);
  if (!m) return null;
  const sideKey = m[1] as 'p1' | 'p2';
  return {sideKey, sideIdx: sideKey === 'p1' ? 0 : 1, slot: m[2] === 'a' ? 0 : 1};
}

function toBattleTeamSets(sets: PokemonSet[]): Partial<PokemonSet>[] {
  return sets.map(s => ({
    name: s.name || s.species,
    species: s.species,
    item: s.item || '',
    ability: s.ability || '',
    moves: (s.moves || []).slice(0, 4),
    nature: s.nature || 'Serious',
    evs: {hp: 0, atk: 0, def: 0, spa: 0, spd: 0, spe: 0},
    ivs: {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31},
    level: s.level || 50,
  }));
}

/**
 * Reconstruct valid turn-start DynamicStates and observed human SideActions
 * from a Champions VGC Bo3 OTS replay log.
 */
export function extractReplayTurnStates(replayPath: string): ReplayTurnSample[] {
  const raw = JSON.parse(fs.readFileSync(replayPath, 'utf8'));
  const replayId = (raw.id || path.basename(replayPath, '.json')).split('-').pop() || path.basename(replayPath, '.json');
  const lines = String(raw.log || '').split('\n');

  const showteams: {p1: PokemonSet[]; p2: PokemonSet[]} = {p1: [], p2: []};
  for (const line of lines) {
    if (line.startsWith('|showteam|p1|')) {
      showteams.p1 = Teams.unpack(line.slice('|showteam|p1|'.length)) || [];
    } else if (line.startsWith('|showteam|p2|')) {
      showteams.p2 = Teams.unpack(line.slice('|showteam|p2|'.length)) || [];
    }
  }
  if (!showteams.p1.length || !showteams.p2.length) return [];

  // Pre-scan revealed brought Pokemon in order of first switch-in
  const brought: {p1: PokemonSet[]; p2: PokemonSet[]} = {p1: [], p2: []};
  const broughtKeys: {p1: Set<string>; p2: Set<string>} = {p1: new Set(), p2: new Set()};
  for (const line of lines) {
    if (!line.startsWith('|')) continue;
    const parts = line.split('|');
    if (parts[1] === 'switch' || parts[1] === 'drag') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) continue;
      const set = findSetBySpecies(showteams[pos.sideKey], speciesBase(parts[3] || ''));
      if (!set) continue;
      const key = toID(set.species);
      if (!broughtKeys[pos.sideKey].has(key) && brought[pos.sideKey].length < 4) {
        broughtKeys[pos.sideKey].add(key);
        brought[pos.sideKey].push(set);
      }
    }
  }

  const completeRoster = brought.p1.length === 4 && brought.p2.length === 4;
  for (const sk of ['p1', 'p2'] as const) {
    for (const s of showteams[sk]) {
      if (brought[sk].length >= 4) break;
      const key = toID(s.species);
      if (!broughtKeys[sk].has(key)) {
        broughtKeys[sk].add(key);
        brought[sk].push(s);
      }
    }
  }
  if (brought.p1.length < 2 || brought.p2.length < 2) return [];

  const battle = createChampionsModBattle(
    toBattleTeamSets(brought.p1),
    toBattleTeamSets(brought.p2),
    {doubles: true}
  );
  if (!canRunInEngine(battle).supported) return [];

  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);

  const speciesIndexBySide = {
    p1: new Map<string, number>(),
    p2: new Map<string, number>(),
  };
  for (const [sk, sideIdx] of [['p1', 0], ['p2', 1]] as const) {
    brought[sk].forEach((set, idx) => {
      speciesIndexBySide[sk].set(toID(set.species), idx);
    });
  }

  const findPokeIdx = (sideKey: 'p1' | 'p2', speciesName: string): number => {
    const set = findSetBySpecies(brought[sideKey], speciesName);
    if (!set) return -1;
    return speciesIndexBySide[sideKey].get(toID(set.species)) ?? -1;
  };

  // Partition log into setup (pre-turn 1) + turns 1..N
  interface TurnChunk {
    turn: number;
    lines: string[];
  }
  const setupLines: string[] = [];
  const chunks: TurnChunk[] = [];
  let curChunk: TurnChunk | null = null;
  for (const line of lines) {
    if (!line.startsWith('|')) continue;
    const parts = line.split('|');
    if (parts[1] === 'turn') {
      curChunk = {turn: Number(parts[2]), lines: []};
      chunks.push(curChunk);
    } else if (curChunk) {
      curChunk.lines.push(line);
    } else {
      setupLines.push(line);
    }
  }

  const applyEventLine = (line: string) => {
    const parts = line.split('|');
    const cmd = parts[1];
    if (cmd === 'switch' || cmd === 'drag') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) return;
      const pokeIdx = findPokeIdx(pos.sideKey, speciesBase(parts[3] || ''));
      if (pokeIdx < 0) return;
      const side = state.sides[pos.sideIdx];
      side.active[pos.slot] = pokeIdx;
      const p = side.pokemon[pokeIdx];
      const sp = ctx.sides[pos.sideIdx].team[pokeIdx];
      const hp = parseHpFraction(parts[4]);
      p.hp = hp.pct <= 0 ? 0 : Math.max(1, Math.min(sp.maxhp, Math.round((sp.maxhp * hp.pct) / 100)));
      p.fainted = hp.status === 'fnt' || p.hp <= 0;
      p.status = p.fainted || hp.status === 'fnt' ? '' : (hp.status as StatusId);
      p.boosts = [0, 0, 0, 0, 0, 0, 0];
      p.protectStreak = 0;
      p.activeTurns = 0;
      p.choiceLockedMoveIdx = -1;
      p.encoreMoveIdx = -1;
      p.encoreTurns = 0;
      p.tauntTurns = 0;
      p.confusionTurns = 0;
      p.flinched = false;
      p.switchedInThisTurn = true;
    } else if (cmd === '-damage' || cmd === '-heal' || cmd === '-sethp') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) return;
      const pokeIdx = state.sides[pos.sideIdx].active[pos.slot];
      if (pokeIdx < 0) return;
      const p = state.sides[pos.sideIdx].pokemon[pokeIdx];
      const sp = ctx.sides[pos.sideIdx].team[pokeIdx];
      const hp = parseHpFraction(parts[3]);
      p.hp = hp.pct <= 0 ? 0 : Math.max(1, Math.min(sp.maxhp, Math.round((sp.maxhp * hp.pct) / 100)));
      if (hp.status === 'fnt' || p.hp <= 0) {
        p.fainted = true;
        p.hp = 0;
        p.status = '';
      } else if (hp.status) {
        p.status = hp.status as StatusId;
      }
    } else if (cmd === 'faint') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) return;
      const pokeIdx = state.sides[pos.sideIdx].active[pos.slot];
      if (pokeIdx < 0) return;
      const p = state.sides[pos.sideIdx].pokemon[pokeIdx];
      p.hp = 0;
      p.fainted = true;
      p.status = '';
    } else if (cmd === '-status') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) return;
      const pokeIdx = state.sides[pos.sideIdx].active[pos.slot];
      if (pokeIdx < 0) return;
      const p = state.sides[pos.sideIdx].pokemon[pokeIdx];
      const st = (parts[3] || '') as StatusId;
      p.status = st;
      if (st === 'slp') p.statusTurns = 2;
    } else if (cmd === '-curestatus') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) return;
      const pokeIdx = state.sides[pos.sideIdx].active[pos.slot];
      if (pokeIdx < 0) return;
      state.sides[pos.sideIdx].pokemon[pokeIdx].status = '';
      state.sides[pos.sideIdx].pokemon[pokeIdx].statusTurns = 0;
    } else if (cmd === '-boost' || cmd === '-unboost' || cmd === '-setboost') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) return;
      const pokeIdx = state.sides[pos.sideIdx].active[pos.slot];
      if (pokeIdx < 0) return;
      const p = state.sides[pos.sideIdx].pokemon[pokeIdx];
      const statMap: Record<string, number> = {atk: 0, def: 1, spa: 2, spd: 3, spe: 4, acc: 5, eva: 6};
      const bi = statMap[parts[3] || ''];
      if (bi === undefined) return;
      const amt = Number(parts[4] || 0);
      if (cmd === '-setboost') p.boosts[bi] = Math.max(-6, Math.min(6, amt));
      else {
        const delta = cmd === '-boost' ? amt : -amt;
        p.boosts[bi] = Math.max(-6, Math.min(6, p.boosts[bi] + delta));
      }
    } else if (cmd === '-clearallboost') {
      for (const s of [0, 1] as const) {
        for (const idx of state.sides[s].active) {
          if (idx >= 0) state.sides[s].pokemon[idx].boosts = [0, 0, 0, 0, 0, 0, 0];
        }
      }
    } else if (cmd === '-clearboost') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) return;
      const pokeIdx = state.sides[pos.sideIdx].active[pos.slot];
      if (pokeIdx >= 0) state.sides[pos.sideIdx].pokemon[pokeIdx].boosts = [0, 0, 0, 0, 0, 0, 0];
    } else if (cmd === '-clearnegativeboost') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) return;
      const pokeIdx = state.sides[pos.sideIdx].active[pos.slot];
      if (pokeIdx >= 0) {
        const b = state.sides[pos.sideIdx].pokemon[pokeIdx].boosts;
        for (let k = 0; k < 7; k++) if (b[k] < 0) b[k] = 0;
      }
    } else if (cmd === '-enditem') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) return;
      const pokeIdx = state.sides[pos.sideIdx].active[pos.slot];
      if (pokeIdx >= 0) {
        const p = state.sides[pos.sideIdx].pokemon[pokeIdx];
        p.itemActive = false;
        p.itemOverride = '';
      }
    } else if (cmd === '-mega') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) return;
      const pokeIdx = state.sides[pos.sideIdx].active[pos.slot];
      if (pokeIdx >= 0) {
        state.sides[pos.sideIdx].megaUsed = true;
        state.sides[pos.sideIdx].pokemon[pokeIdx].megaEvolved = true;
        state.sides[pos.sideIdx].pokemon[pokeIdx].types = null;
      }
    } else if (cmd === '-start') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) return;
      const pokeIdx = state.sides[pos.sideIdx].active[pos.slot];
      if (pokeIdx < 0) return;
      const p = state.sides[pos.sideIdx].pokemon[pokeIdx];
      const eff = toID((parts[3] || '').replace(/^move:\s*/i, ''));
      if (eff === 'encore') {
        p.encoreTurns = 3;
        if (p.lastMoveIdx >= 0) p.encoreMoveIdx = p.lastMoveIdx;
      } else if (eff === 'taunt') {
        p.tauntTurns = 3;
      } else if (eff === 'confusion') {
        p.confusionTurns = 3;
      }
    } else if (cmd === '-end') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) return;
      const pokeIdx = state.sides[pos.sideIdx].active[pos.slot];
      if (pokeIdx < 0) return;
      const p = state.sides[pos.sideIdx].pokemon[pokeIdx];
      const eff = toID((parts[3] || '').replace(/^move:\s*/i, ''));
      if (eff === 'encore') {
        p.encoreMoveIdx = -1;
        p.encoreTurns = 0;
      } else if (eff === 'taunt') {
        p.tauntTurns = 0;
      } else if (eff === 'confusion') {
        p.confusionTurns = 0;
      }
    } else if (cmd === '-weather') {
      const w = parts[2] || '';
      if (w === 'none') {
        state.field.weather = '';
        state.field.weatherTurns = 0;
      } else if (!parts.includes('[upkeep]')) {
        const wid = toID(w);
        if (wid === 'sunnyday' || wid === 'sun') state.field.weather = 'sun';
        else if (wid === 'raindance' || wid === 'rain') state.field.weather = 'rain';
        else if (wid === 'sandstorm' || wid === 'sand') state.field.weather = 'sand';
        else if (wid === 'snow' || wid === 'snowscape' || wid === 'hail') state.field.weather = 'snow';
        state.field.weatherTurns = 5;
      }
    } else if (cmd === '-fieldstart') {
      const eff = toID((parts[2] || '').replace(/^move:\s*/i, ''));
      if (eff === 'electricterrain') { state.field.terrain = 'electric'; state.field.terrainTurns = 5; }
      else if (eff === 'grassyterrain') { state.field.terrain = 'grassy'; state.field.terrainTurns = 5; }
      else if (eff === 'mistyterrain') { state.field.terrain = 'misty'; state.field.terrainTurns = 5; }
      else if (eff === 'psychicterrain') { state.field.terrain = 'psychic'; state.field.terrainTurns = 5; }
      else if (eff === 'trickroom') { state.field.trickRoomTurns = 5; }
    } else if (cmd === '-fieldend') {
      const eff = toID((parts[2] || '').replace(/^move:\s*/i, ''));
      if (eff.endsWith('terrain')) { state.field.terrain = ''; state.field.terrainTurns = 0; }
      else if (eff === 'trickroom') { state.field.trickRoomTurns = 0; }
    } else if (cmd === '-sidestart') {
      const sk = (parts[2] || '').slice(0, 2);
      const sIdx: 0 | 1 | null = sk === 'p1' ? 0 : sk === 'p2' ? 1 : null;
      if (sIdx === null) return;
      const eff = toID((parts[3] || '').replace(/^move:\s*/i, ''));
      const side = state.sides[sIdx];
      if (eff === 'tailwind') side.tailwindTurns = 4;
      else if (eff === 'reflect') side.reflectTurns = 5;
      else if (eff === 'lightscreen') side.lightScreenTurns = 5;
      else if (eff === 'auroraveil') side.auroraVeilTurns = 5;
      else if (eff === 'stealthrock') side.stealthRock = true;
      else if (eff === 'spikes') side.spikes = Math.min(3, side.spikes + 1);
    } else if (cmd === '-sideend') {
      const sk = (parts[2] || '').slice(0, 2);
      const sIdx: 0 | 1 | null = sk === 'p1' ? 0 : sk === 'p2' ? 1 : null;
      if (sIdx === null) return;
      const eff = toID((parts[3] || '').replace(/^move:\s*/i, ''));
      const side = state.sides[sIdx];
      if (eff === 'tailwind') side.tailwindTurns = 0;
      else if (eff === 'reflect') side.reflectTurns = 0;
      else if (eff === 'lightscreen') side.lightScreenTurns = 0;
      else if (eff === 'auroraveil') side.auroraVeilTurns = 0;
      else if (eff === 'stealthrock') side.stealthRock = false;
      else if (eff === 'spikes') side.spikes = 0;
    } else if (cmd === 'upkeep') {
      if (state.field.weatherTurns > 0 && --state.field.weatherTurns === 0) state.field.weather = '';
      if (state.field.terrainTurns > 0 && --state.field.terrainTurns === 0) state.field.terrain = '';
      if (state.field.trickRoomTurns > 0) state.field.trickRoomTurns--;
      for (const s of [0, 1] as const) {
        const side = state.sides[s];
        if (side.tailwindTurns > 0) side.tailwindTurns--;
        if (side.reflectTurns > 0) side.reflectTurns--;
        if (side.lightScreenTurns > 0) side.lightScreenTurns--;
        if (side.auroraVeilTurns > 0) side.auroraVeilTurns--;
        for (const idx of side.active) {
          if (idx < 0) continue;
          const p = side.pokemon[idx];
          if (!p.fainted) p.activeTurns++;
          if (p.encoreTurns > 0 && --p.encoreTurns === 0) p.encoreMoveIdx = -1;
          if (p.tauntTurns > 0) p.tauntTurns--;
        }
      }
    }
  };

  for (const line of setupLines) {
    applyEventLine(line);
  }

  const samples: ReplayTurnSample[] = [];

  for (const chunk of chunks) {
    // Reset transient flags at turn start
    for (const s of [0, 1] as const) {
      for (const idx of state.sides[s].active) {
        if (idx >= 0) state.sides[s].pokemon[idx].switchedInThisTurn = false;
      }
    }
    const turnStartState = cloneState(state);

    // Track observed start-of-turn choices before upkeep
    const slotChoices: [Map<number, SlotAction>, Map<number, SlotAction>] = [new Map(), new Map()];
    const slotBlocked = [new Set<number>(), new Set<number>()];
    const slotMoved = [new Set<number>(), new Set<number>()];
    const slotFainted = [new Set<number>(), new Set<number>()];
    const slotMega = [new Set<number>(), new Set<number>()];
    const usedProtect = [new Set<number>(), new Set<number>()];
    const protectFailed = [new Set<number>(), new Set<number>()];
    let redirectHappened = false;

    let beforeUpkeep = true;
    for (const line of chunk.lines) {
      const parts = line.split('|');
      const cmd = parts[1];
      if (cmd === 'upkeep') {
        beforeUpkeep = false;
        applyEventLine(line);
        continue;
      }

      if (beforeUpkeep) {
        if (cmd === '-mega') {
          const pos = parseSlotToken(parts[2]);
          if (pos) slotMega[pos.sideIdx].add(pos.slot);
        } else if (cmd === 'faint') {
          const pos = parseSlotToken(parts[2]);
          if (pos) slotFainted[pos.sideIdx].add(pos.slot);
        } else if (cmd === 'cant') {
          const pos = parseSlotToken(parts[2]);
          if (pos) slotBlocked[pos.sideIdx].add(pos.slot);
        } else if (cmd === '-singleturn') {
          const pos = parseSlotToken(parts[2]);
          const eff = toID((parts[3] || '').replace(/^move:\s*/i, ''));
          if (pos && (eff === 'followme' || eff === 'ragepowder')) redirectHappened = true;
        } else if (cmd === '-fail') {
          const pos = parseSlotToken(parts[2]);
          if (pos && usedProtect[pos.sideIdx].has(pos.slot)) protectFailed[pos.sideIdx].add(pos.slot);
        } else if (cmd === 'switch') {
          const pos = parseSlotToken(parts[2]);
          if (pos && !slotMoved[pos.sideIdx].has(pos.slot) && !slotFainted[pos.sideIdx].has(pos.slot) && !slotChoices[pos.sideIdx].has(pos.slot)) {
            const benchIdx = findPokeIdx(pos.sideKey, speciesBase(parts[3] || ''));
            if (benchIdx >= 0) {
              slotChoices[pos.sideIdx].set(pos.slot, {kind: 'switch', slot: pos.slot, benchIndex: benchIdx});
            }
          }
        } else if (cmd === 'move') {
          const pos = parseSlotToken(parts[2]);
          if (pos && !slotChoices[pos.sideIdx].has(pos.slot)) {
            const pokeIdx = turnStartState.sides[pos.sideIdx].active[pos.slot];
            if (pokeIdx >= 0) {
              const sp = ctx.sides[pos.sideIdx].team[pokeIdx];
              const p = turnStartState.sides[pos.sideIdx].pokemon[pokeIdx];
              const moves = activeMoves(sp, p);
              const moveId = toID(parts[3] || '');
              const moveIndex = moveId === 'struggle' ? -1 : moves.findIndex(m => m.id === moveId);
              if (moveIndex >= 0 || moveId === 'struggle') {
                const move = moveIndex >= 0 ? moves[moveIndex] : ctx.struggleMove;
                if (PROTECT_SPECIAL_KINDS.has(move.specialKind)) {
                  usedProtect[pos.sideIdx].add(pos.slot);
                }
                const mega = slotMega[pos.sideIdx].has(pos.slot) ? true : undefined;
                let act: SlotAction;
                if (
                  move.target === 'self' ||
                  move.target === 'allAdjacentFoes' ||
                  move.target === 'allAdjacent' ||
                  move.target === 'foeSide' ||
                  move.target === 'allySide' ||
                  move.target === 'randomNormal' ||
                  move.target === 'scripted'
                ) {
                  act = {kind: 'move', slot: pos.slot, moveIndex, mega};
                } else {
                  const tPos = parseSlotToken(parts[4]);
                  if (tPos) {
                    act = {
                      kind: 'move',
                      slot: pos.slot,
                      moveIndex,
                      mega,
                      targetSide: tPos.sideIdx,
                      targetSlot: tPos.slot,
                    };
                  } else {
                    const oppIdx: 0 | 1 = pos.sideIdx === 0 ? 1 : 0;
                    const defTargetSlot = move.target === 'adjacentAlly'
                      ? (pos.slot === 0 ? 1 : 0)
                      : move.target === 'adjacentAllyOrSelf'
                        ? pos.slot
                        : (turnStartState.sides[oppIdx].active[0] >= 0 && !turnStartState.sides[oppIdx].pokemon[turnStartState.sides[oppIdx].active[0]].fainted ? 0 : 1);
                    const defTargetSide = (move.target === 'adjacentAlly' || move.target === 'adjacentAllyOrSelf') ? pos.sideIdx : oppIdx;
                    act = {
                      kind: 'move',
                      slot: pos.slot,
                      moveIndex,
                      mega,
                      targetSide: defTargetSide,
                      targetSlot: defTargetSlot,
                    };
                  }
                }
                slotChoices[pos.sideIdx].set(pos.slot, act);
                slotMoved[pos.sideIdx].add(pos.slot);
                if (PIVOT_MOVE_IDS.has(moveId)) slotMoved[pos.sideIdx].add(pos.slot);
              }
            }
          }
        }
      }

      // Track PP and choice lock on move execution
      if (cmd === 'move') {
        const pos = parseSlotToken(parts[2]);
        if (pos) {
          const pokeIdx = state.sides[pos.sideIdx].active[pos.slot];
          if (pokeIdx >= 0) {
            const p = state.sides[pos.sideIdx].pokemon[pokeIdx];
            const sp = ctx.sides[pos.sideIdx].team[pokeIdx];
            const moves = activeMoves(sp, p);
            const moveId = toID(parts[3] || '');
            const mi = moves.findIndex(m => m.id === moveId);
            if (mi >= 0) {
              p.pp[mi] = Math.max(0, p.pp[mi] - 1);
              p.lastMoveIdx = mi;
              p.lastMoveId = moveId;
              const it = sp.itemSpec.archetype;
              if (p.itemActive && (it === 'choice-band' || it === 'choice-specs' || it === 'choice-scarf')) {
                p.choiceLockedMoveIdx = mi;
              }
            }
          }
        }
      }

      applyEventLine(line);
    }

    // Update protectStreak for active mons that stayed in
    for (const s of [0, 1] as const) {
      for (let sl = 0; sl < 2; sl++) {
        const idx = state.sides[s].active[sl];
        if (idx < 0) continue;
        const p = state.sides[s].pokemon[idx];
        if (p.fainted) continue;
        if (usedProtect[s].has(sl) && !protectFailed[s].has(sl)) {
          p.protectStreak = Math.min(6, p.protectStreak + 1);
        } else if (!p.switchedInThisTurn) {
          p.protectStreak = 0;
        }
      }
    }

    // Extract clean samples for each side where both slots' choices are observed & legal
    for (const sideIdx of [0, 1] as const) {
      const legal = legalSideActions(ctx, turnStartState, sideIdx);
      if (legal.length <= 1) continue;

      const built: SlotAction[] = [];
      let valid = true;
      for (let sl = 0; sl < 2; sl++) {
        const idx = turnStartState.sides[sideIdx].active[sl];
        const isAlive = idx >= 0 && !turnStartState.sides[sideIdx].pokemon[idx].fainted && !turnStartState.sides[sideIdx].pokemon[idx].commanding;
        if (!isAlive) {
          built.push({kind: 'pass', slot: sl});
          continue;
        }
        if (slotBlocked[sideIdx].has(sl)) {
          valid = false;
          break;
        }
        const obs = slotChoices[sideIdx].get(sl);
        if (!obs) {
          valid = false;
          break;
        }
        built.push(obs);
      }
      if (!valid) continue;

      const legalMap = new Map<string, SideAction>();
      for (const la of legal) legalMap.set(sideActionKey(la), la);

      let key = sideActionKey(built);
      let matched = legalMap.get(key);
      // If Follow Me / Rage Powder redirected a single-target move, skip ambiguous target unless uniquely resolved
      if (!matched && redirectHappened) {
        continue;
      }
      if (!matched) continue;

      samples.push({
        replayId,
        turn: chunk.turn,
        sideIdx,
        ctx,
        state: turnStartState,
        legalActions: legal,
        humanAction: matched,
        humanActionKey: key,
        category: categorizeSideAction(ctx, turnStartState, sideIdx, matched),
        completeRoster,
      });
    }
  }

  return samples;
}

/**
 * Extract an endgame Battle at `finalTurn - (rem - 1)` from a replay, aligned with
 * `scripts/vgc-endgame-bench.mjs`.
 */
export function extractReplayEndgameState(
  replayPath: string,
  rem = 2,
  includeForfeit = false
): ReplayEndgameCase | null {
  const raw = JSON.parse(fs.readFileSync(replayPath, 'utf8'));
  const lines = String(raw.log || '').split('\n');
  if (!includeForfeit && lines.some(l => l.startsWith('|-message|') && l.includes('forfeited'))) {
    return null;
  }

  let finalTurn = 0;
  for (const line of lines) {
    if (line.startsWith('|turn|')) {
      const t = Number(line.split('|')[2]);
      if (t > finalTurn) finalTurn = t;
    }
  }
  const targetTurn = finalTurn - (rem - 1);
  if (targetTurn < 1) return null;

  const showteams: {p1: PokemonSet[]; p2: PokemonSet[]} = {p1: [], p2: []};
  for (const line of lines) {
    if (line.startsWith('|showteam|p1|')) {
      showteams.p1 = Teams.unpack(line.slice('|showteam|p1|'.length)) || [];
    } else if (line.startsWith('|showteam|p2|')) {
      showteams.p2 = Teams.unpack(line.slice('|showteam|p2|'.length)) || [];
    }
  }
  if (!showteams.p1.length || !showteams.p2.length) return null;

  interface MonTrack {
    set: PokemonSet;
    speciesKey: string;
    pct: number;
    fainted: boolean;
    status: string;
    boosts: Record<string, number>;
    itemConsumed: boolean;
    megaEvolved: boolean;
    ppUsed: Map<string, number>;
  }

  const sides = {
    p1: {
      revealed: new Map<string, MonTrack>(),
      active: [null as string | null, null as string | null],
      megaUsed: false,
      tailwindTurns: 0,
      reflectTurns: 0,
      lightScreenTurns: 0,
      auroraVeilTurns: 0,
      stealthRock: false,
      spikes: 0,
    },
    p2: {
      revealed: new Map<string, MonTrack>(),
      active: [null as string | null, null as string | null],
      megaUsed: false,
      tailwindTurns: 0,
      reflectTurns: 0,
      lightScreenTurns: 0,
      auroraVeilTurns: 0,
      stealthRock: false,
      spikes: 0,
    },
  };
  const field = {
    weather: '',
    weatherTurns: 0,
    terrain: '',
    terrainTurns: 0,
    trickRoomTurns: 0,
  };

  const ensureMon = (sideKey: 'p1' | 'p2', speciesName: string) => {
    const set = findSetBySpecies(showteams[sideKey], speciesName);
    if (!set) return null;
    const key = toID(set.species);
    let mon = sides[sideKey].revealed.get(key);
    if (!mon) {
      mon = {
        set,
        speciesKey: key,
        pct: 100,
        fainted: false,
        status: '',
        boosts: {atk: 0, def: 0, spa: 0, spd: 0, spe: 0, acc: 0, eva: 0},
        itemConsumed: false,
        megaEvolved: false,
        ppUsed: new Map(),
      };
      sides[sideKey].revealed.set(key, mon);
    }
    return mon;
  };

  const getActiveMon = (token: string | undefined) => {
    const pos = parseSlotToken(token);
    if (!pos) return null;
    const key = sides[pos.sideKey].active[pos.slot];
    return key ? sides[pos.sideKey].revealed.get(key) || null : null;
  };

  for (const line of lines) {
    if (!line.startsWith('|')) continue;
    const parts = line.split('|');
    const cmd = parts[1];

    if (cmd === 'turn') {
      if (Number(parts[2]) >= targetTurn) break;
      continue;
    }
    if (cmd === 'upkeep') {
      if (field.weatherTurns > 0 && --field.weatherTurns === 0) field.weather = '';
      if (field.terrainTurns > 0 && --field.terrainTurns === 0) field.terrain = '';
      if (field.trickRoomTurns > 0) field.trickRoomTurns--;
      for (const sk of ['p1', 'p2'] as const) {
        const s = sides[sk];
        if (s.tailwindTurns > 0) s.tailwindTurns--;
        if (s.reflectTurns > 0) s.reflectTurns--;
        if (s.lightScreenTurns > 0) s.lightScreenTurns--;
        if (s.auroraVeilTurns > 0) s.auroraVeilTurns--;
      }
      continue;
    }

    if (cmd === 'switch' || cmd === 'drag') {
      const pos = parseSlotToken(parts[2]);
      if (!pos) continue;
      const mon = ensureMon(pos.sideKey, speciesBase(parts[3] || ''));
      if (!mon) continue;
      mon.boosts = {atk: 0, def: 0, spa: 0, spd: 0, spe: 0, acc: 0, eva: 0};
      const hp = parseHpFraction(parts[4]);
      mon.pct = hp.pct;
      if (hp.status === 'fnt') mon.fainted = true;
      else mon.status = hp.status;
      sides[pos.sideKey].active[pos.slot] = mon.speciesKey;
    } else if (cmd === '-damage' || cmd === '-heal' || cmd === '-sethp') {
      const mon = getActiveMon(parts[2]);
      if (!mon) continue;
      const hp = parseHpFraction(parts[3]);
      mon.pct = hp.pct;
      if (hp.status === 'fnt') mon.fainted = true;
      else if (hp.status) mon.status = hp.status;
    } else if (cmd === 'faint') {
      const mon = getActiveMon(parts[2]);
      if (!mon) continue;
      mon.pct = 0;
      mon.fainted = true;
      mon.status = 'fnt';
    } else if (cmd === '-status') {
      const mon = getActiveMon(parts[2]);
      if (mon) mon.status = parts[3] || '';
    } else if (cmd === '-curestatus') {
      const mon = getActiveMon(parts[2]);
      if (mon) mon.status = '';
    } else if (cmd === '-boost' || cmd === '-unboost') {
      const mon = getActiveMon(parts[2]);
      const stat = parts[3] || '';
      const amt = Number(parts[4] || 0);
      if (mon && stat in mon.boosts) {
        const delta = cmd === '-boost' ? amt : -amt;
        mon.boosts[stat] = Math.max(-6, Math.min(6, mon.boosts[stat] + delta));
      }
    } else if (cmd === '-setboost') {
      const mon = getActiveMon(parts[2]);
      const stat = parts[3] || '';
      const amt = Number(parts[4] || 0);
      if (mon && stat in mon.boosts) mon.boosts[stat] = Math.max(-6, Math.min(6, amt));
    } else if (cmd === '-clearallboost') {
      for (const sk of ['p1', 'p2'] as const) {
        for (const k of sides[sk].active) {
          const m = k ? sides[sk].revealed.get(k) : null;
          if (m) m.boosts = {atk: 0, def: 0, spa: 0, spd: 0, spe: 0, acc: 0, eva: 0};
        }
      }
    } else if (cmd === '-clearboost') {
      const mon = getActiveMon(parts[2]);
      if (mon) mon.boosts = {atk: 0, def: 0, spa: 0, spd: 0, spe: 0, acc: 0, eva: 0};
    } else if (cmd === '-clearnegativeboost') {
      const mon = getActiveMon(parts[2]);
      if (mon) {
        for (const k of Object.keys(mon.boosts)) {
          if (mon.boosts[k] < 0) mon.boosts[k] = 0;
        }
      }
    } else if (cmd === '-enditem') {
      const mon = getActiveMon(parts[2]);
      if (mon) mon.itemConsumed = true;
    } else if (cmd === '-mega') {
      const pos = parseSlotToken(parts[2]);
      const mon = getActiveMon(parts[2]);
      if (pos && mon) {
        sides[pos.sideKey].megaUsed = true;
        mon.megaEvolved = true;
      }
    } else if (cmd === 'move') {
      const mon = getActiveMon(parts[2]);
      const moveId = toID(parts[3] || '');
      if (mon && moveId) mon.ppUsed.set(moveId, (mon.ppUsed.get(moveId) || 0) + 1);
    } else if (cmd === '-weather') {
      const w = parts[2] || '';
      if (w === 'none') {
        field.weather = '';
        field.weatherTurns = 0;
      } else if (!parts.includes('[upkeep]')) {
        field.weather = toID(w);
        field.weatherTurns = 5;
      }
    } else if (cmd === '-fieldstart') {
      const id = toID((parts[2] || '').replace(/^move:\s*/i, ''));
      if (id.endsWith('terrain')) { field.terrain = id; field.terrainTurns = 5; }
      else if (id === 'trickroom') { field.trickRoomTurns = 5; }
    } else if (cmd === '-fieldend') {
      const id = toID((parts[2] || '').replace(/^move:\s*/i, ''));
      if (id === field.terrain) { field.terrain = ''; field.terrainTurns = 0; }
      else if (id === 'trickroom') { field.trickRoomTurns = 0; }
    } else if (cmd === '-sidestart') {
      const sk = (parts[2] || '').slice(0, 2);
      const eff = toID((parts[3] || '').replace(/^move:\s*/i, ''));
      if (sk === 'p1' || sk === 'p2') {
        if (eff === 'tailwind') sides[sk].tailwindTurns = 4;
        else if (eff === 'reflect') sides[sk].reflectTurns = 5;
        else if (eff === 'lightscreen') sides[sk].lightScreenTurns = 5;
        else if (eff === 'auroraveil') sides[sk].auroraVeilTurns = 5;
        else if (eff === 'stealthrock') sides[sk].stealthRock = true;
        else if (eff === 'spikes') sides[sk].spikes = Math.min(3, sides[sk].spikes + 1);
      }
    } else if (cmd === '-sideend') {
      const sk = (parts[2] || '').slice(0, 2);
      const eff = toID((parts[3] || '').replace(/^move:\s*/i, ''));
      if (sk === 'p1' || sk === 'p2') {
        if (eff === 'tailwind') sides[sk].tailwindTurns = 0;
        else if (eff === 'reflect') sides[sk].reflectTurns = 0;
        else if (eff === 'lightscreen') sides[sk].lightScreenTurns = 0;
        else if (eff === 'auroraveil') sides[sk].auroraVeilTurns = 0;
        else if (eff === 'stealthrock') sides[sk].stealthRock = false;
        else if (eff === 'spikes') sides[sk].spikes = 0;
      }
    }
  }

  const buildSideRoster = (sk: 'p1' | 'p2') => {
    const s = sides[sk];
    const faintedCount = [...s.revealed.values()].filter(m => m.fainted).length;
    const aliveExpected = 4 - faintedCount;
    const revealedAlive = [...s.revealed.values()].filter(m => !m.fainted);
    if (revealedAlive.length < aliveExpected) return null;
    if (aliveExpected < 1 || aliveExpected > 3) return null;

    const ordered: MonTrack[] = [];
    const used = new Set<string>();
    for (let sl = 0; sl < 2; sl++) {
      const k = s.active[sl];
      if (k && s.revealed.has(k) && !s.revealed.get(k)!.fainted) {
        ordered.push(s.revealed.get(k)!);
        used.add(k);
      }
    }
    for (const m of revealedAlive) {
      if (!used.has(m.speciesKey)) ordered.push(m);
    }
    return ordered;
  };

  const r1 = buildSideRoster('p1');
  const r2 = buildSideRoster('p2');
  if (!r1 || !r2) return null;

  const makeTeam = (roster: MonTrack[], sk: 'p1' | 'p2') => {
    const sets = roster.map(m => ({
      name: m.set.name || m.set.species,
      species: m.set.species,
      item: m.itemConsumed ? '' : (m.set.item || ''),
      ability: m.set.ability || '',
      moves: (m.set.moves || []).slice(0, 4),
      nature: m.set.nature || 'Serious',
      evs: {hp: 0, atk: 0, def: 0, spa: 0, spd: 0, spe: 0},
      ivs: {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31},
      level: m.set.level || 50,
    }));
    if (sets.length === 1) {
      const faintedMon = [...sides[sk].revealed.values()].find(m => m.fainted) || {set: showteams[sk][0]};
      sets.push({
        name: faintedMon.set.name || faintedMon.set.species,
        species: faintedMon.set.species,
        item: '',
        ability: faintedMon.set.ability || '',
        moves: (faintedMon.set.moves || []).slice(0, 4),
        nature: faintedMon.set.nature || 'Serious',
        evs: {hp: 0, atk: 0, def: 0, spa: 0, spd: 0, spe: 0},
        ivs: {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31},
        level: faintedMon.set.level || 50,
      });
    }
    return sets;
  };

  const battle = createChampionsModBattle(makeTeam(r1, 'p1'), makeTeam(r2, 'p2'), {doubles: true});

  const applyRoster = (side: any, sk: 'p1' | 'p2', roster: MonTrack[]) => {
    const sInfo = sides[sk];
    if (roster.length === 1 && side.pokemon.length > 1) {
      const fnt = side.pokemon[1];
      fnt.hp = 0;
      fnt.fainted = true;
      fnt.status = 'fnt';
      side.pokemonLeft = 1;
    }
    for (let i = 0; i < roster.length; i++) {
      const m = roster[i];
      const p = side.pokemon[i];
      if (!p) continue;
      p.hp = Math.max(1, Math.min(p.maxhp, Math.round((p.maxhp * m.pct) / 100)));
      if (m.status && m.status !== 'fnt') {
        p.status = m.status;
        p.statusState = {id: m.status, target: p};
        if (m.status === 'tox') p.statusState.stage = 1;
        if (m.status === 'slp') {
          p.statusState.time = 2;
          p.statusState.startTime = 2;
        }
      }
      for (const [st, val] of Object.entries(m.boosts)) {
        if (val !== 0) p.boosts[st] = val;
      }
      for (const slot of p.moveSlots) {
        const used = m.ppUsed.get(slot.id) || 0;
        if (used > 0) slot.pp = Math.max(1, slot.maxpp - used);
      }
      if (m.megaEvolved && m.set.item) {
        const item = battle.dex.items.get(m.set.item);
        if (item && (item as any).megaStone) {
          const ms = (item as any).megaStone;
          const targetForme = typeof ms === 'string' ? ms : Object.values(ms)[0];
          if (targetForme) {
            p.formeChange(targetForme, null, true);
            p.canMegaEvo = null;
          }
        }
      }
    }
    if (sInfo.megaUsed) {
      for (const p of side.pokemon) p.canMegaEvo = null;
    }
    if (sInfo.tailwindTurns > 0) side.sideConditions.tailwind = {id: 'tailwind', duration: sInfo.tailwindTurns};
    if (sInfo.reflectTurns > 0) side.sideConditions.reflect = {id: 'reflect', duration: sInfo.reflectTurns};
    if (sInfo.lightScreenTurns > 0) side.sideConditions.lightscreen = {id: 'lightscreen', duration: sInfo.lightScreenTurns};
    if (sInfo.auroraVeilTurns > 0) side.sideConditions.auroraveil = {id: 'auroraveil', duration: sInfo.auroraVeilTurns};
    if (sInfo.stealthRock) side.sideConditions.stealthrock = {id: 'stealthrock'};
    if (sInfo.spikes > 0) side.sideConditions.spikes = {id: 'spikes', layers: sInfo.spikes};
  };

  applyRoster(battle.p1, 'p1', r1);
  applyRoster(battle.p2, 'p2', r2);

  if (field.weather) {
    (battle.field as any).weather = field.weather;
    (battle.field as any).weatherState = {id: field.weather, duration: Math.max(1, field.weatherTurns)};
  }
  if (field.terrain) {
    (battle.field as any).terrain = field.terrain;
    (battle.field as any).terrainState = {id: field.terrain, duration: Math.max(1, field.terrainTurns)};
  }
  if (field.trickRoomTurns > 0) {
    (battle.field as any).pseudoWeather.trickroom = {id: 'trickroom', duration: field.trickRoomTurns};
  }

  const id = raw.id || path.basename(replayPath, '.json');
  return {
    id,
    shortId: id.split('-').pop() || id,
    targetTurn,
    finalTurn,
    rem,
    shape: `${r1.length}v${r2.length}`,
    battle,
  };
}

function computePercentile(sorted: readonly number[], q: number): number {
  if (sorted.length === 0) return 0;
  if (sorted.length === 1) return sorted[0];
  const idx = (sorted.length - 1) * q;
  const lo = Math.floor(idx);
  const hi = Math.ceil(idx);
  if (lo === hi) return sorted[lo];
  const frac = idx - lo;
  return sorted[lo] * (1 - frac) + sorted[hi] * frac;
}

function summarizeLatencies(values: readonly number[]): LatencySummary {
  if (values.length === 0) return {msPerState: 0, p50Ms: 0, p95Ms: 0};
  let sum = 0;
  for (let i = 0; i < values.length; i++) sum += values[i];
  const sorted = values.slice().sort((a, b) => a - b);
  return {
    msPerState: sum / values.length,
    p50Ms: computePercentile(sorted, 0.5),
    p95Ms: computePercentile(sorted, 0.95),
  };
}

export function evaluateReplayHumanRecall(
  samples: readonly ReplayTurnSample[],
  baselines: readonly ActionScorerBaseline[],
  kValues: readonly number[] = DEFAULT_K_VALUES
): ReplayBaselineStats[] {
  const categories: ActionCategory[] = ['Protect', 'Switch', 'SpeedControl/Support', 'Attack'];
  const results: ReplayBaselineStats[] = [];

  for (const base of baselines) {
    const overallHits: Record<number, number> = {};
    const byCatHits: Record<ActionCategory, Record<number, number>> = {
      Protect: {},
      Switch: {},
      'SpeedControl/Support': {},
      Attack: {},
    };
    const byCatCounts: Record<ActionCategory, number> = {
      Protect: 0,
      Switch: 0,
      'SpeedControl/Support': 0,
      Attack: 0,
    };
    for (const k of kValues) {
      overallHits[k] = 0;
      for (const c of categories) byCatHits[c][k] = 0;
    }

    const perStateMs = new Array<number>(samples.length);
    const perStateInferenceMs: number[] = [];
    const tAll0 = performance.now();
    for (let i = 0; i < samples.length; i++) {
      const s = samples[i];
      base.lastInferenceMs = undefined;
      const ts0 = performance.now();
      const ranked = base.rank(s.ctx, s.state, s.sideIdx, s.legalActions);
      perStateMs[i] = performance.now() - ts0;
      if (base.lastInferenceMs !== undefined) {
        perStateInferenceMs.push(base.lastInferenceMs);
      }

      const rankedKeys = ranked.map(sideActionKey);
      const pos = rankedKeys.indexOf(s.humanActionKey);
      byCatCounts[s.category]++;
      for (const k of kValues) {
        if (pos >= 0 && pos < k) {
          overallHits[k]++;
          byCatHits[s.category][k]++;
        }
      }
    }
    const totalMs = performance.now() - tAll0;
    const lat = summarizeLatencies(perStateMs);
    const inferenceStats = perStateInferenceMs.length > 0 ? summarizeLatencies(perStateInferenceMs) : undefined;

    const overallRecallAtK: Record<number, number> = {};
    for (const k of kValues) {
      overallRecallAtK[k] = samples.length > 0 ? overallHits[k] / samples.length : 0;
    }

    const byCategory = {} as Record<ActionCategory, CategoryRecallRow>;
    for (const c of categories) {
      const cnt = byCatCounts[c];
      const rec: Record<number, number> = {};
      for (const k of kValues) {
        rec[k] = cnt > 0 ? byCatHits[c][k] / cnt : 0;
      }
      byCategory[c] = {count: cnt, recallAtK: rec};
    }

    results.push({
      name: base.name,
      samples: samples.length,
      totalMs,
      msPerState: samples.length > 0 ? totalMs / samples.length : 0,
      p50Ms: lat.p50Ms,
      p95Ms: lat.p95Ms,
      inferenceStats,
      overallRecallAtK,
      byCategory,
    });
  }

  return results;
}

export function solveEndgamesForGroundTruth(
  cases: readonly ReplayEndgameCase[],
  solverOptions: {maxMs?: number; tol?: number} = {}
): {truths: EndgameSideGroundTruth[]; convergedCount: number} {
  const maxMs = solverOptions.maxMs ?? 5000;
  const tol = solverOptions.tol ?? 0.04;
  const truths: EndgameSideGroundTruth[] = [];
  let convergedCount = 0;

  for (const c of cases) {
    const solver = new BoundedSolver({
      engine: 'compact',
      tolerance: tol,
      maxSearchMs: maxMs,
    });
    const res = solver.solve(c.battle);
    if (!res.converged) continue;
    convergedCount++;

    const ctx = compileContextFromBattle(c.battle);
    const state = stateFromBattle(ctx, c.battle);
    const root = (solver as any).rootNode;
    const actions1 = (root?.actions1 || []) as EngineActionEntry[];
    const actions2 = (root?.actions2 || []) as EngineActionEntry[];
    const mat = res.payoffMatrix;
    if (!actions1.length || !actions2.length || !mat.length) continue;

    // Side 0 (maximizer against p2Strategy)
    if (actions1.length > 1) {
      const p1Weights = res.p1Strategy.map(e => e.probability);
      const p2Weights = res.p2Strategy.map(e => e.probability);
      const evMid = new Array<number>(actions1.length).fill(0);
      let bestEv = -Infinity;
      for (let i = 0; i < actions1.length; i++) {
        let ev = 0;
        for (let j = 0; j < actions2.length; j++) {
          ev += mat[i][j] * (p2Weights[j] ?? 0);
        }
        evMid[i] = ev;
        if (ev > bestEv) bestEv = ev;
      }
      const eqSupportIndices: number[] = [];
      const oracleBrIndices: number[] = [];
      for (let i = 0; i < actions1.length; i++) {
        if ((p1Weights[i] ?? 0) > 1e-4) eqSupportIndices.push(i);
        if (evMid[i] >= bestEv - 1e-3) oracleBrIndices.push(i);
      }
      const legalActions = actions1.map(a => a.sideAction);
      truths.push({
        caseId: c.shortId,
        shape: c.shape,
        sideIdx: 0,
        ctx,
        state,
        legalActions,
        actionKeys: legalActions.map(sideActionKey),
        eqWeights: p1Weights,
        eqSupportIndices,
        oracleBrIndices,
        evMid,
      });
    }

    // Side 1 (minimizer against p1Strategy, so negate payoffMatrix for side 1 utility)
    if (actions2.length > 1) {
      const p1Weights = res.p1Strategy.map(e => e.probability);
      const p2Weights = res.p2Strategy.map(e => e.probability);
      const evMid = new Array<number>(actions2.length).fill(0);
      let bestEv = -Infinity;
      for (let j = 0; j < actions2.length; j++) {
        let ev = 0;
        for (let i = 0; i < actions1.length; i++) {
          ev -= mat[i][j] * (p1Weights[i] ?? 0);
        }
        evMid[j] = ev;
        if (ev > bestEv) bestEv = ev;
      }
      const eqSupportIndices: number[] = [];
      const oracleBrIndices: number[] = [];
      for (let j = 0; j < actions2.length; j++) {
        if ((p2Weights[j] ?? 0) > 1e-4) eqSupportIndices.push(j);
        if (evMid[j] >= bestEv - 1e-3) oracleBrIndices.push(j);
      }
      const legalActions = actions2.map(a => a.sideAction);
      truths.push({
        caseId: c.shortId,
        shape: c.shape,
        sideIdx: 1,
        ctx,
        state,
        legalActions,
        actionKeys: legalActions.map(sideActionKey),
        eqWeights: p2Weights,
        eqSupportIndices,
        oracleBrIndices,
        evMid,
      });
    }
  }

  return {truths, convergedCount};
}

export function evaluateEndgameOracleMetrics(
  truths: readonly EndgameSideGroundTruth[],
  baselines: readonly ActionScorerBaseline[],
  kValues: readonly number[] = DEFAULT_K_VALUES,
  brTolerance = 0.05
): EndgameBaselineStats[] {
  const results: EndgameBaselineStats[] = [];

  for (const base of baselines) {
    const eqSetSum: Record<number, number> = {};
    const eqWeightSum: Record<number, number> = {};
    const brHitSum: Record<number, number> = {};
    const falseSafeSum: Record<number, number> = {};

    const ndEqSetSum: Record<number, number> = {};
    const ndEqWeightSum: Record<number, number> = {};
    const ndBrHitSum: Record<number, number> = {};
    const ndFalseSafeSum: Record<number, number> = {};

    const ntEqWeightSum: Record<number, number> = {};
    const ntBrHitSum: Record<number, number> = {};
    const ntFalseSafeSum: Record<number, number> = {};

    for (const k of kValues) {
      eqSetSum[k] = 0;
      eqWeightSum[k] = 0;
      brHitSum[k] = 0;
      falseSafeSum[k] = 0;
      ndEqSetSum[k] = 0;
      ndEqWeightSum[k] = 0;
      ndBrHitSum[k] = 0;
      ndFalseSafeSum[k] = 0;
      ntEqWeightSum[k] = 0;
      ntBrHitSum[k] = 0;
      ntFalseSafeSum[k] = 0;
    }

    let nonDegenerateCount = 0;
    let nonTrivialCount = 0;
    const perStateMs = new Array<number>(truths.length);
    const perStateInferenceMs: number[] = [];
    const tAll0 = performance.now();

    for (let tIdx = 0; tIdx < truths.length; tIdx++) {
      const tr = truths[tIdx];
      const keyToIdx = new Map<string, number>();
      for (let i = 0; i < tr.actionKeys.length; i++) keyToIdx.set(tr.actionKeys[i], i);

      base.lastInferenceMs = undefined;
      const ts0 = performance.now();
      const ranked = base.rank(tr.ctx, tr.state, tr.sideIdx, tr.legalActions);
      perStateMs[tIdx] = performance.now() - ts0;
      if (base.lastInferenceMs !== undefined) {
        perStateInferenceMs.push(base.lastInferenceMs);
      }
      const rankedIndices = ranked.map(sa => keyToIdx.get(sideActionKey(sa)) ?? -1).filter(i => i >= 0);

      let globalBestEv = -Infinity;
      let globalWorstEv = Infinity;
      for (const ev of tr.evMid) {
        if (ev > globalBestEv) globalBestEv = ev;
        if (ev < globalWorstEv) globalWorstEv = ev;
      }
      const isNonDegenerate = (globalBestEv - globalWorstEv) > brTolerance;
      if (isNonDegenerate) nonDegenerateCount++;

      const isNonTrivial = tr.legalActions.length > 10;
      if (isNonTrivial) nonTrivialCount++;

      for (const k of kValues) {
        const topKSet = new Set(rankedIndices.slice(0, k));

        // Equilibrium support set & weight recall
        let supHits = 0;
        let weightSum = 0;
        for (const si of tr.eqSupportIndices) {
          if (topKSet.has(si)) {
            supHits++;
            weightSum += tr.eqWeights[si] ?? 0;
          }
        }
        const setRec = tr.eqSupportIndices.length > 0 ? supHits / tr.eqSupportIndices.length : 1;
        eqSetSum[k] += setRec;
        eqWeightSum[k] += weightSum;

        // Oracle BR recall (at least one exact BR action inside Top-K)
        const brHit = tr.oracleBrIndices.some(bi => topKSet.has(bi)) ? 1 : 0;
        brHitSum[k] += brHit;

        // False-Safe: best unincluded action beats best included action by > brTolerance
        let bestTopK = -Infinity;
        for (const idx of topKSet) {
          if (tr.evMid[idx] > bestTopK) bestTopK = tr.evMid[idx];
        }
        let bestOutside = -Infinity;
        for (let idx = 0; idx < tr.evMid.length; idx++) {
          if (!topKSet.has(idx) && tr.evMid[idx] > bestOutside) bestOutside = tr.evMid[idx];
        }
        const isFalseSafe = (bestOutside - bestTopK) > brTolerance ? 1 : 0;
        falseSafeSum[k] += isFalseSafe;

        if (isNonDegenerate) {
          ndEqSetSum[k] += setRec;
          ndEqWeightSum[k] += weightSum;
          ndBrHitSum[k] += brHit;
          ndFalseSafeSum[k] += isFalseSafe;
        }

        if (isNonTrivial) {
          ntEqWeightSum[k] += weightSum;
          ntBrHitSum[k] += brHit;
          ntFalseSafeSum[k] += isFalseSafe;
        }
      }
    }

    const totalMs = performance.now() - tAll0;
    const lat = summarizeLatencies(perStateMs);
    const inferenceStats = perStateInferenceMs.length > 0 ? summarizeLatencies(perStateInferenceMs) : undefined;
    const n = truths.length || 1;
    const ndN = nonDegenerateCount || 1;
    const ntN = nonTrivialCount || 1;

    const eqSetRecallAtK: Record<number, number> = {};
    const eqWeightRecallAtK: Record<number, number> = {};
    const oracleBrRecallAtK: Record<number, number> = {};
    const falseSafeRateAtK: Record<number, number> = {};
    const nonDegenerateEqSetRecallAtK: Record<number, number> = {};
    const nonDegenerateEqWeightRecallAtK: Record<number, number> = {};
    const nonDegenerateOracleBrRecallAtK: Record<number, number> = {};
    const nonDegenerateFalseSafeRateAtK: Record<number, number> = {};
    const nonTrivialEqWeightRecallAtK: Record<number, number> = {};
    const nonTrivialOracleBrRecallAtK: Record<number, number> = {};
    const nonTrivialFalseSafeRateAtK: Record<number, number> = {};

    for (const k of kValues) {
      eqSetRecallAtK[k] = truths.length > 0 ? eqSetSum[k] / n : 0;
      eqWeightRecallAtK[k] = truths.length > 0 ? eqWeightSum[k] / n : 0;
      oracleBrRecallAtK[k] = truths.length > 0 ? brHitSum[k] / n : 0;
      falseSafeRateAtK[k] = truths.length > 0 ? falseSafeSum[k] / n : 0;
      nonDegenerateEqSetRecallAtK[k] = nonDegenerateCount > 0 ? ndEqSetSum[k] / ndN : 0;
      nonDegenerateEqWeightRecallAtK[k] = nonDegenerateCount > 0 ? ndEqWeightSum[k] / ndN : 0;
      nonDegenerateOracleBrRecallAtK[k] = nonDegenerateCount > 0 ? ndBrHitSum[k] / ndN : 0;
      nonDegenerateFalseSafeRateAtK[k] = nonDegenerateCount > 0 ? ndFalseSafeSum[k] / ndN : 0;
      nonTrivialEqWeightRecallAtK[k] = nonTrivialCount > 0 ? ntEqWeightSum[k] / ntN : 0;
      nonTrivialOracleBrRecallAtK[k] = nonTrivialCount > 0 ? ntBrHitSum[k] / ntN : 0;
      nonTrivialFalseSafeRateAtK[k] = nonTrivialCount > 0 ? ntFalseSafeSum[k] / ntN : 0;
    }

    results.push({
      name: base.name,
      sideStates: truths.length,
      nonDegenerateSideStates: nonDegenerateCount,
      nonTrivialSideStates: nonTrivialCount,
      totalMs,
      msPerState: truths.length > 0 ? totalMs / truths.length : 0,
      p50Ms: lat.p50Ms,
      p95Ms: lat.p95Ms,
      inferenceStats,
      eqSetRecallAtK,
      eqWeightRecallAtK,
      oracleBrRecallAtK,
      falseSafeRateAtK,
      nonDegenerateEqSetRecallAtK,
      nonDegenerateEqWeightRecallAtK,
      nonDegenerateOracleBrRecallAtK,
      nonDegenerateFalseSafeRateAtK,
      nonTrivialEqWeightRecallAtK,
      nonTrivialOracleBrRecallAtK,
      nonTrivialFalseSafeRateAtK,
    });
  }

  return results;
}

export type NeuralHeadMode = 'multiview' | 'learned' | 'both';

export interface Phase1EvalOptions {
  replayDir?: string;
  limit?: number;
  horizon?: 1 | 2;
  counterPoolSize?: number;
  maxMs?: number;
  solverTol?: number;
  brTolerance?: number;
  kValues?: readonly number[];
  skipEndgames?: boolean;
  modelPath?: string;
  backendKind?: 'float32' | 'onnx';
  head?: NeuralHeadMode;
  skipProxy?: boolean;
  slotCap?: number;
}

function buildGoNoGoChecksForCandidate(
  candidateLabel: string,
  heurRep: ReplayBaselineStats,
  candRep: ReplayBaselineStats,
  heurEnd: EndgameBaselineStats | undefined,
  candEnd: EndgameBaselineStats | undefined,
  k8: number,
  k12: number,
  hasTruths: boolean
): Phase1GoNoGoCheck[] {
  const checks: Phase1GoNoGoCheck[] = [
    {
      label: `Replay Overall Recall@${k8} (${candidateLabel} >= Heuristic)`,
      passed: candRep.overallRecallAtK[k8] >= heurRep.overallRecallAtK[k8],
      proxyValue: candRep.overallRecallAtK[k8],
      heuristicValue: heurRep.overallRecallAtK[k8],
      detail: `${(candRep.overallRecallAtK[k8] * 100).toFixed(1)}% vs ${(heurRep.overallRecallAtK[k8] * 100).toFixed(1)}%`,
    },
    {
      label: `Replay Protect Recall@${k12} (${candidateLabel} > Heuristic)`,
      passed: candRep.byCategory.Protect.count === 0 || candRep.byCategory.Protect.recallAtK[k12] > heurRep.byCategory.Protect.recallAtK[k12],
      proxyValue: candRep.byCategory.Protect.recallAtK[k12],
      heuristicValue: heurRep.byCategory.Protect.recallAtK[k12],
      detail: `${(candRep.byCategory.Protect.recallAtK[k12] * 100).toFixed(1)}% vs ${(heurRep.byCategory.Protect.recallAtK[k12] * 100).toFixed(1)}% (n=${candRep.byCategory.Protect.count})`,
    },
    {
      label: `Replay Switch Recall@${k12} (${candidateLabel} > Heuristic)`,
      passed: candRep.byCategory.Switch.count === 0 || candRep.byCategory.Switch.recallAtK[k12] > heurRep.byCategory.Switch.recallAtK[k12],
      proxyValue: candRep.byCategory.Switch.recallAtK[k12],
      heuristicValue: heurRep.byCategory.Switch.recallAtK[k12],
      detail: `${(candRep.byCategory.Switch.recallAtK[k12] * 100).toFixed(1)}% vs ${(heurRep.byCategory.Switch.recallAtK[k12] * 100).toFixed(1)}% (n=${candRep.byCategory.Switch.count})`,
    },
    {
      label: `Replay SpeedCtrl/Support Recall@${k12} (${candidateLabel} >= Heuristic)`,
      passed: candRep.byCategory['SpeedControl/Support'].count === 0 || candRep.byCategory['SpeedControl/Support'].recallAtK[k12] >= heurRep.byCategory['SpeedControl/Support'].recallAtK[k12],
      proxyValue: candRep.byCategory['SpeedControl/Support'].recallAtK[k12],
      heuristicValue: heurRep.byCategory['SpeedControl/Support'].recallAtK[k12],
      detail: `${(candRep.byCategory['SpeedControl/Support'].recallAtK[k12] * 100).toFixed(1)}% vs ${(heurRep.byCategory['SpeedControl/Support'].recallAtK[k12] * 100).toFixed(1)}% (n=${candRep.byCategory['SpeedControl/Support'].count})`,
    },
  ];

  if (hasTruths && heurEnd && candEnd) {
    const hasNd = candEnd.nonDegenerateSideStates > 0;
    const pNdEqWt = hasNd ? candEnd.nonDegenerateEqWeightRecallAtK[k12] : candEnd.eqWeightRecallAtK[k12];
    const hNdEqWt = hasNd ? heurEnd.nonDegenerateEqWeightRecallAtK[k12] : heurEnd.eqWeightRecallAtK[k12];
    checks.push(
      {
        label: `Endgame Eq Set Recall@${k12} (${candidateLabel} >= Heuristic)`,
        passed: candEnd.eqSetRecallAtK[k12] >= heurEnd.eqSetRecallAtK[k12] - 1e-6,
        proxyValue: candEnd.eqSetRecallAtK[k12],
        heuristicValue: heurEnd.eqSetRecallAtK[k12],
        detail: `${(candEnd.eqSetRecallAtK[k12] * 100).toFixed(1)}% vs ${(heurEnd.eqSetRecallAtK[k12] * 100).toFixed(1)}%`,
      },
      {
        label: `Endgame Non-Degen Eq Weight Recall@${k12} (${candidateLabel} >= Heuristic)`,
        passed: pNdEqWt >= hNdEqWt - 1e-6,
        proxyValue: pNdEqWt,
        heuristicValue: hNdEqWt,
        detail: `${(pNdEqWt * 100).toFixed(1)}% vs ${(hNdEqWt * 100).toFixed(1)}% (raw all=${(candEnd.eqWeightRecallAtK[k12] * 100).toFixed(1)}% vs ${(heurEnd.eqWeightRecallAtK[k12] * 100).toFixed(1)}%)`,
      },
      {
        label: `Endgame Oracle BR Recall@${k12} (${candidateLabel} >= Heuristic)`,
        passed: candEnd.oracleBrRecallAtK[k12] >= heurEnd.oracleBrRecallAtK[k12] - 1e-6,
        proxyValue: candEnd.oracleBrRecallAtK[k12],
        heuristicValue: heurEnd.oracleBrRecallAtK[k12],
        detail: `${(candEnd.oracleBrRecallAtK[k12] * 100).toFixed(1)}% vs ${(heurEnd.oracleBrRecallAtK[k12] * 100).toFixed(1)}%`,
      },
      {
        label: `Endgame False-Safe Rate@${k12} (${candidateLabel} <= Heuristic)`,
        passed: candEnd.falseSafeRateAtK[k12] <= heurEnd.falseSafeRateAtK[k12] + 1e-6,
        proxyValue: candEnd.falseSafeRateAtK[k12],
        heuristicValue: heurEnd.falseSafeRateAtK[k12],
        detail: `${(candEnd.falseSafeRateAtK[k12] * 100).toFixed(1)}% vs ${(heurEnd.falseSafeRateAtK[k12] * 100).toFixed(1)}%`,
      }
    );
  }

  return checks;
}

export function runPhase1Evaluation(options: Phase1EvalOptions = {}): Phase1EvalReport {
  const replayDir = options.replayDir ?? path.resolve('data/champions-replays/doubles');
  const limit = options.limit ?? 0;
  const horizon: 1 | 2 = options.horizon === 2 ? 2 : 1;
  const counterPoolSize = options.counterPoolSize ?? 10;
  const maxMs = options.maxMs ?? 5000;
  const solverTol = options.solverTol ?? 0.04;
  const brTolerance = options.brTolerance ?? 0.05;
  const kValues = [...(options.kValues ?? DEFAULT_K_VALUES)];
  const headMode: NeuralHeadMode = options.head ?? 'both';
  const slotCap = options.slotCap ?? 3;
  if (!Number.isInteger(slotCap) || slotCap <= 0) {
    throw new Error(`Invalid slotCap "${String(options.slotCap)}": expected a positive integer`);
  }

  const model = options.modelPath
    ? createPruningBackend({
        kind: options.backendKind ?? 'float32',
        modelPath: options.modelPath,
      })
    : null;

  const files = fs.readdirSync(replayDir).filter(f => f.endsWith('.json')).sort();
  const selectedFiles = limit > 0 ? files.slice(0, limit) : files;

  const allSamples: ReplayTurnSample[] = [];
  let replaysSupported = 0;
  for (const f of selectedFiles) {
    const samples = extractReplayTurnStates(path.join(replayDir, f));
    if (samples.length > 0) {
      replaysSupported++;
      allSamples.push(...samples);
    }
  }

  const endgameCases: ReplayEndgameCase[] = [];
  if (!options.skipEndgames) {
    for (const f of selectedFiles) {
      const c = extractReplayEndgameState(path.join(replayDir, f), 2, false);
      if (!c) continue;
      if (!canRunInEngine(c.battle).supported) continue;
      endgameCases.push(c);
    }
  }

  const baselines: ActionScorerBaseline[] = [];
  const heurIdx = 0;
  baselines.push(createHeuristicBaseline());

  let proxyIdx = -1;
  if (!options.skipProxy) {
    proxyIdx = baselines.length;
    baselines.push(createProxySignalMultiViewBaseline({horizon, counterPoolSize}));
  }

  const neuralIndices: Array<{idx: number; name: string}> = [];
  if (model) {
    if (model.hasSignalHead) {
      if (headMode === 'multiview' || headMode === 'both') {
        const b = createNeuralDfpMultiViewBaseline(model);
        neuralIndices.push({idx: baselines.length, name: b.name});
        baselines.push(b);
      }
      if (headMode === 'learned' || headMode === 'both') {
        if (model.hasPruneHead) {
          const b = createNeuralDfpLearnedHeadBaseline(model);
          neuralIndices.push({idx: baselines.length, name: b.name});
          baselines.push(b);
        } else if (headMode === 'learned') {
          throw new Error(
            `--head learned requested, but model "${options.modelPath}" has hasPruneHead=false`
          );
        }
      }
    } else {
      if (headMode === 'multiview') {
        throw new Error(
          `--head multiview requested, but model "${options.modelPath}" (${model.manifest.format}) has hasSignalHead=false`
        );
      }
      if (model.hasPruneHead) {
        const bRaw = createNeuralDfpLearnedHeadBaseline(model, {
          name: 'NeuralWorldModel(Raw)',
        });
        neuralIndices.push({idx: baselines.length, name: bRaw.name});
        baselines.push(bRaw);

        const bDiv = createNeuralDfpLearnedHeadBaseline(model, {
          name: `NeuralWorldModel(DivCap${slotCap})`,
          slotCap,
        });
        neuralIndices.push({idx: baselines.length, name: bDiv.name});
        baselines.push(bDiv);
      } else {
        throw new Error(
          `Model "${options.modelPath}" (${model.manifest.format}) has neither signal head nor prune head`
        );
      }
    }
  }

  baselines.push(createRandomBaseline());

  const replayResults = evaluateReplayHumanRecall(allSamples, baselines, kValues);

  const {truths, convergedCount} = solveEndgamesForGroundTruth(endgameCases, {
    maxMs,
    tol: solverTol,
  });
  const endgameResults = evaluateEndgameOracleMetrics(truths, baselines, kValues, brTolerance);

  const k8 = kValues.includes(8) ? 8 : kValues[Math.min(1, kValues.length - 1)];
  const k12 = kValues.includes(12) ? 12 : kValues[Math.min(2, kValues.length - 1)];

  const heurRep = replayResults[heurIdx];
  const heurEnd = endgameResults[heurIdx];
  const goNoGoChecks: Phase1GoNoGoCheck[] = [];

  if (neuralIndices.length > 0) {
    for (const ni of neuralIndices) {
      goNoGoChecks.push(
        ...buildGoNoGoChecksForCandidate(
          ni.name,
          heurRep,
          replayResults[ni.idx],
          heurEnd,
          endgameResults[ni.idx],
          k8,
          k12,
          truths.length > 0
        )
      );
    }
  } else if (proxyIdx >= 0) {
    goNoGoChecks.push(
      ...buildGoNoGoChecksForCandidate(
        'Proxy',
        heurRep,
        replayResults[proxyIdx],
        heurEnd,
        endgameResults[proxyIdx],
        k8,
        k12,
        truths.length > 0
      )
    );
  }

  return {
    replaysScanned: selectedFiles.length,
    replaysSupported,
    replayTurnSamples: allSamples.length,
    endgameCasesChecked: endgameCases.length,
    endgameConverged: convergedCount,
    endgameSideStates: truths.length,
    kValues,
    brTolerance,
    replayResults,
    endgameResults,
    goNoGoChecks,
    allPassed: goNoGoChecks.every(c => c.passed),
  };
}

function pct(v: number): string {
  return `${(v * 100).toFixed(1)}%`.padStart(6);
}

export function formatPhase1Report(report: Phase1EvalReport): string {
  const lines: string[] = [];
  const ks = report.kValues;
  const kHdr = ks.map(k => `@${k}`.padStart(6)).join(' ');

  lines.push('=== Phase 1 Go/No-Go Evaluation ===');
  lines.push(
    `Replays: ${report.replaysSupported}/${report.replaysScanned} | Turn Samples: ${report.replayTurnSamples} | ` +
    `Endgames (rem=2): ${report.endgameConverged}/${report.endgameCasesChecked} converged (${report.endgameSideStates} side-states)`
  );
  lines.push('');

  lines.push('--- 1. Held-Out Doubles Replays: Human Action Recall@K ---');
  lines.push(`${'Baseline'.padEnd(30)} ${'ms/st'.padStart(7)} ${'p50'.padStart(6)} ${'p95'.padStart(6)}  ${kHdr}`);
  lines.push('-'.repeat(56 + ks.length * 7));
  for (const r of report.replayResults) {
    const vals = ks.map(k => pct(r.overallRecallAtK[k])).join(' ');
    lines.push(
      `${r.name.padEnd(30)} ${r.msPerState.toFixed(2).padStart(7)} ${r.p50Ms.toFixed(2).padStart(6)} ${r.p95Ms.toFixed(2).padStart(6)}  ${vals}`
    );
  }
  const replayInf = report.replayResults.filter(r => r.inferenceStats);
  if (replayInf.length > 0) {
    lines.push('  Inference-only forward latency (Replay):');
    for (const r of replayInf) {
      const inf = r.inferenceStats!;
      lines.push(
        `    ${r.name.padEnd(28)} ${inf.msPerState.toFixed(3)} ms/st (p50=${inf.p50Ms.toFixed(3)}, p95=${inf.p95Ms.toFixed(3)})`
      );
    }
  }
  lines.push('');

  const cats: ActionCategory[] = ['Protect', 'Switch', 'SpeedControl/Support', 'Attack'];
  for (const c of cats) {
    const cnt = report.replayResults[0]?.byCategory[c].count ?? 0;
    lines.push(`  Category: ${c} (n=${cnt})`);
    for (const r of report.replayResults) {
      const vals = ks.map(k => pct(r.byCategory[c].recallAtK[k])).join(' ');
      lines.push(`    ${r.name.padEnd(28)} ${vals}`);
    }
  }
  lines.push('');

  if (report.endgameSideStates > 0) {
    lines.push(
      `--- 2. Exact rem=2 Endgames (n=${report.endgameSideStates}, non-degen=${report.endgameResults[0]?.nonDegenerateSideStates ?? 0}, ` +
      `non-trivial(>10)=${report.endgameResults[0]?.nonTrivialSideStates ?? 0}, brTol=${report.brTolerance}) ---`
    );
    lines.push(`${'Baseline (Metric)'.padEnd(42)} ${'ms/st'.padStart(7)} ${'p50'.padStart(6)} ${'p95'.padStart(6)}  ${kHdr}`);
    lines.push('-'.repeat(68 + ks.length * 7));
    for (const e of report.endgameResults) {
      lines.push(
        `${(e.name + ' [EqWt]').padEnd(42)} ${e.msPerState.toFixed(2).padStart(7)} ${e.p50Ms.toFixed(2).padStart(6)} ${e.p95Ms.toFixed(2).padStart(6)}  ${ks.map(k => pct(e.eqWeightRecallAtK[k])).join(' ')}`
      );
      lines.push(`${(e.name + ' [EqSet]').padEnd(42)} ${''.padStart(21)}  ${ks.map(k => pct(e.eqSetRecallAtK[k])).join(' ')}`);
      lines.push(`${(e.name + ' [OracBR]').padEnd(42)} ${''.padStart(21)}  ${ks.map(k => pct(e.oracleBrRecallAtK[k])).join(' ')}`);
      lines.push(`${(e.name + ' [FalseSafe]').padEnd(42)} ${''.padStart(21)}  ${ks.map(k => pct(e.falseSafeRateAtK[k])).join(' ')}`);
      if (e.nonDegenerateSideStates > 0) {
        lines.push(`${(e.name + ' [ND EqWt]').padEnd(42)} ${''.padStart(21)}  ${ks.map(k => pct(e.nonDegenerateEqWeightRecallAtK[k])).join(' ')}`);
        lines.push(`${(e.name + ' [ND OracBR]').padEnd(42)} ${''.padStart(21)}  ${ks.map(k => pct(e.nonDegenerateOracleBrRecallAtK[k])).join(' ')}`);
        lines.push(`${(e.name + ' [ND FalseSafe]').padEnd(42)} ${''.padStart(21)}  ${ks.map(k => pct(e.nonDegenerateFalseSafeRateAtK[k])).join(' ')}`);
      }
      if (e.nonTrivialSideStates > 0) {
        lines.push(`${(e.name + ' [>10 EqWt]').padEnd(42)} ${''.padStart(21)}  ${ks.map(k => pct(e.nonTrivialEqWeightRecallAtK[k])).join(' ')}`);
        lines.push(`${(e.name + ' [>10 OracBR]').padEnd(42)} ${''.padStart(21)}  ${ks.map(k => pct(e.nonTrivialOracleBrRecallAtK[k])).join(' ')}`);
        lines.push(`${(e.name + ' [>10 FalseSafe]').padEnd(42)} ${''.padStart(21)}  ${ks.map(k => pct(e.nonTrivialFalseSafeRateAtK[k])).join(' ')}`);
      }
    }
    const endInf = report.endgameResults.filter(e => e.inferenceStats);
    if (endInf.length > 0) {
      lines.push('  Inference-only forward latency (Endgame):');
      for (const e of endInf) {
        const inf = e.inferenceStats!;
        lines.push(
          `    ${e.name.padEnd(28)} ${inf.msPerState.toFixed(3)} ms/st (p50=${inf.p50Ms.toFixed(3)}, p95=${inf.p95Ms.toFixed(3)})`
        );
      }
    }
    lines.push('');
  }

  lines.push('--- 3. Go/No-Go Gate Summary ---');
  for (const g of report.goNoGoChecks) {
    lines.push(`  [${g.passed ? 'PASS' : 'FAIL'}] ${g.label}: ${g.detail}`);
  }
  lines.push(`OVERALL GATE: ${report.allPassed ? 'GO (PASS)' : 'NO-GO (FAIL)'}`);

  return lines.join('\n');
}
