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
    json: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--limit' && argv[i + 1]) opts.limit = Number(argv[++i]);
    else if (a === '--horizon' && argv[i + 1]) opts.horizon = Number(argv[++i]) === 2 ? 2 : 1;
    else if (a === '--max-ms' && argv[i + 1]) opts.maxMs = Number(argv[++i]);
    else if (a === '--pool-size' && argv[i + 1]) opts.counterPoolSize = Number(argv[++i]);
    else if (a === '--skip-endgames') opts.skipEndgames = true;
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
