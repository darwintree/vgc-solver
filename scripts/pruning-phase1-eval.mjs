import {createRequire} from 'node:module';

const require = createRequire(import.meta.url);
const {runPhase1Evaluation, formatPhase1Report} = require('../dist/src/pruning/evaluator');

function parseArgs(argv) {
  const opts = {
    limit: 0,
    horizon: 1,
    maxMs: 5000,
    counterPoolSize: 10,
    skipEndgames: false,
    skipProxy: false,
    modelPath: undefined,
    backendKind: 'float32',
    head: 'both',
    slotCap: 3,
    json: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const raw = argv[i];
    const eqIdx = raw.indexOf('=');
    const a = eqIdx >= 0 ? raw.slice(0, eqIdx) : raw;
    const val = eqIdx >= 0 ? raw.slice(eqIdx + 1) : argv[i + 1];
    const takeVal = () => {
      if (eqIdx >= 0) return val;
      i++;
      return argv[i];
    };

    if (a === '--limit' && val !== undefined) opts.limit = Number(takeVal());
    else if (a === '--horizon' && val !== undefined) opts.horizon = Number(takeVal()) === 2 ? 2 : 1;
    else if (a === '--max-ms' && val !== undefined) opts.maxMs = Number(takeVal());
    else if (a === '--pool-size' && val !== undefined) opts.counterPoolSize = Number(takeVal());
    else if (a === '--model' && val !== undefined) opts.modelPath = String(takeVal());
    else if (a === '--backend' && val !== undefined) {
      const kind = String(takeVal());
      if (kind !== 'float32' && kind !== 'onnx') {
        throw new Error(`Invalid --backend "${kind}": expected float32 or onnx`);
      }
      opts.backendKind = kind;
    } else if (a === '--head' && val !== undefined) {
      const h = String(takeVal());
      if (h !== 'multiview' && h !== 'learned' && h !== 'both') {
        throw new Error(`Invalid --head "${h}": expected multiview, learned, or both`);
      }
      opts.head = h;
    } else if (a === '--slot-cap' && val !== undefined) {
      const sc = Number(takeVal());
      if (!Number.isInteger(sc) || sc <= 0) {
        throw new Error(`Invalid --slot-cap "${sc}": expected a positive integer`);
      }
      opts.slotCap = sc;
    } else if (a === '--skip-endgames') opts.skipEndgames = true;
    else if (a === '--skip-proxy') opts.skipProxy = true;
    else if (a === '--json') opts.json = true;
  }
  return opts;
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const report = runPhase1Evaluation(opts);
  if (opts.json) {
    console.log(JSON.stringify(report, null, 2));
  } else {
    console.log(formatPhase1Report(report));
  }
}

main();
