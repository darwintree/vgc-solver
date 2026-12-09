import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import test from 'node:test';
import {
  ACTION_FEATURE_DIM,
  ENTITY_COUNT,
  ENTITY_FEATURE_DIM,
  FEATURE_SCHEMA_VERSION,
  SIGNAL_DIM,
  SIGNAL_NAMES,
  computeActionSignalMatrix,
  extractBattleFeatures,
  runPhase1Evaluation,
  sampleTrainingStates,
} from '../src/pruning';

const SCRIPT_PATH = path.resolve(__dirname, '../../scripts/export-pruning-dataset.mjs');

function readFloat32LE(filePath: string): Float32Array {
  const buf = fs.readFileSync(filePath);
  assert.equal(buf.byteLength % 4, 0, `${filePath} byteLength must be multiple of 4`);
  const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  const out = new Float32Array(buf.byteLength / 4);
  for (let i = 0; i < out.length; i++) {
    out[i] = view.getFloat32(i * 4, true);
  }
  return out;
}

function readInt32LE(filePath: string): Int32Array {
  const buf = fs.readFileSync(filePath);
  assert.equal(buf.byteLength % 4, 0, `${filePath} byteLength must be multiple of 4`);
  const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  const out = new Int32Array(buf.byteLength / 4);
  for (let i = 0; i < out.length; i++) {
    out[i] = view.getInt32(i * 4, true);
  }
  return out;
}

function assertAllFinite(arr: Float32Array, name: string): void {
  let hasNonZero = false;
  for (let i = 0; i < arr.length; i++) {
    assert.ok(Number.isFinite(arr[i]), `${name}[${i}] is non-finite: ${arr[i]}`);
    if (arr[i] !== 0) hasNonZero = true;
  }
  assert.ok(hasNonZero, `${name} should not be all zeros`);
}

test('src/pruning barrel exports Phase 1 APIs and constants cleanly', () => {
  assert.equal(ENTITY_COUNT, 9);
  assert.equal(typeof sampleTrainingStates, 'function');
  assert.equal(typeof extractBattleFeatures, 'function');
  assert.equal(typeof computeActionSignalMatrix, 'function');
  assert.equal(typeof runPhase1Evaluation, 'function');
});

test('export-pruning-dataset.mjs emits valid deterministic Python-ready binary dataset', () => {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'vgc-pruning-ds-'));
  const outDirA = path.join(tmpRoot, 'run-a');
  const outDirB = path.join(tmpRoot, 'run-b');

  try {
    const argsA = [
      SCRIPT_PATH,
      '--split', 'holdout',
      '--states', '6',
      '--seed', '12345',
      '--horizon', '1',
      '--format', 'regmd',
      '--out', outDirA,
    ];
    const resA = spawnSync(process.execPath, argsA, {encoding: 'utf8'});
    assert.equal(resA.status, 0, `export script failed: ${resA.stderr}\n${resA.stdout}`);
    assert.match(resA.stdout, /states\/s/);
    assert.match(resA.stdout, /0 NaN\/Inf/);

    const meta = JSON.parse(fs.readFileSync(path.join(outDirA, 'meta.json'), 'utf8'));
    assert.equal(meta.schemaVersion, FEATURE_SCHEMA_VERSION);
    assert.equal(meta.schemaVersion, 2);
    assert.equal(meta.entityCount, ENTITY_COUNT);
    assert.equal(meta.entityDim, ENTITY_FEATURE_DIM);
    assert.equal(meta.entityDim, 155);
    assert.equal(meta.actionDim, ACTION_FEATURE_DIM);
    assert.equal(meta.actionDim, 183);
    assert.equal(meta.signalDim, SIGNAL_DIM);
    assert.deepEqual(meta.signalNames, [...SIGNAL_NAMES]);
    assert.equal(meta.split, 'holdout');
    assert.equal(meta.seed, 12345);
    assert.equal(meta.horizon, 1);
    assert.equal(meta.format, 'regmd');
    assert.equal(meta.numStates, 6);
    assert.ok(meta.totalActions > meta.numStates);

    const entitiesPath = path.join(outDirA, meta.files.entities.path);
    const actionsPath = path.join(outDirA, meta.files.actions.path);
    const signalsPath = path.join(outDirA, meta.files.signals.path);
    const offsetsPath = path.join(outDirA, meta.files.offsets.path);
    const ranksPath = path.join(outDirA, meta.files.heuristic_ranks.path);

    assert.equal(fs.statSync(entitiesPath).size, meta.numStates * ENTITY_COUNT * ENTITY_FEATURE_DIM * 4);
    assert.equal(fs.statSync(actionsPath).size, meta.totalActions * ACTION_FEATURE_DIM * 4);
    assert.equal(fs.statSync(signalsPath).size, meta.totalActions * SIGNAL_DIM * 4);
    assert.equal(fs.statSync(offsetsPath).size, (meta.numStates + 1) * 4);
    assert.equal(fs.statSync(ranksPath).size, meta.totalActions * 4);

    const entities = readFloat32LE(entitiesPath);
    const actions = readFloat32LE(actionsPath);
    const signals = readFloat32LE(signalsPath);
    const offsets = readInt32LE(offsetsPath);
    const ranks = readInt32LE(ranksPath);

    assertAllFinite(entities, 'entities');
    assertAllFinite(actions, 'actions');
    assertAllFinite(signals, 'signals');

    assert.equal(offsets.length, meta.numStates + 1);
    assert.equal(offsets[0], 0);
    assert.equal(offsets[meta.numStates], meta.totalActions);

    for (let i = 0; i < meta.numStates; i++) {
      const start = offsets[i];
      const end = offsets[i + 1];
      assert.ok(end > start + 1, `state ${i} expected >1 actions, got ${end - start}`);
      assert.ok(end <= meta.totalActions, `CSR offset out of bounds at state ${i}`);

      const seen = new Set<number>();
      for (let idx = start; idx < end; idx++) {
        const r = ranks[idx];
        assert.ok(r >= 0 && r < end - start, `rank ${r} out of range [0, ${end - start}) at state ${i}`);
        assert.equal(seen.has(r), false, `duplicate rank ${r} in state ${i}`);
        seen.add(r);
      }
      assert.equal(seen.size, end - start);
    }

    // Determinism check: identical arguments produce byte-for-byte identical binary shards
    const argsB = [
      SCRIPT_PATH,
      '--split=holdout',
      '--states=6',
      '--seed=12345',
      '--horizon=1',
      '--format=regmd',
      `--out=${outDirB}`,
    ];
    const resB = spawnSync(process.execPath, argsB, {encoding: 'utf8'});
    assert.equal(resB.status, 0, `second export failed: ${resB.stderr}`);

    for (const fname of ['entities.f32', 'actions.f32', 'signals.f32', 'offsets.i32', 'heuristic_ranks.i32']) {
      const bufA = fs.readFileSync(path.join(outDirA, fname));
      const bufB = fs.readFileSync(path.join(outDirB, fname));
      assert.equal(Buffer.compare(bufA, bufB), 0, `${fname} should be byte-identical across runs`);
    }
  } finally {
    fs.rmSync(tmpRoot, {recursive: true, force: true});
  }
});

test('export-pruning-dataset.mjs supports horizon=2 and regmc format', () => {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'vgc-pruning-ds-h2-'));
  try {
    const res = spawnSync(
      process.execPath,
      [
        SCRIPT_PATH,
        '--split', 'train',
        '--states', '4',
        '--seed', '77',
        '--horizon', '2',
        '--format', 'regmc',
        '--out', tmpRoot,
      ],
      {encoding: 'utf8'}
    );
    assert.equal(res.status, 0, `h=2 regmc export failed: ${res.stderr}\n${res.stdout}`);

    const meta = JSON.parse(fs.readFileSync(path.join(tmpRoot, 'meta.json'), 'utf8'));
    assert.equal(meta.split, 'train');
    assert.equal(meta.horizon, 2);
    assert.equal(meta.format, 'regmc');
    assert.equal(meta.numStates, 4);
    assert.equal(fs.statSync(path.join(tmpRoot, 'signals.f32')).size, meta.totalActions * SIGNAL_DIM * 4);
    assertAllFinite(readFloat32LE(path.join(tmpRoot, 'signals.f32')), 'signals-h2');
  } finally {
    fs.rmSync(tmpRoot, {recursive: true, force: true});
  }
});
