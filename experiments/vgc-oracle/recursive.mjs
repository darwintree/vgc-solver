import {difference} from '../../dist/src/analysis/certificate-math.js';
import {loadReplayCase} from '../../scripts/vgc-endgame-bench.mjs';
import {ChanceLedger} from './chance-ledger.mjs';
import {CheckpointStore, deferChildren, importW10, LedgerGraph} from './checkpoint.mjs';
import {focusOptions, isGoalRefutation} from './focus-goal.mjs';
import {createState, openSession, prepare, stepPair} from './native-state.mjs';
import {
  campaignTasks, challengerTask, chooseChild, lowerTasks, rankUpperRoot, residualTargets, uncoveredColumns,
} from './scheduler.mjs';
import {defaults, MiB, peakRssBytes} from './worker.mjs';

export const recursiveDefaults = {
  maxDepth: 2, maxOutcomes: 8, maxWidenOutcomes: 32, maxRawLeaves: 1024,
  upperHints: true, lowerDiversification: true, exploreShare: 0.2,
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

export function selectChild(edge, states, side, target, visits, history, allowParent = true) {
  const candidates = childTargets(edge, states, side, target).filter(t =>
    !history.unavailable.has(t.key) && (side === 'upper' ? t.threshold < t.upper : t.threshold > t.lower));
  // Yield once after an ineffective round. Keep the effort penalties and
  // the fairness clock across parent probes and partition replacements.
  if (allowParent && ((visits % 3 === 2 && edge.unresolvedMass > 0.01) ||
      candidates.every(t => history.ineffective.has(t.key)))) {
    history.unavailable.clear();
    history.ineffective.clear();
    return;
  }
  return chooseChild(candidates, history.records, history.epoch + 1);
}

function recordAdvance(stats, incoming, task, snap, {refuted, before, after, ...changes}) {
  const {depth} = incoming;
  const level = stats.funnel[depth] ??= {};
  const bucket = level[task ? 'pair' : 'root'] ??= {
    attempts: 0, nativeSearchMs: 0, satisfied: 0, refuted: 0, timedOut: 0, memoryLimited: 0, nodeLimited: 0,
    stalled: 0, matrixChanged: 0, requestedEndpointImproved: 0, parentEndpointImproved: 0, rootEndpointImproved: 0,
  };
  bucket.attempts++;
  bucket.nativeSearchMs += snap.advanceSearchMs;
  for (const [field, changed] of Object.entries(changes)) if (changed) bucket[field]++;
  if (refuted) {
    stats.refutations++;
    bucket.refuted++;
    if (stats.refutationSamples.length < 20) stats.refutationSamples.push({
      depth, pair: [task.row, task.col], threshold: task.threshold, before, after,
      parentThreshold: incoming.target, weight: task.weight ?? null, probability: incoming.probability ?? 1,
      capacity: task.capacity ?? before[1] - before[0], elapsedMs: snap.advanceSearchMs,
    });
  } else if (snap.focusSatisfied) bucket.satisfied++;
  else if (snap.stopReason === 'time') bucket.timedOut++;
  else if (snap.stopReason === 'memory_limit') bucket.memoryLimited++;
  else if (snap.stopReason === 'max_nodes') bucket.nodeLimited++;
  else if (snap.stopReason === 'stalled') bucket.stalled++;
}

const cellId = t => t.row + ',' + t.col;

// Canonicalize once up to the campaign cap. The preview has no ledgers or
// dependency links. Smaller projections defer entire keys in native order.
function preview(graph, prepared, game, row, col, limit, previous, maxRawLeaves) {
  const result = stepPair(prepared, game, row, col, limit, previous?.childKeys, maxRawLeaves);
  if (!result) return;
  const {partition, children} = result;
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

export function runRecursive(source, settings = {}, createSession = openSession) {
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
  const pins = new Set(pinned.map(pair => pair.join(',')));
  const maxBytes = batchMiB * MiB;
  const deadline = start + budgetMs;
  let saved = start, session, owner, reason = 'budget';
  const stats = {prepareMs: performance.now() - start, nativeSearchMs: 0, peakRetainedBytes: 0,
    advances: 0, sessions: 0, childAdvances: 0, childSessions: 0, bootstraps: 0,
    upperHintCalls: 0, upperHintMs: 0, lowerDiversificationCalls: 0, lowerDiversificationMs: 0,
    funnel: {}, refutationSamples: [],
    openings: 0, fanoutSkips: 0, alternativeProbes: 0,
    widenings: 0, challengerProbes: 0, refutations: 0, capStops: 0, deepest: 0, goals: 0};
  const converged = () => difference(root.certifiedUpper, root.certifiedLower, true) <= options.tolerance;
  const nextTarget = () => targets.find(t => upper ? root.certifiedUpper > t : root.certifiedLower < t);
  const trivial = game => upper ? game.certifiedUpper >= 0.999 : game.certifiedLower <= -0.999;
  const pending = (game, target) => upper
    ? game.certifiedLower <= target && target < game.certifiedUpper
    : game.certifiedLower < target && target <= game.certifiedUpper;
  const endpoint = game => upper ? game.certifiedUpper : game.certifiedLower;
  const gainSince = (game, before) => Math.max(0, upper ? before - game.certifiedUpper : game.certifiedLower - before);
  const plans = new WeakMap();
  // A hard stop rules out only another direct call on the same evidence.
  // Partitions and their descendants remain separate scheduling choices.
  const blocked = new Map();
  // A campaign has one side. State lifecycle is shared across incoming
  // edges, but service and progress belong to a particular parent cell.
  const campaign = new Map();
  const initialVisits = {...graph.attempts.get(root.key)?.[side]};
  function bootstrapped(game) {
    if (!trivial(game)) return true;
    const saved = graph.attempts.get(game.key);
    return saved?.bootstrapped?.[side] === true ||
      Object.values(saved?.[side] ?? {}).some(n => n > 0) ||
      Object.values(saved?.direct?.[side] ?? {}).some(Boolean);
  }

  function local(game) {
    if (!campaign.has(game.key)) {
      campaign.set(game.key, {
        bootstrapped: bootstrapped(game),
        opened: 0, deferred: new Set(), cells: new Map(), turn: 0, lastAlternative: false,
      });
    }
    return campaign.get(game.key);
  }

  function siblings(edge) {
    const {cells} = local(states.get(edge.parentStateKey));
    const id = cellId(edge);
    if (!cells.has(id)) cells.set(id, {
      epoch: 0, records: new Map(), ineffective: new Set(), unavailable: new Set(),
    });
    const history = cells.get(id);
    for (const key of edge.childKeys) {
      const child = states.get(key);
      const lifecycle = local(child);
      if (!history.records.has(key)) history.records.set(key, {
        completedEpochs: 0, nativeSearchMs: 0, requestedImprovement: 0,
        consecutiveIneffective: 0, lastSelectedEpoch: 0,
        get bootstrapped() { return lifecycle.bootstrapped || !trivial(child); },
      });
    }
    return history;
  }

  function unexploredMass(task) {
    const edge = graph.edges.get(root.key)?.get(cellId(task));
    if (!edge || !maxDepth) return 0;
    let mass = 0;
    for (const [key, weight] of edge.children(states).weights) {
      const child = states.get(key);
      if (child.certifiedLower < child.certifiedUpper && !bootstrapped(child)) mass += weight;
    }
    // A blocked widening may leave fresh mass unreachable for this goal.
    // Decay its bonus with local visits even when no child can be served.
    const id = cellId(task);
    const visits = graph.attempts.get(root.key)[side][id] ?? 0;
    return mass / (1 + visits - (initialVisits[id] ?? 0));
  }

  function schedule(game, target, attempts, eligible) {
    if (upper) {
      const tasks = campaignTasks(game, side, target, attempts, [], eligible);
      if (game !== root || !options.upperHints || tasks.length < 2) return tasks;
      const before = performance.now();
      const ranked = rankUpperRoot(game, tasks, unexploredMass);
      stats.upperHintCalls++;
      stats.upperHintMs += performance.now() - before;
      return ranked;
    }
    const policy = campaign.get(game.key);
    return lowerTasks(game, target, attempts, game === root ? activeRows : game.rows, {
      turn: policy.turn + 1, lastAlternative: policy.lastAlternative, eligible,
      lowerDiversification: options.lowerDiversification,
      onRanking(ms) {
        stats.lowerDiversificationCalls++;
        stats.lowerDiversificationMs += ms;
      },
      complexity(row, col) {
        const id = row + ',' + col;
        if (policy.deferred.has(id)) return options.maxRawLeaves + 1;
        const edge = graph.edges.get(game.key)?.get(id);
        return edge ? Math.max(1, edge.childKeys.length) / Math.max(0.01, 1 - edge.unresolvedMass) : 2;
      },
    });
  }

  function commitTurn(game, task) {
    if (upper || !task || task.sweep) return;
    const policy = local(game);
    policy.turn++;
    policy.lastAlternative = !!task.alternative;
  }

  function expand(game, task, previous, gap) {
    const policy = local(game), id = cellId(task);
    if (policy.deferred.has(id) || performance.now() + 1 > deadline) return;
    const limit = Math.max(maxOutcomes, maxWidenOutcomes);
    let plan = previous && plans.get(previous);
    if (!plan) {
      const rawLimit = game === root && pins.has(id) ? Infinity : options.maxRawLeaves;
      plan = preview(graph, prepared, game, task.row, task.col, limit, previous, rawLimit);
      if (!plan) {
        policy.deferred.add(id);
        stats.fanoutSkips++;
        return;
      }
    } else {
      // A shared child can become an ancestor since the last preview.
      plan.edge = graph.guardEdge(plan.edge);
    }
    if (performance.now() + 1 > deadline) return;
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
    else {
      policy.opened++;
      stats.openings++;
    }
    blocked.clear();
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

  function advance(game, task, until, incoming) {
    if (owner !== game) {
      close();
      const before = performance.now();
      session = createSession(prepared.ctxBuf, game.stateBuf, options);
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
    const {parent} = incoming;
    const interval = () => task && [game.L[task.row][task.col], game.U[task.row][task.col]];
    const before = interval(), requestedBefore = endpoint(game), rootBefore = endpoint(root);
    const parentBefore = parent && endpoint(parent);
    const snap = session.read({...opts, maxBytes, maxNodes, maxSearchMs});
    const {key, fingerprint} = snap;
    if ((key !== undefined || createSession !== openSession) && key !== game.key) {
      throw new Error('Canonical state mismatch in session snapshot');
    }
    if (fingerprint !== undefined && fingerprint !== game.fingerprint) {
      throw new Error('State/context fingerprint mismatch in session snapshot');
    }
    // The built-in session is bound to the exact buffers passed above.
    const {changed} = game.merge(key === undefined ? {...snap, key: game.key} : snap);
    graph.recompute(new Set([game.key]));
    stats.advances++;
    if (task?.challenger) stats.challengerProbes++;
    if (game !== root) stats.childAdvances++;
    if (task?.alternative) stats.alternativeProbes++;
    if (!task) {
      local(game).bootstrapped = true;
      const history = graph.attempts.get(game.key);
      history.bootstrapped ??= {upper: false, lower: false};
      history.bootstrapped[side] = true;
      stats.bootstraps++;
    }
    stats.nativeSearchMs += snap.advanceSearchMs;
    stats.peakRetainedBytes = Math.max(stats.peakRetainedBytes, snap.retainedBytes);
    if (opts.focusGoal) stats.goals++;
    const refuted = isGoalRefutation({...snap, payoffMatrixLower: snap.L, payoffMatrixUpper: snap.U},
      opts.focusGoal, focus);
    const progress = gainSince(game, requestedBefore) > 0;
    recordAdvance(stats, incoming, task, snap, {
      refuted, before, after: interval(), matrixChanged: changed > 0, requestedEndpointImproved: progress,
      parentEndpointImproved: parent && gainSince(parent, parentBefore) > 0,
      rootEndpointImproved: gainSince(root, rootBefore) > 0,
    });
    const capped = snap.retainedBytes >= maxBytes || ['memory_limit', 'max_nodes'].includes(snap.stopReason);
    if (capped) {
      stats.capStops++;
      close();
    }
    if (changed || progress) blocked.clear();
    else if (task && !refuted && (snap.stopReason === 'stalled' || (capped && snap.stopReason !== 'time'))) {
      if (!blocked.has(game)) blocked.set(game, new Set());
      blocked.get(game).add(cellId(task));
    }
    return {capped, progress};
  }

  // A child gets one uninterrupted epoch. Choose deeper partitions only
  // between epochs, after a direct probe of that particular bottleneck.
  function refine(game, incoming, attempts, direct, task) {
    const {target, depth} = incoming;
    const until = depth ? Math.min(deadline, performance.now() + dwellMs) : deadline;
    const milestone = nextTarget();
    let progress = false, reopened = false;
    while (performance.now() + 1 <= until) {
      const result = advance(game, task, until, incoming);
      if (!result) break;
      if (task) {
        const id = cellId(task);
        attempts[id] = (attempts[id] ?? 0) + 1;
        direct[id] = true;
        commitTurn(game, task);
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
      const tasks = schedule(game, target, attempts, t =>
        cells?.has(cellId(t)) || !blocked.get(game)?.has(cellId(t)));
      // A covered alternative may need a whole child epoch. Leave its
      // turn intact so visit() can follow the partition on re-entry.
      if (tasks[0]?.alternative && cells?.has(cellId(tasks[0]))) break;
      task = tasks.find(t => !cells?.has(cellId(t)));
      if (!task) break;
    }
    return progress;
  }

  function descend(game, child, depth, history) {
    const successor = states.get(child.key);
    const before = endpoint(successor);
    const {advances, nativeSearchMs} = stats;
    visit(successor, {parent: game, target: child.threshold, depth: depth + 1, probability: child.weight});
    const improvement = gainSince(successor, before);
    const record = history.records.get(child.key);
    if (stats.advances === advances) {
      // A path with no available work must yield without spending a turn.
      if (!improvement) history.unavailable.add(child.key);
      return improvement ? true : undefined;
    }
    history.unavailable.clear();
    record.completedEpochs++;
    record.lastSelectedEpoch = ++history.epoch;
    record.nativeSearchMs += stats.nativeSearchMs - nativeSearchMs;
    record.requestedImprovement += improvement;
    record.consecutiveIneffective = improvement ? 0 : record.consecutiveIneffective + 1;
    if (improvement) history.ineffective.delete(child.key);
    else history.ineffective.add(child.key);
    return improvement > 0;
  }

  function followPartition(game, incoming, task, edge, count, allowParent) {
    const {depth, target} = incoming;
    if (!pending(game, target) || game.L[task.row][task.col] === game.U[task.row][task.col] ||
        (upper ? game.U[task.row][task.col] <= task.threshold : game.L[task.row][task.col] >= task.threshold)) {
      return true;
    }
    const previewed = plans.get(edge)?.edge;
    if ((depth >= 2 && edge.unresolvedMass > 0.01) ||
        (previewed && previewed.unresolvedMass > 0.9 && shortfall(edge, states, side, task.threshold) > 1e-12)) {
      return;
    }
    const service = siblings(edge);
    while (performance.now() + 1 <= deadline) {
      const child = selectChild(edge, states, side, task.threshold, count, service, allowParent);
      if (!child) return;
      const result = descend(game, child, depth, service);
      if (result !== undefined) return result;
    }
  }

  function visit(game, incoming, forceDirect = false) {
    const {target, depth} = incoming;
    if (performance.now() + 1 > deadline) return;
    stats.deepest = Math.max(stats.deepest, depth);
    if (!graph.attempts.has(game.key)) graph.attempts.set(game.key, {upper: {}, lower: {}});
    const history = graph.attempts.get(game.key);
    const attempts = history[side];
    // Visits to an edge (including those in a resumed checkpoint) need
    // not have issued a direct native call. Keep the two facts separate.
    history.direct ??= {upper: {}, lower: {}};
    const direct = history.direct[side];
    const policy = local(game);
    const probe = task => refine(game, incoming, attempts, direct, task);
    if (depth && trivial(game) && !policy.bootstrapped) return probe(null);

    const visits = Object.values(attempts).reduce((sum, n) => sum + n, 0);
    const cells = depth < maxDepth ? graph.edges.get(game.key) : undefined;
    const canOpen = depth < maxDepth && policy.opened < focusPairs;
    const canProbe = task => !blocked.get(game)?.has(cellId(task));
    const challenger = () => challengerTask(game, target, attempts, challengerCols, canProbe);
    const explore = !depth && upper && exploreShare > 0;
    if (explore && Math.floor((visits + 1) * exploreShare) > Math.floor(visits * exploreShare)) {
      const next = challenger();
      if (next) return probe({...next, challenger: true});
    }

    // A blocked direct probe can still unlock an opening or a descent.
    // Exhaust those paths before falling back to another witness.
    const exhausted = new Set();
    const eligible = task => {
      const id = cellId(task);
      return !exhausted.has(id) && (canProbe(task) || cells?.has(id) || (canOpen && !policy.deferred.has(id)));
    };
    while (performance.now() + 1 <= deadline) {
      const tasks = schedule(game, target, attempts, eligible);
      let task = tasks[0];
      if (!task?.sweep && !task?.alternative && cells && visits % 2) {
        task = tasks.find(t => cells.has(cellId(t))) ?? task;
      }
      if (depth && task && !task.sweep && canOpen && !cells?.has(cellId(task))) {
        task = tasks.find(t => {
          const key = cellId(t);
          return direct[key] && !policy.deferred.has(key) && !cells?.has(key);
        }) ?? task;
      }
      if (!depth && depth < maxDepth && !task?.sweep && (upper || tasks.length)) {
        for (const [row, col] of pinned) {
          const id = row + ',' + col;
          if (exhausted.has(id) || cells?.has(id) || game.L[row][col] === game.U[row][col]) continue;
          task = tasks.find(t => t.row === row && t.col === col) ?? {row, col, threshold: target};
          break;
        }
      }
      if (!task) {
        const next = explore && challenger();
        if (next) return probe({...next, challenger: true});
        return;
      }
      if (performance.now() + 1 > deadline) return false;
      const id = cellId(task);
      let edge = cells?.get(id);
      if (canProbe(task) && (forceDirect || ((task.sweep || depth) && !direct[id]))) return probe(task);
      const gap = edge && shortfall(edge, states, side, task.threshold);
      if (!edge && (canOpen || (!depth && depth < maxDepth && pins.has(id))) && !policy.deferred.has(id)) {
        close();
        edge = expand(game, task);
      } else if (gap > 1e-12) {
        edge = edge.childKeys.length < maxWidenOutcomes && expand(game, task, edge, gap);
      }
      if (edge) {
        const count = attempts[id] ?? 0;
        const result = followPartition(game, incoming, task, edge, count, canProbe(task));
        if (result !== undefined) {
          attempts[id] = count + 1;
          commitTurn(game, task);
          return result;
        }
      }
      if (canProbe(task)) return probe(task);
      exhausted.add(id);
    }
    return false;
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
      if (visit(root, {target, depth: 0}, forceDirect) === undefined) {
        if (performance.now() + 1 <= deadline) reason = blocked.size ? 'stalled' : 'no_pending_focus';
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
  return {graph, campaign, report: {...stats, side, resumed, reason, target: target ?? null,
    rootEdges, rootGainPerSec: totalMs ? gain * 1000 / totalMs : 0,
    ...(!upper && {uncoveredCols: uncoveredColumns(root, activeRows)}),
    rootTurn: replay.targetTurn, states: states.size, partitions: [...graph.edges.values()].reduce((n, m) => n + m.size, 0),
    certifiedLower: root.certifiedLower, certifiedUpper: root.certifiedUpper, converged: converged(),
    peakRssBytes: peakRssBytes(), totalMs}};
}
