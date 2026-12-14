import {analyzeBoundedResult, type DecisionAnalysis} from '../analysis/decision-analysis';
import type {BoundedResult} from '../bounded/types';
import {encodePersistentState} from './codec';
import {hasNativeSessions, loadNativeCore, type NativeSessionAddon} from './index';
import {
  decodeSessionSnapshot, encodeAdvanceOptions, encodeSessionOptions,
  type AdvanceOptions, type SessionOptions,
} from './session-codec';
import {formatNativeResult, prepareNativeBattle} from './solve-battle';

export type {AdvanceOptions, FocusGoal, FocusTarget, SessionOptions} from './session-codec';

export interface SnapshotResult extends BoundedResult {
  rootConverged: boolean;
  /** Whether the most recent advance met its goal, independently of root convergence. */
  focusSatisfied: boolean;
  stats: BoundedResult['stats'] & {retainedBytes: number; advanceSearchMs: number};
}

export interface NativeSession {
  advance(options?: AdvanceOptions): SnapshotResult;
  snapshot(): SnapshotResult;
  analyze(epsilon?: number): DecisionAnalysis;
  close(): void;
}

interface Resource {
  addon: NativeSessionAddon;
  handle: bigint;
}

// Holdings must never reference the session object or its closures.
const cleanup = new FinalizationRegistry<Resource>(({addon, handle}) => {
  try {
    addon.closeSessionNative(handle);
  } catch {
    // Best effort only. The environment cleanup hook owns the last fallback.
  }
});

export function createNativeSession(battle: any, options: SessionOptions = {}): NativeSession {
  const addon = loadNativeCore();
  if (!hasNativeSessions(addon)) {
    throw new Error('Native sessions require an updated addon (run npm run build:native)');
  }
  const prepared = prepareNativeBattle(battle);
  const stateBuf = encodePersistentState(prepared.ctx, prepared.state);
  const handle = addon.createSessionNative(prepared.ctxBuf, stateBuf, encodeSessionOptions(options));
  let closed = false;

  function requireOpen() {
    if (closed) throw new Error('Native session is closed');
  }

  function format(bytes: Buffer): SnapshotResult {
    const snapshot = decodeSessionSnapshot(bytes);
    const result = formatNativeResult(prepared, snapshot.result);
    return {
      ...result,
      rootConverged: snapshot.rootConverged,
      focusSatisfied: snapshot.focusSatisfied,
      stats: {...result.stats, retainedBytes: snapshot.retainedBytes, advanceSearchMs: snapshot.advanceSearchMs},
    };
  }

  const session: NativeSession = {
    advance(limits) {
      requireOpen();
      return format(addon.advanceSessionNative(handle, encodeAdvanceOptions(limits)));
    },
    snapshot() {
      requireOpen();
      return format(addon.snapshotSessionNative(handle));
    },
    analyze(epsilon) {
      return analyzeBoundedResult(session.snapshot(), epsilon);
    },
    close() {
      if (closed) return;
      addon.closeSessionNative(handle);
      closed = true;
      cleanup.unregister(session);
    },
  };
  cleanup.register(session, {addon, handle}, session);
  return session;
}
