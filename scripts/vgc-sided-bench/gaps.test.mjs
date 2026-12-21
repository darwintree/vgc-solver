import assert from 'node:assert/strict';
import {test} from 'node:test';
import {rankCells} from './gaps.mjs';

const w = 2 ** 32;

test('rank original P1,P2 indices using both distributions and the transposed P2 prices', () => {
  const report = {
    sides: [
      {rows: [2, 0], scores: [[0.25, 0.5], [0.5, 0]]},
      {rows: [1, 0], scores: [[0.5, 0, 0.5], [0.25, 0, 0.25]]},
    ],
    witnesses: [{weightUnits: [w / 4, 3 * w / 4]}, {weightUnits: [w / 2, w / 2]}],
  };
  // The top two contributions exclude a further 1/16 from (2,0).
  assert.deepEqual(rankCells(report, 2), {
    weightedGap: 11 / 32,
    cells: [
      {cell: [0, 1], probability: 3 / 8, lower: 0, upper: 0.5, contribution: 3 / 16},
      {cell: [0, 0], probability: 3 / 8, lower: 0.5, upper: 0.75, contribution: 3 / 32},
    ],
  });
});

test('a pure price between Q32 points gives a conservative gap and excludes unused actions', () => {
  const report = {
    sides: [
      {rows: [0, 1], scores: [[0], [0.5 / w]]},
      {rows: [0], scores: [[0, 0.75]]},
    ],
    witnesses: [{weightUnits: [0, w]}, {weightUnits: [w]}],
  };
  const {cells, weightedGap} = rankCells(report, 4);
  assert.deepEqual(cells.map(c => c.cell), [[1, 0]]);
  assert.equal(weightedGap, 0.25 - 1 / w);
  assert.equal(cells[0].contribution, weightedGap);
  assert.throws(() => rankCells(report, 0), /positive integer/);
});

test('exact integer weights break a tie that floating-point products round away', () => {
  // With k = w/2 the products before the common P2 weight are
  // (k-1)(k+2) and (k+1)k. They differ by two units above 2^62.
  const report = {
    sides: [
      {rows: [0, 1], scores: [[0.5, 0.5 - 2 / w], [0.5, 0.5]]},
      {rows: [0, 1], scores: [[0.5, 0], [0, 0.5]]},
    ],
    witnesses: [{weightUnits: [w / 2 - 1, w / 2 + 1]}, {weightUnits: [w / 2, w / 2]}],
  };
  assert.deepEqual(rankCells(report, 2).cells.map(c => c.cell), [[1, 0], [0, 1]]);
});
