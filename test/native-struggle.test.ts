import * as assert from 'node:assert/strict';
import {test} from 'node:test';
import {
  compileContextFromBattle, createChampionsModBattle, parseShowdownCommand,
  stateFromBattle, stepBattle, type WeightedState,
} from '../src/engine';
import {
  checkAdmission, decodePersistentState, encodePersistentState, encodeSideAction,
  encodeStaticContext, loadNativeCore, stepBattleNative,
} from '../src/native';
import {enumerateTurn, restoreBattle, snapshotBattle} from '../src/showdown-adapter';

// Isolate the Life Orb Kommo-o from 2698386833_r3 with its PP exhausted.
function struggleTurn(first = 'Calm Mind', second = 'Swords Dance') {
  const battle = createChampionsModBattle([
    {species: 'Kommo-o', ability: 'Soundproof', item: 'Life Orb', moves: ['Protect'], level: 50},
    {species: 'Aerodactyl', ability: 'Unnerve', moves: ['Protect'], level: 50},
  ], [
    {species: 'Milotic', ability: 'Competitive', moves: [first], level: 50},
    {species: 'Scizor', ability: 'Swarm', moves: [second], level: 50},
  ], {doubles: true});
  battle.p1.active[0].moveSlots[0].pp = 0;
  battle.makeRequest('move');
  return battle;
}

function hpDistribution(outcomes: WeightedState[]) {
  const dist = new Map<string, number>();
  for (const {state, probability} of outcomes) {
    const key = state.sides.flatMap(s => s.pokemon.map(p => p.hp)).join(',');
    dist.set(key, (dist.get(key) ?? 0) + probability);
  }
  return dist;
}

function compare(battle: ReturnType<typeof struggleTurn>) {
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  const p1 = 'move struggle, move 1';
  const p2 = battle.p2.active[0].fainted ? 'pass, move 1' : 'move 1, move 1';
  const a = parseShowdownCommand(ctx, state, 0, p1);
  const b = parseShowdownCommand(ctx, state, 1, p2);
  const sim = enumerateTurn(snapshotBattle(battle), {command: p1}, {command: p2});
  assert.notEqual(sim.complete, false);
  const expected = hpDistribution(sim.outcomes.map(o => {
    assert.ok(o.snapshot);
    return {state: stateFromBattle(ctx, restoreBattle(o.snapshot)), probability: o.probability};
  }));
  function check(label: string, outcomes: WeightedState[]) {
    const actual = hpDistribution(outcomes);
    let tvd = 0;
    for (const key of new Set([...expected.keys(), ...actual.keys()])) {
      tvd += Math.abs((actual.get(key) ?? 0) - (expected.get(key) ?? 0)) / 2;
    }
    assert.ok(tvd < 1e-8, `${label} vs @pkmn/sim joint HP TVD=${tvd}`);
  }
  const compact = stepBattle(ctx, state, a, b, {mode: 'certified', hpOutputMode: 'discrete'});
  assert.ok(compact.complete);
  check('TS', compact.outcomes);
  if (loadNativeCore()) {
    const buf = encodeStaticContext(ctx);
    const admission = checkAdmission(buf);
    assert.ok(admission.supported, admission.reason);
    const rust = stepBattleNative(buf, encodePersistentState(ctx, state), encodeSideAction(a), encodeSideAction(b));
    assert.equal(rust.remainingMass, 0);
    check('Rust', rust.outcomes.map(o => ({state: decodePersistentState(ctx, o.stateBuf), probability: o.prob})));
  }
  return compact.outcomes;
}

test('Life Orb Struggle hits one random foe and charges both recoil amounts', () => {
  const battle = struggleTurn();
  const hp = battle.p1.active[0].maxhp;
  const hit = [0, 0];
  for (const {state, probability} of compare(battle)) {
    const [user, foes] = state.sides;
    assert.equal(user.pokemon[0].hp, hp - Math.round(hp / 4) - Math.floor(hp / 10));
    const damaged = foes.pokemon.map((p, i) => p.hp < battle.p2.active[i].hp);
    assert.equal(damaged.filter(Boolean).length, 1);
    hit[damaged.indexOf(true)] += probability;
  }
  for (const mass of hit) assert.ok(Math.abs(mass - 0.5) < 1e-8);
});

test('compute mode samples a single Struggle target with the supplied RNG', () => {
  const battle = struggleTurn();
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  const a = parseShowdownCommand(ctx, state, 0, 'move struggle, move 1');
  const b = parseShowdownCommand(ctx, state, 1, 'move 1, move 1');
  for (const [slot, roll] of [0.25, 0.75].entries()) {
    const {outcomes} = stepBattle(ctx, state, a, b, {mode: 'compute', rng: () => roll});
    assert.equal(outcomes.length, 1);
    assert.equal(outcomes[0].probability, 1);
    const foes = outcomes[0].state.sides[1].pokemon;
    assert.ok(foes[slot].hp < battle.p2.active[slot].hp);
    assert.equal(foes[1 - slot].hp, battle.p2.active[1 - slot].hp);
  }
});

test('Protect keeps its share of Struggle targets and prevents both recoil amounts', () => {
  const battle = struggleTurn('Protect');
  const blocked = compare(battle).filter(o => o.state.sides[0].pokemon[0].hp === battle.p1.active[0].hp);
  assert.ok(Math.abs(blocked.reduce((sum, o) => sum + o.probability, 0) - 0.5) < 1e-8);
});

test('Struggle always hits the remaining foe in slot two', () => {
  const battle = struggleTurn();
  battle.p2.active[0].faint();
  battle.resolveFaints();
  battle.makeRequest('move');
  for (const {state} of compare(battle)) {
    assert.ok(state.sides[1].pokemon[1].hp < battle.p2.active[1].hp);
  }
});

test('Follow Me redirects Struggle to its user', () => {
  const battle = struggleTurn('Calm Mind', 'Follow Me');
  for (const {state} of compare(battle)) {
    assert.equal(state.sides[1].pokemon[0].hp, battle.p2.active[0].hp);
    assert.ok(state.sides[1].pokemon[1].hp < battle.p2.active[1].hp);
  }
});
