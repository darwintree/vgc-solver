import assert from 'node:assert/strict';
import {mkdtempDisposableSync, readFileSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {after, before, test} from 'node:test';
import {encodeSideAction, legalActionsNative, stepBattleNative} from '../../dist/src/native/index.js';
import {sha} from './inputs.mjs';
import {subgames} from './subgames.mjs';

const run = (...args) => [...subgames(args)];
const temp = mkdtempDisposableSync(join(tmpdir(), 'vgc-subgames-'));
const dir = join(temp.path, 'set');
const index = join(dir, 'index.json');
const read = (id, name) => readFileSync(join(dir, 'dev', id, name));
const manifest = id => JSON.parse(read(id, 'manifest.json'));
const priorityDir = join(temp.path, 'priority');
const priorityArgs = ['--out', priorityDir, '--priority'];
const readPriority = name => readFileSync(join(priorityDir, 'dev', '13-1v2-priority', name));
before(() => {
  run('--out', dir);
  run(...priorityArgs);
});
after(() => temp.remove());

test('Aggron endgames replay the knockout with the earned HP and PP of both survivors', () => {
  const out = join(temp.path, 'aggron');
  const args = ['--out', out, '--aggron'];
  const [saved] = run(...args);
  assert.equal(run(...args, '--check')[0].indexSha256, saved.indexSha256);
  const {entries} = JSON.parse(readFileSync(join(out, 'index.json')));
  const paths = [
    [[134, 12, 0, 135], [40, 48], [[20, 8, 11, 20], [10, 16, 20, 5], [20, 14, 5, 16], [7, 8, 20, 8]]],
    [[132, 47, 0, 123], [46, 18], [[20, 8, 12, 20], [11, 16, 19, 6], [20, 15, 6, 16], [8, 8, 20, 8]]],
    [[135, 51, 0, 135], [46, 48], [[20, 8, 11, 20], [11, 16, 19, 5], [20, 15, 5, 16], [7, 8, 20, 8]]],
  ];
  assert.equal(entries.length, paths.length);
  for (const [i, {id, path}] of entries.entries()) {
    const [hp, finish, pp] = paths[i];
    const m = JSON.parse(readFileSync(join(out, path, 'manifest.json')));
    assert.equal(id, '13-2v1-aggron-' + hp[1]);
    assert.deepEqual(m.actionCounts, [100, 10]);
    assert.deepEqual(m.roster.map(p => p.hp), hp);
    assert.deepEqual(m.roster.map(p => p.moves.map(k => p.pp[k])), pp);
    assert.deepEqual(m.roster.map(p => p.protectStreak), [0, 0, 0, 0]);
    assert(m.steps.every(s => s.simulatorReplay));
    assert.deepEqual(m.steps.map(s => s.actions.map(a => a.index)), [
      [49, 68], [40, 48], ...(hp[1] === 47 ? [[59, 68]] : [[59, 60], [49, 68]]), finish,
    ]);
    if (m.steps.length === 5) assert(Math.abs(m.steps[3].probability - 1 / 9) < 1e-12);
  }
});

test('alternating Protect preserves HP while the two teams exhaust their legal defenses', () => {
  const out = join(temp.path, 'rotation');
  const args = ['--out', out, '--rotation'];
  const [saved] = run(...args);
  assert.equal(run(...args, '--check')[0].indexSha256, saved.indexSha256);
  const {entries} = JSON.parse(readFileSync(join(out, 'index.json')));
  assert.deepEqual(entries.map(e => e.actionCounts), [
    [100, 100], [100, 100], [100, 100], [100, 100], [90, 90], [81, 81],
  ]);
  for (const [i, entry] of entries.entries()) {
    const m = JSON.parse(readFileSync(join(out, entry.path, 'manifest.json')));
    const turn = [2, 7, 8, 14, 15, 16][i];
    assert.equal(m.steps.length, turn);
    for (const s of m.steps) {
      assert.deepEqual(s.hp, [154, 157, 132, 135]);
      assert.equal(s.probability, 1);
      assert(s.simulatorReplay);
    }
    const even = Math.floor(turn / 2), odd = turn - even;
    assert.deepEqual(m.roster.map(p => p.protectStreak), turn % 2 ? [0, 1, 1, 0] : [1, 0, 0, 1]);
    assert.deepEqual(m.roster.map(p => p.moves.map(id => p.pp[id])), [
      [20, 8 - even, 16 - odd, 20], [12 - even, 16, 20, 8 - odd],
      [20, 16 - even, 8 - odd, 16], [8 - even, 8, 20, 12 - odd],
    ]);
  }
});

test('seeded Champions replay reproduces the complete doubles checkpoints', () => {
  const [checked] = run('--out', dir, '--check');
  assert.equal(checked.indexSha256, sha(readFileSync(index)));
  const {entries, source} = JSON.parse(readFileSync(index));
  assert.equal(source.id, '13-bulk');
  assert.deepEqual(entries.map(e => e.survivors.join('v')).sort(), ['1v1', '1v1', '1v1', '1v2', '1v2', '1v2']);
  for (const e of entries) {
    const m = manifest(e.id);
    assert.equal(sha(read(e.id, 'ctx.bin')), source.contextSha256);
    assert.equal(sha(read(e.id, 'state.bin')), m.steps.at(-1).stateSha256);
    assert.equal(m.roster.length, 4);
    assert.deepEqual(m.roster.map(p => p.hp), m.steps.at(-1).hp);
    assert(m.steps.every(s => s.probability > 0 && s.probability <= 1));
  }
  const protectedMon = manifest('13-1v2-protect').roster[1];
  assert.deepEqual([protectedMon.protectStreak, protectedMon.pp.protect, protectedMon.maxPP.protect], [1, 7, 8]);
});

test('priority replays the exact HP branches from focus with native PP and history', () => {
  const [checked] = run(...priorityArgs, '--check');
  const bytes = readFileSync(join(priorityDir, 'index.json'));
  assert.equal(checked.indexSha256, sha(bytes));
  const {entries, source} = JSON.parse(bytes);
  assert.deepEqual(entries.map(e => e.id), ['13-1v2-priority']);
  const m = JSON.parse(readPriority('manifest.json'));
  assert.deepEqual(m.source, source);
  assert.deepEqual(source.battleSeed, [57841, 6840, 15655, 64809]);
  assert.deepEqual(m.actionCounts, [10, 100]);
  assert.deepEqual(m.steps.map(s => s.actions.map(a => a.index)), [[40, 37], [1, 48], [1, 18]]);
  assert.deepEqual(m.steps.map(s => s.hp), [[0, 157, 35, 135], [0, 87, 22, 87], [0, 37, 22, 36]]);
  assert(m.steps.every(s => s.simulatorReplay && s.probability > 0));
  assert.deepEqual(m.roster.map(p => p.moves.map(id => p.pp[id])),
    [[20, 8, 15, 20], [9, 16, 20, 8], [19, 14, 8, 16], [8, 8, 20, 9]]);
  assert.deepEqual(m.roster.map(p => p.activeTurns), [0, 3, 3, 3]);
  assert(m.roster.every(p => p.protectStreak === 0));

  const ctx = read('13-1v2-focus', 'ctx.bin');
  let state = read('13-1v2-focus', 'state.bin');
  assert.equal(sha(state), m.steps[0].stateSha256);
  for (const step of m.steps.slice(1)) {
    const actions = step.actions.map((a, side) => encodeSideAction(legalActionsNative(ctx, state, side)[a.index]));
    const {outcomes, remainingMass} = stepBattleNative(ctx, state, ...actions);
    assert.equal(remainingMass, 0);
    const match = outcomes.find(o => o.terminal === null && sha(o.stateBuf) === step.stateSha256);
    assert(match, 'Missing native branch for HP ' + step.hp);
    assert.equal(match.prob, step.probability);
    state = match.stateBuf;
  }
  assert(state.equals(readPriority('state.bin')));
  assert.throws(() => run(...priorityArgs, '--cell', '40,37'), /--priority/);
});

test('adjacent replays two native 1v2 branches differing only in Houndstone HP', () => {
  const out = join(temp.path, 'adjacent'), file = join(out, 'index.json');
  const args = ['--out', out, '--adjacent'];
  const [created] = run(...args);
  assert.equal(created.count, 2);
  assert.equal(run(...args, '--check')[0].indexSha256, sha(readFileSync(file)));
  const {entries, source} = JSON.parse(readFileSync(file));
  assert.deepEqual(entries.map(e => e.id), ['13-1v2-adjacent-30', '13-1v2-adjacent-31']);
  assert.deepEqual(source.battleSeeds, {
    '13-1v2-adjacent-30': [1, 2, 10, 23935],
    '13-1v2-adjacent-31': [1, 2, 3, 52926],
  });
  const priority = JSON.parse(readPriority('manifest.json'));
  const samples = run('--index', file, '--ms', '2', '--max-nodes', '16');
  assert.deepEqual(samples.map(s => s.id), entries.map(e => e.id));
  const [low, high] = entries.map((entry, i) => {
    const load = name => readFileSync(join(out, entry.path, name));
    const m = JSON.parse(load('manifest.json'));
    assert.deepEqual(m.source.battleSeed, source.battleSeeds[entry.id]);
    assert.deepEqual(samples[i].source, m.source);
    assert.deepEqual(m.survivors, [1, 2]);
    assert.deepEqual(m.actionCounts, [10, 100]);
    assert.deepEqual(m.steps.map(s => s.actions.map(a => a.index)), [[40, 37], [1, 48], [1, 18]]);
    assert.deepEqual(m.steps.slice(0, 2), priority.steps.slice(0, 2));
    assert.deepEqual(m.steps[2].hp, [0, 30 + i, 22, 36]);
    assert(m.steps.every(s => s.simulatorReplay && s.probability > 0));
    assert.deepEqual(m.roster.map(p => p.moves.map(id => p.pp[id])),
      [[20, 8, 15, 20], [9, 16, 20, 8], [19, 14, 8, 16], [8, 8, 20, 9]]);
    assert(m.roster.every(p => p.protectStreak === 0));
    assert(load('ctx.bin').equals(readPriority('ctx.bin')));
    const state = load('state.bin');
    assert.equal(sha(state), m.steps[2].stateSha256);
    assert.equal(samples[i].stateSha256, sha(state));
    return state;
  });
  // Compare the full persistent bytes, including history omitted from the roster.
  assert.equal(low.length, high.length);
  assert.deepEqual([...low].flatMap((b, i) => b === high[i] ? [] : [[b, high[i]]]), [[30, 31]]);
});

test('adjacent selects a separate export mode', () => {
  for (const other of [['--priority'], ['--duo'], ['--threshold'], ['--trio'], ['--cell', '40,37']]) {
    assert.throws(() => run('--out', dir, '--adjacent', ...other), /--adjacent/);
  }
  assert.throws(() => run('--index', index, '--adjacent'), /--adjacent/);
});

test('duo reaches 2v1 through the recorded 39-67 state with all four PP histories', () => {
  const out = join(temp.path, 'duo'), file = join(out, 'index.json');
  const args = ['--out', out, '--duo'];
  const [created] = run(...args);
  assert.equal(run(...args, '--check')[0].indexSha256, created.indexSha256);
  const {entries, source} = JSON.parse(readFileSync(file));
  assert.deepEqual(entries.map(e => e.id), ['13-2v1-duo']);
  assert.deepEqual(source.battleSeed, [1, 2, 3, 149]);
  const m = JSON.parse(readFileSync(join(out, entries[0].path, 'manifest.json')));
  assert.deepEqual(m.source, source);
  assert.deepEqual(m.survivors, [2, 1]);
  assert.deepEqual(m.actionCounts, [100, 10]);
  assert.deepEqual(m.steps.map(s => s.actions.map(a => a.index)), [[39, 67], [40, 48], [46, 48]]);
  assert.deepEqual(m.steps.map(s => s.hp), [[154, 157, 132, 135], [144, 85, 55, 135], [135, 52, 0, 135]]);
  assert(m.steps.every(s => s.simulatorReplay && s.probability > 0));
  // The turn-two native state includes earlier Protect use and both teams' move history.
  assert.equal(m.steps[1].stateSha256, 'fc5204a2dd9bd9afb00130d765eeda3e08babcf93efe9dffbbd29ceb088eb63e');
  assert.deepEqual(m.roster.map(p => p.moves.map(id => p.pp[id])),
    [[20, 7, 14, 20], [11, 16, 19, 7], [20, 15, 7, 16], [8, 8, 20, 9]]);
  assert.deepEqual(m.roster.map(p => p.activeTurns), [3, 3, 2, 3]);
  assert(m.roster.every(p => p.protectStreak === 0));

  const [sample] = run('--index', file, '--ms', '2', '--max-nodes', '16');
  assert.deepEqual(sample.source, source);
  assert.equal(sample.stateSha256, m.steps[2].stateSha256);
});

test('duo selects its own export and cannot be mixed with other modes', () => {
  const args = ['--out', join(temp.path, 'mixed'), '--duo'];
  assert.throws(() => run(...args, '--priority'), /--duo/);
  assert.throws(() => run(...args, '--cell', '39,67'), /--duo/);
  assert.throws(() => run('--index', index, '--duo'), /--duo/);
});

function checkPinnedExport(mode, id, seed) {
  const out = join(temp.path, mode), file = join(out, 'index.json');
  const args = ['--out', out, '--' + mode];
  const [created] = run(...args);
  assert.equal(run(...args, '--check')[0].indexSha256, created.indexSha256);
  const {entries, source} = JSON.parse(readFileSync(file));
  assert.deepEqual(entries.map(e => e.id), [id]);
  assert.deepEqual(source.battleSeed, seed);
  const load = name => readFileSync(join(out, entries[0].path, name));
  const m = JSON.parse(load('manifest.json'));
  assert.deepEqual(m.source, source);
  const [sample] = run('--index', file, '--ms', '2', '--max-nodes', '16');
  assert.deepEqual(sample.source, source);
  assert.equal(sample.stateSha256, m.steps.at(-1).stateSha256);
  return {m, ctx: load('ctx.bin'), state: load('state.bin')};
}

test('threshold replays the two-turn split attack and retains both full Protect reserves', () => {
  const {m, ctx, state} = checkPinnedExport('threshold', '13-1v1-threshold', [1, 2, 3, 88]);
  assert.deepEqual(m.survivors, [1, 1]);
  assert.deepEqual(m.actionCounts, [10, 10]);
  assert.deepEqual(m.steps.map(s => s.actions.map(a => a.index)), [[41, 37], [0, 48]]);
  assert.deepEqual(m.steps.map(s => s.hp), [[0, 157, 66, 107], [0, 62, 0, 107]]);
  assert(m.steps.every(s => s.simulatorReplay && s.probability > 0));
  assert.deepEqual(m.roster.map(p => p.moves.map(id => p.pp[id])),
    [[20, 8, 15, 20], [10, 16, 20, 8], [20, 14, 8, 16], [8, 8, 20, 10]]);
  assert.deepEqual(m.roster.map(p => p.activeTurns), [0, 2, 1, 2]);
  assert(m.roster.every(p => p.protectStreak === 0));

  // Neither attack can KO immediately. On turn two either side can win, or
  // both can survive with Aggron in range of Shadow Sneak.
  const rows = legalActionsNative(ctx, state, 0);
  const lastRespects = encodeSideAction(rows[1]), shadowSneak = encodeSideAction(rows[7]);
  const smartStrike = encodeSideAction(legalActionsNative(ctx, state, 1)[8]);
  function exchange(from, move) {
    const result = stepBattleNative(ctx, from, move, smartStrike);
    assert.equal(result.remainingMass, 0);
    return result.outcomes;
  }
  const results = new Set();
  for (const first of exchange(state, lastRespects)) {
    assert.equal(first.terminal, null);
    for (const second of exchange(first.stateBuf, lastRespects)) {
      results.add(second.terminal);
      if (second.terminal === null) {
        assert(exchange(second.stateBuf, shadowSneak).every(o => o.terminal === 1));
      }
    }
  }
  assert.deepEqual(results, new Set([-1, 1, null]));
});

test('trio matches the 1v1 HP pair via the recorded 49-68 state with Skarmory in play', () => {
  const {m, ctx, state} = checkPinnedExport('trio', '13-1v2-trio', [1, 2, 3, 48025]);
  assert.deepEqual(m.survivors, [1, 2]);
  assert.deepEqual(m.actionCounts, [10, 100]);
  assert.deepEqual(m.steps.map(s => s.actions.map(a => a.index)), [[49, 68], [40, 18], [41, 41]]);
  assert.deepEqual(m.steps.map(s => s.hp), [[154, 157, 132, 135], [144, 105, 69, 135], [0, 62, 26, 107]]);
  assert(m.steps.every(s => s.simulatorReplay && s.probability > 0));
  assert.equal(m.steps[1].stateSha256, '494783c98828259709d5d149151e082d21b3dbf54678d6b2bab915a1c1f9c57e');
  assert.deepEqual(m.roster.map(p => p.moves.map(id => p.pp[id])),
    [[20, 8, 13, 20], [10, 16, 20, 7], [19, 15, 7, 16], [8, 7, 20, 10]]);
  assert.deepEqual(m.roster.map(p => p.activeTurns), [2, 3, 3, 3]);
  assert(m.roster.every(p => p.protectStreak === 0));

  const rows = legalActionsNative(ctx, state, 0);
  const attacks = legalActionsNative(ctx, state, 1)[48]; // Brave Bird +2, Smart Strike +2
  function survival(row) {
    const step = stepBattleNative(ctx, state, encodeSideAction(rows[row]), encodeSideAction(attacks));
    assert.equal(step.remainingMass, 0);
    return step.outcomes.reduce((p, o) => p + (o.terminal === null ? o.prob : 0), 0);
  }
  assert.equal(survival(0), 0);
  assert.equal(survival(1), 0);
  assert(Math.abs(survival(6) - 269 / 384) < 1e-12);
});

test('threshold and trio each select a single export mode', () => {
  for (const mode of ['--threshold', '--trio']) {
    const args = ['--out', join(temp.path, 'mixed-pair'), mode];
    for (const other of [['--priority'], ['--duo'], ['--cell', '41,37']]) {
      assert.throws(() => run(...args, ...other), /--threshold/);
    }
    assert.throws(() => run('--index', index, mode), /--threshold/);
  }
  assert.throws(() => run('--out', dir, '--threshold', '--trio'), /--trio/);
});

test('Shadow Sneak lets Houndstone survive a double attack that beats both Last Respects targets', () => {
  const ctx = readPriority('ctx.bin'), state = readPriority('state.bin');
  const rows = legalActionsNative(ctx, state, 0);
  const attacks = legalActionsNative(ctx, state, 1)[48]; // Brave Bird +2, Smart Strike +2
  function outcomes(row) {
    const result = stepBattleNative(ctx, state, encodeSideAction(rows[row]), encodeSideAction(attacks));
    assert.equal(result.remainingMass, 0);
    return result.outcomes;
  }
  for (const row of [0, 1]) {
    assert.deepEqual(outcomes(row).map(o => [o.terminal, o.prob]), [[-1, 1]]);
  }
  const survival = outcomes(6).filter(o => o.terminal === null).reduce((sum, o) => sum + o.prob, 0);
  assert(Math.abs(survival - 23 / 24) < 1e-12);
});

test('alternating Protect spends PP at unchanged HP through native legal actions', () => {
  const early = '13-1v1-trade', late = '13-1v1-low-pp';
  const a = manifest(early), b = manifest(late);
  assert.deepEqual(b.steps.slice(0, a.steps.length), a.steps);
  assert.deepEqual(b.roster.map(p => p.hp), a.roster.map(p => p.hp));
  const ctx = read(early, 'ctx.bin');
  let state = read(early, 'state.bin');
  for (const step of b.steps.slice(a.steps.length)) {
    const actions = step.actions.map(({index, slots}, side) => {
      const legal = legalActionsNative(ctx, state, side);
      assert.deepEqual(legal[index], slots);
      return encodeSideAction(slots);
    });
    const {outcomes} = stepBattleNative(ctx, state, ...actions);
    assert.equal(outcomes.length, 1);
    assert.equal(outcomes[0].terminal, null);
    state = outcomes[0].stateBuf;
    assert.equal(sha(state), step.stateSha256);
  }
  assert(state.equals(read(late, 'state.bin')));
  const [, houndstone, , aggron] = b.roster;
  assert.deepEqual([houndstone.pp.lastrespects, houndstone.pp.protect], [4, 0]);
  assert.deepEqual([aggron.pp.smartstrike, aggron.pp.protect, aggron.protectStreak], [3, 1, 1]);
});

test('native bounded reports one utility interval and timing per measured sample', () => {
  const ids = ['13-1v2-bulk', '13-1v1-low-pp'];
  const samples = run('--index', index, '--ids', ids.join(','), '--ms', '2', '--max-nodes', '16',
    '--warmup', '1', '--runs', '2');
  assert.deepEqual(samples.map(s => [s.id, s.run]), ids.flatMap(id => [[id, 1], [id, 2]]));
  for (const s of samples) {
    assert.equal(s.backend, 'native');
    assert.equal(s.stateSha256, sha(read(s.id, 'state.bin')));
    assert(s.stats.nodes >= 1);
    assert(-1 <= s.lowerBound && s.lowerBound <= s.upperBound && s.upperBound <= 1);
    assert.equal(s.width, s.upperBound - s.lowerBound);
    assert.equal(s.converged, s.width <= s.options.tolerance);
    assert.equal(s.timing.prepareMs, s.stats.prepareMs);
    assert.equal(s.timing.searchMs, s.stats.searchMs);
    assert(s.timing.totalMs >= s.timing.searchMs);
  }
});

test('bounded requires a positive search budget and a matching state', () => {
  assert.throws(() => run('--index', index, '--ms', '0'), /Invalid --ms/);
  for (const [root, id] of [[dir, '13-1v2-focus'], [priorityDir, '13-1v2-priority']]) {
    const path = join(root, 'dev', id, 'state.bin');
    const bytes = readFileSync(path);
    try {
      writeFileSync(path, bytes.subarray(1));
      assert.throws(() => run('--index', join(root, 'index.json'), '--ids', id, '--ms', '1'), /Mismatch .*state\.bin/);
    } finally {
      writeFileSync(path, bytes);
    }
  }
});

test('a full root cell retains every branch and identifies the seeded simulator replay', () => {
  const out = join(temp.path, 'families');
  const args = ['--out', out, '--cell', '40,37', '--cell', '36,37'];
  const [result] = run(...args);
  assert.equal(run(...args, '--check')[0].indexSha256, result.indexSha256);
  const {entries} = JSON.parse(readFileSync(join(out, 'index.json')));
  const data = entries.map(e => JSON.parse(readFileSync(join(out, e.path, 'manifest.json'))));
  for (const [row, count] of [[40, 59], [36, 10]]) {
    const family = data.filter(m => m.steps[0].actions[0].index === row);
    assert.equal(family.length, count);
    assert(family.every(m => m.steps[0].actions[1].index === 37));
    assert(Math.abs(family.reduce((sum, m) => sum + m.steps[0].probability, 0) - 1) < 1e-10);
    const sample = family.filter(m => m.steps[0].simulatorReplay);
    assert.equal(sample.length, 1);
    if (row === 40) {
      assert.equal(sample[0].stateSha256, manifest('13-1v2-focus').stateSha256);
      assert.equal(family.filter(m => m.survivors[1] === 1).length, 17);
    } else {
      assert(family.every(m => m.survivors.join('v') === '2v2' && m.roster[0].protectStreak === 1));
    }
  }
  assert.throws(() => run('--out', out, '--cell', '100,0'), /Illegal root cell/);
});

test('parent backup charges each exact native mass to its own continuation proof', async () => {
  const {conditionalFloor} = await import('./backup.mjs');
  const a = Buffer.of(1), b = Buffer.of(2);
  const step = {remainingMass: 0, outcomes: [
    {terminal: null, stateBuf: a, prob: 23 / 24},
    {terminal: null, stateBuf: b, prob: 1 / 24},
  ]};
  const prices = new Map([[sha(a), 0.375], [sha(b), 0]]);
  assert.equal(conditionalFloor(step, prices), 23 / 64);
  prices.delete(sha(b));
  assert.throws(() => conditionalFloor(step, prices), /continuation proof/);
  assert.throws(() => conditionalFloor({...step, remainingMass: 1 / 24}, prices));
});

test('duel-pp preserves three real resource profiles at the same 1v1 HP', () => {
  const out = join(temp.path, 'duel-pp');
  const args = ['--out', out, '--duel-pp'];
  const [result] = run(...args);
  assert.equal(result.count, 3);
  assert.equal(run(...args, '--check')[0].indexSha256, result.indexSha256);
  const {entries, source} = JSON.parse(readFileSync(join(out, 'index.json')));
  const profiles = {
    '13-1v1-spent': [[5, 16, 19, 0], [4, 8, 20, 0], [1, 0], [9, 7]],
    '13-1v1-last': [[5, 16, 19, 0], [3, 8, 20, 1], [1, 0], [9, 10]],
    '13-1v1-mix': [[5, 16, 18, 1], [3, 8, 20, 1], [0, 1], [10, 10]],
  };
  assert.deepEqual(entries.map(e => e.id), Object.keys(profiles));
  for (const entry of entries) {
    const load = name => readFileSync(join(out, entry.path, name));
    const m = JSON.parse(load('manifest.json'));
    assert.deepEqual(m.source.battleSeed, source.battleSeeds[entry.id]);
    assert.deepEqual(m.survivors, [1, 1]);
    assert.equal(m.steps.length, 16);
    assert(m.steps.every(s => s.simulatorReplay && s.probability > 0));
    assert.deepEqual(m.steps.at(-1).hp, [0, 19, 0, 69]);
    const [, h, , a] = m.roster;
    const pp = p => p.moves.map(id => p.pp[id]);
    const ctx = load('ctx.bin'), state = load('state.bin');
    assert.equal(sha(state), m.steps.at(-1).stateSha256);
    const counts = [0, 1].map(s => legalActionsNative(ctx, state, s).length);
    assert.deepEqual([pp(h), pp(a), [h.protectStreak, a.protectStreak], counts], profiles[m.id]);
  }
  assert.throws(() => run(...args, '--threshold'), /--duel-pp/);
});

test('kick exports the played 1v2 outcomes of the four Brave Bird openings', () => {
  const out = join(temp.path, 'kick');
  const args = ['--out', out, '--kick'];
  const [result] = run(...args);
  assert.equal(result.count, 4);
  assert.equal(run(...args, '--check')[0].indexSha256, result.indexSha256);
  const {entries, source} = JSON.parse(readFileSync(join(out, 'index.json')));
  const hp = new Map([[40, [68, 135]], [49, [102, 135]], [51, [132, 96]], [59, [132, 123]]]);
  assert.deepEqual(entries.map(e => e.id), [...hp.keys()].map(i => '13-1v2-kick-' + i));
  for (const entry of entries) {
    const m = JSON.parse(readFileSync(join(out, entry.path, 'manifest.json')));
    assert.deepEqual(m.source.battleSeed, source.battleSeeds[entry.id]);
    assert.deepEqual(m.survivors, [1, 2]);
    assert.equal(m.steps.length, 1);
    const [step] = m.steps;
    const i = Number(entry.id.split('-').at(-1));
    assert.deepEqual(step.actions.map(a => a.index), [i, 1]);
    assert.deepEqual(step.hp, [0, 157, ...hp.get(i)]);
    assert(step.simulatorReplay && step.probability > 0);
    const [, h, s, a] = m.roster;
    const pp = p => p.moves.map(id => p.pp[id]);
    const protectedH = i === 49 || i === 59;
    assert.equal(h.protectStreak, Number(protectedH));
    assert.deepEqual(pp(h), protectedH ? [12, 16, 20, 7] : [11, 16, 20, 8]);
    assert.deepEqual(pp(s), [19, 16, 8, 16]);
    assert.deepEqual(pp(a), [8, 7, 20, 12]);
  }
  assert.throws(() => run(...args, '--duel-pp'), /--kick/);
});

test('stall retains the weakened partner and equal Protect and Smart Strike reserves', () => {
  const {m} = checkPinnedExport('stall', '13-1v2-stall', [1, 2, 5, 56125]);
  assert.deepEqual(m.survivors, [1, 2]);
  assert.deepEqual(m.steps.map(s => s.actions.map(a => a.index)), [[40, 67], [30, 47], [40, 68], [46, 47]]);
  assert(m.steps.every(s => s.simulatorReplay && s.probability > 0));
  assert.deepEqual(m.roster.map(p => p.hp), [0, 45, 9, 135]);
  assert.deepEqual(m.roster.map(p => p.moves.map(k => p.pp[k])), [
    [20, 7, 13, 20], [9, 16, 19, 8], [20, 14, 6, 16], [8, 8, 20, 8],
  ]);
  assert(m.roster.every(p => p.protectStreak === 0));
});

test('crossfire reproduces the switch to solo Last Respects within the turn', () => {
  const out = join(temp.path, 'crossfire');
  const args = ['--out', out, '--crossfire'];
  const [created] = run(...args);
  assert.equal(created.count, 2);
  assert.equal(run(...args, '--check')[0].indexSha256, created.indexSha256);
  const {entries} = JSON.parse(readFileSync(join(out, 'index.json')));
  const expected = [
    ['13-1v2-retarget', [41, 37], [0, 127, 38, 86], 1218816],
    ['13-1v2-crossfire', [61, 39], [0, 91, 62, 50], 5888],
  ];
  for (const [i, e] of entries.entries()) {
    const [id, cell, hp, weight] = expected[i];
    const m = JSON.parse(readFileSync(join(out, e.path, 'manifest.json')));
    assert.equal(e.id, id);
    assert.deepEqual(m.actionCounts, [10, 100]);
    assert.equal(m.steps.length, 1);
    const [step] = m.steps;
    assert(step.simulatorReplay);
    assert.deepEqual(step.actions.map(a => a.index), cell);
    assert.deepEqual(step.hp, hp);
    assert(Math.abs(step.probability * (4 * 384 ** 4) - weight) < 0.001);
    assert.deepEqual(m.roster.map(p => p.moves.map(k => p.pp[k])), [
      [20, 8, 15, 20], [11, 16, 20, 8], [20, 15, 8, 16], [8, 8, 20, 11],
    ]);
    assert(m.roster.every(p => p.protectStreak === 0));
  }
});
