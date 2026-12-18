// Run from the repository root with --prepared DIR --out DIR [--check].
// Prepare the source with node scripts/vgc-proof-input.mjs 2699726408_r2 DIR.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {parseArgs} from 'node:util';
import {loadReplayCase} from '../vgc-endgame-bench.mjs';
import {formatSideAction} from '../../dist/src/engine/adapter.js';
import {legalSideActions} from '../../dist/src/engine/state.js';
import {prepareNativeBattle} from '../../dist/src/native/solve-battle.js';
import {ABI_VERSION, checkAdmission, decodePersistentState, decodeSideActionList, encodePersistentState,
  encodeSideAction, encodeStaticContext, loadNativeCore, roundTripContextAndState} from '../../dist/src/native/index.js';
import {actionKey, inverse, pair, permuteAction, permuteContext, permuteState, plan, reversePlan, variants}
  from './permutation.mjs';
import {emitBatch, json, outputDirectory, sha} from './inputs.mjs';

const id = '2699726408_r2';
const actionHex = slots => encodeSideAction(slots).toString('hex');

function original(source) {
  const bytes = readFileSync(join(source, 'manifest.json'));
  const manifest = JSON.parse(bytes);
  const ctxBuf = readFileSync(join(source, 'ctx.bin'));
  const stateBuf = readFileSync(join(source, 'state.bin'));
  assert.equal(sha(ctxBuf), manifest.contextSha256);
  assert.equal(sha(stateBuf), manifest.stateSha256);
  // The ABI has only a header decoder for static data. Accept the replay's
  // typed context exclusively if both complete encodings match the supplied input.
  const replay = loadReplayCase(id);
  const prepared = prepareNativeBattle(replay.battle);
  const {ctx} = prepared;
  assert.equal(replay.id, manifest.replay);
  assert.equal(replay.targetTurn, manifest.turn);
  assert.equal(sha(readFileSync(join('data/champions-replays/doubles', replay.id + '.json'))), manifest.sourceSha256);
  assert(prepared.ctxBuf.equals(ctxBuf), 'Original static ABI mismatch');
  assert(encodePersistentState(ctx, prepared.state).equals(stateBuf), 'Original state ABI mismatch');
  const state = decodePersistentState(ctx, stateBuf);
  assert.deepEqual(state.field, manifest.field);
  assert.equal(state.phase.kind, 'turn');
  assert.equal(ctx.activeCount, 2);
  assert.equal(ctx.ruleset.id, 'champions');
  for (const side of state.sides) assert.deepEqual(side.active, pair);
  return {ctx, state, ctxBuf, stateBuf, manifest, manifestSha256: sha(bytes)};
}

function describeRoster(ctx, state, raw, back) {
  return ctx.sides.flatMap(({team}, s) => team.map((m, i) => {
    const p = state.sides[s].pokemon[i];
    const baseSide = back.oldToNewSide[s], baseSlot = back.oldToNewSlot[i];
    const r = raw.roster[2 * baseSide + baseSlot];
    const pp = Object.fromEntries(m.moves.map((v, j) => [v.id, p.pp[j]]));
    assert(r.active && !p.fainted && p.hp > 0 && p.hp === r.hp && m.maxhp === r.maxHp);
    assert.equal(m.speciesId, r.species.toLowerCase().replace(/[^a-z0-9]/g, ''));
    assert.equal(m.itemId, r.item);
    assert.equal(m.abilityId, r.ability);
    assert.equal(p.status, r.status);
    assert.deepEqual(m.stats, r.stats);
    assert.deepEqual(p.boosts, ['atk', 'def', 'spa', 'spd', 'spe', 'accuracy', 'evasion'].map(k => r.stages[k]));
    assert.deepEqual(pp, r.pp);
    assert(m.moves.every((v, j) => p.pp[j] > 0 && p.pp[j] <= v.maxpp));
    return {...r, side: s, slot: i, baseSide, baseSlot, pp, moves: m.moves.map(v => v.id),
      itemActive: p.itemActive, activeTurns: p.activeTurns, protectStreak: p.protectStreak};
  }));
}

function make(raw, name, base) {
  const p = plan(name), back = reversePlan(p);
  const ctx = permuteContext(raw.ctx, p), state = permuteState(raw.state, p);
  const ctxBuf = encodeStaticContext(ctx), stateBuf = encodePersistentState(ctx, state);
  const rt = roundTripContextAndState(ctxBuf, stateBuf);
  assert(checkAdmission(ctxBuf).supported && rt.ctxBuf.equals(ctxBuf) && rt.stateBuf.equals(stateBuf));
  assert.deepEqual(rt.teamSizes, [2, 2]);
  const restored = permuteContext(ctx, back);
  assert(encodeStaticContext(restored).equals(raw.ctxBuf), name + ' inverse context');
  const originalState = permuteState(decodePersistentState(ctx, stateBuf), back);
  assert.deepEqual(originalState, raw.state);
  assert(encodePersistentState(restored, originalState).equals(raw.stateBuf), name + ' inverse state');

  const bytes = pair.map(s => loadNativeCore().legalActionsNative(ctxBuf, stateBuf, s));
  const actions = bytes.map((b, s) => {
    const list = decodeSideActionList(b);
    assert.deepEqual(list.map(actionHex).sort(), legalSideActions(ctx, state, s).map(actionHex).sort());
    const entries = list.map((slots, index) => {
      const {command, name} = formatSideAction(ctx, state, s, slots);
      return {index, name, command, slots, key: actionKey(ctx, s, slots, back)};
    });
    assert.equal(new Set(entries.map(a => a.key)).size, entries.length);
    if (!base) assert.deepEqual(entries.map(({name, command}) => ({name, command})), raw.manifest.actions[s]);
    return entries;
  });
  const oldToNewAction = p.oldToNewSide.map((j, s) => {
    const lookup = new Map(actions[j].map(a => [a.key, a.index]));
    const originals = base ? base.actions[s] : actions[s];
    assert.equal(lookup.size, originals.length);
    return originals.map(a => {
      const k = lookup.get(a.key);
      assert(k !== undefined, name + ' missing ' + a.key);
      assert.deepEqual(permuteAction(a.slots, p), actions[j][k].slots);
      assert.deepEqual(permuteAction(actions[j][k].slots, back), a.slots);
      return k;
    });
  });
  const newToOldAction = back.oldToNewSide.map(s => inverse(oldToNewAction[s]));
  const permutation = {...p, oldToNewAction, newToOldSide: back.oldToNewSide, newToOldAction,
    baseContextSha256: raw.manifest.contextSha256, baseStateSha256: raw.manifest.stateSha256,
    baseManifestSha256: raw.manifestSha256};
  const {replay, turn, sourceSha256, projection} = raw.manifest;
  const manifest = {
    schema: 1, id, variant: name, abiVersion: ABI_VERSION, replay, turn, sourceSha256, projection,
    contextSha256: sha(ctxBuf), stateSha256: sha(stateBuf), field: state.field,
    tailwindTurns: state.sides.map(s => s.tailwindTurns), roster: describeRoster(ctx, state, raw.manifest, back),
    actionCounts: actions.map(v => v.length), actionBytesSha256: bytes.map(sha), permutation, actions,
  };
  return {ctxBuf, stateBuf, manifest};
}

const {values: {prepared, out, check = false}} = parseArgs({options: {
  prepared: {type: 'string'},
  out: {type: 'string'},
  check: {type: 'boolean'},
}});
assert(prepared, 'Expected --prepared DIR from scripts/vgc-proof-input.mjs ' + id);
const dir = outputDirectory(out);
const raw = original(prepared);
const entries = [];
const inputs = [];
let base;
for (const name of variants) {
  const {ctxBuf, stateBuf, manifest} = make(raw, name, base);
  base ??= manifest;
  const {variant, contextSha256, stateSha256, actionBytesSha256, actionCounts} = manifest;
  const manifestBytes = json(manifest);
  entries.push({variant, path: variant, contextSha256, stateSha256, actionBytesSha256, actionCounts,
    manifestSha256: sha(manifestBytes)});
  inputs.push({path: variant, ctxBuf, stateBuf, manifestBytes});
}
assert.equal(new Set(entries.map(e => e.contextSha256 + e.stateSha256)).size, entries.length);
const index = json({schema: 1, id, abiVersion: ABI_VERSION, baseManifestSha256: raw.manifestSha256, entries});
emitBatch(dir, check, inputs, index);
console.log(JSON.stringify({dir, check, indexSha256: sha(index), inputs: entries.map(e => [e.variant, ...e.actionCounts])}));
