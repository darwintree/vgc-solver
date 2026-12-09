import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import {performance} from 'node:perf_hooks';
import test from 'node:test';
import {
  compileContextFromBattle,
  createChampionsModBattle,
  legalSideActions,
  stateFromBattle,
  type DynamicState,
  type SideAction,
  type StaticBattleContext,
} from '../src/engine';
import {
  ACTION_FEATURE_DIM,
  ENTITY_COUNT,
  ENTITY_FEATURE_DIM,
  FEATURE_SCHEMA_VERSION,
  Float32PrunerBackend,
  STRATIFIED_CATEGORY_BUDGETS,
  WORLD_ENTITY_COUNT,
  WORLD_ENTITY_DIM,
  WORLD_GLOBAL_FIELD_NAMES,
  WORLD_MON_FIELD_NAMES,
  buildStratifiedCounterPool,
  computeObjectiveEntityMatrix,
  createPruningBackend,
  extractBattleFeatures,
  formatPhase1Report,
  loadFloat32PrunerFromFile,
  pickMatchupReplacementAction,
  runPhase1Evaluation,
  sampleTrainingStates,
  type ActionPruningModel,
  type ExtractedFeatures,
  type PrunerWeightManifest,
} from '../src/pruning';

const EXPORT_WORLD_SCRIPT_PATH = path.resolve(__dirname, '../../scripts/export-world-dataset.mjs');
const EVAL_SCRIPT_PATH = path.resolve(__dirname, '../../scripts/pruning-phase1-eval.mjs');

function makeRng(seed: number): () => number {
  let s = seed >>> 0;
  return () => {
    s = (s + 0x9e3779b9) >>> 0;
    let z = s;
    z = Math.imul(z ^ (z >>> 16), 0x85ebca6b) >>> 0;
    z = Math.imul(z ^ (z >>> 13), 0xc2b2ae35) >>> 0;
    return ((z ^ (z >>> 16)) >>> 0) / 4294967296;
  };
}

function refSilu(x: number): number {
  return x / (1 + Math.exp(-x));
}

function refMatVec(x: number[], w: Float32Array, b: Float32Array, outDim: number, inDim: number): number[] {
  const out = new Array<number>(outDim);
  for (let o = 0; o < outDim; o++) {
    let s = b[o];
    for (let i = 0; i < inDim; i++) s += x[i] * w[o * inDim + i];
    out[o] = s;
  }
  return out;
}

function refLayerNorm(x: number[], g: Float32Array, b: Float32Array): number[] {
  const n = x.length;
  const mean = x.reduce((a, v) => a + v, 0) / n;
  const variance = x.reduce((a, v) => a + (v - mean) * (v - mean), 0) / n;
  const denom = Math.sqrt(variance + 1e-5);
  return x.map((v, i) => ((v - mean) / denom) * g[i] + b[i]);
}

function buildSyntheticV2ModelBundle(opts: {
  D: number;
  H: number;
  F: number;
  P: number;
  seed?: number;
}): {manifest: PrunerWeightManifest; bin: Buffer; rawTensors: Record<string, Float32Array>} {
  const {D, H, F, P} = opts;
  const E = ENTITY_FEATURE_DIM;
  const A = ACTION_FEATURE_DIM;
  const rng = makeRng(opts.seed ?? 2027);

  const specs: Array<[string, number[]]> = [
    ['entity_mean', [E]],
    ['entity_std', [E]],
    ['action_mean', [A]],
    ['action_std', [A]],
    ['e_in_w', [D, E]],
    ['e_in_b', [D]],
    ['ln1_g', [D]],
    ['ln1_b', [D]],
    ['q_w', [D, D]],
    ['q_b', [D]],
    ['k_w', [D, D]],
    ['k_b', [D]],
    ['v_w', [D, D]],
    ['v_b', [D]],
    ['o_w', [D, D]],
    ['o_b', [D]],
    ['ln2_g', [D]],
    ['ln2_b', [D]],
    ['ff1_w', [F, D]],
    ['ff1_b', [F]],
    ['ff2_w', [D, F]],
    ['ff2_b', [D]],
    ['ln_out_g', [D]],
    ['ln_out_b', [D]],
    ['pool_w', [D, 3 * D]],
    ['pool_b', [D]],
    ['film_g_w', [D, D]],
    ['film_g_b', [D]],
    ['film_b_w', [D, D]],
    ['film_b_b', [D]],
    ['a_in_w', [D, A]],
    ['a_in_b', [D]],
    ['ln_a1_g', [D]],
    ['ln_a1_b', [D]],
    ['a_h1_w', [D, D]],
    ['a_h1_b', [D]],
    ['ln_a2_g', [D]],
    ['ln_a2_b', [D]],
    ['p1_w', [P, D]],
    ['p1_b', [P]],
    ['p2_w', [1, P]],
    ['p2_b', [1]],
  ];

  const rawTensors: Record<string, Float32Array> = {};
  const tensorMeta: Record<string, {shape: number[]; offsetBytes: number; length: number}> = {};
  let offsetBytes = 0;

  for (const [name, shape] of specs) {
    const len = shape.reduce((a, b) => a * b, 1);
    const arr = new Float32Array(len);
    for (let i = 0; i < len; i++) {
      if (name === 'entity_std' || name === 'action_std') {
        arr[i] = 0.5 + rng() * 1.5;
      } else if (name.endsWith('_g') && name.startsWith('ln')) {
        arr[i] = 0.8 + rng() * 0.4;
      } else {
        arr[i] = (rng() * 2 - 1) * 0.25;
      }
    }
    rawTensors[name] = arr;
    tensorMeta[name] = {shape, offsetBytes, length: len};
    offsetBytes += len * 4;
  }

  const bin = Buffer.alloc(offsetBytes);
  for (const [name] of specs) {
    const arr = rawTensors[name];
    const off = tensorMeta[name].offsetBytes;
    for (let i = 0; i < arr.length; i++) {
      bin.writeFloatLE(arr[i], off + i * 4);
    }
  }

  const manifest: PrunerWeightManifest = {
    format: 'vgc-pruner-v2',
    schemaVersion: FEATURE_SCHEMA_VERSION,
    entityCount: ENTITY_COUNT,
    entityDim: E,
    actionDim: A,
    signalDim: 0,
    signalNames: [],
    hiddenDim: D,
    numHeads: H,
    ffnDim: F,
    hasSignalHead: false,
    hasPruneHead: true,
    pruneHiddenDim: P,
    weightsFile: 'model.bin',
    tensors: tensorMeta,
  };

  return {manifest, bin, rawTensors};
}

function refForwardV2(
  t: Record<string, Float32Array>,
  D: number,
  H: number,
  F: number,
  P: number,
  features: ExtractedFeatures
): number[] {
  const E = ENTITY_FEATURE_DIM;
  const A = ACTION_FEATURE_DIM;
  const clamp10 = (v: number) => Math.max(-10, Math.min(10, v));

  const xE: number[][] = [];
  for (let tok = 0; tok < ENTITY_COUNT; tok++) {
    const row = new Array<number>(E);
    for (let j = 0; j < E; j++) {
      row[j] = clamp10((features.entities[tok * E + j] - t.entity_mean[j]) / Math.max(1e-5, t.entity_std[j]));
    }
    xE.push(row);
  }

  const h0 = xE.map(row => refMatVec(row, t.e_in_w, t.e_in_b, D, E).map(refSilu));
  const ln1 = h0.map(row => refLayerNorm(row, t.ln1_g, t.ln1_b));
  const q = ln1.map(row => refMatVec(row, t.q_w, t.q_b, D, D));
  const k = ln1.map(row => refMatVec(row, t.k_w, t.k_b, D, D));
  const v = ln1.map(row => refMatVec(row, t.v_w, t.v_b, D, D));

  const Dh = D / H;
  const scale = 1 / Math.sqrt(Dh);
  const attn = Array.from({length: ENTITY_COUNT}, () => new Array<number>(D).fill(0));
  for (let h = 0; h < H; h++) {
    const hOff = h * Dh;
    for (let tq = 0; tq < ENTITY_COUNT; tq++) {
      const logits = new Array<number>(ENTITY_COUNT);
      for (let tk = 0; tk < ENTITY_COUNT; tk++) {
        let dot = 0;
        for (let m = 0; m < Dh; m++) dot += q[tq][hOff + m] * k[tk][hOff + m];
        logits[tk] = dot * scale;
      }
      const maxL = Math.max(...logits);
      const exps = logits.map(l => Math.exp(l - maxL));
      const sumE = exps.reduce((a, b) => a + b, 0);
      for (let tk = 0; tk < ENTITY_COUNT; tk++) {
        const prob = exps[tk] / sumE;
        for (let m = 0; m < Dh; m++) attn[tq][hOff + m] += prob * v[tk][hOff + m];
      }
    }
  }

  const h1 = attn.map((row, tok) => {
    const proj = refMatVec(row, t.o_w, t.o_b, D, D);
    return proj.map((val, d) => h0[tok][d] + val);
  });
  const ln2 = h1.map(row => refLayerNorm(row, t.ln2_g, t.ln2_b));
  const h2 = ln2.map((row, tok) => {
    const ff1 = refMatVec(row, t.ff1_w, t.ff1_b, F, D).map(refSilu);
    const ff2 = refMatVec(ff1, t.ff2_w, t.ff2_b, D, F);
    return ff2.map((val, d) => h1[tok][d] + val);
  });
  const hn = h2.map(row => refLayerNorm(row, t.ln_out_g, t.ln_out_b));

  const poolOwn = new Array<number>(D).fill(0);
  const poolFoe = new Array<number>(D).fill(0);
  for (let d = 0; d < D; d++) {
    poolOwn[d] = (hn[0][d] + hn[1][d] + hn[2][d] + hn[3][d]) / 4;
    poolFoe[d] = (hn[4][d] + hn[5][d] + hn[6][d] + hn[7][d]) / 4;
  }
  const pool = [...poolOwn, ...poolFoe, ...hn[8]];
  const ctx = refMatVec(pool, t.pool_w, t.pool_b, D, 3 * D).map(refSilu);
  const fg = refMatVec(ctx, t.film_g_w, t.film_g_b, D, D).map(x => 1 + x);
  const fb = refMatVec(ctx, t.film_b_w, t.film_b_b, D, D);

  const pruneScores: number[] = [];
  for (let i = 0; i < features.actionCount; i++) {
    const xA = new Array<number>(A);
    for (let j = 0; j < A; j++) {
      xA[j] = clamp10((features.actions[i * A + j] - t.action_mean[j]) / Math.max(1e-5, t.action_std[j]));
    }
    const a0 = refMatVec(xA, t.a_in_w, t.a_in_b, D, A).map(refSilu);
    const a0Norm = refLayerNorm(a0, t.ln_a1_g, t.ln_a1_b);
    const a1 = a0Norm.map((v, d) => v * fg[d] + fb[d]);
    const h1Act = refMatVec(a1, t.a_h1_w, t.a_h1_b, D, D).map(refSilu);
    const a2 = a1.map((v, d) => v + h1Act[d]);
    const a3 = refLayerNorm(a2, t.ln_a2_g, t.ln_a2_b);
    const pH = refMatVec(a3, t.p1_w, t.p1_b, P, D).map(refSilu);
    const pOut = refMatVec(pH, t.p2_w, t.p2_b, 1, P);
    pruneScores.push(pOut[0]);
  }
  return pruneScores;
}

function makeBattleFixture(
  p1Sets: Array<{species: string; item?: string; ability: string; moves: string[]; nature?: string}>,
  p2Sets: Array<{species: string; item?: string; ability: string; moves: string[]; nature?: string}>
): {ctx: StaticBattleContext; state: DynamicState} {
  const toTeam = (sets: typeof p1Sets) =>
    sets.map(s => ({
      name: s.species,
      species: s.species,
      item: s.item ?? '',
      ability: s.ability,
      moves: s.moves,
      nature: s.nature ?? 'Serious',
      evs: {hp: 0, atk: 0, def: 0, spa: 0, spd: 0, spe: 0},
      ivs: {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31},
      level: 50,
    }));
  const battle = createChampionsModBattle(toTeam(p1Sets), toTeam(p2Sets), {doubles: true});
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  return {ctx, state};
}

function idxOfMonDim(actionIdx: number, row: number, dim: number): number {
  return actionIdx * WORLD_ENTITY_COUNT * WORLD_ENTITY_DIM + row * WORLD_ENTITY_DIM + dim;
}

test('world-model schema constants, shapes, determinism, zero NaN/Inf, and <4 padding', () => {
  assert.equal(WORLD_ENTITY_COUNT, 9);
  assert.equal(WORLD_ENTITY_DIM, 16);
  assert.equal(WORLD_MON_FIELD_NAMES.length, 16);
  assert.equal(WORLD_GLOBAL_FIELD_NAMES.length, 16);

  // Sample synthetic states (includes 4v4 and partial teams)
  const sampled = sampleTrainingStates({split: 'train', count: 6, seed: 42, ruleset: 'regmd'});
  assert.equal(sampled.states.length, 6);

  for (const s of sampled.states) {
    const legal = legalSideActions(s.ctx, s.state, s.sideIdx);
    const resA = computeObjectiveEntityMatrix(s.ctx, s.state, s.sideIdx, legal, {
      counterPoolSize: 10,
      seed: 12345,
    });
    const resB = computeObjectiveEntityMatrix(s.ctx, s.state, s.sideIdx, legal, {
      counterPoolSize: 10,
      seed: 12345,
    });
    assert.equal(resA.entityCount, 9);
    assert.equal(resA.entityDim, 16);
    assert.equal(resA.numActions, legal.length);
    assert.equal(resA.matrix.length, legal.length * 9 * 16);
    assert.ok(resA.counterPoolSize >= 1 && resA.counterPoolSize <= 10);

    for (let i = 0; i < resA.matrix.length; i++) {
      assert.ok(Number.isFinite(resA.matrix[i]), `Non-finite value at ${i}`);
      assert.equal(resA.matrix[i], resB.matrix[i], `Non-deterministic value at ${i}`);
    }
  }

  // Test <4 mon padding: 3v3 leaves rows 3 and 7 all zero
  const {ctx, state} = makeBattleFixture(
    [
      {species: 'Incineroar', ability: 'Intimidate', moves: ['Flare Blitz', 'Protect']},
      {species: 'Pelipper', ability: 'Drizzle', moves: ['Hurricane', 'Tailwind']},
      {species: 'Rillaboom', ability: 'Grassy Surge', moves: ['Wood Hammer', 'Protect']},
    ],
    [
      {species: 'Garchomp', ability: 'Rough Skin', moves: ['Earthquake', 'Protect']},
      {species: 'Gardevoir', ability: 'Trace', moves: ['Moonblast', 'Protect']},
      {species: 'Talonflame', ability: 'Gale Wings', moves: ['Brave Bird', 'Tailwind']},
    ]
  );
  const legal3v3 = legalSideActions(ctx, state, 0);
  const res3v3 = computeObjectiveEntityMatrix(ctx, state, 0, legal3v3, {seed: 99});
  for (let a = 0; a < res3v3.numActions; a++) {
    for (let d = 0; d < WORLD_ENTITY_DIM; d++) {
      assert.equal(res3v3.matrix[idxOfMonDim(a, 3, d)], 0, `Row 3 dim ${d} should be zero-padded`);
      assert.equal(res3v3.matrix[idxOfMonDim(a, 7, d)], 0, `Row 7 dim ${d} should be zero-padded`);
    }
  }
});

test('entity-identity alignment across switches, threat reduction on resist switch, and Protect CVaR', () => {
  // P1: slot 0 = Charizard (weak to Rock/Water/Electric), slot 1 = Clefable
  //     bench 2 = Gastrodon (Water/Ground: resists Electric? actually immune to Electric, resists Rock!)
  //     bench 3 = Pelipper
  // P2: slot 0 = Tyranitar (Rock Slide / Stone Edge), slot 1 = Pikachu (Thunderbolt)
  const {ctx, state} = makeBattleFixture(
    [
      {species: 'Charizard', ability: 'Blaze', moves: ['Flamethrower', 'Protect']},
      {species: 'Clefable', ability: 'Magic Guard', moves: ['Moonblast', 'Protect']},
      {species: 'Gastrodon', ability: 'Storm Drain', moves: ['Earth Power', 'Protect']},
      {species: 'Incineroar', ability: 'Intimidate', moves: ['Fake Out', 'Flare Blitz']},
    ],
    [
      {species: 'Tyranitar', ability: 'Sand Stream', moves: ['Rock Slide', 'Protect', 'Tailwind']},
      {species: 'Pikachu', ability: 'Static', moves: ['Thunderbolt', 'Protect', 'Fake Out']},
      {species: 'Garchomp', ability: 'Rough Skin', moves: ['Earthquake', 'Dragon Claw']},
      {species: 'Pelipper', ability: 'Drizzle', moves: ['Scald', 'Tailwind']},
    ]
  );

  // Confirm feature extractor identity order matches: own [0=Charizard, 1=Clefable, 2=Gastrodon, 3=Incineroar]
  const legal = legalSideActions(ctx, state, 0);
  const feats = extractBattleFeatures(ctx, state, 0, legal);
  // Row 0 is active slot 0 (Charizard -> Fire/Flying: type_Fire index 7+15+7+1 = 30)
  assert.equal(feats.entities[0 * ENTITY_FEATURE_DIM + 4], 1); // isActiveSlot0
  assert.equal(feats.entities[2 * ENTITY_FEATURE_DIM + 6], 1); // isBench (Gastrodon at row 2)

  // Find action: slot 0 switches to bench 2 (Gastrodon), slot 1 uses Protect (moveIndex 1)
  const switchToGastroIdx = legal.findIndex(sa =>
    sa[0]?.kind === 'switch' && sa[0].benchIndex === 2 &&
    sa[1]?.kind === 'move' && sa[1].moveIndex === 1
  );
  // Compare with action: slot 0 uses Flamethrower (moveIndex 0 -> target 0), slot 1 uses Protect
  const stayAttackIdx = legal.findIndex(sa =>
    sa[0]?.kind === 'move' && sa[0].moveIndex === 0 &&
    sa[1]?.kind === 'move' && sa[1].moveIndex === 1
  );
  // Action: slot 0 uses Protect (moveIndex 1), slot 1 uses Moonblast
  const charProtectIdx = legal.findIndex(sa =>
    sa[0]?.kind === 'move' && sa[0].moveIndex === 1 &&
    sa[1]?.kind === 'move' && sa[1].moveIndex === 0
  );
  // Action: slot 0 uses Flamethrower, slot 1 uses Moonblast (exposed without Protect)
  const charExposedIdx = legal.findIndex(sa =>
    sa[0]?.kind === 'move' && sa[0].moveIndex === 0 &&
    sa[1]?.kind === 'move' && sa[1].moveIndex === 0
  );

  assert.ok(switchToGastroIdx >= 0);
  assert.ok(stayAttackIdx >= 0);
  assert.ok(charProtectIdx >= 0);
  assert.ok(charExposedIdx >= 0);

  const wm = computeObjectiveEntityMatrix(ctx, state, 0, legal, {counterPoolSize: 10, seed: 77});

  // 1. Entity identity alignment across switch:
  // Row 0 (Charizard) switched out -> switchedThisTurn == -1, onFieldAfter == 0, postMaxThreat == 0
  // Row 2 (Gastrodon) switched in -> switchedThisTurn == +1, onFieldAfter == 1
  const swCharOnField = wm.matrix[idxOfMonDim(switchToGastroIdx, 0, 4)];
  const swCharSwitched = wm.matrix[idxOfMonDim(switchToGastroIdx, 0, 5)];
  const swCharPostThreat = wm.matrix[idxOfMonDim(switchToGastroIdx, 0, 8)];
  const swGastroOnField = wm.matrix[idxOfMonDim(switchToGastroIdx, 2, 4)];
  const swGastroSwitched = wm.matrix[idxOfMonDim(switchToGastroIdx, 2, 5)];
  const swGastroPostThreat = wm.matrix[idxOfMonDim(switchToGastroIdx, 2, 8)];

  assert.ok(swCharOnField < 0.01, `Expected Charizard off-field after switch, got ${swCharOnField}`);
  assert.ok(Math.abs(swCharSwitched - (-1)) < 0.01, `Expected Charizard switchedThisTurn=-1, got ${swCharSwitched}`);
  assert.equal(swCharPostThreat, 0, 'Benched Charizard should have postMaxThreat=0');
  assert.ok(swGastroOnField > 0.99, `Expected Gastrodon on-field after switch, got ${swGastroOnField}`);
  assert.ok(Math.abs(swGastroSwitched - 1) < 0.01, `Expected Gastrodon switchedThisTurn=+1, got ${swGastroSwitched}`);

  // 2. postMaxThreat drops when switching in defensive resist (Gastrodon vs Rock/Electric)
  // compared to Charizard staying alive on field (via Protect) facing Rock Slide / Thunderbolt
  const stayCharPostThreat = wm.matrix[idxOfMonDim(charProtectIdx, 0, 8)];
  assert.ok(
    swGastroPostThreat < stayCharPostThreat,
    `Expected Gastrodon postMaxThreat (${swGastroPostThreat}) < Charizard stay-in postMaxThreat (${stayCharPostThreat})`
  );

  // 3. underPressureHpAfter increases for Protect vs exposed attack on Charizard
  const protUnderPressureHp = wm.matrix[idxOfMonDim(charProtectIdx, 0, 15)];
  const exposedUnderPressureHp = wm.matrix[idxOfMonDim(charExposedIdx, 0, 15)];
  assert.ok(
    protUnderPressureHp > exposedUnderPressureHp,
    `Expected Protect underPressureHpAfter (${protUnderPressureHp}) > exposed (${exposedUnderPressureHp})`
  );
});

test('stratified counter-pool enforces Protect/Switch weight budgets (never crushed to 1-3%)', () => {
  const {ctx, state} = makeBattleFixture(
    [
      {species: 'Incineroar', ability: 'Intimidate', moves: ['Fake Out', 'Flare Blitz', 'Protect']},
      {species: 'Pelipper', ability: 'Drizzle', moves: ['Hurricane', 'Tailwind', 'Protect']},
      {species: 'Garchomp', ability: 'Rough Skin', moves: ['Earthquake', 'Protect']},
      {species: 'Clefable', ability: 'Magic Guard', moves: ['Moonblast', 'Follow Me']},
    ],
    [
      {species: 'Tyranitar', ability: 'Sand Stream', moves: ['Rock Slide', 'Crunch', 'Protect']},
      {species: 'Gardevoir', ability: 'Trace', moves: ['Moonblast', 'Trick Room', 'Protect']},
      {species: 'Gastrodon', ability: 'Storm Drain', moves: ['Earth Power', 'Protect']},
      {species: 'Talonflame', ability: 'Gale Wings', moves: ['Brave Bird', 'Tailwind']},
    ]
  );

  const pool = buildStratifiedCounterPool(ctx, state, 1, 10);
  assert.equal(pool.length, 10);

  const catSums: Record<string, number> = {
    attackSpread: 0,
    protectAttack: 0,
    speedCtrlSupport: 0,
    switch: 0,
  };
  let totalWeight = 0;
  let threatCount = 0;
  for (const entry of pool) {
    catSums[entry.category] += entry.weight;
    totalWeight += entry.weight;
    if (entry.isThreat) threatCount++;
  }

  assert.ok(Math.abs(totalWeight - 1) < 1e-6, `Expected weights to sum to 1, got ${totalWeight}`);
  assert.ok(threatCount > 0, 'Expected at least 1 threat action in counter-pool');

  assert.ok(
    Math.abs(catSums.attackSpread - STRATIFIED_CATEGORY_BUDGETS.attackSpread) < 1e-5,
    `Expected attackSpread budget ~0.55, got ${catSums.attackSpread}`
  );
  assert.ok(
    Math.abs(catSums.protectAttack - STRATIFIED_CATEGORY_BUDGETS.protectAttack) < 1e-5,
    `Expected protectAttack budget ~0.20, got ${catSums.protectAttack}`
  );
  assert.ok(
    Math.abs(catSums.speedCtrlSupport - STRATIFIED_CATEGORY_BUDGETS.speedCtrlSupport) < 1e-5,
    `Expected speedCtrlSupport budget ~0.15, got ${catSums.speedCtrlSupport}`
  );
  assert.ok(
    Math.abs(catSums.switch - STRATIFIED_CATEGORY_BUDGETS.switch) < 1e-5,
    `Expected switch budget ~0.10, got ${catSums.switch}`
  );
});

test('matchup-aware forced-replacement picker prefers defensive/offensive/utility matchup over blind HP', () => {
  // P1 has slot 0 fainted (needs replacement), slot 1 Clefable active
  // Bench 2: Blissey at 100% HP (low offensive pressure vs Tyranitar/Garchomp, weak to Physical STAB)
  // Bench 3: Incineroar at 75% HP with Intimidate + Fake Out + Close Combat (or Gastrodon/Gyarados resisting & threatening)
  const {ctx, state} = makeBattleFixture(
    [
      {species: 'Pikachu', ability: 'Static', moves: ['Thunderbolt', 'Protect']},
      {species: 'Clefable', ability: 'Magic Guard', moves: ['Moonblast', 'Protect']},
      {species: 'Abomasnow', ability: 'Snow Warning', moves: ['Blizzard', 'Protect']},
      {species: 'Gyarados', ability: 'Intimidate', moves: ['Waterfall', 'Protect']},
    ],
    [
      {species: 'Charizard', ability: 'Blaze', moves: ['Flamethrower', 'Air Slash']},
      {species: 'Arcanine', ability: 'Intimidate', moves: ['Flare Blitz', 'Extreme Speed']},
    ]
  );

  // Simulate slot 0 Pikachu fainted -> phase.kind = 'switch'
  state.sides[0].pokemon[0].hp = 0;
  state.sides[0].pokemon[0].fainted = true;
  state.sides[0].active[0] = -1;
  // Make Abomasnow (4x weak to Fire!) have 100% HP while Gyarados (resists Fire + Intimidate + Waterfall SE on both!) has 80% HP
  state.sides[0].pokemon[2].hp = ctx.sides[0].team[2].maxhp;
  state.sides[0].pokemon[3].hp = Math.round(ctx.sides[0].team[3].maxhp * 0.8);
  state.phase = {
    kind: 'switch',
    pendingSlots: [{side: 0, slot: 0}],
    remainingActions: [],
    needsEndOfTurn: false,
  };

  const rep = pickMatchupReplacementAction(ctx, state, 0);
  assert.equal(rep[0]?.kind, 'switch');
  assert.equal(
    (rep[0] as {kind: 'switch'; slot: number; benchIndex: number}).benchIndex,
    3,
    'Expected matchup-aware picker to choose Gyarados (3) over 100%-HP Fire-weak Abomasnow (2)'
  );
});

test('global field row 8 tracks Tailwind, Trick Room, and terminal outcome', () => {
  const {ctx, state} = makeBattleFixture(
    [
      {species: 'Talonflame', ability: 'Gale Wings', moves: ['Tailwind', 'Brave Bird']},
      {species: 'Gardevoir', ability: 'Trace', moves: ['Trick Room', 'Moonblast']},
    ],
    [
      {species: 'Pikachu', ability: 'Static', moves: ['Quick Attack', 'Protect']},
      {species: 'Clefable', ability: 'Magic Guard', moves: ['Moonblast', 'Protect']},
    ]
  );
  // Put Pikachu & Clefable at 1 HP so Brave Bird + Moonblast ends the game
  state.sides[1].pokemon[0].hp = 1;
  state.sides[1].pokemon[1].hp = 1;

  const legal = legalSideActions(ctx, state, 0);
  const twTrIdx = legal.findIndex(sa =>
    sa[0]?.kind === 'move' && sa[0].moveIndex === 0 &&
    sa[1]?.kind === 'move' && sa[1].moveIndex === 0
  );
  assert.ok(twTrIdx >= 0);

  const wm = computeObjectiveEntityMatrix(ctx, state, 0, legal, {counterPoolSize: 8, seed: 5});
  // Own Tailwind after (dim 0) and Trick Room after (dim 2)
  assert.ok(wm.matrix[idxOfMonDim(twTrIdx, 8, 0)] > 0.5, 'Expected positive ownTailwindAfter');
  assert.ok(wm.matrix[idxOfMonDim(twTrIdx, 8, 2)] > 0.5, 'Expected positive trickRoomAfter');
  assert.ok(wm.matrix[idxOfMonDim(twTrIdx, 8, 3)] > 0.5, 'Expected positive deltaOwnTailwind');
  assert.ok(wm.matrix[idxOfMonDim(twTrIdx, 8, 5)] > 0.5, 'Expected positive deltaTrickRoom');

  // Double-attack KO action -> terminalOutcome (row 8, dim 15) > 0
  const koIdx = legal.findIndex(sa =>
    sa[0]?.kind === 'move' && sa[0].moveIndex === 1 && sa[0].targetSlot === 0 &&
    sa[1]?.kind === 'move' && sa[1].moveIndex === 1 && sa[1].targetSlot === 1
  );
  assert.ok(koIdx >= 0);
  assert.ok(wm.matrix[idxOfMonDim(koIdx, 8, 15)] > 0.3, 'Expected positive terminalOutcome on KO');
});

test('vgc-pruner-v2 exact mathematical parity against Float64 reference (D=5, H=1, F=9, P=7)', () => {
  const {manifest, bin, rawTensors} = buildSyntheticV2ModelBundle({
    D: 5, // non-multiple-of-4 hidden dim tests pad4 alignment
    H: 1,
    F: 9,
    P: 7,
    seed: 901,
  });
  const backend = Float32PrunerBackend.fromBinary(manifest, bin);
  assert.equal(backend.hasSignalHead, false);
  assert.equal(backend.hasPruneHead, true);
  assert.equal(backend.signalDim, 0);

  const rng = makeRng(3030);
  const actionCount = 6;
  const entities = new Float32Array(ENTITY_COUNT * ENTITY_FEATURE_DIM);
  const actions = new Float32Array(actionCount * ACTION_FEATURE_DIM);
  for (let i = 0; i < entities.length; i++) entities[i] = (rng() * 2 - 1) * 3;
  for (let i = 0; i < actions.length; i++) actions[i] = (rng() * 2 - 1) * 3;
  entities[0] = 999;
  actions[1] = -999;

  const features: ExtractedFeatures = {
    schemaVersion: FEATURE_SCHEMA_VERSION,
    entityCount: ENTITY_COUNT,
    entityFeatureDim: ENTITY_FEATURE_DIM,
    actionFeatureDim: ACTION_FEATURE_DIM,
    actionCount,
    entities,
    actions,
  };

  const out = backend.predictSignalsAndScores(features);
  const ref = refForwardV2(rawTensors, 5, 1, 9, 7, features);

  assert.equal(out.signals.length, 0);
  assert.ok(out.pruneScores !== null);
  assert.equal(out.pruneScores.length, actionCount);

  for (let i = 0; i < actionCount; i++) {
    const diff = Math.abs(out.pruneScores[i] - ref[i]);
    assert.ok(diff < 1e-4, `v2 pruneScore[${i}] mismatch: got=${out.pruneScores[i]} expected=${ref[i]} diff=${diff}`);
  }

  const pred = backend.predict(features);
  assert.equal(pred.scores.length, actionCount);
  assert.equal(pred.signalDim, 0);
  for (let i = 0; i < actionCount; i++) {
    assert.equal(pred.scores[i], out.pruneScores[i]);
  }
});

test('vgc-pruner-v2 evaluator integration (--head both skips MultiView) + 150-action < 1.5ms latency', () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'vgc-pruner-v2-'));
  try {
    const bundle = buildSyntheticV2ModelBundle({D: 96, H: 4, F: 192, P: 64, seed: 808});
    const manifestPath = path.join(tmpDir, 'model.json');
    fs.writeFileSync(manifestPath, JSON.stringify(bundle.manifest));
    fs.writeFileSync(path.join(tmpDir, 'model.bin'), bundle.bin);

    const loaded = loadFloat32PrunerFromFile(manifestPath);
    assert.equal(loaded.hasSignalHead, false);
    assert.equal(loaded.hasPruneHead, true);

    const factoryBackend = createPruningBackend({kind: 'float32', modelPath: manifestPath});
    assert.equal(factoryBackend.hasSignalHead, false);

    // Passing --head multiview on v2 throws clear error
    assert.throws(
      () => runPhase1Evaluation({limit: 1, skipEndgames: true, skipProxy: true, modelPath: manifestPath, head: 'multiview'}),
      /hasSignalHead=false/
    );

    // Passing --head both cleanly evaluates NeuralWorldModel(Raw) AND NeuralWorldModel(DivCap3) side-by-side
    const report = runPhase1Evaluation({
      limit: 1,
      skipEndgames: true,
      skipProxy: true,
      modelPath: manifestPath,
      head: 'both',
      kValues: [5, 8, 12, 16, 24],
    });
    assert.deepEqual(
      report.replayResults.map(r => r.name),
      ['HeuristicBaseline', 'NeuralWorldModel(Raw)', 'NeuralWorldModel(DivCap3)', 'RandomBaseline']
    );
    const formatted = formatPhase1Report(report);
    assert.ok(formatted.includes('NeuralWorldModel(Raw)'));
    assert.ok(formatted.includes('NeuralWorldModel(DivCap3)'));
    assert.ok(formatted.includes('@12') && formatted.includes('@16') && formatted.includes('@24'));

    // CLI smoke test with --head both and custom --slot-cap
    const cliRes = spawnSync(
      process.execPath,
      [EVAL_SCRIPT_PATH, '--limit', '1', '--skip-endgames', '--skip-proxy', '--model', manifestPath, '--head', 'both', '--slot-cap', '2'],
      {encoding: 'utf8'}
    );
    assert.equal(cliRes.status, 0, `CLI eval failed: ${cliRes.stderr}\n${cliRes.stdout}`);
    assert.match(cliRes.stdout, /NeuralWorldModel\(Raw\)/);
    assert.match(cliRes.stdout, /NeuralWorldModel\(DivCap2\)/);
    assert.match(cliRes.stdout, /@12.*@16.*@24/);

    // Latency micro-benchmark: 150 actions (D=96, H=4, F=192, P=64)
    const actionCount = 150;
    const rng = makeRng(4242);
    const entities = new Float32Array(ENTITY_COUNT * ENTITY_FEATURE_DIM);
    const actions = new Float32Array(actionCount * ACTION_FEATURE_DIM);
    for (let i = 0; i < entities.length; i++) entities[i] = rng();
    for (let i = 0; i < actions.length; i++) actions[i] = rng();
    const features: ExtractedFeatures = {
      schemaVersion: FEATURE_SCHEMA_VERSION,
      entityCount: ENTITY_COUNT,
      entityFeatureDim: ENTITY_FEATURE_DIM,
      actionFeatureDim: ACTION_FEATURE_DIM,
      actionCount,
      entities,
      actions,
    };

    for (let i = 0; i < 40; i++) loaded.predictSignalsAndScores(features);

    const iters = 200;
    const times = new Array<number>(iters);
    for (let i = 0; i < iters; i++) {
      const t0 = performance.now();
      const out = loaded.predictSignalsAndScores(features);
      times[i] = performance.now() - t0;
      assert.equal(out.pruneScores?.length, actionCount);
    }
    times.sort((a, b) => a - b);
    const meanMs = times.reduce((a, b) => a + b, 0) / iters;
    const p50Ms = times[Math.floor(iters * 0.5)];
    const p95Ms = times[Math.floor(iters * 0.95)];
    console.log(
      `[bench] v2 Tier-1 (D=96, H=4, F=192, P=64) 150-action forward: mean=${meanMs.toFixed(3)}ms, p50=${p50Ms.toFixed(3)}ms, p95=${p95Ms.toFixed(3)}ms`
    );
    assert.ok(p50Ms < 1.5, `Expected v2 p50 < 1.5ms on 150 actions, got ${p50Ms.toFixed(3)}ms`);
    assert.ok(meanMs < 1.5, `Expected v2 mean < 1.5ms on 150 actions, got ${meanMs.toFixed(3)}ms`);
  } finally {
    fs.rmSync(tmpDir, {recursive: true, force: true});
  }
});

test('export-world-dataset.mjs CLI smoke test emits valid binary files and meta.json', () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'vgc-world-export-'));
  try {
    const res = spawnSync(
      process.execPath,
      [EXPORT_WORLD_SCRIPT_PATH, '--split', 'train', '--states', '4', '--seed', '7', '--format', 'regmd', '--out', tmpDir],
      {encoding: 'utf8'}
    );
    assert.equal(res.status, 0, `export-world-dataset failed: ${res.stderr}\n${res.stdout}`);
    assert.match(res.stdout, /sanity=OK/);
    assert.match(res.stdout, /states\/s/);

    const meta = JSON.parse(fs.readFileSync(path.join(tmpDir, 'meta.json'), 'utf8'));
    assert.equal(meta.schemaVersion, FEATURE_SCHEMA_VERSION);
    assert.equal(meta.numStates, 4);
    assert.equal(meta.entityCount, 9);
    assert.equal(meta.entityDim, ENTITY_FEATURE_DIM);
    assert.equal(meta.actionDim, ACTION_FEATURE_DIM);
    assert.equal(meta.worldEntityCount, 9);
    assert.equal(meta.worldEntityDim, 16);
    assert.equal(meta.worldMonFieldNames.length, 16);
    assert.equal(meta.worldGlobalFieldNames.length, 16);
    assert.equal(meta.opponentModel, null);

    const entBytes = fs.statSync(path.join(tmpDir, 'entities.f32')).size;
    const actBytes = fs.statSync(path.join(tmpDir, 'actions.f32')).size;
    const wtBytes = fs.statSync(path.join(tmpDir, 'world_targets.f32')).size;
    const offBytes = fs.statSync(path.join(tmpDir, 'offsets.i32')).size;

    assert.equal(entBytes, meta.numStates * 9 * ENTITY_FEATURE_DIM * 4);
    assert.equal(actBytes, meta.totalActions * ACTION_FEATURE_DIM * 4);
    assert.equal(wtBytes, meta.totalActions * 9 * 16 * 4);
    assert.equal(offBytes, (meta.numStates + 1) * 4);
  } finally {
    fs.rmSync(tmpDir, {recursive: true, force: true});
  }
});

test('symmetric opponentModel pool selection preserves category diversity floor and runs cleanly in computeObjectiveEntityMatrix', () => {
  const {ctx, state} = makeBattleFixture(
    [
      {species: 'Incineroar', ability: 'Intimidate', moves: ['Fake Out', 'Flare Blitz', 'Protect']},
      {species: 'Pelipper', ability: 'Drizzle', moves: ['Hurricane', 'Tailwind', 'Protect']},
      {species: 'Garchomp', ability: 'Rough Skin', moves: ['Earthquake', 'Protect']},
      {species: 'Clefable', ability: 'Magic Guard', moves: ['Moonblast', 'Follow Me']},
    ],
    [
      {species: 'Tyranitar', ability: 'Sand Stream', moves: ['Rock Slide', 'Crunch', 'Protect']},
      {species: 'Gardevoir', ability: 'Trace', moves: ['Moonblast', 'Trick Room', 'Protect']},
      {species: 'Gastrodon', ability: 'Storm Drain', moves: ['Earth Power', 'Protect']},
      {species: 'Talonflame', ability: 'Gale Wings', moves: ['Brave Bird', 'Tailwind']},
    ]
  );

  // Pathological opponentModel: gives +10 to actions whose slot0 is moveIndex 0 (Rock Slide) and slot1 is moveIndex 0 (Moonblast),
  // and -50 to all Protect/Switch/Support actions, testing that the mandatory category diversity floor saves them.
  const biasedOppModel: ActionPruningModel = {
    schemaVersion: FEATURE_SCHEMA_VERSION,
    entityFeatureDim: ENTITY_FEATURE_DIM,
    actionFeatureDim: ACTION_FEATURE_DIM,
    signalDim: 0,
    predict(features: ExtractedFeatures) {
      assert.equal(features.schemaVersion, FEATURE_SCHEMA_VERSION);
      assert.equal(features.entityFeatureDim, ENTITY_FEATURE_DIM);
      assert.equal(features.actionFeatureDim, ACTION_FEATURE_DIM);
      const scores = new Float32Array(features.actionCount);
      for (let i = 0; i < features.actionCount; i++) {
        const s0IsMove = features.actions[i * ACTION_FEATURE_DIM + 0];
        const s0IsSwitch = features.actions[i * ACTION_FEATURE_DIM + 1];
        const s1IsSwitch = features.actions[i * ACTION_FEATURE_DIM + 85 + 1];
        scores[i] = (s0IsMove === 1 && s0IsSwitch === 0 && s1IsSwitch === 0) ? 4.0 - i * 0.05 : -50.0;
      }
      return {scores};
    },
  };

  const pool = buildStratifiedCounterPool(ctx, state, 1, 10, biasedOppModel);
  assert.equal(pool.length, 10);

  const cats = new Set(pool.map(e => e.category));
  assert.ok(cats.has('attackSpread'), 'Missing attackSpread in model-guided pool');
  assert.ok(cats.has('protectAttack'), 'Missing protectAttack in model-guided pool');
  assert.ok(cats.has('speedCtrlSupport'), 'Missing speedCtrlSupport in model-guided pool');
  assert.ok(cats.has('switch'), 'Missing switch in model-guided pool');

  let totalWeight = 0;
  const catWeights: Record<string, number> = {
    attackSpread: 0,
    protectAttack: 0,
    speedCtrlSupport: 0,
    switch: 0,
  };
  for (const e of pool) {
    assert.ok(Number.isFinite(e.weight) && e.weight > 0);
    totalWeight += e.weight;
    catWeights[e.category] += e.weight;
  }
  assert.ok(Math.abs(totalWeight - 1) < 1e-6, `Expected weights to sum to 1, got ${totalWeight}`);
  for (const cat of ['attackSpread', 'protectAttack', 'speedCtrlSupport', 'switch'] as const) {
    assert.ok(catWeights[cat] >= 0.049, `Expected ${cat} diversity floor weight >= 0.049, got ${catWeights[cat]}`);
  }

  const legal = legalSideActions(ctx, state, 0);
  const wmA = computeObjectiveEntityMatrix(ctx, state, 0, legal, {
    counterPoolSize: 10,
    seed: 123,
    opponentModel: biasedOppModel,
  });
  const wmB = computeObjectiveEntityMatrix(ctx, state, 0, legal, {
    counterPoolSize: 10,
    seed: 123,
    opponentModel: biasedOppModel,
  });
  assert.equal(wmA.counterPoolSize, 10);
  assert.deepEqual(wmA.matrix, wmB.matrix);
  for (let i = 0; i < wmA.matrix.length; i++) {
    assert.ok(Number.isFinite(wmA.matrix[i]), `Non-finite matrix[${i}]`);
  }

  // Also test export-world-dataset.mjs --opp-model CLI smoke test with synthetic v2 model
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'vgc-world-opp-'));
  try {
    const bundle = buildSyntheticV2ModelBundle({D: 16, H: 2, F: 32, P: 8, seed: 55});
    const modelPath = path.join(tmpDir, 'opp_model.json');
    const outDir = path.join(tmpDir, 'ds');
    fs.writeFileSync(modelPath, JSON.stringify(bundle.manifest));
    fs.writeFileSync(path.join(tmpDir, 'model.bin'), bundle.bin);

    const res = spawnSync(
      process.execPath,
      [EXPORT_WORLD_SCRIPT_PATH, '--split', 'train', '--states', '3', '--seed', '11', '--opp-model', modelPath, '--out', outDir],
      {encoding: 'utf8'}
    );
    assert.equal(res.status, 0, `export-world-dataset --opp-model failed: ${res.stderr}\n${res.stdout}`);
    const meta = JSON.parse(fs.readFileSync(path.join(outDir, 'meta.json'), 'utf8'));
    assert.equal(meta.opponentModel, 'opp_model.json');
    assert.equal(meta.schemaVersion, FEATURE_SCHEMA_VERSION);
    assert.equal(meta.entityDim, ENTITY_FEATURE_DIM);
    assert.equal(meta.actionDim, ACTION_FEATURE_DIM);
  } finally {
    fs.rmSync(tmpDir, {recursive: true, force: true});
  }
});
