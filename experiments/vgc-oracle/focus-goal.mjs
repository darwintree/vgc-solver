export function classifyPairGoal({kind, target}, lower, upper) {
  if (![target, lower, upper].every(v => Number.isFinite(v) && Math.abs(v) <= 1) || lower > upper) {
    throw new RangeError('Invalid pair goal or interval');
  }
  if (kind === 'upperAtMost') return upper <= target ? 'satisfied' : lower > target ? 'refuted' : 'pending';
  if (kind === 'lowerAtLeast') return lower >= target ? 'satisfied' : upper < target ? 'refuted' : 'pending';
  throw new Error('Invalid pair goal kind');
}

export function isGoalRefutation(snapshot, goal, {kind, row, col}) {
  if (!goal || snapshot.focusSatisfied !== false || snapshot.stopReason !== 'stalled') return false;
  if (kind === 'root') return classifyPairGoal(goal, snapshot.lowerBound, snapshot.upperBound) === 'refuted';
  return kind === 'pair' &&
    classifyPairGoal(goal, snapshot.payoffMatrixLower[row][col], snapshot.payoffMatrixUpper[row][col]) === 'refuted';
}

export function focusOptions({focus, threshold, stage}, game, tolerance) {
  const {kind, row, col} = focus;
  const directionalRoot = kind === 'root' && (stage === 'upper' || stage === 'lower');
  if ((kind === 'pair' || directionalRoot) && Number.isFinite(threshold) && Math.abs(threshold) <= 1) {
    const focusGoal = {kind: stage === 'lower' ? 'lowerAtLeast' : 'upperAtMost', target: threshold};
    const [lo, hi] = directionalRoot ? [game.certifiedLower, game.certifiedUpper] : [game.L[row][col], game.U[row][col]];
    if (classifyPairGoal(focusGoal, lo, hi) === 'pending') return {focus, focusGoal};
  }
  return {focus, focusTolerance: kind === 'pair' ? 0 : tolerance};
}
