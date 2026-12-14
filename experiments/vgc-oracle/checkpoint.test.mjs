import {StateLedger} from './ledger.mjs';
import {ChanceLedger} from './chance-ledger.mjs';
import test from 'node:test';
import assert from 'node:assert/strict';
import {mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
import {leftoversThreeHKO, trivialPriorityKO} from '../../dist/src/cases.js';
import {createNativeSession} from '../../dist/src/native/index.js';
import {CheckpointStore, importW10, LedgerGraph} from './checkpoint.mjs';
import {createState, prepare} from './native-state.mjs';
import {decompose} from './recursive.mjs';

function directory(t) {
  const dir = mkdtempSync(join(tmpdir(), 'oracle-store-'));
  t.after(() => rmSync(dir, {recursive: true, force: true}));
  return dir;
}

test('w10 binds the replay bytes and ordered labels and recomputes both endpoints', t => {
  const file = join(directory(t), 'w10.json');
  const {battle} = leftoversThreeHKO();
  const p = prepare(battle);
  const session = createNativeSession(battle);
  const {p1Strategy, p2Strategy} = session.snapshot();
  session.close();
  const labels = a => a.map(s => s.action);
  const data = {fingerprint: p.fingerprint, p1Labels: labels(p1Strategy), p2Labels: labels(p2Strategy),
    L: [[0, -1], [-1, 0]], U: [[1, 0], [0, 1]], y: [0.5, 0.5], certifiedLower: 0, certifiedUpper: 0};
  const write = patch => writeFileSync(file, JSON.stringify({...data, ...patch}));
  write();
  for (const source of [battle, p]) {
    const game = importW10(file, source);
    assert.deepEqual([game.certifiedLower, game.certifiedUpper], [-0.5, 0.5]);
    assert.deepEqual(game.y, data.y);
  }
  for (const patch of [{fingerprint: 'bad'}, {p1Labels: data.p1Labels.toReversed()},
    {p2Labels: data.p2Labels.toReversed()}, {p1Labels: Array(2).fill(data.p1Labels[0])},
    {p2Labels: ['unknown']}, {L: [[1]]}, {L: [[1, Number.MIN_VALUE], [0, 1]]},
    {y: [0, 0]}, {y: undefined}, {certifiedLower: 1}, {certifiedUpper: null}]) {
    write(patch);
    assert.throws(() => importW10(file, p));
  }
});

test('atomic generations rederive parent cells bottom-up and survive interruption before publication', t => {
  const store = new CheckpointStore(directory(t));
  const p = prepare(leftoversThreeHKO());
  const graph = new LedgerGraph(createState(p));
  const {root} = graph;
  const i = root.p1Labels.indexOf('Seismic Toss'), j = root.p2Labels.indexOf('Seismic Toss');
  const edge = decompose(graph, p, root, i, j, 2);
  const [key] = edge.children(graph.states).weights.keys();
  const child = graph.states.get(key);
  const matrix = child.L.map(row => row.map(() => 0));
  child.merge({...child, L: matrix, U: matrix});
  graph.recompute();
  assert.equal(root.directL[i][j], -1);
  assert.equal(root.L[i][j], 0);
  store.save(graph);
  const generation = readFileSync(store.manifest);
  const check = () => {
    const restored = store.load(p);
    assert.equal(restored.states.size, graph.states.size);
    for (const [key, game] of graph.states) {
      for (const name of ['L', 'U', 'x', 'y', 'certifiedLower', 'certifiedUpper', 'stateBuf', 'actions1', 'actions2']) {
        assert.deepEqual(restored.states.get(key)[name], game[name]);
      }
    }
  };
  check();
  graph.attempts.set(key, 1n);
  assert.throws(() => store.save(graph), /BigInt/);
  assert.deepEqual(readFileSync(store.manifest), generation);
  check();
  assert.throws(() => store.load(trivialPriorityKO()), /fingerprint/);
  const manifest = JSON.parse(generation);
  writeFileSync(store.manifest, JSON.stringify({...manifest, version: -1}));
  assert.throws(() => store.load(p), /version/);
  writeFileSync(store.manifest, generation);
  writeFileSync(join(store.directory, manifest.states[0] + '.json'), '{}');
  assert.throws(() => store.load(p), /digest/);
});

test('one child refinement propagates to both parents before the shared root is verified', () => {
  const [root, a, b, child] = [0, 1, 2, 3].map(i => new StateLedger({
    ctxFingerprint: 'aa', canonicalHex: '0' + i, stateBuf: Buffer.from([i]), actions1: ['01'], actions2: ['02'],
  }));
  const graph = new LedgerGraph(root);
  for (const game of [a, b, child]) graph.states.set(game.key, game);
  const attach = (parent, outcomes) => graph.attach(new ChanceLedger({
    parentStateKey: parent.key, row: 0, col: 0, remainingMass: 0, outcomes,
  }));
  const link = game => ({probability: 0.5, childKey: game.key});
  attach(root, [link(a), link(b)]);
  attach(a, [link(child), {probability: 0.5, terminal: -1}]);
  attach(b, [link(child), {probability: 0.5, terminal: 0}]);
  graph.recompute();
  assert.deepEqual([root.certifiedLower, root.certifiedUpper], [-0.75, 0.25]);
  child.merge({...child, L: [[-0.5]], U: [[0]]});
  graph.recompute(new Set([child.key]));
  assert.deepEqual([a.certifiedUpper, b.certifiedUpper], [-0.5, 0]);
  assert.deepEqual([root.certifiedLower, root.certifiedUpper], [-0.5, -0.25]);
});

test('nested self and ancestor outcomes stay unresolved while other leaves propagate', () => {
  const [root, mid, child, sibling] = [0, 1, 2, 3].map(i => new StateLedger({
    ctxFingerprint: 'aa', canonicalHex: '0' + i, stateBuf: Buffer.of(i), actions1: ['01'], actions2: ['02'],
  }));
  const graph = new LedgerGraph(root);
  for (const game of [mid, child, sibling]) graph.states.set(game.key, game);
  const attach = (game, outcomes) => graph.attach(new ChanceLedger({
    parentStateKey: game.key, row: 0, col: 0, remainingMass: 0, outcomes,
  }));
  attach(root, [{probability: 1, childKey: mid.key}]);
  attach(mid, [{probability: 1, childKey: child.key}]);
  const edge = attach(child, [
    {probability: 0.25, childKey: child.key},
    {probability: 0.5, forced: {remainingMass: 0, outcomes: [
      {probability: 0.5, childKey: root.key}, {probability: 0.5, terminal: 1},
    ]}},
    {probability: 0.25, childKey: sibling.key},
  ]);
  assert.deepEqual(edge.childKeys, [sibling.key]);
  assert.deepEqual(edge.outcomes[0], {probability: 0.25, unresolved: true});
  assert.deepEqual(edge.outcomes[1].forced.outcomes[0], {probability: 0.5, unresolved: true});
  sibling.merge({...sibling, L: [[-1]], U: [[-1]]});
  graph.recompute();
  assert.deepEqual([root.certifiedLower, root.certifiedUpper], [-0.5, 0.5]);
});

test('publication verifies a reused orphan before replacing a valid manifest', t => {
  const store = new CheckpointStore(directory(t));
  const p = prepare(leftoversThreeHKO());
  const graph = new LedgerGraph(createState(p));
  store.save(graph);
  const original = readFileSync(store.manifest);
  graph.root.merge({...graph.root, L: [[0, 0], [0, 0]]});
  store.save(graph);
  const [orphan] = JSON.parse(readFileSync(store.manifest)).states;
  writeFileSync(store.manifest, original);
  writeFileSync(join(store.directory, orphan + '.json'), '{}');
  assert.throws(() => store.save(graph), /digest/);
  assert.deepEqual(readFileSync(store.manifest), original);
  assert.deepEqual(store.load(p).root.L, [[-1, -1], [-1, -1]]);
});
