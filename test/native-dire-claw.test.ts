import * as assert from 'node:assert/strict';
import {test} from 'node:test';
import {
  canonicalStateKey, compileContextFromBattle, createChampionsModBattle, createMonotoneAnalyzer, parseShowdownCommand,
  stateFromBattle, stepBattle, type DynamicState, type WeightedState,
} from '../src/engine';
import {
  checkAdmission, decodePersistentState, encodePersistentState, encodeSideAction,
  encodeStaticContext, loadNativeCore, stepBattleNative,
} from '../src/native';
import {enumerateTurn, restoreBattle, snapshotBattle} from '../src/showdown-adapter';

function distribution(outcomes: WeightedState[], key: (state: DynamicState) => string) {
  const mass = new Map<string, number>();
  for (const {state, probability} of outcomes) {
    const k = key(state);
    mass.set(k, (mass.get(k) ?? 0) + probability);
  }
  return mass;
}

function assertDistribution(label: string, actual: Map<string, number>, expected: Map<string, number>) {
  let tvd = 0;
  for (const key of new Set([...actual.keys(), ...expected.keys()])) {
    const a = actual.get(key) ?? 0;
    const e = expected.get(key) ?? 0;
    assert.ok(Math.abs(a - e) < 1e-8, `${label} ${key}: got ${a}, expected ${e}`);
    tvd += Math.abs(a - e) / 2;
  }
  assert.ok(tvd < 1e-8, `${label} TVD=${tvd}`);
}

// Champions 0.11.2 rolls 30%, then samples one of psn/par/slp before checking immunity.
// Custom-game sets isolate each ability. All targets survive and attempt Iron Defense second.
const cases = [
  {name: 'each status has a 10% chance', expected: {none: 0.7, psn: 0.1, par: 0.1, slp: 0.1}},
  {name: 'Poison types resist damage and block poison', target: 'Toxapex', targetAbility: 'Regenerator',
    expected: {none: 0.8, psn: 0, par: 0.1, slp: 0.1}},
  {name: 'Electric types block paralysis', target: 'Bellibolt', targetAbility: 'Damp',
    expected: {none: 0.8, psn: 0.1, par: 0, slp: 0.1}},
  {name: 'Insomnia blocks sleep', targetAbility: 'Insomnia',
    expected: {none: 0.8, psn: 0.1, par: 0.1, slp: 0}},
  {name: 'Steel types are immune to the entire hit', target: 'Steelix', targetAbility: 'Sturdy', immune: true,
    expected: {none: 1, psn: 0, par: 0, slp: 0}},
  // DamagingHit follows the move secondary. Poison Touch can add poison only on the 70% clear branch.
  {name: 'Poison Touch resolves after the status roll', userAbility: 'Poison Touch',
    expected: {none: 0.49, psn: 0.31, par: 0.1, slp: 0.1}},
  {name: 'Poison Touch rolls on a plain contact attack too', userAbility: 'Poison Touch', move: 'Tackle',
    expected: {none: 0.7, psn: 0.3, par: 0, slp: 0}},
  {name: 'Stench rolls on an attack without a move secondary', userAbility: 'Stench', move: 'Tackle',
    expected: {none: 1, psn: 0, par: 0, slp: 0}},
  {name: 'Shield Dust blocks both status sources', userAbility: 'Poison Touch', targetAbility: 'Shield Dust',
    expected: {none: 1, psn: 0, par: 0, slp: 0}},
  {name: 'Serene Grace doubles the secondary chance', userAbility: 'Serene Grace',
    expected: {none: 0.4, psn: 0.2, par: 0.2, slp: 0.2}},
  {name: 'Sheer Force boosts damage and suppresses status and Life Orb recoil',
    userAbility: 'Sheer Force', item: 'Life Orb', expected: {none: 1, psn: 0, par: 0, slp: 0}},
];

for (const {name, userAbility = 'Unburden', item = '', move = 'Dire Claw', target = 'Torkoal', targetAbility = 'Shell Armor',
  immune = false, expected: {none, psn, par, slp}} of cases) {
  test(`Champions ${move}: ${name}`, async t => {
    const battle = createChampionsModBattle(
      [{species: 'Sneasler', ability: userAbility, moves: [move], item, level: 50}],
      [{species: target, ability: targetAbility, moves: ['Iron Defense'], level: 50}],
    );
    const ctx = compileContextFromBattle(battle);
    if (move === 'Dire Claw') assert.equal(createMonotoneAnalyzer(ctx).anyAxisAllowed, false);
    const initial = stateFromBattle(ctx, battle);
    const action = {command: 'move 1'};
    const a = parseShowdownCommand(ctx, initial, 0, action.command);
    const b = parseShowdownCommand(ctx, initial, 1, action.command);
    const sim = enumerateTurn(snapshotBattle(battle), action, action);
    assert.notEqual(sim.complete, false);
    const reference = sim.outcomes.map(o => {
      assert.ok(o.snapshot);
      const next = restoreBattle(o.snapshot);
      assert.equal(next.p2.active[0].hp === battle.p2.active[0].hp, immune);
      assert.equal(next.p1.active[0].hp, battle.p1.active[0].hp);
      return {state: stateFromBattle(ctx, next), probability: o.probability};
    });

    // Champions sleep starts at [2, 3, 3] and ticks on the pending action. Full paralysis is 1/8.
    const statuses = distribution(reference, state => {
      const p = state.sides[1].pokemon[0];
      if (p.status === 'slp') return `slp${p.statusTurns}`;
      if (p.status === 'par' && p.pp[0] === initial.sides[1].pokemon[0].pp[0]) return 'immobilized';
      return p.status || 'none';
    });
    assertDistribution('@pkmn/sim', statuses, new Map(Object.entries({
      none, psn, par: par * 7 / 8, immobilized: par / 8, slp1: slp / 3, slp2: 2 * slp / 3,
    })));

    const key = (state: DynamicState) => canonicalStateKey(ctx, state);
    const expected = distribution(reference, key);
    await t.test('TS vs @pkmn/sim', () => {
      const ts = stepBattle(ctx, initial, a, b, {mode: 'certified', hpOutputMode: 'discrete'});
      assert.ok(ts.complete);
      assertDistribution('TS vs @pkmn/sim', distribution(ts.outcomes, key), expected);
    });

    await t.test('Rust vs @pkmn/sim', {skip: !loadNativeCore()}, () => {
      const buf = encodeStaticContext(ctx);
      const admission = checkAdmission(buf);
      assert.ok(admission.supported, admission.reason);
      const rust = stepBattleNative(buf, encodePersistentState(ctx, initial), encodeSideAction(a), encodeSideAction(b));
      assert.equal(rust.remainingMass, 0);
      const outcomes = rust.outcomes.map(o => ({state: decodePersistentState(ctx, o.stateBuf), probability: o.prob}));
      assertDistribution('Rust vs @pkmn/sim', distribution(outcomes, key), expected);
    });
  });
}
