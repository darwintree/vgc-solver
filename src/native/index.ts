import * as fs from 'node:fs';
import * as path from 'node:path';

import type {SideAction} from '../engine/types';
import {decodeSideActionList} from './codec';
import {decodeSolveResult, encodeSolveOptions, type NativeSolveOptions, type NativeSolveResult} from './solver-codec';

export {
  ABI_MAGIC,
  ABI_VERSION,
  PAYLOAD_PERSISTENT_STATE,
  PAYLOAD_SIDE_ACTION,
  PAYLOAD_SIDE_ACTION_LIST,
  PAYLOAD_STATIC_CONTEXT,
  decodePersistentState,
  decodeSideActionList,
  decodeStaticContextHeader,
  encodePersistentState,
  encodeSideAction,
  encodeStaticContext,
  hashId,
  type DecodedContextHeader,
} from './codec';

export {
  PAYLOAD_SOLVE_OPTIONS,
  PAYLOAD_SOLVE_RESULT,
  decodeSolveResult,
  encodeSolveOptions,
  type NativeSolveOptions,
  type NativeSolveResult,
  type NativeSolveStats,
  type SelectionPolicy,
} from './solver-codec';
export {createNativeSession, type NativeSession, type SnapshotResult} from './session';
export {refineNativeBattle, type RefinementOptions, type RefinementResult} from './refinement';
export * from './session-codec';
export {solveBattleNative, trySolveBattleNative} from './solve-battle';

export interface NativeEngineInfo {
  version: string;
  abiVersion: number;
  threadsAvailable: number;
}

export interface NativeRoundTripResult {
  ctxBuf: Buffer;
  stateBuf: Buffer;
  stateHashHex: string;
  activeCount: number;
  teamSizes: [number, number];
}

export interface NativeAdmissionReport {
  supported: boolean;
  reason: string;
}

export interface NativeStepOutcome {
  prob: number;
  terminal: number | null;
  stateBuf: Buffer;
}

export interface NativeStepResult {
  outcomes: NativeStepOutcome[];
  remainingMass: number;
  branchesEvaluated: number;
}

export interface NativeBenchResult {
  elapsedMs: number;
  totalCalls: number;
  outcomesCount: number;
}

export interface NativeSessionAddon {
  createSessionNative(ctxBuf: Uint8Array, stateBuf: Uint8Array, options: Uint8Array): bigint;
  advanceSessionNative(handle: bigint, options: Uint8Array): Buffer;
  snapshotSessionNative(handle: bigint): Buffer;
  closeSessionNative(handle: bigint): boolean;
}

export function hasNativeSessions(addon: NativeCoreAddon | null): addon is NativeCoreAddon & NativeSessionAddon {
  return !!addon && typeof addon.createSessionNative === 'function' &&
    typeof addon.advanceSessionNative === 'function' &&
    typeof addon.snapshotSessionNative === 'function' &&
    typeof addon.closeSessionNative === 'function';
}

export interface NativeCoreAddon extends Partial<NativeSessionAddon> {
  closeSessionSyncNative?(handle: bigint): boolean;
  nativeEngineInfo(): NativeEngineInfo;
  roundTripContextAndState(ctxBuf: Uint8Array, stateBuf: Uint8Array): NativeRoundTripResult;
  checkAdmission(ctxBuf: Uint8Array): NativeAdmissionReport;
  legalActionsNative(ctxBuf: Uint8Array, stateBuf: Uint8Array, side: 0 | 1): Buffer;
  stepBattleNative(
    ctxBuf: Uint8Array,
    stateBuf: Uint8Array,
    action1Buf: Uint8Array,
    action2Buf: Uint8Array
  ): NativeStepResult;
  benchStepBattleNative(
    ctxBuf: Uint8Array,
    stateBuf: Uint8Array,
    action1Buf: Uint8Array,
    action2Buf: Uint8Array,
    iterations: number,
    threads: number
  ): NativeBenchResult;
  solveBoundedNative(ctxBuf: Uint8Array, stateBuf: Uint8Array, optsBuf: Uint8Array): Buffer;
}

let cachedAddon: NativeCoreAddon | null | undefined;

function resolveAddonPath(): string {
  // Works from both compiled `dist/src/native/index.js` and repo root.
  const candidates = [
    path.resolve(__dirname, '../../native/vgc_core.node'),
    path.resolve(__dirname, '../../../dist/native/vgc_core.node'),
    path.resolve(process.cwd(), 'dist/native/vgc_core.node'),
  ];
  for (const p of candidates) {
    if (fs.existsSync(p)) return p;
  }
  return candidates[0];
}

/**
 * Safely lazy-loads the compiled Rust Node-API addon (`dist/native/vgc_core.node`).
 * Returns `null` cleanly if the native binary has not been built yet.
 */
export function loadNativeCore(): NativeCoreAddon | null {
  if (cachedAddon !== undefined) return cachedAddon;
  const addonPath = resolveAddonPath();
  if (!fs.existsSync(addonPath)) {
    cachedAddon = null;
    return null;
  }
  try {
    // eslint-disable-next-line @typescript-eslint/no-var-requires
    cachedAddon = require(addonPath) as NativeCoreAddon;
    return cachedAddon;
  } catch {
    cachedAddon = null;
    return null;
  }
}

export function nativeEngineInfo(): NativeEngineInfo | null {
  const addon = loadNativeCore();
  return addon ? addon.nativeEngineInfo() : null;
}

export function roundTripContextAndState(
  ctxBuf: Uint8Array,
  stateBuf: Uint8Array
): NativeRoundTripResult {
  const addon = loadNativeCore();
  if (!addon) {
    throw new Error('Native vgc_core addon is not built (run `npm run build:native`)');
  }
  return addon.roundTripContextAndState(ctxBuf, stateBuf);
}

export function checkAdmission(ctxBuf: Uint8Array): NativeAdmissionReport {
  const addon = loadNativeCore();
  if (!addon) {
    return {supported: false, reason: 'Native vgc_core addon is not built'};
  }
  return addon.checkAdmission(ctxBuf);
}

export function legalActionsNative(
  ctxBuf: Uint8Array,
  stateBuf: Uint8Array,
  side: 0 | 1
): SideAction[] {
  const addon = loadNativeCore();
  if (!addon) {
    throw new Error('Native vgc_core addon is not built (run `npm run build:native`)');
  }
  return decodeSideActionList(addon.legalActionsNative(ctxBuf, stateBuf, side));
}

export function stepBattleNative(
  ctxBuf: Uint8Array,
  stateBuf: Uint8Array,
  action1Buf: Uint8Array,
  action2Buf: Uint8Array
): NativeStepResult {
  const addon = loadNativeCore();
  if (!addon) {
    throw new Error('Native vgc_core addon is not built (run `npm run build:native`)');
  }
  return addon.stepBattleNative(ctxBuf, stateBuf, action1Buf, action2Buf);
}

export function benchStepBattleNative(
  ctxBuf: Uint8Array,
  stateBuf: Uint8Array,
  action1Buf: Uint8Array,
  action2Buf: Uint8Array,
  iterations: number,
  threads: number
): NativeBenchResult {
  const addon = loadNativeCore();
  if (!addon) {
    throw new Error('Native vgc_core addon is not built (run `npm run build:native`)');
  }
  return addon.benchStepBattleNative(ctxBuf, stateBuf, action1Buf, action2Buf, iterations, threads);
}

export function solveBoundedNative(
  ctxBuf: Uint8Array,
  stateBuf: Uint8Array,
  opts: NativeSolveOptions
): NativeSolveResult {
  const addon = loadNativeCore();
  if (!addon) {
    throw new Error('Native vgc_core addon is not built (run `npm run build:native`)');
  }
  return decodeSolveResult(addon.solveBoundedNative(ctxBuf, stateBuf, encodeSolveOptions(opts)));
}
