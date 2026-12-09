import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import {performance} from 'node:perf_hooks';
import test from 'node:test';
import {
  ACTION_FEATURE_DIM,
  ENTITY_COUNT,
  ENTITY_FEATURE_DIM,
  FEATURE_SCHEMA_VERSION,
  Float32PrunerBackend,
  PROXY_SIGNAL_DIM,
  PROXY_SIGNAL_NAMES,
  createPruningBackend,
  extractBattleFeatures,
  extractReplayTurnStates,
  formatPhase1Report,
  loadFloat32PrunerFromFile,
  rerankWithSlotDiversity,
  runPhase1Evaluation,
  type ExtractedFeatures,
  type PrunerWeightManifest,
} from '../src/pruning';
import type {SideAction} from '../src/engine/types';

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

interface ToyWeightBundle {
  manifest: PrunerWeightManifest;
  bin: Buffer;
  rawTensors: Record<string, Float32Array>;
}

function buildSyntheticModelBundle(opts: {
  D: number;
  H: number;
  F: number;
  hasPruneHead: boolean;
  P: number;
  seed?: number;
}): ToyWeightBundle {
  const {D, H, F, hasPruneHead, P} = opts;
  const E = ENTITY_FEATURE_DIM;
  const A = ACTION_FEATURE_DIM;
  const S = PROXY_SIGNAL_DIM;
  const rng = makeRng(opts.seed ?? 1337);

  const specs: Array<[string, number[]]> = [
    ['entity_mean', [E]],
    ['entity_std', [E]],
    ['action_mean', [A]],
    ['action_std', [A]],
    ['signal_mean', [S]],
    ['signal_std', [S]],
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
    ['sig_w', [S, D]],
    ['sig_b', [S]],
  ];
  if (hasPruneHead) {
    specs.push(
      ['p1_w', [P, D + S]],
      ['p1_b', [P]],
      ['p2_w', [1, P]],
      ['p2_b', [1]]
    );
  }

  const rawTensors: Record<string, Float32Array> = {};
  const tensorMeta: Record<string, {shape: number[]; offsetBytes: number; length: number}> = {};
  let offsetBytes = 0;

  for (const [name, shape] of specs) {
    const len = shape.reduce((a, b) => a * b, 1);
    const arr = new Float32Array(len);
    for (let i = 0; i < len; i++) {
      if (name === 'entity_std' || name === 'action_std' || name === 'signal_std') {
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
    format: 'vgc-pruner-v1',
    schemaVersion: FEATURE_SCHEMA_VERSION,
    entityCount: ENTITY_COUNT,
    entityDim: E,
    actionDim: A,
    signalDim: S,
    signalNames: [...PROXY_SIGNAL_NAMES],
    hiddenDim: D,
    numHeads: H,
    ffnDim: F,
    hasPruneHead,
    pruneHiddenDim: hasPruneHead ? P : 0,
    weightsFile: 'model.bin',
    tensors: tensorMeta,
  };

  return {manifest, bin, rawTensors};
}

// Independent Float64 reference forward implementation following the spec equations verbatim.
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

function refForward(
  t: Record<string, Float32Array>,
  D: number,
  H: number,
  F: number,
  hasPruneHead: boolean,
  P: number,
  features: ExtractedFeatures
): {signals: number[]; pruneScores: number[] | null} {
  const E = ENTITY_FEATURE_DIM;
  const A = ACTION_FEATURE_DIM;
  const S = PROXY_SIGNAL_DIM;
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

  const signals: number[] = [];
  const pruneScores: number[] | null = hasPruneHead ? [] : null;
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
    const predNorm = refMatVec(a3, t.sig_w, t.sig_b, S, D);
    for (let s = 0; s < S; s++) {
      signals.push(predNorm[s] * t.signal_std[s] + t.signal_mean[s]);
    }
    if (hasPruneHead && pruneScores) {
      const pIn = [...a3, ...predNorm];
      const pH = refMatVec(pIn, t.p1_w, t.p1_b, P, D + S).map(refSilu);
      const pOut = refMatVec(pH, t.p2_w, t.p2_b, 1, P);
      pruneScores.push(pOut[0]);
    }
  }
  return {signals, pruneScores};
}

test('exact numerical parity against reference forward equations on toy weights (D=4, H=2, F=8)', () => {
  const {manifest, bin, rawTensors} = buildSyntheticModelBundle({
    D: 4,
    H: 2,
    F: 8,
    hasPruneHead: true,
    P: 3,
    seed: 99,
  });
  const backend = Float32PrunerBackend.fromBinary(manifest, bin);

  const rng = makeRng(2026);
  const actionCount = 5;
  const entities = new Float32Array(ENTITY_COUNT * ENTITY_FEATURE_DIM);
  const actions = new Float32Array(actionCount * ACTION_FEATURE_DIM);
  for (let i = 0; i < entities.length; i++) entities[i] = (rng() * 2 - 1) * 3;
  for (let i = 0; i < actions.length; i++) actions[i] = (rng() * 2 - 1) * 3;
  // Trigger [-10, 10] clamping extremes explicitly
  entities[0] = 999;
  entities[1] = -999;
  actions[0] = 999;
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
  const ref = refForward(rawTensors, 4, 2, 8, true, 3, features);

  assert.equal(out.signals.length, actionCount * PROXY_SIGNAL_DIM);
  assert.ok(out.pruneScores !== null);
  assert.equal(out.pruneScores.length, actionCount);

  let maxSigDiff = 0;
  for (let i = 0; i < out.signals.length; i++) {
    const diff = Math.abs(out.signals[i] - ref.signals[i]);
    if (diff > maxSigDiff) maxSigDiff = diff;
    assert.ok(diff < 1e-4, `signal[${i}] mismatch: got=${out.signals[i]} expected=${ref.signals[i]} diff=${diff}`);
  }

  let maxPruneDiff = 0;
  for (let i = 0; i < actionCount; i++) {
    const diff = Math.abs(out.pruneScores[i] - ref.pruneScores![i]);
    if (diff > maxPruneDiff) maxPruneDiff = diff;
    assert.ok(diff < 1e-4, `pruneScore[${i}] mismatch: got=${out.pruneScores[i]} expected=${ref.pruneScores![i]} diff=${diff}`);
  }
  assert.ok(maxSigDiff < 1e-5 && maxPruneDiff < 1e-5);

  // ActionPruningModel.predict contract check
  const pred = backend.predict(features);
  assert.equal(pred.scores.length, actionCount);
  assert.equal(pred.signals?.length, actionCount * PROXY_SIGNAL_DIM);
  assert.equal(pred.signalDim, PROXY_SIGNAL_DIM);
  for (let i = 0; i < actionCount; i++) {
    assert.equal(pred.scores[i], out.pruneScores[i]);
  }
});

test('manifest/binary loading, validation errors, !hasPruneHead fallback, and pluggable factory', () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'vgc-pruner-inf-'));
  try {
    // 1. Valid round-trip file load without prune head
    const bundleNoHead = buildSyntheticModelBundle({D: 4, H: 2, F: 8, hasPruneHead: false, P: 0, seed: 11});
    const manifestPath = path.join(tmpDir, 'model.json');
    const weightsPath = path.join(tmpDir, 'model.bin');
    fs.writeFileSync(manifestPath, JSON.stringify(bundleNoHead.manifest, null, 2));
    fs.writeFileSync(weightsPath, bundleNoHead.bin);

    const loaded = loadFloat32PrunerFromFile(manifestPath);
    assert.equal(loaded.hasPruneHead, false);
    assert.equal(loaded.manifest.hiddenDim, 4);

    const factoryFloat = createPruningBackend({kind: 'float32', modelPath: manifestPath});
    assert.equal(factoryFloat.kind, 'float32');
    assert.equal(factoryFloat.hasPruneHead, false);

    const emptyFeatures: ExtractedFeatures = {
      schemaVersion: FEATURE_SCHEMA_VERSION,
      entityCount: ENTITY_COUNT,
      entityFeatureDim: ENTITY_FEATURE_DIM,
      actionFeatureDim: ACTION_FEATURE_DIM,
      actionCount: 0,
      entities: new Float32Array(ENTITY_COUNT * ENTITY_FEATURE_DIM),
      actions: new Float32Array(0),
    };
    const emptyRes = loaded.predictSignalsAndScores(emptyFeatures);
    assert.equal(emptyRes.signals.length, 0);
    assert.equal(emptyRes.pruneScores, null);

    // Non-empty !hasPruneHead predict() produces finite fallback scores
    const oneActionFeatures: ExtractedFeatures = {
      schemaVersion: FEATURE_SCHEMA_VERSION,
      entityCount: ENTITY_COUNT,
      entityFeatureDim: ENTITY_FEATURE_DIM,
      actionFeatureDim: ACTION_FEATURE_DIM,
      actionCount: 2,
      entities: new Float32Array(ENTITY_COUNT * ENTITY_FEATURE_DIM).fill(0.5),
      actions: new Float32Array(2 * ACTION_FEATURE_DIM).fill(0.2),
    };
    const predNoHead = loaded.predict(oneActionFeatures);
    assert.equal(predNoHead.scores.length, 2);
    assert.ok(Number.isFinite(predNoHead.scores[0]) && Number.isFinite(predNoHead.scores[1]));

    // 2. Pluggable ONNX backend throws clear informative error
    assert.throws(
      () => createPruningBackend({kind: 'onnx', modelPath: path.join(tmpDir, 'model.onnx')}),
      /onnxruntime-node/
    );

    // 3. Manifest validation failures
    const badFormat = {...bundleNoHead.manifest, format: 'wrong-format' as any};
    assert.throws(() => Float32PrunerBackend.fromBinary(badFormat, bundleNoHead.bin), /Unsupported manifest format/);

    const badHeads = {...bundleNoHead.manifest, numHeads: 3};
    assert.throws(() => Float32PrunerBackend.fromBinary(badHeads, bundleNoHead.bin), /divisible by numHeads/);

    const missingTensor = {
      ...bundleNoHead.manifest,
      tensors: {...bundleNoHead.manifest.tensors},
    };
    delete missingTensor.tensors.sig_w;
    assert.throws(() => Float32PrunerBackend.fromBinary(missingTensor, bundleNoHead.bin), /Missing required tensor "sig_w"/);

    const truncatedBin = bundleNoHead.bin.subarray(0, bundleNoHead.bin.byteLength - 8);
    assert.throws(() => Float32PrunerBackend.fromBinary(bundleNoHead.manifest, truncatedBin), /exceeds binary buffer bounds/);

    const badShapeManifest = {
      ...bundleNoHead.manifest,
      tensors: {
        ...bundleNoHead.manifest.tensors,
        sig_b: {...bundleNoHead.manifest.tensors.sig_b, shape: [99]},
      },
    };
    assert.throws(() => Float32PrunerBackend.fromBinary(badShapeManifest, bundleNoHead.bin), /shape mismatch/);

    const nanBin = Buffer.from(bundleNoHead.bin);
    nanBin.writeFloatLE(Number.NaN, bundleNoHead.manifest.tensors.e_in_b.offsetBytes);
    assert.throws(() => Float32PrunerBackend.fromBinary(bundleNoHead.manifest, nanBin), /non-finite/);
  } finally {
    fs.rmSync(tmpDir, {recursive: true, force: true});
  }
});

test('zero NaN/Inf and deterministic output on real replay states + evaluator wiring smoke test', () => {
  const replayDir = path.resolve('data/champions-replays/doubles');
  const firstReplay = fs.readdirSync(replayDir).filter(f => f.endsWith('.json')).sort()[0];
  assert.ok(firstReplay, 'Expected at least 1 replay JSON in data/champions-replays/doubles');

  const samples = extractReplayTurnStates(path.join(replayDir, firstReplay));
  assert.ok(samples.length >= 4, `Expected >= 4 samples, got ${samples.length}`);

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'vgc-pruner-eval-'));
  try {
    const bundle = buildSyntheticModelBundle({D: 96, H: 4, F: 192, hasPruneHead: true, P: 32, seed: 777});
    const manifestPath = path.join(tmpDir, 'model.json');
    fs.writeFileSync(manifestPath, JSON.stringify(bundle.manifest));
    fs.writeFileSync(path.join(tmpDir, 'model.bin'), bundle.bin);

    const backend = loadFloat32PrunerFromFile(manifestPath);

    for (const s of samples.slice(0, 8)) {
      const feats = extractBattleFeatures(s.ctx, s.state, s.sideIdx, s.legalActions);
      const outA = backend.predictSignalsAndScores(feats);
      const outB = backend.predictSignalsAndScores(feats);
      assert.equal(outA.signals.length, s.legalActions.length * PROXY_SIGNAL_DIM);
      assert.ok(outA.pruneScores && outA.pruneScores.length === s.legalActions.length);

      for (let i = 0; i < outA.signals.length; i++) {
        assert.ok(Number.isFinite(outA.signals[i]), `Non-finite signal at ${i}`);
        assert.equal(outA.signals[i], outB.signals[i], `Non-deterministic signal at ${i}`);
      }
      for (let i = 0; i < outA.pruneScores.length; i++) {
        assert.ok(Number.isFinite(outA.pruneScores[i]), `Non-finite pruneScore at ${i}`);
        assert.equal(outA.pruneScores[i], outB.pruneScores[i], `Non-deterministic pruneScore at ${i}`);
      }
    }

    // Evaluator programmatic integration (--model + --head both + --skip-proxy)
    const report = runPhase1Evaluation({
      limit: 1,
      skipEndgames: true,
      skipProxy: true,
      modelPath: manifestPath,
      head: 'both',
      kValues: [5, 8, 12],
    });
    const names = report.replayResults.map(r => r.name);
    assert.deepEqual(names, ['HeuristicBaseline', 'NeuralDFP(MultiView)', 'NeuralDFP(LearnedHead)', 'RandomBaseline']);

    for (const r of report.replayResults) {
      assert.ok(Number.isFinite(r.msPerState) && r.msPerState >= 0);
      assert.ok(Number.isFinite(r.p50Ms) && r.p50Ms >= 0);
      assert.ok(Number.isFinite(r.p95Ms) && r.p95Ms >= r.p50Ms);
    }
    const mvRow = report.replayResults[1];
    const lhRow = report.replayResults[2];
    assert.ok(mvRow.inferenceStats && Number.isFinite(mvRow.inferenceStats.p95Ms));
    assert.ok(lhRow.inferenceStats && Number.isFinite(lhRow.inferenceStats.p95Ms));

    const formatted = formatPhase1Report(report);
    assert.ok(formatted.includes('NeuralDFP(MultiView)'));
    assert.ok(formatted.includes('NeuralDFP(LearnedHead)'));
    assert.ok(formatted.includes('p50'));
    assert.ok(formatted.includes('p95'));

    // CLI smoke test
    const cliRes = spawnSync(
      process.execPath,
      [EVAL_SCRIPT_PATH, '--limit', '1', '--skip-endgames', '--skip-proxy', '--model', manifestPath, '--head', 'both'],
      {encoding: 'utf8'}
    );
    assert.equal(cliRes.status, 0, `CLI eval failed: ${cliRes.stderr}\n${cliRes.stdout}`);
    assert.match(cliRes.stdout, /NeuralDFP\(MultiView\)/);
    assert.match(cliRes.stdout, /NeuralDFP\(LearnedHead\)/);
    assert.match(cliRes.stdout, /Inference-only forward latency/);
  } finally {
    fs.rmSync(tmpDir, {recursive: true, force: true});
  }
});

test('latency micro-benchmark: 150-action Tier-1 (D=96, H=4, F=192, P=32) state runs < 1.5 ms', () => {
  const {manifest, bin} = buildSyntheticModelBundle({D: 96, H: 4, F: 192, hasPruneHead: true, P: 32, seed: 55});
  const backend = Float32PrunerBackend.fromBinary(manifest, bin);

  const actionCount = 150;
  const rng = makeRng(42);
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

  // Warmup V8 JIT
  for (let i = 0; i < 40; i++) {
    backend.predictSignalsAndScores(features);
  }

  const iters = 200;
  const times = new Array<number>(iters);
  for (let i = 0; i < iters; i++) {
    const t0 = performance.now();
    const out = backend.predictSignalsAndScores(features);
    times[i] = performance.now() - t0;
    assert.equal(out.signals.length, actionCount * PROXY_SIGNAL_DIM);
  }

  times.sort((a, b) => a - b);
  const meanMs = times.reduce((a, b) => a + b, 0) / iters;
  const p50Ms = times[Math.floor(iters * 0.5)];
  const p95Ms = times[Math.floor(iters * 0.95)];

  console.log(
    `[bench] Tier-1 (D=96, H=4, F=192, P=32) 150-action forward: mean=${meanMs.toFixed(3)}ms, p50=${p50Ms.toFixed(3)}ms, p95=${p95Ms.toFixed(3)}ms`
  );
  assert.ok(p50Ms < 1.5, `Expected p50 < 1.5ms on 150 actions, got ${p50Ms.toFixed(3)}ms`);
  assert.ok(meanMs < 1.5, `Expected mean < 1.5ms on 150 actions, got ${meanMs.toFixed(3)}ms`);
});

test('rerankWithSlotDiversity breaks single-slot flooding and leaves <=16 or 1-slot turns untouched', () => {
  const mkMove = (slot: number, moveIndex: number, targetSlot = 0): SideAction[number] => ({
    kind: 'move',
    slot,
    moveIndex,
    targetSide: 1,
    targetSlot,
  });

  // 1. Small endgame (<= 16 actions) -> untouched even if flooded
  const small16: SideAction[] = [];
  for (let i = 0; i < 8; i++) {
    small16.push([mkMove(0, 0, 0), mkMove(1, i % 4, Math.floor(i / 4))]);
  }
  for (let i = 0; i < 8; i++) {
    small16.push([mkMove(0, 1, 0), mkMove(1, i % 4, Math.floor(i / 4))]);
  }
  assert.equal(small16.length, 16);
  const resSmall = rerankWithSlotDiversity(small16, {maxPerSlot: 3, topWindow: 24});
  assert.deepEqual(resSmall, small16);

  // 2. 1-slot turn (> 16 singles actions or doubles with slot 1 always pass) -> untouched
  const oneSlotSingles: SideAction[] = Array.from({length: 20}, (_, i) => [mkMove(0, i, 0)]);
  assert.deepEqual(rerankWithSlotDiversity(oneSlotSingles), oneSlotSingles);
  const oneSlotDoublesPass: SideAction[] = Array.from({length: 20}, (_, i) => [
    mkMove(0, i, 0),
    {kind: 'pass', slot: 1},
  ]);
  assert.deepEqual(rerankWithSlotDiversity(oneSlotDoublesPass), oneSlotDoublesPass);

  // 3. 2-slot flooding: top 8 all share slot0 moveIndex=0, followed by slot0 moveIndex=1..8 across 8 rotated distinct slot1 targets
  const flooded: SideAction[] = [];
  for (let j = 0; j < 8; j++) {
    flooded.push([mkMove(0, 0, 0), mkMove(1, j % 4, Math.floor(j / 4))]);
  }
  for (let s0 = 1; s0 <= 8; s0++) {
    for (let k = 0; k < 8; k++) {
      const j = (k + s0) % 8;
      flooded.push([mkMove(0, s0, 0), mkMove(1, j % 4, Math.floor(j / 4))]);
    }
  }
  assert.equal(flooded.length, 72);

  const reranked = rerankWithSlotDiversity(flooded, {maxPerSlot: 3, topWindow: 24});
  assert.equal(reranked.length, flooded.length);

  // Top 3 original flooded items stay at positions 0..2
  assert.deepEqual(reranked.slice(0, 3), flooded.slice(0, 3));

  // Within top 24, no individual slot0 or slot1 action appears more than 3 times
  const counts0 = new Map<string, number>();
  const counts1 = new Map<string, number>();
  for (let i = 0; i < 24; i++) {
    const a0 = reranked[i][0] as {moveIndex: number; targetSlot: number};
    const a1 = reranked[i][1] as {moveIndex: number; targetSlot: number};
    const k0 = `${a0.moveIndex}:${a0.targetSlot}`;
    const k1 = `${a1.moveIndex}:${a1.targetSlot}`;
    counts0.set(k0, (counts0.get(k0) ?? 0) + 1);
    counts1.set(k1, (counts1.get(k1) ?? 0) + 1);
    assert.ok(counts0.get(k0)! <= 3, `slot0 ${k0} exceeded maxPerSlot in topWindow`);
    assert.ok(counts1.get(k1)! <= 3, `slot1 ${k1} exceeded maxPerSlot in topWindow`);
  }

  // Diverse slot0 actions (moveIndex 1, 2, 3...) were pulled into top 24
  const distinctSlot0Top24 = new Set(reranked.slice(0, 24).map(sa => (sa[0] as {moveIndex: number}).moveIndex));
  assert.ok(distinctSlot0Top24.size >= 4, `Expected >=4 distinct slot0 moves in top24, got ${distinctSlot0Top24.size}`);

  // Deferred flooded items (indices 3..7 of flooded) appear after topWindow in original score order
  const deferredSlot0Zero = reranked
    .slice(24)
    .filter(sa => sa[0].kind === 'move' && sa[0].moveIndex === 0);
  assert.deepEqual(deferredSlot0Zero, flooded.slice(3, 8));
});
