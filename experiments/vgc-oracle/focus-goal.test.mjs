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
