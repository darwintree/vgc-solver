import test from 'node:test';
import assert from 'node:assert/strict';
import {TransitionWeights} from '../../dist/src/analysis/certificate-math.js';
import {ChanceLedger} from './chance-ledger.mjs';
import {childTargets} from './recursive.mjs';

const chance = (outcomes, remainingMass = 0, row = 0) =>
  new ChanceLedger({parentStateKey: 'parent', row, col: 0, outcomes, remainingMass});
const child = (certifiedLower, certifiedUpper) => ({certifiedLower, certifiedUpper});

test('draws consume full mass and both explicit and unmaterialized unknowns stay adverse', () => {
  const edge = chance([{probability: 0.5, terminal: 0}, {probability: 0.25, terminal: 1},
    {probability: 0.125, unresolved: true}], 0.125);
  const [l, u] = edge.bounds(new Map());
  assert.equal(edge.remainingMass, 0.125);
  assert.ok(l <= 0 && l > -1e-8 && u >= 0.5 && u < 0.50000001);
  assert.deepEqual(chance([{probability: 1, terminal: 0}]).bounds(), [0, 0]);
  assert.deepEqual(chance([], 1).bounds(), [-1, 1]);
});

test('subnormal branches are unknown even when labelled terminal', () => {
  const edge = chance([{probability: 1, terminal: 0}, {probability: Number.MIN_VALUE, terminal: 1}]);
  const [l, u] = edge.bounds();
  assert.ok(l <= -(2 ** -1022) && u >= 2 ** -1022);
  assert.equal(edge.outcomes[1].probability, Number.MIN_VALUE);
});

test('raw and normalized evaluations are enclosed for both signs and either mass error', () => {
  for (const terminal of [-1, 1]) for (const delta of [2 ** -32, -(2 ** -32)]) {
    const outcomes = [{probability: 0.5, terminal}, {probability: 0.5 + delta, terminal: 0}];
    const acc = new TransitionWeights(outcomes).accumulator();
    acc.add(0, terminal, terminal);
    acc.add(1, 0, 0);
    const [a, b] = acc.bounds(), [l, u] = chance(outcomes).bounds();
    assert.ok(l <= Math.min(a, terminal / 2) && u >= Math.max(b, terminal / 2));
    assert.ok(u - l < 1e-9);
  }
});

test('malformed and incomplete partitions fail closed', () => {
  for (const probability of [0, -0.5, Infinity, NaN, 0.9, 1.1]) {
    assert.throws(() => chance([{probability, terminal: 1}]));
  }
  for (const entry of [{terminal: 2}, {terminal: null}, {childKey: ''}, {unresolved: false},
    {terminal: 0, childKey: 'state'}, {forced: {outcomes: [], remainingMass: 0}}]) {
    assert.throws(() => chance([{probability: 1, ...entry}]));
  }
  for (const r of [-1, Infinity, NaN, 0.2]) assert.throws(() => chance([{probability: 1, terminal: 0}], r));
});

test('one shared child has separate residual targets and immutable sibling weights', () => {
  const states = new Map([['k', child(-1, 1)], ['s', child(0, 0)]]);
  const entries = [{probability: 0.75, childKey: 'k'}, {probability: 0.25, childKey: 's'}];
  const a = chance(entries), b = chance([{probability: 0.5, childKey: 'k'}, {probability: 0.5, terminal: -1}], 0, 1);
  const target = e => childTargets(e, states, 'upper', -0.375)[0].threshold;
  assert.equal(target(a), -0.5);
  assert.equal(target(b), 0.25);
  assert.equal(childTargets(a, states, 'lower', 0.375)[0].threshold, 0.5);
  entries[0].probability = 1;
  assert.throws(() => { a.outcomes[1].probability = 0.5; });
  assert.throws(() => { a.col = 1; });
  states.set('k', child(-0.5, 0));
  assert.deepEqual(a.bounds(states), [-0.375, 0]);
  assert.deepEqual(b.bounds(states), [-0.75, -0.5]);
});

test('nested conditionals retain their own unresolved reserves', () => {
  const edge = chance([{probability: 0.5, terminal: -1}, {probability: 0.5, forced: {
    outcomes: [{probability: 0.5, terminal: 1}], remainingMass: 0.5,
  }}]);
  const [l, u] = edge.bounds();
  assert.ok(l <= -0.5 && l > -0.500001);
  assert.equal(u, 0);
});

test('only own outcome variants contribute evidence and dependencies', () => {
  Object.defineProperty(Object.prototype, 'terminal', {value: 1, configurable: true});
  try {
    const edge = chance([{probability: 1, unresolved: true}]);
    assert.deepEqual(edge.bounds(), [-1, 1]);
    assert.deepEqual(edge.childKeys, []);
  } finally {
    delete Object.prototype.terminal;
  }
  const leaf = Object.assign(Object.create({forced: {}, childKey: 'other'}), {probability: 1, terminal: 0});
  assert.deepEqual(chance([leaf]).bounds(), [0, 0]);
});
