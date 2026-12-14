import type {BoundedOptions, BoundedResult} from '../bounded/types';
import type {SideAction} from '../engine/types';
import {canRunInEngine, compileContextFromBattle} from '../engine/context';
import {formatSideAction} from '../engine/adapter';
import {stateFromBattle} from '../engine/state';
import {auditNativeRules} from '../native-rules';
import {encodePersistentState, encodeStaticContext} from './codec';
import {checkAdmission, loadNativeCore, solveBoundedNative} from './index';
import type {NativeSolveOptions, NativeSolveResult} from './solver-codec';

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

interface PreparedBattle {
  ctx: ReturnType<typeof compileContextFromBattle>;
  state: ReturnType<typeof stateFromBattle>;
  ctxBuf: Buffer;
}

function prepare(battle: any): PreparedBattle | string {
  const support = canRunInEngine(battle);
  if (!support.supported) return support.reasons.join('; ');
  if (!isChampionsModBattle(battle) && !auditNativeRules(battle)) return 'native rules audit failed';
  const ctx = compileContextFromBattle(battle);
  const ctxBuf = encodeStaticContext(ctx);
  const admission = checkAdmission(ctxBuf);
  if (!admission.supported) return admission.reason;
  return {ctx, state: stateFromBattle(ctx, battle), ctxBuf};
}

export function prepareNativeBattle(battle: any): PreparedBattle {
  const prepared = prepare(battle);
  if (typeof prepared === 'string') throw new Error(`Native solver cannot run this battle: ${prepared}`);
  return prepared;
}

function runAdmittedNativeSolve(prepared: PreparedBattle, options: BoundedOptions): BoundedResult {
  const {ctx, state, ctxBuf} = prepared;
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
  return formatNativeResult(prepared, result);
}

export function formatNativeResult({ctx, state}: PreparedBattle, result: NativeSolveResult): BoundedResult {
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
    stats: result.stats,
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
  const prepared = prepare(battle);
  return typeof prepared === 'string' ? null : runAdmittedNativeSolve(prepared, options);
}

export function solveBattleNative(battle: any, options: BoundedOptions = {}): BoundedResult {
  return runAdmittedNativeSolve(prepareNativeBattle(battle), options);
}
