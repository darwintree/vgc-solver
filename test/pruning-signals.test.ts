import assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import test from 'node:test';
import {
  cloneState,
  compileContextFromBattle,
  createChampionsModBattle,
  createDoublesActionScorer,
  legalSideActions,
  stateFromBattle,
  type SideAction,
  type StaticBattleContext,
} from '../src/engine';
import {
  SIGNAL_DIM,
  SIGNAL_NAMES,
  computeActionSignalMatrix,
  createLinearViewScorer,
  createMultiViewPruner,
  rankActionsMultiViewUnion,
  DEFAULT_TACTICAL_VIEWS,
} from '../src/pruning/signals';
import {
  evaluateReplayHumanRecall,
  extractReplayTurnStates,
  createHeuristicBaseline,
  createProxySignalMultiViewBaseline,
  createRandomBaseline,
  runPhase1Evaluation,
  formatPhase1Report,
  sideActionKey,
} from '../src/pruning/evaluator';

const EVS = {hp: 0, atk: 0, def: 0, spa: 0, spd: 0, spe: 0};
const IVS = {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31};

function makeMon(spec: {
  species: string;
  ability: string;
  moves: string[];
  item?: string;
  nature?: string;
}) {
  return {
    name: spec.species,
    species: spec.species,
    item: spec.item ?? '',
    ability: spec.ability,
    moves: spec.moves,
    nature: spec.nature ?? 'Serious',
    evs: EVS,
    ivs: IVS,
    level: 50,
  };
}

function findActionIndex(
  ctx: StaticBattleContext,
  state: ReturnType<typeof stateFromBattle>,
  sideIdx: 0 | 1,
  legal: readonly SideAction[],
  pred0: (sa: SideAction) => boolean
): number {
  return legal.findIndex(pred0);
}

function slotMoveId(
  ctx: StaticBattleContext,
  state: ReturnType<typeof stateFromBattle>,
  sideIdx: 0 | 1,
  slot: number,
  moveIndex: number
): string {
  const idx = state.sides[sideIdx].active[slot];
  if (idx < 0 || moveIndex < 0) return '';
  return ctx.sides[sideIdx].team[idx].moves[moveIndex]?.id ?? '';
}

test('signal matrix has exact [N, SIGNAL_DIM] shape, determinism, and zero NaN/Inf for h=1 and h=2', () => {
  const battle = createChampionsModBattle(
    [
      makeMon({species: 'Incineroar', ability: 'Intimidate', item: 'Sitrus Berry', moves: ['Fake Out', 'Flare Blitz', 'Parting Shot', 'Protect']}),
      makeMon({species: 'Gholdengo', ability: 'Good as Gold', item: 'Life Orb', moves: ['Make It Rain', 'Shadow Ball', 'Nasty Plot', 'Protect']}),
      makeMon({species: 'Rillaboom', ability: 'Grassy Surge', item: 'Miracle Seed', moves: ['Fake Out', 'Grassy Glide', 'Wood Hammer', 'Protect']}),
      makeMon({species: 'Pelipper', ability: 'Drizzle', item: 'Focus Sash', moves: ['Hurricane', 'Weather Ball', 'Tailwind', 'Protect']}),
    ],
    [
      makeMon({species: 'Arcanine-Hisui', ability: 'Intimidate', item: 'Focus Sash', moves: ['Flare Blitz', 'Rock Slide', 'Extreme Speed', 'Protect']}),
      makeMon({species: 'Dragapult', ability: 'Clear Body', item: 'Choice Specs', moves: ['Draco Meteor', 'Shadow Ball', 'U-turn', 'Protect']}),
      makeMon({species: 'Amoonguss', ability: 'Regenerator', item: 'Rocky Helmet', moves: ['Spore', 'Rage Powder', 'Pollen Puff', 'Protect']}),
      makeMon({species: 'Kingambit', ability: 'Defiant', item: 'Chople Berry', moves: ['Kowtow Cleave', 'Iron Head', 'Sucker Punch', 'Protect']}),
    ],
    {doubles: true}
  );
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  const legal = legalSideActions(ctx, state, 0);
  assert.ok(legal.length >= 20);
  assert.equal(SIGNAL_DIM, 5);
  assert.equal(SIGNAL_NAMES.length, 5);

  const res1a = computeActionSignalMatrix(ctx, state, 0, legal, {horizon: 1, counterPoolSize: 8, seed: 42});
  const res1b = computeActionSignalMatrix(ctx, state, 0, legal, {horizon: 1, counterPoolSize: 8, seed: 42});
  assert.equal(res1a.matrix.length, legal.length * SIGNAL_DIM);
  assert.equal(res1a.signalDim, SIGNAL_DIM);
  assert.equal(res1a.horizon, 1);
  assert.ok(res1a.counterPoolSize >= 1 && res1a.counterPoolSize <= 8);

  for (let i = 0; i < res1a.matrix.length; i++) {
    assert.ok(Number.isFinite(res1a.matrix[i]), `Non-finite h=1 signal at ${i}`);
    assert.equal(res1a.matrix[i], res1b.matrix[i], `Non-deterministic h=1 signal at ${i}`);
  }

  const res2 = computeActionSignalMatrix(ctx, state, 0, legal, {horizon: 2, counterPoolSize: 8, seed: 42});
  assert.equal(res2.matrix.length, legal.length * SIGNAL_DIM);
  assert.equal(res2.horizon, 2);
  for (let i = 0; i < res2.matrix.length; i++) {
    assert.ok(Number.isFinite(res2.matrix[i]), `Non-finite h=2 signal at ${i}`);
  }

  // Pluggable LinearViewScorer & SignalMatrixPruner interface check
  const scorer = createLinearViewScorer(DEFAULT_TACTICAL_VIEWS[0]);
  const viewScores = scorer.scoreMatrix(res1a.matrix, legal.length, SIGNAL_DIM);
  assert.equal(viewScores.length, legal.length);
  for (let i = 0; i < viewScores.length; i++) assert.ok(Number.isFinite(viewScores[i]));

  const pruner = createMultiViewPruner();
  const ranked = pruner.rank(res1a, legal);
  assert.equal(ranked.length, legal.length);
  const top8 = pruner.selectTopK(res1a, legal, 8);
  assert.equal(top8.length, 8);
  const uniqueKeys = new Set(top8.map(sideActionKey));
  assert.equal(uniqueKeys.size, 8);
});

test('fragile threatened mon gets strong underPressureSurvival for Protect & defensive switch and enters Top-K', () => {
  // Slot 0: fragile Gardevoir at 35% HP weak to Dragapult Shadow Ball + Gholdengo Shadow Ball / Make It Rain
  const battle = createChampionsModBattle(
    [
      makeMon({species: 'Gardevoir', ability: 'Trace', moves: ['Moonblast', 'Psychic', 'Protect']}),
      makeMon({species: 'Ursaluna', ability: 'Guts', moves: ['Headlong Rush', 'Hyper Voice', 'Protect']}),
      makeMon({species: 'Incineroar', ability: 'Intimidate', moves: ['Flare Blitz', 'Knock Off', 'Protect']}),
    ],
    [
      makeMon({species: 'Dragapult', ability: 'Clear Body', item: 'Choice Specs', moves: ['Shadow Ball', 'Draco Meteor', 'Protect']}),
      makeMon({species: 'Gholdengo', ability: 'Good as Gold', item: 'Life Orb', moves: ['Shadow Ball', 'Make It Rain', 'Protect']}),
    ],
    {doubles: true}
  );
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  state.sides[0].pokemon[0].hp = Math.max(1, Math.floor(ctx.sides[0].team[0].maxhp * 0.35));

  const legal = legalSideActions(ctx, state, 0);
  const sig = computeActionSignalMatrix(ctx, state, 0, legal, {horizon: 1, counterPoolSize: 10, seed: 7});

  const idxAttackAttack = findActionIndex(ctx, state, 0, legal, sa =>
    sa[0].kind === 'move' && slotMoveId(ctx, state, 0, 0, sa[0].moveIndex) === 'moonblast' && sa[0].targetSide === 1 &&
    sa[1].kind === 'move' && slotMoveId(ctx, state, 0, 1, sa[1].moveIndex) === 'headlongrush' && sa[1].targetSide === 1
  );
  const idxProtectAttack = findActionIndex(ctx, state, 0, legal, sa =>
    sa[0].kind === 'move' && slotMoveId(ctx, state, 0, 0, sa[0].moveIndex) === 'protect' &&
    sa[1].kind === 'move' && slotMoveId(ctx, state, 0, 1, sa[1].moveIndex) === 'headlongrush' && sa[1].targetSide === 1
  );
  const idxSwitchAttack = findActionIndex(ctx, state, 0, legal, sa =>
    sa[0].kind === 'switch' &&
    sa[1].kind === 'move' && slotMoveId(ctx, state, 0, 1, sa[1].moveIndex) === 'headlongrush' && sa[1].targetSide === 1
  );

  assert.ok(idxAttackAttack >= 0 && idxProtectAttack >= 0 && idxSwitchAttack >= 0);

  const survIdx = SIGNAL_NAMES.indexOf('underPressureSurvival');
  const survAtk = sig.matrix[idxAttackAttack * SIGNAL_DIM + survIdx];
  const survProt = sig.matrix[idxProtectAttack * SIGNAL_DIM + survIdx];
  const survSw = sig.matrix[idxSwitchAttack * SIGNAL_DIM + survIdx];

  assert.ok(survProt > survAtk + 0.15, `Expected Protect survival (${survProt}) >> Attack survival (${survAtk})`);
  assert.ok(survSw > survAtk + 0.15, `Expected Switch survival (${survSw}) >> Attack survival (${survAtk})`);

  const ranked = rankActionsMultiViewUnion(sig, legal);
  const top5Keys = new Set(ranked.slice(0, 5).map(r => sideActionKey(r.action)));
  const anyProtectInTop5 = ranked.slice(0, 5).some(r =>
    r.action[0].kind === 'move' && slotMoveId(ctx, state, 0, 0, r.action[0].moveIndex) === 'protect'
  );
  assert.ok(anyProtectInTop5, 'Expected a Protect slot-0 action in MultiView Top-5 when threatened with KO');
  assert.ok(top5Keys.size > 0);
});

test('Tailwind and Trick Room produce positive deltaFieldControl when aligned and penalize undoing Trick Room', () => {
  // Trick Room aligned slow team vs fast foes
  const battle = createChampionsModBattle(
    [
      makeMon({species: 'Hatterene', ability: 'Magic Bounce', nature: 'Quiet', moves: ['Trick Room', 'Dazzling Gleam', 'Psychic', 'Protect']}),
      makeMon({species: 'Torkoal', ability: 'Drought', nature: 'Quiet', moves: ['Eruption', 'Heat Wave', 'Earth Power', 'Protect']}),
    ],
    [
      makeMon({species: 'Dragapult', ability: 'Clear Body', nature: 'Timid', moves: ['Shadow Ball', 'Draco Meteor', 'Protect']}),
      makeMon({species: 'Talonflame', ability: 'Gale Wings', nature: 'Jolly', moves: ['Tailwind', 'Brave Bird', 'Protect']}),
    ],
    {doubles: true}
  );
  const ctx = compileContextFromBattle(battle);
  const stateNoTr = stateFromBattle(ctx, battle);
  const legalNoTr = legalSideActions(ctx, stateNoTr, 0);
  const sigNoTr = computeActionSignalMatrix(ctx, stateNoTr, 0, legalNoTr, {horizon: 1, counterPoolSize: 8, seed: 11});

  const fcIdx = SIGNAL_NAMES.indexOf('deltaFieldControl');
  const idxTr = findActionIndex(ctx, stateNoTr, 0, legalNoTr, sa =>
    sa[0].kind === 'move' && slotMoveId(ctx, stateNoTr, 0, 0, sa[0].moveIndex) === 'trickroom' &&
    sa[1].kind === 'move' && slotMoveId(ctx, stateNoTr, 0, 1, sa[1].moveIndex) === 'protect'
  );
  const idxNoTrAtk = findActionIndex(ctx, stateNoTr, 0, legalNoTr, sa =>
    sa[0].kind === 'move' && slotMoveId(ctx, stateNoTr, 0, 0, sa[0].moveIndex) === 'dazzlinggleam' &&
    sa[1].kind === 'move' && slotMoveId(ctx, stateNoTr, 0, 1, sa[1].moveIndex) === 'protect'
  );
  assert.ok(idxTr >= 0 && idxNoTrAtk >= 0);
  assert.ok(
    sigNoTr.matrix[idxTr * SIGNAL_DIM + fcIdx] > sigNoTr.matrix[idxNoTrAtk * SIGNAL_DIM + fcIdx] + 0.15,
    'Setting Trick Room with slow team should yield strong positive deltaFieldControl'
  );

  // When Trick Room is ALREADY active, clicking Trick Room undoes it -> negative deltaFieldControl
  const stateWithTr = cloneState(stateNoTr);
  stateWithTr.field.trickRoomTurns = 4;
  const sigWithTr = computeActionSignalMatrix(ctx, stateWithTr, 0, legalNoTr, {horizon: 1, counterPoolSize: 8, seed: 11});
  assert.ok(
    sigWithTr.matrix[idxTr * SIGNAL_DIM + fcIdx] < sigWithTr.matrix[idxNoTrAtk * SIGNAL_DIM + fcIdx] - 0.15,
    'Undoing active Trick Room with slow team should yield negative deltaFieldControl'
  );

  // Tailwind on P2 (Talonflame) gives positive deltaFieldControl
  const legalP2 = legalSideActions(ctx, stateNoTr, 1);
  const sigP2 = computeActionSignalMatrix(ctx, stateNoTr, 1, legalP2, {horizon: 1, counterPoolSize: 8, seed: 11});
  const idxTw = findActionIndex(ctx, stateNoTr, 1, legalP2, sa =>
    sa[0].kind === 'move' && slotMoveId(ctx, stateNoTr, 1, 0, sa[0].moveIndex) === 'protect' &&
    sa[1].kind === 'move' && slotMoveId(ctx, stateNoTr, 1, 1, sa[1].moveIndex) === 'tailwind'
  );
  const idxP2Idle = findActionIndex(ctx, stateNoTr, 1, legalP2, sa =>
    sa[0].kind === 'move' && slotMoveId(ctx, stateNoTr, 1, 0, sa[0].moveIndex) === 'protect' &&
    sa[1].kind === 'move' && slotMoveId(ctx, stateNoTr, 1, 1, sa[1].moveIndex) === 'protect'
  );
  assert.ok(idxTw >= 0 && idxP2Idle >= 0);
  assert.ok(
    sigP2.matrix[idxTw * SIGNAL_DIM + fcIdx] > sigP2.matrix[idxP2Idle * SIGNAL_DIM + fcIdx] + 0.1,
    'Setting Tailwind should increase deltaFieldControl'
  );
});

test('ally-damaging moves and failing turn>0 Fake Out rank low', () => {
  const battle = createChampionsModBattle(
    [
      makeMon({species: 'Incineroar', ability: 'Intimidate', moves: ['Fake Out', 'Flare Blitz', 'Knock Off', 'Protect']}),
      makeMon({species: 'Rillaboom', ability: 'Grassy Surge', moves: ['Wood Hammer', 'Grassy Glide', 'High Horsepower', 'Protect']}),
    ],
    [
      makeMon({species: 'Gholdengo', ability: 'Good as Gold', moves: ['Make It Rain', 'Shadow Ball', 'Protect']}),
      makeMon({species: 'Milotic', ability: 'Competitive', moves: ['Scald', 'Ice Beam', 'Protect']}),
    ],
    {doubles: true}
  );
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  // Mark Incineroar as activeTurns = 1 so Fake Out fails!
  state.sides[0].pokemon[0].activeTurns = 1;

  const legal = legalSideActions(ctx, state, 0);
  const sig = computeActionSignalMatrix(ctx, state, 0, legal, {horizon: 1, counterPoolSize: 8, seed: 23});
  const ranked = rankActionsMultiViewUnion(sig, legal);
  const rankPosByIdx = new Map<number, number>();
  ranked.forEach((r, pos) => rankPosByIdx.set(r.index, pos));

  const idxAllyHit = findActionIndex(ctx, state, 0, legal, sa =>
    sa[0].kind === 'move' && slotMoveId(ctx, state, 0, 0, sa[0].moveIndex) === 'flareblitz' && sa[0].targetSide === 0 &&
    sa[1].kind === 'move' && slotMoveId(ctx, state, 0, 1, sa[1].moveIndex) === 'woodhammer' && sa[1].targetSide === 1
  );
  const idxFoeHit = findActionIndex(ctx, state, 0, legal, sa =>
    sa[0].kind === 'move' && slotMoveId(ctx, state, 0, 0, sa[0].moveIndex) === 'flareblitz' && sa[0].targetSide === 1 && sa[0].targetSlot === 0 &&
    sa[1].kind === 'move' && slotMoveId(ctx, state, 0, 1, sa[1].moveIndex) === 'woodhammer' && sa[1].targetSide === 1
  );
  const idxFailFakeOut = findActionIndex(ctx, state, 0, legal, sa =>
    sa[0].kind === 'move' && slotMoveId(ctx, state, 0, 0, sa[0].moveIndex) === 'fakeout' && sa[0].targetSide === 1 && sa[0].targetSlot === 0 &&
    sa[1].kind === 'move' && slotMoveId(ctx, state, 0, 1, sa[1].moveIndex) === 'woodhammer' && sa[1].targetSide === 1
  );

  assert.ok(idxAllyHit >= 0 && idxFoeHit >= 0 && idxFailFakeOut >= 0);
  const posAlly = rankPosByIdx.get(idxAllyHit)!;
  const posFoe = rankPosByIdx.get(idxFoeHit)!;
  const posFailFo = rankPosByIdx.get(idxFailFakeOut)!;

  assert.ok(posAlly > legal.length * 0.5, `Ally-damaging move ranked too high: ${posAlly}/${legal.length}`);
  assert.ok(posFoe < posAlly, `Foe attack (${posFoe}) should outrank ally hit (${posAlly})`);
  assert.ok(posFoe < posFailFo, `Productive attack (${posFoe}) should outrank failing Fake Out (${posFailFo})`);
});

test('evaluator smoke test on 2 held-out doubles replays produces valid Recall@K and report', () => {
  const replayDir = path.resolve('data/champions-replays/doubles');
  const files = fs.readdirSync(replayDir).filter(f => f.endsWith('.json')).sort().slice(0, 2);
  assert.equal(files.length, 2);

  const samples = [];
  for (const f of files) {
    samples.push(...extractReplayTurnStates(path.join(replayDir, f)));
  }
  assert.ok(samples.length >= 10, `Expected >= 10 replay turn samples, got ${samples.length}`);

  const kValues = [5, 8, 12];
  const stats = evaluateReplayHumanRecall(
    samples,
    [
      createHeuristicBaseline(),
      createProxySignalMultiViewBaseline({horizon: 1, counterPoolSize: 8}),
      createRandomBaseline(),
    ],
    kValues
  );
  assert.equal(stats.length, 3);
  for (const st of stats) {
    assert.equal(st.samples, samples.length);
    assert.ok(st.msPerState >= 0 && Number.isFinite(st.msPerState));
    assert.ok(st.overallRecallAtK[5] <= st.overallRecallAtK[8] + 1e-12);
    assert.ok(st.overallRecallAtK[8] <= st.overallRecallAtK[12] + 1e-12);
  }

  const report = runPhase1Evaluation({limit: 2, horizon: 1, counterPoolSize: 8, maxMs: 1000, kValues});
  const text = formatPhase1Report(report);
  assert.ok(text.includes('Phase 1 Go/No-Go Evaluation'));
  assert.ok(text.includes('OVERALL GATE:'));
});
