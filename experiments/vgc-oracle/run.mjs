import {writeFileSync} from 'node:fs';
import {setImmediate} from 'node:timers/promises';
import {parseArgs} from 'node:util';
import {pathToFileURL} from 'node:url';
import {milestones, recursiveDefaults, recursiveSlices} from './recursive.mjs';
import {units} from './mass.mjs';
import {defaults, MiB, runCase} from './worker.mjs';

const usage = `node experiments/vgc-oracle/run.mjs --cases id_rN[,id_rN...]
  --mode baseline|fresh-cell|col-batch|adaptive|recursive  --isolate-batches
  --threads N  --tolerance W  --max-nodes N  --batch-mib N  --enable-prior true|false
  --support-cols N  --support-rows N  --side upper|both  --lower-share 0.2
  recursive: --side lower|upper|both  --continuous  --save-every-s 60
  --import-w10 path  --checkpoint directory
  --bootstrap-ms N  --dwell-ms N  (recursive defaults 2500, 5000 and --slice-ms 350)
  --max-depth N  --max-outcomes N  --max-widen-outcomes N  --max-raw-leaves N
  --upper-hints true|false  --lower-diversification true|false
  --explore-share 0.2  --challenger-cols i[,i...]
  --focus-pairs N|row,col[;row,col...]  --support-rows i[,i...]
  --targets 0,-0.2,-0.4,-0.6,-0.8,-0.96
  --slice-ms N  --budget-ms N  --checkpoints ms[,ms...]  --json path
Wall time includes batch setup and retirement. RSS is the largest individual
process peak in MiB. WR width is in percentage points, counting draws as half.`;

export function parseOptions(args) {
  const fields = ['cases', 'mode', 'threads', 'tolerance', 'max-nodes', 'batch-mib', 'enable-prior',
    'support-cols', 'support-rows', 'side', 'import-w10', 'checkpoint', 'max-depth', 'max-outcomes', 'focus-pairs',
    'max-widen-outcomes', 'max-raw-leaves', 'upper-hints', 'lower-diversification', 'explore-share', 'challenger-cols',
    'bootstrap-ms', 'dwell-ms', 'save-every-s', 'slice-ms', 'budget-ms', 'checkpoints', 'targets', 'lower-share', 'json'];
  const {values} = parseArgs({args, options: {
    ...Object.fromEntries(fields.map(key => [key, {type: 'string'}])),
    'isolate-batches': {type: 'boolean'}, continuous: {type: 'boolean'}, help: {type: 'boolean'},
  }});
  if (values.help) return {help: true};
  const cases = values.cases?.split(',');
  if (!cases?.every(id => /^[\w-]+_r[1-9]\d*$/.test(id))) throw new Error('Expected --cases id_rN[,id_rN...]');
  const options = {...defaults, isolateBatches: !!values['isolate-batches']};
  const invalid = flag => { throw new Error(`Invalid --${flag} ${values[flag]}`); };
  for (const [flag, allowed] of [['mode', ['baseline', 'fresh-cell', 'col-batch', 'adaptive', 'recursive']],
    ['side', values.mode === 'recursive' ? ['upper', 'lower', 'both'] : ['upper', 'both']], ['enable-prior', ['true', 'false']]]) {
    if (values[flag] === undefined) continue;
    if (!allowed.includes(values[flag])) invalid(flag);
    if (flag === 'enable-prior') options.enablePrior = values[flag] === 'true';
    else options[flag] = values[flag];
  }
  const recursive = options.mode === 'recursive';
  if (recursive) {
    if (cases.length !== 1) invalid('cases');
    if (options.isolateBatches) invalid('isolate-batches');
    Object.assign(options, recursiveDefaults, {targets: milestones[options.side], importW10: values['import-w10'],
      checkpoint: values.checkpoint, supportRows: []});
    options.continuous = !!values.continuous;
    if (options.continuous && !values['budget-ms']) options.budgetMs = null;
    if (options.side === 'both' && values.targets !== undefined) invalid('targets');
    if (values['save-every-s'] !== undefined) {
      options.saveEveryS = Number(values['save-every-s']);
      if (!(options.saveEveryS > 0 && Number.isFinite(options.saveEveryS * 1000))) invalid('save-every-s');
    }
    const indices = (text, flag) => text.split(',').map(v => {
      if (!/^\d+$/.test(v) || !Number.isSafeInteger(Number(v))) invalid(flag);
      return Number(v);
    });
    for (const [flag, key] of [['support-rows', 'supportRows'], ['challenger-cols', 'challengerCols']]) {
      if (values[flag] === undefined) continue;
      options[key] = indices(values[flag], flag);
      if (new Set(options[key]).size !== options[key].length) invalid(flag);
    }
    for (const [flag, key] of [['upper-hints', 'upperHints'], ['lower-diversification', 'lowerDiversification']]) {
      if (values[flag] === undefined) continue;
      if (!['true', 'false'].includes(values[flag])) invalid(flag);
      options[key] = values[flag] === 'true';
    }
    if (values['explore-share'] !== undefined) {
      options.exploreShare = Number(values['explore-share']);
      if (!values['explore-share'].trim() || !(options.exploreShare >= 0 && options.exploreShare <= 1)) invalid('explore-share');
    }
    if (values['focus-pairs']?.includes(',')) {
      options.pairs = values['focus-pairs'].split(';').map(v => indices(v, 'focus-pairs'));
      if (options.pairs.some(p => p.length !== 2) ||
          new Set(options.pairs.map(p => p.join(','))).size !== options.pairs.length) invalid('focus-pairs');
      options.focusPairs = options.pairs.length;
    }
  } else {
    for (const key of ['continuous', 'save-every-s', 'import-w10', 'checkpoint', 'max-depth', 'max-outcomes', 'max-widen-outcomes', 'max-raw-leaves',
      'upper-hints', 'lower-diversification', 'explore-share', 'challenger-cols', 'focus-pairs', 'bootstrap-ms', 'dwell-ms']) {
      if (values[key] !== undefined) invalid(key);
    }
  }
  for (const [flag, key] of Object.entries({
    threads: 'threads', 'max-nodes': 'maxNodes', 'batch-mib': 'batchMiB', 'support-cols': 'supportCols',
    ...(recursive ? {'max-depth': 'maxDepth', 'max-outcomes': 'maxOutcomes', 'max-widen-outcomes': 'maxWidenOutcomes',
      'max-raw-leaves': 'maxRawLeaves',
      'bootstrap-ms': 'bootstrapMs', 'dwell-ms': 'dwellMs',
      ...(!options.pairs && {'focus-pairs': 'focusPairs'})} : {'support-rows': 'supportRows'}),
    'slice-ms': 'sliceMs', 'budget-ms': 'budgetMs',
  })) {
    if (values[flag] === undefined) continue;
    const n = Number(values[flag]);
    if (!Number.isSafeInteger(n) || n < (flag === 'max-depth' ? 0 : 1)) invalid(flag);
    options[key] = n;
  }
  if (options.threads > 64) invalid('threads');
  if (options.maxNodes > 0xffffffff) invalid('max-nodes');
  if (!Number.isSafeInteger(options.batchMiB * MiB)) invalid('batch-mib');
  if (values.tolerance !== undefined) options.tolerance = Number(values.tolerance);
  if (!(options.tolerance >= 0 && options.tolerance <= 2)) invalid('tolerance');
  if (values['lower-share'] !== undefined) options.lowerShare = Number(values['lower-share']);
  if (!(options.lowerShare > 0 && options.lowerShare < 1)) invalid('lower-share');
  for (const flag of ['checkpoints', 'targets']) {
    if (values[flag] === undefined) continue;
    const list = values[flag].split(',').map(s => s.trim() ? Number(s) : NaN);
    if (flag === 'checkpoints' ? list.some(ms => !Number.isSafeInteger(ms) || ms < 1)
      : list.some((t, k) => !Number.isFinite(t) || Math.abs(t) > 1 || (options.side === 'lower' ? t <= list[k - 1] : t >= list[k - 1]))) invalid(flag);
    options[flag] = list;
  }
  return {cases, options, json: values.json};
}

function printCheckpoint(c) {
  const labels = c.support.slice(0, 3).map(s => `${s.label} ${(s.weight * 100).toFixed(1)}%`).join(' | ');
  const pad = (n, size, digits = 0) => n.toFixed(digits).padStart(size);
  const lower = n => pad(Math.floor(n * 1e4) / 1e4, 7, 4);
  const upper = n => pad(Math.ceil(n * 1e4) / 1e4, 7, 4);
  console.log(pad(c.wallMs, 7), pad(c.nativeSearchMs, 8), pad(c.overheadPct, 6, 1),
    `[${lower(c.certifiedLower)},${upper(c.certifiedUpper)}]`,
    pad(c.widthWRPct, 6, 2), upper(c.pureUpper), pad(c.target, 5, 2),
    pad(c.escapingRows.length, 4), lower(c.restricted.a),
    pad(c.peakRssBytes / MiB, 5), pad(c.peakRetainedBytes / MiB, 5),
    `${c.sessionsCreated}/${c.sessionsRetired}`.padStart(7), c.support.length, labels);
  for (const message of c.anomalies) console.warn(message);
}

export function printProgress({elapsedMs, lower, upper, delta, states, edges, maxDepth, rss, anomalies}) {
  // Scale the score exactly before rounding to thousandths of a percent.
  const scale = 1n << 1074n;
  const l = (Number(units(lower) * 100000n / scale) / 1000).toFixed(3);
  const u = (Number((units(upper) * 100000n + scale - 1n) / scale) / 1000).toFixed(3);
  console.log(`[${(elapsedMs / 1000).toFixed(1)}s] full=[${l}%, ${u}%] delta=${delta.toFixed(4)}pp` +
    ` states=${states} edges=${edges} maxDepth=${maxDepth} rss=${Math.ceil(rss)}MiB anomalies=${anomalies}`);
}

async function runInterruptible(id, options) {
  const controller = new AbortController();
  const stop = () => controller.abort();
  process.on('SIGINT', stop);
  process.on('SIGTERM', stop);
  try {
    const search = recursiveSlices(id, {...options, signal: controller.signal, onProgress: printProgress});
    for (;;) {
      const step = search.next();
      if (step.done) return step.value;
      await setImmediate();
    }
  } finally {
    process.off('SIGINT', stop);
    process.off('SIGTERM', stop);
  }
}

async function main() {
  const {help, cases, options, json} = parseOptions(process.argv.slice(2));
  if (help) return console.log(usage);
  const results = [];
  for (const id of cases) {
    console.log(`\n${id}  ${options.mode}  native  threads=${options.threads}  cap=${options.batchMiB} MiB  budget=${options.budgetMs == null ? 'continuous' : options.budgetMs + "ms"}`);
    if (options.mode === 'recursive') {
      const {report} = await runInterruptible(id, options);
      console.log(`${report.reason} resumed=${report.resumed} prepare=${report.prepareMs.toFixed(1)}ms search=${report.nativeSearchMs.toFixed(1)}ms total=${report.totalMs.toFixed(1)}ms`);
      results.push({id, ...report});
      continue;
    }
    console.log(' wallMs searchMs  over%    certified[L,U]    WR%  pure U     t  esc   a(S2)   RSS  kept  new/end S2 top labels');
    const result = await runCase(id, options, printCheckpoint);
    const c = result.checkpoints.at(-1);
    console.log(`${result.reason}  prepare=${c.prepareMs.toFixed(1)}ms  LP=${c.lpMs.toFixed(1)}ms  snapshot=${c.snapshotMs.toFixed(1)}ms  teardown=${c.teardownMs.toFixed(1)}ms  orchestration=${c.orchestrationMs.toFixed(1)}ms  improved=${c.uniqueCellsImproved}  repeats=${c.repeatedAttempts}/${c.pairAttempts}`);
    if (c.peakRetainedExcessBytes) console.warn(`Native peak exceeded batch cap by ${c.peakRetainedExcessBytes} bytes`);
    if (json) results.push({id, ...result});
  }
  if (json) writeFileSync(json, JSON.stringify({node: process.version, backend: 'native', options, results}, null, 2) + '\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch(error => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
