import {createHash} from 'node:crypto';
import {spawnSync} from 'node:child_process';
import {closeSync, ftruncateSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync, writeSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {
  decodePersistentState, decodeSessionSnapshot, encodeAdvanceOptions, encodePersistentState,
  encodeSessionOptions, encodeSideAction, hasNativeSessions, legalActionsNative, loadNativeCore, stepBattleNative,
} from '../../dist/src/native/index.js';
import {formatSideAction} from '../../dist/src/engine/adapter.js';
import {prepareNativeBattle} from '../../dist/src/native/solve-battle.js';
import {minNormal, visitMasses} from './mass.mjs';
import {StateLedger, stateKey} from './ledger.mjs';

const inspector = fileURLToPath(new URL('../../native/vgc-core/target/release/examples/inspect_partition', import.meta.url));
export function sha256(...buffers) {
  const hash = createHash('sha256');
  for (const bytes of buffers) hash.update(bytes);
  return hash.digest('hex');
}

// The same ABI and input bytes can describe different rules across builds.
let compatibility;
export function engineCompatibility() {
  return compatibility ??= sha256(readFileSync(new URL('../../dist/native/vgc_core.node', import.meta.url)),
    readFileSync(inspector));
}

export function prepare(source) {
  const p = source.ctxBuf ? source : prepareNativeBattle(source.battle ?? source);
  const stateBuf = p.stateBuf ?? encodePersistentState(p.ctx, p.state);
  return {...p, stateBuf, compat: engineCompatibility(), ctxFingerprint: sha256(p.ctxBuf), fingerprint: sha256(p.ctxBuf, stateBuf)};
}

export function canonicalizeBatch(ctxBuf, states) {
  if (!states.length) return [];
  const dir = mkdtempSync(join(tmpdir(), 'vgc-canonical-'));
  const results = [], slots = [];
  try {
    writeFileSync(join(dir, 'ctx'), ctxBuf);
    // Reuse the same open files between synchronous inspector batches.
    // Leave room for spawn's pipes even under a small descriptor limit.
    for (let i = 0; i < Math.min(512, states.length); i++) {
      try {
        slots.push({fd: openSync(join(dir, String(i)), 'wx'), length: 0});
      } catch (err) {
        if (err.code !== 'EMFILE' || slots.length < 16) throw err;
        for (const slot of slots.splice(-8)) closeSync(slot.fd);
        break;
      }
    }
    for (let start = 0; start < states.length; start += slots.length) {
      const files = states.slice(start, start + slots.length).map((buf, i) => {
        const slot = slots[i];
        if (writeSync(slot.fd, buf, 0, buf.length, 0) !== buf.length) throw new Error('Short inspector input write');
        if (buf.length < slot.length) ftruncateSync(slot.fd, buf.length);
        slot.length = buf.length;
        return String(i);
      });
      // Keep Ctrl-C on the CLI process. Finish this atomic batch before yielding.
      const result = spawnSync(inspector, ['canonicalize', 'ctx', ...files],
        {cwd: dir, detached: true, encoding: 'utf8', maxBuffer: 32 * 1024 ** 2});
      if (result.error || result.status !== 0) throw result.error ?? new Error(result.stderr || 'Canonicalization failed');
      const lines = result.stdout.trim().split('\n');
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
    for (const slot of slots) closeSync(slot.fd);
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
        lowerBound: result.lowerBound, upperBound: result.upperBound,
        x, y, stopReason, focusSatisfied, retainedBytes, advanceSearchMs};
    },
    close() {
      if (!closed) core.closeSessionNative(id);
      closed = true;
    },
  };
}

function aliveCounts(state) {
  return state.sides.map(side => side.pokemon.filter(mon => mon.hp > 0).length);
}

// v8 previews written before the scheduling hint have only the stepping bytes.
export function childAlive(ctx, child) {
  return child.alive ??= aliveCounts(decodePersistentState(ctx, child.stateBuf));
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
    game.alive = aliveCounts(state);
    game.merge({...snap, key: game.key});
    return game;
  } finally {
    session.close();
  }
}

function outcomeField(outcome, key) {
  if (!outcome || !Object.hasOwn(outcome, key)) throw new Error('Invalid native outcome field: ' + key);
  return outcome[key];
}

// A forced replacement is itself a conditional distribution. Keep each factor
// intact, including its own unknown mass, even if a path product underflows.
export function stepPair(prepared, parent, row, col, maxOutcomes = Infinity, retainedKeys = [], maxRawLeaves = Infinity) {
  const {ctx, ctxBuf, ctxFingerprint} = prepared;
  if (parent.ctxFingerprint !== ctxFingerprint || !parent.rows.includes(row) || !parent.cols.includes(col)) {
    throw new Error('Invalid parent or action pair');
  }
  const leaves = [];
  function step(buf, a, b, depth) {
    const result = stepBattleNative(ctxBuf, buf, a, b);
    if (!result || !Object.hasOwn(result, 'outcomes') || !Array.isArray(result.outcomes) ||
        !Object.hasOwn(result, 'remainingMass')) throw new Error('Invalid native step result');
    const outcomes = Array.from(result.outcomes, outcome => {
      const probability = outcomeField(outcome, 'prob');
      const terminal = outcomeField(outcome, 'terminal');
      const stateBuf = outcomeField(outcome, 'stateBuf');
      if (!Number.isFinite(probability) || probability <= 0 || ![null, -1, 0, 1].includes(terminal) ||
          !Buffer.isBuffer(stateBuf) || !stateBuf.length) throw new Error('Invalid native outcome payload');
      if (probability < minNormal) return {probability, unresolved: true};
      if (terminal !== null) return {probability, terminal};
      const state = decodePersistentState(ctx, stateBuf);
      if (depth < 8 && state.phase.kind === 'switch') {
        const left = legalActionsNative(ctxBuf, stateBuf, 0);
        const right = legalActionsNative(ctxBuf, stateBuf, 1);
        if (left.length === 1 && right.length === 1) {
          return {probability, forced: step(stateBuf, encodeSideAction(left[0]), encodeSideAction(right[0]), depth + 1)};
        }
      }
      const leaf = {probability, unresolved: true};
      leaves.push({leaf, stateBuf, alive: aliveCounts(state)});
      return leaf;
    });
    return {outcomes, remainingMass: result.remainingMass};
  }
  const partition = step(parent.stateBuf, Buffer.from(parent.actions1[row], 'hex'),
    Buffer.from(parent.actions2[col], 'hex'), 0);
  if (leaves.length > maxRawLeaves) return null;
  // Byte-identical raw paths need just one inspector input. Distinct raw
  // states still go through full native canonicalization before grouping.
  const unique = new Map(), buffers = [];
  for (const entry of leaves) {
    const bytes = entry.stateBuf.toString('base64');
    if (!unique.has(bytes)) unique.set(bytes, buffers.push(entry.stateBuf) - 1);
    entry.index = unique.get(bytes);
  }
  const identities = canonicalizeBatch(ctxBuf, buffers);
  const groups = new Map(), byLeaf = new Map();
  leaves.forEach(({leaf, stateBuf, index, alive}) => {
    const identity = identities[index];
    const key = stateKey(ctxFingerprint, identity.canonicalHex);
    if (!groups.has(key)) groups.set(key, {key, stateBuf, identity, alive, mass: 0n});
    const group = groups.get(key);
    if (Buffer.compare(stateBuf, group.stateBuf) < 0) Object.assign(group, {stateBuf, alive});
    byLeaf.set(leaf, group);
  });
  visitMasses(partition, (leaf, mass) => {
    const group = byLeaf.get(leaf);
    if (group) group.mass += mass;
  });
  // Old checkpoints may have selected individual paths, so reserve those
  // keys first. Mark every matching path, preserving its conditional weight.
  const retained = new Set(retainedKeys);
  for (const key of retained) if (!groups.has(key)) throw new Error('Missing retained successor');
  const ranked = Array.from(groups.values()).sort((a, b) =>
    Number(retained.has(b.key)) - Number(retained.has(a.key)) ||
    (a.mass === b.mass ? (a.key < b.key ? -1 : 1) : a.mass > b.mass ? -1 : 1));
  const children = new Map();
  for (const {key, stateBuf, identity, alive} of ranked.slice(0, Math.max(maxOutcomes, retained.size))) {
    children.set(key, {stateBuf: Buffer.from(stateBuf), identity, alive});
  }
  for (const [leaf, {key}] of byLeaf) {
    if (!children.has(key)) continue;
    delete leaf.unresolved;
    leaf.childKey = key;
  }
  return {partition, children, rawLeaves: leaves.length};
}
