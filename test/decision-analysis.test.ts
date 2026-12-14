import * as assert from 'node:assert/strict';
import {test} from 'node:test';
import {analyzeBoundedResult, type DecisionInput} from '../src/analysis/decision-analysis';
import {BoundedSolver} from '../src/bounded-solver';
import {createChampionsModBattle} from '../src/engine/ruleset';
import {solveZeroSumMatrix} from '../src/matrix-game';
import {nativeEngineInfo} from '../src/native';

function exact(matrix: number[][], overrides: Partial<DecisionInput> = {}) {
  const {value, p1, p2} = solveZeroSumMatrix(matrix);
  return analyzeBoundedResult({
    payoffMatrixLower: matrix, payoffMatrixUpper: matrix, lowerBound: value, upperBound: value,
    p1Strategy: p1, p2Strategy: p2, ...overrides,
  });
}

const pennies = [[1, -1], [-1, 1]];

test('matching pennies requires mixing despite every pure action losing one unit', () => {
  const a = exact(pennies, {lowerBound: 0, upperBound: 0, p1Strategy: [0.5, 0.5], p2Strategy: [0.5, 0.5]});
  assert.equal(a.p1WitnessLower, 0);
  assert.equal(a.p2WitnessUpper, 0);
  assert.deepEqual(a.expectedScoreInterval, {lowerBound: 0.5, upperBound: 0.5, width: 0});
  for (const action of [...a.p1Actions, ...a.p2Actions]) {
    assert.equal(action.pureSuboptimal, true);
    assert.equal(action.status, 'pure_suboptimal');
    assert.equal(action.excludedFromEquilibrium, false);
    assert.equal(action.equilibriumProbUpperBound, 1);
    assert.deepEqual(action.regretInterval, {lowerBound: 1, upperBound: 1, width: 0});
  }
});

test('duplicate and weakly dominated strategies can have full equilibrium weight', () => {
  const a = exact([[0, 0, 0], [0, 0, 0], [0, 0, 1]], {
    p1Strategy: [1, 0, 0], p2Strategy: [0, 1, 0],
  });
  for (const row of a.p1Actions) {
    assert.equal(row.strictDominance, null);
    assert.equal(row.status, 'guaranteed_safe');
    assert.equal(row.equilibriumProbUpperBound, 1);
  }
  assert.equal(a.p1Summary.guaranteedSafeCount, 3);
  assert.equal(a.p2Summary.excludedCount, 0);
  assert.equal(a.p2Actions[2].pureSuboptimal, true);
  assert.equal(a.p2Actions[2].strictDominance, null);
});

test('flat root still yields pair intervals and conditional counterplay in both directions', () => {
  const a = analyzeBoundedResult({
    payoffMatrixLower: [[-1, 0.5, -1], [-1, -1, -1], [-1, -1, -1]],
    payoffMatrixUpper: [[0, 1, 1], [1, -0.5, 1], [1, 1, 1]],
    lowerBound: -1, upperBound: 1, p1Strategy: [0, 0, 1], p2Strategy: [0, 0, 1],
    p1Labels: ['A', 'B', 'C'], p2Labels: [11, 12, 13],
  });
  for (const summary of [a.p1Summary, a.p2Summary]) {
    assert.equal(summary.excludedCount, 0);
    assert.equal(summary.unresolvedCount, 3);
    assert.equal(summary.conditionalExclusionPairs, 1);
    assert.equal(summary.conditionalExclusionRate, 1 / 9);
  }
  assert.ok([...a.p1Actions, ...a.p2Actions].every(x => x.equilibriumProbUpperBound === 1));
  const row = a.p1Actions[1];
  const col = a.p2Actions[1];
  assert.deepEqual([row.worstFloorCol, row.bestCounterCol, row.counterLabel], [0, 1, 12]);
  assert.equal(row.bestP2ResponseCeil, -0.5);
  assert.deepEqual(a.p1Actions[0].excludedP2Responses, [1]);
  assert.deepEqual([col.worstCeilRow, col.bestCounterRow, col.counterLabel], [0, 0, 'A']);
  assert.equal(col.bestP1ResponseFloor, 0.5);
  assert.deepEqual(col.excludedP1Responses, [1]);
  assert.deepEqual(col.securityIntervalP1, {lowerBound: 0.5, upperBound: 1, width: 0.5});
  assert.deepEqual(col.securityInterval, {lowerBound: -1, upperBound: -0.5, width: 0.5});
  assert.deepEqual(a.pairIntervals[1][1], {lowerBound: -1, upperBound: -0.5, width: 0.5});
  assert.equal(a.matrix.totalCells, 9);
  assert.equal(a.matrix.unknownCells, 6);
  assert.equal(a.matrix.fractionUnknown, 6 / 9);
  assert.equal(a.matrix.cellsWithin05, 2);
  assert.equal(a.matrix.widthQuantiles.p50, 2);
});

test('strict interval dominance uses simultaneous rounds and surviving opponents', () => {
  const a = analyzeBoundedResult({
    payoffMatrixLower: [[0, 0.6], [-0.4, -0.8]], payoffMatrixUpper: [[0.1, 0.8], [-0.3, -0.7]],
    p1Strategy: [1, 0], p2Strategy: [1, 0], lowerBound: -1, upperBound: 1, epsilon: 0.1,
  });
  assert.deepEqual(a.p1Actions[1].strictDominance, {round: 1, dominatorIndex: 0, margin: 0.3});
  // The binary64 difference 0.6 - 0.1 lies just below 0.5.
  const safeGap = 0.49999999999999994;
  assert.deepEqual(a.p2Actions[1].strictDominance, {round: 2, dominatorIndex: 0, margin: safeGap});
  assert.equal(a.certifiedLower, 0);
  assert.equal(a.certifiedUpper, 0.1);
  for (const actions of [a.p1Actions, a.p2Actions]) {
    assert.equal(actions[1].status, 'excluded');
    assert.equal(actions[0].guaranteedEpsilonOptimal, true);
  }
  assert.equal(a.p1Actions[1].regretInterval.lowerBound, 0.7);
  assert.equal(a.p2Actions[1].regretInterval.lowerBound, safeGap);
  assert.equal(a.p2Actions[1].regretInterval.upperBound, 0.8);
});

test('caps use actual opposing payoffs even when strategies fail to secure the reported value', () => {
  const a = exact(pennies, {lowerBound: 0, upperBound: 0, p1Strategy: [1, 0], p2Strategy: [1, 0]});
  assert.equal(a.witnesses.p1.supportsReportedBound, false);
  assert.equal(a.witnesses.p2.supportsReportedBound, false);
  for (const action of [a.p1Actions[1], a.p2Actions[0]]) {
    assert.equal(action.status, 'bounded_weight');
    assert.ok(action.equilibriumProbUpperBound >= 0.5 && action.equilibriumProbUpperBound < 0.500000001);
  }
  const near = exact([[0, 1], [-1, 1], [0, 0]], {p2Strategy: [1 - 1e-14, 1e-14]});
  assert.ok(near.p1Actions[1].equilibriumProbUpperBound > 0);
  assert.equal(near.p1Actions[1].status, 'bounded_weight');
});

test('exact opposing witnesses certify zero even without strict pure dominance', () => {
  const a = exact([[0, 1, -1], [-1, 0, 1], [1, -1, 0], [-0.5, -0.5, -0.5]], {
    lowerBound: 0, upperBound: 0, p1Strategy: [1 / 3, 1 / 3, 1 / 3, 0], p2Strategy: [1 / 3, 1 / 3, 1 / 3],
  });
  assert.equal(a.p1Actions[3].strictDominance, null);
  assert.equal(a.p1Actions[3].equilibriumProbUpperBound, 0);
  assert.equal(a.p1Actions[3].status, 'excluded');
  assert.equal(a.p1Summary.probCapBelow05Count, 1);
  assert.equal(a.p1Summary.probCapBelow20Count, 1);
  assert.equal(a.p1Summary.excludedCount, 1);
  const dual = exact([[0, 1, -1, 0.5], [-1, 0, 1, 0.5], [1, -1, 0, 0.5]], {
    lowerBound: 0, upperBound: 0, p1Strategy: [1 / 3, 1 / 3, 1 / 3], p2Strategy: [1 / 3, 1 / 3, 1 / 3, 0],
  });
  assert.equal(dual.p2Actions[3].strictDominance, null);
  assert.equal(dual.p2Actions[3].equilibriumProbUpperBound, 0);
  assert.equal(dual.p2Actions[3].status, 'excluded');
});

test('invalid strategies cannot cap opposing weights and contradictory endpoints fall back to witnesses', () => {
  for (const bad of [[0, 0], [1], [NaN, 1], [-1e-14, 1], [0.9, 0.2], [Infinity, 0]]) {
    const a = exact(pennies, {p1Strategy: bad, p2Strategy: bad});
    assert.equal(a.p1WitnessLower, null);
    assert.equal(a.p2WitnessUpper, null);
    assert.ok([...a.p1Actions, ...a.p2Actions].every(x => x.equilibriumProbUpperBound === 1));
    assert.equal(a.anomalies.length, 2);
  }
  for (const [lowerBound, upperBound] of [[0.3, -0.3], [0.3, 1], [-1, -0.3]]) {
    const a = exact(pennies, {lowerBound, upperBound, p1Strategy: [0.5, 0.5], p2Strategy: [0.5, 0.5]});
    assert.ok(a.anomalies.some(s => s.includes('crossing')));
    assert.deepEqual([a.certifiedLower, a.certifiedUpper], [0, 0]);
  }
  assert.throws(() => exact(pennies, {payoffMatrixUpper: [[1], [1]]}), RangeError);
  assert.throws(() => exact(pennies, {payoffMatrixUpper: [[0, 0], [0, 0]]}), RangeError);
  assert.throws(() => exact(pennies, {epsilon: -1}), RangeError);
});

test('matrix statistics interpolate widths and handle terminal results', () => {
  const a = analyzeBoundedResult({
    payoffMatrixLower: [[0, 0, 0, 0, 0]], payoffMatrixUpper: [[0, 0.04, 0.2, 0.5, 1]],
    lowerBound: 0, upperBound: 0, p1Strategy: [1], p2Strategy: [1, 0, 0, 0, 0],
  });
  assert.deepEqual([a.matrix.cellsWithin05, a.matrix.cellsWithin02, a.matrix.cellsWithin004], [4, 3, 2]);
  const {p10, p25, p50, p75, p90, mean} = a.matrix.widthQuantiles;
  assert.deepEqual([p10, p25, p50, p75, p90, mean], [0.016, 0.04, 0.2, 0.5, 0.8, 1.74 / 5]);
  const terminal = analyzeBoundedResult({
    payoffMatrixLower: [], payoffMatrixUpper: [], lowerBound: 1, upperBound: 1,
  });
  assert.equal(terminal.matrix.widthQuantiles, null);
  assert.equal(terminal.p1Summary.conditionalExclusionRate, 0);
  assert.equal(terminal.expectedScoreInterval.lowerBound, 1);
  assert.deepEqual(terminal.anomalies, []);
});

test('normalized dot products round outwards through cancellation and subnormal products', () => {
  const a = analyzeBoundedResult({
    payoffMatrixLower: [[1], [Number.MIN_VALUE], [-1]], payoffMatrixUpper: [[1], [Number.MIN_VALUE], [-1]],
    p1Strategy: [1 / 3, 1 / 3, 1 / 3], p2Strategy: [1], lowerBound: -1, upperBound: 1,
  });
  assert.ok(a.witnesses.p1.normalized);
  assert.equal(a.p1WitnessLower, 0);
  const b = analyzeBoundedResult({
    payoffMatrixLower: [[1, Number.MIN_VALUE, -1]], payoffMatrixUpper: [[1, Number.MIN_VALUE, -1]],
    p1Strategy: [1], p2Strategy: [1 / 3, 1 / 3, 1 / 3], lowerBound: -1, upperBound: 1,
  });
  assert.equal(b.p2WitnessUpper, Number.MIN_VALUE);
  const gap = exact([[0, 0], [-1, 1]], {
    lowerBound: 0, upperBound: 0, p1Strategy: [1, 0], p2Strategy: [0.5 - 1e-14, 0.5 + 1e-14],
  });
  assert.ok(gap.p2WitnessUpper > 0);
  assert.equal(gap.p1Actions[0].equilibriumProbUpperBound, 1);
});

test('equilibrium caps enclose LP weights for rectangular games and interval completions', () => {
  let seed = 0x9e3779b9;
  function random() {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed / 2 ** 32;
  }
  let bounded = 0;
  for (let trial = 0; trial < 120; trial++) {
    const m = 2 + trial % 4;
    const n = 2 + Math.floor(random() * 4);
    const matrix = Array.from({length: m}, () =>
      Array.from({length: n}, () => (Math.floor(random() * 17) - 8) / 8));
    const {p1, p2, value} = solveZeroSumMatrix(matrix);
    const radius = trial % 2 ? 0.05 : 0;
    const L = matrix.map(row => row.map(v => Math.max(-1, v - radius * random())));
    const U = matrix.map(row => row.map(v => Math.min(1, v + radius * random())));
    // Exercise non-optimal opposing witnesses and both directions of the inequality.
    const analysis = analyzeBoundedResult({
      payoffMatrixLower: L, payoffMatrixUpper: U,
      lowerBound: Math.max(-1, value - radius - 1e-10), upperBound: Math.min(1, value + radius + 1e-10),
      p1Strategy: p1.map((_, i) => +(i === trial % m)),
      p2Strategy: p2.map((_, j) => +(j === trial % n)),
    });
    for (const [actions, weights] of [[analysis.p1Actions, p1], [analysis.p2Actions, p2]] as const) {
      for (const {index, equilibriumProbUpperBound: cap, excludedFromEquilibrium} of actions) {
        assert.ok(cap >= weights[index], `trial ${trial}, index ${index}: ${cap} vs ${weights[index]}`);
        if (excludedFromEquilibrium) assert.equal(weights[index], 0);
        if (cap > 0 && cap < 1) bounded++;
      }
    }
  }
  assert.ok(bounded > 100);
});

test('native wide doubles reports rollout attempts and independently verifiable root strategies',
  {skip: !nativeEngineInfo()}, () => {
    const mon = () => ({
      species: 'Gardevoir', ability: 'Synchronize', level: 50,
      moves: ['Moonblast', 'Psychic', 'Shadow Ball', 'Protect'],
    });
    for (const enablePrior of [false, true]) {
      const battle = createChampionsModBattle([mon(), mon()], [mon(), mon()], {doubles: true});
      const result = new BoundedSolver({engine: 'native', maxNodes: 3, enablePrior}).solve(battle);
      const a = analyzeBoundedResult(result);
      assert.ok(a.matrix.totalCells >= 4096);
      assert.equal(result.stats.gpuPriorCalls, +enablePrior);
      if (enablePrior) assert.ok(result.stats.gpuPriorMs > 0 && result.stats.gpuPriorMs <= result.stats.searchMs);
      else assert.equal(result.stats.gpuPriorMs, 0);
      assert.deepEqual(a.anomalies, []);
      assert.ok(a.witnesses.p1.valid && a.witnesses.p2.valid);
      assert.equal(a.p1Actions[0].label, result.p1Strategy[0].action);
      assert.equal(a.p2Actions[0].label, result.p2Strategy[0].action);
      assert.ok(a.certifiedLower <= 0 && a.certifiedUpper >= 0);
    }
  });

test('score endpoints enclose an exact utility halfway between adjacent scores', () => {
  const u = 2 ** -53;
  const a = exact([[u]], {lowerBound: u, upperBound: u, p1Strategy: [1], p2Strategy: [1]});
  assert.deepEqual(a.expectedScoreInterval, {lowerBound: 0.5, upperBound: 0.5 + u, width: u});
});

test('stochastic backup preserves a sub-ulp payoff gap supporting a rare Nash action', () => {
  const d = 2 ** -35;
  const adapter = {
    snapshotBattle: s => s, restoreBattle: s => s, stateKey: String, terminalUtility: () => null,
    legalActions: () => ['a', 'b'],
    enumerateTurn: (_, row, col) => ({outcomes: row === 'a' && col === 'b'
      ? [{probability: 0.5, utility: 1}, {probability: 0.5, utility: -(2 ** -54)}]
      : [{probability: 1, utility: row === 'a' ? 0.5 : col === 'a' ? 0.5 - d : 0.5 + d}]}),
  };
  const result = new BoundedSolver({adapter, tolerance: 0, warmStartRoot: false, lazyCells: false}).solve('root');
  assert.equal(result.payoffMatrixLower[0][1], 0.5 - 2 ** -54);
  assert.equal(result.payoffMatrixUpper[0][1], 0.5);
  const row = analyzeBoundedResult(result).p1Actions[1];
  assert.equal(row.excludedFromEquilibrium, false);
  assert.ok(row.equilibriumProbUpperBound >= 1 / 2097153);
});
