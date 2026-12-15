import * as assert from 'node:assert/strict';
import * as path from 'node:path';
import {test} from 'node:test';
import type {Battle} from '@pkmn/sim';
import {
  canonicalStateKey, compileContextFromBattle, createChampionsModBattle, parseShowdownCommand,
  stateFromBattle, stepBattle, type WeightedState,
} from '../src/engine';
import {
  checkAdmission, decodePersistentState, encodePersistentState, encodeSideAction,
  encodeStaticContext, loadNativeCore, stepBattleNative,
} from '../src/native';
import {enumerateTurn, restoreBattle, snapshotBattle} from '../src/showdown-adapter';
import {extractReplayEndgameState} from './helpers/replay-endgame';

function compare(battle: Battle, p1 = 'move 1', p2 = 'move 1') {
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  const a = parseShowdownCommand(ctx, state, 0, p1);
  const b = parseShowdownCommand(ctx, state, 1, p2);
  const sim = enumerateTurn(snapshotBattle(battle), {command: p1}, {command: p2});
  assert.notEqual(sim.complete, false);

  function distribution(outcomes: WeightedState[]) {
    const dist = new Map<string, number>();
    for (const o of outcomes) {
      const key = canonicalStateKey(ctx, o.state);
      dist.set(key, (dist.get(key) ?? 0) + o.probability);
    }
    return dist;
  }
  const expected = distribution(sim.outcomes.map(o => {
    assert.ok(o.snapshot);
    return {state: stateFromBattle(ctx, restoreBattle(o.snapshot)), probability: o.probability};
  }));
  function check(label: string, outcomes: WeightedState[]) {
    const actual = distribution(outcomes);
    let tvd = 0;
    for (const key of new Set([...expected.keys(), ...actual.keys()])) {
      tvd += Math.abs((expected.get(key) ?? 0) - (actual.get(key) ?? 0)) / 2;
    }
    assert.ok(tvd < 1e-8, `${label} vs @pkmn/sim TVD=${tvd}\n${[...expected][0]}\n${[...actual][0]}`);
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
  return compact.outcomes.map(o => o.state);
}

const mon = (species: string, ability: string, move: string, item = '') =>
  ({species, ability, moves: [move], item, level: 50});
const aero = (move = 'Tailwind') => mon('Aerodactyl', 'Unnerve', move);
const milotic = (move = 'Calm Mind', item = 'Sitrus Berry') => mon('Milotic', 'Competitive', move, item);
const bench = mon('Snorlax', 'Thick Fat', 'Protect');

test('2698386833_r3: Aerodactyl faints, Milotic eats Sitrus at 84/170 before Grassy Terrain', () => {
  const replay = extractReplayEndgameState(path.resolve(__dirname,
    '../../data/champions-replays/doubles/gen9championsvgc2026regmcbo3-2698386833.json'), 3);
  assert.ok(replay);
  const b = replay.battle;
  const milo = b.p2.active[0];
  assert.equal(milo.maxhp, 170);
  milo.hp = 84;
  // Staraptor uses Close Combat on Aerodactyl. Ice Beam targets Protect.
  for (const state of compare(b, 'move 4, move 1', 'move 3 1, move 2 2')) {
    assert.ok(state.sides[0].pokemon[1].fainted);
    assert.equal(state.sides[1].pokemon[0].hp, 136);
    assert.equal(state.sides[1].pokemon[0].itemActive, false);
  }
});

for (const incoming of [bench, mon('Tyranitar', 'Unnerve', 'Protect')]) {
  test(`voluntary switch to ${incoming.species} releases Oran before the incoming ability starts`, () => {
    const b = createChampionsModBattle([aero(), incoming], [milotic('Calm Mind', 'Oran Berry')]);
    b.p2.active[0].hp = 80;
    const [state] = compare(b, 'switch 2');
    assert.equal(state.sides[1].pokemon[0].hp, 90);
  });
}

test('Gastro Acid suppresses Unnerve and releases both Sitrus and Lum', () => {
  const b = createChampionsModBattle([aero(), bench],
    [milotic('Gastro Acid'), mon('Blissey', 'Natural Cure', 'Calm Mind', 'Lum Berry')], {doubles: true});
  b.p2.active[0].hp = 80;
  b.p2.active[1].setStatus('psn');
  const [state] = compare(b, 'move 1, move 1', 'move 1 1, move 1');
  assert.ok(state.sides[0].pokemon[0].gastroAcid);
  assert.equal(state.sides[1].pokemon[0].hp, 122);
  assert.equal(state.sides[1].pokemon[1].status, '');
  assert.ok(state.sides[1].pokemon.every(p => !p.itemActive));
});

test('another active Unnerve still blocks Sitrus when one holder faints', () => {
  const b = createChampionsModBattle([aero(), mon('Tyranitar', 'Unnerve', 'Protect')],
    [milotic('Seismic Toss'), bench], {doubles: true});
  b.p1.active[0].hp = 50;
  b.p2.active[0].hp = 80;
  const [state] = compare(b, 'move 1, move 1', 'move 1 1, move 1');
  assert.ok(state.sides[0].pokemon[0].fainted);
  assert.ok(state.sides[1].pokemon[0].itemActive);
});

test('recoil KO releases Sitrus only on damage rolls at or below half HP', () => {
  const b = createChampionsModBattle([aero('Double-Edge'), bench], [milotic()]);
  b.p1.active[0].hp = 1;
  b.p2.active[0].hp = 147;
  const states = compare(b);
  assert.ok(states.every(s => s.sides[0].pokemon[0].fainted));
  assert.equal(new Set(states.map(s => s.sides[1].pokemon[0].itemActive)).size, 2);
});

test('spread Surf checks berries after the whole hit, including damage to the ally', () => {
  // One live foe avoids irrelevant random target selection. Surf still hits
  // two targets. The ally must take damage before the user's berry activates.
  const b = createChampionsModBattle(
    [aero(), bench, mon('Blissey', 'Natural Cure', 'Protect'), mon('Raichu', 'Static', 'Protect')],
    [mon('Blastoise', 'Torrent', 'Surf', 'Sitrus Berry'), milotic()], {doubles: true});
  b.p1.active[1].faint();
  b.resolveFaints();
  b.p1.active[0].hp = 1;
  b.p2.active[0].hp = 70;
  b.p2.active[1].hp = 1;
  const [state] = compare(b, 'move 1, pass', 'move 1, move 1');
  assert.ok(state.sides[0].pokemon[0].fainted && state.sides[1].pokemon[1].fainted);
  assert.equal(state.sides[1].pokemon[0].hp, 108);
});

test('Double Kick releases the attacker’s Sitrus on a mid-move Unnerve KO', () => {
  const b = createChampionsModBattle([aero(), bench], [milotic('Double Kick')]);
  b.p1.active[0].hp = 13;
  b.p2.active[0].hp = 80;
  const states = compare(b);
  assert.ok(states.every(s => s.sides[0].pokemon[0].fainted && s.sides[1].pokemon[0].hp === 122));
});

test('poison KO releases Pecha after both residual damage ticks', () => {
  const b = createChampionsModBattle([aero(), bench], [milotic('Calm Mind', 'Pecha Berry')]);
  b.p1.active[0].hp = 1;
  b.p1.active[0].setStatus('psn');
  b.p2.active[0].setStatus('psn');
  const [state] = compare(b);
  const p = state.sides[1].pokemon[0];
  assert.deepEqual([p.hp, p.status, p.itemActive], [149, '', false]);
});

test('weather KO releases Sitrus before Grassy Terrain recovery', () => {
  const b = createChampionsModBattle([mon('Persian', 'Unnerve', 'Sandstorm'), bench], [milotic()]);
  b.field.setTerrain('grassyterrain', b.p2.active[0]);
  b.p1.active[0].hp = 1;
  b.p2.active[0].hp = 92;
  const [state] = compare(b);
  assert.equal(state.sides[1].pokemon[0].hp, 134);
});

test('a later KO splits the earlier blocked damage distribution at half HP', () => {
  const b = createChampionsModBattle([aero('Tackle'), bench], [milotic('Seismic Toss')]);
  b.p1.active[0].hp = 50;
  b.p2.active[0].hp = 107;
  const states = compare(b);
  const rolls = states.map(s => s.sides[1].pokemon[0]);
  assert.ok(rolls.some(p => p.itemActive && p.hp === 86));
  assert.ok(rolls.some(p => !p.itemActive && p.hp === 127));
});

test('a U-turn KO releases Sitrus before the pivot request', () => {
  const b = createChampionsModBattle([aero(), bench], [milotic('U-turn'), bench]);
  b.p1.active[0].hp = 1;
  b.p2.active[0].hp = 80;
  const [state] = compare(b);
  assert.equal(state.phase.kind, 'switch');
  assert.equal(state.sides[1].pokemon[0].hp, 122);
});

test('a pivoting Unnerve holder releases Sitrus when its replacement enters', () => {
  const b = createChampionsModBattle([aero('U-turn'), bench], [milotic()]);
  b.p2.active[0].hp = 80;
  b.makeChoices('move 1', 'move 1');
  assert.equal(b.requestState, 'switch');
  const hp = b.p2.active[0].hp;
  const [state] = compare(b, 'switch 2', '');
  assert.equal(state.sides[1].pokemon[0].hp, hp + 42);
});
