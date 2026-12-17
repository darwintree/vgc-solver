import {isDeepStrictEqual} from 'node:util';
import {difference, verifyWeights} from '../analysis/certificate-math';
import type {BoundedResult} from '../bounded/types';
import {solveZeroSumMatrix} from '../matrix-game';
import type {MatrixSolution} from '../types';
import {encodePersistentState} from './codec';
import {hasNativeSessions, loadNativeCore} from './index';
import {
  decodeSessionSnapshot, encodeAdvanceOptions, encodeSessionOptions,
  type FocusTarget, type SessionOptions,
} from './session-codec';
import {formatNativeResult, prepareNativeBattle} from './solve-battle';
import type {NativeSolveResult} from './solver-codec';

export interface RefinementOptions extends SessionOptions {
  /** Total wall time across searches, reclamation and certificate checks. */
  maxSearchMs: number;
  /** Per-graph native storage ceiling. Excludes JS and temporary allocations. */
  maxBytes: number;
  maxNodes?: number;
  maxPasses?: number;
}

interface Pass {
  focus: FocusTarget;
  stopReason: string | null;
  retainedBytes: number;
  searchMs: number;
  elapsedMs: number;
  lowerBound: number;
  upperBound: number;
}

export interface RefinementResult extends BoundedResult {
  passes: Pass[];
}

/** Sum of the local sensitivities of the two matrix games, weighted by
 * unresolved width. A scheduling hint only, including at degenerate optima. */
function nextFocus(
  game: BoundedResult, lo: MatrixSolution, hi: MatrixSolution, tried: Set<string>, turn: number,
): FocusTarget | null {
  const kinds = ['col', 'row', 'pair'] as const;
  for (let k = 0; k < kinds.length; k++) {
    const kind = kinds[(turn + k) % kinds.length];
    let best = 0;
    let pick: FocusTarget | null = null;
    let key = '';
    for (let i = 0; i < lo.p1.length; i++) {
      if (!lo.p1[i] && !hi.p1[i]) continue;
      for (let j = 0; j < lo.p2.length; j++) {
        const width = game.payoffMatrixUpper[i][j] - game.payoffMatrixLower[i][j];
        const score = width * (lo.p1[i] * lo.p2[j] + hi.p1[i] * hi.p2[j]);
        if (score <= best) continue;
        const id = kind === 'col' ? 'c' + j : kind === 'row' ? 'r' + i : i + ',' + j;
        if (tried.has(id)) continue;
        best = score;
        key = id;
        pick = kind === 'col' ? {kind, col: j} : kind === 'row' ? {kind, row: i} : {kind, row: i, col: j};
      }
    }
    if (pick) {
      tried.add(key);
      return pick;
    }
  }
  return null;
}

/** Inputs are decoded from sessions with the same immutable context and state.
 * Check the actual slot commands, since display names can coincide. */
function intersect(root: NativeSolveResult, pass: NativeSolveResult) {
  if (!isDeepStrictEqual(root.rootActions1, pass.rootActions1) ||
      !isDeepStrictEqual(root.rootActions2, pass.rootActions2)) {
    throw new Error('Inconsistent native root actions');
  }
  for (let k = 0; k < root.payoffMatrix.length; k++) {
    const lower = Math.max(root.payoffMatrixLower[k], pass.payoffMatrixLower[k]);
    const upper = Math.min(root.payoffMatrixUpper[k], pass.payoffMatrixUpper[k]);
    if (lower > upper) throw new Error('Conflicting native bounds at cell ' + k);
    root.payoffMatrixLower[k] = lower;
    root.payoffMatrixUpper[k] = upper;
    root.payoffMatrix[k] = (lower + upper) / 2;
  }
  for (const key of Object.keys(root.stats)) root.stats[key] += pass.stats[key];
  root.lowerBound = Math.max(root.lowerBound, pass.lowerBound);
  root.upperBound = Math.min(root.upperBound, pass.upperBound);
  root.exact ||= pass.exact;
}

/** Recheck every pure response with directed rounding. LP values themselves
 * never enter the certificate. Keep any stronger bound from the native graph. */
function reprice(root: NativeSolveResult, game: BoundedResult) {
  const L = game.payoffMatrixLower, U = game.payoffMatrixUpper;
  const lo = solveZeroSumMatrix(L), hi = solveZeroSumMatrix(U);
  const x = verifyWeights(lo.p1, L.length), y = verifyWeights(hi.p2, U[0].length);
  if (!x || !y) throw new Error('Invalid matrix strategy');
  const floor = Math.min(...L[0].map((_, j) => x.expectation(L.map(row => row[j]), false)));
  const ceiling = Math.max(...U.map(row => y.expectation(row, true)));
  root.p1Strategy = lo.p1;
  root.p2Strategy = hi.p2;
  root.lowerBound = Math.max(root.lowerBound, floor);
  root.upperBound = Math.min(root.upperBound, ceiling);
  if (root.lowerBound > root.upperBound) throw new Error('Conflicting root certificates');
  root.value = (root.lowerBound + root.upperBound) / 2;
  root.valueErrorBound = Math.max(
    difference(root.value, root.lowerBound, true), difference(root.upperBound, root.value, true),
  );
  return {lo, hi};
}

/** Solve the full root first. When the graph fills, spend remaining time on
 * selected rows, columns and individual pairs in fresh, serial graphs. */
export function refineNativeBattle(battle: any, options: RefinementOptions): RefinementResult {
  const {maxSearchMs, maxBytes, maxNodes, maxPasses = Number.MAX_SAFE_INTEGER, tolerance = 0.02} = options;
  for (const [key, value] of Object.entries({maxSearchMs, maxBytes, maxPasses})) {
    if (!Number.isSafeInteger(value) || value <= 0) throw new RangeError(key + ' must be a positive integer');
  }
  const addon = loadNativeCore();
  if (!hasNativeSessions(addon) || !addon.closeSessionSyncNative) {
    throw new Error('Root refinement requires an updated addon (run npm run build:native)');
  }
  const prepared = prepareNativeBattle(battle);
  const state = encodePersistentState(prepared.ctx, prepared.state);
  const passes: Pass[] = [];
  const tried = new Set<string>();
  const start = performance.now();
  let root: NativeSolveResult | undefined;
  let focus: FocusTarget | null = {kind: 'root'};
  while (focus) {
    const settings = root ? {...options, warmStartRoot: false, enablePrior: false} : options;
    const handle = addon.createSessionNative(prepared.ctxBuf, state, encodeSessionOptions(settings));
    let snapshot;
    try {
      const remaining = Math.ceil(maxSearchMs - (performance.now() - start));
      if (root && remaining <= 0) {
        root.stopReason = 'time';
        break;
      }
      const limits = encodeAdvanceOptions({maxBytes, maxNodes, maxSearchMs: Math.max(1, remaining), focus});
      snapshot = decodeSessionSnapshot(addon.advanceSessionNative(handle, limits));
    } finally {
      addon.closeSessionSyncNative(handle);
    }
    const {result: pass, retainedBytes, advanceSearchMs} = snapshot;
    if (!root) root = pass;
    else intersect(root, pass);
    let next: FocusTarget | null = null;
    const exhausted = pass.stopReason === 'memory_limit' || pass.stopReason === 'max_nodes';
    if (passes.length || (exhausted && !root.converged && pass.stats.expandedCells > 0)) {
      const game = formatNativeResult(prepared, root);
      const {lo, hi} = reprice(root, game);
      root.converged = difference(root.upperBound, root.lowerBound, true) <= tolerance;
      if (!root.converged && passes.length + 1 < maxPasses && performance.now() - start < maxSearchMs) {
        next = nextFocus(game, lo, hi, tried, passes.length);
      }
    }
    const elapsedMs = performance.now() - start;
    passes.push({focus, stopReason: pass.stopReason, retainedBytes, searchMs: advanceSearchMs, elapsedMs,
      lowerBound: root.lowerBound, upperBound: root.upperBound});
    if (root.converged) root.stopReason = null;
    else if (elapsedMs >= maxSearchMs) root.stopReason = 'time';
    else if (passes.length >= maxPasses) root.stopReason = 'max_passes';
    else if (!next && passes.length > 1) root.stopReason = 'stalled';
    if (elapsedMs >= maxSearchMs) break;
    focus = next;
  }
  return {...formatNativeResult(prepared, root), passes};
}
