import {test} from 'node:test';
import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import {Teams, toID} from '@pkmn/sim';
import type {PokemonSet} from '@pkmn/sim';
import * as cases from '../src/cases';
import {championsCases, createChampionsBattle} from '../src/champions-cases';
import {
  canonicalStateKey,
  cloneState,
  compileContextFromBattle,
  stateFromBattle,
} from '../src/engine';
import {createChampionsModBattle} from '../src/engine/ruleset';
import {FeatureBit} from '../src/engine/types';
import {BinWriter, PAYLOAD_PERSISTENT_STATE, PAYLOAD_STATIC_CONTEXT} from '../src/native/codec';
import {
  ABI_VERSION,
  checkAdmission,
  decodePersistentState,
  decodeStaticContextHeader,
  encodePersistentState,
  encodeStaticContext,
  loadNativeCore,
  nativeEngineInfo,
  roundTripContextAndState,
} from '../src/native';

const REPLAY_DIR = path.resolve(__dirname, '../../data/champions-replays/doubles');
const hasNativeCore = loadNativeCore() !== null;

function reconstructReplayDoublesState(
  replayPath: string,
  teamSizes: [number, number]
) {
  const raw = JSON.parse(fs.readFileSync(replayPath, 'utf8'));
  const lines = String(raw.log || '').split('\n');
  let p1Team: PokemonSet[] = [];
  let p2Team: PokemonSet[] = [];
  for (const line of lines) {
    if (line.startsWith('|showteam|p1|')) {
      p1Team = (Teams.unpack(line.slice('|showteam|p1|'.length)) || []) as PokemonSet[];
    } else if (line.startsWith('|showteam|p2|')) {
      p2Team = (Teams.unpack(line.slice('|showteam|p2|'.length)) || []) as PokemonSet[];
    }
  }
  const minP1 = Math.max(2, teamSizes[0]);
  const minP2 = Math.max(2, teamSizes[1]);
  if (p1Team.length < minP1 || p2Team.length < minP2) return null;

  const subP1 = p1Team.slice(0, minP1).map(s => ({
    ...structuredClone(s),
    level: s.level || 50,
  }));
  const subP2 = p2Team.slice(0, minP2).map(s => ({
    ...structuredClone(s),
    level: s.level || 50,
  }));

  const battle = createChampionsModBattle(subP1, subP2, {doubles: true});
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);

  // For 1v2 endgames, mark the second p1 active Pokemon as fainted with empty slot -1.
  if (teamSizes[0] === 1) {
    state.sides[0].pokemon[1].hp = 0;
    state.sides[0].pokemon[1].fainted = true;
    state.sides[0].active[1] = -1;
  }

  // Inject realistic mid-battle replay mutations (partial HP, status, boosts, weather/terrain, tailwind)
  if (lines.some(l => l.includes('|-weather|SunnyDay'))) {
    state.field.weather = 'sun';
    state.field.weatherTurns = 3;
  } else if (lines.some(l => l.includes('|-weather|RainDance'))) {
    state.field.weather = 'rain';
    state.field.weatherTurns = 4;
  }
  if (lines.some(l => l.includes('|-fieldstart|move: Trick Room'))) {
    state.field.trickRoomTurns = 3;
  }
  if (lines.some(l => l.includes('|-sidestart|p1:') && l.includes('Tailwind'))) {
    state.sides[0].tailwindTurns = 2;
  }
  if (state.sides[0].pokemon[0]) {
    state.sides[0].pokemon[0].hp = Math.max(1, Math.floor(ctx.sides[0].team[0].maxhp * 0.65));
    state.sides[0].pokemon[0].boosts[0] = -1;
    if (state.sides[0].pokemon[0].pp.length > 0 && state.sides[0].pokemon[0].pp[0] > 1) {
      state.sides[0].pokemon[0].pp[0] -= 1;
    }
  }
  if (state.sides[1].pokemon[0]) {
    state.sides[1].pokemon[0].hp = Math.max(1, Math.floor(ctx.sides[1].team[0].maxhp * 0.42));
    state.sides[1].pokemon[0].status = 'par';
  }

  return {ctx, state, id: toID(path.basename(replayPath, '.json'))};
}

test('native vgc_core addon loads and reports valid engine info', {skip: !hasNativeCore}, () => {
  const addon = loadNativeCore();
  assert.ok(addon !== null, 'Expected compiled dist/native/vgc_core.node to load');

  const info = nativeEngineInfo();
  assert.ok(info !== null);
  assert.equal(info.abiVersion, ABI_VERSION);
  assert.ok(info.threadsAvailable >= 1, `Expected threadsAvailable >= 1, got ${info.threadsAvailable}`);
  assert.equal(typeof info.version, 'string');
  assert.ok(info.version.length > 0);
});

test('1v1 cases and Champions fixtures round-trip losslessly through Rust ABI', {skip: !hasNativeCore}, () => {
  const caseList = [
    cases.trivialPriorityKO(),
    cases.leftoversThreeHKO(),
    cases.suckerPunchGame(),
    cases.suckerPunchAccuracyGame(),
    cases.suckerPunchBothProtectGame(),
    cases.suckerPunchBulkyTargetGame(),
    cases.suckerPunchCoverageGame(),
    cases.suckerPunchTwoHKOGame(),
    cases.suckerPunchOHKOTwoHKOGame(),
  ];

  // Add representative Champions 1v1 fixtures from both snapshots (including Mega forms)
  const champ09 = championsCases('2026-09').filter(f => f.skipReasons.length === 0 && f.hp1 === 100 && f.hp2 === 50).slice(0, 8);
  const champ11 = championsCases('2026-11').filter(f => f.skipReasons.length === 0 && f.hp1 === 50 && f.hp2 === 25).slice(0, 8);

  const allBattles = [
    ...caseList.map(c => ({name: c.name, battle: c.battle})),
    ...champ09.map(f => ({name: `champions-09:${f.id}`, battle: createChampionsBattle(f)})),
    ...champ11.map(f => ({name: `champions-11:${f.id}`, battle: createChampionsBattle(f)})),
  ];

  assert.ok(allBattles.length >= 20, `Expected >= 20 1v1 fixtures, got ${allBattles.length}`);

  for (const {name, battle} of allBattles) {
    const ctx = compileContextFromBattle(battle);
    const orig = stateFromBattle(ctx, battle);

    const ctxBuf = encodeStaticContext(ctx);
    const stateBuf = encodePersistentState(ctx, orig);

    const res = roundTripContextAndState(ctxBuf, stateBuf);
    assert.equal(res.activeCount, ctx.activeCount, `${name}: activeCount`);
    assert.deepEqual(res.teamSizes, [ctx.sides[0].team.length, ctx.sides[1].team.length], `${name}: teamSizes`);
    assert.equal(res.stateHashHex.length, 16, `${name}: stateHashHex length`);
    assert.ok(res.ctxBuf.equals(ctxBuf), `${name}: StaticContext bytes must match exactly after Rust round-trip`);
    assert.ok(res.stateBuf.equals(stateBuf), `${name}: PersistentState bytes must match exactly after Rust round-trip`);

    const hdr = decodeStaticContextHeader(res.ctxBuf);
    assert.equal(hdr.abiVersion, ABI_VERSION, `${name}: header abiVersion`);
    assert.equal(hdr.gameType, ctx.gameType, `${name}: header gameType`);
    assert.equal(hdr.activeCount, ctx.activeCount, `${name}: header activeCount`);
    assert.equal(hdr.truncBits, ctx.truncBits, `${name}: header truncBits`);
    assert.equal(hdr.featureMask, ctx.featureMask >>> 0, `${name}: header featureMask`);

    const decoded = decodePersistentState(ctx, res.stateBuf);
    assert.equal(
      canonicalStateKey(ctx, decoded),
      canonicalStateKey(ctx, orig),
      `${name}: canonicalStateKey mismatch after Rust round-trip`
    );

    const adm = checkAdmission(ctxBuf);
    assert.equal(adm.supported, true, `${name}: expected native M1 admission (${adm.reason})`);
    assert.equal(adm.reason, '', `${name}: admitted case should have empty reason`);
  }
});

test('VGC doubles replays (1v2, 2v2, 2v3, 3v2, 3v3) round-trip losslessly through Rust ABI', {skip: !hasNativeCore}, () => {
  const replayFiles = fs
    .readdirSync(REPLAY_DIR)
    .filter(f => f.endsWith('.json'))
    .sort()
    .slice(0, 15);
  assert.ok(replayFiles.length >= 12, `Expected >= 12 doubles replays, found ${replayFiles.length}`);

  const configs: [number, number][] = [
    [1, 2],
    [2, 2],
    [2, 3],
    [3, 2],
    [3, 3],
  ];

  let tested = 0;
  for (let i = 0; i < replayFiles.length; i++) {
    const teamSizes = configs[i % configs.length];
    const fullPath = path.join(REPLAY_DIR, replayFiles[i]);
    const rec = reconstructReplayDoublesState(fullPath, teamSizes);
    if (!rec) continue;
    tested++;

    const {ctx, state, id} = rec;
    const ctxBuf = encodeStaticContext(ctx);
    const stateBuf = encodePersistentState(ctx, state);
    const res = roundTripContextAndState(ctxBuf, stateBuf);

    assert.equal(res.activeCount, 2, `${id}: activeCount`);
    assert.deepEqual(
      res.teamSizes,
      [Math.max(2, teamSizes[0]), Math.max(2, teamSizes[1])],
      `${id}: teamSizes`
    );
    assert.ok(res.ctxBuf.equals(ctxBuf), `${id}: StaticContext byte-exact round-trip`);
    assert.ok(res.stateBuf.equals(stateBuf), `${id}: PersistentState byte-exact round-trip`);

    const decoded = decodePersistentState(ctx, res.stateBuf);
    assert.equal(
      canonicalStateKey(ctx, decoded),
      canonicalStateKey(ctx, state),
      `${id} (${teamSizes[0]}v${teamSizes[1]}): canonicalStateKey mismatch`
    );
  }
  assert.ok(tested >= 10, `Expected >= 10 reconstructed doubles replays, tested ${tested}`);
});

test('Rust canonicalization ignores unobserved FeatureBit fields and distinguishes observed fields', {skip: !hasNativeCore}, () => {
  const fixture = cases.trivialPriorityKO();
  const ctx = compileContextFromBattle(fixture.battle);
  const base = stateFromBattle(ctx, fixture.battle);

  // Confirm LAST_MOVE / SIDE0_LAST_MOVE_IDX / TIMES_ATTACKED / TAUNT are clear in trivialPriorityKO
  assert.equal((ctx.featureMask & FeatureBit.LAST_MOVE) !== 0, false);
  assert.equal((ctx.featureMask & FeatureBit.SIDE0_LAST_MOVE_IDX) !== 0, false);
  assert.equal((ctx.featureMask & FeatureBit.TIMES_ATTACKED) !== 0, false);
  assert.equal((ctx.featureMask & FeatureBit.TAUNT) !== 0, false);

  const ctxBuf = encodeStaticContext(ctx);
  const baseHash = roundTripContextAndState(ctxBuf, encodePersistentState(ctx, base)).stateHashHex;

  // Mutate unobserved fields -> Rust canonical hash MUST stay identical
  const unobserved = cloneState(base);
  unobserved.sides[0].pokemon[0].lastMoveIdx = 0;
  unobserved.sides[0].pokemon[0].timesAttacked = 3;
  unobserved.sides[0].pokemon[0].tauntTurns = 2;
  unobserved.sides[0].pokemon[0].protectStreak = 2;
  unobserved.sides[0].pokemon[0].activeTurns = 5;
  const unobservedHash = roundTripContextAndState(
    ctxBuf,
    encodePersistentState(ctx, unobserved)
  ).stateHashHex;
  assert.equal(unobservedHash, baseHash, 'Unobserved fields must canonicalize to the same Rust hash');

  // Mutate HP -> Rust canonical hash MUST differ
  const diffHp = cloneState(base);
  diffHp.sides[0].pokemon[0].hp = 42;
  assert.notEqual(
    roundTripContextAndState(ctxBuf, encodePersistentState(ctx, diffHp)).stateHashHex,
    baseHash,
    'HP change must change canonical hash'
  );

  // Mutate PP -> Rust canonical hash MUST differ
  const diffPp = cloneState(base);
  diffPp.sides[0].pokemon[0].pp[0] = 0;
  assert.notEqual(
    roundTripContextAndState(ctxBuf, encodePersistentState(ctx, diffPp)).stateHashHex,
    baseHash,
    'PP change must change canonical hash'
  );

  // Mutate status -> Rust canonical hash MUST differ
  const diffStatus = cloneState(base);
  diffStatus.sides[0].pokemon[0].status = 'brn';
  assert.notEqual(
    roundTripContextAndState(ctxBuf, encodePersistentState(ctx, diffStatus)).stateHashHex,
    baseHash,
    'Status change must change canonical hash'
  );

  // Mutate tracked Atk boost -> Rust canonical hash MUST differ
  const diffBoost = cloneState(base);
  diffBoost.sides[0].pokemon[0].boosts[0] = 2;
  assert.notEqual(
    roundTripContextAndState(ctxBuf, encodePersistentState(ctx, diffBoost)).stateHashHex,
    baseHash,
    'Boost change must change canonical hash'
  );
});

test('Rust N-API functions reject malformed buffers with clean JS errors', {skip: !hasNativeCore}, () => {
  assert.throws(() => checkAdmission(Buffer.from('BAD!')), /Invalid ABI magic/);
  assert.throws(() => checkAdmission(Buffer.alloc(0)), /Unexpected EOF/);
  const headerOnly = (kind: number) => {
    const writer = new BinWriter();
    writer.writeHeader(kind);
    return writer.finish();
  };
  assert.throws(
    () => roundTripContextAndState(headerOnly(PAYLOAD_STATIC_CONTEXT), headerOnly(PAYLOAD_PERSISTENT_STATE)),
    /Unexpected EOF/
  );
});
