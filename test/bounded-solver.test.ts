import assert from 'node:assert/strict';
import test from 'node:test';
import {BoundedSolver} from '../src/bounded-solver';
import {solveZeroSumMatrix} from '../src/matrix-game';
import {OneVsOneSolver} from '../src/solver';
import {
  refreshMoveRequest,
  setMovePP,
} from '../src/showdown-adapter';
import {suckerPunchGame} from '../src/cases';

function toyAdapter(spec) {
  return {
    snapshotBattle: state => state,
    restoreBattle: state => state,
    stateKey: state => String(state),
    terminalUtility: state => Number.isFinite(state)
      ? state
      : (Object.prototype.hasOwnProperty.call(spec.terminals || {}, state)
        ? spec.terminals[state] : null),
    legalActions: (state, side) => (side === 0 ? spec.actions[state] : spec.opponentActions?.[state]) || ['finish'],
    enumerateTurn: (state, p1, p2) => {
      const outcome = spec.transitions[`${state}:${p1}:${p2}`];
      if (!outcome) throw new Error(`Missing transition ${state}:${p1}:${p2}`);
      return {outcomes: Array.isArray(outcome) ? outcome : [outcome]};
    },
  };
}

function utility(value) {
  return {utility: value, probability: 1};
}

function snapshot(value) {
  return {snapshot: value, probability: 1};
}

test('expands one ply at a time and certifies an exact DAG', () => {
  const adapter = toyAdapter({
    actions: {root: ['risky', 'safe'], future: ['finish']},
    opponentActions: {root: ['attack', 'wait'], future: ['finish']},
    transitions: {
      'root:risky:attack': snapshot('future'),
      'root:risky:wait': utility(1),
      'root:safe:attack': utility(-1),
      'root:safe:wait': utility(-1),
      'future:finish:finish': utility(1),
    },
  });
  const result = new BoundedSolver({adapter, tolerance: 0.02, warmStartRoot: false}).solve('root');

  assert.equal(result.converged, true);
  assert.equal(result.exact, true);
  assert.equal(result.approximate, false);
  assert.ok(result.lowerBound <= 1);
  assert.ok(result.upperBound >= 1);
  assert.ok(result.lowerBound >= 1 - 1e-8);
  assert.equal(result.p1Strategy[0].action, 'risky');
  assert.equal(result.p1Strategy[0].probability, 1);
  assert.equal(result.stats.expandedStates, 2);
  assert.ok(result.stats.matrixSolves >= 2, 'child bounds should invalidate the root matrix');
  for (const row of result.payoffMatrixIntervals) {
    for (const cell of row) assert.ok(cell.lowerBound <= cell.upperBound);
  }
  assert.deepEqual(result.payoffMatrixIntervals[1][0], {lowerBound: -1, upperBound: -1});
});

test('eager expansion stops on a pure security certificate and preserves unknown cells', () => {
  let transitions = 0;
  const adapter = toyAdapter({
    actions: {root: ['winning-row', 'losing-row']},
    opponentActions: {root: ['c0', 'c1']},
    transitions: {
      'root:winning-row:c0': utility(1),
      'root:winning-row:c1': utility(1),
      // The losing row is deliberately absent: a pure row certificate should
      // make it unnecessary to ask the adapter for either transition.
    },
  });
  const originalEnumerate = adapter.enumerateTurn;
  adapter.enumerateTurn = (...args) => {
    transitions++;
    return originalEnumerate(...args);
  };

  const result = new BoundedSolver({
    adapter,
    lazyCells: false,
    tolerance: 0.02,
    warmStartRoot: false,
  }).solve('root');

  assert.equal(result.converged, true);
  assert.ok(result.lowerBound >= 1 - 1e-9);
  assert.ok(result.upperBound <= 1 + 1e-9);
  assert.equal(transitions, 2, 'the losing row is not needed for the pure certificate');
  assert.deepEqual(result.payoffMatrixIntervals[1][0], {lowerBound: -1, upperBound: 1});
  assert.deepEqual(result.payoffMatrixIntervals[1][1], {lowerBound: -1, upperBound: 1});
  assert.equal(result.approximate, true, 'unexpanded cells prevent an exact certificate');
});

test('deep eager nodes stop at the scheduler-width threshold', () => {
  let transitions = 0;
  const adapter = toyAdapter({
    actions: {
      root: ['enter'],
      middle: ['enter'],
      leaf: ['winning-row', 'unknown-row'],
    },
    opponentActions: {
      root: ['wait'],
      middle: ['wait'],
      leaf: ['c0', 'c1'],
    },
    transitions: {
      'root:enter:wait': snapshot('middle'),
      'middle:enter:wait': snapshot('leaf'),
      'leaf:winning-row:c0': utility(1),
      'leaf:winning-row:c1': utility(1),
    },
  });
  const originalEnumerate = adapter.enumerateTurn;
  adapter.enumerateTurn = (...args) => {
    transitions++;
    return originalEnumerate(...args);
  };

  const result = new BoundedSolver({
    adapter,
    lazyCells: false,
    tolerance: 0.02,
    warmStartRoot: false,
  }).solve('root');

  assert.equal(result.converged, true);
  assert.ok(result.lowerBound >= 1 - 1e-9);
  assert.ok(result.upperBound <= 1 + 1e-9);
  assert.equal(transitions, 4, 'two path transitions plus the two leaf cells');
  assert.equal(result.approximate, true, 'the leaf retains two unknown cells');
});

test('root tolerance stops a deeper eager pass before child exactness', () => {
  const adapter = toyAdapter({
    actions: {
      root: ['enter'],
      middle: ['enter'],
      leaf: ['winning-row', 'unknown-row'],
    },
    opponentActions: {
      root: ['wait'],
      middle: ['wait'],
      leaf: ['c0', 'c1'],
    },
    transitions: {
      'root:enter:wait': snapshot('middle'),
      'middle:enter:wait': snapshot('leaf'),
      'leaf:winning-row:c0': utility(0.995),
      'leaf:winning-row:c1': utility(0.985),
      'leaf:unknown-row:c0': utility(-0.5),
      'leaf:unknown-row:c1': utility(-0.25),
    },
  });
  const solver = new BoundedSolver({
    adapter,
    lazyCells: false,
    tolerance: 0.02,
    warmStartRoot: false,
  });
  const result = solver.solve('root');
  const leaf = solver.nodes.get('leaf');
  const exact = solveZeroSumMatrix([
    [0.995, 0.985],
    [-0.5, -0.25],
  ]).value;

  assert.ok(leaf);
  assert.equal(result.converged, true);
  assert.ok(result.lowerBound >= 0.985 - 1e-9);
  assert.ok(result.upperBound <= 1 + 1e-9);
  assert.ok(result.lowerBound <= exact + 1e-9);
  assert.ok(result.upperBound >= exact - 1e-9);
  assert.ok(leaf.upper - leaf.lower <= 0.02 + 1e-9,
    'the propagated root certificate is within the requested tolerance');
  const unknownLeafCells = leaf.cells.flat().filter(cell => !cell.outcomes);
  assert.ok(unknownLeafCells.length >= 1,
    'at least one unknown leaf cell remains available for later refinement');
  assert.ok(unknownLeafCells.every(cell => cell.lower === -1 && cell.upper === 1),
    'unexpanded leaf cells retain the conservative interval');
});

test('returns honest bounds when the node limit blocks an unresolved child', () => {
  const adapter = toyAdapter({
    actions: {root: ['wait']},
    opponentActions: {root: ['wait']},
    transitions: {'root:wait:wait': snapshot('future')},
  });
  const result = new BoundedSolver({adapter, maxNodes: 1, tolerance: 0}).solve('root');

  assert.equal(result.converged, false);
  assert.equal(result.approximate, true);
  assert.equal(result.lowerBound, -1);
  assert.equal(result.upperBound, 1);
  assert.equal(result.stopReason, 'node-limit');
  assert.ok(result.valueErrorBound >= 1);
});

test('does not claim convergence for a regenerative cycle', () => {
  const adapter = toyAdapter({
    actions: {root: ['loop']},
    opponentActions: {root: ['loop']},
    transitions: {'root:loop:loop': snapshot('root')},
  });
  const result = new BoundedSolver({adapter, maxNodes: 4, tolerance: 0}).solve('root');

  assert.equal(result.converged, false);
  assert.equal(result.exact, false);
  assert.equal(result.lowerBound, -1);
  assert.equal(result.upperBound, 1);
  assert.equal(result.stopReason, 'stalled');
  assert.equal(result.stats.matrixSolves, 1, 'unchanged cyclic bounds should reuse the matrix solution');
});

test('time and fresh solve contexts are independent', () => {
  const adapter = toyAdapter({terminals: {win: 1, loss: -1}});
  const solver = new BoundedSolver({adapter, maxSearchMs: 0});
  const timedOut = solver.solve('unknown');
  assert.equal(timedOut.converged, false);
  assert.equal(timedOut.stopReason, 'time');
  assert.equal(timedOut.lowerBound, -1);
  assert.equal(timedOut.upperBound, 1);

  const win = solver.solve('win');
  const loss = solver.solve('loss');
  assert.equal(win.value, 1);
  assert.equal(loss.value, -1);
  assert.equal(win.stats.nodes, 1);
  assert.equal(loss.stats.nodes, 1);
});

test('an incomplete transition remains an unknown bounded cell', () => {
  const adapter = {
    snapshotBattle: state => state,
    restoreBattle: state => state,
    stateKey: state => String(state),
    terminalUtility: () => null,
    legalActions: () => ['wait'],
    enumerateTurn: () => ({outcomes: [], simulatorRuns: 7, complete: false}),
  };
  const solver = new BoundedSolver({adapter, tolerance: 0});
  const result = solver.solve({id: 'root'});

  assert.equal(result.converged, false);
  assert.equal(result.stopReason, 'transition-incomplete');
  assert.equal(result.payoffMatrixIntervals.length, 1);
  assert.equal(result.payoffMatrixIntervals[0].length, 1);
  assert.deepEqual(result.payoffMatrixIntervals[0][0], {lowerBound: -1, upperBound: 1});
  assert.equal(solver.stats.transitionCalls, 1);
  assert.equal(solver.stats.simulatorRuns, 7);
});

test('native adapter interval contains the exact two-PP baseline', () => {
  const {battle} = suckerPunchGame();
  for (const side of battle.sides) {
    for (const move of side.active[0].moveSlots) setMovePP(battle, side.id, move.id, 2);
  }
  refreshMoveRequest(battle);
  const exact = new OneVsOneSolver().solve(battle);
  const bounded = new BoundedSolver({tolerance: 0.02, maxSearchMs: 2000}).solve(battle);

  assert.ok(bounded.lowerBound <= exact.value + 1e-9);
  assert.ok(bounded.upperBound >= exact.value - 1e-9);
  assert.ok(bounded.valueErrorBound <= 0.01 + 1e-9 || !bounded.converged);
  assert.ok(Array.isArray(bounded.payoffMatrixIntervals));
});

test('random small DAG intervals contain the matrix-game value', () => {
  let seed = 0x6d2b79f5;
  const random = () => {
    seed = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    seed ^= seed + Math.imul(seed ^ (seed >>> 7), 61 | seed);
    return ((seed ^ (seed >>> 14)) >>> 0) / 0x100000000;
  };

  for (let trial = 0; trial < 16; trial++) {
    const actions = {root: ['r0', 'r1', 'r2']};
    const opponentActions = {root: ['c0', 'c1', 'c2']};
    const transitions = {};
    const payoff = [];
    for (let i = 0; i < 3; i++) {
      const row = [];
      for (let j = 0; j < 3; j++) {
        const state = `trial${trial}-cell${i}-${j}`;
        const value = random() * 2 - 1;
        row.push(value);
        actions[state] = ['finish'];
        opponentActions[state] = ['finish'];
        transitions[`${state}:finish:finish`] = utility(value);
        transitions[`root:r${i}:c${j}`] = snapshot(state);
      }
      payoff.push(row);
    }
    const adapter = toyAdapter({actions, opponentActions, transitions});
    const expected = solveZeroSumMatrix(payoff).value;
    const converged = new BoundedSolver({adapter, tolerance: 0.02, maxNodes: 100}).solve('root');
    assert.ok(converged.lowerBound <= expected + 1e-8);
    assert.ok(converged.upperBound >= expected - 1e-8);

    const limited = new BoundedSolver({adapter, tolerance: 0, maxNodes: 1}).solve('root');
    assert.ok(limited.lowerBound <= expected + 1e-8);
    assert.ok(limited.upperBound >= expected - 1e-8);
    assert.equal(limited.converged, false);
  }
});

test('security ordering returns to mixed support after a pure proof path', () => {
  const adapter = toyAdapter({
    actions: {root: ['r0', 'r1'], future: ['finish']},
    opponentActions: {root: ['c0', 'c1'], future: ['finish']},
    transitions: {
      'root:r0:c0': utility(1),
      'root:r0:c1': snapshot('future'),
      'root:r1:c0': utility(-1),
      'root:r1:c1': utility(1),
      'future:finish:finish': utility(-1),
    },
  });
  const result = new BoundedSolver({
    adapter,
    lazyCells: false,
    selectionPolicy: 'security',
    tolerance: 0.02,
  }).solve('root');

  assert.equal(result.converged, true);
  assert.ok(result.lowerBound <= 0);
  assert.ok(result.upperBound >= 0);
  assert.equal(result.stopReason, null);
});

function securityFrontierNode(lower, upper, lowerValue, upperValue) {
  return {
    terminal: null,
    initialized: true,
    lower: lowerValue,
    upper: upperValue,
    cells: lower.map((row, i) => row.map((value, j) => ({
      lower: value,
      upper: upper[i][j],
      outcomes: null,
    }))),
    lowerSolution: {value: lowerValue, p1: [1, 0], p2: [1, 0]},
    upperSolution: {value: upperValue, p1: [1, 0], p2: [1, 0]},
  } as any;
}

test('security lower proof chooses the selected row floor constraint', () => {
  const solver = new BoundedSolver({selectionPolicy: 'security'});
  solver._refresh = () => false;
  solver.proofTurn = 1;
  const root = securityFrontierNode(
    [[0.5, 0.9], [0.4, 0.4]],
    [[0.51, 1], [0.5, 0.9]],
    0.5, 0.51
  );
  const frontier = solver._selectFrontier(root, 'security');
  assert.deepEqual({i: frontier.i, j: frontier.j}, {i: 0, j: 0});
});

test('security upper proof chooses the selected column ceiling constraint', () => {
  const solver = new BoundedSolver({selectionPolicy: 'security'});
  solver._refresh = () => false;
  solver.proofTurn = 0;
  const root = securityFrontierNode(
    [[0.2, 0.2], [0.69, 0.69]],
    [[0.8, 0.6], [1, 0.7]],
    0.69, 0.7
  );
  const frontier = solver._selectFrontier(root, 'security');
  assert.deepEqual({i: frontier.i, j: frontier.j}, {i: 1, j: 1});
});

test('security proof falls back when its selected row has no expandable cell', () => {
  const solver = new BoundedSolver({selectionPolicy: 'security'});
  solver._refresh = () => false;
  solver.proofTurn = 1;
  const root = securityFrontierNode(
    [[0.5, 0.5], [0, 0]],
    [[0.5, 0.5], [0.5, 0.5]],
    0.5, 0.5
  );
  const frontier = solver._selectFrontier(root, 'security');
  assert.deepEqual({i: frontier.i, j: frontier.j}, {i: 1, j: 0});
});

test('lower proof uses row mean after pessimistic floors tie', () => {
  const solver = new BoundedSolver({selectionPolicy: 'security'});
  solver._refresh = () => false;
  solver.proofTurn = 1;
  const root = securityFrontierNode(
    [[0.8, 0.8], [0.8, 0.81]],
    [[0.9, 0.9], [1, 1]],
    0.8, 0.9
  );
  const frontier = solver._selectFrontier(root, 'security');
  assert.deepEqual({i: frontier.i, j: frontier.j}, {i: 1, j: 0});
});

test('upper proof prefers the smallest upper column ceiling for a negative game', () => {
  const solver = new BoundedSolver({selectionPolicy: 'security'});
  solver._refresh = () => false;
  solver.proofTurn = 0;
  const root = securityFrontierNode(
    [[-0.9, -1], [-0.9, -1]],
    [[-0.8, 1], [-0.8, 1]],
    -0.9, -0.8
  );
  const frontier = solver._selectFrontier(root, 'security');
  assert.equal(frontier.j, 0);
});

test('upper proof treats near-equal pessimistic columns as a scheduling tie', () => {
  const solver = new BoundedSolver({selectionPolicy: 'security'});
  solver._refresh = () => false;
  solver.proofTurn = 0;
  const root = securityFrontierNode(
    [
      [-0.800000000379, -0.800000000279],
      [-0.800000000500, -0.800000000400],
    ],
    [
      [0, -0.5],
      [0, -0.5],
    ],
    -0.8, 0
  );
  const frontier = solver._selectFrontier(root, 'security');
  assert.equal(frontier.j, 1);
});

test('upper proof skips a column whose ceiling is locked by an exact cell', () => {
  const solver = new BoundedSolver({selectionPolicy: 'security'});
  solver._refresh = () => false;
  solver.proofTurn = 0;
  const root = securityFrontierNode(
    [[1, -1], [-1, -1]],
    [[1, 1], [1, 1]],
    -1, 1
  );
  const frontier = solver._selectFrontier(root, 'security');
  assert.equal(frontier.j, 1);
});

test('lower proof skips a row whose floor is locked by an exact cell', () => {
  const solver = new BoundedSolver({selectionPolicy: 'security'});
  solver._refresh = () => false;
  solver.proofTurn = 1;
  const root = securityFrontierNode(
    [[-1, -1], [-1, -1]],
    [[-1, 0], [1, 1]],
    -1, 1
  );
  const frontier = solver._selectFrontier(root, 'security');
  assert.equal(frontier.i, 1);
});

test('global upper direction switches to an upper proof when incumbent cannot reach it', () => {
  const solver = new BoundedSolver({selectionPolicy: 'security'});
  solver._refresh = () => false;
  solver.proofTurn = 1;
  const root = securityFrontierNode(
    [[0.4, 0.4], [-1, -1]],
    [[0.6, 0.6], [1, 1]],
    0.4, 1
  );
  solver.rootNode = root;
  const frontier = solver._selectFrontier(root, 'security');
  assert.deepEqual({i: frontier.i, j: frontier.j}, {i: 1, j: 0});
});

test('security scheduling preserves bounds on a small interval DAG', () => {
  const values = [
    [0.2, -0.6],
    [0.8, 0.1],
  ];
  const transitions = {};
  const actions = {root: ['r0', 'r1']};
  const opponentActions = {root: ['c0', 'c1']};
  for (let i = 0; i < values.length; i++) {
    for (let j = 0; j < values[i].length; j++) {
      const state = `future-${i}-${j}`;
      actions[state] = ['finish'];
      opponentActions[state] = ['finish'];
      transitions[`root:r${i}:c${j}`] = snapshot(state);
      transitions[`${state}:finish:finish`] = utility(values[i][j]);
    }
  }
  const adapter = toyAdapter({actions, opponentActions, transitions});
  const expected = solveZeroSumMatrix(values).value;
  const result = new BoundedSolver({
    adapter,
    selectionPolicy: 'security',
    tolerance: 0.02,
    warmStartRoot: false,
  }).solve('root');

  assert.equal(result.converged, true);
  assert.ok(result.lowerBound <= expected + 1e-8);
  assert.ok(result.upperBound >= expected - 1e-8);
  assert.ok(result.upperBound - result.lowerBound <= 0.02 + 1e-8);
});

test('auto selection switches on a mixed root and resets per solve', () => {
  const adapter = toyAdapter({
    actions: {mixed: ['r0', 'r1'], pure: ['r']},
    opponentActions: {mixed: ['c0', 'c1'], pure: ['c']},
    transitions: {
      'mixed:r0:c0': utility(1),
      'mixed:r0:c1': utility(-1),
      'mixed:r1:c0': utility(-1),
      'mixed:r1:c1': utility(1),
      'pure:r:c': utility(1),
    },
  });
  const solver = new BoundedSolver({adapter, selectionPolicy: 'auto', warmStartRoot: false});
  const policies = [];
  const selectFrontier = solver._selectFrontier.bind(solver);
  solver._selectFrontier = (root, policy) => {
    policies.push(policy);
    return selectFrontier(root, policy);
  };

  const mixed = solver.solve('mixed');
  const mixedPolicies = policies.splice(0);
  assert.equal(mixed.converged, true);
  assert.ok(mixedPolicies.includes('security'));
  assert.ok(mixedPolicies.includes('joint'));
  assert.equal(solver.autoJoint, true);

  const pure = solver.solve('pure');
  assert.equal(pure.converged, true);
  assert.ok(policies.length > 0);
  assert.ok(policies.every(policy => policy === 'security'));
  assert.equal(solver.autoJoint, false);
});

test('incremental eager frontier follows a stochastic winning path before unrelated rows', () => {
  const expanded = [];
  const adapter = toyAdapter({
    actions: {
      root: ['permuted-seed', 'expensive-alternative', 'unused-alternative'],
      child: ['continue'],
      deep: ['finish'],
    },
    opponentActions: {
      root: ['first-column', 'unused-column'],
      child: ['continue'],
      deep: ['finish'],
    },
    transitions: {
      // The first matrix cell is a stochastic path whose every outcome wins.
      'root:permuted-seed:first-column': [
        {probability: 0.75, utility: 1},
        {probability: 0.25, snapshot: 'deep'},
      ],
      // A row certificate must cover every opponent reply, including the
      // response whose name is deliberately unrelated to the seed action.
      'root:permuted-seed:unused-column': [
        {probability: 0.75, utility: 1},
        {probability: 0.25, snapshot: 'deep'},
      ],
      'deep:finish:finish': utility(1),
    },
  });
  const originalEnumerate = adapter.enumerateTurn;
  adapter.enumerateTurn = (...args) => {
    expanded.push(`${args[1]}:${args[2]}`);
    if (args[1] !== 'permuted-seed' && args[0] === 'root') {
      throw new Error(`unrelated root cell was expanded: ${args[1]}:${args[2]}`);
    }
    return originalEnumerate(...args);
  };

  const result = new BoundedSolver({
    adapter,
    lazyCells: false,
    warmStartRoot: false,
    tolerance: 0.02,
  }).solve('root');

  assert.equal(result.converged, true);
  assert.ok(result.lowerBound >= 1 - 1e-9);
  assert.ok(result.upperBound <= 1 + 1e-9);
  assert.ok(expanded.includes('permuted-seed:first-column'));
  assert.ok(expanded.includes('permuted-seed:unused-column'));
  assert.ok(expanded.includes('finish:finish'));
  assert.equal(expanded.filter(entry => entry.startsWith('permuted-seed:')).length, 2);
  assert.equal(expanded.filter(entry => entry.startsWith('expensive-alternative:')).length, 0);
  assert.equal(expanded.filter(entry => entry.startsWith('unused-alternative:')).length, 0);
  assert.equal(result.payoffMatrixIntervals.length, 3);
  assert.equal(result.payoffMatrixIntervals[0].length, 2);
  assert.deepEqual(result.payoffMatrixIntervals[1][0], {lowerBound: -1, upperBound: 1});
});

test('security direction propagates through two-level stochastic descendants', () => {
  const expanded = [];
  const adapter = toyAdapter({
    actions: {
      root: ['seed', 'expensive-root'],
      child: ['seed-child', 'expensive-child'],
      deep: ['finish'],
    },
    opponentActions: {
      root: ['root-c0', 'root-c1'],
      child: ['child-c0', 'child-c1'],
      deep: ['finish'],
    },
    transitions: {
      'root:seed:root-c0': snapshot('child'),
      'root:seed:root-c1': snapshot('child'),
      'child:seed-child:child-c0': [
        {probability: 0.75, utility: 1},
        {probability: 0.25, snapshot: 'deep'},
      ],
      'child:seed-child:child-c1': [
        {probability: 0.75, utility: 1},
        {probability: 0.25, snapshot: 'deep'},
      ],
      'root:expensive-root:root-c0': utility(-1),
      'root:expensive-root:root-c1': utility(-1),
      'deep:finish:finish': utility(1),
    },
  });
  const originalEnumerate = adapter.enumerateTurn;
  adapter.enumerateTurn = (...args) => {
    expanded.push(`${args[0]}:${args[1]}:${args[2]}`);
    return originalEnumerate(...args);
  };

  const result = new BoundedSolver({
    adapter,
    lazyCells: false,
    warmStartRoot: false,
    tolerance: 0.02,
  }).solve('root');

  assert.equal(result.converged, true);
  assert.ok(result.lowerBound >= 1 - 1e-9);
  assert.ok(result.upperBound <= 1 + 1e-9);
  assert.ok(expanded.includes('child:seed-child:child-c0'));
  assert.ok(expanded.includes('child:seed-child:child-c1'));
  assert.ok(expanded.includes('root:seed:root-c0'));
  assert.ok(expanded.includes('root:seed:root-c1'));
  assert.equal(expanded.filter(entry => entry.startsWith('child:')).length, 2);
  assert.equal(expanded.filter(entry => entry.startsWith('root:seed:')).length, 2);
});

test('fallback frontier escapes a self-cycle to a useful alternate action', () => {
  const adapter = toyAdapter({
    actions: {root: ['loop', 'win']},
    opponentActions: {root: ['wait']},
    transitions: {
      'root:loop:wait': snapshot('root'),
      'root:win:wait': utility(1),
    },
  });
  const result = new BoundedSolver({
    adapter,
    lazyCells: false,
    warmStartRoot: false,
    tolerance: 0.02,
  }).solve('root');

  assert.equal(result.converged, true);
  assert.ok(result.lowerBound >= 1 - 1e-9);
  assert.ok(result.upperBound <= 1 + 1e-9);
  assert.equal(result.stopReason, null);
});

test('opaque continuation yields to another cell before depth expansion', () => {
  const expanded = [];
  const adapter = toyAdapter({
    actions: {
      root: ['opaque', 'known-win'],
      'opaque-state': ['finish'],
    },
    opponentActions: {
      root: ['c0', 'c1'],
      'opaque-state': ['finish'],
    },
    transitions: {
      'root:opaque:c0': snapshot('opaque-state'),
      'root:opaque:c1': utility(1),
      'root:known-win:c0': utility(1),
      'root:known-win:c1': utility(1),
      'opaque-state:finish:finish': utility(-1),
    },
  });
  const originalEnumerate = adapter.enumerateTurn;
  adapter.enumerateTurn = (...args) => {
    expanded.push(`${args[0]}:${args[1]}:${args[2]}`);
    return originalEnumerate(...args);
  };

  const result = new BoundedSolver({
    adapter,
    lazyCells: false,
    warmStartRoot: false,
    tolerance: 0.02,
  }).solve('root');

  assert.equal(result.converged, true);
  assert.ok(result.lowerBound >= 1 - 1e-9);
  assert.ok(result.upperBound <= 1 + 1e-9);
  assert.ok(expanded.includes('root:opaque:c1'));
  assert.ok(!expanded.some(entry => entry.startsWith('opaque-state:')));
});

test('global lower boundary focuses upper proof while incumbent column can reach -1', () => {
  const solver = new BoundedSolver({selectionPolicy: 'security'});
  solver._refresh = () => false;
  solver.proofTurn = 1;
  const root = securityFrontierNode(
    [[-1, -1], [-1, -1]],
    [[1, -0.5], [1, -0.8]],
    -1, -0.5
  );
  solver.rootNode = root;
  const frontier = solver._selectFrontier(root, 'security');
  assert.deepEqual({i: frontier.i, j: frontier.j}, {i: 0, j: 1});
});

test('joint selector preserves sharp upper-bound witness row when lower strategy does not achieve +1', () => {
  const solver = new BoundedSolver({selectionPolicy: 'joint'});
  solver._refresh = () => false;
  const root = {
    terminal: null,
    initialized: true,
    lower: -0.5,
    upper: 1,
    cells: [
      [{lower: 1, upper: 1, outcomes: null}, {lower: -1, upper: 0.3, outcomes: null}],
      [{lower: 1, upper: 1, outcomes: null}, {lower: -1, upper: 1, outcomes: null}],
      [{lower: -1, upper: -1, outcomes: null}, {lower: -0.2, upper: 0.1, outcomes: null}],
    ],
    // lowerSolution puts weight on r0 and r2 (ignoring r1), while r1 is the sole witness keeping upper=+1
    lowerSolution: {value: -0.5, p1: [0.5, 0, 0.5], p2: [0.5, 0.5]},
    upperSolution: {value: 1, p1: [0, 1, 0], p2: [0.5, 0.5]},
  } as any;
  const frontier = solver._selectFrontier(root, 'joint');
  assert.deepEqual({i: frontier.i, j: frontier.j}, {i: 1, j: 1});
});

test('finite-horizon ppSignature reuses bounds when differing PP exceeds proof horizon and blocks unsafe low-PP reuse', () => {
  const expanded = new Set<string>();
  const adapter: any = {
    snapshotBattle: (s: string) => s,
    restoreBattle: (s: string) => s,
    stateKey: (s: string) => s,
    ppSignature: (s: string) => {
      const m = /^s:(\d+)$/.exec(s);
      if (!m) return null;
      return {groupKey: 's', pp: [Number(m[1])], maxPpLossPerTurn: 1};
    },
    terminalUtility: () => null,
    legalActions: () => ['a'],
    enumerateTurn(s: string) {
      expanded.add(s);
      if (s === 'root') {
        return {
          outcomes: [
            {snapshot: 's:5', probability: 0.5},
            {snapshot: 's:4', probability: 0.25},
            {snapshot: 's:1', probability: 0.25},
          ],
          complete: true,
        };
      }
      // At pp=1 (depth 1 -> reaches pp=0), utility diverges to -1; for pp >= 2 (depth 1), utility is +1!
      if (s === 's:1') return {outcomes: [{utility: -1, probability: 1}], complete: true};
      return {outcomes: [{utility: 1, probability: 1}], complete: true};
    },
  };
  const result = new BoundedSolver({adapter, tolerance: 0.01, lazyCells: false}).solve('root');
  assert.equal(result.converged, true);
  // True value: 0.5*(+1) + 0.25*(+1) + 0.25*(-1) = +0.5
  assert.ok(result.lowerBound <= 0.5 + 1e-9 && result.upperBound >= 0.5 - 1e-9, `interval=[${result.lowerBound},${result.upperBound}]`);
  assert.ok(Math.abs(result.value - 0.5) <= 0.01);
  // s:4 shares the depth-1 proof with s:5 (both > 1), while s:1 (<= 1) must be expanded independently!
  assert.ok(expanded.has('s:1'), 'low-PP state s:1 must not inherit incompatible high-PP bound');
  assert.ok(!(expanded.has('s:5') && expanded.has('s:4')), 'compatible high-PP sibling should reuse bound');
  assert.ok(result.stats.ppBoundUpdates > 0);
});

test('getOrderingPrior accelerates large-matrix frontier discovery and stays lossless under adversarial priors', () => {
  const m = 16;
  const n = 16;
  const winRow = 15;
  const actions1 = Array.from({length: m}, (_, i) => `r${i}`);
  const actions2 = Array.from({length: n}, (_, j) => `c${j}`);
  // Row 15 wins (+1) against every column; every other row loses (-1) against column 15 and +0.2 otherwise.
  const payoffOf = (i: number, j: number) => (i === winRow ? 1 : j === 15 ? -1 : 0.2);

  const makeAdapter = (priorMode: 'none' | 'accurate' | 'adversarial'): any => ({
    snapshotBattle: (s: string) => s,
    restoreBattle: (s: string) => s,
    stateKey: (s: string) => s,
    terminalUtility: () => null,
    legalActions: (_s: string, side: number) => (side === 0 ? actions1 : actions2),
    enumerateTurn(_s: string, p1: string, p2: string) {
      const i = Number(p1.slice(1));
      const j = Number(p2.slice(1));
      return {outcomes: [{utility: payoffOf(i, j), probability: 1}], complete: true};
    },
    ...(priorMode === 'none'
      ? {}
      : {
          getOrderingPrior: () => {
            const payoff = new Float32Array(m * n);
            const rowPrior = new Float32Array(m);
            const colPrior = new Float32Array(n);
            const p1Strategy = new Float32Array(m);
            const p2Strategy = new Float32Array(n);
            const sign = priorMode === 'accurate' ? 1 : -1;
            for (let i = 0; i < m; i++) {
              rowPrior[i] = sign * (i === winRow ? 1 : -0.5);
              for (let j = 0; j < n; j++) {
                payoff[i * n + j] = sign * payoffOf(i, j);
              }
            }
            for (let j = 0; j < n; j++) {
              colPrior[j] = sign * (j === 15 ? -0.5 : 0.5);
            }
            p1Strategy[priorMode === 'accurate' ? winRow : 0] = 1;
            p2Strategy[priorMode === 'accurate' ? 15 : 0] = 1;
            return {payoff, rowPrior, colPrior, p1Strategy, p2Strategy, value: sign * 0.95};
          },
        }),
  });

  const baseline = new BoundedSolver({adapter: makeAdapter('none'), tolerance: 0.01}).solve('root');
  const guided = new BoundedSolver({adapter: makeAdapter('accurate'), tolerance: 0.01}).solve('root');
  const adversarial = new BoundedSolver({adapter: makeAdapter('adversarial'), tolerance: 0.01}).solve('root');

  const disabled = new BoundedSolver({
    adapter: makeAdapter('accurate'), enablePrior: false, tolerance: 0.01,
  }).solve('root');
  assert.equal(disabled.stats.gpuPriorCalls, 0);
  assert.equal(disabled.stats.gpuPriorMs, 0);
  assert.equal(disabled.stats.expandedCells, baseline.stats.expandedCells);
  for (const res of [baseline, guided, adversarial, disabled]) {
    assert.equal(res.converged, true);
    assert.ok(res.lowerBound <= 1 + 1e-9 && res.upperBound >= 1 - 1e-9, `bounds=[${res.lowerBound},${res.upperBound}]`);
    assert.ok(Math.abs(res.value - 1) <= 0.01);
  }
  assert.equal(guided.stats.gpuPriorCalls, 1);
  assert.equal(adversarial.stats.gpuPriorCalls, 1);
  assert.ok(
    guided.stats.expandedCells < baseline.stats.expandedCells,
    `expected accurate prior to expand fewer cells (${guided.stats.expandedCells}) than baseline (${baseline.stats.expandedCells})`,
  );
  assert.equal(guided.stats.expandedCells, n, 'accurate prior should prove winning row 15 in exactly n cells');
});