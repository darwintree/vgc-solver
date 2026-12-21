// Run from the repository root after building dist, the addon and vgc-sided.
import {execFile} from 'node:child_process';
import {createHash} from 'node:crypto';
import {mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {tmpdir} from 'node:os';
import {dirname, join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {isDeepStrictEqual, parseArgs, promisify} from 'node:util';
import {difference, expectedScore, verifyWeights} from '../dist/src/analysis/certificate-math.js';
import {solveZeroSumMatrix} from '../dist/src/matrix-game.js';
import {decodeSideActionList, encodePersistentState} from '../dist/src/native/codec.js';
import {decodeSessionSnapshot, encodeAdvanceOptions, encodeSessionOptions} from '../dist/src/native/session-codec.js';
import {pairedThreads} from './vgc-sided-verify.mjs';

const hash = bytes => createHash('sha256').update(bytes).digest('hex');
const now = () => performance.now();
const execFileAsync = promisify(execFile);
const weightScale = 2 ** 32;
const entry = process.argv[1] && pathToFileURL(process.argv[1]).href;

function options() {
  const {positionals, values} = parseArgs({
    allowPositionals: true,
    options: {
      prepared: {type: 'string'},
      full: {type: 'boolean', default: false},
      sensitivity: {type: 'boolean', default: false},
      direct: {type: 'boolean', default: false},
      approx: {type: 'boolean', default: false},
      'target-pp': {type: 'string'},
      rollouts: {type: 'string'},
      seed: {type: 'string'},
      seconds: {type: 'string', default: '180'},
      depth: {type: 'string', default: '10'},
      workers: {type: 'string', default: '1'},
      out: {type: 'string'},
      'native-mib': {type: 'string', default: '0'},
      binary: {type: 'string', default: 'native/vgc-core/target/release/vgc-sided'},
    },
  });
  const seconds = Number(values.seconds), depth = Number(values.depth);
  const ms = Math.round(seconds * 1000);
  const rollouts = Number(values.rollouts ?? 512), seed = Number(values.seed ?? 0);
  const targetPp = values['target-pp'] === undefined ? undefined : Number(values['target-pp']);
  const nativeMiB = Number(values['native-mib']);
  const maxBytes = Math.floor(nativeMiB * 1024 ** 2);
  if ((values.prepared === undefined ? positionals.length !== 1 : !values.prepared || positionals.length !== 0) ||
      [values.full, values.sensitivity, values.direct].filter(Boolean).length > 1 ||
      (values.approx && !values.direct) ||
      (targetPp !== undefined && (!values.direct || values.workers === '1' ||
        !Number.isInteger(targetPp) || targetPp < 1 || targetPp > 100)) ||
      (!values.direct && (values.seed !== undefined || values.rollouts !== undefined)) ||
      ![values.seed, values.rollouts].every(v => v === undefined || /^\d+$/.test(v)) ||
      ![rollouts, seed].every(v => Number.isInteger(v) && v >= 0 && v <= 0xffffffff) || !values.out || !values.binary || !(values.direct ? ['1', '2', '4'] : ['1', '2']).includes(values.workers) ||
      !Number.isSafeInteger(ms) || ms < 1 || !Number.isSafeInteger(depth) || depth < 1 || depth > 32 ||
      !values['native-mib'].trim() || !Number.isSafeInteger(maxBytes) || maxBytes < 0 ||
      (nativeMiB > 0 && maxBytes === 0)) {
    throw new Error('Usage: node scripts/vgc-sided.mjs (KEY | --prepared DIR) --seconds 180 --depth 10 --out FILE [--workers 1|2|4 (4 requires --direct)] [--full|--sensitivity|--direct [--rollouts N] [--seed N] [--approx] [--target-pp 1..100 (requires 2 or 4 workers)]] [--native-mib 0] [--binary PATH]');
  }
  return {key: positionals[0], prepared: values.prepared, full: values.full, sensitivity: values.sensitivity, direct: values.direct, approx: values.approx, rollouts, seed, targetPp, seconds, ms, depth, workers: Number(values.workers),
    nativeMiB, maxBytes, binary: resolve(values.binary), out: values.out};
}

// Loading the replay parser initializes the simulator and its entire Dex.
// Keep binary-input runs independent of that cost and of previous searches.
async function replayReader() {
  const {loadReplayCase} = await import('./vgc-endgame-bench.mjs');
  const {prepareNativeBattle} = await import('../dist/src/native/solve-battle.js');
  const {formatSideAction} = await import('../dist/src/engine/adapter.js');
  return ({key}) => {
    const replay = loadReplayCase(key);
    const {ctx, ctxBuf, state} = prepareNativeBattle(replay.battle);
    const stateBuf = encodePersistentState(ctx, state);
    const teams = replay.battle.sides.map(s => ({
      name: s.name,
      pokemon: s.pokemon.map(p => ({
        name: p.name, species: p.species.name, slot: s.active.indexOf(p), hp: p.hp, maxHp: p.maxhp,
        pp: Object.fromEntries(p.moveSlots.map(m => [m.id, m.pp])),
      })),
    }));
    const metadata = {
      key, replay: replay.id, turn: replay.targetTurn, shape: replay.shape, teams,
      sourceSha256: hash(readFileSync(join('data/champions-replays/doubles', replay.id + '.json'))),
    };
    return {ctxBuf, stateBuf, metadata, describe: (side, slots) => formatSideAction(ctx, state, side, slots)};
  };
}

function readPrepared({prepared}) {
  const ctxBuf = readFileSync(join(prepared, 'ctx.bin'));
  const stateBuf = readFileSync(join(prepared, 'state.bin'));
  const manifest = readFileSync(join(prepared, 'manifest.json'));
  const {contextSha256, stateSha256} = JSON.parse(manifest);
  if (hash(ctxBuf) !== contextSha256 || hash(stateBuf) !== stateSha256) {
    throw new Error('Prepared input does not match manifest');
  }
  // Only the binary state is authoritative. Manifest labels may have been
  // produced by a build with a different legal action order.
  return {ctxBuf, stateBuf, metadata: {manifestSha256: hash(manifest)}};
}

function prepare({binary}, {ctxBuf, stateBuf, metadata, describe}) {
  const addonPath = resolve('dist/native/vgc_core.node');
  const addon = createRequire(import.meta.url)(addonPath);
  // Decode the very same ABI payloads that each CLI proof must reproduce.
  const actionBytes = [0, 1].map(side => addon.legalActionsNative(ctxBuf, stateBuf, side));
  const legal = actionBytes.map(bytes => decodeSideActionList(bytes));
  if (legal.some(list => !list.length)) throw new Error('Expected a nonterminal root');
  const actions = legal.map((list, side) => list.map((slots, index) => {
    if (!describe) return {index, slots};
    const {name, command} = describe(side, slots);
    return {index, name, command, slots};
  }));
  const input = {
    ...metadata, actions,
    contextSha256: hash(ctxBuf), stateSha256: hash(stateBuf), actionBytesSha256: actionBytes.map(hash),
    binarySha256: hash(readFileSync(binary)), addonSha256: hash(readFileSync(addonPath)),
  };
  return {ctxBuf, stateBuf, addon, actionBytes, legal, input};
}

function checkActionBytes(actual, expected, side) {
  if (!Array.isArray(actual) || actual.length !== 2) {
    throw new Error(`CLI side ${side} must provide actionBytes for both players`);
  }
  for (const [player, bytes] of expected.entries()) {
    const list = actual[player];
    if (!Array.isArray(list) || list.length !== bytes.length) {
      throw new Error(`CLI side ${side} actionBytes[${player}] length mismatch, expected ${bytes.length} bytes`);
    }
    // Compare JSON numbers directly. Buffer.from would truncate or wrap invalid bytes.
    const offset = bytes.findIndex((byte, i) => list[i] !== byte);
    if (offset !== -1) {
      throw new Error(`CLI side ${side} actionBytes[${player}] differs from addon at byte ${offset}`);
    }
  }
}

async function runCli(opts, files, side, {input, ctxBuf, stateBuf}, running) {
  const start = now();
  const flags = opts.full ? ['--full'] : opts.sensitivity ? ['--sensitivity'] :
    opts.direct ? ['--direct', String(opts.rollouts), String(opts.seed), ...(opts.workers === 4 ? ['--parallel'] : []), ...(opts.approx ? ['--approx'] : [])] : [];
  if (opts.targetPp !== undefined) flags.push('--target-pp', String(opts.targetPp));
  const job = execFileAsync(opts.binary, [...files, String(side), String(opts.depth), String(opts.ms), ...flags], {
    encoding: 'utf8', maxBuffer: 64 * 1024 ** 2,
    env: {...process.env, RAYON_NUM_THREADS: '1'},
  });
  const {child} = job;
  running.add(child);
  const closed = new Promise(resolve => child.once('close', resolve));
  child.stderr?.pipe(process.stderr, {end: false});
  let stdout;
  try {
    ({stdout} = await job);
  } finally {
    // A spawn error can reject the promise before the child's close event.
    await closed;
    running.delete(child);
  }
  const elapsedMs = now() - start;
  if (hash(readFileSync(opts.binary)) !== input.binarySha256 ||
      !readFileSync(files[0]).equals(ctxBuf) || !readFileSync(files[1]).equals(stateBuf)) {
    throw new Error(`CLI binary or battle input changed during side ${side}`);
  }
  return {data: JSON.parse(stdout), elapsedMs};
}

function readSide(data, side, {legal, actionBytes}, elapsedMs) {
  checkActionBytes(data?.actionBytes, actionBytes, side);
  const {rows, scores, stats} = data;
  if (data.side !== side || !Array.isArray(rows) || !Array.isArray(scores) ||
      !stats || typeof stats !== 'object' || Array.isArray(stats) ||
      [stats.prepareMs, stats.searchMs].some(t => t !== undefined && (!Number.isFinite(t) || t < 0)) ||
      scores.length !== rows.length || new Set(rows).size !== rows.length ||
      !rows.every(i => Number.isInteger(i) && i >= 0 && i < legal[side].length) ||
      !scores.every(row => Array.isArray(row) && row.length === legal[1 - side].length &&
        row.every(x => Number.isFinite(x) && x >= 0 && x <= 1))) {
    throw new Error(`Invalid side ${side} result or incomplete pure response matrix`);
  }
  const timedOut = stats.timedOut ?? stats.timed_out ?? stats.timeout;
  const stopReason = data.stopReason ?? data.stop_reason ?? stats.stopReason ?? stats.stop_reason ??
    stats.stop ?? (timedOut === true ? 'time' : timedOut === false ? 'completed' : 'not_reported');
  // A paired invocation has only one process wall clock. Keep each side's
  // own duration here and account for launch and exit once in sideWallMs.
  if (elapsedMs === undefined) {
    if (typeof stats.direct !== 'boolean' || !Number.isFinite(stats.prepareMs + stats.searchMs)) {
      throw new Error(`Invalid paired statistics for side ${side}`);
    }
    elapsedMs = stats.prepareMs + stats.searchMs;
  }
  return {side, rows, scores, stats, stopReason, elapsedMs, actionBytesVerified: true};
}

function checkPair(pair, sides, {ctxBuf, stateBuf}, workers) {
  if (!isDeepStrictEqual(pair.input?.context, [...ctxBuf]) || !isDeepStrictEqual(pair.input?.state, [...stateBuf])) {
    throw new Error('Paired proof does not match the battle input');
  }
  if (pair.weightScale !== weightScale || !Array.isArray(pair.witnesses) || pair.witnesses.length !== 2 ||
      !pair.witnesses.every(w => Array.isArray(w?.weightUnits))) {
    throw new Error('Invalid paired strategy weights');
  }
  // Rust can fall back to a single proof thread per side after admission.
  const threads = pairedThreads(sides, workers);
  if (pair.threads !== threads) throw new Error('Inconsistent paired thread count');
  for (const key of ['prepareMs', 'searchMs', 'sidedVerifyMs', 'totalMs']) {
    const value = pair.timing?.[key];
    if (!Number.isFinite(value) || value < 0) throw new Error(`Invalid paired timing: ${key}`);
  }
}

async function runSides(opts, files, prepared) {
  const running = new Set();
  if (opts.direct && opts.workers > 1) {
    const {data} = await runCli(opts, files, 'both', prepared, running);
    if ((data.targetPp ?? undefined) !== opts.targetPp) throw new Error('Unexpected target width');
    if (!Array.isArray(data.sides) || data.sides.length !== 2) throw new Error('Expected two paired proofs');
    const sides = data.sides.map((proof, i) => readSide(proof, i, prepared));
    return {sides, pair: data};
  }
  const run = async side => {
    const {data, elapsedMs} = await runCli(opts, files, side, prepared, running);
    return readSide(data, side, prepared, elapsedMs);
  };
  if (opts.workers === 1) return {sides: [await run(0), await run(1)]};

  const jobs = [run(0), run(1)];
  try {
    return {sides: await Promise.all(jobs)};
  } catch (error) {
    // This also covers malformed output and failed action or input checks.
    const stop = signal => {
      for (const child of running) {
        if (child.exitCode === null && child.signalCode === null) child.kill(signal);
      }
    };
    stop('SIGTERM');
    const force = setTimeout(() => stop('SIGKILL'), 1000);
    await Promise.allSettled(jobs);
    clearTimeout(force);
    throw error;
  }
}

// A pure proof keeps its binary64 scores. For a mixture, Rust rounds down
// each score and then the integer dot product (solver/sided/witness.rs).
function priceUnits(weightUnits, scores) {
  const pure = weightUnits.indexOf(weightScale);
  if (pure >= 0) return scores[pure].slice();
  return scores[0].map((_, j) => {
    let dot = 0n;
    for (const [k, w] of weightUnits.entries()) {
      if (w) dot += BigInt(w) * BigInt(Math.floor(scores[k][j] * weightScale));
    }
    return Number(dot >> 32n) / weightScale;
  });
}

// Rows always belong to the player proving a floor. For side 1, replies
// enumerate all original P1 rows. Preserve every positive weight and reply.
function certify({side, rows, scores, witness}, actions) {
  const replies = actions[1 - side];
  const trivial = !rows.length;
  // A deadline before the first completed row gives only the trivial floor.
  if (trivial) {
    rows = [0];
    scores = [replies.map(() => 0)];
  }
  const units = witness?.weightUnits;
  if (units !== undefined && (trivial || !Array.isArray(units) || !units.every(Number.isSafeInteger) ||
      (witness.weightScale !== undefined && witness.weightScale !== weightScale))) {
    throw new Error(`Invalid integer weights for side ${side}`);
  }
  const weights = units ? units.map(w => w / weightScale) : solveZeroSumMatrix(scores).p1;
  const mix = verifyWeights(weights, rows.length);
  if (!mix || (units && mix.normalized)) throw new Error(`Invalid strategy for side ${side}`);
  const replyScores = units ? priceUnits(units, scores) :
    replies.map((_, j) => mix.expectation(scores.map(row => row[j]), false));
  const guarantee = Math.min(...replyScores);
  if (units && (witness.guarantee !== guarantee || !isDeepStrictEqual(witness.replyScores, replyScores))) {
    throw new Error(`Inconsistent paired reply scores or guarantee for side ${side}`);
  }
  const label = ({index, name, command, slots}) => name === undefined ? {index, slots} : {index, name, command};
  const support = weights.flatMap((weight, k) => {
    if (!weight) return [];
    const action = actions[side][rows[k]];
    return [{...label(action), weight, scores: scores[k]}];
  });
  const worstReplies = replies.flatMap((action, j) =>
    replyScores[j] === guarantee ? [label(action)] : []);
  return {side, guarantee, trivial, normalized: mix.normalized, support, replyScores, worstReplies,
    ...(units && {weightScale, weightUnits: units})};
}

function interval(lower, upper) {
  if (!(0 <= lower && lower <= upper && upper <= 1)) throw new Error(`Conflicting root bounds [${lower}, ${upper}]`);
  const width = difference(upper, lower, true);
  return {lower, upper, width, widthPp: width * 100, under10pp: width < 0.1};
}

function rootOf([p1, p2]) {
  return interval(p1.guarantee, difference(1, p2.guarantee, true));
}

// Only compare the decoded instructions. A label or move name can occur
// more than once. The returned permutation maps legal index to snapshot index.
function permutation(legal, sorted) {
  if (legal.length !== sorted.length) throw new Error('Native action count mismatch');
  const indices = legal.map(a => sorted.findIndex(b => isDeepStrictEqual(a, b)));
  if (indices.includes(-1) || new Set(indices).size !== sorted.length) {
    throw new Error('Native action mapping is not bijective');
  }
  return indices;
}

function runNative({ctxBuf, stateBuf, legal, addon}, {ms, maxBytes}) {
  const settings = {threads: 1, tolerance: 0.19999999};
  const limits = {maxSearchMs: ms, maxBytes, maxNodes: 0xffffffff};
  const start = now();
  const handle = addon.createSessionNative(ctxBuf, stateBuf, encodeSessionOptions(settings));
  let snapshot;
  try {
    snapshot = decodeSessionSnapshot(addon.advanceSessionNative(handle, encodeAdvanceOptions(limits)));
  } finally {
    if (addon.closeSessionSyncNative) addon.closeSessionSyncNative(handle);
    else addon.closeSessionNative(handle);
  }
  const elapsedMs = now() - start;
  const {result, retainedBytes, advanceSearchMs} = snapshot;
  const order = [permutation(legal[0], result.rootActions1), permutation(legal[1], result.rootActions2)];
  const root = interval(expectedScore(result.lowerBound, false), expectedScore(result.upperBound, true));
  const report = {
    settings, limits, root, legalToSnapshot: order, stats: result.stats, stopReason: result.stopReason,
    converged: result.converged, exact: result.exact, retainedBytes, advanceSearchMs, elapsedMs,
  };
  return {report, result};
}

function mergeNative({side, rows, scores, witness}, order, result) {
  const candidates = new Map(rows.map((i, r) => [i, scores[r]]));
  const own = order[side], replies = order[1 - side];
  let improved = false;
  const merged = own.map((a, i) => replies.map((b, j) => {
    // i, j are legal indices. a, b are sorted snapshot indices. P2 proposes
    // columns, so negate and transpose the native utility interval for P2.
    const k = side === 0 ? a * order[1].length + b : b * order[1].length + a;
    const lo = result.payoffMatrixLower[k], hi = result.payoffMatrixUpper[k];
    const floor = expectedScore(side === 0 ? lo : -hi, false);
    const score = candidates.get(i)?.[j] ?? 0;
    // A binary64 score must fit under the ceiling rounded DOWN. Checking
    // before conversion to the opponent's floor catches sub-ulp conflicts.
    if (score > 0 && score > expectedScore(side === 0 ? hi : -lo, false)) {
      throw new Error(`CLI side ${side} exceeds native ceiling at action ${i}, reply ${j}`);
    }
    if (floor > score) improved = true;
    return Math.max(floor, score);
  }));
  // Adding only zero rows doesn't justify replacing a paired witness.
  if (!improved && witness.weightUnits) return {side, rows, scores, witness};
  return {side, rows: own.map((_, i) => i), scores: merged};
}

function checkCells([p1, p2]) {
  for (const [r, i] of p1.rows.entries()) {
    for (const [c, j] of p2.rows.entries()) {
      // For validated [0, 1] scores a conflict requires at least one
      // entry >= 1/2. Sterbenz's lemma makes its complement exact.
      const a = p1.scores[r][j], b = p2.scores[c][i];
      if (Math.max(a, b) >= 0.5 && Math.min(a, b) > 1 - Math.max(a, b)) {
        throw new Error(`Conflicting certificates at native cell (${i}, ${j})`);
      }
    }
  }
}

async function main() {
  const parseStart = now();
  const opts = options();
  const read = opts.prepared ? readPrepared : await replayReader();
  const sessions = opts.maxBytes > 0 ? await import('../dist/src/native/index.js') : null;
  const start = parseStart;
  const prepared = prepare(opts, read(opts));
  if (sessions && !sessions.hasNativeSessions(prepared.addon)) throw new Error('Native session API unavailable');
  const {ctxBuf, stateBuf, input} = prepared;
  const dir = mkdtempSync(join(tmpdir(), 'vgc-sided-'));
  let sides, pair, inputPrepareMs, sideWallMs;
  try {
    const files = [join(dir, 'ctx.bin'), join(dir, 'state.bin')];
    writeFileSync(files[0], ctxBuf);
    writeFileSync(files[1], stateBuf);
    const sideStart = now();
    inputPrepareMs = sideStart - start;
    ({sides, pair} = await runSides(opts, files, prepared));
    sideWallMs = now() - sideStart;
  } finally {
    rmSync(dir, {recursive: true, force: true});
  }
  const checkStart = now();
  if (pair) checkPair(pair, sides, prepared, opts.workers);
  checkCells(sides);
  for (const side of sides) {
    side.witness = certify({...side, witness: pair?.witnesses[side.side]}, input.actions);
  }
  const sidedRoot = rootOf(sides.map(s => s.witness));
  if (pair && !isDeepStrictEqual(sidedRoot, pair.root)) throw new Error('Inconsistent paired root interval');
  const paired = pair?.timing;
  const sidedVerifyMs = (paired?.sidedVerifyMs ?? 0) + (now() - checkStart);
  let root = sidedRoot, native, merged;
  if (opts.maxBytes > 0) {
    const {report, result} = runNative(prepared, opts);
    native = report;
    const mergeStart = now();
    const matrices = sides.map(side => mergeNative(side, native.legalToSnapshot, result));
    checkCells(matrices);
    const witnesses = matrices.map(matrix => matrix.witness ?? certify(matrix, input.actions));
    const verified = rootOf(witnesses);
    merged = {root: verified, witnesses, verifyMs: now() - mergeStart};
    // Keep the root reproducible using just the exported strategy witnesses.
    root = interval(Math.max(sidedRoot.lower, verified.lower), Math.min(sidedRoot.upper, verified.upper));
    native.intersection = interval(Math.max(root.lower, native.root.lower), Math.min(root.upper, native.root.upper));
  }
  const sideMs = sides.map(s => s.elapsedMs);
  const sidePrepareMs = sides.map(s => s.stats.prepareMs ?? 0);
  const sideSearchMs = sides.map((s, i) => s.stats.searchMs ?? Math.max(0, s.elapsedMs - sidePrepareMs[i]));
  const sideSearchSumMs = sideSearchMs[0] + sideSearchMs[1];
  // The paired CLI measures shared preparation and wall search directly.
  // Independent processes use the longest reported path for both phases.
  // sideWallMs measures the whole CLI phase, including launch and validation.
  const duration = i => sidePrepareMs[i] + sideSearchMs[i];
  const criticalSide = opts.workers === 1 ? null : (duration(0) >= duration(1) ? 0 : 1);
  const proofPrepareMs = paired?.prepareMs ??
    (criticalSide === null ? sidePrepareMs[0] + sidePrepareMs[1] : sidePrepareMs[criticalSide]);
  const proofSearchMs = paired?.searchMs ?? (criticalSide === null ? sideSearchSumMs : sideSearchMs[criticalSide]);
  const timing = {
    inputPrepareMs, sideMs, sideWallMs, sidePrepareMs, sideSearchMs, sideSearchSumMs, criticalSide, paired, sidedVerifyMs,
    nativeMs: native?.elapsedMs ?? 0, mergeVerifyMs: merged?.verifyMs ?? 0,
    prepareMs: inputPrepareMs + proofPrepareMs + (native?.stats.prepareMs ?? 0),
    searchMs: proofSearchMs + (native?.advanceSearchMs ?? 0),
    totalMs: now() - start,
  };
  const workers = Math.min(opts.workers, 2);
  const threads = pair?.threads ?? workers;
  const concurrency = {workers, threadsPerWorker: threads / workers, threads};
  const report = {
    input, options: opts, node: process.version, ...concurrency, warmup: 0, runs: 1,
    scale: 'P1 win + half draw. Each side proves its own floor against all replies in native legal order.',
    root, sidedRoot, sides, native, merged, timing,
    rootWitnesses: {
      lower: root.lower === sidedRoot.lower ? 'sides[0].witness' : 'merged.witnesses[0]',
      upper: root.upper === sidedRoot.upper ? 'sides[1].witness' : 'merged.witnesses[1]',
    },
  };
  mkdirSync(dirname(opts.out), {recursive: true});
  writeFileSync(opts.out, JSON.stringify(report, null, 2) + '\n');
  console.log(JSON.stringify({key: opts.key, prepared: opts.prepared, out: opts.out, ...concurrency, root, sidedRoot, timing}));
}

export {certify, checkCells, rootOf};

if (entry === import.meta.url) await main();
