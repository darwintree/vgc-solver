import test from 'node:test';
import assert from 'node:assert/strict';
import {classifyPairGoal, focusOptions, isGoalRefutation} from './focus-goal.mjs';

const focus = {kind: 'pair', row: 0, col: 0};
for (const [stage, kind] of [['upper', 'upperAtMost'], ['lower', 'lowerAtLeast']]) {
  test(kind + ' uses strict refutation and inclusive success at published endpoints', () => {
    const goal = {kind, target: 0};
    const t = Number.MIN_VALUE;
    const upper = stage === 'upper';
    assert.equal(classifyPairGoal(goal, 0, 0), 'satisfied');
    assert.equal(classifyPairGoal(goal, -t, t), 'pending');
    assert.equal(classifyPairGoal(goal, -1, 0), upper ? 'satisfied' : 'pending');
    assert.equal(classifyPairGoal(goal, 0, 1), upper ? 'pending' : 'satisfied');
    const v = upper ? t : -t;
    assert.equal(classifyPairGoal(goal, v, v), 'refuted');
    const snap = {focusSatisfied: false, stopReason: 'stalled', payoffMatrixLower: [[v]], payoffMatrixUpper: [[v]]};
    assert.equal(isGoalRefutation(snap, goal, focus), true);
    for (const patch of [{focusSatisfied: true}, {stopReason: 'time'}, {payoffMatrixLower: [[-1]], payoffMatrixUpper: [[1]]}]) {
      assert.equal(isGoalRefutation({...snap, ...patch}, goal, focus), false);
    }
    const game = {L: [[-0.5]], U: [[0.5]]};
    assert.deepEqual(focusOptions({focus, stage, threshold: 0}, game), {focus, focusGoal: goal});
    for (const threshold of [null, Infinity, -2, 0.6, -0.6]) {
      assert.deepEqual(focusOptions({focus, stage, threshold}, game), {focus, focusTolerance: 0});
    }
  });
}

for (const [stage, kind] of [['upper', 'upperAtMost'], ['lower', 'lowerAtLeast']]) {
  test(kind + ' uses the verified ledger for root requests and native endpoints for refutations', () => {
    const focus = {kind: 'root'}, upper = stage === 'upper';
    const game = {certifiedLower: -0.5, certifiedUpper: 0.5, L: [[0]], U: [[0]]};
    const width = {focus, focusTolerance: 0.04};
    for (const threshold of [undefined, null, NaN, Infinity, -Infinity, 1.1, -1.1, 0.75, -0.75, upper ? 0.5 : -0.5]) {
      assert.deepEqual(focusOptions({focus, stage, threshold}, game, 0.04), width);
    }
    assert.deepEqual(focusOptions({focus, stage: 'baseline', threshold: 0}, game, 0.04), width);
    for (const target of [0, upper ? -0.5 : 0.5]) {
      assert.deepEqual(focusOptions({focus, stage, threshold: target}, game), {focus, focusGoal: {kind, target}});
    }
    const goal = {kind, target: 0};
    const snap = {focusSatisfied: false, stopReason: 'stalled',
      lowerBound: upper ? Number.MIN_VALUE : -1, upperBound: upper ? 1 : -Number.MIN_VALUE};
    assert.ok(isGoalRefutation(snap, goal, focus));
    for (const patch of [{focusSatisfied: true}, {focusSatisfied: undefined}, {stopReason: 'time'},
      {stopReason: 'memory_limit'}, {stopReason: 'max_nodes'}, upper ? {lowerBound: 0} : {upperBound: 0}]) {
      assert.equal(isGoalRefutation({...snap, ...patch}, goal, focus), false);
    }
  });
}
