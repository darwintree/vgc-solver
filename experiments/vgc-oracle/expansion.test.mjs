import test from 'node:test';
import assert from 'node:assert/strict';
import {mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {leftoversThreeHKO, suckerPunchGame} from '../../dist/src/cases.js';
import {createChampionsModBattle} from '../../dist/src/engine/ruleset.js';
import {decodePersistentState, encodePersistentState, loadNativeCore} from '../../dist/src/native/index.js';
import {ChanceLedger} from './chance-ledger.mjs';
import {CheckpointStore, LedgerGraph} from './checkpoint.mjs';
import {createState, prepare, sha256, stepPair} from './native-state.mjs';
import {decompose, runRecursive} from './recursive.mjs';
import {parseOptions} from './run.mjs';

function temporaryStore(t) {
  const dir = mkdtempSync(join(tmpdir(), 'oracle-expansion-'));
  t.after(() => rmSync(dir, {recursive: true, force: true}));
  return new CheckpointStore(dir);
}

// Both have 330 HP, native PP and fixed 50 damage. Quiet loses the
// seventh speed check to Timid. The first six transitions are deterministic.
function battle(faster = false, slowMoves = ['Seismic Toss']) {
  const mon = (nature, moves) => ({species: 'Blissey', ability: 'Natural Cure', moves, nature, level: 50});
  const slow = [mon('Quiet', slowMoves)], fast = [mon('Timid', ['Seismic Toss'])];
  return prepare(faster ? createChampionsModBattle(fast, slow) : createChampionsModBattle(slow, fast));
}

function successor(p, hp) {
  const state = decodePersistentState(p.ctx, p.stateBuf);
  state.sides[0].pokemon[0].hp = hp;
  return encodePersistentState(p.ctx, state);
}

// Use native snapshots and count advances instead of racing wall time.
function unchangedAdvances(t) {
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  const core = loadNativeCore();
  return t.mock.method(core, 'advanceSessionNative', id => {
    now++;
    return core.snapshotSessionNative(id);
  });
}

test('native evidence requires own fields even when the prototype supplies a win', t => {
  const p = battle(), root = createState(p);
  const valid = {stateBuf: p.stateBuf, prob: 1, terminal: null};
  let outcome;
  t.mock.method(loadNativeCore(), 'stepBattleNative', () => ({outcomes: [outcome], remainingMass: 0}));
  const step = () => stepPair(p, root, 0, 0);
  for (const key of Object.keys(valid)) {
    outcome = {...valid};
    delete outcome[key];
    Object.setPrototypeOf(outcome, {...valid, terminal: 1});
    assert.throws(step, /Invalid native outcome/);
  }
  outcome = {__proto__: {terminal: 1}, ...valid, get prob() { delete this.terminal; return 1; }};
  assert.throws(step, /Invalid native outcome/);
  for (outcome of [null, {...valid, terminal: undefined}, {...valid, prob: NaN}, {...valid, stateBuf: null}]) {
    assert.throws(step, /Invalid native outcome/);
  }
});

test('top-K compares exact combined canonical mass before selecting original child bytes', t => {
  const p = battle(), root = createState(p);
  const a = successor(p, 300), b = successor(p, 301);
  const alias = decodePersistentState(p.ctx, a);
  alias.sides[0].pokemon[0].timesAttacked = 3;
  const alternate = encodePersistentState(p.ctx, alias);
  assert.ok(Buffer.compare(a, alternate) < 0);
  const outcomes = [[b, 0.375], [alternate, 0.25], [a, 0.25]].map(([stateBuf, prob]) => ({stateBuf, prob, terminal: null}));
  outcomes.push({terminal: 0, prob: 0.0625, stateBuf: p.stateBuf});
  t.mock.method(loadNativeCore(), 'stepBattleNative', () => ({outcomes, remainingMass: 0.0625}));
  const narrow = stepPair(p, root, 0, 0, 1);
  const [[key, child]] = narrow.children;
  assert.deepEqual(child.stateBuf, a);
  const ledger = result => new ChanceLedger({parentStateKey: root.key, row: 0, col: 0, ...result.partition});
  const edge = ledger(narrow);
  assert.deepEqual([...edge.children(new Map()).weights], [[key, 0.5]]);
  assert.equal(edge.terminalMass, 0.0625);
  assert.equal(edge.unresolvedMass, 0.4375);
  outcomes.reverse();
  const expanded = stepPair(p, root, 0, 0, 2, edge.childKeys);
  assert.deepEqual(expanded.children.get(key).stateBuf, a);
  const wider = ledger(expanded);
  assert.equal(edge.refine(wider).unresolvedMass, 0.0625);
  assert.equal(wider.remainingMass, 0.0625);
  assert.equal(wider.terminalMass, edge.terminalMass);
});

test('v8 path checkpoint widens on resume, preserving original state, direct evidence and digest checks', t => {
  const p = battle(), root = createState(p), store = temporaryStore(t);
  const a = successor(p, 300), b = successor(p, 301);
  const child = createState(p, b);
  child.merge({...child, U: [[0.25]]});
  root.merge({...root, U: [[0.95]]});
  const outcomes = [[b, 0.375], [a, 0.3125], [a, 0.3125]].map(([stateBuf, prob]) => ({stateBuf, prob, terminal: null}));
  t.mock.method(loadNativeCore(), 'stepBattleNative', () => ({outcomes, remainingMass: 0}));
  // Construct a path-level wire record independently of the current writer.
  const record = data => {
    const bytes = JSON.stringify(data), digest = sha256(bytes);
    writeFileSync(join(store.directory, digest + '.json'), bytes);
    return digest;
  };
  const states = [root, child].map(g => record({key: g.key, canonicalHash: g.canonicalHash,
    state: g.stateBuf.toString('base64'), actions1: g.actions1, actions2: g.actions2,
    L: g.directL, U: g.directU, x: g.x, y: g.y}));
  const old = record({parentStateKey: root.key, row: 0, col: 0, remainingMass: 0, outcomes: [
    {probability: 0.375, childKey: child.key}, ...Array(2).fill({probability: 0.3125, unresolved: true}),
  ]});
  writeFileSync(store.manifest, JSON.stringify({version: 8, compat: p.compat, fingerprint: root.fingerprint,
    root: root.key, states, edges: [old], attempts: []}));
  const graph = store.load(p), original = graph.states.get(child.key);
  const widened = decompose(graph, p, graph.root, 0, 0, 2);
  assert.equal(graph.states.get(child.key), original);
  assert.equal(widened.materializedMass, 1);
  assert.equal(widened.unresolvedMass, 0);
  assert.equal(graph.root.U[0][0], 0.71875);
  assert.equal(store.load(p).states.size, 2);
  store.save(graph);
  const loaded = store.load(p);
  assert.deepEqual(loaded.root.directU, root.directU);
  assert.deepEqual(loaded.states.get(child.key).directU, child.directU);
  assert.deepEqual(loaded.root.U, graph.root.U);
  assert.deepEqual(loaded.edges.get(root.key).get('0,0').toJSON(), widened.toJSON());
  const {edges} = JSON.parse(readFileSync(store.manifest));
  assert.equal(edges.length, 1);
  writeFileSync(join(store.directory, edges[0] + '.json'), '{}');
  assert.throws(() => store.load(p), /digest/);
});

test('blocked concrete targets widen 4, 8, 16, 32 across consecutive resumes', t => {
  const p = battle(), store = temporaryStore(t);
  const outcomes = Array.from({length: 48}, (_, i) => ({stateBuf: successor(p, 200 + i), prob: 1 / 48, terminal: null}));
  t.mock.method(loadNativeCore(), 'stepBattleNative', () => ({outcomes, remainingMass: 0}));
  unchangedAdvances(t);
  let keys = [];
  for (const size of [4, 8, 16, 32]) {
    const {report, graph} = runRecursive(p, {checkpoint: store.directory, budgetMs: 1,
      maxOutcomes: 4, maxWidenOutcomes: 32, exploreShare: 0, dwellMs: 1});
    const edge = graph.edges.get(graph.root.key).get('0,0');
    assert.equal(report.widenings, Number(size > 4));
    assert.equal(edge.childKeys.length, size);
    assert.ok(keys.every(key => edge.childKeys.includes(key)));
    keys = edge.childKeys;
    assert.deepEqual(report.rootEdges, [{id: '0,0', children: size, materializedMass: edge.materializedMass,
      unresolvedMass: edge.unresolvedMass, lower: -1, upper: 1}]);
    const restored = store.load(p);
    assert.deepEqual(restored.edges.get(graph.root.key).get('0,0').toJSON(), edge.toJSON());
  }
});

for (const side of ['upper', 'lower']) test(`third decision follows direct work on a witnessed ${side} state`, t => {
  const upper = side === 'upper';
  const p = battle(!upper), store = temporaryStore(t);
  const graph = new LedgerGraph(createState(p));
  // Seed two witnessed states independently. The campaign must open
  // both outgoing edges after probing their respective cells.
  const first = decompose(graph, p, graph.root, 0, 0, 1);
  const child = graph.states.get(first.childKeys[0]);
  const [next] = stepPair(p, child, 0, 0, 1).children.values();
  const game = createState(p, next.stateBuf, next.identity);
  graph.states.set(game.key, game);
  for (const g of [child, game]) g.merge({...g, ...(upper ? {U: [[0.5]]} : {L: [[-0.5]]})});
  graph.recompute();
  store.save(graph);
  unchangedAdvances(t);
  const attach = LedgerGraph.prototype.attach;
  const opened = [];
  t.mock.method(LedgerGraph.prototype, 'attach', function(edge, additions) {
    const key = edge.parentStateKey;
    if (key !== this.root.key) {
      const parent = this.states.get(key);
      assert.ok(upper ? parent.certifiedUpper < 0.999 : parent.certifiedLower > -0.999);
      assert.ok(this.attempts.get(key).direct[side]['0,0']);
      opened.push(key);
    }
    return attach.call(this, edge, additions);
  });
  const {graph: resumed, report} = runRecursive(p, {checkpoint: store.directory, maxDepth: 3,
    side, targets: [0], exploreShare: 0, budgetMs: 20, dwellMs: 1});
  assert.equal(report.deepest, 3);
  assert.deepEqual(opened, [child.key, game.key]);
  assert.equal(resumed.edges.get(game.key).get('0,0').materializedMass, 1);
  assert.equal(upper ? resumed.root.certifiedUpper : resumed.root.certifiedLower, upper ? 0.5 : -0.5);
});

test('a rounded milestone advances directly when repeated child epochs cannot fit a probe', t => {
  const p = prepare(leftoversThreeHKO()), store = temporaryStore(t);
  const root = createState(p), graph = new LedgerGraph(root);
  const child = createState(p, successor(p, 100));
  root.merge({...root, U: [[0.46, -0.5], [-0.5, 0.46]], y: [0.5, 0.5]});
  for (const row of root.rows) for (const col of root.cols) {
    graph.attach(new ChanceLedger({parentStateKey: root.key, row, col, remainingMass: 0,
      outcomes: [{probability: 1, childKey: child.key}]}), new Map([[child.key, child]]));
  }
  store.save(graph);
  let now = 0;
  t.mock.method(performance, 'now', () => now += 0.01);
  const core = loadNativeCore();
  t.mock.method(core, 'advanceSessionNative', id => {
    now += 10;
    return core.snapshotSessionNative(id);
  });
  const {report} = runRecursive(p, {checkpoint: store.directory, side: 'upper', targets: [-0.02],
    exploreShare: 0, budgetMs: 10, dwellMs: 1});
  assert.equal(report.deepest, 1);
  assert.equal(report.advances, 1);
  assert.equal(report.childAdvances, 0);
  assert.equal(report.goals, 1);
  assert.equal(report.target, -0.02);
});

test('recursive CLI and reserved challenger turns use zero-based columns and extended milestones', t => {
  const args = ['--mode', 'recursive', '--cases', 'a_r1'];
  const {options} = parseOptions(args);
  assert.deepEqual(options.targets, [-0.02, -0.04, -0.10, -0.20, -0.30, -0.34, -0.40]);
  assert.deepEqual([options.maxDepth, options.maxWidenOutcomes, options.exploreShare], [4, Number.MAX_SAFE_INTEGER, 0.2]);
  const custom = parseOptions([...args, '--max-depth=3', '--max-widen-outcomes=16',
    '--explore-share=0.5', '--challenger-cols=1']).options;
  assert.deepEqual([custom.maxDepth, custom.maxWidenOutcomes, custom.exploreShare, custom.challengerCols],
    [3, 16, 0.5, [1]]);
  for (const flag of ['--explore-share=-0.1', '--explore-share=1.1', '--challenger-cols=1,1',
    '--challenger-cols=-1', '--max-widen-outcomes=0']) assert.throws(() => parseOptions([...args, flag]), /Invalid/);
  unchangedAdvances(t);
  const {report} = runRecursive(leftoversThreeHKO(), {...custom, maxDepth: 0, budgetMs: 10});
  assert.equal(report.challengerProbes, 5);
  assert.equal(report.advances, 10);
  assert.equal(report.rootGainPerSec, 0);
});

test('focused lower sweep certifies a nontrivial full-column floor on a native battle', () => {
  const {report, graph} = runRecursive(suckerPunchGame(), {side: 'lower', supportRows: [0, 1],
    targets: [-0.98], maxDepth: 0, budgetMs: 2000, enablePrior: false});
  assert.deepEqual(report.uncoveredCols, []);
  assert.ok(report.goals > 0 && report.certifiedLower > -1 && report.rootGainPerSec > 0);
  assert.deepEqual(graph.root.audit().anomalies, []);
});

test('diffuse fanout with negligible coverage at the cap uses direct native probes', t => {
  const p = battle();
  const outcomes = Array.from({length: 128}, (_, i) => ({stateBuf: successor(p, 100 + i), prob: 1 / 128, terminal: null}));
  const steps = t.mock.method(loadNativeCore(), 'stepBattleNative', () => ({outcomes, remainingMass: 0}));
  unchangedAdvances(t);
  const {report} = runRecursive(p, {maxOutcomes: 2, maxWidenOutcomes: 8, budgetMs: 5, dwellMs: 1});
  assert.equal(steps.mock.callCount(), 1);
  assert.equal(report.advances, 5);
  assert.equal(report.childAdvances, 0);
  assert.equal(report.widenings, 0);
  assert.equal(report.rootEdges[0].unresolvedMass, 126 / 128);
});

test('a sub-ulp path breaks a top-K tie by exact mass', t => {
  const p = battle(), root = createState(p);
  const [lighter, heavier] = [300, 301].map(hp => createState(p, successor(p, hp)))
    .sort((a, b) => a.key < b.key ? -1 : 1);
  const outcomes = [[lighter, 0.5], [heavier, 0.5], [heavier, 2 ** -200]]
    .map(([game, prob]) => ({stateBuf: game.stateBuf, prob, terminal: null}));
  t.mock.method(loadNativeCore(), 'stepBattleNative', () => ({outcomes, remainingMass: 0}));
  const {partition, children} = stepPair(p, root, 0, 0, 1);
  assert.deepEqual([...children.keys()], [heavier.key]);
  const edge = new ChanceLedger({parentStateKey: root.key, row: 0, col: 0, ...partition});
  assert.ok(edge.materializedMass > 0.5);
  assert.equal(edge.unresolvedMass, 0.5);
});

test('capped bootstrap and capped direct work unlock a still-trivial child at the next decision', t => {
  const p = battle();
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  const calls = [];
  const session = (ctx, buf) => {
    const game = createState(p, buf);
    return {
      read({focus}) {
        calls.push([game.key, focus.kind]);
        now++;
        return {key: game.key, actions1: game.actions1, actions2: game.actions2, L: game.L, U: game.U,
          focusSatisfied: false, stopReason: 'memory_limit', retainedBytes: 32, advanceSearchMs: 1};
      },
      close() {},
    };
  };
  const {graph, campaign, report} = runRecursive(p, {budgetMs: 9, dwellMs: 3, maxDepth: 2}, session);
  const [child] = graph.edges.get(graph.root.key).get('0,0').childKeys;
  const [grandchild] = graph.edges.get(child).get('0,0').childKeys;
  assert.equal(graph.states.get(child).certifiedUpper, 1);
  const path = calls.filter(([key]) => key !== graph.root.key);
  assert.deepEqual(path.slice(0, 3), [[child, 'root'], [child, 'pair'], [grandchild, 'root']]);
  assert.equal(graph.attempts.get(child).direct.upper['0,0'], true);
  assert.equal(report.bootstraps, 2);
  assert.equal(report.reason, 'stalled');
  assert.equal(report.capStops, calls.length);
  assert.equal(report.funnel[2].pair.memoryLimited, 1);
  assert.equal(report.funnel[1].root.memoryLimited, 1);
  assert.equal(report.funnel[1].pair.memoryLimited, 2);
  const record = campaign.get(graph.root.key).cells.get('0,0').records.get(child);
  assert.equal(record.bootstrapped, true);
  assert.equal(record.completedEpochs, record.nativeSearchMs);
  assert.equal(record.consecutiveIneffective, record.completedEpochs);
  assert.equal(record.requestedImprovement, 0);
  assert.deepEqual(graph.root.audit().anomalies, []);
});

test('automatic previews stop before canonicalization at the raw limit and pins can opt in', t => {
  const p = battle(), root = createState(p);
  const outcomes = [300, 301].map(hp => ({stateBuf: successor(p, hp), prob: 0.5, terminal: null}));
  const steps = t.mock.method(loadNativeCore(), 'stepBattleNative', () => ({outcomes, remainingMass: 0}));
  assert.equal(stepPair(p, root, 0, 0, 1, [], 1), null);
  assert.equal(stepPair(p, root, 0, 0, 1, [], 2).children.size, 1);
  assert.equal(stepPair(p, root, 0, 0).children.size, 2);
  unchangedAdvances(t);
  const opts = {maxRawLeaves: 1, budgetMs: 3, maxDepth: 1, dwellMs: 1};
  const {report, graph} = runRecursive(p, opts);
  assert.equal(report.fanoutSkips, 1);
  assert.equal(report.openings, 0);
  assert.equal(report.funnel[0].pair.attempts, 3);
  assert.equal(steps.mock.callCount(), 4);
  assert.deepEqual(graph.root.audit().anomalies, []);
  const pinned = runRecursive(p, {...opts, pairs: [[0, 0]], focusPairs: 0});
  assert.equal(pinned.report.rootEdges[0].children, 2);
  assert.equal(pinned.report.openings, 1);
  const args = ['--mode=recursive', '--cases=a_r1'];
  assert.equal(parseOptions(args).options.maxRawLeaves, 65536);
  assert.equal(parseOptions([...args, '--max-raw-leaves=64']).options.maxRawLeaves, 64);
  assert.throws(() => parseOptions([...args, '--max-raw-leaves=0']), /Invalid/);
});

test('resuming more used edges than the allowance opens a fresh automatic cell', t => {
  const p = prepare(leftoversThreeHKO()), store = temporaryStore(t);
  const root = createState(p), graph = new LedgerGraph(root);
  for (const row of root.rows) decompose(graph, p, root, row, 1, 1);
  graph.attempts.set(root.key, {lower: {}, upper: {'0,1': 20, '1,1': 20}});
  store.save(graph);
  unchangedAdvances(t);
  const {report, graph: resumed} = runRecursive(p, {checkpoint: store.directory,
    focusPairs: 1, budgetMs: 6, maxDepth: 1, dwellMs: 1, exploreShare: 0});
  assert.equal(report.resumed, true);
  assert.equal(report.openings, 1);
  assert.equal(report.rootEdges.length, 3);
  assert.ok(report.rootEdges.some(edge => edge.id.endsWith(',0')));
  assert.deepEqual(resumed.root.audit().anomalies, []);
  assert.deepEqual(store.load(p).root.U, resumed.root.U);
});

test('widening carries service history forward and an exhausted cap yields direct work', t => {
  const p = battle();
  const outcomes = [300, 301, 302, 303, 304, 305, 306, 307].map(hp =>
    ({stateBuf: successor(p, hp), prob: 1 / 8, terminal: null}));
  t.mock.method(loadNativeCore(), 'stepBattleNative', () => ({outcomes, remainingMass: 0}));
  unchangedAdvances(t);
  const {graph, campaign, report} = runRecursive(p, {
    budgetMs: 5, dwellMs: 1, maxDepth: 1, maxOutcomes: 1, maxWidenOutcomes: 2, exploreShare: 0,
  });
  const edge = graph.edges.get(graph.root.key).get('0,0');
  const service = campaign.get(graph.root.key).cells.get('0,0');
  assert.equal(report.widenings, 1);
  assert.equal(edge.childKeys.length, 2);
  assert.deepEqual(edge.childKeys.map(k => service.records.get(k).lastSelectedEpoch).sort(), [1, 2]);
  assert.equal(report.funnel[0].pair.attempts, 3);
  assert.equal(report.funnel[1].root.attempts, 2);
  assert.deepEqual(edge.bounds(graph.states), [-1, 1]);
});

test('a deadline reached during session setup leaves bootstrap and direct work pending', t => {
  const p = battle();
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  const {graph, campaign, report} = runRecursive(p, {budgetMs: 1}, () => {
    now++;
    return {close() {}};
  });
  const [key] = graph.edges.get(graph.root.key).get('0,0').childKeys;
  const record = campaign.get(graph.root.key).cells.get('0,0').records.get(key);
  assert.equal(report.reason, 'budget');
  assert.equal(report.advances, 0);
  assert.equal(record.completedEpochs, 0);
  assert.equal(record.bootstrapped, false);
  assert.deepEqual(graph.attempts.get(key).direct.upper, {});
  assert.deepEqual(graph.root.audit().anomalies, []);
});

// Keep the native node limit and advance the clock only after real work.
function countNativeAdvances(t) {
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  const core = loadNativeCore(), advance = core.advanceSessionNative;
  t.mock.method(core, 'advanceSessionNative', (...args) => {
    const result = advance(...args);
    now++;
    return result;
  });
}

for (const mode of ['retryable probes', 'node caps']) {
  test('a capped Tackle preview leaves Seismic Toss eligible with ' + mode, t => {
    const p = battle(false, ['Tackle', 'Seismic Toss']);
    if (mode === 'node caps') countNativeAdvances(t);
    else unchangedAdvances(t);
    const {graph, report, campaign} = runRecursive(p, {maxRawLeaves: 1, maxDepth: 2,
      focusPairs: 1, maxNodes: 1, exploreShare: 0, budgetMs: 60, dwellMs: 1});
    const [key] = graph.edges.get(graph.root.key).get('1,0').childKeys;
    assert.ok(campaign.get(key).deferred.has('0,0'));
    assert.equal(graph.attempts.get(key).direct.upper['1,0'], true);
    assert.equal(graph.edges.get(key).get('1,0').materializedMass, 1);
    assert.equal(report.deepest, 2);
    assert.deepEqual(graph.root.audit().anomalies, []);
  });
}

test('a node-limited bootstrap persists through v8 resume and unlocks a pair advance', t => {
  const p = battle(), store = temporaryStore(t);
  countNativeAdvances(t);
  const options = {checkpoint: store.directory, maxNodes: 1, maxDepth: 1, exploreShare: 0, budgetMs: 1};
  const first = runRecursive(p, options);
  const [key] = first.graph.edges.get(first.graph.root.key).get('0,0').childKeys;
  assert.equal(first.report.funnel[1].root.nodeLimited, 1);
  assert.deepEqual(store.load(p).attempts.get(key).bootstrapped, {upper: true, lower: false});
  const second = runRecursive(p, options);
  assert.equal(second.report.resumed, true);
  assert.equal(second.report.funnel[1].pair.nodeLimited, 1);
  assert.equal(second.graph.attempts.get(key).upper['0,0'], 1);
  const lower = runRecursive(p, {...options, side: 'lower', budgetMs: 2});
  assert.equal(lower.report.funnel[1].root.nodeLimited, 1);
  assert.deepEqual(store.load(p).attempts.get(key).bootstrapped, {upper: true, lower: true});
});

test('a deterministic root stops after exhausting unchanged native node caps', t => {
  const p = battle();
  countNativeAdvances(t);
  const {report} = runRecursive(p, {maxDepth: 0, maxNodes: 1, budgetMs: 10});
  assert.equal(report.reason, 'stalled');
  assert.equal(report.funnel[0].pair.nodeLimited, 1);
  assert.equal(report.advances, 1);
  assert.deepEqual([report.certifiedLower, report.certifiedUpper], [-1, 1]);
});

test('lower turns count executed probes and descent through a selected alternative', t => {
  const p = battle(false, ['Tackle', 'Seismic Toss']), store = temporaryStore(t);
  const graph = new LedgerGraph(createState(p));
  const edge = decompose(graph, p, graph.root, 1, 0, 1);
  const child = graph.states.get(edge.childKeys[0]);
  child.merge({...child, L: [[0], [-1]]});
  decompose(graph, p, child, 1, 0, 1);
  graph.attempts.set(child.key, {upper: {}, lower: {'0,0': 1, '1,0': 1},
    direct: {upper: {}, lower: {'0,0': true, '1,0': true}}});
  store.save(graph);
  unchangedAdvances(t);
  const {campaign, report} = runRecursive(p, {checkpoint: store.directory, side: 'lower',
    targets: [0.2], supportRows: [1], maxRawLeaves: 1, maxDepth: 2, dwellMs: 10, budgetMs: 5});
  const policy = campaign.get(child.key);
  assert.ok(policy.deferred.has('0,0'));
  assert.equal(report.funnel[1].pair.attempts, 3);
  assert.equal(report.funnel[2].root.attempts, 1);
  assert.equal(policy.cells.get('1,0').epoch, 1);
  // Both the end-of-epoch ranking and the next visit considered descent.
  assert.equal(report.lowerDiversificationCalls, 2);
  assert.equal(report.alternativeProbes, 0);
  assert.equal(policy.turn, 4);
  assert.equal(policy.lastAlternative, true);
});

test('continuous widening crosses 32 and reuses the canonical plan after a restart', t => {
  const p = battle(), store = temporaryStore(t);
  const outcomes = Array.from({length: 256}, (_, i) => ({
    stateBuf: successor(p, 20 + i), prob: 1 / 256, terminal: null,
  }));
  const steps = t.mock.method(loadNativeCore(), 'stepBattleNative', () => ({outcomes, remainingMass: 0}));
  unchangedAdvances(t);
  const widths = [];
  const replace = LedgerGraph.prototype.refineEdge;
  t.mock.method(LedgerGraph.prototype, 'refineEdge', function(edge, additions) {
    widths.push(edge.childKeys.length);
    return replace.call(this, edge, additions);
  });
  const options = {checkpoint: store.directory, continuous: true, maxDepth: 1, dwellMs: 1, exploreShare: 0};
  runRecursive(p, {...options, budgetMs: 3});
  const {graph, report} = runRecursive(p, {...options, budgetMs: 8});
  assert.equal(report.resumed, true);
  assert.deepEqual(widths.slice(0, 4), [16, 32, 64, 128]);
  assert.equal(steps.mock.callCount(), 1);
  assert.deepEqual(graph.root.audit().anomalies, []);
  assert.equal(graph.edges.get(graph.root.key).get('0,0').materializedMass, 0.5);
});

test('lower projections reuse known tails, favor KOs, then widen into heavy outcomes on resume', t => {
  const team = Array.from({length: 3}, () =>
    ({species: 'Blissey', ability: 'Natural Cure', moves: ['Seismic Toss'], level: 50}));
  const p = prepare(createChampionsModBattle(team, team));
  const graph = new LedgerGraph(createState(p)), store = temporaryStore(t);
  // Native PP, 330 HP. Mock the step distribution and vary bench KOs and active HP.
  function outcome(left, right, prob, hp = 280) {
    const state = decodePersistentState(p.ctx, p.stateBuf);
    state.sides[0].pokemon[0].hp = hp;
    for (const [i, count] of [left, right].entries()) {
      for (const mon of state.sides[i].pokemon.slice(count)) Object.assign(mon, {hp: 0, fainted: true});
    }
    return {prob, stateBuf: encodePersistentState(p.ctx, state), terminal: null};
  }
  const shared = outcome(1, 3, 1 / 64);
  const outcomes = [outcome(3, 3, 24 / 64), outcome(1, 2, 16 / 64), outcome(2, 3, 8 / 64),
    outcome(3, 2, 4 / 64), outcome(2, 2, 3 / 64), outcome(3, 1, 2 / 64), outcome(3, 2, 1 / 64, 230), shared];
  let raw = {outcomes: [{...shared, prob: 1}], remainingMass: 0};
  const steps = t.mock.method(loadNativeCore(), 'stepBattleNative', () => raw);
  const [known] = decompose(graph, p, graph.root, 0, 0, 1).childKeys;
  const {root} = graph;
  root.merge({...root, L: root.rows.map(() => root.cols.map(j => j === 1 ? -1 : -0.9))});
  store.save(graph);
  raw = {outcomes, remainingMass: 5 / 64};
  unchangedAdvances(t);
  const options = {checkpoint: store.directory, side: 'lower', supportRows: [0], maxOutcomes: 2, maxDepth: 1};
  const {graph: opened} = runRecursive(p, {...options, budgetMs: 2});
  const first = opened.edges.get(root.key).get('0,1');
  assert.ok(first.childKeys.includes(known));
  assert.deepEqual(first.childKeys.map(k => opened.states.get(k).alive), [[3, 2], [2, 2], [1, 3]]);
  assert.equal(first.unresolvedMass, 56 / 64);
  const {graph: resumed} = runRecursive(p, {...options, budgetMs: 1});
  const wider = resumed.edges.get(root.key).get('0,1');
  assert.deepEqual(wider.childKeys.map(k => resumed.states.get(k).alive),
    [[3, 3], [3, 2], [2, 2], [3, 1], [1, 3]]);
  assert.equal(wider.unresolvedMass, 30 / 64);
  const full = decompose(resumed, p, resumed.root, 0, 1, 8, 'lower');
  assert.equal(full.unresolvedMass, 5 / 64);
  assert.deepEqual(full.outcomes.map(o => o.probability), outcomes.map(o => o.prob));
  assert.equal(steps.mock.callCount(), 2);
  assert.deepEqual(resumed.root.audit().anomalies, []);
});

test('a known tail in another column costs zero new slots on attachment and refinement', t => {
  const p = prepare(leftoversThreeHKO()), graph = new LedgerGraph(createState(p));
  const buffers = [80, 81, 82, 83].map(hp => successor(p, hp));
  let probabilities;
  t.mock.method(loadNativeCore(), 'stepBattleNative', () => ({
    remainingMass: 0, outcomes: probabilities.map(([i, prob]) => ({stateBuf: buffers[i], prob, terminal: null})),
  }));
  probabilities = [[2, 1]];
  const [shared] = decompose(graph, p, graph.root, 0, 0, 1).childKeys;
  probabilities = [[0, 0.5], [1, 0.25], [2, 0.125], [3, 0.125]];
  const edge = decompose(graph, p, graph.root, 0, 1, 1);
  assert.equal(edge.childKeys.length, 2);
  assert.ok(edge.childKeys.includes(shared));
  assert.equal(edge.materializedMass, 0.625);
  probabilities = [[3, 1]];
  const [extra] = decompose(graph, p, graph.root, 1, 0, 1).childKeys;
  const wider = decompose(graph, p, graph.root, 0, 1, 2);
  assert.ok(wider.childKeys.includes(extra));
  assert.equal(wider.materializedMass, 1);
  assert.equal(graph.states.size, 5);
  assert.deepEqual(graph.root.audit().anomalies, []);
});

test('lower recursion reaches a fourth decision through partial cells and unchanged memory caps', t => {
  const p = battle(true);
  const core = loadNativeCore(), step = core.stepBattleNative;
  t.mock.method(core, 'stepBattleNative', (...args) => {
    const raw = step(...args);
    return {remainingMass: 0.125, outcomes: raw.outcomes.map(o => ({...o, prob: o.prob * 0.875}))};
  });
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  const {graph, report} = runRecursive(p, {side: 'lower', budgetMs: 30, continuous: true}, (_, buf) => {
    const game = createState(p, buf);
    return {
      read() {
        now++;
        return {...game, focusSatisfied: false, stopReason: 'memory_limit', retainedBytes: 1, advanceSearchMs: 1};
      },
      close() {},
    };
  });
  assert.equal(report.deepest, 4);
  assert.equal(report.funnel[4].root.memoryLimited, 1);
  assert.equal(report.partitions, 4);
  assert.deepEqual([report.certifiedLower, report.certifiedUpper], [-1, 1]);
  assert.deepEqual(graph.root.audit().anomalies, []);
});

for (const side of ['lower', 'upper', 'both']) test('continuous CLI uses directional slices for ' + side, t => {
  const args = ['--mode=recursive', '--cases=a_r1', '--continuous', '--side=' + side,
    '--threads=8', '--batch-mib=3584', '--save-every-s=0.002', '--max-depth=0'];
  const {options} = parseOptions(args);
  assert.equal(options.budgetMs, null);
  const p = battle(), store = temporaryStore(t), controller = new AbortController();
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  const progress = [], goals = [];
  const {report} = runRecursive(p, {...options, checkpoint: store.directory,
    signal: controller.signal, onProgress: event => progress.push(event)}, (_, buf, config) => {
    assert.equal(config.threads, 8);
    const game = createState(p, buf);
    return {
      read({focusGoal, maxBytes}) {
        assert.equal(maxBytes, 3584 * 1024 ** 2);
        goals.push(focusGoal.kind);
        if (++now === 5) controller.abort();
        return {...game, focusSatisfied: false, stopReason: 'time', retainedBytes: 1, advanceSearchMs: 1};
      },
      close() {},
    };
  });
  assert.equal(report.reason, 'interrupted');
  assert.deepEqual(progress.map(e => e.elapsedMs), [2, 4, 5]);
  assert.ok(progress.every(e => e.anomalies === 0 && e.delta >= 0));
  assert.deepEqual(goals, Array.from({length: 5}, (_, i) =>
    side === 'lower' || (side === 'both' && i % 2 === 0) ? 'lowerAtLeast' : 'upperAtMost'));
  const restored = store.load(p);
  assert.equal(restored.attempts.get(restored.root.key).turn, 5);
  assert.deepEqual(restored.root.audit().anomalies, []);
});

test('65536 raw paths retain their exact mass when they share a canonical identity', t => {
  const p = battle(), root = createState(p);
  const stateBuf = successor(p, 290);
  const count = parseOptions(['--mode=recursive', '--cases=a_r1']).options.maxRawLeaves;
  const outcomes = Array(count).fill({prob: 1 / count, stateBuf, terminal: null});
  t.mock.method(loadNativeCore(), 'stepBattleNative', () => ({outcomes, remainingMass: 0}));
  const {partition, children} = stepPair(p, root, 0, 0, 8, [], count);
  assert.equal(children.size, 1);
  const edge = new ChanceLedger({parentStateKey: root.key, row: 0, col: 0, ...partition});
  assert.equal(edge.materializedMass, 1);
  const [key] = edge.childKeys;
  const child = {certifiedLower: -0.5, certifiedUpper: 1};
  const states = new Map([[key, child]]);
  assert.deepEqual(edge.bounds(states), [-0.5, 1]);
  child.certifiedLower = 0.5;
  assert.deepEqual(edge.bounds(states), [0.5, 1]);
});
