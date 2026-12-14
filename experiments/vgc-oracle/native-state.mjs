import {createHash} from 'node:crypto';
import {execFileSync} from 'node:child_process';
import {mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {
  decodePersistentState, decodeSessionSnapshot, encodeAdvanceOptions, encodePersistentState,
  encodeSessionOptions, encodeSideAction, hasNativeSessions, legalActionsNative, loadNativeCore, stepBattleNative,
} from '../../dist/src/native/index.js';
import {formatSideAction} from '../../dist/src/engine/adapter.js';
import {prepareNativeBattle} from '../../dist/src/native/solve-battle.js';
import {StateLedger, stateKey} from './ledger.mjs';

const inspector = fileURLToPath(new URL('../../native/vgc-core/target/release/examples/inspect_partition', import.meta.url));
export function sha256(...buffers) {
  const hash = createHash('sha256');
  for (const bytes of buffers) hash.update(bytes);
  return hash.digest('hex');
}

export function prepare(source) {
  const p = source.ctxBuf ? source : prepareNativeBattle(source.battle ?? source);
  const stateBuf = p.stateBuf ?? encodePersistentState(p.ctx, p.state);
  return {...p, stateBuf, ctxFingerprint: sha256(p.ctxBuf), fingerprint: sha256(p.ctxBuf, stateBuf)};
}

export function canonicalizeBatch(ctxBuf, states) {
  if (!states.length) return [];
  const dir = mkdtempSync(join(tmpdir(), 'vgc-canonical-'));
  const ctx = join(dir, 'ctx');
  const results = [];
  try {
    writeFileSync(ctx, ctxBuf);
    for (let start = 0; start < states.length; start += 128) {
      const files = states.slice(start, start + 128).map((buf, i) => {
        const file = join(dir, String(i));
        writeFileSync(file, buf);
        return file;
      });
      const lines = execFileSync(inspector, ['canonicalize', ctx, ...files],
        {encoding: 'utf8', maxBuffer: 32 * 1024 ** 2}).trim().split('\n');
      if (lines.length !== files.length) throw new Error('Incomplete canonical batch');
      lines.forEach((line, i) => {
        const {index, canonicalHash, canonicalHex} = JSON.parse(line);
        if (index !== i || !/^[a-f\d]{16}$/.test(canonicalHash) || !/^(?:[a-f\d]{2})+$/.test(canonicalHex)) {
          throw new Error('Invalid canonical batch output');
        }
        results.push({canonicalHash, canonicalHex});
      });
    }
    return results;
  } finally {
    rmSync(dir, {recursive: true, force: true});
  }
}

export function openSession(ctxBuf, stateBuf, options = {}) {
  const core = loadNativeCore();
  if (!hasNativeSessions(core)) throw new Error('Build the native session addon first');
  const id = core.createSessionNative(ctxBuf, stateBuf, encodeSessionOptions(options));
  let closed = false;
  return {
    read(limits) {
      if (closed) throw new Error('Closed native session');
      const bytes = limits ? core.advanceSessionNative(id, encodeAdvanceOptions(limits)) : core.snapshotSessionNative(id);
      const {result, focusSatisfied, retainedBytes, advanceSearchMs} = decodeSessionSnapshot(bytes);
      const {rootActions1, rootActions2, p1Strategy: x, p2Strategy: y, stopReason} = result;
      const actions = list => list.map(a => encodeSideAction(a).toString('hex'));
      const n = rootActions2.length;
      const matrix = flat => rootActions1.map((_, i) => flat.slice(i * n, i * n + n));
      return {actions1: actions(rootActions1), actions2: actions(rootActions2), rootActions1, rootActions2,
        L: matrix(result.payoffMatrixLower), U: matrix(result.payoffMatrixUpper),
        x, y, stopReason, focusSatisfied, retainedBytes, advanceSearchMs};
    },
    close() {
      if (!closed) core.closeSessionNative(id);
      closed = true;
    },
  };
}

export function createState(prepared, stateBuf = prepared.stateBuf, identity) {
  const {ctxBuf, ctx} = prepared;
  const state = decodePersistentState(ctx, stateBuf);
  if (state.phase.kind === 'ended') throw new Error('Terminal states have no matrix');
  const canonical = identity ?? canonicalizeBatch(ctxBuf, [stateBuf])[0];
  const session = openSession(ctxBuf, stateBuf, {enablePrior: false});
  try {
    const snap = session.read();
    const labels = (actions, side) => actions.map(a => formatSideAction(ctx, state, side, a).name);
    const game = new StateLedger({...canonical, ctxFingerprint: sha256(ctxBuf), fingerprint: sha256(ctxBuf, stateBuf),
      stateBuf, actions1: snap.actions1, actions2: snap.actions2,
      p1Labels: labels(snap.rootActions1, 0), p2Labels: labels(snap.rootActions2, 1)});
    game.merge({...snap, key: game.key});
    return game;
  } finally {
    session.close();
  }
}

// A forced replacement is itself a conditional distribution. Keep each factor
// intact, including its own unknown mass, even if a path product underflows.
export function stepPair(prepared, parent, row, col, maxOutcomes = Infinity) {
  const {ctx, ctxBuf, ctxFingerprint} = prepared;
  if (parent.ctxFingerprint !== ctxFingerprint || !parent.rows.includes(row) || !parent.cols.includes(col)) {
    throw new Error('Invalid parent or action pair');
  }
  const leaves = [];
  function step(buf, a, b, mass, depth) {
    const result = stepBattleNative(ctxBuf, buf, a, b);
    const outcomes = result.outcomes.map(({prob: probability, terminal, stateBuf}) => {
      if (probability < 2 ** -1022) return {probability, unresolved: true};
      if (terminal !== null) return {probability, terminal};
      const weight = mass * probability;
      if (depth < 8 && decodePersistentState(ctx, stateBuf).phase.kind === 'switch') {
        const left = legalActionsNative(ctxBuf, stateBuf, 0);
        const right = legalActionsNative(ctxBuf, stateBuf, 1);
        if (left.length === 1 && right.length === 1) {
          return {probability, forced: step(stateBuf, encodeSideAction(left[0]), encodeSideAction(right[0]), weight, depth + 1)};
        }
      }
      const leaf = {probability, unresolved: true};
      leaves.push({leaf, stateBuf, weight});
      return leaf;
    });
    return {outcomes, remainingMass: result.remainingMass};
  }
  const partition = step(parent.stateBuf, Buffer.from(parent.actions1[row], 'hex'),
    Buffer.from(parent.actions2[col], 'hex'), 1, 0);
  const selected = leaves.sort((a, b) => b.weight - a.weight).slice(0, maxOutcomes);
  const identities = canonicalizeBatch(ctxBuf, selected.map(o => o.stateBuf));
  const children = new Map();
  selected.forEach(({leaf, stateBuf}, i) => {
    const identity = identities[i];
    const key = stateKey(ctxFingerprint, identity.canonicalHex);
    delete leaf.unresolved;
    leaf.childKey = key;
    if (!children.has(key)) children.set(key, {stateBuf, identity});
  });
  return {partition, children};
}
