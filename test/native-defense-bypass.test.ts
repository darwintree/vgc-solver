import * as assert from 'node:assert/strict';
import {test} from 'node:test';
import {
  canonicalStateKey, compileContextFromBattle, createChampionsModBattle, parseShowdownCommand,
  stateFromBattle, stepBattle, type WeightedState,
} from '../src/engine';
import {
  checkAdmission, decodePersistentState, encodePersistentState, encodeSideAction,
  encodeStaticContext, loadNativeCore, stepBattleNative,
} from '../src/native';
import {enumerateTurn, restoreBattle, snapshotBattle} from '../src/showdown-adapter';

function checkTurn(move: string, defense: number, evasion: number, accuracy: number, hitChance: number) {
  test(`${move} vs @pkmn/sim (Def ${defense}, evasion ${evasion}, accuracy ${accuracy})`, async t => {
    const battle = createChampionsModBattle(
      [{species: 'Scizor', ability: 'Swarm', moves: [move], level: 50}],
      [{species: 'Milotic', ability: 'Competitive', moves: ['Calm Mind'], level: 50}],
    );
    const user = battle.p1.active[0];
    const target = battle.p2.active[0];
    user.boosts.atk = -1;
    user.boosts.accuracy = accuracy;
    target.boosts.def = defense;
    target.boosts.evasion = evasion;

    const ctx = compileContextFromBattle(battle);
    const state = stateFromBattle(ctx, battle);
    const a = parseShowdownCommand(ctx, state, 0, 'move 1');
    const b = parseShowdownCommand(ctx, state, 1, 'move 1');
    const sim = enumerateTurn(snapshotBattle(battle), {command: 'move 1'}, {command: 'move 1'});
    assert.notEqual(sim.complete, false);

    // At -1 Attack the largest ordinary roll is 42. A crit ignores that drop
    // and deals at least 61. Milotic survives every roll, including crits.
    const expected = new Map<string, number>();
    let ordinary = 0;
    let critical = 0;
    for (const outcome of sim.outcomes) {
      assert.ok(outcome.snapshot);
      const next = restoreBattle(outcome.snapshot);
      const damage = target.hp - next.p2.active[0].hp;
      if (damage >= 61) critical += outcome.probability;
      else if (damage > 0) ordinary += outcome.probability;
      const key = canonicalStateKey(ctx, stateFromBattle(ctx, next));
      expected.set(key, (expected.get(key) ?? 0) + outcome.probability);
    }
    assert.ok(Math.abs(ordinary - hitChance * 23 / 24) < 1e-9);
    assert.ok(Math.abs(critical - hitChance / 24) < 1e-9);

    function compare(label: string, outcomes: WeightedState[]) {
      const delta = new Map(expected);
      for (const {state, probability} of outcomes) {
        const key = canonicalStateKey(ctx, state);
        delta.set(key, (delta.get(key) ?? 0) - probability);
      }
      let tvd = 0;
      for (const diff of delta.values()) tvd += Math.abs(diff) / 2;
      assert.ok(tvd < 1e-9, `${label} vs @pkmn/sim TVD=${tvd}`);
    }

    const compact = stepBattle(ctx, state, a, b, {mode: 'certified', hpOutputMode: 'discrete'});
    assert.ok(compact.complete);
    compare('TS', compact.outcomes);
    await t.test('Rust', {skip: !loadNativeCore()}, () => {
      const buf = encodeStaticContext(ctx);
      const admission = checkAdmission(buf);
      assert.ok(admission.supported, admission.reason);
      const rust = stepBattleNative(buf, encodePersistentState(ctx, state), encodeSideAction(a), encodeSideAction(b));
      assert.equal(rust.remainingMass, 0);
      compare('Rust', rust.outcomes.map(o => ({state: decodePersistentState(ctx, o.stateBuf), probability: o.prob})));
    });
  });
}

for (const move of ['Sacred Sword', 'Darkest Lariat', 'Chip Away']) {
  checkTurn(move, 2, 3, 0, 1);
  checkTurn(move, -2, -3, -1, 0.75);
}

// A regular physical attack uses both target stages and the user's accuracy.
checkTurn('Strength', 2, 2, -1, 0.5);
