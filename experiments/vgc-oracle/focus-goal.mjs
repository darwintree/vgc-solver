export function classifyPairGoal({kind, target}, lower, upper) {
  if (![target, lower, upper].every(v => Number.isFinite(v) && Math.abs(v) <= 1) || lower > upper) {
    throw new RangeError('Invalid pair goal or interval');
  }
  if (kind === 'upperAtMost') return upper <= target ? 'satisfied' : lower > target ? 'refuted' : 'pending';
  if (kind === 'lowerAtLeast') return lower >= target ? 'satisfied' : upper < target ? 'refuted' : 'pending';
  throw new Error('Invalid pair goal kind');
}

export function isGoalRefutation(snapshot, goal, {row, col}) {
  return !!goal && snapshot.focusSatisfied === false && snapshot.stopReason === 'stalled' &&
    classifyPairGoal(goal, snapshot.payoffMatrixLower[row][col], snapshot.payoffMatrixUpper[row][col]) === 'refuted';
}

export function focusOptions({focus, threshold, stage}, game, tolerance) {
  if (focus.kind !== 'pair') return {focus, focusTolerance: tolerance};
  const {row, col} = focus;
  if (Number.isFinite(threshold) && Math.abs(threshold) <= 1) {
    const focusGoal = {kind: stage === 'lower' ? 'lowerAtLeast' : 'upperAtMost', target: threshold};
    if (classifyPairGoal(focusGoal, game.L[row][col], game.U[row][col]) === 'pending') return {focus, focusGoal};
  }
  return {focus, focusTolerance: 0};
}
