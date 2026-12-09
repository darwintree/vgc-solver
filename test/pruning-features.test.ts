import assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import test from 'node:test';
import {Teams, toID} from '@pkmn/sim';
import {
  canRunInEngine,
  cloneState,
  compileContextFromBattle,
  legalSideActions,
  stateFromBattle,
  stepBattle,
} from '../src/engine';
import {createChampionsModBattle} from '../src/engine/ruleset';
import type {DynamicState, SideAction, StaticBattleContext} from '../src/engine/types';
import {
  ACTION_FEATURE_DIM,
  ACTION_FEATURE_NAMES,
  ENTITY_COUNT,
  ENTITY_FEATURE_DIM,
  ENTITY_FEATURE_NAMES,
  FEATURE_SCHEMA_VERSION,
  Float32LinearInferenceStub,
  JOINT_SYNERGY_FEATURE_DIM,
  PROXY_SIGNAL_DIM,
  SLOT_ACTION_FEATURE_DIM,
  SLOT_ACTION_FEATURE_NAMES,
  extractBattleFeatures,
} from '../src/pruning/features';

const IVS = {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31};
const EVS = {hp: 0, atk: 0, def: 0, spa: 0, spd: 0, spe: 0};

function makeMon(spec: {
  species: string;
  ability: string;
  moves: string[];
  item?: string;
  nature?: string;
  evs?: Partial<typeof EVS>;
}) {
  return {
    name: spec.species,
    species: spec.species,
    item: spec.item ?? '',
    ability: spec.ability,
    moves: spec.moves,
    nature: spec.nature ?? 'Serious',
    evs: {...EVS, ...spec.evs},
    ivs: IVS,
    level: 50,
  };
}

function entityOffset(name: (typeof ENTITY_FEATURE_NAMES)[number]): number {
  const idx = ENTITY_FEATURE_NAMES.indexOf(name);
  assert.ok(idx >= 0, `Unknown entity feature: ${name}`);
  return idx;
}

function slotOffset(slot: 0 | 1, name: (typeof SLOT_ACTION_FEATURE_NAMES)[number]): number {
  const idx = SLOT_ACTION_FEATURE_NAMES.indexOf(name);
  assert.ok(idx >= 0, `Unknown slot feature: ${name}`);
  return slot * SLOT_ACTION_FEATURE_DIM + idx;
}

function jointOffset(idx: number): number {
  return 2 * SLOT_ACTION_FEATURE_DIM + idx;
}

function sliceActionVec(actions: Float32Array, idx: number): Float32Array {
  const start = idx * ACTION_FEATURE_DIM;
  return actions.subarray(start, start + ACTION_FEATURE_DIM);
}

function cosineSimilarity(a: Float32Array, b: Float32Array): number {
  assert.equal(a.length, b.length);
  let dot = 0;
  let na = 0;
  let nb = 0;
  for (let i = 0; i < a.length; i++) {
    dot += a[i] * b[i];
    na += a[i] * a[i];
    nb += b[i] * b[i];
  }
  if (na === 0 || nb === 0) return 0;
  return dot / (Math.sqrt(na) * Math.sqrt(nb));
}

function assertAllFinite(arr: Float32Array, label: string): void {
  for (let i = 0; i < arr.length; i++) {
    assert.ok(Number.isFinite(arr[i]), `${label}[${i}] is not finite: ${arr[i]}`);
  }
}

function findSingleMoveActionIndex(
  ctx: StaticBattleContext,
  state: DynamicState,
  sideIdx: 0 | 1,
  legal: readonly SideAction[],
  slot0MoveIdx: number,
  slot1MoveIdx: number
): number {
  void ctx;
  void state;
  void sideIdx;
  return legal.findIndex(
    sa =>
      sa[0]?.kind === 'move' &&
      sa[0].moveIndex === slot0MoveIdx &&
      !sa[0].mega &&
      sa[1]?.kind === 'move' &&
      sa[1].moveIndex === slot1MoveIdx &&
      !sa[1].mega
  );
}

/** Reconstruct a mid-game 4v4 state from a real Champions VGC doubles replay file. */
function buildMidgameStateFromReplay(replayPath: string, targetTurn = 2) {
  const raw = JSON.parse(fs.readFileSync(replayPath, 'utf8')) as {log: string};
  const lines = raw.log.split('\n');
  const showteams: {p1: any[]; p2: any[]} = {p1: [], p2: []};
  for (const line of lines) {
    if (line.startsWith('|showteam|p1|')) {
      showteams.p1 = Teams.unpack(line.slice('|showteam|p1|'.length)) || [];
    } else if (line.startsWith('|showteam|p2|')) {
      showteams.p2 = Teams.unpack(line.slice('|showteam|p2|'.length)) || [];
    }
  }
  if (showteams.p1.length < 4 || showteams.p2.length < 4) return null;

  const findSet = (team: any[], speciesRaw: string) => {
    const base = toID(speciesRaw.split(',')[0].trim());
    return (
      team.find(s => toID(s.species) === base) ??
      team.find(s => base.startsWith(toID(s.species)) || toID(s.species).startsWith(base)) ??
      null
    );
  };

  // Collect up to 4 brought Pokemon per side across the replay, preserving lead order.
  const brought: {p1: any[]; p2: any[]} = {p1: [], p2: []};
  const seenKeys = {p1: new Set<string>(), p2: new Set<string>()};
  for (const line of lines) {
    if (!line.startsWith('|switch|') && !line.startsWith('|drag|')) continue;
    const parts = line.split('|');
    const sideKey = parts[2]?.startsWith('p1') ? 'p1' : parts[2]?.startsWith('p2') ? 'p2' : null;
    if (!sideKey) continue;
    const set = findSet(showteams[sideKey], parts[3] || '');
    if (!set) continue;
    const k = toID(set.species);
    if (!seenKeys[sideKey].has(k) && brought[sideKey].length < 4) {
      seenKeys[sideKey].add(k);
      brought[sideKey].push(set);
    }
  }
  for (const sk of ['p1', 'p2'] as const) {
    for (const set of showteams[sk]) {
      if (brought[sk].length >= 4) break;
      const k = toID(set.species);
      if (!seenKeys[sk].has(k)) {
        seenKeys[sk].add(k);
        brought[sk].push(set);
      }
    }
  }

  const normalizeTeam = (sets: any[]) =>
    sets.slice(0, 4).map(s => ({
      name: s.name || s.species,
      species: s.species,
      item: s.item || '',
      ability: s.ability || '',
      moves: (s.moves || []).slice(0, 4),
      nature: s.nature || 'Serious',
      evs: {...EVS},
      ivs: {...IVS},
      level: s.level || 50,
    }));

  const battle = createChampionsModBattle(normalizeTeam(brought.p1), normalizeTeam(brought.p2), {doubles: true});
  if (!canRunInEngine(battle).supported) return null;
  const ctx = compileContextFromBattle(battle);
  let state = stateFromBattle(ctx, battle);

  // Advance deterministically up to targetTurn - 1 using compact engine
  for (let t = 1; t < targetTurn; t++) {
    if (state.phase.kind !== 'turn') break;
    const a0 = legalSideActions(ctx, state, 0);
    const a1 = legalSideActions(ctx, state, 1);
    if (a0.length === 0 || a1.length === 0) break;
    const res = stepBattle(ctx, state, a0[0], a1[0], {
      mode: 'compute',
      rng: () => 0.5,
    });
    if (res.outcomes.length === 0) break;
    state = res.outcomes[0].state;
  }

  return {ctx, state};
}

test('schema constants, layout invariants, and Float32LinearInferenceStub contract', () => {
  assert.equal(FEATURE_SCHEMA_VERSION, 2);
  assert.equal(ENTITY_COUNT, 9);
  assert.equal(ENTITY_FEATURE_DIM, 155);
  assert.equal(ENTITY_FEATURE_DIM, ENTITY_FEATURE_NAMES.length);
  assert.equal(SLOT_ACTION_FEATURE_DIM, 85);
  assert.equal(SLOT_ACTION_FEATURE_DIM, SLOT_ACTION_FEATURE_NAMES.length);
  assert.equal(ACTION_FEATURE_DIM, 183);
  assert.equal(
    ACTION_FEATURE_DIM,
    2 * SLOT_ACTION_FEATURE_DIM + JOINT_SYNERGY_FEATURE_DIM
  );
  assert.equal(ACTION_FEATURE_DIM, ACTION_FEATURE_NAMES.length);

  // Verify name uniqueness so no column is duplicated or mislabeled
  assert.equal(new Set(ENTITY_FEATURE_NAMES).size, ENTITY_FEATURE_NAMES.length);
  assert.equal(new Set(SLOT_ACTION_FEATURE_NAMES).size, SLOT_ACTION_FEATURE_NAMES.length);
  assert.equal(new Set(ACTION_FEATURE_NAMES).size, ACTION_FEATURE_NAMES.length);

  const battle = createChampionsModBattle(
    [
      makeMon({species: 'Incineroar', ability: 'Intimidate', moves: ['Fake Out', 'Flare Blitz', 'Parting Shot', 'Protect'], item: 'Sitrus Berry'}),
      makeMon({species: 'Rillaboom', ability: 'Grassy Surge', moves: ['Fake Out', 'Grassy Glide', 'Wood Hammer', 'U-turn'], item: 'Miracle Seed'}),
      makeMon({species: 'Pelipper', ability: 'Drizzle', moves: ['Hurricane', 'Weather Ball', 'Tailwind', 'Protect'], item: 'Focus Sash'}),
      makeMon({species: 'Archaludon', ability: 'Stamina', moves: ['Electro Shot', 'Draco Meteor', 'Body Press', 'Protect'], item: 'Assault Vest'}),
    ],
    [
      makeMon({species: 'Gardevoir', ability: 'Synchronize', moves: ['Moonblast', 'Dazzling Gleam', 'Trick Room', 'Protect'], item: 'Gardevoirite'}),
      makeMon({species: 'Kingambit', ability: 'Defiant', moves: ['Kowtow Cleave', 'Iron Head', 'Sucker Punch', 'Protect'], item: 'Chople Berry'}),
      makeMon({species: 'Garchomp', ability: 'Rough Skin', moves: ['Earthquake', 'Dragon Claw', 'Rock Slide', 'Protect'], item: 'Life Orb'}),
      makeMon({species: 'Amoonguss', ability: 'Regenerator', moves: ['Spore', 'Rage Powder', 'Pollen Puff', 'Protect'], item: 'Rocky Helmet'}),
    ],
    {doubles: true}
  );
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  const legal = legalSideActions(ctx, state, 0);
  const features = extractBattleFeatures(ctx, state, 0, legal);

  assert.equal(features.schemaVersion, FEATURE_SCHEMA_VERSION);
  assert.equal(features.entityCount, ENTITY_COUNT);
  assert.equal(features.entityFeatureDim, ENTITY_FEATURE_DIM);
  assert.equal(features.actionFeatureDim, ACTION_FEATURE_DIM);
  assert.equal(features.actionCount, legal.length);
  assert.ok(features.entities instanceof Float32Array);
  assert.ok(features.actions instanceof Float32Array);
  assert.equal(features.entities.length, ENTITY_COUNT * ENTITY_FEATURE_DIM);
  assert.equal(features.actions.length, legal.length * ACTION_FEATURE_DIM);
  assertAllFinite(features.entities, 'entities');
  assertAllFinite(features.actions, 'actions');

  // Verify entity token role flags: 0..3 own, 4..7 foe, 8 field
  for (let t = 0; t < 4; t++) {
    const off = t * ENTITY_FEATURE_DIM;
    assert.equal(features.entities[off + 0], 1); // present
    assert.equal(features.entities[off + 1], 1); // isOwn
    assert.equal(features.entities[off + 2], 0); // isFoe
    assert.equal(features.entities[off + 3], 0); // isFieldToken
  }
  for (let t = 4; t < 8; t++) {
    const off = t * ENTITY_FEATURE_DIM;
    assert.equal(features.entities[off + 0], 1); // present
    assert.equal(features.entities[off + 1], 0); // isOwn
    assert.equal(features.entities[off + 2], 1); // isFoe
    assert.equal(features.entities[off + 3], 0); // isFieldToken
  }
  const fOff = 8 * ENTITY_FEATURE_DIM;
  assert.equal(features.entities[fOff + 0], 1); // present
  assert.equal(features.entities[fOff + 1], 0); // isOwn
  assert.equal(features.entities[fOff + 2], 0); // isFoe
  assert.equal(features.entities[fOff + 3], 1); // isFieldToken
  assert.equal(features.entities[fOff + entityOffset('offDmgVsOppActive0')], 0);
  assert.equal(features.entities[fOff + entityOffset('incCombinedActiveThreat')], 0);
  assert.equal(features.entities[fOff + entityOffset('outspeedsOppTeamFrac')], 0);

  // Determinism check
  const features2 = extractBattleFeatures(ctx, state, 0, legal);
  assert.deepEqual(features.entities, features2.entities);
  assert.deepEqual(features.actions, features2.actions);

  // Stub inference backend check
  const actionWeights = new Float32Array(PROXY_SIGNAL_DIM * ACTION_FEATURE_DIM).fill(0.05);
  const entityWeights = new Float32Array(PROXY_SIGNAL_DIM * ENTITY_FEATURE_DIM).fill(0.01);
  const viewWeights = new Float32Array([
    1, 0, 0, 0, 0,
    0, 1, 0, 0, 0,
    0, 0, 1, 1, 0,
    0.25, 0.25, 0.2, 0.15, 0.15,
  ]);
  const stub = new Float32LinearInferenceStub({
    entityWeights,
    actionWeights,
    bias: new Float32Array(PROXY_SIGNAL_DIM),
    viewWeights,
  });
  const pred = stub.predict(features);
  assert.equal(pred.scores.length, legal.length);
  assert.equal(pred.signals?.length, legal.length * PROXY_SIGNAL_DIM);
  assertAllFinite(pred.scores, 'stub.scores');
  assertAllFinite(pred.signals!, 'stub.signals');
});

test('semantic similarity without ID table: Protect/Detect/SpikyShield, FollowMe/RagePowder, U-turn/VoltSwitch', () => {
  // 1. Protect vs Detect vs Spiky Shield on identical Pokemon
  const bProtect = createChampionsModBattle(
    [
      makeMon({species: 'Lucario', ability: 'Inner Focus', moves: ['Protect', 'Detect', 'Spiky Shield', 'Close Combat']}),
      makeMon({species: 'Garchomp', ability: 'Rough Skin', moves: ['Protect', 'Earthquake', 'Dragon Claw', 'Rock Slide']}),
    ],
    [
      makeMon({species: 'Incineroar', ability: 'Intimidate', moves: ['Flare Blitz', 'Protect']}),
      makeMon({species: 'Rillaboom', ability: 'Overgrow', moves: ['Wood Hammer', 'Protect']}),
    ],
    {doubles: true}
  );
  const ctxP = compileContextFromBattle(bProtect);
  const stP = stateFromBattle(ctxP, bProtect);
  const legP = legalSideActions(ctxP, stP, 0);

  const idxProtect = findSingleMoveActionIndex(ctxP, stP, 0, legP, 0, 0);
  const idxDetect = findSingleMoveActionIndex(ctxP, stP, 0, legP, 1, 0);
  const idxSpiky = findSingleMoveActionIndex(ctxP, stP, 0, legP, 2, 0);
  const idxCC = legP.findIndex(
    sa => sa[0]?.kind === 'move' && sa[0].moveIndex === 3 && sa[0].targetSlot === 0 && sa[1]?.kind === 'move' && sa[1].moveIndex === 0
  );
  assert.ok(idxProtect >= 0 && idxDetect >= 0 && idxSpiky >= 0 && idxCC >= 0);

  const featP = extractBattleFeatures(ctxP, stP, 0, legP);
  const vProt = sliceActionVec(featP.actions, idxProtect);
  const vDet = sliceActionVec(featP.actions, idxDetect);
  const vSpiky = sliceActionVec(featP.actions, idxSpiky);
  const vCC = sliceActionVec(featP.actions, idxCC);

  assert.ok(cosineSimilarity(vProt, vDet) > 0.99, `Protect vs Detect sim=${cosineSimilarity(vProt, vDet)}`);
  assert.ok(cosineSimilarity(vProt, vSpiky) > 0.99, `Protect vs Spiky Shield sim=${cosineSimilarity(vProt, vSpiky)}`);
  assert.ok(cosineSimilarity(vProt, vCC) < 0.7, `Protect vs Close Combat sim=${cosineSimilarity(vProt, vCC)}`);

  // 2. Follow Me vs Rage Powder vs Helping Hand vs Moonblast
  const bRedirect = createChampionsModBattle(
    [
      makeMon({species: 'Clefable', ability: 'Unaware', moves: ['Follow Me', 'Rage Powder', 'Helping Hand', 'Moonblast']}),
      makeMon({species: 'Gardevoir', ability: 'Synchronize', moves: ['Protect', 'Moonblast']}),
    ],
    [
      makeMon({species: 'Incineroar', ability: 'Intimidate', moves: ['Flare Blitz', 'Protect']}),
      makeMon({species: 'Gholdengo', ability: 'Good as Gold', moves: ['Make It Rain', 'Protect']}),
    ],
    {doubles: true}
  );
  const ctxR = compileContextFromBattle(bRedirect);
  const stR = stateFromBattle(ctxR, bRedirect);
  const legR = legalSideActions(ctxR, stR, 0);
  const idxFollow = findSingleMoveActionIndex(ctxR, stR, 0, legR, 0, 0);
  const idxRage = findSingleMoveActionIndex(ctxR, stR, 0, legR, 1, 0);
  const idxHH = findSingleMoveActionIndex(ctxR, stR, 0, legR, 2, 0);
  assert.ok(idxFollow >= 0 && idxRage >= 0 && idxHH >= 0);

  const featR = extractBattleFeatures(ctxR, stR, 0, legR);
  const vFollow = sliceActionVec(featR.actions, idxFollow);
  const vRage = sliceActionVec(featR.actions, idxRage);
  const vHH = sliceActionVec(featR.actions, idxHH);
  assert.ok(cosineSimilarity(vFollow, vRage) > 0.99, `Follow Me vs Rage Powder sim=${cosineSimilarity(vFollow, vRage)}`);
  assert.ok(cosineSimilarity(vFollow, vHH) < cosineSimilarity(vFollow, vRage) - 0.1);

  // 3. U-turn vs Volt Switch on balanced attacker against neutral defender
  const bPivot = createChampionsModBattle(
    [
      makeMon({species: 'Mew', ability: 'Synchronize', moves: ['U-turn', 'Volt Switch', 'Protect', 'Swords Dance']}),
      makeMon({species: 'Clefable', ability: 'Unaware', moves: ['Protect', 'Moonblast']}),
      makeMon({species: 'Incineroar', ability: 'Intimidate', moves: ['Flare Blitz', 'Protect']}),
    ],
    [
      makeMon({species: 'Porygon2', ability: 'Trace', moves: ['Ice Beam', 'Protect']}),
      makeMon({species: 'Snorlax', ability: 'Thick Fat', moves: ['Body Slam', 'Protect']}),
    ],
    {doubles: true}
  );
  const ctxPv = compileContextFromBattle(bPivot);
  const stPv = stateFromBattle(ctxPv, bPivot);
  const legPv = legalSideActions(ctxPv, stPv, 0);
  const idxUturn = legPv.findIndex(
    sa => sa[0]?.kind === 'move' && sa[0].moveIndex === 0 && sa[0].targetSlot === 0 && sa[1]?.kind === 'move' && sa[1].moveIndex === 0
  );
  const idxVolt = legPv.findIndex(
    sa => sa[0]?.kind === 'move' && sa[0].moveIndex === 1 && sa[0].targetSlot === 0 && sa[1]?.kind === 'move' && sa[1].moveIndex === 0
  );
  const idxSD = findSingleMoveActionIndex(ctxPv, stPv, 0, legPv, 3, 0);
  assert.ok(idxUturn >= 0 && idxVolt >= 0 && idxSD >= 0);

  const featPv = extractBattleFeatures(ctxPv, stPv, 0, legPv);
  const vUturn = sliceActionVec(featPv.actions, idxUturn);
  const vVolt = sliceActionVec(featPv.actions, idxVolt);
  const vSD = sliceActionVec(featPv.actions, idxSD);
  const simPivotJoint = cosineSimilarity(vUturn, vVolt);
  const simNonPivotJoint = cosineSimilarity(vUturn, vSD);
  const simPivotSlot0 = cosineSimilarity(
    vUturn.subarray(0, SLOT_ACTION_FEATURE_DIM),
    vVolt.subarray(0, SLOT_ACTION_FEATURE_DIM)
  );
  const simNonPivotSlot0 = cosineSimilarity(
    vUturn.subarray(0, SLOT_ACTION_FEATURE_DIM),
    vSD.subarray(0, SLOT_ACTION_FEATURE_DIM)
  );
  assert.ok(simPivotJoint > 0.85, `U-turn vs Volt Switch joint sim=${simPivotJoint}`);
  assert.ok(simPivotSlot0 > 0.78, `U-turn vs Volt Switch slot0 sim=${simPivotSlot0}`);
  assert.ok(
    simPivotSlot0 > simNonPivotSlot0 + 0.15,
    `expected slot0 pivot sim (${simPivotSlot0}) > non-pivot sim (${simNonPivotSlot0})`
  );
  assert.ok(
    simPivotJoint > simNonPivotJoint + 0.10,
    `expected joint pivot sim (${simPivotJoint}) > non-pivot sim (${simNonPivotJoint})`
  );
});

test('zero ID leakage: arbitrary renaming of speciesId, name, move.id, abilityId, and itemId leaves tensors identical', () => {
  const battle = createChampionsModBattle(
    [
      makeMon({species: 'Incineroar', ability: 'Intimidate', moves: ['Fake Out', 'Flare Blitz', 'U-turn', 'Protect'], item: 'Sitrus Berry'}),
      makeMon({species: 'Gardevoir', ability: 'Synchronize', moves: ['Moonblast', 'Dazzling Gleam', 'Trick Room', 'Protect'], item: 'Gardevoirite'}),
      makeMon({species: 'Rillaboom', ability: 'Grassy Surge', moves: ['Grassy Glide', 'Wood Hammer', 'Protect', 'High Horsepower'], item: 'Miracle Seed'}),
    ],
    [
      makeMon({species: 'Kingambit', ability: 'Defiant', moves: ['Kowtow Cleave', 'Iron Head', 'Sucker Punch', 'Protect'], item: 'Focus Sash'}),
      makeMon({species: 'Pelipper', ability: 'Drizzle', moves: ['Hurricane', 'Weather Ball', 'Tailwind', 'Protect'], item: 'Damp Rock'}),
    ],
    {doubles: true}
  );
  const ctxOrig = compileContextFromBattle(battle);
  const stateOrig = stateFromBattle(ctxOrig, battle);
  const legalOrig = legalSideActions(ctxOrig, stateOrig, 0);
  const fOrig = extractBattleFeatures(ctxOrig, stateOrig, 0, legalOrig);

  // Clone and replace every ID & name string with completely novel unseen tokens
  const ctxRenamed: StaticBattleContext = {
    ...ctxOrig,
    sides: [
      {
        ...ctxOrig.sides[0],
        name: 'UnseenPlayerA',
        team: ctxOrig.sides[0].team.map((sp, i) => ({
          ...sp,
          speciesId: `unseenspecies_a_${i}`,
          name: `UnseenName_A_${i}`,
          abilityId: `unseenability_a_${i}`,
          itemId: `unseenitem_a_${i}`,
          megaForme: sp.megaForme
            ? {
                ...sp.megaForme,
                speciesId: `unseenmega_a_${i}`,
                name: `UnseenMega_A_${i}`,
                abilityId: `unseenmegaab_a_${i}`,
              }
            : null,
          moves: sp.moves.map((mv, m) => ({
            ...mv,
            id: `unseenmove_a_${i}_${m}`,
            name: `UnseenMove_A_${i}_${m}`,
          })),
        })),
      },
      {
        ...ctxOrig.sides[1],
        name: 'UnseenPlayerB',
        team: ctxOrig.sides[1].team.map((sp, i) => ({
          ...sp,
          speciesId: `unseenspecies_b_${i}`,
          name: `UnseenName_B_${i}`,
          abilityId: `unseenability_b_${i}`,
          itemId: `unseenitem_b_${i}`,
          moves: sp.moves.map((mv, m) => ({
            ...mv,
            id: `unseenmove_b_${i}_${m}`,
            name: `UnseenMove_B_${i}_${m}`,
          })),
        })),
      },
    ],
  };
  const stateRenamed = cloneState(stateOrig);
  const fRenamed = extractBattleFeatures(ctxRenamed, stateRenamed, 0, legalOrig);

  assert.deepEqual(fRenamed.entities, fOrig.entities);
  assert.deepEqual(fRenamed.actions, fOrig.actions);
});

test('real-time engine expectations and joint slot-synergy checks', () => {
  const battle = createChampionsModBattle(
    [
      makeMon({species: 'Incineroar', ability: 'Intimidate', moves: ['Fake Out', 'Flare Blitz', 'Tailwind', 'Protect']}),
      makeMon({species: 'Garchomp', ability: 'Rough Skin', moves: ['Earthquake', 'Dragon Claw', 'Protect', 'Rock Slide']}),
    ],
    [
      makeMon({species: 'Gengar', ability: 'Levitate', moves: ['Shadow Ball', 'Sludge Bomb', 'Protect']}),
      makeMon({species: 'Kingambit', ability: 'Defiant', moves: ['Kowtow Cleave', 'Iron Head', 'Protect'], item: 'Focus Sash'}),
    ],
    {doubles: true}
  );
  const ctx = compileContextFromBattle(battle);
  const stateTurn0 = stateFromBattle(ctx, battle);
  // Compact engine uses activeTurns === 0 on the turn a Pokemon switches in (turn.ts:5309).
  stateTurn0.sides[0].pokemon[0].activeTurns = 0;
  const legal0 = legalSideActions(ctx, stateTurn0, 0);
  const f0 = extractBattleFeatures(ctx, stateTurn0, 0, legal0);

  // Fake Out at activeTurns === 0 should NOT be failureGuaranteed
  const idxFakeOut = legal0.findIndex(
    sa => sa[0]?.kind === 'move' && sa[0].moveIndex === 0 && sa[0].targetSlot === 1 && sa[1]?.kind === 'move' && sa[1].moveIndex === 2
  );
  assert.ok(idxFakeOut >= 0);
  assert.equal(f0.actions[idxFakeOut * ACTION_FEATURE_DIM + slotOffset(0, 'failureGuaranteed')], 0);
  assert.equal(f0.actions[idxFakeOut * ACTION_FEATURE_DIM + slotOffset(0, 'mfFakeOutOrFlinchPrio')], 1);

  // Fake Out at activeTurns > 0 MUST be failureGuaranteed === 1
  const stateTurn1 = cloneState(stateTurn0);
  stateTurn1.sides[0].pokemon[0].activeTurns = 1;
  stateTurn1.sides[0].tailwindTurns = 3; // Also mark Tailwind active
  const f1 = extractBattleFeatures(ctx, stateTurn1, 0, legal0);
  assert.equal(f1.actions[idxFakeOut * ACTION_FEATURE_DIM + slotOffset(0, 'failureGuaranteed')], 1);

  const idxTailwind = legal0.findIndex(
    sa => sa[0]?.kind === 'move' && sa[0].moveIndex === 2 && sa[1]?.kind === 'move' && sa[1].moveIndex === 2
  );
  assert.ok(idxTailwind >= 0);
  assert.equal(f0.actions[idxTailwind * ACTION_FEATURE_DIM + slotOffset(0, 'failureGuaranteed')], 0);
  assert.equal(f1.actions[idxTailwind * ACTION_FEATURE_DIM + slotOffset(0, 'failureGuaranteed')], 1);

  // Earthquake + Protect ally -> spreadPlusProtect === 1, spreadHitsVulnerableAlly === 0
  const idxEqProt = legal0.findIndex(
    sa => sa[0]?.kind === 'move' && sa[0].moveIndex === 3 && sa[1]?.kind === 'move' && sa[1].moveIndex === 0
  );
  // Earthquake + Flare Blitz (non-protecting Fire/Dark Incineroar vulnerable to Ground!) -> spreadHitsVulnerableAlly === 1
  const idxEqVuln = legal0.findIndex(
    sa => sa[0]?.kind === 'move' && sa[0].moveIndex === 1 && sa[0].targetSlot === 1 && sa[1]?.kind === 'move' && sa[1].moveIndex === 0
  );
  assert.ok(idxEqProt >= 0 && idxEqVuln >= 0);
  assert.equal(f0.actions[idxEqProt * ACTION_FEATURE_DIM + jointOffset(6)], 1); // spreadPlusProtect
  assert.equal(f0.actions[idxEqProt * ACTION_FEATURE_DIM + jointOffset(8)], 0); // spreadHitsVulnerableAlly
  assert.equal(f0.actions[idxEqVuln * ACTION_FEATURE_DIM + jointOffset(8)], 1); // spreadHitsVulnerableAlly

  // Earthquake on Levitate Gengar (slot 0) deals 0 damage; Flare Blitz on Focus Sash Kingambit (slot 1) is sash-blocked from OHKO
  assert.equal(f0.actions[idxEqVuln * ACTION_FEATURE_DIM + slotOffset(1, 'expDmgFracFoe0')], 0);
  assert.ok(f0.actions[idxEqVuln * ACTION_FEATURE_DIM + slotOffset(1, 'expDmgFracFoe1')] > 0.4);
  assert.equal(f0.actions[idxEqVuln * ACTION_FEATURE_DIM + slotOffset(0, 'ohkoProbFoe1')], 0);
  if (f0.actions[idxEqVuln * ACTION_FEATURE_DIM + slotOffset(0, 'expDmgFracFoe1')] >= 1.0) {
    assert.equal(f0.actions[idxEqVuln * ACTION_FEATURE_DIM + slotOffset(0, 'foeSashOrSturdyBlocksOhko')], 1);
  }

  // Protect at streak >= 3 still has non-zero probability (1/27) and is NOT failureGuaranteed
  const idxProtProt = legal0.findIndex(
    sa => sa[0]?.kind === 'move' && sa[0].moveIndex === 3 && sa[1]?.kind === 'move' && sa[1].moveIndex === 2
  );
  assert.ok(idxProtProt >= 0);
  const stateStreak3 = cloneState(stateTurn0);
  stateStreak3.sides[0].pokemon[0].protectStreak = 3;
  const fStreak3 = extractBattleFeatures(ctx, stateStreak3, 0, legal0);
  assert.equal(fStreak3.actions[idxProtProt * ACTION_FEATURE_DIM + slotOffset(0, 'failureGuaranteed')], 0);
  assert.ok(
    Math.abs(fStreak3.actions[idxProtProt * ACTION_FEATURE_DIM + slotOffset(0, 'protectSuccessProb')] - 1 / 27) < 1e-6
  );

  // Trick Room flips speed comparison
  const idxDragonClawGengar = legal0.findIndex(
    sa => sa[0]?.kind === 'move' && sa[0].moveIndex === 3 && sa[1]?.kind === 'move' && sa[1].moveIndex === 1 && sa[1].targetSlot === 0
  );
  assert.ok(idxDragonClawGengar >= 0);
  const garchompOutspeedsNormal = f0.actions[idxDragonClawGengar * ACTION_FEATURE_DIM + slotOffset(1, 'outspeedsFoe0')];
  const stateTr = cloneState(stateTurn0);
  stateTr.field.trickRoomTurns = 4;
  const fTr = extractBattleFeatures(ctx, stateTr, 0, legal0);
  const garchompOutspeedsTr = fTr.actions[idxDragonClawGengar * ACTION_FEATURE_DIM + slotOffset(1, 'outspeedsFoe0')];
  assert.notEqual(garchompOutspeedsNormal, garchompOutspeedsTr);
});

test('zero NaN/Infinity across all 30 Champions doubles replays and edge battle phases', () => {
  const replayDir = path.resolve(__dirname, '../../data/champions-replays/doubles');
  const files = fs.readdirSync(replayDir).filter(f => f.endsWith('.json')).sort();
  assert.equal(files.length, 30);

  let checkedReplays = 0;
  for (const file of files) {
    const built = buildMidgameStateFromReplay(path.join(replayDir, file), 2);
    if (!built) continue;
    checkedReplays++;
    for (const sideIdx of [0, 1] as const) {
      const legal = legalSideActions(built.ctx, built.state, sideIdx);
      const feat = extractBattleFeatures(built.ctx, built.state, sideIdx, legal);
      assert.equal(feat.entities.length, ENTITY_COUNT * ENTITY_FEATURE_DIM);
      assert.equal(feat.actions.length, legal.length * ACTION_FEATURE_DIM);
      assertAllFinite(feat.entities, `${file}:side${sideIdx}:entities`);
      assertAllFinite(feat.actions, `${file}:side${sideIdx}:actions`);
    }
  }
  assert.ok(checkedReplays >= 20, `Expected >=20 supported replay states, got ${checkedReplays}`);

  // Edge phases: distributional HpDist, forced-switch phase, and ended phase (0 legal actions)
  const battle = createChampionsModBattle(
    [
      makeMon({species: 'Charizard', ability: 'Blaze', moves: ['Heat Wave', 'Protect'], item: 'Charizardite Y'}),
      makeMon({species: 'Venusaur', ability: 'Chlorophyll', moves: ['Sludge Bomb', 'Protect']}),
      makeMon({species: 'Incineroar', ability: 'Intimidate', moves: ['Flare Blitz', 'Protect']}),
    ],
    [
      makeMon({species: 'Garchomp', ability: 'Rough Skin', moves: ['Earthquake', 'Protect']}),
      makeMon({species: 'Gengar', ability: 'Levitate', moves: ['Shadow Ball', 'Protect']}),
    ],
    {doubles: true}
  );
  const ctx = compileContextFromBattle(battle);
  const st = stateFromBattle(ctx, battle);
  st.sides[0].pokemon[0].hpDist = [{hp: 50, prob: 0.4}, {hp: 100, prob: 0.6}];
  st.sides[0].pokemon[1].hp = 0;
  st.sides[0].pokemon[1].fainted = true;
  st.phase = {
    kind: 'switch',
    pendingSlots: [{side: 0, slot: 1}],
    remainingActions: [],
    needsEndOfTurn: false,
  };
  const swLegal = legalSideActions(ctx, st, 0);
  const swFeat = extractBattleFeatures(ctx, st, 0, swLegal);
  assertAllFinite(swFeat.entities, 'switchPhase.entities');
  assertAllFinite(swFeat.actions, 'switchPhase.actions');

  st.phase = {kind: 'ended', winner: 0};
  const endLegal = legalSideActions(ctx, st, 0);
  assert.equal(endLegal.length, 0);
  const endFeat = extractBattleFeatures(ctx, st, 0, endLegal);
  assert.equal(endFeat.actionCount, 0);
  assert.equal(endFeat.actions.length, 0);
  assertAllFinite(endFeat.entities, 'endedPhase.entities');
});

test('v2 team matchup features capture non-STAB OHKO threat, sash cap, bench counter, and anti-switch-in move features', () => {
  // Own side:
  //   0: Garchomp (4x weak to Ice, holds Focus Sash at full HP)
  //   1: Arcanine (pure Fire -> resists Ice, weak to Water)
  //   2: Gastrodon (Storm Drain, Water/Ground -> immune to Electric, resists Fire/Rock)
  // Foe side:
  //   0: Pelipper (Water/Flying, non-STAB Ice Beam OHKOs Garchomp, resisted by Arcanine)
  //   1: Pikachu (Electric -> threatens Arcanine, walled by Gastrodon)
  //   2: Gengar (Levitate -> immune to Earthquake!)
  //   3: Gyarados (Intimidate, Water/Flying -> threatens Arcanine, immune to Ground!)
  const battle = createChampionsModBattle(
    [
      makeMon({species: 'Garchomp', ability: 'Rough Skin', moves: ['Earthquake', 'Dragon Claw', 'Protect'], item: 'Focus Sash'}),
      makeMon({species: 'Arcanine', ability: 'Flash Fire', moves: ['Flamethrower', 'Extreme Speed', 'Protect']}),
      makeMon({species: 'Gastrodon', ability: 'Storm Drain', moves: ['Earth Power', 'Scald', 'Protect']}),
    ],
    [
      makeMon({species: 'Pelipper', ability: 'Keen Eye', moves: ['Ice Beam', 'Protect'], item: 'Life Orb', nature: 'Modest', evs: {spa: 252}}),
      makeMon({species: 'Pikachu', ability: 'Static', moves: ['Thunderbolt', 'Quick Attack', 'Protect'], item: 'Light Ball', evs: {spa: 252}}),
      makeMon({species: 'Gengar', ability: 'Levitate', moves: ['Shadow Ball', 'Sludge Bomb', 'Protect']}),
      makeMon({species: 'Gyarados', ability: 'Intimidate', moves: ['Waterfall', 'Protect']}),
    ],
    {doubles: true}
  );
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  const legal = legalSideActions(ctx, state, 0);
  const feat = extractBattleFeatures(ctx, state, 0, legal);

  // 1. Garchomp (own token 0) sees non-STAB Ice Beam OHKO threat from foe active slot 0 (Pelipper)
  const garchompInc0 = feat.entities[0 * ENTITY_FEATURE_DIM + entityOffset('incDmgFromOppActive0')];
  const garchompCombined = feat.entities[0 * ENTITY_FEATURE_DIM + entityOffset('incCombinedActiveThreat')];
  assert.ok(garchompInc0 >= 0.99, `Expected non-STAB Ice Beam threat >= 0.99 on Garchomp, got ${garchompInc0}`);
  assert.ok(garchompCombined >= 0.49, `Expected incCombinedActiveThreat >= 0.49 on Garchomp, got ${garchompCombined}`);

  // Symmetrically, Pelipper (foe token 4) sees offDmgVsOppActive0 >= 0.99,
  // but offOhkoThreatOppActive is capped at 0.85 because Garchomp has intact Focus Sash!
  const pelipperOff0 = feat.entities[4 * ENTITY_FEATURE_DIM + entityOffset('offDmgVsOppActive0')];
  const pelipperOhko = feat.entities[4 * ENTITY_FEATURE_DIM + entityOffset('offOhkoThreatOppActive')];
  assert.ok(pelipperOff0 >= 0.99, `Expected Pelipper offDmgVsOppActive0 >= 0.99, got ${pelipperOff0}`);
  assert.ok(Math.abs(pelipperOhko - 0.85) < 1e-6, `Expected Sash cap 0.85 on offOhkoThreatOppActive, got ${pelipperOhko}`);

  // Pikachu's Quick Attack registers positive-priority threat
  const arcIncPrio = feat.entities[1 * ENTITY_FEATURE_DIM + entityOffset('incPriorityThreatFromOppActive')];
  assert.ok(arcIncPrio > 0.05, `Expected positive priority threat from Pikachu Quick Attack, got ${arcIncPrio}`);

  // 2. Bench counter visibility: Gyarados on foe bench deals Water damage to Arcanine (own token 1)
  const arcIncBench = feat.entities[1 * ENTITY_FEATURE_DIM + entityOffset('incMaxDmgFromOppBench')];
  assert.ok(arcIncBench > 0.4, `Expected Gyarados bench threat on Arcanine > 0.4, got ${arcIncBench}`);

  // 3. Anti-switch-in move features on slot 0 (Garchomp)
  // Earthquake (moveIndex 0) -> Gengar (Levitate) and Gyarados (Flying) are both Ground-immune!
  const idxEq = legal.findIndex(
    sa => sa[0]?.kind === 'move' && sa[0].moveIndex === 0 && sa[1]?.kind === 'move' && sa[1].moveIndex === 2
  );
  // Dragon Claw (moveIndex 1, targetSlot 0) -> neither Gengar nor Gyarados is immune to Dragon!
  const idxDragonClaw = legal.findIndex(
    sa => sa[0]?.kind === 'move' && sa[0].moveIndex === 1 && sa[0].targetSlot === 0 && sa[1]?.kind === 'move' && sa[1].moveIndex === 2
  );
  assert.ok(idxEq >= 0 && idxDragonClaw >= 0);

  assert.equal(feat.actions[idxEq * ACTION_FEATURE_DIM + slotOffset(0, 'foeBenchHasImmunityOrAbsorb')], 1);
  assert.equal(feat.actions[idxEq * ACTION_FEATURE_DIM + slotOffset(0, 'foeBenchMinDmgFrac')], 0);
  assert.equal(feat.actions[idxDragonClaw * ACTION_FEATURE_DIM + slotOffset(0, 'foeBenchHasImmunityOrAbsorb')], 0);
  assert.ok(feat.actions[idxDragonClaw * ACTION_FEATURE_DIM + slotOffset(0, 'foeBenchMinDmgFrac')] > 0.1);

  // 4. slotIncomingThreatFrac & swBestBenchThreatReduction on slot 1 (Arcanine switching to Gastrodon, benchIndex 2)
  const idxArcAttack = idxEq; // slot 1 uses Protect (moveIndex 2)
  const idxArcSwitchGastro = legal.findIndex(
    sa => sa[0]?.kind === 'move' && sa[0].moveIndex === 2 && sa[1]?.kind === 'switch' && sa[1].benchIndex === 2
  );
  assert.ok(idxArcSwitchGastro >= 0);
  const arcThreat = feat.actions[idxArcAttack * ACTION_FEATURE_DIM + slotOffset(1, 'slotIncomingThreatFrac')];
  const swThreat = feat.actions[idxArcSwitchGastro * ACTION_FEATURE_DIM + slotOffset(1, 'slotIncomingThreatFrac')];
  const swReduction = feat.actions[idxArcSwitchGastro * ACTION_FEATURE_DIM + slotOffset(1, 'swBestBenchThreatReduction')];
  assert.ok(arcThreat > 0.15, `Expected Arcanine incoming threat > 0.15, got ${arcThreat}`);
  assert.equal(swThreat, arcThreat);
  assert.ok(swReduction > 0.1, `Expected switching Arcanine -> Gastrodon to reduce threat (> 0.1), got ${swReduction}`);
  assert.equal(feat.actions[idxArcAttack * ACTION_FEATURE_DIM + slotOffset(1, 'swBestBenchThreatReduction')], 0);
});
