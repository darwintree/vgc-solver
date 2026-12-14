import {fork} from 'node:child_process';
import {createHash} from 'node:crypto';
import {once} from 'node:events';
import {pathToFileURL} from 'node:url';
import {performance} from 'node:perf_hooks';
import {createNativeSession} from '../../dist/src/native/session.js';
import {prepareNativeBattle} from '../../dist/src/native/solve-battle.js';
import {encodePersistentState} from '../../dist/src/native/codec.js';
import {difference, verifyWeights} from '../../dist/src/analysis/certificate-math.js';
import {loadReplayCase} from '../../scripts/vgc-endgame-bench.mjs';
import {focusOptions, isGoalRefutation} from './focus-goal.mjs';
import {RootLedger} from './ledger.mjs';
import {Scheduler, defaultTargets} from './scheduler.mjs';

export const MiB = 1024 ** 2;
export const defaults = {
  mode: 'adaptive', threads: 1, tolerance: 0.04, maxNodes: 1_000_000,
  batchMiB: 256, supportCols: 4, supportRows: 2, sliceMs: 50,
  budgetMs: 3000, checkpoints: [1000, 3000, 10000, 30000],
  targets: defaultTargets, side: 'upper', lowerShare: 0.2, enablePrior: true, isolateBatches: false,
};

const now = () => performance.now();
// Node/libuv reports maxRSS in KiB on Darwin too. memoryUsage.rss() is bytes.
export function peakRssBytes() {
  return Math.max(process.resourceUsage().maxRSS * 1024, process.memoryUsage.rss());
}

function localBatch(source, options) {
  const {battle} = typeof source === 'string' ? loadReplayCase(source) : source;
  const {ctx, state, ctxBuf} = prepareNativeBattle(battle);
  const fingerprint = createHash('sha256').update(ctxBuf).update(encodePersistentState(ctx, state)).digest('hex');
  const session = createNativeSession(battle, options);
  return {
    read(limits) {
      const {p1Strategy, p2Strategy, payoffMatrixLower, payoffMatrixUpper, stopReason, stats, focusSatisfied} =
        limits ? session.advance(limits) : session.snapshot();
      return {
        fingerprint, p1Strategy, p2Strategy, payoffMatrixLower, payoffMatrixUpper,
        stopReason, focusSatisfied, retainedBytes: stats.retainedBytes,
        searchMs: stats.advanceSearchMs, rss: peakRssBytes(),
      };
    },
    close() {
      session.close();
      return peakRssBytes();
    },
  };
}

// The parent keeps the ledger and makes all scheduling decisions, even for
// isolated runs. Exactly one request is outstanding at a time.
function serveBatch() {
  let batch;
  process.on('message', ({op, source, options, limits}) => {
    try {
      if (op === 'open') {
        batch = localBatch(source, options);
        process.send({ok: true});
      } else if (op === 'read') {
        process.send({value: batch.read(limits)});
      } else {
        process.send({value: batch.close()});
        process.disconnect();
      }
    } catch (error) {
      batch?.close();
      process.send({error: error.stack});
      process.disconnect();
    }
  });
}

async function isolatedBatch(source, options) {
  if (typeof source !== 'string') throw new Error('Isolation requires a replay ID');
  const child = fork(new URL(import.meta.url), [], {serialization: 'advanced', execArgv: []});
  const exited = once(child, 'exit');
  async function request(message) {
    const controller = new AbortController();
    const {signal} = controller;
    const reply = once(child, 'message', {signal});
    const exit = once(child, 'exit', {signal});
    child.send(message);
    const [response] = await Promise.race([reply, exit]).finally(() => controller.abort());
    if (!response || typeof response !== 'object') throw new Error(`Batch exited during ${message.op}`);
    if (response.error) throw new Error(response.error);
    return response.value;
  }
  try {
    await request({op: 'open', source, options});
  } catch (error) {
    child.kill();
    await exited;
    throw error;
  }
  return {
    read: limits => request({op: 'read', limits}),
    async close() {
      const rss = child.connected ? await request({op: 'close'}) : 0;
      const [code, signal] = await exited;
      if (code !== 0) throw new Error(`Batch failed (${signal ?? code})`);
      return rss;
    },
  };
}

if (process.send && import.meta.url === pathToFileURL(process.argv[1]).href) serveBatch();

export async function runCase(source, settings = {}, onCheckpoint = () => {}) {
  const options = {...defaults, ...settings};
  const {mode, tolerance, maxNodes, batchMiB, budgetMs, isolateBatches} = options;
  const maxBytes = Math.floor(batchMiB * MiB);
  const metrics = {
    prepareMs: 0, nativeSearchMs: 0, snapshotMs: 0, teardownMs: 0,
    peakBatchRssBytes: 0, peakRetainedBytes: 0, sessionsCreated: 0, sessionsRetired: 0,
    pairAttempts: 0, repeatedAttempts: 0, snapshots: 0, advances: 0, capStops: 0, rowCutoffs: 0,
  };
  const start = now();
  const wall = () => now() - start;
  const due = options.checkpoints.filter(ms => ms < budgetMs).sort((a, b) => a - b);
  const checkpoints = [];
  let game, scheduler, batch, lastFull = -Infinity, stalls = 0, reason;
  const converged = () => difference(game.certifiedUpper, game.certifiedLower, true) <= tolerance;

  async function read(limits) {
    const before = now();
    const snapshot = await batch.read(limits);
    metrics.nativeSearchMs += snapshot.searchMs;
    metrics.peakBatchRssBytes = Math.max(metrics.peakBatchRssBytes, snapshot.rss);
    metrics.peakRetainedBytes = Math.max(metrics.peakRetainedBytes, snapshot.retainedBytes);
    metrics.snapshots++;
    if (!game) {
      game = new RootLedger(snapshot);
      scheduler = new Scheduler(game, options);
    }
    const merge = game.merge(snapshot);
    // advance includes encoding, IPC (when isolated), decoding and merge.
    metrics.snapshotMs += Math.max(0, now() - before - snapshot.searchMs);
    game.verify({x: snapshot.p1Strategy.map(s => s.probability), y: snapshot.p2Strategy.map(s => s.probability)});
    return {snapshot, merge};
  }

  async function retire() {
    if (!batch) return;
    const before = now();
    const closing = batch;
    batch = null;
    metrics.peakBatchRssBytes = Math.max(metrics.peakBatchRssBytes, await closing.close());
    metrics.teardownMs += now() - before;
    metrics.sessionsRetired++;
  }

  async function advance(task, limit) {
    const {focus, y, target, threshold} = task;
    const opts = focusOptions(task, game, tolerance);
    const mix = y && verifyWeights(y, game.cols.length);
    const reductions = game.cols.map(() => 0);
    let changed = 0, elapsed = 0, snapshot;
    const end = wall() + limit;
    let left = limit;
    // Escalate the allocation per attempt, but poll a weighted row at the
    // base cadence. Incidental improvements can satisfy it before T_ij.
    do {
      const result = await read({
        maxNodes, maxBytes, ...opts,
        maxSearchMs: mix ? Math.min(left, options.sliceMs) : left,
      });
      snapshot = result.snapshot;
      metrics.advances++;
      elapsed += snapshot.searchMs;
      changed += result.merge.changed;
      for (const j of game.cols) reductions[j] += result.merge.reductions[j];
      if (!mix) break;
      const row = game.U[focus.row];
      if (mix.expectation(row, true) <= target) {
        metrics.rowCutoffs++;
        break;
      }
      if (threshold !== null && row[focus.col] <= threshold) break;
      if (snapshot.focusSatisfied || snapshot.retainedBytes >= maxBytes || converged() ||
          ['memory_limit', 'max_nodes', 'stalled'].includes(snapshot.stopReason)) break;
      left = Math.floor(end - wall());
    } while (left > 0);
    if (focus.kind === 'pair') {
      metrics.pairAttempts++;
      if (scheduler.attempts[focus.row][focus.col]) metrics.repeatedAttempts++;
    }
    scheduler.observe(task, {reductions}, elapsed);
    snapshot.refuted = isGoalRefutation(snapshot, opts.focusGoal, focus);
    stalls = changed || snapshot.refuted ? 0 : stalls + 1;
    return snapshot;
  }

  function checkpoint(final) {
    game.solveFull();
    const diagnostic = scheduler.diagnose();
    const {pureUpper, anomalies} = game.audit();
    const {certifiedLower, certifiedUpper} = game;
    const support = diagnostic.columns.filter(j => diagnostic.y[j] > 0)
      .sort((a, b) => diagnostic.y[b] - diagnostic.y[a])
      .map(j => ({j, label: game.p2Labels[j], weight: diagnostic.y[j]}));
    const peakParentRssBytes = peakRssBytes();
    const wallMs = wall();
    const orchestrationMs = wallMs - metrics.prepareMs - metrics.nativeSearchMs -
      metrics.snapshotMs - game.lpMs - metrics.teardownMs;
    const result = {
      ...metrics, wallMs, orchestrationMs, lpMs: game.lpMs, lowerSearchMs: scheduler.lowerMs,
      overheadPct: 100 * (1 - metrics.nativeSearchMs / wallMs),
      peakParentRssBytes, peakRssBytes: Math.max(peakParentRssBytes, metrics.peakBatchRssBytes),
      peakRetainedExcessBytes: Math.max(0, metrics.peakRetainedBytes - maxBytes),
      uniqueCellsImproved: game.improved.size, certifiedLower, certifiedUpper,
      widthWRPct: difference(certifiedUpper, certifiedLower, true) * 50,
      converged: converged(), pureUpper, support, target: scheduler.target,
      escapingRows: diagnostic.rows.filter(r => r.deficit > 0).map(r => r.i),
      restricted: {
        columns: diagnostic.columns, a: diagnostic.a, b: diagnostic.b, status: diagnostic.status,
        escapingX: diagnostic.status === 'infeasible' ? diagnostic.x : null,
      },
      anomalies, final,
    };
    checkpoints.push(result);
    onCheckpoint(result);
    lastFull = wallMs;
    while (due[0] <= wallMs) due.shift();
  }

  try {
    while (wall() < budgetMs || !game) {
      if (game && converged()) break;
      if (!batch) {
        if (game && wall() + metrics.prepareMs / metrics.sessionsCreated >= budgetMs) break;
        const before = now();
        batch = isolateBatches ? await isolatedBatch(source, options) : localBatch(source, options);
        metrics.prepareMs += now() - before;
        metrics.sessionsCreated++;
        stalls = 0;
        const {snapshot} = await read();
        if (snapshot.retainedBytes >= maxBytes) {
          reason = 'initial_memory_limit';
          break;
        }
      }
      if (wall() >= due[0]) checkpoint(false);
      if (wall() - lastFull >= 250) {
        game.solveFull();
        lastFull = wall();
      }
      if (converged() || wall() >= budgetMs) break;
      const task = scheduler.next();
      if (!task) {
        reason = 'no_pending_focus';
        break;
      }
      const remaining = Math.floor(budgetMs - wall());
      if (remaining < 1 || converged()) break;
      const maxSearchMs = Math.min(remaining, task.ms, Math.max(1, Math.ceil((due[0] ?? budgetMs) - wall())));
      const snapshot = await advance(task, maxSearchMs);
      const capped = snapshot.retainedBytes >= maxBytes || ['memory_limit', 'max_nodes'].includes(snapshot.stopReason);
      if (capped) metrics.capStops++;
      const stalled = snapshot.stopReason === 'stalled' && !snapshot.refuted;
      if (mode === 'baseline') {
        if (capped || stalled || snapshot.focusSatisfied) {
          reason = snapshot.stopReason ?? 'root_satisfied';
          break;
        }
      } else if (mode === 'fresh-cell' || capped || stalled || stalls >= 4) {
        await retire();
      }
    }
  } finally {
    await retire();
  }
  checkpoint(true);
  return {
    fingerprint: game.fingerprint, p1Labels: game.p1Labels, p2Labels: game.p2Labels,
    payoffMatrixLower: game.L, payoffMatrixUpper: game.U,
    x: game.x, y: game.y, checkpoints, reason: converged() ? 'converged' : reason ?? 'budget',
  };
}
