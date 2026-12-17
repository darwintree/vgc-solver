import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {readFileSync} from 'node:fs';
import {getChampionsDex, registerChampionsFormats} from '../dist/src/engine/ruleset.js';

const {Battle, Teams} = createRequire(import.meta.url)('@pkmn/sim');
const stats = ['hp', 'atk', 'def', 'spa', 'spd', 'spe'];

function publicEvents(lines) {
  const events = [];
  const start = lines.indexOf('|start');
  assert.ok(start >= 0);
  for (let i = start; i < lines.length; i++) {
    // Simulator split records contain the exact and public versions, in that order.
    if (lines[i].startsWith('|split|')) i += 2;
    if (lines[i].length > 1 && !/^\|(t:|inactive|raw|debug)\|/.test(lines[i])) events.push(lines[i]);
  }
  return events;
}

// Construct a possible history from the public teams and legal random draws.
// Replay the entire log for validation, then separately reconstruct the decision
// boundary. No controlled RNG or future move is supplied to the solver.
export function witnessedBattle(replayPath, witness) {
  const raw = JSON.parse(readFileSync(replayPath, 'utf8'));
  assert.equal(raw.id, witness.replay);
  registerChampionsFormats();
  const format = getChampionsDex().formats.get(raw.formatid);
  assert.equal(format.mod, 'champions');
  function player(side) {
    const sheet = Teams.unpack(raw.log.split(`|showteam|p${side + 1}|`)[1].split('\n')[0]);
    const team = witness.teams[side].map(([species, ...values]) => {
      const set = sheet.find(p => p.species === species);
      assert.ok(set, species);
      assert.equal(values.length, 6);
      assert.ok(values.every(v => Number.isInteger(v) && v >= 0 && v <= 32));
      assert.ok(values.reduce((a, b) => a + b) <= 66);
      return {...set, name: species.replace(/-(Hisui|Eternal)$/, ''),
        evs: Object.fromEntries(stats.map((k, i) => [k, values[i]]))};
    });
    assert.equal(team.length, 4);
    assert.equal(new Set(team.map(p => p.species)).size, 4);
    return {name: raw.players[side], team};
  }

  function play(full) {
    const battle = new Battle({formatid: raw.formatid, format, strictChoices: true,
      seed: [...witness.seed], p1: player(0), p2: player(1)});
    if (battle.requestState === 'teampreview') battle.makeChoices('team 1234', 'team 1234');
    let hit = 0;
    const random = battle.random.bind(battle);
    const chance = battle.randomChance.bind(battle);
    battle.random = (n, m) => {
      if (m == null && n === 16) {
        const draw = witness.damageDraws[hit++];
        assert.ok(Number.isInteger(draw) && draw >= 0 && draw < 16);
        return draw;
      }
      if (m == null && n === 100) return 99;
      return random(n, m);
    };
    battle.randomChance = (n, d) => {
      if (n === 1 && d === 24) return witness.criticalHitIndices.includes(hit);
      return chance(n, d);
    };
    for (const [p1, p2] of witness.choices) {
      if (!full && battle.turn === witness.turn && battle.requestState === 'move') break;
      battle.makeChoices(p1, p2);
    }
    delete battle.random;
    delete battle.randomChance;
    if (full) {
      assert.ok(battle.ended);
      assert.equal(hit, witness.damageDraws.length);
    } else {
      assert.equal(battle.turn, witness.turn);
      assert.equal(battle.requestState, 'move');
    }
    return battle;
  }
  const expected = publicEvents(raw.log.split('\n'));
  assert.deepEqual(publicEvents(play(true).log), expected);
  const battle = play(false);
  const cut = expected.indexOf(`|turn|${witness.turn}`);
  assert.deepEqual(publicEvents(battle.log), expected.slice(0, cut + 1));
  return {battle, verifiedEvents: expected.length};
}
