import type {SideAction} from '../engine/types';
import {BinReader, BinWriter, decodeSideActionBody} from './codec';

/** Payload ids mirrored from `native/vgc-core/src/abi_solver.rs`. */
export const PAYLOAD_SOLVE_OPTIONS = 5;
export const PAYLOAD_SOLVE_RESULT = 6;

const OPT_FLAG_WARM_START_ROOT = 1 << 0;
const OPT_FLAG_LAZY_CELLS = 1 << 1;
const OPT_FLAG_DISABLE_PRIOR = 1 << 2;
const RESULT_FLAG_CONVERGED = 1 << 0;
const RESULT_FLAG_EXACT = 1 << 1;

const MAX_ROOT_ACTIONS = 1024;
const MAX_MATRIX_ENTRIES = 1 << 20;
const MAX_LIST_U16 = 0xffff;

export type SelectionPolicy = 'auto' | 'security' | 'joint';
const SELECTION_POLICIES: readonly SelectionPolicy[] = ['auto', 'security', 'joint'];

export interface NativeSolveOptions {
  tolerance: number;
  /** Wall-clock budget in milliseconds. `Infinity` encodes as 0 (unlimited). */
  maxSearchMs: number;
  maxNodes: number;
  warmStartRoot: boolean;
  lazyCells: boolean;
  enablePrior?: boolean;
  selectionPolicy: SelectionPolicy;
  threads: number;
}

export interface NativeSolveStats {
  nodes: number;
  expandedStates: number;
  solvedStates: number;
  discoveredStates: number;
  transitionCalls: number;
  simulatorRuns: number;
  memoHits: number;
  ppCacheHits: number;
  backupUpdates: number;
  expandedCells: number;
  matrixSolves: number;
  searchMs: number;
  prepareMs: number;
  terminalEnvelopes: number;
  monotoneUpdates: number;
  ppBoundUpdates: number;
  boxSplits: number;
  equivCellsFilled: number;
  protectContractions: number;
  /** Root rollout attempts, including attempts that exhaust their budget. */
  gpuPriorCalls: number;
  /** Wall time spent on the scheduling hint, included in searchMs. */
  gpuPriorMs: number;
}

export interface NativeSolveResult {
  value: number;
  lowerBound: number;
  upperBound: number;
  valueErrorBound: number;
  converged: boolean;
  exact: boolean;
  stopReason: string | null;
  rootActions1: SideAction[];
  rootActions2: SideAction[];
  p1Strategy: number[];
  p2Strategy: number[];
  /** Row-major flat matrix (i * n + j) for `rootActions1.length` x `rootActions2.length`. */
  payoffMatrix: number[];
  payoffMatrixLower: number[];
  payoffMatrixUpper: number[];
  stats: NativeSolveStats;
}

/** Encode `PAYLOAD_SOLVE_OPTIONS` exactly as `encode_solve_options` does. */
export function encodeSolveOptions(opts: NativeSolveOptions): Buffer {
  const policyIndex = SELECTION_POLICIES.indexOf(opts.selectionPolicy);
  if (policyIndex < 0) {
    throw new RangeError(`Invalid selectionPolicy: ${opts.selectionPolicy}`);
  }
  if (!Number.isInteger(opts.threads) || opts.threads < 1) {
    throw new RangeError('threads must be a positive integer');
  }
  const maxSearchMs = Number.isFinite(opts.maxSearchMs)
    ? BigInt(Math.max(0, Math.trunc(opts.maxSearchMs)))
    : 0n;
  const maxNodes = BigInt(Math.min(Math.trunc(opts.maxNodes), 0xffffffff));
  const w = new BinWriter(32);
  w.writeHeader(PAYLOAD_SOLVE_OPTIONS);
  w.writeF64(opts.tolerance);
  w.writeU64(maxSearchMs);
  w.writeU32(Number(maxNodes));
  let flags = 0;
  if (opts.warmStartRoot) flags |= OPT_FLAG_WARM_START_ROOT;
  if (opts.lazyCells) flags |= OPT_FLAG_LAZY_CELLS;
  if (opts.enablePrior === false) flags |= OPT_FLAG_DISABLE_PRIOR;
  w.writeU8(flags);
  w.writeU8(policyIndex);
  w.writeU16(Math.min(opts.threads, 0xffff));
  return w.finish();
}

function readString(r: BinReader): string | null {
  const len = r.readU16();
  if (len === 0) return null;
  return r.readBytes(len).toString('utf8');
}

function readActions(r: BinReader): SideAction[] {
  const count = r.readU16();
  if (count > MAX_ROOT_ACTIONS) {
    throw new Error(`solve result root_actions length ${count} exceeds ${MAX_ROOT_ACTIONS}`);
  }
  const out: SideAction[] = [];
  for (let i = 0; i < count; i++) out.push(decodeSideActionBody(r));
  return out;
}

function readListF64(r: BinReader, u16Count: boolean, field: string): number[] {
  const count = u16Count ? r.readU16() : r.readU32();
  if (!u16Count && count > MAX_MATRIX_ENTRIES) {
    throw new Error(`solve result ${field} length ${count} exceeds ${MAX_MATRIX_ENTRIES}`);
  }
  if (u16Count && count > MAX_LIST_U16) {
    throw new Error(`solve result ${field} length ${count} exceeds ${MAX_LIST_U16}`);
  }
  const out: number[] = new Array(count);
  for (let i = 0; i < count; i++) out[i] = r.readF64();
  return out;
}

function readStats(r: BinReader): NativeSolveStats {
  return {
    nodes: Number(r.readU64()),
    expandedStates: Number(r.readU64()),
    solvedStates: Number(r.readU64()),
    discoveredStates: Number(r.readU64()),
    transitionCalls: Number(r.readU64()),
    simulatorRuns: Number(r.readU64()),
    memoHits: Number(r.readU64()),
    ppCacheHits: Number(r.readU64()),
    backupUpdates: Number(r.readU64()),
    expandedCells: Number(r.readU64()),
    matrixSolves: Number(r.readU64()),
    searchMs: r.readF64(),
    prepareMs: r.readF64(),
    terminalEnvelopes: Number(r.readU64()),
    monotoneUpdates: Number(r.readU64()),
    ppBoundUpdates: Number(r.readU64()),
    boxSplits: Number(r.readU64()),
    equivCellsFilled: Number(r.readU64()),
    protectContractions: Number(r.readU64()),
    gpuPriorCalls: Number(r.readU64()),
    gpuPriorMs: r.readF64(),
  };
}

/** Decode `PAYLOAD_SOLVE_RESULT` exactly as `decode_solve_result` does. */
export function decodeSolveResult(buf: Uint8Array): NativeSolveResult {
  const r = new BinReader(buf);
  r.readHeader(PAYLOAD_SOLVE_RESULT);
  const value = r.readF64();
  const lowerBound = r.readF64();
  const upperBound = r.readF64();
  const valueErrorBound = r.readF64();
  const flags = r.readU8();
  const stopReason = readString(r);
  const rootActions1 = readActions(r);
  const rootActions2 = readActions(r);
  const p1Strategy = readListF64(r, true, 'p1_strategy');
  const p2Strategy = readListF64(r, true, 'p2_strategy');
  const payoffMatrix = readListF64(r, false, 'payoff_matrix');
  const payoffMatrixLower = readListF64(r, false, 'payoff_matrix_lower');
  const payoffMatrixUpper = readListF64(r, false, 'payoff_matrix_upper');
  const stats = readStats(r);
  if (r.remaining() !== 0) {
    throw new Error(`Unexpected ${r.remaining()} trailing bytes in SolveResult`);
  }
  return {
    value,
    lowerBound,
    upperBound,
    valueErrorBound,
    converged: (flags & RESULT_FLAG_CONVERGED) !== 0,
    exact: (flags & RESULT_FLAG_EXACT) !== 0,
    stopReason,
    rootActions1,
    rootActions2,
    p1Strategy,
    p2Strategy,
    payoffMatrix,
    payoffMatrixLower,
    payoffMatrixUpper,
    stats,
  };
}
