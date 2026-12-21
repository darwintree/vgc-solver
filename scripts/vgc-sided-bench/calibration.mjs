// From the repository root: node scripts/vgc-sided-bench/calibration.mjs <prepared>
// One-turn projections of the native kernel. No search, policy value or root bound.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const require = createRequire(resolve('package.json'));
const {sha} = require('./scripts/vgc-sided-bench/inputs.mjs');
const {createChampionsModBattle} = require('./dist/src/engine/ruleset.js');
const {prepareNativeBattle} = require('./dist/src/native/solve-battle.js');
const {decodePersistentState, decodeSideActionList, encodePersistentState, encodeSideAction,
  legalActionsNative, nativeEngineInfo, stepBattleNative} = require('./dist/src/native/index.js');

const archive = 'docs/optimization-records/data/13-bulk-delay-compact-2026-12-20.json';
const plan = 'docs/optimization-records/data/2v2-direct-2026-12-17-plan.json';
const grid = {
  p1: [10, 13, 16, 19, 30, 33, 36, 39, 50, 53, 56, 59, 80, 83, 86, 89],
  p2: [10, 12, 15, 18, 40, 42, 45, 48, 60, 62, 65, 68, 80, 82, 85, 88],
};
const protect = {p1: [16, 19, 36, 39], p2: [10, 18, 60, 68]};
const horizon = 7;
const massTolerance = 1e-10;
const members = state => state.sides.flatMap(s => s.pokemon);

function readRoot(dir) {
  const ctxBuf = readFileSync(join(dir, 'ctx.bin'));
  const stateBuf = readFileSync(join(dir, 'state.bin'));
  const {input, sides: reports} = JSON.parse(readFileSync(archive));
  assert.deepEqual([...ctxBuf], input.context, 'Prepared context differs from archive');
  assert.deepEqual([...stateBuf], input.state, 'Prepared state differs from archive');

  // Recover the typed context for the native decoder. Never trust move names
  // or PP from a detached manifest. Both encodings must match the actual input.
  const {cases} = JSON.parse(readFileSync(plan));
  const {sides} = cases.find(c => c.split === 'dev' && c.id === '13-bulk');
  const teams = sides.map(s => s.team.map(m => m.set));
  const battle = createChampionsModBattle(...teams, {doubles: true, seed: [1, 2, 3, 4]});
  for (const [i, side] of battle.sides.entries()) {
    for (const [j, p] of side.pokemon.entries()) {
      p.hp = Math.round(p.maxhp * sides[i].team[j].hpPct / 100);
    }
  }
  const prepared = prepareNativeBattle(battle);
  const {ctx, state} = prepared;
  assert(prepared.ctxBuf.equals(ctxBuf), 'Plan context mismatch');
  assert(encodePersistentState(ctx, state).equals(stateBuf), 'Plan state mismatch');
  const root = members(state);
  const roster = ctx.sides.flatMap(s => s.team).map(({speciesId, moves}, i) => {
    const {hp, pp, protectStreak} = root[i];
    assert.equal(protectStreak, 0);
    assert.deepEqual(pp, moves.map(m => m.maxpp), 'Expected full PP');
    assert(moves.some(m => m.id === 'protect'));
    return {species: speciesId, hp, moves: moves.map(m => m.id), pp};
  });
  const actions = [0, 1].map(side => {
    assert.deepEqual(state.sides[side].active, [0, 1]);
    const legal = legalActionsNative(ctxBuf, stateBuf, side);
    for (const {actionBytes} of reports) {
      assert.deepEqual(legal, decodeSideActionList(Buffer.from(actionBytes[side])), 'Action order mismatch');
    }
    return legal;
  });
  return {ctx, ctxBuf, stateBuf, roster, actions};
}

function projectCell({ctx, ctxBuf, stateBuf, roster, actions}, p1, p2) {
  const label = `native cell (${p1},${p2})`;
  const pair = [actions[0][p1], actions[1][p2]];
  const selected = pair.flatMap(action => {
    assert.deepEqual(action.map(a => a.slot), [0, 1], label);
    assert(action.every(a => a.kind === 'move'), label);
    return action.map(a => a.moveIndex);
  });
  const x = selected.map((m, i) => Number(roster[i].moves[m] === 'protect')).join('');
  const step = stepBattleNative(ctxBuf, stateBuf, ...pair.map(encodeSideAction));
  assert.equal(step.remainingMass, 0, label);
  let mass = 0, minPP = Infinity;
  const spent = new Set(), available = new Set(), debits = new Set(), histories = new Set();
  for (const {prob, terminal, stateBuf: bytes} of step.outcomes) {
    assert(terminal === null && prob > 0 && prob <= 1, label);
    mass += prob;
    const child = decodePersistentState(ctx, bytes);
    assert.equal(child.phase.kind, 'turn', label);
    const team = members(child);
    assert.equal(team.length, roster.length, label);
    let delta = '', mask = '', y = '', z = '';
    for (const [i, p] of team.entries()) {
      assert(!p.fainted && p.hp > 0, label);
      const {pp, moves} = roster[i];
      assert(moves[selected[i]], label);
      assert.equal(p.pp.length, pp.length, label);
      if (i === pair[0].length) delta += '/';
      for (let j = 0; j < pp.length; j++) {
        const debit = pp[j] - p.pp[j];
        assert.equal(debit, Number(j === selected[i]), label + ' PP delta');
        delta += debit;
        mask += Number(p.pp[j] >= horizon);
        minPP = Math.min(minPP, p.pp[j]);
        if (moves[j] === 'protect') y += debit;
      }
      z += Number(p.protectStreak > 0);
      if (x[i] === '1') assert.equal(p.protectStreak, Number(!p.lastMoveFailed), label);
    }
    spent.add(delta);
    available.add(mask);
    debits.add(y);
    histories.add(z);
  }
  const massError = Math.abs(mass - 1);
  assert(massError <= massTolerance, label + ' probability mass');
  // Only deterministic projections can be ranked by distinct output labels.
  assert.equal(spent.size, 1, label + ' PP pattern');
  assert.equal(available.size, 1, label + ' PP availability');
  assert.equal(debits.size, 1, label + ' Protect PP');
  assert.equal(histories.size, 1, label + ' Protect history');
  const [p1Debit, p2Debit] = [...spent][0].split('/');
  return {p1, p2, outcomes: step.outcomes.length, massError, minPP,
    p1Debit, p2Debit, available: [...available][0], x, y: [...debits][0], z: [...histories][0]};
}

// After contracting either action axis with ANY probability vector, each
// reply row still has positive mass. Disjoint possible columns imply linear
// independence even when some mixture weights vanish.
function debitBasis(cells, side) {
  const labels = new Map();
  for (const cell of cells) {
    const action = cell[side], debit = cell[side + 'Debit'];
    if (labels.has(action)) assert.equal(labels.get(action), debit, 'Opponent-dependent debit');
    labels.set(action, debit);
  }
  const basis = grid[side].map(a => labels.get(a));
  assert.equal(new Set(basis).size, basis.length, 'Overlapping reply supports');
  return basis;
}

const count = cells => cells.reduce((n, c) => n + c.outcomes, 0);

function protectTensor(cells, slots) {
  const rows = cells.filter(c => protect.p1.includes(c.p1) && protect.p2.includes(c.p2))
    .map(({p1, p2, outcomes, x, y, z}) => ({p1, p2, outcomes, x, y, z}));
  assert.equal(rows.length, protect.p1.length * protect.p2.length);
  assert.equal(new Set(rows.map(r => r.x)).size, 2 ** slots);
  assert(rows.every(r => r.x === r.y));
  // Restrict all three axes to the agreeing labels. Unique X and one
  // observed (Y,Z) per X exclude any other entry in this subtensor.
  const diagonal = rows.filter(r => r.x === r.y && r.y === r.z);
  const exceptions = rows.filter(r => r.x !== r.z);
  return {...protect, axes: ['chosen', 'PP spent', 'protectStreak > 0'],
    pairs: rows.length, outcomes: count(rows), diagonalSize: diagonal.length,
    diagonalOutcomes: count(diagonal), exceptions, diagonal};
}

export function calibrate(dir) {
  const root = readRoot(dir);
  const {ctxBuf, stateBuf, roster, actions} = root;
  const {version, abiVersion} = nativeEngineInfo();
  const cells = grid.p1.flatMap(a => grid.p2.map(b => projectCell(root, a, b)));
  const p1Debits = debitBasis(cells, 'p1'), p2Debits = debitBasis(cells, 'p2');
  const columns = new Set(cells.map(c => c.p1Debit + c.p2Debit));
  assert.equal(columns.size, cells.length, 'PP projection is not injective');
  const masks = new Set(cells.map(c => c.available));
  const minRemainingPP = Math.min(...cells.map(c => c.minPP));
  assert(minRemainingPP >= horizon, 'A move lacks the requested PP budget');
  return {
    schema: 1, scope: 'dev/13-bulk native one-turn projections only',
    node: process.version, native: {version, abiVersion},
    input: {archive, plan, contextSha256: sha(ctxBuf), stateSha256: sha(stateBuf),
      archiveBytesEqual: true, actionCounts: actions.map(a => a.length), roster},
    grid: {...grid, pairs: cells.length, outcomes: count(cells), allFourAlive: true,
      massTolerance, maxMassError: Math.max(...cells.map(c => c.massError))},
    pp: {basis: 'P1-major pairs vs paired debit masks in grid order, one bit per move in roster order',
      p1Debits, p2Debits,
      identityOrder: columns.size, rank: columns.size,
      fixedP1Rank: p2Debits.length, fixedP2Rank: p1Debits.length},
    availability: {horizon, minRemainingPP, masks: [...masks], rank: masks.size},
    protect: protectTensor(cells, roster.length),
  };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  assert.equal(process.argv.length, 3, 'Usage: node scripts/vgc-sided-bench/calibration.mjs <prepared>');
  console.log(JSON.stringify(calibrate(process.argv[2]), null, 2));
}
