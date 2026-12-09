import assert from 'node:assert/strict';
import test from 'node:test';
import {TeamValidator, toID} from '@pkmn/sim';
import {
  canRunInEngine,
  canonicalStateKey,
  compileItemSpec,
  getChampionsDex,
  isAbilitySupported,
  isMoveSupported,
  legalSideActions,
} from '../src/engine';
import {
  VGC_ARCHETYPES,
  generateSyntheticMatchup,
  generateSyntheticTeam,
  getSpeciesSplit,
  sampleTrainingStates,
  type ChampionsVgcRuleset,
} from '../src/pruning/team-pool';

const PROTECT_IDS = new Set(['protect', 'detect', 'spikyshield', 'kingsshield', 'banefulbunker']);
const SPEED_CONTROL_IDS = new Set(['tailwind', 'trickroom', 'icywind', 'electroweb', 'thunderwave']);
const REDIRECT_IDS = new Set(['followme', 'ragepowder']);
const PIVOT_IDS = new Set(['partingshot', 'uturn', 'voltswitch', 'flipturn', 'chillyreception']);

test('getSpeciesSplit partitions families ~80/20 deterministically with zero base/Mega leakage', () => {
  const s1 = getSpeciesSplit();
  const s1Repeat = getSpeciesSplit();
  const sOther = getSpeciesSplit({seed: 987654321});

  assert.deepEqual([...s1.trainFamilies].sort(), [...s1Repeat.trainFamilies].sort());
  assert.deepEqual([...s1.holdoutFamilies].sort(), [...s1Repeat.holdoutFamilies].sort());
  assert.notDeepEqual([...s1.holdoutFamilies].sort(), [...sOther.holdoutFamilies].sort());

  // Holdout ratio around 20%
  const ratio = s1.stats.holdoutFamilies / s1.stats.totalFamilies;
  assert.ok(ratio >= 0.15 && ratio <= 0.28, `Unexpected holdout ratio: ${ratio}`);
  assert.ok(s1.stats.trainMegas > 0 && s1.stats.holdoutMegas > 0, 'Both splits must include Mega-capable families');

  // Strict disjointness on families and species (including Megas)
  for (const fam of s1.holdoutFamilies) {
    assert.equal(s1.trainFamilies.has(fam), false, `Family leaked across split: ${fam}`);
  }
  for (const sp of s1.holdoutSpecies) {
    assert.equal(s1.trainSpecies.has(sp), false, `Species leaked across split: ${sp}`);
  }

  // Every Mega forme stays in the same split as its base species
  for (const [spId, famId] of s1.megaToBase.entries()) {
    const inTrain = s1.trainSpecies.has(spId);
    const inHoldout = s1.holdoutSpecies.has(spId);
    if (!inTrain && !inHoldout) continue;
    assert.notEqual(inTrain, inHoldout, `Mega/base ${spId} in both splits`);
    if (inTrain) {
      assert.equal(s1.trainFamilies.has(famId), true, `${spId} in train but base family ${famId} not in train`);
    } else {
      assert.equal(s1.holdoutFamilies.has(famId), true, `${spId} in holdout but base family ${famId} not in holdout`);
    }
  }
});

test('generateSyntheticMatchup enforces species-level zero-leakage between train and holdout', () => {
  const splitInfo = getSpeciesSplit();
  const trainSeen = new Set<string>();
  const holdoutSeen = new Set<string>();

  for (let i = 0; i < 27; i++) {
    const mTrain = generateSyntheticMatchup({split: 'train', seed: 100 + i});
    const mHold = generateSyntheticMatchup({split: 'holdout', seed: 100 + i});

    for (const side of [mTrain.p1, mTrain.p2]) {
      for (const bid of side.baseSpeciesIds) {
        assert.equal(splitInfo.trainFamilies.has(bid), true, `Train matchup used non-train family: ${bid}`);
        assert.equal(splitInfo.holdoutFamilies.has(bid), false);
        trainSeen.add(bid);
      }
      if (side.megaSpeciesId) {
        assert.equal(splitInfo.trainSpecies.has(side.megaSpeciesId), true);
        assert.equal(splitInfo.holdoutSpecies.has(side.megaSpeciesId), false);
      }
    }

    for (const side of [mHold.p1, mHold.p2]) {
      for (const bid of side.baseSpeciesIds) {
        assert.equal(splitInfo.holdoutFamilies.has(bid), true, `Holdout matchup used non-holdout family: ${bid}`);
        assert.equal(splitInfo.trainFamilies.has(bid), false);
        holdoutSeen.add(bid);
      }
      if (side.megaSpeciesId) {
        assert.equal(splitInfo.holdoutSpecies.has(side.megaSpeciesId), true);
        assert.equal(splitInfo.trainSpecies.has(side.megaSpeciesId), false);
      }
    }
  }

  for (const bid of trainSeen) {
    assert.equal(holdoutSeen.has(bid), false, `Zero-leakage violated for family ${bid}`);
  }
  assert.ok(trainSeen.size >= 30 && holdoutSeen.size >= 20);
});

test('all generated Champions teams & matchups pass TeamValidator and canRunInEngine 100%', () => {
  const dex = getChampionsDex();
  const rulesets: readonly ChampionsVgcRuleset[] = ['regmd', 'regmc'];

  for (const ruleset of rulesets) {
    const fmtId = ruleset === 'regmc' ? 'gen9championsvgc2026regmc' : 'gen9championsvgc2026regmd';
    const validator = new TeamValidator(dex.formats.get(fmtId), dex);

    for (let i = 0; i < 18; i++) {
      const split = i % 2 === 0 ? 'train' : 'holdout';
      const arch1 = VGC_ARCHETYPES[i % VGC_ARCHETYPES.length];
      const arch2 = VGC_ARCHETYPES[(i + 4) % VGC_ARCHETYPES.length];
      const m = generateSyntheticMatchup({
        split,
        seed: 500 + i,
        ruleset,
        p1Archetype: arch1,
        p2Archetype: arch2,
      });

      const report = canRunInEngine(m.battle);
      assert.equal(report.supported, true, `canRunInEngine failed: ${report.reasons.join('; ')}`);
      assert.equal(m.initialState.phase.kind, 'turn');

      for (const team of [m.p1, m.p2]) {
        assert.equal(team.sets.length, 4);
        assert.equal(new Set(team.baseSpeciesIds).size, 4, 'Species Clause violated');

        const items = team.sets.map(s => toID(s.item)).filter(Boolean);
        assert.equal(new Set(items).size, items.length, 'Item Clause violated');

        let megaCount = 0;
        for (const set of team.sets) {
          assert.equal(set.level, 50);
          assert.equal(set.moves.length, 4);
          assert.equal(new Set(set.moves.map(toID)).size, 4, 'Duplicate move on set');
          assert.equal(isAbilitySupported(set.ability), true);

          const itemSpec = compileItemSpec(dex, set.item);
          assert.equal(itemSpec.supported, true);
          if (itemSpec.archetype === 'mega-stone') megaCount++;

          for (const mv of set.moves) {
            assert.equal(isMoveSupported(dex, mv).supported, true);
          }

          const spSum = set.evs.hp + set.evs.atk + set.evs.def + set.evs.spa + set.evs.spd + set.evs.spe;
          assert.equal(spSum, 66, `Expected 66 Champions Stat Points, got ${spSum}`);
          for (const val of Object.values(set.evs)) {
            assert.ok(val >= 0 && val <= 32, `Stat Point out of range 0..32: ${val}`);
          }

          const err = validator.validateSet(set as any, {});
          assert.equal(err, null, `TeamValidator failed (${ruleset}, ${set.species}): ${err?.join('; ')}`);
        }
        assert.ok(megaCount <= 1, `Expected <= 1 Mega Stone per team, got ${megaCount}`);
      }

      assert.ok(legalSideActions(m.ctx, m.initialState, 0).length > 1);
      assert.ok(legalSideActions(m.ctx, m.initialState, 1).length > 1);
    }
  }
});

test('team pool covers all VGC tactical archetypes, Mega Evolution, redirection, Fake Out, Protect, and switches', () => {
  let hasProtect = false;
  let hasSwitch = false;
  let hasSpeedControl = false;
  let hasMegaAction = false;
  let hasRedirect = false;
  let hasFakeOut = false;
  let hasPivot = false;
  let hasWeatherOrTerrain = false;

  for (const split of ['train', 'holdout'] as const) {
    for (let i = 0; i < VGC_ARCHETYPES.length; i++) {
      const arch = VGC_ARCHETYPES[i];
      const team = generateSyntheticTeam({split, seed: 2000 + i, archetype: arch});
      for (const s of team.sets) {
        const moveIds: string[] = s.moves.map(toID);
        if (moveIds.some(id => PROTECT_IDS.has(id))) hasProtect = true;
        if (moveIds.some(id => SPEED_CONTROL_IDS.has(id))) hasSpeedControl = true;
        if (moveIds.some(id => REDIRECT_IDS.has(id))) hasRedirect = true;
        if (moveIds.includes('fakeout')) hasFakeOut = true;
        if (moveIds.some(id => PIVOT_IDS.has(id))) hasPivot = true;
        const abId = toID(s.ability);
        if (
          ['drought', 'drizzle', 'sandstream', 'snowwarning', 'electricsurge', 'grassysurge', 'mistysurge', 'psychicsurge'].includes(abId)
        ) {
          hasWeatherOrTerrain = true;
        }
      }

      const m = generateSyntheticMatchup({split, seed: 3000 + i, p1Archetype: arch});
      const actions = legalSideActions(m.ctx, m.initialState, 0);
      if (actions.some(pair => pair.some(a => a.kind === 'switch'))) hasSwitch = true;
      if (actions.some(pair => pair.some(a => a.kind === 'move' && a.mega === true))) hasMegaAction = true;
    }
  }

  assert.equal(hasProtect, true, 'Missing Protect/shield moves');
  assert.equal(hasSwitch, true, 'Missing legal switch actions');
  assert.equal(hasSpeedControl, true, 'Missing Tailwind/Trick Room/speed control');
  assert.equal(hasMegaAction, true, 'Missing Mega Evolution actions');
  assert.equal(hasRedirect, true, 'Missing Follow Me / Rage Powder redirection');
  assert.equal(hasFakeOut, true, 'Missing Fake Out');
  assert.equal(hasPivot, true, 'Missing pivot moves');
  assert.equal(hasWeatherOrTerrain, true, 'Missing Weather/Terrain setters');
});

test('sampleTrainingStates samples 100+ valid diverse mid-game states quickly and deterministically', () => {
  const res1 = sampleTrainingStates({split: 'train', count: 120, seed: 777});
  const res2 = sampleTrainingStates({split: 'train', count: 120, seed: 777});
  const resHold = sampleTrainingStates({split: 'holdout', count: 60, seed: 888});

  assert.equal(res1.states.length, 120);
  assert.equal(res2.states.length, 120);
  assert.equal(resHold.states.length, 60);
  assert.ok(res1.stats.elapsedMs < 5000, `Sampler too slow: ${res1.stats.elapsedMs}ms`);

  const splitInfo = getSpeciesSplit();
  const shapesSeen = new Set<string>();
  const turnsSeen = new Set<number>();

  for (let i = 0; i < res1.states.length; i++) {
    const s = res1.states[i];
    const s2 = res2.states[i];
    assert.equal(s.state.phase.kind, 'turn');
    assert.equal(s.split, 'train');
    assert.ok(s.turn >= 1 && s.turn <= 10);
    assert.ok(s.alive[0] >= 1 && s.alive[1] >= 1);

    const legal = legalSideActions(s.ctx, s.state, s.sideIdx);
    assert.equal(s.legalActionCount, legal.length);
    assert.ok(legal.length > 1);

    // Determinism check
    assert.equal(s.turn, s2.turn);
    assert.equal(s.sideIdx, s2.sideIdx);
    assert.equal(s.shape, s2.shape);
    assert.equal(canonicalStateKey(s.ctx, s.state), canonicalStateKey(s2.ctx, s2.state));

    // All species in train samples belong strictly to train split
    for (const sideIdx of [0, 1] as const) {
      for (const sp of s.ctx.sides[sideIdx].team) {
        assert.equal(splitInfo.trainSpecies.has(sp.speciesId), true, `Train sample had non-train species ${sp.speciesId}`);
        assert.equal(splitInfo.holdoutSpecies.has(sp.speciesId), false);
      }
      for (const pk of s.state.sides[sideIdx].pokemon) {
        if (!pk.fainted) {
          assert.ok(Number.isFinite(pk.hp) && pk.hp > 0);
        }
      }
    }

    shapesSeen.add(s.shape);
    turnsSeen.add(s.turn);
  }

  for (const s of resHold.states) {
    assert.equal(s.state.phase.kind, 'turn');
    assert.equal(s.split, 'holdout');
    for (const sideIdx of [0, 1] as const) {
      for (const sp of s.ctx.sides[sideIdx].team) {
        assert.equal(splitInfo.holdoutSpecies.has(sp.speciesId), true, `Holdout sample had non-holdout species ${sp.speciesId}`);
        assert.equal(splitInfo.trainSpecies.has(sp.speciesId), false);
      }
    }
  }

  // Must cover multiple shapes beyond 4v4 and multiple turn depths
  assert.ok(shapesSeen.has('4v4'), 'Expected 4v4 states');
  assert.ok(shapesSeen.size >= 4, `Expected >= 4 team-size shapes, got ${[...shapesSeen].join(', ')}`);
  assert.ok(turnsSeen.has(1) && [...turnsSeen].some(t => t >= 4), `Expected turn depth >= 4, got ${[...turnsSeen].join(', ')}`);
});
