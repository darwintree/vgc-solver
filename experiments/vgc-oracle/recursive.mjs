import {difference} from '../../dist/src/analysis/certificate-math.js';
import {loadReplayCase} from '../../scripts/vgc-endgame-bench.mjs';
import {ChanceLedger} from './chance-ledger.mjs';
import {CheckpointStore, deferChildren, importW10, LedgerGraph} from './checkpoint.mjs';
import {focusOptions, isGoalRefutation} from './focus-goal.mjs';
import {createState, openSession, prepare, stepPair} from './native-state.mjs';
import {campaignTasks, challengerTask, lowerTasks, residualTargets, uncoveredColumns} from './scheduler.mjs';
import {defaults, MiB, peakRssBytes} from './worker.mjs';

export const recursiveDefaults = {
  maxDepth: 2, maxOutcomes: 8, maxWidenOutcomes: 32, exploreShare: 0.2,
  focusPairs: 2, bootstrapMs: 2500, dwellMs: 5000, sliceMs: 350,
};

export const milestones = {
  upper: [-0.02, -0.04, -0.10, -0.20, -0.30, -0.34, -0.40],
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

export function selectChild(edge, states, side, target, visits, stalled) {
  if (visits % 3 === 2 && edge.unresolvedMass > 0.01) return;
  const child = childTargets(edge, states, side, target).find(t =>
    !stalled.has(t.key) && (side === 'upper' ? t.threshold < t.upper : t.threshold > t.lower));
  // After exhausting the candidates, give the parent one probe before retrying.
  if (!child) stalled.clear();
  return child;
}

const cellId = t => t.row + ',' + t.col;

// Canonicalize once up to the campaign cap. The preview has no ledgers or
// dependency links. Smaller projections defer entire keys in native order.
function preview(graph, prepared, game, row, col, limit, previous) {
  const {partition, children} = stepPair(prepared, game, row, col, limit, previous?.childKeys);
  const edge = graph.guardEdge(new ChanceLedger({parentStateKey: game.key, row, col, ...partition}));
  return {edge, children};
}

function install(graph, prepared, plan, limit, previous) {
  const allowed = new Set(plan.edge.childKeys);
  const keys = [...plan.children.keys()].filter(key => allowed.has(key));
  const edge = deferChildren(plan.edge, new Set(keys.slice(Math.max(limit, previous?.childKeys.length ?? 0))));
  const additions = new Map();
  for (const key of edge.childKeys) {
    if (graph.states.has(key)) continue;
    const {stateBuf, identity} = plan.children.get(key);
    additions.set(key, createState(prepared, stateBuf, identity));
  }
  if (previous) return graph.refineEdge(edge, additions);
  return graph.attach(edge, additions);
}

export function decompose(graph, prepared, game, row, col, maxOutcomes) {
  const previous = graph.edges.get(game.key)?.get(row + ',' + col);
  const plan = preview(graph, prepared, game, row, col, maxOutcomes, previous);
  return install(graph, prepared, plan, maxOutcomes, previous);
}

// How much of the request remains even if every current child closes?
function shortfall(edge, states, side, target) {
  if (edge.unresolvedMass <= 1e-12) return 0;
  const endpoint = edge.weightedContribution(states, side);
  const deficit = side === 'upper' ? endpoint - target : target - endpoint;
  return deficit - edge.attainableImprovement(states, side);
}

export function runRecursive(source, settings = {}) {
  const start = performance.now();
  const options = {...defaults, ...recursiveDefaults, ...settings};
  const {side, maxDepth, maxOutcomes, focusPairs, budgetMs, batchMiB, maxNodes, sliceMs, checkpoint} = options;
  const {bootstrapMs, dwellMs, maxWidenOutcomes, exploreShare, challengerCols} = options;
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
  const activeRows = seeds.length ? seeds : root.rows;
  if (challengerCols?.some(j => !root.cols.includes(j))) throw new Error('Invalid challenger column');
  const startBound = upper ? root.certifiedUpper : root.certifiedLower;
  const pinned = options.pairs ?? [];
  for (const [i, j] of pinned) {
    if (!root.rows.includes(i) || !root.cols.includes(j)) throw new Error('Invalid focus pair');
  }
  const maxBytes = batchMiB * MiB;
  const deadline = start + budgetMs;
  let saved = start, session, owner, reason = 'budget';
  const stats = {prepareMs: performance.now() - start, nativeSearchMs: 0, peakRetainedBytes: 0,
    advances: 0, sessions: 0, childAdvances: 0, childSessions: 0, bootstraps: 0,
    widenings: 0, challengerProbes: 0, refutations: 0, capStops: 0, deepest: 0, goals: 0};
  const converged = () => difference(root.certifiedUpper, root.certifiedLower, true) <= options.tolerance;
  const nextTarget = () => targets.find(t => upper ? root.certifiedUpper > t : root.certifiedLower < t);
  const trivial = game => upper ? game.certifiedUpper >= 0.999 : game.certifiedLower <= -0.999;
  const pending = (game, target) => upper
    ? game.certifiedLower <= target && target < game.certifiedUpper
    : game.certifiedLower < target && target <= game.certifiedUpper;
  const stalled = new WeakMap();
  const plans = new WeakMap();

  function schedule(game, target, attempts) {
    return upper ? campaignTasks(game, side, target, attempts) :
      lowerTasks(game, target, attempts, game === root ? activeRows : game.rows);
  }

  function expand(game, task, previous, gap) {
    const limit = Math.max(maxOutcomes, maxWidenOutcomes);
    let plan = previous && plans.get(previous);
    if (!plan) plan = preview(graph, prepared, game, task.row, task.col, limit, previous);
    // A shared child can become an ancestor since the last preview.
    else plan.edge = graph.guardEdge(plan.edge);
    const count = previous?.childKeys.length ?? 0;
    if (previous) {
      plans.set(previous, plan);
      const recoverable = plan.edge.materializedMass - previous.materializedMass;
      // Tiny slices of a diffuse tail are better handled in the native session.
      if (recoverable <= 1e-12 || recoverable < Math.min(0.1 * previous.unresolvedMass, gap / 2)) return;
    }
    const next = previous ? Math.min(maxWidenOutcomes, Math.max(count * 2, 1)) : maxOutcomes;
    const edge = install(graph, prepared, plan, next, previous);
    if (previous) stats.widenings++;
    plans.set(edge, plan);
    return edge;
  }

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
    const slice = task?.sweep ? Math.min(sliceMs, 25) : task ? sliceMs : bootstrapMs;
    const maxSearchMs = Math.min(slice, Math.floor(until - performance.now()));
    if (maxSearchMs < 1) return;
    const focus = task ? {kind: 'pair', row: task.row, col: task.col} : {kind: 'root'};
    const opts = focusOptions({focus, threshold: task?.threshold, stage: side}, game);
    const snap = session.read({...opts, maxBytes, maxNodes, maxSearchMs});
    const {certifiedLower, certifiedUpper} = game;
    const {changed} = game.merge({...snap, key: game.key});
    graph.recompute(new Set([game.key]));
    stats.advances++;
    if (task?.challenger) stats.challengerProbes++;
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
      task = schedule(game, target, attempts).find(t =>
        !blocked.has(cellId(t)) && !cells?.has(cellId(t)));
      if (!task) break;
    }
    return progress;
  }

  function visit(game, target, depth, forceDirect = false) {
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

    const visits = Object.values(attempts).reduce((sum, n) => sum + n, 0);
    if (!depth && upper && Math.floor((visits + 1) * exploreShare) > Math.floor(visits * exploreShare)) {
      const challenger = challengerTask(game, target, attempts, challengerCols);
      if (challenger) return refine(game, target, depth, attempts, direct, {...challenger, challenger: true});
    }
    const tasks = schedule(game, target, attempts);
    const cells = graph.edges.get(game.key);
    const used = cells ? [...cells.keys()].filter(key => attempts[key]).length : 0;
    let canOpen = depth < maxDepth && used < focusPairs;
    let task = tasks[0];
    if (!task?.sweep && cells && depth < maxDepth && visits % 2) {
      task = tasks.find(t => cells.has(cellId(t))) ?? task;
    }
    if (depth && task && !task.sweep && canOpen && !cells?.has(cellId(task))) {
      task = tasks.find(t => direct[cellId(t)]) ?? task;
    }
    if (!depth && depth < maxDepth && !task?.sweep && (upper || tasks.length)) {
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
    if (forceDirect || ((task.sweep || depth) && !direct[id])) {
      return refine(game, target, depth, attempts, direct, task);
    }
    const gap = edge && shortfall(edge, states, side, task.threshold);
    if (!edge && canOpen) {
      close();
      edge = expand(game, task);
    } else if (gap > 1e-12) {
      if (edge.childKeys.length >= maxWidenOutcomes) return refine(game, target, depth, attempts, direct, task);
      const widened = expand(game, task, edge, gap);
      if (!widened) return refine(game, target, depth, attempts, direct, task);
      edge = widened;
    }
    if (edge) {
      if (!pending(game, target) || game.L[task.row][task.col] === game.U[task.row][task.col] ||
          (upper ? game.U[task.row][task.col] <= task.threshold : game.L[task.row][task.col] >= task.threshold)) {
        attempts[id] = (attempts[id] ?? 0) + 1;
        return true;
      }
      const previewed = plans.get(edge)?.edge;
      if ((depth >= 2 && edge.unresolvedMass > 0.01) ||
          (previewed && previewed.unresolvedMass > 0.9 && shortfall(edge, states, side, task.threshold) > 1e-12)) {
        return refine(game, target, depth, attempts, direct, task);
      }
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
    let idlePasses = 0;
    while (performance.now() < deadline) {
      const target = nextTarget();
      if (converged() || target === undefined || !pending(root, target)) break;
      // An expansion can satisfy a task without a probe. Repeated passes
      // with no native work must yield to a direct root-cell advance.
      const before = stats.advances;
      const forceDirect = idlePasses >= 2;
      if (visit(root, target, 0, forceDirect) === undefined) {
        if (performance.now() + 1 < deadline) reason = 'no_pending_focus';
        break;
      }
      idlePasses = stats.advances === before ? idlePasses + 1 : 0;
      if (forceDirect && idlePasses) {
        if (performance.now() + 1 <= deadline) reason = 'stalled';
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
  const totalMs = performance.now() - start;
  const gain = upper ? startBound - root.certifiedUpper : root.certifiedLower - startBound;
  const rootEdges = Array.from(graph.edges.get(root.key) ?? [], ([id, edge]) => ({
    id, children: edge.childKeys.length, materializedMass: edge.materializedMass, unresolvedMass: edge.unresolvedMass,
    lower: root.L[edge.row][edge.col], upper: root.U[edge.row][edge.col],
  }));
  return {graph, report: {...stats, side, resumed, reason, target: target ?? null,
    rootEdges, rootGainPerSec: totalMs ? gain * 1000 / totalMs : 0,
    ...(!upper && {uncoveredCols: uncoveredColumns(root, activeRows)}),
    rootTurn: replay.targetTurn, states: states.size, partitions: [...graph.edges.values()].reduce((n, m) => n + m.size, 0),
    certifiedLower: root.certifiedLower, certifiedUpper: root.certifiedUpper, converged: converged(),
    peakRssBytes: peakRssBytes(), totalMs}};
}
