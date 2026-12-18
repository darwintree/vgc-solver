// Run from the repository root with --out DIR [--split dev|frozen|both] [--check].
// Use --plan FILE to reproduce a published draw, or --train-replays DIR to draw from a local corpus.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {parseArgs} from 'node:util';
import {toID} from '@pkmn/sim';
import {createChampionsModBattle} from '../../dist/src/engine/ruleset.js';
import {formatSideAction} from '../../dist/src/engine/adapter.js';
import {prepareNativeBattle} from '../../dist/src/native/solve-battle.js';
import {ABI_VERSION, decodeSideActionList, encodePersistentState, loadNativeCore, roundTripContextAndState}
  from '../../dist/src/native/index.js';
import {design} from './design.mjs';
import {emitBatch, json, outputDirectory, sha} from './inputs.mjs';

const {values: opts} = parseArgs({options: {
  seed: {type: 'string', default: '20261217'},
  split: {type: 'string', default: 'both'},
  out: {type: 'string'},
  variants: {type: 'string', default: ''},
  check: {type: 'boolean'},
  inspect: {type: 'string'},
  plan: {type: 'string'},
  'plan-sha256': {type: 'string'},
  'train-replays': {type: 'string'},
}});
assert(/^(0|[1-9]\d{0,9})$/.test(opts.seed) && Number(opts.seed) <= 0xffffffff, 'Expected a uint32 seed');
assert(['dev', 'frozen', 'both'].includes(opts.split), 'Expected --split dev|frozen|both');
assert(!(opts.check && opts.inspect), '--check and --inspect are mutually exclusive');
const dir = opts.inspect ? undefined : outputDirectory(opts.out);
function readPlan(path) {
  assert(!opts['train-replays'], 'Use either --plan or --train-replays');
  const plan = JSON.parse(readFileSync(path, 'utf8'));
  assert.equal(plan.seed, opts.seed, 'Wrong plan seed');
  assert.equal(sha(JSON.stringify(plan.cases)), plan.planSha256, 'Unexpected plan contents');
  const seen = new Set();
  for (const {split, id} of plan.cases) {
    assert(['dev', 'frozen'].includes(split) && typeof id === 'string' && /^\d{2}-[a-z0-9-]+$/.test(id));
    const key = split + '/' + id;
    assert(!seen.has(key), 'Duplicate input ' + key);
    seen.add(key);
  }
  return plan;
}

const {cases, provenance, planSha256} = opts.plan ? readPlan(opts.plan) : design(opts.seed, opts['train-replays']);
if (opts['plan-sha256'] !== undefined) {
  assert.equal(planSha256, opts['plan-sha256'], 'Sampling plan has changed');
}
const selected = cases.filter(c => opts.split === 'both' || opts.split === c.split);
const withVariants = new Set(opts.variants ? opts.variants.split(',') : []);
for (const id of withVariants) assert(selected.some(c => c.id.startsWith(id + '-')), 'Unknown variant id ' + id);

function transform(input, kind) {
  const copy = structuredClone(input);
  if (kind === 'players') copy.sides.reverse();
  if (kind === 'slots') for (const side of copy.sides) side.team.reverse();
  if (kind === 'moves') for (const side of copy.sides) {
    for (const m of side.team) m.set.moves.reverse();
  }
  return copy;
}

// Actor, move and target identities survive each permutation. A missing
// explicit target means self for every status move in this design.
function actionKey(sides, side, slots) {
  assert.equal(slots.length, 2);
  return slots.map(a => {
    assert(a.kind === 'move' && !a.mega && a.moveIndex >= 0);
    const actor = sides[side].team[a.slot];
    const move = actor.set.moves[a.moveIndex];
    assert(move);
    const target = a.targetSide === undefined ? actor : sides[a.targetSide].team[a.targetSlot];
    assert.equal(target === actor, ['protect', 'swordsdance'].includes(move));
    return [actor.base, move, target.base].join('/');
  }).sort().join('|');
}

function compile(input, variant = 'base', original) {
  const {split, id, kind, hpRange, sides, grassy} = transform(input, variant);
  const teams = sides.map(s => s.team.map(m => structuredClone(m.set)));
  const battle = createChampionsModBattle(teams[0], teams[1], {doubles: true, seed: [1, 2, 3, 4]});
  if (grassy) {
    battle.field.terrain = 'grassyterrain';
    battle.field.terrainState = {id: 'grassyterrain', duration: grassy};
  }
  for (const [i, {team, tailwind}] of sides.entries()) {
    const side = battle.sides[i];
    if (tailwind) side.sideConditions.tailwind = {id: 'tailwind', duration: tailwind};
    for (const [j, m] of team.entries()) {
      const p = side.pokemon[j];
      assert.equal(p.species.id, toID(m.set.species));
      assert.equal(p.ability, m.set.ability);
      assert.equal(p.item, m.set.item);
      assert.deepEqual(p.moveSlots.map(x => x.id), m.set.moves);
      p.hp = Math.max(1, Math.round(p.maxhp * m.hpPct / 100));
      p.boosts.atk = m.atk;
      p.boosts.def = m.def;
    }
  }
  const {ctx, ctxBuf, state} = prepareNativeBattle(battle);
  assert.equal(ctx.ruleset.id, 'champions');
  assert.equal(ctx.activeCount, 2);
  assert.equal(state.phase.kind, 'turn');
  assert.equal(state.field.terrain, grassy ? 'grassy' : '');
  assert.equal(state.field.terrainTurns, grassy);
  const stateBuf = encodePersistentState(ctx, state);
  const rt = roundTripContextAndState(ctxBuf, stateBuf);
  assert(rt.ctxBuf.equals(ctxBuf) && rt.stateBuf.equals(stateBuf), 'Native ABI round trip failed');
  assert.deepEqual(rt.teamSizes, [2, 2]);
  const allPP = [], ordinaryPP = [];
  const roster = sides.flatMap(({team, tailwind}, i) => {
    assert.deepEqual(state.sides[i].active, [0, 1]);
    assert.equal(state.sides[i].tailwindTurns, tailwind);
    return team.map((m, j) => {
      const p = battle.sides[i].pokemon[j];
      const spec = ctx.sides[i].team[j];
      const live = state.sides[i].pokemon[j];
      assert(!spec.megaForme && !Object.keys(spec.altFormes).length);
      assert(['none', 'type-boost', 'life-orb'].includes(spec.itemSpec.archetype));
      assert(p.hp > 0 && p.hp <= p.maxhp && live.hp === p.hp && !live.fainted && live.activeTurns === 0);
      assert.deepEqual(live.boosts, [m.atk, m.def, 0, 0, 0, 0, 0]);
      assert.deepEqual(live.pp, p.moveSlots.map(x => x.maxpp));
      assert(spec.moves.some(x => x.category === 'Physical' && !['fakeout', 'suckerpunch'].includes(x.id)));
      for (const [k, x] of p.moveSlots.entries()) {
        assert(x.pp === x.maxpp && x.pp === spec.moves[k].maxpp && x.pp >= 8 && !x.disabled, x.id);
        allPP.push(x.pp);
        if (x.id !== 'protect' && x.id !== 'fakeout') ordinaryPP.push(x.pp);
      }
      return {side: i, slot: j, ...m.set, baseSpecies: m.base, role: m.role,
        targetHpPct: m.hpPct, hp: live.hp, maxHp: p.maxhp, stats: spec.stats, boosts: live.boosts,
        pp: Object.fromEntries(p.moveSlots.map(x => [x.id, x.pp])),
        maxPP: Object.fromEntries(p.moveSlots.map(x => [x.id, x.maxpp]))};
    });
  });
  if (kind === 'speed-tie') {
    const leads = roster.filter(m => m.role === 'hit');
    assert.equal(leads[0].stats.spe, leads[1].stats.spe);
  }
  const actionBytes = [0, 1].map(i => loadNativeCore().legalActionsNative(ctxBuf, stateBuf, i));
  const actions = actionBytes.map((bytes, i) => {
    const list = decodeSideActionList(bytes);
    const expected = ctx.sides[i].team.reduce((n, p) => n * p.moves.reduce((k, m) =>
      k + (m.target === 'self' ? 1 : m.target === 'adjacentFoe' ? 2 : 3), 0), 1);
    assert.equal(list.length, expected, 'Incomplete native action set');
    const result = list.map((slots, index) => {
      const {command, name} = formatSideAction(ctx, state, i, slots);
      return {index, command, name, key: actionKey(sides, i, slots)};
    });
    assert.equal(new Set(result.map(a => a.key)).size, expected);
    return result;
  });
  const manifest = {
    schema: 1, seed: opts.seed, split, id, variant, source: 'static-champions-doubles',
    abiVersion: ABI_VERSION, contextSha256: sha(ctxBuf), stateSha256: sha(stateBuf),
    hpRange, field: state.field, tailwindTurns: sides.map(s => s.tailwind), roster,
    minPP: Math.min(...allPP), minOrdinaryPP: Math.min(...ordinaryPP),
    actionCounts: actions.map(a => a.length), actionBytesSha256: actionBytes.map(sha), actions,
  };
  if (original) {
    const oldToNewSide = variant === 'players' ? [1, 0] : [0, 1];
    const oldToNewAction = oldToNewSide.map((newSide, oldSide) => {
      const lookup = new Map(actions[newSide].map(a => [a.key, a.index]));
      const map = original.actions[oldSide].map(a => lookup.get(a.key));
      assert(!map.includes(undefined) && new Set(map).size === lookup.size, 'Expected a bijection');
      return map;
    });
    manifest.permutation = {oldToNewSide, oldToNewAction,
      baseContextSha256: original.contextSha256, baseStateSha256: original.stateSha256};
  }
  return {ctxBuf, stateBuf, manifest};
}

function batch() {
  const entries = [];
  const roots = new Set();
  const inputs = [];
  for (const input of selected) {
    const {split, id} = input;
    const variants = withVariants.has(id.slice(0, 2)) ? ['base', 'moves', 'slots', 'players'] : ['base'];
    let original;
    for (const variant of variants) {
      const path = variant === 'base' ? join(split, id) : join('variants', split, id, variant);
      const {ctxBuf, stateBuf, manifest} = compile(input, variant, original);
      original ??= manifest;
      const {contextSha256, stateSha256, actionCounts, minPP, minOrdinaryPP} = manifest;
      const fingerprint = contextSha256 + stateSha256;
      assert(!roots.has(fingerprint), 'Duplicate root ' + path);
      roots.add(fingerprint);
      const manifestBytes = json(manifest);
      entries.push({path, split, id, variant, actionCounts, minPP, minOrdinaryPP,
        contextSha256, stateSha256, manifestSha256: sha(manifestBytes)});
      inputs.push({path, ctxBuf, stateBuf, manifestBytes});
    }
  }
  const versions = JSON.parse(readFileSync('package-lock.json')).packages;
  const index = json({schema: 1, seed: opts.seed, split: opts.split, planSha256, provenance,
    sim: versions['node_modules/@pkmn/sim'].version, mods: versions['node_modules/@pkmn/mods'].version,
    abiVersion: ABI_VERSION, baseCount: selected.length, entries});
  emitBatch(dir, opts.check, inputs, index);
  console.log(JSON.stringify({dir, checked: !!opts.check, baseCount: selected.length, planSha256,
    variants: entries.length - selected.length, indexSha256: sha(index)}));
}

if (opts.inspect) {
  const input = selected.find(c => c.split + '/' + c.id === opts.inspect);
  assert(input, 'Expected --inspect dev/06-speed-tie or another split/id');
  const {manifest} = compile(input);
  const variants = withVariants.has(input.id.slice(0, 2)) ? ['moves', 'slots', 'players'] : [];
  for (const kind of variants) compile(input, kind, manifest);
  console.log(JSON.stringify({...manifest, actions: undefined, variants}, null, 2));
} else {
  batch();
}
