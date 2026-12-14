import test from 'node:test';
import assert from 'node:assert/strict';
import {RootLedger, StateLedger} from './ledger.mjs';

function snapshot(L, U = L) {
  return {
    fingerprint: 'state',
    p1Strategy: L.map((_, i) => ({action: `r${i}`})),
    p2Strategy: L[0].map((_, j) => ({action: `c${j}`})),
    payoffMatrixLower: L, payoffMatrixUpper: U,
  };
}

function game(L, U) {
  const s = snapshot(L, U);
  const ledger = new RootLedger(s);
  ledger.merge(s);
  return ledger;
}

test('intersection retains all direct and incidental improvements across sessions', () => {
  const first = snapshot([[-1, 0], [-1, -1]], [[1, 1], [0.5, 1]]);
  const g = new RootLedger(first);
  assert.deepEqual(g.L, [[-1, -1], [-1, -1]]);
  assert.deepEqual(g.U, [[1, 1], [1, 1]]);
  assert.equal(g.merge(first).changed, 2);
  const second = snapshot([[-0.5, -1], [0, -1]], [[0.5, 0.75], [1, 0]]);
  assert.deepEqual(g.merge(second), {changed: 4, reductions: [0.5, 1.25]});
  assert.deepEqual(g.L, [[-0.5, 0], [0, -1]]);
  assert.deepEqual(g.U, [[0.5, 0.75], [0.5, 0]]);
  assert.equal(g.merge(first).changed, 0);
  assert.equal(g.improved.size, 4);
});

test('mismatched fingerprint, either action order and malformed shapes fail closed', () => {
  const s = snapshot([[0, 1], [1, 0]]);
  const g = new RootLedger(s);
  assert.throws(() => g.merge({...s, fingerprint: 'other'}), /fingerprint/);
  for (const side of ['p1Strategy', 'p2Strategy']) {
    assert.throws(() => g.merge({...s, [side]: s[side].toReversed()}), /action/);
    assert.throws(() => g.merge({...s, [side]: s[side].slice(1)}), /action/);
  }
  assert.throws(() => g.merge({...s, payoffMatrixLower: [[0]]}), /Row count/);
  assert.throws(() => g.merge({...s, payoffMatrixUpper: [[0, 1], [0]]}), /Column count/);
});

test('invalid intervals and contradictory evidence fail atomically', () => {
  const g = game([[-1, 0]], [[1, 0.5]]);
  for (const bad of [NaN, -Infinity, Infinity, 1.00000000000001, -1.001]) {
    assert.throws(() => g.merge(snapshot([[0, bad]], [[0, 1]])), /Invalid bounds/);
    assert.throws(() => g.merge(snapshot([[0, -1]], [[0, bad]])), /Invalid bounds/);
  }
  for (const [l, u] of [[0.2, 0.1], [0.5 + 2e-12, 1], [-1, -0.1]]) {
    assert.throws(() => g.merge(snapshot([[0, l]], [[0, u]])), /Empty intersection/);
  }
  assert.deepEqual(g.L, [[-1, 0]]);
  assert.deepEqual(g.U, [[1, 0.5]]);
  assert.throws(() => g.merge(snapshot([[-1, 0.5 + 1e-13]], [[1, 1]])), /Empty intersection/);
  assert.deepEqual(g.L, [[-1, 0]]);
  assert.deepEqual(g.audit().anomalies, []);
});

test('outward binary64 expectations enclose 1/3 after exact normalization', () => {
  const y = [1 / 3, 1 / 3, 1 / 3];
  const g = game([[1, 0, 0], [0, 1, 0], [0, 0, 1]]);
  g.verify({x: y, y});
  assert.equal(g.certifiedLower, 1 / 3);
  assert.equal(g.certifiedUpper, 0.33333333333333337);
  assert.deepEqual(g.audit().anomalies, []);
  g.verify({x: [1, 0, 0], y: [1, 0, 0]});
  g.solveFull();
  assert.equal(g.certifiedLower, 1 / 3);
  assert.equal(g.certifiedUpper, 0.33333333333333337);
  for (const invalid of [[], [0, 0, 0], [NaN, 1, 0], [-0.01, 1, 0.01], [1, 0]]) {
    assert.throws(() => g.verify({x: invalid}), /weights/);
    assert.throws(() => g.verify({y: invalid}), /weights/);
  }
});

test('a restricted escape proves infeasibility only on the chosen columns', () => {
  const g = game([[1, -1, -1], [-1, 1, -1]]);
  const d = g.restricted([1, 0], -0.25);
  assert.equal(d.status, 'infeasible');
  assert.deepEqual(d.x, [0.5, 0.5]);
  assert.equal(d.a, 0);
  assert.equal(d.b, 0);
  g.verify(d);
  g.solveFull();
  assert.equal(g.certifiedLower, -1);
  assert.equal(g.certifiedUpper, -1);
  assert.equal(g.restricted([2], -1).status, 'achieved');
  assert.throws(() => g.restricted([], 0), /support/);
  assert.throws(() => g.restricted([1, 1], 0), /support/);
  assert.equal(game([[-1]], [[1]]).restricted([0], 0).status, 'insufficient');
});

test('full opposing replies include unknown rows and columns with zero own weight', () => {
  const g = game([[0, -1], [-1, -1]], [[0, 1], [1, 1]]);
  g.verify({x: [1, 0], y: [1, 0]});
  assert.equal(g.certifiedLower, -1);
  assert.equal(g.certifiedUpper, 1);
  g.merge(snapshot([[0, 0], [-1, -1]], [[0, 1], [0, 1]]));
  g.verify({x: [1, 0], y: [1, 0]});
  assert.equal(g.certifiedLower, 0);
  assert.equal(g.certifiedUpper, 0);
});

test('weighted deficits give sufficient single-cell cutoffs and guard zero mass', () => {
  const g = game([[-1, -1, -1], [-1, -1, -1]], [[1, 0, 1], [-1, 0, 1]]);
  const y = [0.25, 0.75, 0];
  const [open, closed] = g.weightedRows(y, 0);
  assert.equal(open.qU, 0.25);
  assert.equal(open.qL, -1);
  assert.equal(open.deficit, 0.25);
  assert.equal(open.thresholds[0], 0);
  assert.ok(open.thresholds[1] <= -1 / 3 && open.thresholds[1] > -0.334);
  assert.equal(open.thresholds[2], null);
  assert.equal(closed.deficit, 0);
  assert.equal(closed.qU, -0.25);
  g.merge(snapshot(g.L, [[1, open.thresholds[1], 1], [-1, 0, 1]]));
  assert.equal(g.weightedRows(y, 0)[0].deficit, 0);
});

for (const [name, matrix, value] of [
  ['matching pennies', [[1, -1], [-1, 1]], 0],
  ['cyclic game', [[0, -1, 1], [1, 0, -1], [-1, 1, 0]], 0],
  ['negative anti-diagonal', [[1, 1, -1], [1, -1, 1], [-1, 1, 1]], 1 / 3],
]) {
  test(`${name} requires a shared witness across every row`, () => {
    const g = game(matrix);
    assert.ok(g.U.every(row => Math.min(...row) === -1));
    assert.equal(g.restricted(g.cols, -0.5).status, 'infeasible');
    g.solveFull();
    assert.ok(g.certifiedLower <= value && g.certifiedUpper >= value);
    assert.ok(g.certifiedUpper - g.certifiedLower < 1e-12);
    assert.ok(g.y.every(w => w > 0));
    assert.equal(g.audit().pureUpper, 1);
    assert.deepEqual(g.audit().anomalies, []);
  });
}

test('canonical ledgers bind ordered bytes and verify the incumbent after incidental refinements', () => {
  const options = {ctxFingerprint: 'aa', canonicalHex: 'abcd', canonicalHash: '0'.repeat(16),
    stateBuf: Buffer.from([1]), actions1: ['01', '02'], actions2: ['03', '04']};
  const g = new StateLedger(options);
  assert.notEqual(new StateLedger({...options, ctxFingerprint: 'bb'}).key, g.key);
  assert.notEqual(new StateLedger({...options, canonicalHex: 'abce'}).key, g.key);
  const s = {...options, key: g.key, L: [[0, -1], [-1, 0]], U: [[1, 0], [0, 1]],
    x: [0.5, 0.5], y: [0.5, 0.5]};
  g.merge(s);
  assert.deepEqual([g.certifiedLower, g.certifiedUpper], [-0.5, 0.5]);
  g.merge({...s, L: [[0.25, -1], [-0.5, 0.5]], U: [[0.5, 0], [0, 0.5]], x: [1, 0], y: [0, 1]});
  assert.deepEqual([g.certifiedLower, g.certifiedUpper], [-0.25, 0.25]);
  assert.deepEqual([g.x, g.y], [s.x, s.y]);
  for (const patch of [{key: 'invalid'}, {actions1: ['02', '01']}, {actions2: ['04', '03']},
    {U: [[1, 0], [0, 0.5 - Number.EPSILON]]}, {x: [0, 0]}]) {
    assert.throws(() => g.merge({...s, ...patch}));
  }
  assert.deepEqual(g.directU, [[0.5, 0], [0, 0.5]]);
});

test('matrix intersections, direct records and witnesses use one owned snapshot', () => {
  function guarded(values) {
    const array = [];
    values.forEach((value, i) => {
      let read = false;
      Object.defineProperty(array, i, {get() {
        assert.equal(read, false);
        read = true;
        return value;
      }});
    });
    return array;
  }
  const g = new StateLedger({ctxFingerprint: 'aa', canonicalHex: 'aa', stateBuf: Buffer.of(0),
    actions1: ['01', '02'], actions2: ['03', '04']});
  const L = [[0, -1], [-1, 0]], U = [[1, 0], [0, 1]], weights = [0.5, 0.5];
  const matrix = values => guarded(values.map(guarded));
  g.merge({...g, L: matrix(L), U: matrix(U), x: guarded(weights), y: guarded(weights)}, true);
  assert.deepEqual([g.L, g.U, g.directL, g.directU], [L, U, L, U]);
  assert.deepEqual([g.x, g.y], [weights, weights]);
  assert.deepEqual([g.certifiedLower, g.certifiedUpper], [-0.5, 0.5]);
  const root = game(L, U);
  root.verify({x: guarded(weights), y: guarded(weights)});
  assert.deepEqual([root.x, root.y], [weights, weights]);
  assert.deepEqual(root.audit().anomalies, []);
});
