import * as fs from 'node:fs';
import {createRequire} from 'node:module';
import * as os from 'node:os';
import * as path from 'node:path';
import {fileURLToPath} from 'node:url';

const require = createRequire(import.meta.url);
const {
  createDoublesActionScorer,
  legalSideActions,
} = require('../dist/src/engine/index.js');
const {
  ACTION_FEATURE_DIM,
  ENTITY_COUNT,
  ENTITY_FEATURE_DIM,
  FEATURE_SCHEMA_VERSION,
  SIGNAL_DIM,
  SIGNAL_NAMES,
  computeActionSignalMatrix,
  extractBattleFeatures,
  sampleTrainingStates,
} = require('../dist/src/pruning/index.js');

const IS_LITTLE_ENDIAN = os.endianness() === 'LE';

function usage() {
  return [
    'Usage: node scripts/export-pruning-dataset.mjs --out <dir> [options]',
    '',
    'Options:',
    '  --split train|holdout   Dataset split (default: train)',
    '  --states N              Number of states to sample (default: 100)',
    '  --seed S                Deterministic integer seed (default: 1)',
    '  --horizon 1|2           Lookahead rollout horizon in turns (default: 1)',
    '  --format regmd|regmc    Champions VGC ruleset format (default: regmd)',
    '  --counter-pool N        Opponent counter-pool size per state (default: 10)',
    '  --out <dir>             Output directory (required)',
    '  --help, -h              Show this help message',
  ].join('\n');
}

export function parseArgs(argv) {
  const opts = {
    split: 'train',
    states: 100,
    seed: 1,
    horizon: 1,
    format: 'regmd',
    counterPoolSize: 10,
    outDir: '',
    help: false,
  };

  for (let i = 0; i < argv.length; i++) {
    const raw = argv[i];
    if (raw === '--help' || raw === '-h') {
      opts.help = true;
      continue;
    }
    if (!raw.startsWith('--')) {
      throw new Error(`Unexpected positional argument: ${raw}`);
    }
    const eqIdx = raw.indexOf('=');
    const key = eqIdx >= 0 ? raw.slice(2, eqIdx) : raw.slice(2);
    let val;
    if (eqIdx >= 0) {
      val = raw.slice(eqIdx + 1);
    } else {
      if (i + 1 >= argv.length) {
        throw new Error(`Missing value for --${key}`);
      }
      val = argv[++i];
    }

    switch (key) {
      case 'split':
        if (val !== 'train' && val !== 'holdout') {
          throw new Error(`Invalid --split "${val}". Expected "train" or "holdout".`);
        }
        opts.split = val;
        break;
      case 'states': {
        const n = Number(val);
        if (!Number.isInteger(n) || n <= 0) {
          throw new Error(`Invalid --states "${val}". Expected a positive integer.`);
        }
        opts.states = n;
        break;
      }
      case 'seed': {
        const s = Number(val);
        if (!Number.isInteger(s) || !Number.isSafeInteger(s)) {
          throw new Error(`Invalid --seed "${val}". Expected a safe integer.`);
        }
        opts.seed = s;
        break;
      }
      case 'horizon': {
        const h = Number(val);
        if (h !== 1 && h !== 2) {
          throw new Error(`Invalid --horizon "${val}". Expected 1 or 2.`);
        }
        opts.horizon = h;
        break;
      }
      case 'format':
        if (val !== 'regmd' && val !== 'regmc') {
          throw new Error(`Invalid --format "${val}". Expected "regmd" or "regmc".`);
        }
        opts.format = val;
        break;
      case 'counter-pool': {
        const cp = Number(val);
        if (!Number.isInteger(cp) || cp <= 0) {
          throw new Error(`Invalid --counter-pool "${val}". Expected a positive integer.`);
        }
        opts.counterPoolSize = cp;
        break;
      }
      case 'out':
        opts.outDir = val;
        break;
      default:
        throw new Error(`Unknown option: --${key}`);
    }
  }

  return opts;
}

function toLittleEndianBuffer(typedArray) {
  if (IS_LITTLE_ENDIAN) {
    return Buffer.from(typedArray.buffer, typedArray.byteOffset, typedArray.byteLength);
  }
  const buf = Buffer.allocUnsafe(typedArray.byteLength);
  if (typedArray instanceof Float32Array) {
    for (let i = 0; i < typedArray.length; i++) {
      buf.writeFloatLE(typedArray[i], i * 4);
    }
  } else if (typedArray instanceof Int32Array) {
    for (let i = 0; i < typedArray.length; i++) {
      buf.writeInt32LE(typedArray[i], i * 4);
    }
  } else {
    throw new Error(`Unsupported TypedArray type: ${typedArray.constructor.name}`);
  }
  return buf;
}

function assertAllFinite(arr, label, stateIndex) {
  for (let i = 0; i < arr.length; i++) {
    if (!Number.isFinite(arr[i])) {
      throw new Error(`Non-finite value (${arr[i]}) in ${label} at state ${stateIndex}, index ${i}`);
    }
  }
}

function computeHeuristicRanks(ctx, state, sideIdx, legalActions) {
  const n = legalActions.length;
  const ranks = new Int32Array(n);
  if (n <= 1) return ranks;

  const scorer = createDoublesActionScorer(ctx, state, sideIdx);
  const decorated = new Array(n);
  for (let i = 0; i < n; i++) {
    decorated[i] = {idx: i, score: scorer(legalActions[i])};
  }
  decorated.sort((a, b) => a.score - b.score || a.idx - b.idx);
  for (let rank = 0; rank < n; rank++) {
    ranks[decorated[rank].idx] = rank;
  }
  return ranks;
}

export function exportPruningDataset(options) {
  const outDir = path.resolve(options.outDir);
  fs.mkdirSync(outDir, {recursive: true});

  const tStart = performance.now();
  const sampled = sampleTrainingStates({
    split: options.split,
    count: options.states,
    seed: options.seed,
    ruleset: options.format,
  });

  const numStates = sampled.states.length;
  if (numStates === 0) {
    throw new Error(`sampleTrainingStates returned 0 states for split=${options.split}, seed=${options.seed}`);
  }

  const entitiesPath = path.join(outDir, 'entities.f32');
  const actionsPath = path.join(outDir, 'actions.f32');
  const signalsPath = path.join(outDir, 'signals.f32');
  const offsetsPath = path.join(outDir, 'offsets.i32');
  const ranksPath = path.join(outDir, 'heuristic_ranks.i32');
  const metaPath = path.join(outDir, 'meta.json');

  const entitiesFd = fs.openSync(entitiesPath, 'w');
  const actionsFd = fs.openSync(actionsPath, 'w');
  const signalsFd = fs.openSync(signalsPath, 'w');
  const ranksFd = fs.openSync(ranksPath, 'w');

  const offsets = new Int32Array(numStates + 1);
  offsets[0] = 0;
  let totalActions = 0;

  try {
    for (let i = 0; i < numStates; i++) {
      const s = sampled.states[i];
      const legalActions = legalSideActions(s.ctx, s.state, s.sideIdx);
      const numActions = legalActions.length;
      if (numActions === 0) {
        throw new Error(`Sampled state ${i} has 0 legal actions`);
      }

      const feats = extractBattleFeatures(s.ctx, s.state, s.sideIdx, legalActions);
      if (
        feats.entityCount !== ENTITY_COUNT ||
        feats.entityFeatureDim !== ENTITY_FEATURE_DIM ||
        feats.actionFeatureDim !== ACTION_FEATURE_DIM ||
        feats.actionCount !== numActions
      ) {
        throw new Error(
          `Feature tensor shape mismatch at state ${i}: ` +
            `got (${feats.entityCount}x${feats.entityFeatureDim}, ${feats.actionCount}x${feats.actionFeatureDim})`
        );
      }

      const stateSeed = (options.seed ^ Math.imul(i + 1, 0x9e3779b1)) >>> 0;
      const sigRes = computeActionSignalMatrix(s.ctx, s.state, s.sideIdx, legalActions, {
        horizon: options.horizon,
        counterPoolSize: options.counterPoolSize,
        seed: stateSeed,
      });
      if (sigRes.numActions !== numActions || sigRes.signalDim !== SIGNAL_DIM) {
        throw new Error(
          `Signal matrix shape mismatch at state ${i}: got ${sigRes.numActions}x${sigRes.signalDim}`
        );
      }

      assertAllFinite(feats.entities, 'entities', i);
      assertAllFinite(feats.actions, 'actions', i);
      assertAllFinite(sigRes.matrix, 'signals', i);

      const ranks = computeHeuristicRanks(s.ctx, s.state, s.sideIdx, legalActions);

      fs.writeSync(entitiesFd, toLittleEndianBuffer(feats.entities));
      fs.writeSync(actionsFd, toLittleEndianBuffer(feats.actions));
      fs.writeSync(signalsFd, toLittleEndianBuffer(sigRes.matrix));
      fs.writeSync(ranksFd, toLittleEndianBuffer(ranks));

      totalActions += numActions;
      offsets[i + 1] = totalActions;
    }
  } finally {
    fs.closeSync(entitiesFd);
    fs.closeSync(actionsFd);
    fs.closeSync(signalsFd);
    fs.closeSync(ranksFd);
  }

  fs.writeFileSync(offsetsPath, toLittleEndianBuffer(offsets));

  const elapsedMs = performance.now() - tStart;
  const statesPerSec = elapsedMs > 0 ? (numStates * 1000) / elapsedMs : 0;

  const meta = {
    schemaVersion: FEATURE_SCHEMA_VERSION,
    entityCount: ENTITY_COUNT,
    entityDim: ENTITY_FEATURE_DIM,
    actionDim: ACTION_FEATURE_DIM,
    signalDim: SIGNAL_DIM,
    signalNames: [...SIGNAL_NAMES],
    split: options.split,
    seed: options.seed,
    horizon: options.horizon,
    format: options.format,
    counterPoolSize: options.counterPoolSize,
    numStates,
    totalActions,
    elapsedMs: Number(elapsedMs.toFixed(2)),
    statesPerSec: Number(statesPerSec.toFixed(2)),
    samplingStats: sampled.stats,
    files: {
      entities: {
        path: 'entities.f32',
        dtype: 'float32',
        endianness: 'little',
        shape: [numStates, ENTITY_COUNT, ENTITY_FEATURE_DIM],
      },
      actions: {
        path: 'actions.f32',
        dtype: 'float32',
        endianness: 'little',
        shape: [totalActions, ACTION_FEATURE_DIM],
      },
      signals: {
        path: 'signals.f32',
        dtype: 'float32',
        endianness: 'little',
        shape: [totalActions, SIGNAL_DIM],
      },
      offsets: {
        path: 'offsets.i32',
        dtype: 'int32',
        endianness: 'little',
        shape: [numStates + 1],
      },
      heuristic_ranks: {
        path: 'heuristic_ranks.i32',
        dtype: 'int32',
        endianness: 'little',
        shape: [totalActions],
      },
    },
  };

  fs.writeFileSync(metaPath, `${JSON.stringify(meta, null, 2)}\n`, 'utf8');
  return meta;
}

function main() {
  let opts;
  try {
    opts = parseArgs(process.argv.slice(2));
  } catch (err) {
    console.error(`Error: ${err instanceof Error ? err.message : String(err)}`);
    console.error(usage());
    process.exit(2);
  }

  if (opts.help) {
    console.log(usage());
    process.exit(0);
  }

  if (!opts.outDir) {
    console.error('Error: --out <dir> is required.');
    console.error(usage());
    process.exit(2);
  }

  const meta = exportPruningDataset(opts);
  console.log(
    `[export-pruning-dataset] split=${meta.split} format=${meta.format} horizon=${meta.horizon} seed=${meta.seed}`
  );
  console.log(
    `[export-pruning-dataset] states=${meta.numStates} totalActions=${meta.totalActions} ` +
      `avgActions=${(meta.totalActions / meta.numStates).toFixed(1)} ` +
      `elapsed=${meta.elapsedMs.toFixed(1)}ms throughput=${meta.statesPerSec.toFixed(1)} states/s`
  );
  console.log(
    `[export-pruning-dataset] sanity=OK (0 NaN/Inf, entityDim=${meta.entityDim}, ` +
      `actionDim=${meta.actionDim}, signalDim=${meta.signalDim}) out=${path.resolve(opts.outDir)}`
  );
}

const isEntrypoint =
  typeof process.argv[1] === 'string' &&
  fs.realpathSync(process.argv[1]) === fs.realpathSync(fileURLToPath(import.meta.url));

if (isEntrypoint) {
  main();
}
