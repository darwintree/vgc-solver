import {testThreads} from './helpers/thread-budget';
import {test} from 'node:test';
import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as cases from '../src/cases';
import {championsCases, createChampionsBattle} from '../src/champions-cases';
import {
  canRunInEngine,
  canonicalStateKey,
  compileContextFromBattle,
  legalSideActions,
  stateFromBattle,
  stepBattle,
} from '../src/engine';
import {extractReplayEndgameState} from '../src/replay-endgame';
import {cloneState} from '../src/engine/state';
import type {DynamicState, SideAction, StaticBattleContext, WeightedState} from '../src/engine/types';
import {enumerateTurn} from '../src/showdown-adapter';
import {
  benchStepBattleNative,
  checkAdmission,
  decodePersistentState,
  encodePersistentState,
  encodeSideAction,
  encodeStaticContext,
  legalActionsNative,
  loadNativeCore,
  stepBattleNative,
} from '../src/native';

const REPO_ROOT = path.resolve(__dirname, '../..');
const REPLAY_DIR = path.join(REPO_ROOT, 'data/champions-replays/doubles');
const hasNativeCore = loadNativeCore() !== null;

type ReplayCase = {
  shortId: string;
  shape: string;
  battle: ReturnType<typeof createChampionsBattle>;
};

function loadVgcRem2Replays(): ReplayCase[] {
  const files = fs.readdirSync(REPLAY_DIR).filter(f => f.endsWith('.json')).sort();
  const out: ReplayCase[] = [];
  for (const f of files) {
    const c = extractReplayEndgameState(path.join(REPLAY_DIR, f), 2, false);
    if (!c) continue;
    if (!canRunInEngine(c.battle).supported) continue;
    out.push({shortId: c.shortId, shape: c.shape, battle: c.battle});
  }
  return out;
}

function actionSig(a: SideAction): string {
  return JSON.stringify(a);
}

// Stream the full Cartesian product of final HP rolls. A spread move can
// otherwise retain hundreds of thousands of cloned doubles teams at once.
function addOutcome(ctx: StaticBattleContext, outcome: WeightedState, delta: Map<string, number>) {
  const state = cloneState(outcome.state);
  const slots = state.sides.flatMap(s => s.pokemon)
    .filter(p => p.hpDist?.length)
    .map(p => ({p, rolls: p.hpDist!}));
  function visit(i: number, mass: number) {
    if (i === slots.length) {
      const key = canonicalStateKey(ctx, state);
      delta.set(key, (delta.get(key) ?? 0) + mass);
      return;
    }
    const {p, rolls} = slots[i];
    p.hpDist = null;
    for (const {hp, prob} of rolls) {
      p.hp = hp;
      p.fainted = hp <= 0;
      visit(i + 1, mass * prob);
    }
  }
  visit(0, outcome.probability);
}

function compareNativeVsTs(
  ctx: StaticBattleContext,
  ctxBuf: Buffer,
  state: DynamicState,
  a1: SideAction,
  a2: SideAction
): {tvd: number; natOutcomes: ReturnType<typeof stepBattleNative>['outcomes']} {
  const stBuf = encodePersistentState(ctx, state);
  const a1Buf = encodeSideAction(a1);
  const a2Buf = encodeSideAction(a2);

  const tsRes = stepBattle(ctx, state, a1, a2, {mode: 'certified', hpOutputMode: 'distributional'});
  const natRes = stepBattleNative(ctxBuf, stBuf, a1Buf, a2Buf);

  const delta = new Map<string, number>();
  for (const o of tsRes.outcomes) addOutcome(ctx, o, delta);
  for (const o of natRes.outcomes) {
    const st = decodePersistentState(ctx, o.stateBuf);
    const k = canonicalStateKey(ctx, st);
    delta.set(k, (delta.get(k) ?? 0) - o.prob);
  }

  let l1 = 0;
  for (const diff of delta.values()) l1 += Math.abs(diff);
  return {tvd: 0.5 * l1, natOutcomes: natRes.outcomes};
}

test('M1 admission and legal actions match TS across all 1v1 fixtures and 20 VGC rem=2 replays', {skip: !hasNativeCore}, () => {
  const baseBattles = [
    cases.trivialPriorityKO().battle,
    cases.leftoversThreeHKO().battle,
    cases.suckerPunchGame().battle,
    cases.suckerPunchAccuracyGame().battle,
    cases.suckerPunchBothProtectGame().battle,
    cases.suckerPunchBulkyTargetGame().battle,
    cases.suckerPunchCoverageGame().battle,
    cases.suckerPunchTwoHKOGame().battle,
  ];

  for (const b of baseBattles) {
    const ctx = compileContextFromBattle(b);
    const st = stateFromBattle(ctx, b);
    const ctxBuf = encodeStaticContext(ctx);
    const stBuf = encodePersistentState(ctx, st);
    const adm = checkAdmission(ctxBuf);
    assert.equal(adm.supported, true, `Base 1v1 rejected: ${adm.reason}`);
    for (const side of [0, 1] as const) {
      const tsActs = new Set(legalSideActions(ctx, st, side).map(actionSig));
      const natActs = new Set(legalActionsNative(ctxBuf, stBuf, side).map(actionSig));
      assert.deepEqual(natActs, tsActs);
    }
  }

  const champs = championsCases('2026-11');
  assert.ok(champs.length >= 100);
  for (const spec of champs) {
    const b = createChampionsBattle(spec);
    const ctx = compileContextFromBattle(b);
    const st = stateFromBattle(ctx, b);
    const ctxBuf = encodeStaticContext(ctx);
    const stBuf = encodePersistentState(ctx, st);
    const adm = checkAdmission(ctxBuf);
    assert.equal(adm.supported, true, `Champions 1v1 ${spec.id} rejected: ${adm.reason}`);
    for (const side of [0, 1] as const) {
      const tsActs = new Set(legalSideActions(ctx, st, side).map(actionSig));
      const natActs = new Set(legalActionsNative(ctxBuf, stBuf, side).map(actionSig));
      assert.deepEqual(natActs, tsActs, `Action mismatch on ${spec.id} side ${side}`);
    }
  }

  const replays = loadVgcRem2Replays();
  assert.equal(replays.length, 20, `Expected 20 VGC rem=2 replays, got ${replays.length}`);
  for (const r of replays) {
    const ctx = compileContextFromBattle(r.battle);
    const st = stateFromBattle(ctx, r.battle);
    const ctxBuf = encodeStaticContext(ctx);
    const stBuf = encodePersistentState(ctx, st);
    const adm = checkAdmission(ctxBuf);
    assert.equal(adm.supported, true, `VGC replay ${r.shortId} (${r.shape}) rejected: ${adm.reason}`);
    for (const side of [0, 1] as const) {
      const tsActs = new Set(legalSideActions(ctx, st, side).map(actionSig));
      const natActs = new Set(legalActionsNative(ctxBuf, stBuf, side).map(actionSig));
      assert.deepEqual(natActs, tsActs, `Action mismatch on VGC ${r.shortId} side ${side}`);
    }
  }
});

test('M1 exact 1v1 turn distribution parity (TVD < 1e-9) vs TS engine and @pkmn/sim', {skip: !hasNativeCore}, () => {
  const baseBattles = [
    cases.trivialPriorityKO().battle,
    cases.leftoversThreeHKO().battle,
    cases.suckerPunchGame().battle,
    cases.suckerPunchAccuracyGame().battle,
    cases.suckerPunchBothProtectGame().battle,
    cases.suckerPunchBulkyTargetGame().battle,
    cases.suckerPunchCoverageGame().battle,
    cases.suckerPunchTwoHKOGame().battle,
  ];

  let totalPairs = 0;
  let maxTvd = 0;

  for (const b of baseBattles) {
    const ctx = compileContextFromBattle(b);
    const st = stateFromBattle(ctx, b);
    const ctxBuf = encodeStaticContext(ctx);
    const a1s = legalSideActions(ctx, st, 0);
    const a2s = legalSideActions(ctx, st, 1);
    for (const a1 of a1s) {
      for (const a2 of a2s) {
        totalPairs++;
        const {tvd} = compareNativeVsTs(ctx, ctxBuf, st, a1, a2);
        if (tvd > maxTvd) maxTvd = tvd;
        assert.ok(tvd < 1e-9, `Base 1v1 TVD=${tvd}`);
      }
    }
  }

  // Spot-check all key Champions 1v1 fixtures + native-to-native 2-ply chaining
  const targetIds = new Set([
    'primarina-100-vs-mimikyu-100',
    'primarina-100-vs-archaludon-100',
    'garchomp-100-vs-archaludon-100',
    'garchomp-100-vs-mimikyu-100',
    'lucario-100-vs-hippowdon-100',
    'charizard-100-vs-basculegion-100',
    'golisopod-100-vs-salamence-100',
  ]);
  for (const spec of championsCases('2026-11').filter(s => targetIds.has(s.id))) {
    const b = createChampionsBattle(spec);
    const ctx = compileContextFromBattle(b);
    const st = stateFromBattle(ctx, b);
    const ctxBuf = encodeStaticContext(ctx);
    const a1s = legalSideActions(ctx, st, 0);
    const a2s = legalSideActions(ctx, st, 1);
    let ply2State: DynamicState | null = null;
    for (const a1 of a1s) {
      for (const a2 of a2s) {
        totalPairs++;
        const {tvd, natOutcomes} = compareNativeVsTs(ctx, ctxBuf, st, a1, a2);
        if (tvd > maxTvd) maxTvd = tvd;
        assert.ok(tvd < 1e-9, `Champions ${spec.id} TVD=${tvd}`);
        if (!ply2State) {
          const nonTerm = natOutcomes.find(o => o.terminal === null);
          if (nonTerm) ply2State = decodePersistentState(ctx, nonTerm.stateBuf);
        }
      }
    }
    // Native-to-native 2-ply chaining check (verifies live fields like abilityActive/activeTurns survive finalize_outcomes!)
    if (ply2State) {
      const na1s = legalSideActions(ctx, ply2State, 0);
      const na2s = legalSideActions(ctx, ply2State, 1);
      for (const a1 of na1s) {
        for (const a2 of na2s) {
          totalPairs++;
          const {tvd} = compareNativeVsTs(ctx, ctxBuf, ply2State, a1, a2);
          if (tvd > maxTvd) maxTvd = tvd;
          assert.ok(tvd < 1e-9, `Champions 2-ply ${spec.id} TVD=${tvd}`);
        }
      }
    }
  }

  // Direct @pkmn/sim spot-check on Sucker Punch game (all pairs)
  const spBattle = cases.suckerPunchGame().battle;
  const spCtx = compileContextFromBattle(spBattle);
  const spState = stateFromBattle(spCtx, spBattle);
  const spCtxBuf = encodeStaticContext(spCtx);
  const spStBuf = encodePersistentState(spCtx, spState);
  const snap = spBattle.toJSON();
  const a1s = legalSideActions(spCtx, spState, 0);
  const a2s = legalSideActions(spCtx, spState, 1);
  for (let i = 0; i < a1s.length; i++) {
    for (let j = 0; j < a2s.length; j++) {
      const a1Act = a1s[i][0];
      const a2Act = a2s[j][0];
      if (a1Act.kind !== 'move' || a2Act.kind !== 'move') continue;
      const simRes = enumerateTurn(
        snap,
        {command: `move ${a1Act.moveIndex + 1}`},
        {command: `move ${a2Act.moveIndex + 1}`}
      );
      const natRes = stepBattleNative(spCtxBuf, spStBuf, encodeSideAction(a1s[i]), encodeSideAction(a2s[j]));
      let simWin = 0, simLoss = 0, natWin = 0, natLoss = 0;
      for (const o of simRes.outcomes) {
        if (o.utility === 1) simWin += o.probability;
        else if (o.utility === -1) simLoss += o.probability;
      }
      for (const o of natRes.outcomes) {
        if (o.terminal === 1) natWin += o.prob;
        else if (o.terminal === -1) natLoss += o.prob;
      }
      assert.ok(Math.abs(simWin - natWin) < 1e-8 && Math.abs(simLoss - natLoss) < 1e-8);
    }
  }

  assert.ok(totalPairs >= 200);
  assert.ok(maxTvd < 1e-9, `Expected maxTvd < 1e-9, got ${maxTvd}`);
});

test('M1 exact VGC rem=2 doubles parity (1-ply + native-to-native 2-ply, TVD < 1e-9) across all 20 replays', {skip: !hasNativeCore}, () => {
  const replays = loadVgcRem2Replays();
  let totalPairs = 0;
  let maxTvd = 0;

  for (const r of replays) {
    const ctx = compileContextFromBattle(r.battle);
    const st = stateFromBattle(ctx, r.battle);
    const ctxBuf = encodeStaticContext(ctx);
    const a1s = legalSideActions(ctx, st, 0);
    const a2s = legalSideActions(ctx, st, 1);

    const sampleCount = 40;
    let ply2State: DynamicState | null = null;
    for (let k = 0; k < sampleCount; k++) {
      const i = Math.floor((k * a1s.length) / sampleCount) % a1s.length;
      const j = Math.floor(((k * 7 + 3) * a2s.length) / sampleCount) % a2s.length;
      totalPairs++;
      const {tvd, natOutcomes} = compareNativeVsTs(ctx, ctxBuf, st, a1s[i], a2s[j]);
      if (tvd > maxTvd) maxTvd = tvd;
      assert.ok(tvd < 1e-9, `VGC ${r.shortId} (${r.shape}) pair (${i},${j}) TVD=${tvd}`);
      if (!ply2State) {
        const nonTerm = natOutcomes.find(o => o.terminal === null);
        if (nonTerm) ply2State = decodePersistentState(ctx, nonTerm.stateBuf);
      }
    }

    if (ply2State) {
      const na1s = legalSideActions(ctx, ply2State, 0);
      const na2s = legalSideActions(ctx, ply2State, 1);
      for (let k = 0; k < Math.min(5, na1s.length); k++) {
        totalPairs++;
        const {tvd} = compareNativeVsTs(ctx, ctxBuf, ply2State, na1s[k], na2s[k % na2s.length]);
        if (tvd > maxTvd) maxTvd = tvd;
        assert.ok(tvd < 1e-9, `VGC native 2-ply ${r.shortId} phase=${ply2State.phase.kind} TVD=${tvd}`);
      }
    }
  }

  assert.ok(totalPairs >= 850);
  assert.ok(maxTvd < 1e-9, `Expected VGC maxTvd < 1e-9, got ${maxTvd}`);
});

test('M1 multi-threaded step_battle concurrency smoke test (deterministic outcome count)', {skip: !hasNativeCore}, () => {
  const spec = championsCases('2026-11').find(s => s.id === 'primarina-100-vs-mimikyu-100')!;
  const battle = createChampionsBattle(spec);
  const ctx = compileContextFromBattle(battle);
  const st = stateFromBattle(ctx, battle);
  const ctxBuf = encodeStaticContext(ctx);
  const stBuf = encodePersistentState(ctx, st);
  const a1Buf = encodeSideAction(legalSideActions(ctx, st, 0)[0]);
  const a2Buf = encodeSideAction(legalSideActions(ctx, st, 1)[0]);

  const r1 = benchStepBattleNative(ctxBuf, stBuf, a1Buf, a2Buf, 100, 1);
  const parallel = benchStepBattleNative(ctxBuf, stBuf, a1Buf, a2Buf, 400, testThreads(4));
  assert.equal(r1.outcomesCount, 49);
  assert.equal(parallel.outcomesCount, 49);
  assert.equal(parallel.totalCalls, 400);
});
