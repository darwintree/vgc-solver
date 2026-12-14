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

test('capacity ranks open children, breaking ties by mass and yielding on stalls', () => {
  const states = new Map([
    ['tail', {certifiedLower: -1, certifiedUpper: 1}],
    ['heavy', {certifiedLower: -0.25, certifiedUpper: 0.25}],
    ['wide', {certifiedLower: -1, certifiedUpper: 1}],
  ]);
  const edge = new ChanceLedger({parentStateKey: 'root', row: 0, col: 0, remainingMass: 0,
    outcomes: [{childKey: 'tail', probability: 0.125}, {childKey: 'heavy', probability: 0.5},
      {childKey: 'wide', probability: 0.375}]});
  for (const side of ['upper', 'lower']) {
    const stalled = new Set();
    assert.deepEqual(childTargets(edge, states, side, 0).map(t => t.key), ['wide', 'heavy', 'tail']);
    for (const n of [0, 1, 2]) assert.equal(selectChild(edge, states, side, 0, n, stalled).key, 'wide');
    stalled.add('wide');
    assert.equal(selectChild(edge, states, side, 0, 3, stalled).key, 'heavy');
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
    return selectChild(edge, states, 'upper', 0, visits, new Set());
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
    budgetMs: 12000, dwellMs: 3000, bootstrapMs: 25, sliceMs: 10, batchMiB: 32, maxNodes: 1000});
  assert.deepEqual([...graph.edges.get(graph.root.key).keys()], pairs.map(p => p.join(',')));
  assert.equal(report.deepest, 1);
  assert.equal(report.bootstraps, 4);
  assert.equal(report.childAdvances, 12);
  assert.equal(report.childSessions, 4);
  assert.equal(saves.mock.callCount(), 2);
  const bootstrap = encodeAdvanceOptions({focus: {kind: 'root'}, maxSearchMs: 25,
    maxNodes: 1000, maxBytes: 32 * 1024 ** 2});
  for (let i = 0; i < 12; i += 3) {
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

test('Turn 5 w10 continuation probes a witnessed Turn 6 cell before Turn 7 and resumes in upper mode', t => {
  const dir = tmp(t), file = join(dir, 'w10.json'), id = '2700441321_r4';
  const replay = loadReplayCase(id), p = prepare(replay), root = createState(p);
  const {fingerprint, p1Labels, p2Labels, L, U, y, certifiedLower, certifiedUpper} = root;
  writeFileSync(file, JSON.stringify({fingerprint, p1Labels, p2Labels, L, U, y, certifiedLower, certifiedUpper}));
  const args = ['--mode', 'recursive', '--cases', id, '--budget-ms', '700', '--batch-mib', '96',
    '--enable-prior', 'false', '--bootstrap-ms', '75', '--slice-ms', '10', '--dwell-ms', '140',
    '--threads', '1', '--max-depth', '2', '--max-outcomes', '1', '--focus-pairs', '1', '--checkpoint', dir];
  const {options} = parseOptions([...args, '--import-w10', file, '--side', 'lower',
    '--support-rows', '0,1', '--targets', '0.99']);
  const attach = LedgerGraph.prototype.attach;
  t.mock.method(LedgerGraph.prototype, 'attach', function(edge) {
    if (edge.parentStateKey !== this.root.key) {
      const parent = this.states.get(edge.parentStateKey);
      assert.ok(parent.certifiedLower > -0.999);
      assert.ok(this.attempts.get(parent.key).direct.lower[edge.row + ',' + edge.col]);
    }
    return attach.call(this, edge);
  });
  const {graph, report} = runRecursive(id, options);
  assert.equal(report.rootTurn, 5);
  assert.equal(report.deepest, 2);
  assert.ok(report.goals > 0);
  assert.ok(report.bootstraps > 0);
  assert.ok(report.childAdvances > report.childSessions);
  let parent = graph.root;
  for (const turn of [6, 7]) {
    const [edge] = graph.edges.get(parent.key).values();
    const [key] = edge.children(graph.states).weights.keys();
    const child = graph.states.get(key);
    const state = decodePersistentState(p.ctx, child.stateBuf);
    assert.equal(state.phase.kind, 'turn', String(turn));
    const direct = stepBattleNative(p.ctxBuf, parent.stateBuf, Buffer.from(parent.actions1[edge.row], 'hex'),
      Buffer.from(parent.actions2[edge.col], 'hex'));
    assert.ok(direct.outcomes.some(o => o.stateBuf.equals(child.stateBuf)));
    parent = child;
  }
  t.mock.restoreAll();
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
  const args = ['--cases', 'a_r1', '--mode', 'recursive', '--side', 'lower'];
  const {options: defaults} = parseOptions(args);
  assert.deepEqual([defaults.bootstrapMs, defaults.dwellMs, defaults.sliceMs], [2500, 5000, 350]);
  const {options} = parseOptions([...args, '--focus-pairs', '1,0;0,1', '--targets=-0.8,-0.6']);
  assert.deepEqual(options.pairs, [[1, 0], [0, 1]]);
  for (const arg of ['--bootstrap-ms=0', '--dwell-ms=-1', '--max-depth=-1', '--max-outcomes=0', '--support-rows=0,0', '--targets=0,-0.5', '--focus-pairs=0,2,3']) {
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
