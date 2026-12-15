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
  const data = {compat: p.compat, fingerprint: p.fingerprint, p1Labels: labels(p1Strategy), p2Labels: labels(p2Strategy),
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

test('a saved mixed witness is verified against derived cells before its parent is restored', t => {
  const store = new CheckpointStore(directory(t));
  const p = prepare(leftoversThreeHKO()), graph = new LedgerGraph(createState(p));
  const {root} = graph;
  const i = root.p1Labels.indexOf('Seismic Toss'), j = root.p2Labels.indexOf('Seismic Toss');
  const [key] = decompose(graph, p, root, i, j, 2).childKeys;
  const child = graph.states.get(key);
  // Column 0 alone beats the saved mixture on direct evidence. The two
  // partitions complete [[0.5, -0.25], [-0.5, 0.25]] with value zero.
  const y = [1 / 3, 2 / 3];
  child.merge({...child, U: [[0.5, 1], [-0.5, 1]], y: [1, 0]});
  for (const row of child.rows) {
    graph.attach(new ChanceLedger({parentStateKey: key, row, col: 1, remainingMass: 0, outcomes: [
      {probability: 0.25, terminal: row ? 1 : -1}, {probability: 0.75, terminal: 0},
    ]}));
  }
  child.verify({y});
  graph.recompute();
  assert.equal(root.U[i][j], 0);
  store.save(graph);
  const restored = store.load(p);
  assert.deepEqual(restored.states.get(key).y, y);
  assert.equal(restored.states.get(key).certifiedUpper, 0);
  assert.equal(restored.root.U[i][j], 0);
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

test('atomic refinement guards all ancestors of shared children before inserting dependencies', () => {
  const [root, a, b, shared, child, extra] = [0, 1, 2, 3, 4, 5].map(i => new StateLedger({
    ctxFingerprint: 'aa', canonicalHex: '0' + i, stateBuf: Buffer.of(i), actions1: ['01'], actions2: ['02'],
  }));
  const graph = new LedgerGraph(root);
  for (const game of [a, b, shared, child]) graph.states.set(game.key, game);
  const edge = (parent, outcomes) => new ChanceLedger({
    parentStateKey: parent.key, row: 0, col: 0, remainingMass: 0, outcomes,
  });
  const link = (game, probability = 1) => ({childKey: game.key, probability});
  graph.attach(edge(root, [link(a, 0.5), link(b, 0.5)]));
  for (const game of [a, b]) graph.attach(edge(game, [link(shared)]));
  const first = graph.attach(edge(shared, [link(child, 0.25), {probability: 0.75, unresolved: true}]));
  const additions = new Map([[extra.key, extra]]);
  assert.throws(() => graph.refineEdge(edge(shared, [link(extra)]), additions), /child/);
  assert.equal(graph.edges.get(shared.key).get('0,0'), first);
  assert.equal(graph.states.size, 5);
  const second = graph.refineEdge(edge(shared, [link(child, 0.25), link(extra, 0.25),
    ...[root, a, b, shared].map(g => link(g, 0.125))]), additions);
  assert.equal(second.unresolvedMass, 0.5);
  assert.deepEqual(second.childKeys, [child.key, extra.key]);
  assert.equal(graph.states.get(child.key), child);
  const tail = graph.attach(edge(extra, [link(root)]));
  assert.equal(tail.unresolvedMass, 1);
  child.merge({...child, L: [[1]]});
  extra.merge({...extra, L: [[1]]});
  graph.recompute(new Set([child.key, extra.key]));
  assert.equal(root.certifiedLower, 0);
});

test('only owned immutable partitions can be checked and published', () => {
  const root = new StateLedger({ctxFingerprint: 'aa', canonicalHex: '00', stateBuf: Buffer.of(0),
    actions1: ['01'], actions2: ['02']});
  const graph = new LedgerGraph(root);
  const first = new ChanceLedger({parentStateKey: root.key, row: 0, col: 0, remainingMass: 0,
    outcomes: [{probability: 1, unresolved: true}]});
  let reads = 0;
  const fake = Object.create(ChanceLedger.prototype, {
    ...Object.getOwnPropertyDescriptors(first),
    partition: {get() {
      reads++;
      return reads === 1 ? first.partition : {remainingMass: 0, outcomes: [{probability: 1, terminal: 1}]};
    }},
  });
  assert.throws(() => graph.attach(fake), /Invalid chance ledger/);
  graph.attach(first);
  for (const candidate of [fake, new Proxy(first, {})]) {
    assert.throws(() => first.verifyRefinement(candidate), /Invalid chance ledger/);
    assert.throws(() => graph.refineEdge(candidate), /Invalid chance ledger/);
  }
  assert.equal(reads, 0);
  assert.equal(graph.edges.get(root.key).get('0,0'), first);
  assert.deepEqual(first.bounds(), [-1, 1]);
});

test('a contradictory ancestor rejects the entire initial attachment before publication', () => {
  const [root, mid, leaf] = [0, 1, 2].map(i => new StateLedger({
    ctxFingerprint: 'aa', canonicalHex: '0' + i, stateBuf: Buffer.of(i), actions1: ['01'], actions2: ['02'],
  }));
  const graph = new LedgerGraph(root);
  const attach = (parent, child) => graph.attach(new ChanceLedger({parentStateKey: parent.key,
    row: 0, col: 0, remainingMass: 0, outcomes: [{probability: 1, childKey: child.key}]}),
    new Map([[child.key, child]]));
  root.merge({...root, U: [[0]]});
  leaf.merge({...leaf, L: [[1]]});
  attach(root, mid);
  assert.throws(() => attach(mid, leaf), /intersection/);
  assert.deepEqual([...graph.states.keys()], [root.key, mid.key]);
  assert.deepEqual([...graph.edges.keys()], [root.key]);
  assert.deepEqual([mid.L[0][0], mid.certifiedLower, root.certifiedUpper], [-1, -1, 0]);
  const draw = new ChanceLedger({parentStateKey: mid.key, row: 0, col: 0, remainingMass: 0,
    outcomes: [{probability: 1, terminal: 0}]});
  graph.attach(draw);
  assert.equal(root.certifiedLower, 0);
});

test('a contradictory ancestor rejects the entire refinement before publication', () => {
  const [root, mid, leaf] = [0, 1, 2].map(i => new StateLedger({
    ctxFingerprint: 'aa', canonicalHex: '0' + i, stateBuf: Buffer.of(i), actions1: ['01'], actions2: ['02'],
  }));
  const graph = new LedgerGraph(root);
  graph.states.set(mid.key, mid);
  root.merge({...root, U: [[0]]});
  leaf.merge({...leaf, L: [[1]]});
  const edge = (parent, child) => new ChanceLedger({parentStateKey: parent.key, row: 0, col: 0, remainingMass: 0,
    outcomes: [{probability: 1, ...(child ? {childKey: child.key} : {unresolved: true})}]});
  graph.attach(edge(root, mid));
  const initial = graph.attach(edge(mid));
  graph.recompute();
  assert.throws(() => graph.refineEdge(edge(mid, leaf), new Map([[leaf.key, leaf]])), /intersection/);
  assert.equal(graph.edges.get(mid.key).get('0,0'), initial);
  assert.equal(graph.states.size, 2);
  assert.deepEqual([mid.L[0][0], mid.certifiedLower, root.certifiedUpper], [-1, -1, 0]);
});

test('hot saves reuse verified digests and cold leaf matrices reload on demand', t => {
  const p = prepare(leftoversThreeHKO()), graph = new LedgerGraph(createState(p));
  const edge = decompose(graph, p, graph.root, 0, 0, 1);
  const dir = directory(t);
  new CheckpointStore(dir, 1).save(graph);
  const store = new CheckpointStore(dir, 1);
  const loaded = store.load(p);
  const reads = t.mock.method(store, 'readRecord');
  store.save(loaded);
  store.save(loaded);
  assert.equal(reads.mock.callCount(), 0);
  const leaf = loaded.states.get(edge.childKeys[0]);
  assert.deepEqual(leaf.L, [[-1, -1], [-1, -1]]);
  assert.equal(reads.mock.callCount(), 1);
  leaf.merge({...leaf, L: [[0, 0], [-1, -1]]});
  loaded.recompute(new Set([leaf.key]));
  store.save(loaded);
  assert.equal(reads.mock.callCount(), 1);
  assert.deepEqual(store.load(p).states.get(leaf.key).directL[0], [0, 0]);
});

test('resume requires matching engine bytes and replay fingerprint', t => {
  const p = prepare(leftoversThreeHKO()), store = new CheckpointStore(directory(t));
  store.save(new LedgerGraph(createState(p)));
  const m = JSON.parse(readFileSync(store.manifest));
  assert.equal(m.version, 8);
  assert.equal(m.compat, p.compat);
  writeFileSync(store.manifest, JSON.stringify({...m, compat: 'unrelated-build'}));
  assert.throws(() => store.load(p), /compatibility/);
});
