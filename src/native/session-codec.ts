import {BinReader, BinWriter} from './codec';
import {
  readSolveResultBody, SELECTION_POLICIES, writeSolverFlags,
  type NativeSolveOptions, type NativeSolveResult,
} from './solver-codec';

export const PAYLOAD_SESSION_OPTIONS = 7;
export const PAYLOAD_ADVANCE_OPTIONS = 8;
export const PAYLOAD_SESSION_SNAPSHOT = 9;

export type SessionOptions = Partial<Omit<NativeSolveOptions, 'maxSearchMs' | 'maxNodes'>>;

export type FocusTarget =
  | {kind: 'root'}
  | {kind: 'row'; row: number}
  | {kind: 'col'; col: number}
  | {kind: 'pair'; row: number; col: number};

export interface AdvanceOptions {
  /** Per-call wall time. Zero disables the deadline. */
  maxSearchMs?: number;
  /** Absolute node ceiling, including all retained nodes. */
  maxNodes?: number;
  /** Absolute retained allocation budget. Zero disables it. */
  maxBytes?: number;
  focus?: FocusTarget;
  focusTolerance?: number;
}

export interface NativeSessionSnapshot {
  result: NativeSolveResult;
  rootConverged: boolean;
  focusSatisfied: boolean;
  retainedBytes: number;
  advanceSearchMs: number;
}

function integer(value: number, field: string, max = Number.MAX_SAFE_INTEGER, min = 0): number {
  if (!Number.isSafeInteger(value) || value < min || value > max) {
    throw new RangeError(`${field} must be an integer in [${min}, ${max}]`);
  }
  return value;
}

function nonnegative(value: number, field: string): number {
  if (!Number.isFinite(value) || value < 0) throw new RangeError(`${field} must be finite and nonnegative`);
  return value;
}

export function encodeSessionOptions({
  tolerance = 0.02, warmStartRoot = true, lazyCells = true, enablePrior = true,
  selectionPolicy = 'auto', threads = 1,
}: SessionOptions = {}): Buffer {
  const policy = SELECTION_POLICIES.indexOf(selectionPolicy);
  if (policy < 0) throw new RangeError('Invalid selectionPolicy');
  integer(threads, 'threads', 64, 1);
  if (![warmStartRoot, lazyCells, enablePrior].every(flag => typeof flag === 'boolean')) {
    throw new TypeError('Session flags must be booleans');
  }
  const w = new BinWriter(20);
  w.writeHeader(PAYLOAD_SESSION_OPTIONS);
  w.writeF64(nonnegative(tolerance, 'tolerance'));
  writeSolverFlags(w, {warmStartRoot, lazyCells, enablePrior, selectionPolicy, threads, tolerance}, policy);
  return w.finish();
}

export function encodeAdvanceOptions({
  maxSearchMs = 0, maxNodes = 100000, maxBytes = 0, focus = {kind: 'root'}, focusTolerance,
}: AdvanceOptions = {}): Buffer {
  const w = new BinWriter(42);
  w.writeHeader(PAYLOAD_ADVANCE_OPTIONS);
  w.writeU64(BigInt(integer(maxSearchMs, 'maxSearchMs')));
  w.writeU32(integer(maxNodes, 'maxNodes', 0xffffffff));
  w.writeU64(BigInt(integer(maxBytes, 'maxBytes')));
  const tag = ['root', 'row', 'col', 'pair'].indexOf(focus?.kind);
  if (tag < 0) throw new RangeError('Invalid focus kind');
  const hasRow = focus.kind === 'row' || focus.kind === 'pair';
  const hasCol = focus.kind === 'col' || focus.kind === 'pair';
  if ((!hasRow && 'row' in focus) || (!hasCol && 'col' in focus)) {
    throw new RangeError('Unexpected focus coordinates');
  }
  w.writeU8(tag);
  w.writeU16(hasRow ? integer(focus.row, 'focus row', 0xffff) : 0);
  w.writeU16(hasCol ? integer(focus.col, 'focus column', 0xffff) : 0);
  w.writeBool(focusTolerance !== undefined);
  w.writeF64(focusTolerance === undefined ? 0 : nonnegative(focusTolerance, 'focusTolerance'));
  return w.finish();
}

export function decodeSessionSnapshot(buf: Uint8Array): NativeSessionSnapshot {
  const r = new BinReader(buf);
  r.readHeader(PAYLOAD_SESSION_SNAPSHOT);
  const result = readSolveResultBody(r, true);
  const focusSatisfied = r.readBool();
  const retainedBytes = integer(Number(r.readU64()), 'retainedBytes');
  const advanceSearchMs = nonnegative(r.readF64(), 'advanceSearchMs');
  if (r.remaining()) throw new Error(`Unexpected ${r.remaining()} trailing bytes in SessionSnapshot`);
  for (const [key, value] of Object.entries(result.stats)) {
    if (key.endsWith('Ms')) nonnegative(value, key);
    else integer(value, key);
  }
  return {result, rootConverged: result.converged, focusSatisfied, retainedBytes, advanceSearchMs};
}
