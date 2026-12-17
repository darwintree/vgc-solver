import assert from 'node:assert/strict';
import {resolve} from 'node:path';
import {test} from 'node:test';
import type {Battle} from '@pkmn/sim';
import {compileContextFromBattle, legalSideActions, stateFromBattle} from '../src/engine';
import {extractReplayEndgameState, publicHpCandidates} from '../src/replay-endgame';

test('projected replay uses recorded stages for the two leads and switched-out partner', () => {
  const replay = extractReplayEndgameState(resolve(
    'data/champions-replays/doubles/gen9championsvgc2026regmcbo3-2698386833.json'), 3);
  assert.ok(replay);
  assert.deepEqual(replay.battle.p1.pokemon.map(p => [p.species.name, p.boosts.atk, p.boosts.def]),
    [['Kommo-o', 0, -1], ['Aerodactyl', 0, 0], ['Floette-Mega', 0, 0]]);
  assert.equal(replay.battle.p2.active[1].ability, 'contrary');
});

test('2698386833 turn 5 restores the active pair, switched-out bench and both Mega forms', async () => {
  const {loadReplayCase} = await import(resolve('scripts/vgc-endgame-bench.mjs'));
  const {battle, targetTurn, verifiedEvents}: {battle: Battle; targetTurn: number; verifiedEvents: number} = loadReplayCase('2698386833_r3');
  assert.equal(targetTurn, 5);
  assert.equal(verifiedEvents, 130);
  const team = battle.sides.flatMap(side => side.pokemon.filter(p => !p.fainted));
  assert.deepEqual(team.map(p => [p.hp, p.maxhp]), [
    [120, 152], [55, 157], [66, 157], [154, 202], [124, 167], [81, 192],
  ]);
  assert.deepEqual(team.map(p => [p.species.name, p.boosts.atk, p.boosts.def, p.boosts.spd]), [
    ['Kommo-o', 0, -1, 0], ['Aerodactyl', 0, 0, 0], ['Floette-Mega', 0, 0, 0],
    ['Milotic', 0, 0, 0], ['Staraptor-Mega', 0, 2, 2], ['Rillaboom', 0, 0, 0],
  ]);
  assert.deepEqual(team.map(p => p.moveSlots.map(m => m.pp)), [
    [7, 20, 20, 8], [16, 12, 12, 8], [16, 11, 8, 8],
    [20, 20, 12, 12], [16, 5, 7, 16], [12, 18, 12, 16],
  ]);
  assert.equal(battle.field.terrain, 'grassyterrain');
  assert.equal(battle.field.terrainState.duration, 2);
  assert.deepEqual(team.map(p => Math.floor(100 * p.hp / p.maxhp)), [78, 35, 42, 76, 74, 42]);
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  assert.deepEqual(([0, 1] as const).map(s => legalSideActions(ctx, state, s).length), [62, 80]);
});

test('Champions health reports constrain the integer HP for a given maximum', () => {
  assert.deepEqual(publicHpCandidates(155, '35/100'), [55]);
  assert.deepEqual(publicHpCandidates(170, '76/100'), [130]);
  assert.deepEqual(publicHpCandidates(160, '74/100'), [119]);
  assert.deepEqual(publicHpCandidates(150, '78/100'), [117, 118]);
  assert.deepEqual(publicHpCandidates(150, '50/100g'), [76]);
  assert.deepEqual(publicHpCandidates(150, '20/100r'), [30]);
});
