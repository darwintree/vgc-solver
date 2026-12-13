import {test} from 'node:test';
import * as assert from 'node:assert/strict';
import * as cases from '../src/cases';
import {championsCases, createChampionsBattle} from '../src/champions-cases';
import {BoundedSolver, type BoundedResult} from '../src/bounded-solver';
import {nativeEngineInfo} from '../src/native';
import {createChampionsModBattle} from '../src/engine/ruleset';

const hasNativeCore = nativeEngineInfo() !== null;
const IVS = {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31};
const EVS = {hp: 0, atk: 0, def: 0, spa: 0, spd: 0, spe: 0};

function mon(spec: {species: string; ability: string; moves: string[]; item?: string; nature?: string}) {
  return {
    name: spec.species,
    species: spec.species,
    item: spec.item ?? '',
    ability: spec.ability,
    moves: spec.moves,
    nature: spec.nature ?? 'Hardy',
    evs: EVS,
    ivs: IVS,
    level: 50,
  };
}

function doublesBattle({hp, pp}: {hp: number; pp: number}) {
  const battle = createChampionsModBattle(
    [
      mon({species: 'Incineroar', ability: 'Intimidate', moves: ['Flare Blitz', 'Protect']}),
      mon({species: 'Rillaboom', ability: 'Overgrow', moves: ['Grassy Glide', 'Protect']}),
    ],
    [
      mon({species: 'Gardevoir', ability: 'Synchronize', moves: ['Moonblast', 'Protect']}),
      mon({species: 'Lucario', ability: 'Inner Focus', moves: ['Close Combat', 'Protect']}),
    ],
    {doubles: true}
  );
  for (const side of battle.sides) {
    for (const poke of side.pokemon) {
      poke.hp = hp;
      for (const slot of poke.moveSlots) slot.pp = Math.min(slot.maxpp, pp);
    }
  }
  battle.makeRequest('move');
  return battle;
}

function solve(battle: any, engine: 'native' | 'compact', extra: Record<string, unknown> = {}): BoundedResult {
  return new BoundedSolver({engine, tolerance: 1e-3, maxSearchMs: 10000, ...extra}).solve(battle);
}

function assertNativeContract(result: BoundedResult) {
  assert.equal(result.engine, 'native');
  assert.equal(result.backend, 'sync');
  const rows = result.payoffMatrixLower.length;
  const cols = result.payoffMatrixLower[0]?.length ?? 0;
  assert.equal(result.payoffMatrix.length, rows);
  assert.equal(result.payoffMatrixUpper.length, rows);
  assert.equal(result.payoffMatrixIntervals.length, rows);
  for (let i = 0; i < rows; i++) {
    assert.equal(result.payoffMatrix[i].length, cols);
    assert.equal(result.payoffMatrixUpper[i].length, cols);
    assert.equal(result.payoffMatrixIntervals[i].length, cols);
    for (let j = 0; j < cols; j++) {
      assert.ok(result.payoffMatrixLower[i][j] <= result.payoffMatrixUpper[i][j] + 1e-9);
      assert.equal(result.payoffMatrixIntervals[i][j].lowerBound, result.payoffMatrixLower[i][j]);
      assert.equal(result.payoffMatrixIntervals[i][j].upperBound, result.payoffMatrixUpper[i][j]);
    }
  }
  if (result.p1Strategy.length > 0) {
    const total = result.p1Strategy.reduce((sum, entry) => sum + entry.probability, 0);
    assert.ok(Math.abs(total - 1) <= 1e-6, `p1 weights sum to ${total}`);
  }
  if (result.p2Strategy.length > 0) {
    const total = result.p2Strategy.reduce((sum, entry) => sum + entry.probability, 0);
    assert.ok(Math.abs(total - 1) <= 1e-6, `p2 weights sum to ${total}`);
  }
  assert.equal(result.approximate, !result.exact);
  assert.equal(result.isApproximate, !result.exact);
  assert.equal(typeof result.stats.nodes, 'number');
  assert.equal(result.stats.gpuPriorCalls, 0);
  assert.equal(result.stats.gpuPriorMs, 0);
}

test('native engine: exact priority KO fixture matches compact', {skip: !hasNativeCore}, () => {
  const native = solve(cases.trivialPriorityKO().battle, 'native');
  const compact = solve(cases.trivialPriorityKO().battle, 'compact');
  assertNativeContract(native);
  assert.ok(Math.max(native.lowerBound, compact.lowerBound) <= Math.min(native.upperBound, compact.upperBound) + 1e-5);
  assert.ok(native.converged && compact.converged);
  assert.ok(Math.abs(native.value - compact.value) <= 2e-3);
  assert.ok(Math.abs(native.value - 1) <= 1e-6);
});

test('native engine: Leftovers + Protect 3HKO matches compact', {skip: !hasNativeCore}, () => {
  const native = solve(cases.leftoversThreeHKO().battle, 'native');
  const compact = solve(cases.leftoversThreeHKO().battle, 'compact');
  assertNativeContract(native);
  assert.ok(Math.max(native.lowerBound, compact.lowerBound) <= Math.min(native.upperBound, compact.upperBound) + 1e-5);
  assert.ok(native.converged && compact.converged);
  assert.ok(Math.abs(native.value - compact.value) <= 2e-3);
});

test('native engine: Sucker Punch game matches compact', {skip: !hasNativeCore}, () => {
  const native = solve(cases.suckerPunchGame().battle, 'native');
  const compact = solve(cases.suckerPunchGame().battle, 'compact');
  assertNativeContract(native);
  assert.ok(Math.max(native.lowerBound, compact.lowerBound) <= Math.min(native.upperBound, compact.upperBound) + 1e-5);
  assert.ok(native.converged && compact.converged);
  assert.ok(Math.abs(native.value - compact.value) <= 2e-3);
});

test('native engine: Sucker Punch accuracy variant matches compact', {skip: !hasNativeCore}, () => {
  const native = solve(cases.suckerPunchAccuracyGame().battle, 'native');
  const compact = solve(cases.suckerPunchAccuracyGame().battle, 'compact');
  assertNativeContract(native);
  assert.ok(Math.max(native.lowerBound, compact.lowerBound) <= Math.min(native.upperBound, compact.upperBound) + 1e-5);
  assert.ok(native.converged && compact.converged);
  assert.ok(Math.abs(native.value - compact.value) <= 2e-3);
});

test('native engine: deterministic doubles KO endgames match compact', {skip: !hasNativeCore}, () => {
  for (const {hp, pp} of [{hp: 2, pp: 1}, {hp: 4, pp: 1}, {hp: 6, pp: 1}]) {
    const native = solve(doublesBattle({hp, pp}), 'native');
    const compact = solve(doublesBattle({hp, pp}), 'compact');
    assertNativeContract(native);
    assert.ok(
      Math.max(native.lowerBound, compact.lowerBound) <= Math.min(native.upperBound, compact.upperBound) + 1e-5,
      `hp=${hp} pp=${pp}: native [${native.lowerBound},${native.upperBound}] compact [${compact.lowerBound},${compact.upperBound}]`
    );
    assert.ok(native.converged && compact.converged);
    assert.ok(Math.abs(native.value - compact.value) <= 2e-3);
  }
});

test('native engine: Sucker Punch OHKO/2HKO monotone-box game matches compact', {skip: !hasNativeCore}, () => {
  const native = solve(cases.suckerPunchOHKOTwoHKOGame().battle, 'native', {tolerance: 0.02});
  const compact = solve(cases.suckerPunchOHKOTwoHKOGame().battle, 'compact', {tolerance: 0.02});
  assertNativeContract(native);
  assert.ok(Math.max(native.lowerBound, compact.lowerBound) <= Math.min(native.upperBound, compact.upperBound) + 1e-5);
  assert.ok(native.converged && compact.converged);
  assert.ok(Math.abs(native.value - compact.value) <= 0.02 + 1e-4);
});

test('native engine: high-HP 2v2 doubles soundness matches compact', {skip: !hasNativeCore}, () => {
  const battle = createChampionsModBattle(
    [
      mon({species: 'Incineroar', ability: 'Intimidate', item: 'Sitrus Berry', moves: ['Flare Blitz', 'Protect']}),
      mon({species: 'Rillaboom', ability: 'Overgrow', moves: ['Grassy Glide', 'Protect']}),
    ],
    [
      mon({species: 'Gardevoir', ability: 'Synchronize', item: 'Sitrus Berry', moves: ['Moonblast', 'Protect']}),
      mon({species: 'Lucario', ability: 'Inner Focus', moves: ['Close Combat', 'Protect']}),
    ],
    {doubles: true}
  );
  for (const side of battle.sides) {
    for (const poke of side.pokemon) poke.hp = 100;
  }
  battle.makeRequest('move');

  const battle2 = createChampionsModBattle(
    [
      mon({species: 'Incineroar', ability: 'Intimidate', item: 'Sitrus Berry', moves: ['Flare Blitz', 'Protect']}),
      mon({species: 'Rillaboom', ability: 'Overgrow', moves: ['Grassy Glide', 'Protect']}),
    ],
    [
      mon({species: 'Gardevoir', ability: 'Synchronize', item: 'Sitrus Berry', moves: ['Moonblast', 'Protect']}),
      mon({species: 'Lucario', ability: 'Inner Focus', moves: ['Close Combat', 'Protect']}),
    ],
    {doubles: true}
  );
  for (const side of battle2.sides) {
    for (const poke of side.pokemon) poke.hp = 100;
  }
  battle2.makeRequest('move');

  const native = solve(battle, 'native', {tolerance: 1e-3, maxSearchMs: 5000});
  const compact = solve(battle2, 'compact', {tolerance: 1e-3, maxSearchMs: 3000});
  assertNativeContract(native);
  assert.ok(
    Math.max(native.lowerBound, compact.lowerBound) <= Math.min(native.upperBound, compact.upperBound) + 1e-5,
    `2v2 Sitrus: native [${native.lowerBound},${native.upperBound}] compact [${compact.lowerBound},${compact.upperBound}]`
  );
});

test('native engine: multi-threaded threads=2,4,8 matches threads=1 soundly', {skip: !hasNativeCore}, () => {
  const baseline = solve(cases.suckerPunchOHKOTwoHKOGame().battle, 'native', {tolerance: 0.02, threads: 1});
  assert.ok(baseline.converged);
  for (const threads of [2, 4, 8]) {
    const res = solve(cases.suckerPunchOHKOTwoHKOGame().battle, 'native', {tolerance: 0.02, threads});
    assertNativeContract(res);
    assert.ok(res.converged, `threads=${threads} did not converge`);
    assert.ok(
      Math.max(baseline.lowerBound, res.lowerBound) <= Math.min(baseline.upperBound, res.upperBound) + 1e-5,
      `threads=${threads}: [${res.lowerBound},${res.upperBound}] vs 1T [${baseline.lowerBound},${baseline.upperBound}]`
    );
  }
});

test('native engine: Champions 1v1 Disguise/Torrent/Sitrus/Encore matches compact (1T & 2T)', {skip: !hasNativeCore}, () => {
  const fixture = championsCases('2026-09').find(c => c.id === 'primarina-100-vs-mimikyu-100');
  assert.ok(fixture, 'primarina-100-vs-mimikyu-100 fixture exists');
  const compact = solve(createChampionsBattle(fixture), 'compact', {tolerance: 0.02, lazyCells: false});
  assert.ok(compact.converged, 'compact should converge');
  for (const threads of [1, 2]) {
    const native = solve(createChampionsBattle(fixture), 'native', {tolerance: 0.02, lazyCells: false, threads});
    assertNativeContract(native);
    assert.ok(native.converged, `native threads=${threads} should converge`);
    assert.ok(
      Math.max(native.lowerBound, compact.lowerBound) <= Math.min(native.upperBound, compact.upperBound) + 1e-5,
      `threads=${threads}: native [${native.lowerBound},${native.upperBound}] compact [${compact.lowerBound},${compact.upperBound}]`
    );
    assert.ok(Math.abs(native.value - compact.value) <= 0.02 + 1e-4);
  }
});

test('native engine: maxNodes budget stops without false convergence', {skip: !hasNativeCore}, () => {
  const battle = cases.suckerPunchAccuracyGame().battle;
  const result = solve(battle, 'native', {maxNodes: 4, tolerance: 1e-4});
  assertNativeContract(result);
  if (result.upperBound - result.lowerBound > 1e-4) {
    assert.equal(result.converged, false);
  }
});

test('native engine: fail-closed on unadmitted abilities', {skip: !hasNativeCore}, () => {
  const trace = createChampionsModBattle(
    [mon({species: 'Gardevoir', ability: 'Trace', moves: ['Moonblast', 'Protect']})],
    [mon({species: 'Pikachu', ability: 'Static', moves: ['Seismic Toss']})]
  );
  assert.throws(() => new BoundedSolver({engine: 'native'}).solve(trace), /Native solver cannot run this battle/);

  const imposter = createChampionsModBattle(
    [mon({species: 'Ditto', ability: 'Imposter', moves: ['Transform']})],
    [mon({species: 'Pikachu', ability: 'Static', moves: ['Seismic Toss']})]
  );
  assert.throws(() => new BoundedSolver({engine: 'native'}).solve(imposter), /Native solver cannot run this battle/);
});

test('native engine: engine auto routes admitted battles to native and falls back cleanly', {skip: !hasNativeCore}, () => {
  const result = solve(cases.trivialPriorityKO().battle, 'compact');
  const auto = new BoundedSolver({tolerance: 1e-3, maxSearchMs: 10000}).solve(cases.trivialPriorityKO().battle);
  assert.equal(auto.engine, 'native');
  assert.equal(auto.value, result.value);

  // Unadmitted ability falls back cleanly without throwing.
  const trace = createChampionsModBattle(
    [mon({species: 'Gardevoir', ability: 'Trace', moves: ['Moonblast', 'Protect']})],
    [mon({species: 'Pikachu', ability: 'Static', moves: ['Seismic Toss']})]
  );
  const fallback = new BoundedSolver({tolerance: 0.05, maxSearchMs: 1000}).solve(trace);
  assert.ok(fallback.engine === 'compact' || fallback.engine === 'showdown');
  assert.ok(fallback.lowerBound <= fallback.upperBound + 1e-9);
});
