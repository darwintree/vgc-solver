// Run at the repository root with dist, the addon and vgc-sided already built.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {closeSync, existsSync, mkdirSync, openSync, readFileSync, writeFileSync} from 'node:fs';
import {basename, dirname, join, resolve} from 'node:path';
import {parseArgs} from 'node:util';
import {json, outputDirectory, sha} from './inputs.mjs';

const usage = `node scripts/vgc-sided-bench/run.mjs (--prepared DIR | --index FILE [--split dev|frozen] [--ids 09,10,15] [--variants])
  --out NEW_DIR [--binary PATH] [--depth 10] [--ms 10000] [--runs 1]
  [--direct [--workers 2|4] [--rollouts 512] [--seeds 0,1] [--approx] [--target-pp 1..100] | --adaptive]
Generated indexes default to dev/base. Permutation indexes run all variants.
Each run repeats every seed (default 0). --ms is the Rust search budget.
Widths must be strictly below --target-pp (default 10, no early stop unless supplied).`;
const str = {type: 'string'}, flag = {type: 'boolean'};
const {values: opts} = parseArgs({options: {
  prepared: str, index: str, split: str, ids: str, variants: flag, out: str, binary: str, depth: str, ms: str,
  runs: str, workers: str, rollouts: str, seeds: str, 'target-pp': str, direct: flag, approx: flag, adaptive: flag, help: flag,
}});
if (opts.help) {
  console.log(usage);
  process.exit(0);
}

function integer(name, value, min = 1, max = Number.MAX_SAFE_INTEGER) {
  const n = Number(value);
  assert(/^\d+$/.test(value) && n >= min && n <= max, 'Invalid --' + name);
  return n;
}

assert(Boolean(opts.prepared) !== Boolean(opts.index) && opts.binary !== '', usage);
assert(!opts.approx || opts.direct, '--approx requires --direct');
assert(!opts.adaptive || (!opts.direct && opts.rollouts == null && opts.seeds == null && opts['target-pp'] == null),
  '--adaptive cannot use direct options');
const workers = integer('workers', opts.workers ?? '2');
assert(workers === 2 || (workers === 4 && !opts.adaptive), 'Expected 2 workers, or 4 with --direct');
const config = {
  binary: resolve(opts.binary ?? 'native/vgc-core/target/release/vgc-sided'),
  depth: integer('depth', opts.depth ?? '10', 1, 32), ms: integer('ms', opts.ms ?? '10000'),
  workers, runs: integer('runs', opts.runs ?? '1'), warmup: 0, schedule: opts.adaptive ? 'adaptive' : 'direct', approximate: Boolean(opts.approx),
  rollouts: opts.adaptive ? null : integer('rollouts', opts.rollouts ?? '512', 0, 0xffffffff),
  seeds: opts.adaptive ? [null] : (opts.seeds ?? '0').split(',').map(s => integer('seeds', s, 0, 0xffffffff)),
  targetPp: opts['target-pp'] == null ? null : integer('target-pp', opts['target-pp'], 1, 100),
};
const out = outputDirectory(opts.out);
const hashFile = path => sha(readFileSync(path));

function input(dir, entry) {
  const contextSha256 = hashFile(join(dir, 'ctx.bin')), stateSha256 = hashFile(join(dir, 'state.bin'));
  const path = join(dir, 'manifest.json');
  if (!entry && !existsSync(path)) return {dir, id: basename(dir), contextSha256, stateSha256};
  const bytes = readFileSync(path), manifestSha256 = sha(bytes), manifest = JSON.parse(bytes);
  if (entry) {
    assert.equal(manifestSha256, entry.manifestSha256, 'Manifest mismatch in ' + dir);
    for (const key of ['id', 'split', 'variant']) assert.equal(manifest[key], entry[key], 'Wrong ' + key + ' in ' + dir);
  }
  for (const expected of [entry, manifest].filter(Boolean)) {
    assert.equal(contextSha256, expected.contextSha256, 'Context mismatch in ' + dir);
    assert.equal(stateSha256, expected.stateSha256, 'State mismatch in ' + dir);
  }
  const {id = basename(dir), split, variant, minPP, minOrdinaryPP} = manifest;
  return {dir, id, split, variant, minPP, minOrdinaryPP, contextSha256, stateSha256, manifestSha256};
}

function select(summary) {
  if (opts.prepared) {
    assert(opts.split == null && opts.ids == null && !opts.variants, 'Selection requires --index');
    return [input(resolve(opts.prepared))];
  }
  const file = resolve(opts.index), bytes = readFileSync(file);
  const {schema, id, abiVersion, entries} = JSON.parse(bytes);
  assert(schema === 1 && Array.isArray(entries) && entries.length, 'Invalid input index');
  summary.index = {file, abiVersion, sha256: sha(bytes)};
  const load = e => input(resolve(dirname(file), e.path), {id, ...e});
  if (id) {
    assert(opts.split == null && opts.ids == null && !opts.variants, 'Permutation indexes run all variants');
    return entries.map(load);
  }
  const split = opts.split ?? 'dev';
  assert(['dev', 'frozen'].includes(split), 'Expected --split dev|frozen');
  const selected = entries.filter(e => e.split === split && (opts.variants || e.variant === 'base'));
  const ids = opts.ids?.split(',');
  const matches = (e, key) => e.id === key || e.id.startsWith(key + '-');
  for (const key of ids ?? []) assert(selected.some(e => matches(e, key)), 'Unknown id in ' + split + ': ' + key);
  assert(selected.length, 'No inputs in ' + split);
  return selected.filter(e => !ids || ids.some(key => matches(e, key))).map(load);
}

function measure(result, source, {reprice, pairedThreads}) {
  const {binary, depth, ms, rollouts, targetPp} = config;
  const {dir} = source;
  const args = [join(dir, 'ctx.bin'), join(dir, 'state.bin'), 'both', String(depth), String(ms)];
  if (!opts.adaptive) args.push('--direct', String(rollouts), String(result.seed));
  if (workers === 4) args.push('--parallel');
  if (opts.approx) args.push('--approx');
  if (targetPp != null) args.push('--target-pp', String(targetPp));
  const path = join(out, result.report);
  const fd = openSync(path, 'wx');
  const start = performance.now();
  let child;
  try {
    // Direct stdout to the raw report. The wall clock includes launch, output and exit.
    child = spawnSync(binary, args, {cwd: out, stdio: ['ignore', fd, 'pipe'], encoding: 'utf8',
      env: {...process.env, RAYON_NUM_THREADS: '1'}});
  } finally {
    closeSync(fd);
    result.wallMs = performance.now() - start;
  }
  if (child.stderr) result.stderr = child.stderr;
  if (child.error) throw child.error;
  if (child.status !== 0) throw new Error('vgc-sided exited with ' + (child.signal ?? child.status));
  result.stage = 'report';
  const report = JSON.parse(readFileSync(path, 'utf8'));
  result.timing = report.timing;
  result.horizons = report.sides.map(s => s.stats.horizon);
  result.stage = 'reprice';
  const check = performance.now();
  try {
    result.repriced = reprice(report, dir);
  } finally {
    result.repriceMs = performance.now() - check;
  }
  result.stage = 'metadata';
  assert.equal(sha(Buffer.from(report.input.context)), source.contextSha256, 'Context changed');
  assert.equal(sha(Buffer.from(report.input.state)), source.stateSha256, 'State changed');
  assert.equal(report.targetPp, targetPp, 'Unexpected target');
  const direct = report.sides.map(s => s.stats.direct);
  assert(direct.every(d => typeof d === 'boolean' && (!opts.adaptive || !d)), 'Unexpected schedule');
  assert.equal(report.threads, pairedThreads(report.sides, workers), 'Unexpected thread count');
  for (const key of ['prepareMs', 'searchMs', 'sidedVerifyMs', 'totalMs']) {
    assert(Number.isFinite(report.timing[key]) && report.timing[key] >= 0, 'Invalid timing ' + key);
  }
  delete result.stage;
  const measuredRoot = report.approximate ? report.approxRoot : report.root;
  assert(measuredRoot && Number.isFinite(measuredRoot.width), 'Missing measured root interval');
  const approximateContract = !report.approximate ||
    report.sides.every(side => side.stats?.approximateContract === true);
  const withinTarget = measuredRoot.width < (targetPp ?? 10) / 100;
  Object.assign(result, {
    root: report.root,
    approxRoot: report.approxRoot ?? null,
    threads: report.threads,
    direct,
    stopReasons: report.sides.map(s => s.stopReason),
    status: report.approximate && !approximateContract
      ? 'informational'
      : withinTarget ? 'met' : 'miss',
  });
}

mkdirSync(out);
const summary = {schema: 1, node: process.version, platform: process.platform, arch: process.arch,
  argv: process.argv.slice(2), config, results: [],
  counts: {met: 0, miss: 0, informational: 0, error: 0}};
try {
  summary.binarySha256 = hashFile(config.binary);
  summary.inputs = select(summary);
  summary.addonSha256 = hashFile('dist/native/vgc_core.node');
  const verifier = await import('../vgc-sided-verify.mjs');
  for (const [i, source] of summary.inputs.entries()) {
    for (let run = 1; run <= config.runs; run++) {
      for (const seed of config.seeds) {
        const result = {input: i, id: source.id, variant: source.variant, seed, run, stage: 'process',
          report: 'report-' + (summary.results.length + 1) + '.json'};
        const start = performance.now();
        try {
          measure(result, source, verifier);
        } catch (error) {
          result.status = 'error';
          result.error = error.message;
        }
        result.totalMs = performance.now() - start;
        summary.results.push(result);
        summary.counts[result.status]++;
      }
    }
  }
  assert.equal(hashFile(config.binary), summary.binarySha256, 'Binary changed during benchmark');
} catch (error) {
  summary.error = error.message;
  summary.counts.error++;
}
const file = join(out, 'summary.json');
writeFileSync(file, json(summary), {flag: 'wx'});
console.log(JSON.stringify({file, ...summary.counts, error: summary.error}));
if (summary.counts.error) process.exitCode = 1;
