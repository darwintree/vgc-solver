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
function battle(faster = false) {
  const mon = nature => ({species: 'Blissey', ability: 'Natural Cure', moves: ['Seismic Toss'], nature, level: 50});
  const slow = [mon('Quiet')], fast = [mon('Timid')];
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

test('v1 path checkpoint widens on resume, preserving original state, direct evidence and digest checks', t => {
  const p = battle(), root = createState(p), store = temporaryStore(t);
  const a = successor(p, 300), b = successor(p, 301);
  const child = createState(p, b);
  child.merge({...child, U: [[0.25]]});
  root.merge({...root, U: [[0.95]]});
  const outcomes = [[b, 0.375], [a, 0.3125], [a, 0.3125]].map(([stateBuf, prob]) => ({stateBuf, prob, terminal: null}));
  t.mock.method(loadNativeCore(), 'stepBattleNative', () => ({outcomes, remainingMass: 0}));
  // Construct the ea22784 wire format independently of the current writer.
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
  writeFileSync(store.manifest, JSON.stringify({version: 1, fingerprint: root.fingerprint,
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

for (const side of ['upper', 'lower']) test(`third decision requires a nontrivial ${side} witness and direct attempts`, t => {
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
  assert.deepEqual([options.maxDepth, options.maxWidenOutcomes, options.exploreShare], [2, 32, 0.2]);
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
