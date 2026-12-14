import type {BoundedOptions, BoundedResult} from '../bounded/types';
import type {SideAction} from '../engine/types';
import {canRunInEngine, compileContextFromBattle} from '../engine/context';
import {formatSideAction} from '../engine/adapter';
import {stateFromBattle} from '../engine/state';
import {auditNativeRules} from '../native-rules';
import {encodePersistentState, encodeStaticContext} from './codec';
import {checkAdmission, loadNativeCore, solveBoundedNative} from './index';
import type {NativeSolveOptions} from './solver-codec';

function toMatrix(flat: number[], rows: number, cols: number): number[][] {
  const out: number[][] = [];
  for (let i = 0; i < rows; i++) out.push(flat.slice(i * cols, (i + 1) * cols));
  return out;
}

function toStrategy(ctx, state, side: 0 | 1, actions: SideAction[], weights: number[]) {
  return actions.map((action, index) => ({
    action: formatSideAction(ctx, state, side, action).name,
    probability: weights[index] || 0,
  }));
}

function isChampionsModBattle(battle: any): boolean {
  return battle?.dex?.currentMod === 'champions' || battle?.dex?.currentMod === 'championsregmb';
}

function runAdmittedNativeSolve(
  ctx: ReturnType<typeof compileContextFromBattle>,
  state: ReturnType<typeof stateFromBattle>,
  ctxBuf: Buffer,
  options: BoundedOptions
): BoundedResult {
  const nativeOptions: NativeSolveOptions = {
    tolerance: options.tolerance ?? 0.02,
    maxSearchMs: options.maxSearchMs ?? Infinity,
    maxNodes: options.maxNodes ?? options.maxStates ?? 100000,
    warmStartRoot: options.warmStartRoot ?? true,
    lazyCells: options.lazyCells ?? true,
    enablePrior: options.enablePrior ?? true,
    selectionPolicy: options.selectionPolicy ?? 'auto',
    threads: options.threads ?? 1,
  };
  const result = solveBoundedNative(ctxBuf, encodePersistentState(ctx, state), nativeOptions);
  const rows = result.rootActions1.length;
  const cols = result.rootActions2.length;
  const payoffMatrixLower = toMatrix(result.payoffMatrixLower, rows, cols);
  const payoffMatrixUpper = toMatrix(result.payoffMatrixUpper, rows, cols);
  return {
    value: result.value,
    lowerBound: result.lowerBound,
    upperBound: result.upperBound,
    valueErrorBound: result.valueErrorBound,
    converged: result.converged,
    approximate: !result.exact,
    isApproximate: !result.exact,
    exact: result.exact,
    stopReason: result.stopReason,
    p1Strategy: toStrategy(ctx, state, 0, result.rootActions1, result.p1Strategy),
    p2Strategy: toStrategy(ctx, state, 1, result.rootActions2, result.p2Strategy),
    payoffMatrix: toMatrix(result.payoffMatrix, rows, cols),
    payoffMatrixLower,
    payoffMatrixUpper,
    payoffMatrixIntervals: payoffMatrixLower.map((row, i) =>
      row.map((lower, j) => ({lowerBound: lower, upperBound: payoffMatrixUpper[i][j]}))),
    stats: {
      expandedStates: result.stats.expandedStates,
      solvedStates: result.stats.solvedStates,
      discoveredStates: result.stats.discoveredStates,
      transitionCalls: result.stats.transitionCalls,
      simulatorRuns: result.stats.simulatorRuns,
      memoHits: result.stats.memoHits,
      ppCacheHits: result.stats.ppCacheHits,
      backupUpdates: result.stats.backupUpdates,
      expandedCells: result.stats.expandedCells,
      matrixSolves: result.stats.matrixSolves,
      searchMs: result.stats.searchMs,
      prepareMs: result.stats.prepareMs,
      terminalEnvelopes: result.stats.terminalEnvelopes,
      monotoneUpdates: result.stats.monotoneUpdates,
      ppBoundUpdates: result.stats.ppBoundUpdates,
      boxSplits: result.stats.boxSplits,
      equivCellsFilled: result.stats.equivCellsFilled,
      protectContractions: result.stats.protectContractions,
      gpuPriorCalls: result.stats.gpuPriorCalls,
      gpuPriorMs: result.stats.gpuPriorMs,
      nodes: result.stats.nodes,
    },
    backend: 'sync',
    engine: 'native',
  };
}

/**
 * Attempt to solve a battle inside the Rust engine for `engine: 'auto'`.
 * Returns `null` cleanly when the native addon is unavailable, the battle fails
 * stock-rules audit, or the position is not admitted by the Rust core.
 */
export function trySolveBattleNative(battle: any, options: BoundedOptions = {}): BoundedResult | null {
  if (!loadNativeCore()) return null;
  const support = canRunInEngine(battle);
  if (!support.supported) return null;
  if (!isChampionsModBattle(battle) && !auditNativeRules(battle)) return null;
  const ctx = compileContextFromBattle(battle);
  const ctxBuf = encodeStaticContext(ctx);
  if (!checkAdmission(ctxBuf).supported) return null;
  const state = stateFromBattle(ctx, battle);
  return runAdmittedNativeSolve(ctx, state, ctxBuf, options);
}

/**
 * Solve a battle entirely inside the Rust engine. Fails closed when the native
 * addon is unavailable or the position is not admitted.
 */
export function solveBattleNative(battle: any, options: BoundedOptions = {}): BoundedResult {
  const support = canRunInEngine(battle);
  if (!support.supported) {
    throw new Error(`Native solver cannot run this battle: ${support.reasons.join('; ')}`);
  }
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  const ctxBuf = encodeStaticContext(ctx);
  const admission = checkAdmission(ctxBuf);
  if (!admission.supported) {
    throw new Error(`Native solver cannot run this battle: ${admission.reason}`);
  }
  return runAdmittedNativeSolve(ctx, state, ctxBuf, options);
}
