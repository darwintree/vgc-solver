// Export real dev/13-bulk continuations, or benchmark an exported index.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {dirname, join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {isDeepStrictEqual, parseArgs} from 'node:util';
import {formatSideAction} from '../../dist/src/engine/adapter.js';
import {createChampionsModBattle} from '../../dist/src/engine/ruleset.js';
import {stateFromBattle} from '../../dist/src/engine/state.js';
import {ABI_VERSION, decodePersistentState, encodePersistentState, encodeSideAction,
  legalActionsNative, nativeEngineInfo, roundTripContextAndState, solveBoundedNative,
  stepBattleNative} from '../../dist/src/native/index.js';
import {prepareNativeBattle} from '../../dist/src/native/solve-battle.js';
import {emitBatch, json, outputDirectory, sha} from './inputs.mjs';

const usage = `node scripts/vgc-sided-bench/subgames.mjs --out DIR [--prepared DIR] [--check] [--priority | --adjacent | --duo | --threshold | --trio | --duel-pp | --kick | --crossfire | --stall | --rotation | --aggron | --cell ROW,COL ...]
node scripts/vgc-sided-bench/subgames.mjs --index FILE [--ids ID,ID] [--ms 1000]
  [--workers 1] [--max-nodes 100000] [--tolerance 0.02] [--warmup 0] [--runs 1]`;

const planPath = 'docs/optimization-records/data/2v2-direct-2026-12-17-plan.json';
const defaultSource = {
  split: 'dev', id: '13-bulk', variant: 'base', battleSeed: [1, 2, 3, 4],
  contextSha256: 'fb431d330814050e7fe59d0e1fe0bd0ee72081c66992686680b1ad2ca8514c9c',
  stateSha256: '274ff45374b9226ae189df26703b791f542dfd3de73fe9115508af7de782e06e',
};
const priorityId = '13-1v2-priority';
const duoId = '13-2v1-duo';
const thresholdId = '13-1v1-threshold';
const trioId = '13-1v2-trio';
const focusCommands = ['move 3 +1, move 1 +1', 'move 2 +1, move 4 +1'];

// Each line starts at the same full-PP root. The optional third column marks
// a checkpoint, and the fourth pins a native HP branch in original slot order.
const lines = [
  [
    ['move 1 +2, move 4', 'move 1 +1, move 2 +1', '13-1v2-bulk'],
  ],
  [
    [...focusCommands, '13-1v2-focus'],
    ['pass, move 1 +1', 'move 2 +2, move 1', '13-1v1-aggron-protect'],
  ],
  [
    ['move 3 +1, move 4', 'move 2 +1, move 4 +1', '13-1v2-protect'],
    ['pass, move 1 +1', 'move 2 +2, move 4 +2', '13-1v1-trade'],
    ...Array.from({length: 7}, (_, i) => [
      ['pass, move 4', 'pass, move 4 +2'],
      ['pass, move 1 +2', 'pass, move 1', i === 6 ? '13-1v1-low-pp' : undefined],
    ]).flat(),
  ],
];
const priorityLine = (id, houndstoneHp) => [
  [...focusCommands, undefined, [0, 157, 35, 135]],
  ['pass, move 1 +2', 'move 2 +2, move 4 +2', undefined, [0, 87, 22, 87]],
  ['pass, move 1 +2', 'move 1 +2, move 4 +2', id, [0, houndstoneHp, 22, 36]],
];
// Follow the recorded 39-67 checkpoint through turn two, then play 46 vs 48.
const duoLine = [
  ['move 2, move 4', 'move 3, move 4 +1', undefined, [154, 157, 132, 135]],
  ['move 3 +1, move 1 +1', 'move 2 +2, move 4 +2', undefined, [144, 85, 55, 135]],
  ['move 3 +1, move 3 +1', 'move 2 +2, move 4 +2', duoId, [135, 52, 0, 135]],
];
// Split damage before Pidgeot faints, then use the stronger Last Respects on Skarmory.
const thresholdLine = [
  ['move 3 +1, move 1 +2', 'move 2 +1, move 4 +1', undefined, [0, 157, 66, 107]],
  ['pass, move 1 +1', 'move 2 +2, move 4 +2', thresholdId, [0, 62, 0, 107]],
];
// Follow the recorded 49-68 state, then reach the same HP pair with Skarmory still active.
const trioLine = [
  ['move 3 +1, move 4', 'move 3, move 4 +2', undefined, [154, 157, 132, 135]],
  ['move 3 +1, move 1 +1', 'move 1 +2, move 4 +2', undefined, [144, 105, 69, 135]],
  ['move 3 +1, move 1 +2', 'move 2 +2, move 2 +1', trioId, [0, 62, 26, 107]],
];

// Each pinned line exports its final checkpoint from one uninterrupted replay.
function pin(line, battleSeed) {
  return {id: line.at(-1)[2], line, source: {...defaultSource, battleSeed}};
}
// Alternate attacks into Protect without changing HP. PP and streaks
// come from the replay, including the last turn of the odd-length line.
function duelStall(id, turns) {
  return Array.from({length: turns}, (_, i) => [
    'pass, ' + (i % 2 ? 'move 4' : 'move 1 +2'),
    'pass, ' + (i % 2 ? 'move 4 +2' : 'move 1'),
    i === turns - 1 ? id : undefined,
    [0, 19, 0, 69],
  ]);
}

function kickLine(row, p1, skarmory, aggron, seed) {
  return pin([[p1, 'move 1 +1, move 2 +1', '13-1v2-kick-' + row, [0, 157, skarmory, aggron]]],
    [1, 2, 3, seed]);
}

// Both partners survive Skarmory's knockout. In the longer line the two
// consecutive successful Protects change the PP available for the endgame.
const guardSkarmory = ['move 3 +1, move 4', 'move 3, move 4 +2'];
const aggronOpening = [...guardSkarmory, undefined, [154, 157, 132, 135]];
const aggronExchange = ['move 3 +1, move 1 +1', 'move 2 +2, move 4 +2'];
const repeatedProtect = [
  aggronOpening,
  [...aggronExchange, undefined, [144, 84, 55, 135]],
  ['move 3 +2, move 4', 'move 3, move 1', undefined, [144, 84, 55, 135]],
  [...guardSkarmory, undefined, [144, 84, 55, 135]],
];

const pinnedRoutes = {
  aggron: [
    pin([
      ...repeatedProtect,
      [...aggronExchange, '13-2v1-aggron-12', [134, 12, 0, 135]],
    ], [1, 2, 3, 35984]),
    pin([
      aggronOpening,
      [...aggronExchange, undefined, [144, 80, 52, 135]],
      ['move 3 +2, move 4', 'move 3, move 4 +2', undefined, [140, 80, 52, 123]],
      ['move 3 +1, move 3 +1', 'move 1 +2, move 4 +2', '13-2v1-aggron-47', [132, 47, 0, 123]],
    ], [1, 2, 3, 1367]),
    pin([
      ...repeatedProtect,
      ['move 3 +1, move 3 +1', 'move 2 +2, move 4 +2', '13-2v1-aggron-51', [135, 51, 0, 135]],
    ], [1, 2, 3, 734]),
  ],
  // The target of each attack protects. One continuous replay through the
  // first two changes in legal action counts, with all four HP unchanged.
  rotation: [
    pin(Array.from({length: 16}, (_, i) => {
      const turn = i + 1;
      const id = [2, 7, 8, 14, 15, 16].includes(turn) ? '13-2v2-rotation-' + turn : undefined;
      return [i % 2 ? 'move 2, move 1 +2' : 'move 3 +1, move 4',
        i % 2 ? 'move 2 +1, move 1' : 'move 3, move 4 +2', id, [154, 157, 132, 135]];
    }), defaultSource.battleSeed),
  ],
  stall: [
    // Keeping the weakened partner alive can affect the Protect and PP race.
    pin([
      ['move 3 +1, move 1 +1', 'move 3, move 4 +1', undefined, [69, 157, 132, 135]],
      ['move 2, move 1 +1', 'move 2 +2, move 4 +1', undefined, [69, 119, 83, 135]],
      ['move 3 +1, move 1 +1', 'move 3, move 4 +2', undefined, [69, 87, 83, 135]],
      ['move 3 +1, move 3 +1', 'move 2 +2, move 4 +1', '13-1v2-stall', [0, 45, 9, 135]],
    ], [1, 2, 5, 56125]),
  ],
  crossfire: [
    // Brave Bird KOs Pidgeot before Last Respects. Smart Strike retargets.
    pin([['move 3 +1, move 1 +2', 'move 2 +1, move 4 +1',
      '13-1v2-retarget', [0, 127, 38, 86]]], [1, 2, 5, 41474]),
    // Both allies take friendly fire. Last Respects still gets the KO bonus.
    pin([['move 3 -2, move 1 +2', 'move 2 +1, move 4 -1',
      '13-1v2-crossfire', [0, 91, 62, 50]]], [1, 2, 208, 54071]),
  ],
  kick: [
    kickLine(40, 'move 3 +1, move 1 +1', 68, 135, 9),
    kickLine(49, 'move 3 +1, move 4', 102, 135, 4),
    kickLine(51, 'move 3 +2, move 1 +2', 132, 96, 7),
    kickLine(59, 'move 3 +2, move 4', 132, 123, 4),
  ],
  'duel-pp': [
    pin([
      ['move 3 +2, move 4', 'move 2 +2, move 4 +1', undefined, [66, 157, 132, 123]],
      ['move 3 +1, move 1 +2', 'move 3, move 4 +2', undefined, [66, 125, 132, 96]],
      ['move 2, move 1 +1', 'move 2 +2, move 4 +1', undefined, [66, 84, 85, 96]],
      ['move 3 +1, move 4', 'move 3, move 4 +2', undefined, [66, 84, 85, 96]],
      ['move 3 +1, move 4', 'move 2 +2, move 4 +2', undefined, [56, 84, 55, 96]],
      ['move 2, move 1 +2', 'move 3, move 4 +2', undefined, [56, 52, 55, 69]],
      ['move 3 +1, move 4', 'move 1 +1, move 4 +2', undefined, [0, 52, 22, 69]],
      ['pass, move 3 +1', 'move 1 +2, move 4 +2', undefined, [0, 19, 0, 69]],
      ...duelStall('13-1v1-spent', 8),
    ], [1, 2, 151, 8637]),
    pin([
      ['move 3 +2, move 4', 'move 3, move 4 +2', undefined, [150, 157, 132, 123]],
      ['move 3 +1, move 1 +1', 'move 2 +2, move 4 +2', undefined, [139, 85, 52, 123]],
      ['move 3 +1, move 4', 'move 1 +1, move 4 +1', undefined, [0, 85, 22, 123]],
      ['pass, move 3 +1', 'move 2 +2, move 4 +2', undefined, [0, 52, 0, 123]],
      ['pass, move 4', 'pass, move 4 +2', undefined, [0, 52, 0, 123]],
      ['pass, move 1 +2', 'pass, move 4 +2', undefined, [0, 19, 0, 69]],
      ...duelStall('13-1v1-last', 10),
    ], [1, 2, 3, 40433]),
    pin([
      ['move 3 +2, move 4', 'move 3, move 4 +2', undefined, [150, 157, 132, 123]],
      ['move 3 +1, move 1 +1', 'move 2 +2, move 4 +2', undefined, [139, 85, 49, 123]],
      ['move 3 +1, move 3 +1', 'move 3, move 4 +1', undefined, [58, 85, 49, 123]],
      ['move 3 +1, move 4', 'move 1 +1, move 4 +2', undefined, [0, 85, 19, 123]],
      ['pass, move 3 +1', 'move 2 +2, move 4 +2', undefined, [0, 54, 0, 123]],
      ['pass, move 4', 'pass, move 4 +2', undefined, [0, 54, 0, 123]],
      ['pass, move 1 +2', 'pass, move 4 +2', undefined, [0, 19, 0, 69]],
      ...duelStall('13-1v1-mix', 9),
    ], [1, 2, 89, 48795]),
  ],
  priority: [pin(priorityLine(priorityId, 37), [57841, 6840, 15655, 64809])],
  adjacent: [
    pin(priorityLine('13-1v2-adjacent-30', 30), [1, 2, 10, 23935]),
    pin(priorityLine('13-1v2-adjacent-31', 31), [1, 2, 3, 52926]),
  ],
  duo: [pin(duoLine, [1, 2, 3, 149])],
  threshold: [pin(thresholdLine, [1, 2, 3, 88])],
  trio: [pin(trioLine, [1, 2, 3, 48025])],
};

function indexSource(routes) {
  if (!routes) return defaultSource;
  if (routes.length === 1) return routes[0].source;
  // The root bytes are shared. Each manifest retains its own battleSeed.
  const {battleSeed, ...root} = defaultSource;
  return {...root, battleSeeds: Object.fromEntries(routes.map(r => [r.id, r.source.battleSeed]))};
}

function original(input, prepared, source = defaultSource) {
  const teams = input.sides.map(s => s.team.map(m => structuredClone(m.set)));
  const battle = createChampionsModBattle(...teams, {doubles: true, seed: [...source.battleSeed]});
  for (const [i, side] of battle.sides.entries()) {
    for (const [j, p] of side.pokemon.entries()) {
      p.hp = Math.round(p.maxhp * input.sides[i].team[j].hpPct / 100);
      assert(p.moveSlots.every(m => m.pp === m.maxpp));
    }
  }
  const {ctx, ctxBuf, state} = prepareNativeBattle(battle);
  const stateBuf = encodePersistentState(ctx, state);
  assert.equal(sha(ctxBuf), source.contextSha256, 'Unexpected dev/13-bulk context');
  assert.equal(sha(stateBuf), source.stateSha256, 'Unexpected dev/13-bulk root');
  if (prepared != null) {
    for (const [name, bytes] of [['ctx.bin', ctxBuf], ['state.bin', stateBuf]]) {
      assert(readFileSync(join(prepared, name)).equals(bytes), 'Prepared input mismatch: ' + name);
    }
  }
  return {battle, ctx, ctxBuf, stateBuf, source};
}

const members = state => state.sides.flatMap(s => s.pokemon);
const hp = state => members(state).map(p => p.hp);

function advance({ctx, ctxBuf, battle}, stateBuf, commands, targetHp) {
  const state = decodePersistentState(ctx, stateBuf);
  const actions = commands.map((command, side) => {
    const legal = legalActionsNative(ctxBuf, stateBuf, side);
    const index = legal.findIndex(a => formatSideAction(ctx, state, side, a).command === command);
    assert(index >= 0, 'Illegal action: ' + command);
    const slots = legal[index];
    return {index, command, name: formatSideAction(ctx, state, side, slots).name, slots};
  });
  const step = stepBattleNative(ctxBuf, stateBuf, ...actions.map(a => encodeSideAction(a.slots)));
  assert.equal(step.remainingMass, 0);
  assert(Math.abs(step.outcomes.reduce((sum, o) => sum + o.prob, 0) - 1) < 1e-10);

  // A pinned route must also match the uninterrupted seeded simulator replay.
  // Always carry the whole native branch forward, including fainted history.
  battle.makeChoices(...commands);
  const sim = stateFromBattle(ctx, battle);
  const simulatedHp = hp(sim);
  const expected = targetHp ?? simulatedHp;
  const matches = step.outcomes.filter(o => {
    if (o.terminal !== null || !(o.prob > 0)) return false;
    return isDeepStrictEqual(hp(decodePersistentState(ctx, o.stateBuf)), expected);
  });
  assert.equal(matches.length, 1, 'Expected a unique nonterminal native branch for ' + commands);
  const {stateBuf: next, prob} = matches[0];
  const after = decodePersistentState(ctx, next);
  assert.equal(after.phase.kind, 'turn');
  const record = {actions, probability: prob, hp: hp(after), stateSha256: sha(next)};
  if (targetHp) {
    record.simulatorReplay = isDeepStrictEqual(record.hp, simulatedHp);
    assert(record.simulatorReplay, 'Simulator HP mismatch for ' + commands);
  }
  assert.deepEqual(after.field, sim.field);
  const simulated = members(sim);
  for (const [i, p] of members(after).entries()) {
    const q = simulated[i];
    assert.equal(p.fainted, q.fainted);
    assert.deepEqual(p.pp, q.pp);
    if (!p.fainted) assert.deepEqual(p, q);
  }
  return {next, outcomes: step.outcomes, record};
}

// Replay one simulator branch, export every native branch. A partial family
// must never look like a complete conditional distribution.
function* family(input, prepared, cell) {
  assert(/^(0|[1-9]\d*),(0|[1-9]\d*)$/.test(cell), 'Expected --cell ROW,COL');
  const root = original(input, prepared);
  const {ctx, ctxBuf, stateBuf} = root;
  const state = decodePersistentState(ctx, stateBuf);
  const indices = cell.split(',').map(Number);
  const commands = indices.map((index, side) => {
    const action = legalActionsNative(ctxBuf, stateBuf, side)[index];
    assert(action, 'Illegal root cell ' + cell);
    return formatSideAction(ctx, state, side, action).command;
  });
  const {record, outcomes} = advance(root, stateBuf, commands);
  assert.deepEqual(record.actions.map(a => a.index), indices);
  for (const [i, o] of outcomes.entries()) {
    assert(o.terminal === null && o.prob > 0, 'Expected a fully nonterminal cell ' + cell);
    const child = decodePersistentState(ctx, o.stateBuf);
    const size = child.sides.map(s => s.pokemon.filter(p => !p.fainted).length).join('v');
    const id = '13-' + size + '-cell-' + indices.join('-') + '-' + i;
    const stateSha256 = sha(o.stateBuf);
    const step = {actions: record.actions, probability: o.prob, hp: hp(child), stateSha256,
      simulatorReplay: stateSha256 === record.stateSha256};
    yield checkpoint(root, o.stateBuf, id, [step]);
  }
}

function checkpoint(root, stateBuf, id, steps) {
  const {ctx, ctxBuf, source} = root;
  const rt = roundTripContextAndState(ctxBuf, stateBuf);
  assert(rt.ctxBuf.equals(ctxBuf) && rt.stateBuf.equals(stateBuf));
  const state = decodePersistentState(ctx, stateBuf);
  const survivors = state.sides.map(s => s.pokemon.filter(p => !p.fainted).length);
  assert.equal(survivors.join('v'), id.split('-')[1]);
  const roster = ctx.sides.flatMap(({team}, side) => team.map((spec, slot) => {
    const p = state.sides[side].pokemon[slot];
    const moves = spec.moves.map(m => m.id);
    return {side, slot, species: spec.speciesId, hp: p.hp, maxHp: spec.maxhp, fainted: p.fainted,
      activeTurns: p.activeTurns, protectStreak: p.protectStreak, moves,
      pp: Object.fromEntries(moves.map((m, i) => [m, p.pp[i]])),
      maxPP: Object.fromEntries(spec.moves.map(m => [m.id, m.maxpp]))};
  }));
  const pp = roster.filter(p => !p.fainted).flatMap(p => Object.entries(p.pp));
  const entry = {id, split: source.split, variant: 'base', survivors,
    contextSha256: sha(ctxBuf), stateSha256: sha(stateBuf),
    actionCounts: [0, 1].map(s => legalActionsNative(ctxBuf, stateBuf, s).length),
    minPP: Math.min(...pp.map(([, n]) => n)),
    minOrdinaryPP: Math.min(...pp.filter(([m]) => m !== 'protect').map(([, n]) => n))};
  const manifestBytes = json({schema: 1, abiVersion: ABI_VERSION, ...entry, source, steps, roster});
  const path = join(entry.split, id);
  return {input: {path, ctxBuf, stateBuf, manifestBytes},
    entry: {path, ...entry, manifestSha256: sha(manifestBytes)}};
}

function generate(opts, routes) {
  const dir = outputDirectory(opts.out);
  const plan = JSON.parse(readFileSync(planPath));
  const source = indexSource(routes);
  const input = plan.cases.find(c => c.split === source.split && c.id === source.id);
  const inputs = [], entries = [];
  for (const cell of opts.cell ?? []) {
    for (const snapshot of family(input, opts.prepared, cell)) {
      inputs.push(snapshot.input);
      entries.push(snapshot.entry);
    }
  }
  const selected = routes ?? lines.map(line => ({line, source}));
  for (const {line, source: replaySource} of opts.cell ? [] : selected) {
    const root = original(input, opts.prepared, replaySource);
    let stateBuf = root.stateBuf;
    const steps = [];
    for (const [p1, p2, id, targetHp] of line) {
      const {next, record} = advance(root, stateBuf, [p1, p2], targetHp);
      steps.push(record);
      stateBuf = next;
      if (!id) continue;
      const snapshot = checkpoint(root, stateBuf, id, steps);
      inputs.push(snapshot.input);
      entries.push(snapshot.entry);
    }
  }
  // Different joint actions may reach the same state. Keep each cell's
  // original weights and distinguish their paths in the index.
  assert.equal(new Set(entries.map(e => opts.cell ? e.path : e.stateSha256)).size, entries.length);
  const packages = JSON.parse(readFileSync('package-lock.json')).packages;
  const index = json({schema: 1, abiVersion: ABI_VERSION, source, planPath, seed: plan.seed,
    sim: packages['node_modules/@pkmn/sim'].version, mods: packages['node_modules/@pkmn/mods'].version,
    split: source.split, baseCount: entries.length, entries});
  emitBatch(dir, opts.check, inputs, index);
  return {dir, checked: !!opts.check, count: entries.length, indexSha256: sha(index)};
}

function* benchmark(opts) {
  function integer(key, fallback, min = 1, max = Number.MAX_SAFE_INTEGER) {
    const n = Number(opts[key] ?? fallback);
    assert(Number.isSafeInteger(n) && n >= min && n <= max, 'Invalid --' + key);
    return n;
  }
  const indexBytes = readFileSync(opts.index);
  const index = JSON.parse(indexBytes);
  assert(index.schema === 1 && index.abiVersion === ABI_VERSION && index.entries.length > 0);
  const entryIds = index.entries.map(e => e.id);
  const routes = Object.values(pinnedRoutes).find(group => isDeepStrictEqual(group.map(r => r.id), entryIds));
  assert.deepEqual(index.source, indexSource(routes));
  const ids = opts.ids?.split(',') ?? entryIds;
  const workers = integer('workers', 1, 1, 64);
  const warmup = integer('warmup', 0, 0), runs = integer('runs', 1);
  const tolerance = Number(opts.tolerance ?? 0.02);
  assert(tolerance > 0 && tolerance <= 2, 'Invalid --tolerance');
  const options = {tolerance, threads: workers, maxSearchMs: integer('ms', 1000),
    maxNodes: integer('max-nodes', 100000, 1, 0xffffffff), warmStartRoot: true,
    lazyCells: true, enablePrior: true, selectionPolicy: 'auto'};
  const meta = {backend: 'native', solver: 'bounded', node: process.version, native: nativeEngineInfo(),
    sim: index.sim, mods: index.mods,
    addonSha256: sha(readFileSync('dist/native/vgc_core.node')), indexSha256: sha(indexBytes),
    workers, warmup, runs, options};
  for (const id of ids) {
    const entry = index.entries.find(e => e.id === id);
    assert(entry, 'Unknown subgame ' + id);
    const source = routes?.find(r => r.id === id)?.source ?? defaultSource;
    const dir = join(dirname(opts.index), entry.path);
    function read(name, expected) {
      const bytes = readFileSync(join(dir, name));
      assert.equal(sha(bytes), expected, 'Mismatch ' + join(dir, name));
      return bytes;
    }
    const manifest = JSON.parse(read('manifest.json', entry.manifestSha256));
    assert.equal(entry.contextSha256, source.contextSha256);
    assert.deepEqual(manifest.source, source);
    for (const key of ['id', 'contextSha256', 'stateSha256', 'actionCounts']) {
      assert.deepEqual(manifest[key], entry[key], 'Manifest mismatch: ' + key);
    }
    const ctx = read('ctx.bin', manifest.contextSha256);
    const state = read('state.bin', manifest.stateSha256);
    for (let run = 1 - warmup; run <= runs; run++) {
      const start = performance.now();
      const result = solveBoundedNative(ctx, state, options);
      const totalMs = performance.now() - start;
      const {lowerBound, upperBound, converged, exact, stopReason, stats} = result;
      const width = upperBound - lowerBound;
      assert.equal(converged, width <= tolerance);
      if (run <= 0) continue;
      const timing = {prepareMs: stats.prepareMs, searchMs: stats.searchMs, totalMs};
      assert(Object.values(timing).every(ms => Number.isFinite(ms) && ms >= 0), 'Invalid native timing');
      yield {...meta, source, id, run, stateSha256: entry.stateSha256,
        roster: manifest.roster, actionCounts: manifest.actionCounts, timing,
        lowerBound, upperBound, width, converged, exact, stopReason, stats};
    }
  }
}

export function* subgames(args) {
  const str = {type: 'string'}, flag = {type: 'boolean'};
  const modes = ['cell', ...Object.keys(pinnedRoutes)];
  const {values: opts} = parseArgs({args, options: {
    out: str, prepared: str, check: flag, help: flag, index: str, ids: str, ms: str,
    workers: str, 'max-nodes': str, tolerance: str, warmup: str, runs: str,
    cell: {type: 'string', multiple: true},
    ...Object.fromEntries(Object.keys(pinnedRoutes).map(k => [k, flag])),
  }});
  if (opts.help) return console.log(usage);
  const selected = modes.filter(k => opts[k]);
  if (opts.index !== undefined) {
    assert(opts.out == null && opts.prepared == null && !opts.check && selected.length === 0, usage);
    yield* benchmark(opts);
  } else {
    assert(Object.keys(opts).every(k => ['out', 'prepared', 'check', ...modes].includes(k)), usage);
    assert(selected.length <= 1, usage);
    yield generate(opts, pinnedRoutes[selected[0]]);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  for (const result of subgames(process.argv.slice(2))) console.log(JSON.stringify(result));
}
