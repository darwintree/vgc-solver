import {createHash} from 'node:crypto';
import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {publicHpCandidates} from '../dist/src/replay-endgame.js';
import {loadReplayCase} from './vgc-endgame-bench.mjs';
import {prepareNativeBattle} from '../dist/src/native/solve-battle.js';
import {encodePersistentState, legalActionsNative} from '../dist/src/native/index.js';
import {formatSideAction} from '../dist/src/engine/adapter.js';

const [id, dir, mode] = process.argv.slice(2);
if (!id || !dir || (mode && mode !== '--check')) {
  throw new Error('Usage: node scripts/vgc-proof-input.mjs ID_rN DIRECTORY [--check]');
}
const start = performance.now();
const replay = loadReplayCase(id);
const {battle, hpEvidence, witness, verifiedEvents} = replay;
const {ctx, ctxBuf, state} = prepareNativeBattle(battle);
const stateBuf = encodePersistentState(ctx, state);
const hash = bytes => createHash('sha256').update(bytes).digest('hex');
const roster = battle.sides.flatMap(s => s.pokemon.filter(p => !p.fainted)).map((p, i) => {
  const {token, candidates} = hpEvidence[i];
  const compatible = witness
    ? publicHpCandidates(p.maxhp, token) : candidates;
  if (!compatible.includes(p.hp)) throw new Error(`Incompatible HP for ${p.species.name} at ${token}`);
  return {
    species: p.species.name, active: p.isActive, hp: p.hp, maxHp: p.maxhp, token, candidates: compatible, statPoints: p.set.evs,
    status: p.status, ability: p.ability, item: p.item, nature: p.set.nature,
    stats: p.storedStats, stages: p.boosts, pp: Object.fromEntries(p.moveSlots.map(m => [m.id, m.pp])),
  };
});
const actions = [0, 1].map(s => legalActionsNative(ctxBuf, stateBuf, s).map(action => {
  const {name, command} = formatSideAction(ctx, state, s, action);
  return {name, command};
}));
const manifest = {
  replay: replay.id, turn: replay.targetTurn,
  sourceSha256: hash(readFileSync(join('data/champions-replays/doubles', replay.id + '.json'))),
  contextSha256: hash(ctxBuf), stateSha256: hash(stateBuf),
  verifiedEvents, witness,
  projection: witness ? 'One feasible stat allocation verified against the full public replay'
    : 'Public team sheet with zero stat points and first compatible integer HP per report',
  field: state.field, roster, actions,
};
if (!mode) mkdirSync(dir, {recursive: true});
for (const [file, bytes] of [
  ['ctx.bin', ctxBuf], ['state.bin', stateBuf],
  ['manifest.json', Buffer.from(JSON.stringify(manifest, null, 2) + '\n')],
]) {
  const path = join(dir, file);
  if (mode) {
    if (!readFileSync(path).equals(bytes)) throw new Error('Input mismatch in ' + path);
  } else {
    writeFileSync(path, bytes, {flag: 'wx'});
  }
}
console.log(JSON.stringify({
  id, verifiedEvents, turn: manifest.turn, projection: manifest.projection, actions: actions.map(a => a.length),
  contextSha256: manifest.contextSha256, stateSha256: manifest.stateSha256,
  prepareMs: performance.now() - start,
}));
