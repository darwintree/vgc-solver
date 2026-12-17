// Run from the repository root after building dist, the addon and vgc-sided.
import {execFile} from 'node:child_process';
import {createHash} from 'node:crypto';
import {mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {tmpdir} from 'node:os';
import {dirname, join, resolve} from 'node:path';
import {isDeepStrictEqual, parseArgs, promisify} from 'node:util';
import {difference, expectedScore, verifyWeights} from '../dist/src/analysis/certificate-math.js';
import {solveZeroSumMatrix} from '../dist/src/matrix-game.js';
import {decodeSideActionList, encodePersistentState} from '../dist/src/native/codec.js';
import {decodeSessionSnapshot, encodeAdvanceOptions, encodeSessionOptions} from '../dist/src/native/session-codec.js';

const hash = bytes => createHash('sha256').update(bytes).digest('hex');
const now = () => performance.now();
const execFileAsync = promisify(execFile);

function options() {
  const {positionals, values} = parseArgs({
    allowPositionals: true,
    options: {
      prepared: {type: 'string'},
      full: {type: 'boolean', default: false},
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
  const nativeMiB = Number(values['native-mib']);
  const maxBytes = Math.floor(nativeMiB * 1024 ** 2);
  if ((values.prepared === undefined ? positionals.length !== 1 : !values.prepared || positionals.length !== 0) ||
      !values.out || !values.binary || !['1', '2'].includes(values.workers) ||
      !Number.isSafeInteger(ms) || ms < 1 || !Number.isSafeInteger(depth) || depth < 1 || depth > 32 ||
      !values['native-mib'].trim() || !Number.isSafeInteger(maxBytes) || maxBytes < 0 ||
      (nativeMiB > 0 && maxBytes === 0)) {
    throw new Error('Usage: node scripts/vgc-sided.mjs (KEY | --prepared DIR) --seconds 180 --depth 10 --out FILE [--workers 1|2] [--full] [--native-mib 0] [--binary PATH]');
  }
  return {key: positionals[0], prepared: values.prepared, full: values.full, seconds, ms, depth, workers: Number(values.workers),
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
  // Decode the very same ABI payloads that the two CLI runs must reproduce.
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

async function runSide(opts, files, side, {legal, actionBytes, input, ctxBuf, stateBuf}, running) {
  const start = now();
  const job = execFileAsync(opts.binary, [...files, String(side), String(opts.depth), String(opts.ms), ...(opts.full ? ['--full'] : [])], {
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
  const data = JSON.parse(stdout);
  checkActionBytes(data?.actionBytes, actionBytes, side);
  if (hash(readFileSync(opts.binary)) !== input.binarySha256 ||
      !readFileSync(files[0]).equals(ctxBuf) || !readFileSync(files[1]).equals(stateBuf)) {
    throw new Error(`CLI binary or battle input changed during side ${side}`);
  }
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
  return {side, rows, scores, stats, stopReason, elapsedMs, actionBytesVerified: true};
}

async function runSides(opts, files, prepared) {
  const running = new Set();
  const run = side => runSide(opts, files, side, prepared, running);
  if (opts.workers === 1) return [await run(0), await run(1)];

  const jobs = [run(0), run(1)];
  try {
    return await Promise.all(jobs);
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

// Rows always belong to the player proving a floor. For side 1, replies
// enumerate all original P1 rows. Preserve every positive weight and reply.
function certify({side, rows, scores}, actions) {
  const replies = actions[1 - side];
  const trivial = !rows.length;
  // A deadline before the first completed row gives only the trivial floor.
  if (trivial) {
    rows = [0];
    scores = [replies.map(() => 0)];
  }
  const {p1: weights} = solveZeroSumMatrix(scores);
  const mix = verifyWeights(weights, rows.length);
  if (!mix) throw new Error(`Invalid strategy for side ${side}`);
  const replyScores = replies.map((_, j) => mix.expectation(scores.map(row => row[j]), false));
  const guarantee = Math.min(...replyScores);
  const label = ({index, name, command, slots}) => name === undefined ? {index, slots} : {index, name, command};
  const support = weights.flatMap((weight, k) => {
    if (!weight) return [];
    const action = actions[side][rows[k]];
    return [{...label(action), weight, scores: scores[k]}];
  });
  const worstReplies = replies.flatMap((action, j) =>
    replyScores[j] === guarantee ? [label(action)] : []);
  return {side, guarantee, trivial, normalized: mix.normalized, support, replyScores, worstReplies};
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

function mergeNative({side, rows, scores}, order, result) {
  const candidates = new Map(rows.map((i, r) => [i, scores[r]]));
  const own = order[side], replies = order[1 - side];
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
    return Math.max(floor, score);
  }));
  return {side, rows: own.map((_, i) => i), scores: merged};
}

function checkCells([p1, p2]) {
  for (const [r, i] of p1.rows.entries()) {
    for (const [c, j] of p2.rows.entries()) {
      if (p1.scores[r][j] > difference(1, p2.scores[c][i], false)) {
        throw new Error(`Conflicting certificates at native cell (${i}, ${j})`);
      }
    }
  }
}

async function main() {
  const parseStart = now();
  const opts = options();
  const parseMs = now() - parseStart;
  const read = opts.prepared ? readPrepared : await replayReader();
  const sessions = opts.maxBytes > 0 ? await import('../dist/src/native/index.js') : null;
  const start = now() - parseMs;
  const prepared = prepare(opts, read(opts));
  if (sessions && !sessions.hasNativeSessions(prepared.addon)) throw new Error('Native session API unavailable');
  const {ctxBuf, stateBuf, input} = prepared;
  const dir = mkdtempSync(join(tmpdir(), 'vgc-sided-'));
  let sides, inputPrepareMs, sideWallMs;
  try {
    const files = [join(dir, 'ctx.bin'), join(dir, 'state.bin')];
    writeFileSync(files[0], ctxBuf);
    writeFileSync(files[1], stateBuf);
    const sideStart = now();
    inputPrepareMs = sideStart - start;
    sides = await runSides(opts, files, prepared);
    sideWallMs = now() - sideStart;
  } finally {
    rmSync(dir, {recursive: true, force: true});
  }
  const checkStart = now();
  checkCells(sides);
  for (const side of sides) side.witness = certify(side, input.actions);
  const sidedRoot = rootOf(sides.map(s => s.witness));
  const sidedVerifyMs = now() - checkStart;
  let root = sidedRoot, native, merged;
  if (opts.maxBytes > 0) {
    const {report, result} = runNative(prepared, opts);
    native = report;
    const mergeStart = now();
    const matrices = sides.map(side => mergeNative(side, native.legalToSnapshot, result));
    checkCells(matrices);
    const witnesses = matrices.map(matrix => certify(matrix, input.actions));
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
  // Parallel preparation and search follow the same longest reported path.
  // sideWallMs measures the whole CLI phase, including launch and validation.
  const duration = i => sidePrepareMs[i] + sideSearchMs[i];
  const criticalSide = opts.workers === 1 ? null : (duration(0) >= duration(1) ? 0 : 1);
  const timing = {
    inputPrepareMs, sideMs, sideWallMs, sidePrepareMs, sideSearchMs, sideSearchSumMs, criticalSide, sidedVerifyMs,
    nativeMs: native?.elapsedMs ?? 0, mergeVerifyMs: merged?.verifyMs ?? 0,
    prepareMs: inputPrepareMs + (criticalSide === null ? sidePrepareMs[0] + sidePrepareMs[1] : sidePrepareMs[criticalSide])
      + (native?.stats.prepareMs ?? 0),
    searchMs: (criticalSide === null ? sideSearchSumMs : sideSearchMs[criticalSide]) + (native?.advanceSearchMs ?? 0),
    totalMs: now() - start,
  };
  const concurrency = {workers: opts.workers, threadsPerWorker: 1, threads: opts.workers};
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

await main();
