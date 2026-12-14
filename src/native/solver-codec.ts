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

export type SelectionPolicy = 'auto' | 'security' | 'joint';
export const SELECTION_POLICIES: readonly SelectionPolicy[] = ['auto', 'security', 'joint'];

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
  writeSolverFlags(w, opts, policyIndex);
  return w.finish();
}

export function writeSolverFlags(
  w: BinWriter, opts: Omit<NativeSolveOptions, 'maxSearchMs' | 'maxNodes'>, policyIndex: number
): void {
  let flags = 0;
  if (opts.warmStartRoot) flags |= OPT_FLAG_WARM_START_ROOT;
  if (opts.lazyCells) flags |= OPT_FLAG_LAZY_CELLS;
  if (opts.enablePrior === false) flags |= OPT_FLAG_DISABLE_PRIOR;
  w.writeU8(flags);
  w.writeU8(policyIndex);
  w.writeU16(Math.min(opts.threads, 0xffff));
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

function readUtility(r: BinReader, field: string): number {
  const value = r.readF64();
  if (!Number.isFinite(value) || value < -1 || value > 1) throw new Error(`Invalid ${field} utility`);
  return value;
}

function readStrategy(r: BinReader, expected: number): number[] {
  if (r.readU16() !== expected) throw new Error('Invalid strategy length');
  const weights = new Array<number>(expected);
  for (let i = 0; i < expected; i++) {
    const weight = r.readF64();
    if (!Number.isFinite(weight) || weight < 0) throw new Error('Invalid strategy weight');
    weights[i] = weight;
  }
  return weights;
}

function readMatrix(r: BinReader, expected: number, field: string): number[] {
  if (r.readU32() !== expected) throw new Error(`Invalid ${field} length`);
  const values = new Array<number>(expected);
  for (let i = 0; i < expected; i++) values[i] = readUtility(r, field);
  return values;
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
  const result = readSolveResultBody(r);
  if (r.remaining() !== 0) {
    throw new Error(`Unexpected ${r.remaining()} trailing bytes in SolveResult`);
  }
  return result;
}

export function readSolveResultBody(r: BinReader, session = false): NativeSolveResult {
  const value = readUtility(r, 'value');
  const lowerBound = readUtility(r, 'lowerBound');
  const upperBound = readUtility(r, 'upperBound');
  if (lowerBound > upperBound) throw new Error('Invalid root interval');
  const valueErrorBound = r.readF64();
  if (
    !Number.isFinite(valueErrorBound) || valueErrorBound < 0 ||
    value < lowerBound || value > upperBound ||
    value - valueErrorBound > lowerBound || value + valueErrorBound < upperBound
  ) {
    throw new Error('Invalid valueErrorBound');
  }
  const flags = r.readU8();
  if (session && flags & ~(RESULT_FLAG_CONVERGED | RESULT_FLAG_EXACT)) {
    throw new Error('Invalid session result flags');
  }
  if ((flags & RESULT_FLAG_EXACT) !== 0 && upperBound - lowerBound > 1e-8) {
    throw new Error('Invalid exact flag for wide root interval');
  }
  const stopReason = readString(r);
  const rootActions1 = readActions(r);
  const rootActions2 = readActions(r);
  const cells = rootActions1.length * rootActions2.length;
  const p1Strategy = readStrategy(r, rootActions1.length);
  const p2Strategy = readStrategy(r, rootActions2.length);
  const payoffMatrix = readMatrix(r, cells, 'payoffMatrix');
  const payoffMatrixLower = readMatrix(r, cells, 'payoffMatrixLower');
  const payoffMatrixUpper = readMatrix(r, cells, 'payoffMatrixUpper');
  for (let i = 0; i < cells; i++) {
    if (payoffMatrixLower[i] > payoffMatrixUpper[i]) throw new Error('Invalid payoff interval');
  }
  const stats = readStats(r);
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
