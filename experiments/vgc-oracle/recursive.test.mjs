import test from 'node:test';
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {trivialPriorityKO} from '../../dist/src/cases.js';
import {createChampionsModBattle} from '../../dist/src/engine/ruleset.js';
import {canonicalStateKey, legalSideActions} from '../../dist/src/engine/state.js';
import {stepBattle} from '../../dist/src/engine/turn.js';
import {decodePersistentState, encodeAdvanceOptions, encodePersistentState, loadNativeCore, stepBattleNative} from '../../dist/src/native/index.js';
import {loadReplayCase} from '../../scripts/vgc-endgame-bench.mjs';
import {prepare, createState, stepPair, canonicalizeBatch, openSession} from './native-state.mjs';
import {parseOptions} from './run.mjs';
import {ChanceLedger} from './chance-ledger.mjs';
import {CheckpointStore, LedgerGraph} from './checkpoint.mjs';
import {childTargets, decompose, runRecursive, selectChild} from './recursive.mjs';

function tmp(t) {
  const dir = mkdtempSync(join(tmpdir(), 'vgc-turns-'));
  t.after(() => rmSync(dir, {recursive: true, force: true}));
  return dir;
}

function pivots(extra = false) {
  const mon = (species, ability) => ({species, ability, moves: ['Parting Shot'], nature: 'Hardy', level: 50});
  const a = mon('Pikachu', 'Lightning Rod'), b = mon('Blissey', 'Natural Cure');
  return prepare(createChampionsModBattle(extra ? [a, b, mon('Scizor', 'Swarm')] : [a, b], [b, a]));
}

test('nested forced replacements agree with discrete stepping and keep original state bytes', () => {
  const p = pivots(), root = createState(p);
  const {children, partition} = stepPair(p, root, 0, 0);
  const leaf = partition.outcomes[0].forced.outcomes[0].forced.outcomes[0];
  assert.equal(leaf.probability, 1);
  const {stateBuf, identity} = children.get(leaf.childKey);
  const session = openSession(p.ctxBuf, p.stateBuf);
  const {rootActions1, rootActions2} = session.read();
  session.close();
  let state = p.state, a = rootActions1[0], b = rootActions2[0];
  for (let n = 0; n < 3; n++) {
    if (n) {
      assert.equal(state.phase.kind, 'switch');
      const choices = [0, 1].map(side => legalSideActions(p.ctx, state, side));
      assert.deepEqual(choices.map(list => list.length), [1, 1]);
      [[a], [b]] = choices;
    }
    const {outcomes} = stepBattle(p.ctx, state, a, b, {mode: 'certified', hpOutputMode: 'discrete'});
    assert.equal(outcomes.length, 1);
    state = outcomes[0].state;
  }
  assert.equal(state.phase.kind, 'turn');
  assert.equal(canonicalStateKey(p.ctx, state), canonicalStateKey(p.ctx, decodePersistentState(p.ctx, stateBuf)));
  const child = createState(p, stateBuf, identity);
  assert.equal(child.key, leaf.childKey);
  assert.deepEqual(child.stateBuf, stateBuf);
  assert.deepEqual(canonicalizeBatch(p.ctxBuf, [stateBuf, p.stateBuf]).map(i => i.canonicalHex),
    [child.canonicalHex, root.canonicalHex]);
});

test('nontrivial mid-turn replacements stay playable in native action order', () => {
  const p = pivots(true), root = createState(p);
  const {children} = stepPair(p, root, 0, 0);
  const [{stateBuf, identity}] = children.values();
  const child = createState(p, stateBuf, identity);
  const {phase} = decodePersistentState(p.ctx, child.stateBuf);
  assert.equal(phase.kind, 'switch');
  assert.equal(phase.remainingActions.length, 1);
  assert.deepEqual([child.actions1.length, child.actions2.length], [2, 1]);
  const session = openSession(p.ctxBuf, child.stateBuf);
  const snap = session.read();
  session.close();
  assert.deepEqual(child.actions1, snap.actions1);
  assert.deepEqual(child.actions2, snap.actions2);
});

test('canonical batches preserve ordered identities across long and short switch inputs', () => {
  const p = pivots(true), root = createState(p);
  const [switching] = stepPair(p, root, 0, 0, 1).children.values();
  const inputs = [switching.stateBuf, root.stateBuf].sort((a, b) => b.length - a.length);
  assert.ok(inputs[0].length > inputs[1].length);
  const [long, short] = canonicalizeBatch(p.ctxBuf, inputs);
  const batch = canonicalizeBatch(p.ctxBuf, [...Array(1024).fill(inputs[0]), inputs[1], inputs[0]]);
  assert.deepEqual(batch, [...Array(1024).fill(long), short, long]);
});

test('inspection rejects malformed switch, actor, move and target coordinates', t => {
  const dir = tmp(t), p = pivots(true), root = createState(p);
  const [{stateBuf}] = stepPair(p, root, 0, 0).children.values();
  const context = join(dir, 'ctx'), input = join(dir, 'state');
  writeFileSync(context, p.ctxBuf);
  for (const [field, value] of [['empty'], ['duplicate'], ['side', 2], ['slot', 1], ['actor', 9], ['moveIndex', 8], ['targetSide', 3], ['targetSlot', 2]]) {
    const state = decodePersistentState(p.ctx, stateBuf);
    const action = state.phase.remainingActions[0];
    if (field === 'empty') state.phase.pendingSlots.length = 0;
    else if (field === 'duplicate') state.phase.remainingActions.push(action);
    else if (field === 'actor') action.side = value;
    else if (field === 'side' || field === 'slot') state.phase.pendingSlots[0][field] = value;
    else action.action[field] = value;
    writeFileSync(input, encodePersistentState(p.ctx, state));
    for (const args of [['inspect', context, input, '0,0'], ['canonicalize', context, input]]) {
      const result = spawnSync('native/vgc-core/target/release/examples/inspect_partition', args, {encoding: 'utf8'});
      assert.equal(result.status, 1);
      assert.match(result.stderr, /invalid (pending switch|queued action|queued move) coordinates|empty pending switch list|duplicate queued actor/);
    }
  }
});

test('terminal outcomes carry utilities and are excluded from playable ledgers', () => {
  const p = prepare(trivialPriorityKO()), root = createState(p);
  const {partition, children} = stepPair(p, root, 0, 0);
  assert.ok(partition.outcomes.every(o => o.terminal === 1));
  assert.equal(children.size, 0);
  const {outcomes} = stepBattleNative(p.ctxBuf, p.stateBuf, Buffer.from(root.actions1[0], 'hex'),
    Buffer.from(root.actions2[0], 'hex'));
  assert.throws(() => createState(p, outcomes[0].stateBuf), /Terminal/);
});

function service(states) {
  const records = new Map([...states.keys()].map(key => [key, {
    completedEpochs: 0, lastSelectedEpoch: 0, consecutiveIneffective: 0, bootstrapped: true,
  }]));
  return {epoch: 0, records, ineffective: new Set(), unavailable: new Set()};
}

test('capacity ranks open children and an ineffective round yields one parent probe', () => {
  const states = new Map([
    ['tail', {certifiedLower: -1, certifiedUpper: 1}],
    ['heavy', {certifiedLower: -0.25, certifiedUpper: 0.25}],
    ['wide', {certifiedLower: -1, certifiedUpper: 1}],
  ]);
  const edge = new ChanceLedger({parentStateKey: 'root', row: 0, col: 0, remainingMass: 0,
    outcomes: [{childKey: 'tail', probability: 0.125}, {childKey: 'heavy', probability: 0.5},
      {childKey: 'wide', probability: 0.375}]});
  for (const side of ['upper', 'lower']) {
    const history = service(states);
    assert.deepEqual(childTargets(edge, states, side, 0).map(t => t.key), ['wide', 'heavy', 'tail']);
    const pick = () => selectChild(edge, states, side, side === 'upper' ? -0.5 : 0.5, 0, history);
    assert.equal(pick().key, 'wide');
    history.records.get('wide').consecutiveIneffective = 4;
    assert.equal(pick().key, 'heavy');
    history.ineffective = new Set(states.keys());
    assert.equal(pick(), undefined);
    assert.equal(pick().key, 'heavy');
    const closed = new Map([...states.keys()].map(key => [key, {certifiedLower: 0, certifiedUpper: 0}]));
    assert.equal(selectChild(edge, closed, side, side === 'upper' ? -0.5 : 0.5, 0, history), undefined);
  }
});

test('periodic parent work accounts for unresolved paths inside forced choices', () => {
  const states = new Map([['a', {certifiedLower: -1, certifiedUpper: 1}]]);
  function pick(mass, visits) {
    const edge = new ChanceLedger({parentStateKey: 'root', row: 0, col: 0, remainingMass: 0,
      outcomes: [{probability: 0.5, terminal: 0}, {probability: 0.5, forced: {
        remainingMass: mass, outcomes: [{probability: mass, unresolved: true},
          {probability: 1 - 2 * mass, childKey: 'a'}],
      }}]});
    return selectChild(edge, states, 'upper', 0, visits, service(states));
  }
  assert.equal(pick(0.01, 2).key, 'a');
  assert.equal(pick(0.011, 1).key, 'a');
  assert.equal(pick(0.011, 2), undefined);
});

test('each pinned child bootstraps and dwells on one session while the upper witness is trivial', t => {
  const core = loadNativeCore(), checkpoint = tmp(t);
  const pairs = [[36, 0], [36, 7], [39, 0], [19, 7]];
  // Replay unchanged native snapshots with a controlled clock. Each epoch
  // fits exactly one bootstrap and two direct probes, even on a busy machine.
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  const calls = t.mock.method(core, 'advanceSessionNative', id => {
    now += 1000;
    return core.snapshotSessionNative(id);
  });
  const saves = t.mock.method(CheckpointStore.prototype, 'save');
  const {graph, report} = runRecursive('2698386833_r3', {pairs, checkpoint, maxOutcomes: 1,
    budgetMs: 12000, saveEveryS: 10, dwellMs: 3000, bootstrapMs: 25, sliceMs: 10, batchMiB: 32, maxNodes: 1000});
  assert.deepEqual([...graph.edges.get(graph.root.key).keys()], pairs.map(p => p.join(',')));
  assert.equal(report.deepest, 1);
  assert.equal(report.bootstraps, 4);
  assert.equal(report.childAdvances, 12);
  assert.equal(report.childSessions, 4);
  assert.equal(saves.mock.callCount(), 2);
  for (let i = 0; i < 12; i += 3) {
    const edge = graph.edges.get(graph.root.key).get(pairs[i / 3].join(','));
    const [{threshold}] = childTargets(edge, graph.states, 'upper', -0.02);
    const bootstrap = encodeAdvanceOptions({focus: {kind: 'root'}, maxSearchMs: 25,
      focusGoal: {kind: 'upperAtMost', target: threshold}, maxNodes: 1000, maxBytes: 32 * 1024 ** 2});
    const [first, second, third] = calls.mock.calls.slice(i, i + 3).map(c => c.arguments);
    assert.deepEqual(first[1], bootstrap);
    assert.equal(second[0], first[0]);
    assert.equal(third[0], first[0]);
  }
  for (const edge of graph.edges.get(graph.root.key).values()) {
    const child = graph.states.get(edge.childKeys[0]);
    assert.equal(child.certifiedUpper, 1);
    assert.equal(Object.values(graph.attempts.get(child.key).upper).reduce((a, b) => a + b, 0), 2);
  }
});

test('Turn 5 w10 lower coverage and concrete Turn 6 and 7 states resume in upper mode', t => {
  const dir = tmp(t), file = join(dir, 'w10.json'), id = '2700441321_r4';
  const replay = loadReplayCase(id), p = prepare(replay), root = createState(p);
  const {fingerprint, p1Labels, p2Labels, L, U, y, certifiedLower, certifiedUpper} = root;
  writeFileSync(file, JSON.stringify({compat: p.compat, fingerprint, p1Labels, p2Labels, L, U, y, certifiedLower, certifiedUpper}));
  const args = ['--mode', 'recursive', '--cases', id, '--budget-ms', '700', '--batch-mib', '96',
    '--enable-prior', 'false', '--bootstrap-ms', '75', '--slice-ms', '10', '--dwell-ms', '140',
    '--threads', '1', '--max-depth', '2', '--max-outcomes', '1', '--focus-pairs', '1', '--checkpoint', dir];
  const {options} = parseOptions([...args, '--import-w10', file, '--side', 'lower',
    '--support-rows', '0,1', '--targets', '0.99']);
  // Exercise the sweep separately from expansion. The number of native
  // probes needed to cover all 80 columns depends on the search budget.
  const {graph, report} = runRecursive(id, {...options, maxDepth: 0, budgetMs: 250});
  assert.equal(report.rootTurn, 5);
  assert.ok(report.goals > 0);
  assert.deepEqual(report.uncoveredCols, root.cols.filter(j =>
    Math.max(graph.root.L[0][j], graph.root.L[1][j]) <= -1 + 1e-12));
  let parent = graph.root;
  for (const turn of [6, 7]) {
    const edge = decompose(graph, p, parent, 0, 0, 1);
    const [key] = edge.childKeys;
    const child = graph.states.get(key);
    const state = decodePersistentState(p.ctx, child.stateBuf);
    assert.equal(state.phase.kind, 'turn', String(turn));
    const direct = stepBattleNative(p.ctxBuf, parent.stateBuf, Buffer.from(parent.actions1[edge.row], 'hex'),
      Buffer.from(parent.actions2[edge.col], 'hex'));
    assert.ok(direct.outcomes.some(o => o.stateBuf.equals(child.stateBuf)));
    parent = child;
  }
  new CheckpointStore(dir).save(graph);
  const upper = parseOptions([...args, '--side', 'upper']);
  const resumed = runRecursive(id, {...upper.options, budgetMs: 350});
  assert.equal(resumed.report.resumed, true);
  assert.ok(resumed.report.goals > 0);
  assert.ok(resumed.report.certifiedLower >= report.certifiedLower);
  assert.ok(resumed.report.certifiedUpper <= report.certifiedUpper);
  assert.ok(resumed.graph.states.has(parent.key));
});

test('direct lower probe certifies a winning row and validates CLI controls', () => {
  const {report} = runRecursive(trivialPriorityKO(), {maxDepth: 0, side: 'lower', budgetMs: 2000});
  assert.equal(report.certifiedLower, 1);
  assert.equal(report.converged, true);
  assert.equal(report.goals, 1);
  assert.equal(report.funnel[0].pair.satisfied, 1);
  assert.equal(report.funnel[0].pair.rootEndpointImproved, 1);
  const args = ['--cases', 'a_r1', '--mode', 'recursive', '--side', 'lower'];
  const {options: defaults} = parseOptions(args);
  assert.equal(defaults.upperHints, true);
  assert.equal(defaults.lowerDiversification, true);
  assert.equal(parseOptions([...args, '--lower-diversification=false']).options.lowerDiversification, false);
  assert.throws(() => parseOptions([...args, '--lower-diversification=1']), /Invalid --lower-diversification/);
  assert.throws(() => parseOptions(['--cases=a_r1', '--lower-diversification=true']), /Invalid --lower-diversification/);
  assert.equal(parseOptions([...args, '--upper-hints=false']).options.upperHints, false);
  assert.deepEqual([defaults.bootstrapMs, defaults.dwellMs, defaults.sliceMs], [2500, 5000, 350]);
  const {options} = parseOptions([...args, '--focus-pairs', '1,0;0,1', '--targets=-0.8,-0.6']);
  assert.deepEqual(options.pairs, [[1, 0], [0, 1]]);
  for (const pairs of ['0,0;0,0', '1,02;01,2']) {
    assert.throws(() => parseOptions([...args, '--focus-pairs', pairs]), /Invalid --focus-pairs/);
  }
  for (const arg of ['--upper-hints=maybe', '--bootstrap-ms=0', '--dwell-ms=-1', '--max-depth=-1', '--max-outcomes=0', '--support-rows=0,0', '--targets=0,-0.5', '--focus-pairs=0,2,3']) {
    assert.throws(() => parseOptions([...args, arg]), /Invalid/);
  }
});

test('switching back after resume keeps the return path unresolved', t => {
  const p = pivots(), graph = new LedgerGraph(createState(p));
  const store = new CheckpointStore(tmp(t));
  const switches = game => [game.p1Labels, game.p2Labels].map(labels => labels.findIndex(l => l.startsWith('Switch ')));
  const first = decompose(graph, p, graph.root, ...switches(graph.root), 1);
  store.save(graph);
  const resumed = store.load(p);
  const child = resumed.states.get(first.childKeys[0]);
  const edge = decompose(resumed, p, child, ...switches(child), 1);
  assert.deepEqual(edge.outcomes, [{probability: 1, unresolved: true}]);
  assert.deepEqual(edge.childKeys, []);
  assert.deepEqual(edge.bounds(resumed.states), [-1, 1]);
  store.save(resumed);
  const restored = store.load(p);
  assert.equal(restored.states.size, 2);
  assert.deepEqual([...restored.edges.get(child.key).values()][0].outcomes, edge.outcomes);
});

test('a refuted milestone is reported even when resume consumes the budget', t => {
  const p = pivots(), graph = new LedgerGraph(createState(p));
  const checkpoint = tmp(t);
  const {root} = graph;
  root.merge({...root, L: [[-0.5, -0.5], [-0.5, -0.5]], U: [[0.5, 0.5], [0.5, 0.5]]});
  new CheckpointStore(checkpoint).save(graph);
  for (const [side, target] of [['upper', -0.75], ['lower', 0.75]]) {
    const {report} = runRecursive(p, {checkpoint, side, targets: [target], budgetMs: 0});
    assert.equal(report.advances, 0);
    assert.equal(report.reason, 'refuted');
    assert.equal(report.target, target);
  }
});

// Use native ordered actions and a controlled sequence of interval reports.
// Each read consumes one millisecond, including capped and refuted requests.
function scriptedSessions(t, p, advance) {
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  return (ctx, buf) => {
    const game = createState(p, buf);
    return {
      read(options) {
        now++;
        return {key: game.key, actions1: game.actions1, actions2: game.actions2, L: game.L, U: game.U,
          retainedBytes: 1, advanceSearchMs: 1, stopReason: 'time', focusSatisfied: false,
          ...advance(game, options, now)};
      },
      close() {},
    };
  };
}

for (const side of ['upper', 'lower']) test(side + ' service tracks directional progress through opposite and irrelevant updates', t => {
  const p = pivots(), graph = new LedgerGraph(createState(p)), {root} = graph;
  const store = new CheckpointStore(tmp(t));
  const children = [0, 1].map(col => {
    const [{stateBuf, identity}] = stepPair(p, root, 0, col, 1).children.values();
    return createState(p, stateBuf, identity);
  });
  const upper = side === 'upper';
  const [heavy, light] = children;
  const edge = new ChanceLedger({parentStateKey: root.key, row: 0, col: 0, remainingMass: 0,
    outcomes: [{childKey: heavy.key, probability: 0.99}, {childKey: light.key, probability: 0.01}]});
  graph.attach(edge, new Map(children.map(c => [c.key, c])));
  // A single open root bottleneck. Prior attempts seed the bootstrap
  // lifecycle while all service counters start in the current invocation.
  const matrix = [[0.75, 1], [-1, -1]];
  root.merge({...root, ...(upper ? {U: matrix} : {L: [[-0.75, 1], [-1, -1]]})});
  for (const child of children) graph.attempts.set(child.key, {upper: {'0,0': 1}, lower: {'0,0': 1}});
  graph.recompute();
  store.save(graph);
  const order = [];
  const session = scriptedSessions(t, p, (game, options, n) => {
    if (game.key === root.key) return {};
    order.push(game.key);
    if (game.key === light.key) return upper ? {U: [[0, 0], [0, 0]]} : {L: [[0, 0], [0, 0]]};
    const v = n / 100;
    return upper ? {L: [[-1 + v, -1 + v], [-1, -1]], U: [[1, 1], [1 - v, 1]]} :
      {U: [[1 - v, 1], [1 - v, 1]], L: [[-1, -1], [-1 + v, -1]]};
  });
  const {report, campaign, graph: result} = runRecursive(p, {checkpoint: store.directory, side,
    targets: [0], maxDepth: 1, budgetMs: 4, dwellMs: 1, exploreShare: 0, supportRows: [0]}, session);
  assert.deepEqual(order.slice(0, 4), [heavy.key, heavy.key, heavy.key, light.key]);
  const {records} = campaign.get(root.key).cells.get('0,0');
  assert.equal(records.get(heavy.key).consecutiveIneffective, 3);
  assert.equal(records.get(heavy.key).requestedImprovement, 0);
  assert.equal(records.get(light.key).requestedImprovement, 1);
  assert.equal(report.funnel[1].pair.matrixChanged, 4);
  assert.equal(report.funnel[1].pair.requestedEndpointImproved, 1);
  assert.equal(report.funnel[1].pair.rootEndpointImproved, 0);
  assert.equal(report.funnel[1].pair.timedOut, 4);
  assert.deepEqual(result.root.audit().anomalies, []);
});

test('a refuted pair gets a fresh residual goal and a genuine stall has its own counter', t => {
  const p = pivots(), graph = new LedgerGraph(createState(p)), {root} = graph;
  const store = new CheckpointStore(tmp(t));
  root.merge({...root, U: [[1, 0], [0, 1]]});
  graph.recompute();
  store.save(graph);
  const goals = [];
  const session = scriptedSessions(t, p, (_, {focus, focusGoal}, n) => {
    if (focus.row === 0 && focus.col === 0) goals.push(focusGoal.target);
    if (n === 1) return {L: [[0.625, -1], [-1, -1]], stopReason: 'stalled'};
    return {stopReason: n === 2 ? 'stalled' : 'time'};
  });
  const {report, graph: result} = runRecursive(p, {checkpoint: store.directory, maxDepth: 0,
    targets: [0.25], exploreShare: 0, budgetMs: 24}, session);
  assert.equal(report.deepest, 0);
  assert.equal(report.partitions, 0);
  const bucket = report.funnel[0].pair;
  assert.equal(bucket.refuted, 1);
  assert.equal(bucket.stalled, 1);
  assert.equal(bucket.timedOut, 22);
  assert.equal(bucket.nativeSearchMs, 24);
  assert.equal(goals[0], 0.5);
  assert.ok(goals[1] >= 0.625 && goals[1] < 1);
  assert.deepEqual(report.refutationSamples, [{
    depth: 0, pair: [0, 0], threshold: 0.5, before: [-1, 1], after: [0.625, 1],
    parentThreshold: 0.25, weight: 0.5, probability: 1, capacity: 1, elapsedMs: 1,
  }]);
  assert.deepEqual(result.root.audit().anomalies, []);
});

test('two parents of a shared child keep distinct thresholds and effort as gains propagate to both', t => {
  const p = pivots(), graph = new LedgerGraph(createState(p)), {root} = graph;
  const store = new CheckpointStore(tmp(t));
  const successor = (game, col) => {
    const [{stateBuf, identity}] = stepPair(p, game, 0, col, 1).children.values();
    return createState(p, stateBuf, identity);
  };
  const parents = [successor(root, 0), successor(root, 1)];
  const shared = successor(parents[0], 0);
  const attach = (parent, children, outcomes) => graph.attach(new ChanceLedger({
    parentStateKey: parent.key, row: 0, col: 0, remainingMass: 0, outcomes,
  }), new Map(children.map(g => [g.key, g])));
  const opened = {U: [[1, 1], [-1, -1]]};
  for (const game of [root, ...parents]) game.merge({...game, ...opened});
  attach(root, parents, parents.map(g => ({childKey: g.key, probability: 0.5})));
  attach(parents[0], [shared], [{childKey: shared.key, probability: 1}]);
  attach(parents[1], [shared], [{childKey: shared.key, probability: 0.75}, {terminal: 1, probability: 0.25}]);
  for (const parent of parents) graph.attempts.set(parent.key, {
    upper: {'0,0': 3}, lower: {}, direct: {upper: {'0,0': true}, lower: {}},
  });
  store.save(graph);
  const goals = [];
  const session = scriptedSessions(t, p, (game, {focusGoal}, n) => {
    assert.equal(game.key, shared.key);
    if (focusGoal) goals.push(focusGoal.target);
    if (n === 3) return {U: [[0.5, 0.5], [0.5, 0.5]]};
  });
  const {campaign, graph: result, report} = runRecursive(p, {checkpoint: store.directory,
    targets: [0.5], maxDepth: 2, budgetMs: 3, dwellMs: 2, exploreShare: 0}, session);
  assert.deepEqual(goals.slice(0, 2), [0, 0]);
  assert.ok(Math.abs(goals[2] + 1 / 3) < 1e-12);
  assert.equal(report.goals, 3);
  const records = parents.map(g => campaign.get(g.key).cells.get('0,0').records.get(shared.key));
  assert.deepEqual(records.map(r => [r.completedEpochs, r.nativeSearchMs, r.requestedImprovement]), [[1, 2, 0], [1, 1, 0.5]]);
  assert.equal(report.bootstraps, 1);
  assert.equal(report.funnel[2].pair.parentEndpointImproved, 1);
  assert.equal(report.funnel[2].pair.rootEndpointImproved, 1);
  assert.equal(report.certifiedUpper, 0.5625);
  assert.deepEqual(result.root.audit().anomalies, []);
});

test('a resumed lower campaign splits real decisions between the jammed incumbent and an active alternative', t => {
  const p = pivots(), graph = new LedgerGraph(createState(p)), {root} = graph;
  const store = new CheckpointStore(tmp(t));
  root.merge({...root, L: [[0, 0.5], [-1, -0.5]], U: [[1, 0.5], [1, -0.5]]});
  graph.attempts.set(root.key, {upper: {}, lower: {'0,0': 371}});
  graph.recompute();
  store.save(graph);
  const pairs = [];
  const session = scriptedSessions(t, p, (_, {focus}) => { pairs.push([focus.row, focus.col]); });
  const options = {checkpoint: store.directory, side: 'lower', upperHints: false,
    supportRows: [0, 1], targets: [0.2], maxDepth: 0, budgetMs: 8};
  const {report} = runRecursive(p, options, session);
  assert.equal(report.lowerDiversificationCalls, report.alternativeProbes);
  assert.ok(report.lowerDiversificationMs >= 0);
  assert.ok(report.alternativeProbes >= 2 && report.alternativeProbes < 8);
  assert.deepEqual(pairs.slice(0, 2), [[1, 0], [0, 0]]);
  assert.equal(report.funnel[0].pair.attempts, 8);
  assert.equal(report.certifiedLower, 0);
  pairs.length = 0;
  const control = runRecursive(p, {...options, lowerDiversification: false}, session).report;
  assert.deepEqual(pairs, Array(8).fill([0, 0]));
  assert.deepEqual([control.lowerDiversificationCalls, control.lowerDiversificationMs], [0, 0]);
});

test('a lower sweep probes the missing reply directly before opening the strongest row', t => {
  const p = pivots(), root = createState(p);
  const events = [];
  const session = scriptedSessions(t, p, (game, {focus}) => {
    if (game.key !== root.key) return {};
    events.push(['probe', focus.row, focus.col]);
    game.L[1][0] = -0.99;
    game.U[1][1] = 0.6;
  });
  const attach = LedgerGraph.prototype.attach;
  t.mock.method(LedgerGraph.prototype, 'attach', function(edge, additions) {
    events.push(['open', edge.row, edge.col]);
    return attach.call(this, edge, additions);
  });
  runRecursive(p, {side: 'lower', maxDepth: 1, budgetMs: 3}, session);
  assert.deepEqual(events, [['probe', 0, 0], ['probe', 1, 1], ['open', 1, 1]]);
});

test('the refutation funnel counts every sweep request and samples the first twenty', t => {
  const p = prepare(loadReplayCase('2698386833_r3'));
  const session = scriptedSessions(t, p, (game, {focus}) => {
    game.U[focus.row][focus.col] = -0.99;
    return {stopReason: 'stalled'};
  });
  const {report, graph} = runRecursive(p, {side: 'lower', supportRows: [0], targets: [-0.98],
    maxDepth: 0, budgetMs: 24}, session);
  assert.equal(report.refutations, 24);
  assert.equal(report.funnel[0].pair.refuted, 24);
  assert.equal(report.funnel[0].pair.stalled, 0);
  assert.equal(report.refutationSamples.length, 20);
  assert.equal(new Set(report.refutationSamples.map(s => s.pair[1])).size, 20);
  assert.deepEqual(graph.root.audit().anomalies, []);
});

test('injected native evidence must identify the requested state before merging', t => {
  const p = prepare(trivialPriorityKO()), root = createState(p), store = new CheckpointStore(tmp(t));
  store.save(new LedgerGraph(root));
  const loaded = t.mock.method(CheckpointStore.prototype, 'load');
  const state = decodePersistentState(p.ctx, p.stateBuf);
  state.sides[1].pokemon[0].hp = 150;
  const other = createState(p, encodePersistentState(p.ctx, state));
  assert.deepEqual([other.actions1, other.actions2], [root.actions1, root.actions2]);
  const settings = {checkpoint: store.directory, maxDepth: 0, budgetMs: 2000};
  for (const [identity, error] of [[{key: other.key}, /Canonical state mismatch/],
    [{}, /Canonical state mismatch/], [{key: root.key, fingerprint: other.fingerprint}, /fingerprint mismatch/]]) {
    assert.throws(() => runRecursive(p, settings, ctx => {
      const session = openSession(ctx, other.stateBuf);
      return {read: limits => ({...session.read(limits), ...identity}), close: () => session.close()};
    }), error);
    const game = loaded.mock.calls.at(-1).result.root;
    assert.deepEqual([game.directL, game.directU], [root.directL, root.directU]);
  }
  const {report} = runRecursive(p, settings);
  assert.equal(report.resumed, true);
  assert.deepEqual([report.certifiedLower, report.certifiedUpper], [1, 1]);
});

test('a descendant refutation with unchanged upper bound yields the next probe to the parent', t => {
  const p = pivots(), graph = new LedgerGraph(createState(p)), {root} = graph;
  const store = new CheckpointStore(tmp(t));
  const edge = decompose(graph, p, root, 0, 0, 1);
  const child = graph.states.get(edge.childKeys[0]);
  child.merge({...child, U: [[1, 0], [0, 1]]});
  root.merge({...root, U: [[1, 1], [-1, -1]]});
  graph.recompute();
  store.save(graph);
  const calls = [];
  const session = scriptedSessions(t, p, (game, {focusGoal}, n) => {
    calls.push(game.key);
    if (n === 1) {
      assert.equal(focusGoal.target, 0.5);
      return {L: [[0.625, -1], [-1, -1]], stopReason: 'stalled'};
    }
  });
  const {report} = runRecursive(p, {checkpoint: store.directory, targets: [0.25],
    dwellMs: 1, budgetMs: 2, exploreShare: 0}, session);
  assert.deepEqual(calls, [child.key, root.key]);
  assert.equal(report.funnel[1].pair.refuted, 1);
  assert.equal(report.funnel[1].pair.requestedEndpointImproved, 0);
  assert.equal(report.funnel[0].pair.attempts, 1);
});

test('root stalls rotate through eligible cells and changed evidence starts a fresh round', t => {
  const p = pivots(), calls = [];
  const session = scriptedSessions(t, p, (_, {focus}, n) => {
    calls.push([focus.row, focus.col]);
    return {stopReason: 'stalled', ...(n === 2 && {L: [[-0.5, -1], [-1, -1]]})};
  });
  const {report} = runRecursive(p, {targets: [0], maxDepth: 0, budgetMs: 20, exploreShare: 0}, session);
  assert.equal(report.reason, 'stalled');
  assert.equal(report.funnel[0].pair.matrixChanged, 1);
  assert.deepEqual(calls.slice(0, 2), [[0, 0], [1, 0]]);
  assert.deepEqual(calls.slice(2).sort(), [[0, 0], [0, 1], [1, 0], [1, 1]]);
});

test('a refuted challenger reports the pre-advance zero witness weight', t => {
  const p = pivots();
  const session = scriptedSessions(t, p, () => ({L: [[-1, 0.5], [-1, -1]], stopReason: 'stalled'}));
  const {report} = runRecursive(p, {targets: [0], maxDepth: 0, budgetMs: 1, exploreShare: 1}, session);
  assert.equal(report.challengerProbes, 1);
  assert.equal(report.funnel[0].pair.refuted, 1);
  const [sample] = report.refutationSamples;
  assert.deepEqual(sample.pair, [0, 1]);
  assert.equal(sample.weight, 0);
});

test('native state reads expose the published root interval on snapshots and advances', t => {
  const p = prepare(trivialPriorityKO());
  const s = openSession(p.ctxBuf, p.stateBuf);
  t.after(() => s.close());
  const interval = ({lowerBound, upperBound}) => [lowerBound, upperBound];
  assert.deepEqual(interval(s.read()), [-1, 1]);
  const snap = s.read({focusGoal: {kind: 'upperAtMost', target: 0}});
  assert.deepEqual(interval(snap), [1, 1]);
  assert.deepEqual(interval(s.read()), [1, 1]);
  assert.equal(snap.stopReason, 'stalled');
  assert.equal(snap.focusSatisfied, false);
});

function bootstrapGraph(t, side) {
  const p = pivots(), graph = new LedgerGraph(createState(p)), {root} = graph;
  const [{stateBuf, identity}] = stepPair(p, root, 0, 0, 1).children.values();
  const child = createState(p, stateBuf, identity);
  const upper = side === 'upper';
  root.merge({...root, [upper ? 'U' : 'L']: [[upper ? 1 : -1, 1], [-1, -1]]});
  const edge = new ChanceLedger({parentStateKey: root.key, row: 0, col: 0, remainingMass: 0,
    outcomes: [{childKey: child.key, probability: 0.5}, {terminal: 0, probability: 0.5}]});
  graph.attach(edge, new Map([[child.key, child]]));
  const checkpoint = tmp(t);
  new CheckpointStore(checkpoint).save(graph);
  return {p, child, options: {checkpoint, side, targets: [upper ? 0.25 : -0.25], maxDepth: 1,
    exploreShare: 0, supportRows: [0], budgetMs: 2, dwellMs: 2}};
}

for (const side of ['upper', 'lower']) {
  const upper = side === 'upper';
  const goal = {kind: upper ? 'upperAtMost' : 'lowerAtLeast', target: upper ? 0.5 : -0.5};
  for (const refuted of [false, true]) {
    test(side + ' bootstrap ' + (refuted ? 'refutation' : 'success') + ' leaves continuation to verified evidence', t => {
      const {p, child, options} = bootstrapGraph(t, side);
      const calls = [];
      const session = scriptedSessions(t, p, (game, {focus, focusGoal, maxSearchMs}, n) => {
        assert.equal(game.key, child.key);
        calls.push(focus.kind);
        if (n === 2) return {};
        assert.deepEqual(focusGoal, goal);
        assert.equal(maxSearchMs, 2);
        // The native decision is stronger than the evidence reproducible from cells.
        const v = refuted ? 0.625 : 0.5;
        return {focusSatisfied: !refuted, stopReason: refuted ? 'stalled' : null,
          lowerBound: upper ? (refuted ? v : -1) : (refuted ? -1 : -v),
          upperBound: upper ? (refuted ? 1 : v) : (refuted ? -v : 1),
          ...(upper ? {U: [[1, 0.75], [1, 0.75]], y: [0, 1]} : {L: [[-1, -1], [-0.75, -0.75]], x: [0, 1]})};
      });
      const {graph, report} = runRecursive(p, options, session);
      assert.deepEqual(calls, ['root', 'pair']);
      assert.equal(report.bootstraps, 1);
      assert.equal(report.goals, 2);
      assert.equal(report.reason, 'budget');
      assert.equal(report.target, options.targets[0]);
      assert.equal(upper ? report.certifiedUpper : report.certifiedLower, upper ? 0.375 : -0.375);
      const bucket = report.funnel[1].root;
      assert.equal(bucket[refuted ? 'refuted' : 'satisfied'], 1);
      assert.equal(bucket.matrixChanged, 1);
      assert.equal(bucket.requestedEndpointImproved, 1);
      assert.equal(bucket.parentEndpointImproved, 1);
      assert.equal(bucket.rootEndpointImproved, 1);
      assert.equal(report.refutations, Number(refuted));
      assert.deepEqual(report.refutationSamples, refuted ? [{
        depth: 1, pair: null, threshold: goal.target, probability: 0.5, elapsedMs: 1,
        before: [-1, 1], after: upper ? [-1, 0.75] : [-0.75, 1],
      }] : []);
      assert.deepEqual(graph.root.audit().anomalies, []);
    });
  }
}

for (const [stopReason, field, progress] of [['memory_limit', 'memoryLimited', true], ['max_nodes', 'nodeLimited', false]]) {
  test('bootstrap ' + stopReason + ' retires the session and reopens within dwell only after progress', t => {
    const {p, child, options} = bootstrapGraph(t, 'upper');
    const events = [];
    const scripted = scriptedSessions(t, p, (game, {focus, focusGoal}, n) => {
      events.push([game.key === child.key ? 'child' : 'parent', focus.kind]);
      if (n === 1) {
        assert.deepEqual(focusGoal, {kind: 'upperAtMost', target: 0.5});
        return {stopReason, ...(progress && {U: [[0.75, 1], [0.75, 1]]})};
      }
    });
    const {report} = runRecursive(p, options, (...args) => {
      events.push('open');
      return {...scripted(...args), close() { events.push('close'); }};
    });
    assert.equal(report.funnel[1].root[field], 1);
    assert.equal(report.capStops, 1);
    assert.equal(report.bootstraps, 1);
    assert.equal(report.childSessions, progress ? 2 : 1);
    assert.deepEqual(events, ['open', ['child', 'root'], 'close', 'open', [progress ? 'child' : 'parent', 'pair'], 'close']);
  });
}

test('one lower slice on a shared successor lifts both binding columns and survives resume', t => {
  const p = pivots(), graph = new LedgerGraph(createState(p)), store = new CheckpointStore(tmp(t));
  const {root} = graph;
  const [shared, left, right] = [[0, 0], [0, 1], [1, 0]].map(([i, j]) => {
    const [next] = stepPair(p, root, i, j, 1).children.values();
    return createState(p, next.stateBuf, next.identity);
  });
  assert.equal(new Set([shared.key, left.key, right.key]).size, 3);
  for (const [col, other] of [left, right].entries()) {
    const edge = new ChanceLedger({parentStateKey: root.key, row: 0, col, remainingMass: 0,
      outcomes: [{childKey: other.key, probability: 0.6}, {childKey: shared.key, probability: 0.4}]});
    graph.attach(edge, new Map([shared, other].map(c => [c.key, c])));
  }
  store.save(graph);
  const session = scriptedSessions(t, p, (child, {focusGoal}) => {
    assert.equal(child.key, shared.key);
    assert.equal(focusGoal.kind, 'lowerAtLeast');
    return {L: child.L.map(row => row.map(() => 0))};
  });
  const {report} = runRecursive(p, {checkpoint: store.directory, side: 'lower', continuous: true,
    maxDepth: 1, budgetMs: 1}, session);
  assert.equal(report.childAdvances, 1);
  assert.equal(report.certifiedLower, -0.6);
  const resumed = store.load(p);
  assert.deepEqual(resumed.root.L[0], [-0.6, -0.6]);
  assert.equal(resumed.root.certifiedLower, report.certifiedLower);
  assert.deepEqual(resumed.root.audit().anomalies, []);
});

test('continuous proof replaces a refuted milestone and advances beyond the last target', t => {
  const p = pivots(), store = new CheckpointStore(tmp(t));
  const goals = [];
  const session = scriptedSessions(t, p, (game, {focusGoal}, n) => {
    goals.push(focusGoal.target);
    const l = n === 1 ? -0.75 : -0.25;
    return {L: game.L.map(row => row.map(() => l)), U: game.U.map(row => row.map(() => 0.25))};
  });
  const {report} = runRecursive(p, {checkpoint: store.directory, side: 'lower', continuous: true,
    targets: [-0.98, 0.8], maxDepth: 0, budgetMs: 3}, session);
  assert.deepEqual(goals, [-0.98, -0.25, 0]);
  assert.equal(report.certifiedLower, -0.25);
  assert.equal(report.certifiedUpper, 0.25);
  assert.equal(report.reason, 'budget');
});
