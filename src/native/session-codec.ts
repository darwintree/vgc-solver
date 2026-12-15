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

export type FocusGoal =
  | {kind: 'upperAtMost'; target: number}
  | {kind: 'lowerAtLeast'; target: number};

export interface AdvanceOptions {
  /** Per-call wall time. Zero disables the deadline. */
  maxSearchMs?: number;
  /** Absolute node ceiling, including all retained nodes. */
  maxNodes?: number;
  /** Absolute retained allocation budget. Zero disables it. */
  maxBytes?: number;
  focus?: FocusTarget;
  focusTolerance?: number;
  /** Root (default) or pair threshold in P1 utility units. Mutually exclusive with focusTolerance. */
  focusGoal?: FocusGoal;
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
  maxSearchMs = 0, maxNodes = 100000, maxBytes = 0, focus = {kind: 'root'}, focusTolerance, focusGoal,
}: AdvanceOptions = {}): Buffer {
  const w = new BinWriter(42);
  w.writeHeader(PAYLOAD_ADVANCE_OPTIONS);
  w.writeU64(BigInt(integer(maxSearchMs, 'maxSearchMs')));
  w.writeU32(integer(maxNodes, 'maxNodes', 0xffffffff));
  w.writeU64(BigInt(integer(maxBytes, 'maxBytes')));
  const kind = focus?.kind;
  const hasRow = focus != null && 'row' in focus;
  const hasCol = focus != null && 'col' in focus;
  const row = hasRow ? focus.row : undefined;
  const col = hasCol ? focus.col : undefined;
  const goalKind = focusGoal?.kind;
  const target = focusGoal?.target;
  let tag = ['root', 'row', 'col', 'pair'].indexOf(kind);
  if (tag < 0) throw new RangeError('Invalid focus kind');
  if (hasRow !== (kind === 'row' || kind === 'pair') || hasCol !== (kind === 'col' || kind === 'pair')) {
    throw new RangeError('Unexpected focus coordinates');
  }
  let value = 0;
  if (focusGoal !== undefined) {
    if (kind !== 'root' && kind !== 'pair') throw new RangeError('focusGoal requires root or pair focus');
    if (focusTolerance !== undefined) throw new RangeError('Cannot combine focusGoal and focusTolerance');
    if (goalKind === 'upperAtMost') tag = kind === 'root' ? 6 : 4;
    else if (goalKind === 'lowerAtLeast') tag = kind === 'root' ? 7 : 5;
    else throw new RangeError('Invalid focusGoal kind');
    value = target!;
    if (!Number.isFinite(value) || value < -1 || value > 1) {
      throw new RangeError('focusGoal target must be finite and in [-1, 1]');
    }
  } else if (focusTolerance !== undefined) {
    value = nonnegative(focusTolerance, 'focusTolerance');
  }
  w.writeU8(tag);
  w.writeU16(hasRow ? integer(row!, 'focus row', 0xffff) : 0);
  w.writeU16(hasCol ? integer(col!, 'focus column', 0xffff) : 0);
  w.writeBool(focusTolerance !== undefined);
  w.writeF64(value);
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
