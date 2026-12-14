import {difference} from '../../dist/src/analysis/certificate-math.js';
import {loadReplayCase} from '../../scripts/vgc-endgame-bench.mjs';
import {ChanceLedger} from './chance-ledger.mjs';
import {CheckpointStore, importW10, LedgerGraph} from './checkpoint.mjs';
import {focusOptions, isGoalRefutation} from './focus-goal.mjs';
import {createState, openSession, prepare, stepPair} from './native-state.mjs';
import {campaignTasks, residualTargets} from './scheduler.mjs';
import {defaults, MiB, peakRssBytes} from './worker.mjs';

export const recursiveDefaults = {
  maxDepth: 2, maxOutcomes: 8, focusPairs: 2, bootstrapMs: 2500, dwellMs: 5000, sliceMs: 350,
};

export const milestones = {
  upper: [-0.02, -0.04, -0.10, -0.20, -0.30],
  lower: [-0.98, -0.96, -0.90, -0.80, -0.70, -0.50, -0.30, -0.10, 0, 0.10, 0.30],
};

export function childTargets(edge, states, side, target) {
  const {bounds, weights} = edge.children(states);
  const endpoint = bounds[side === 'upper' ? 1 : 0];
  return residualTargets(side, target, endpoint, Array.from(weights, ([key, weight]) => {
    const child = states.get(key);
    return {key, weight, lower: child.certifiedLower, upper: child.certifiedUpper};
  })).sort((a, b) => b.capacity - a.capacity || b.weight - a.weight);
}

// Include unmaterialized paths and conditional reserves. This estimate is
// only used for scheduling. ChanceLedger computes the certified interval.
function unresolvedMass({remainingMass, outcomes}) {
  let mass = remainingMass;
  for (const o of outcomes) {
    if (Object.hasOwn(o, 'unresolved') || o.probability < 2 ** -1022) mass += o.probability;
    else if (Object.hasOwn(o, 'forced')) mass += o.probability * unresolvedMass(o.forced);
  }
  return mass;
}

export function selectChild(edge, states, side, target, visits, stalled) {
  if (visits % 3 === 2 && unresolvedMass(edge.partition) > 0.01) return;
  const child = childTargets(edge, states, side, target).find(t =>
    !stalled.has(t.key) && (side === 'upper' ? t.threshold < t.upper : t.threshold > t.lower));
  // After exhausting the candidates, give the parent one probe before retrying.
  if (!child) stalled.clear();
  return child;
}

const cellId = t => t.row + ',' + t.col;

export function decompose(graph, prepared, game, row, col, maxOutcomes) {
  const {partition, children} = stepPair(prepared, game, row, col, maxOutcomes);
  const edge = new ChanceLedger({parentStateKey: game.key, row, col, ...partition});
  for (const [key, {stateBuf, identity}] of children) {
    if (!graph.states.has(key)) graph.states.set(key, createState(prepared, stateBuf, identity));
  }
  const attached = graph.attach(edge);
  graph.recompute(new Set([game.key, ...attached.childKeys]));
  return attached;
}

export function runRecursive(source, settings = {}) {
  const start = performance.now();
  const options = {...defaults, ...recursiveDefaults, ...settings};
  const {side, maxDepth, maxOutcomes, focusPairs, budgetMs, batchMiB, maxNodes, sliceMs, checkpoint} = options;
  const {bootstrapMs, dwellMs} = options;
  const upper = side === 'upper';
  if (!upper && side !== 'lower') throw new Error('Expected upper or lower campaign');
  const targets = settings.targets ?? milestones[side];
  const replay = typeof source === 'string' ? loadReplayCase(source) : source;
  const prepared = prepare(replay);
  const store = checkpoint && new CheckpointStore(checkpoint);
  const resumed = !!store?.exists();
  const imported = options.importW10 && importW10(options.importW10, prepared);
  const graph = resumed ? store.load(prepared) : new LedgerGraph(imported || createState(prepared));
  const {root, states} = graph;
  if (resumed && imported) {
    root.merge(imported);
    graph.recompute(new Set([root.key]));
  }
  const seeds = Array.isArray(options.supportRows) ? options.supportRows : [];
  if (seeds.some(i => !root.rows.includes(i))) throw new Error('Invalid support row');
  const pinned = options.pairs ?? [];
  for (const [i, j] of pinned) {
    if (!root.rows.includes(i) || !root.cols.includes(j)) throw new Error('Invalid focus pair');
  }
  const maxBytes = batchMiB * MiB;
  const deadline = start + budgetMs;
  let saved = start, session, owner, reason = 'budget';
  const stats = {prepareMs: performance.now() - start, nativeSearchMs: 0, peakRetainedBytes: 0,
    advances: 0, sessions: 0, childAdvances: 0, childSessions: 0, bootstraps: 0,
    refutations: 0, capStops: 0, deepest: 0, goals: 0};
  const converged = () => difference(root.certifiedUpper, root.certifiedLower, true) <= options.tolerance;
  const nextTarget = () => targets.find(t => upper ? root.certifiedUpper > t : root.certifiedLower < t);
  const trivial = game => upper ? game.certifiedUpper >= 0.999 : game.certifiedLower <= -0.999;
  const pending = (game, target) => upper
    ? game.certifiedLower <= target && target < game.certifiedUpper
    : game.certifiedLower < target && target <= game.certifiedUpper;
  const stalled = new WeakMap();

  function saveIfDue() {
    const now = performance.now();
    if (store && now - saved >= 10_000 && now + 1 <= deadline) {
      store.save(graph);
      saved = performance.now();
    }
  }

  function close() {
    session?.close();
    session = owner = undefined;
  }

  function advance(game, task, until) {
    if (owner !== game) {
      close();
      const before = performance.now();
      session = openSession(prepared.ctxBuf, game.stateBuf, options);
      owner = game;
      stats.sessions++;
      if (game !== root) stats.childSessions++;
      stats.prepareMs += performance.now() - before;
    }
    const maxSearchMs = Math.min(task ? sliceMs : bootstrapMs, Math.floor(until - performance.now()));
    if (maxSearchMs < 1) return;
    const focus = task ? {kind: 'pair', row: task.row, col: task.col} : {kind: 'root'};
    const opts = focusOptions({focus, threshold: task?.threshold, stage: side}, game);
    const snap = session.read({...opts, maxBytes, maxNodes, maxSearchMs});
    const {certifiedLower, certifiedUpper} = game;
    const {changed} = game.merge({...snap, key: game.key});
    graph.recompute(new Set([game.key]));
    stats.advances++;
    if (game !== root) stats.childAdvances++;
    if (!task) stats.bootstraps++;
    stats.nativeSearchMs += snap.advanceSearchMs;
    stats.peakRetainedBytes = Math.max(stats.peakRetainedBytes, snap.retainedBytes);
    if (opts.focusGoal) stats.goals++;
    const refuted = isGoalRefutation({...snap, payoffMatrixLower: snap.L, payoffMatrixUpper: snap.U},
      opts.focusGoal, focus);
    if (refuted) stats.refutations++;
    const capped = snap.retainedBytes >= maxBytes || ['memory_limit', 'max_nodes'].includes(snap.stopReason);
    if (capped) {
      stats.capStops++;
      close();
    }
    return {capped, stalled: snap.stopReason === 'stalled' && !refuted,
      progress: !!changed || game.certifiedLower > certifiedLower || game.certifiedUpper < certifiedUpper};
  }

  // A child gets one uninterrupted epoch. Choose deeper partitions only
  // between epochs, after a direct probe of that particular bottleneck.
  function refine(game, target, depth, attempts, direct, task) {
    const until = depth ? Math.min(deadline, performance.now() + dwellMs) : deadline;
    const milestone = nextTarget();
    const blocked = new Set();
    let progress = false, reopened = false;
    while (performance.now() + 1 <= until) {
      const result = advance(game, task, until);
      if (!result) break;
      if (task) {
        const id = cellId(task);
        attempts[id] = (attempts[id] ?? 0) + 1;
        direct[id] = true;
        if (result.stalled) blocked.add(id);
      }
      progress ||= result.progress;
      saveIfDue();
      if (!depth || !pending(game, target) || converged() || !pending(root, milestone)) break;
      if (result.capped) {
        if (reopened || !result.progress) break;
        reopened = true;
      }
      if (performance.now() + 1 > until) break;
      const cells = depth < maxDepth ? graph.edges.get(game.key) : undefined;
      task = campaignTasks(game, side, target, attempts).find(t =>
        !blocked.has(cellId(t)) && !cells?.has(cellId(t)));
      if (!task) break;
    }
    return progress;
  }

  function visit(game, target, depth) {
    if (performance.now() + 1 > deadline) return;
    stats.deepest = Math.max(stats.deepest, depth);
    if (!graph.attempts.has(game.key)) graph.attempts.set(game.key, {upper: {}, lower: {}});
    const history = graph.attempts.get(game.key);
    const attempts = history[side];
    // Visits to an edge (including those in a resumed checkpoint) need
    // not have issued a direct native call. Keep the two facts separate.
    history.direct ??= {upper: {}, lower: {}};
    const direct = history.direct[side];
    if (depth && trivial(game)) return refine(game, target, depth, attempts, direct, null);

    const tasks = campaignTasks(game, side, target, attempts, depth === 0 && !upper ? seeds : []);
    const cells = graph.edges.get(game.key);
    const used = cells ? [...cells.keys()].filter(key => attempts[key]).length : 0;
    let canOpen = depth < maxDepth && used < focusPairs;
    let task = tasks[0];
    const visits = Object.values(attempts).reduce((sum, n) => sum + n, 0);
    if (cells && depth < maxDepth && visits % 2) {
      task = tasks.find(t => cells.has(cellId(t))) ?? task;
    }
    if (depth && task && canOpen && !cells?.has(cellId(task))) {
      task = tasks.find(t => direct[cellId(t)]) ?? task;
    }
    if (!depth && depth < maxDepth) {
      for (const [row, col] of pinned) {
        if (cells?.has(row + ',' + col) || game.L[row][col] === game.U[row][col]) continue;
        // A resumed root may already have spent its automatic partition budget.
        canOpen = true;
        task = tasks.find(t => t.row === row && t.col === col) ?? {row, col, threshold: target};
        break;
      }
    }
    if (!task) return;
    const id = cellId(task);
    let edge = depth < maxDepth && cells?.get(id);
    if (!edge && canOpen && (!depth || direct[id])) {
      close();
      edge = decompose(graph, prepared, game, task.row, task.col, maxOutcomes);
      if (!pending(game, target) || game.L[task.row][task.col] === game.U[task.row][task.col] ||
          (upper ? game.U[task.row][task.col] <= task.threshold : game.L[task.row][task.col] >= task.threshold)) {
        attempts[id] = (attempts[id] ?? 0) + 1;
        return true;
      }
    }
    if (edge) {
      if (!stalled.has(edge)) stalled.set(edge, new Set());
      const skipped = stalled.get(edge);
      const count = attempts[id] ?? 0;
      const child = selectChild(edge, states, side, task.threshold, count, skipped);
      if (child) {
        attempts[id] = count + 1;
        const progress = visit(states.get(child.key), child.threshold, depth + 1);
        if (!progress) skipped.add(child.key);
        return !!progress;
      }
    }
    return refine(game, target, depth, attempts, direct, task);
  }

  try {
    while (performance.now() < deadline) {
      const target = nextTarget();
      if (converged() || target === undefined || !pending(root, target)) break;
      if (visit(root, target, 0) === undefined) {
        if (performance.now() + 1 < deadline) reason = 'no_pending_focus';
        break;
      }
      saveIfDue();
    }
  } finally {
    close();
  }
  store?.save(graph);
  const target = nextTarget();
  if (converged()) reason = 'converged';
  else if (target === undefined) reason = 'milestones';
  else if (!pending(root, target)) reason = 'refuted';
  return {graph, report: {...stats, side, resumed, reason, target: target ?? null,
    rootTurn: replay.targetTurn, states: states.size, partitions: [...graph.edges.values()].reduce((n, m) => n + m.size, 0),
    certifiedLower: root.certifiedLower, certifiedUpper: root.certifiedUpper, converged: converged(),
    peakRssBytes: peakRssBytes(), totalMs: performance.now() - start}};
}
