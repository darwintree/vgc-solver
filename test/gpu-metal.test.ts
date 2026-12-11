import {describe, it} from 'node:test';
import assert from 'node:assert/strict';
import {
  DMG_FLAG_ADAPTABILITY,
  DMG_FLAG_ASSAULT_VEST,
  DMG_FLAG_ATK_GROUNDED,
  DMG_FLAG_BURNED_PHYS,
  DMG_FLAG_CHOICE_OFFENSE,
  DMG_FLAG_CRIT,
  DMG_FLAG_DEF_GROUNDED,
  DMG_FLAG_DOUBLES,
  DMG_FLAG_EXPERT_BELT,
  DMG_FLAG_FILTER,
  DMG_FLAG_FUR_COAT,
  DMG_FLAG_GUTS,
  DMG_FLAG_HUGE_POWER,
  DMG_FLAG_ICE_SCALES,
  DMG_FLAG_LIFE_ORB,
  DMG_FLAG_MULTISCALE,
  DMG_FLAG_PHYSICAL,
  DMG_FLAG_PINCH_BOOST,
  DMG_FLAG_RESIST_BERRY,
  DMG_FLAG_SCRAPPY,
  DMG_FLAG_SCREEN,
  DMG_FLAG_SNIPER,
  DMG_FLAG_SPREAD,
  DMG_FLAG_THICK_FAT,
  DMG_FLAG_TINTED_LENS,
  FLAT_BATTLE_U32_STRIDE,
  FLAT_FLAG_GROUNDED,
  FLAT_ITEM_ACTIVE,
  FLAT_ITEM_FOCUS_SASH,
  FLAT_ITEM_LEFTOVERS,
  FLAT_ITEM_LIFE_ORB,
  FLAT_MOVE_PROTECT,
  FLAT_STATUS_BRN,
  GpuBattleKernel,
  GpuDoublesRolloutOracle,
  GpuMatrixGameSolver,
  TERRAIN_ELECTRIC,
  TERRAIN_GRASSY,
  TERRAIN_MISTY,
  TERRAIN_NONE,
  TERRAIN_PSYCHIC,
  TYPE_NONE,
  WEATHER_NONE,
  WEATHER_RAIN,
  WEATHER_SAND,
  WEATHER_SNOW,
  WEATHER_SUN,
  loadMetalBackend,
  packFlatBoosts,
  packFlatMove,
  typeNameToId,
  type GpuDamageQuery,
} from '../src/gpu';
import {solveZeroSumMatrix} from '../src/matrix-game';
import {championsCases, createChampionsBattle} from '../src/champions-cases';
import {BoundedSolver} from '../src/bounded-solver';
import {compileContextFromBattle, createEngineBoundedAdapter, stateFromBattle} from '../src/engine';
import {createChampionsModBattle} from '../src/engine/ruleset';
import {computeDamageRolls} from '../src/engine/damage';
import {activeAbilitySpec, activeItemSpec, activeStats, activeTypes, isGrounded, isItemEffectActive} from '../src/engine/state';

const backend = loadMetalBackend();

function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

describe('Apple Metal GPU Backend & Foundational Kernels', {skip: !backend}, () => {
  it('exposes unified memory device info and zero-copy shared buffer round-trip', () => {
    assert.ok(backend);
    assert.ok(backend.info.name.length > 0);
    assert.ok(backend.info.maxThreadsPerThreadgroup >= 256);

    const buf = backend.allocSharedBuffer(64 * 4);
    const view = buf.f32();
    for (let i = 0; i < 64; i++) view[i] = i + 1;

    const pso = backend.compileKernel(
      `#include <metal_stdlib>
      using namespace metal;
      kernel void saxpy_one(device float* x [[buffer(0)]], uint i [[thread_position_in_grid]]) {
        x[i] = x[i] * 3.0f - 2.0f;
      }`,
      'saxpy_one'
    );
    const timing = backend.dispatch1D(pso, [buf], null, 64, 64);
    assert.ok(timing.wallMs >= 0);
    for (let i = 0; i < 64; i++) {
      assert.equal(view[i], (i + 1) * 3 - 2);
    }
  });

  it('GpuMatrixGameSolver satisfies Lemma L5 soundness and tight duality gap vs exact simplex', () => {
    const solver = new GpuMatrixGameSolver(backend!);
    const rng = mulberry32(20261210);

    // 1. Classic Rock-Paper-Scissors + biased 3x3 games
    const rps = [
      [0, -1, 1],
      [1, 0, -1],
      [-1, 1, 0],
    ];
    const biased = [
      [0.2, -0.8, 0.9],
      [0.7, 0.1, -0.6],
      [-0.5, 0.6, 0.3],
    ];
    const smallRes = solver.solveMatrices2D([rps, biased], 512);
    for (const [idx, mat] of [rps, biased].entries()) {
      const exact = solveZeroSumMatrix(mat);
      const g = smallRes.solutions[idx];
      assert.ok(g.lowerBound <= exact.value + 1e-9, `lower ${g.lowerBound} > exact ${exact.value}`);
      assert.ok(g.upperBound >= exact.value - 1e-9, `upper ${g.upperBound} < exact ${exact.value}`);
      assert.ok(g.gap < 5e-3, `duality gap ${g.gap} too wide`);
    }

    // 2. Batch of 16 random 16x16 zero-sum matrices
    const batch16: number[][][] = [];
    for (let b = 0; b < 16; b++) {
      const m: number[][] = [];
      for (let i = 0; i < 16; i++) {
        const row: number[] = [];
        for (let j = 0; j < 16; j++) row.push(rng() * 2 - 1);
        m.push(row);
      }
      batch16.push(m);
    }
    const res16 = solver.solveMatrices2D(batch16, 512);
    let maxGap = 0;
    for (let b = 0; b < 16; b++) {
      const exact = solveZeroSumMatrix(batch16[b]);
      const g = res16.solutions[b];
      assert.ok(g.lowerBound <= exact.value + 1e-9, `b=${b}: lower ${g.lowerBound} > exact ${exact.value}`);
      assert.ok(g.upperBound >= exact.value - 1e-9, `b=${b}: upper ${g.upperBound} < exact ${exact.value}`);
      if (g.gap > maxGap) maxGap = g.gap;
    }
    assert.ok(maxGap < 0.01, `max duality gap ${maxGap} exceeded 0.01`);
  });

  it('GpuBattleKernel computeDamageBatch matches src/engine/damage.ts bit-for-bit across Champions matchups', () => {
    const gpuBattle = new GpuBattleKernel(backend!);
    const fixtures = championsCases('2026-11').slice(0, 18);

    const weatherMap: Record<string, number> = {
      '': WEATHER_NONE,
      sun: WEATHER_SUN,
      rain: WEATHER_RAIN,
      sand: WEATHER_SAND,
      snow: WEATHER_SNOW,
    };
    const terrainMap: Record<string, number> = {
      '': TERRAIN_NONE,
      electric: TERRAIN_ELECTRIC,
      grassy: TERRAIN_GRASSY,
      misty: TERRAIN_MISTY,
      psychic: TERRAIN_PSYCHIC,
    };

    const queries: GpuDamageQuery[] = [];
    const expected: Array<{id: string; immune: boolean; typeMod: number; rolls: readonly number[]}> = [];

    const scenarios: Array<{
      isCrit: boolean;
      isSpread: boolean;
      weather: '' | 'sun' | 'rain' | 'sand' | 'snow';
      terrain: '' | 'electric' | 'grassy' | 'misty' | 'psychic';
      atkBoost: number;
      defBoost: number;
      burned: boolean;
      screen: boolean;
    }> = [
      {isCrit: false, isSpread: false, weather: '', terrain: '', atkBoost: 0, defBoost: 0, burned: false, screen: false},
      {isCrit: true, isSpread: false, weather: 'sun', terrain: 'electric', atkBoost: -2, defBoost: 2, burned: true, screen: true},
      {isCrit: false, isSpread: true, weather: 'rain', terrain: 'grassy', atkBoost: 2, defBoost: -1, burned: false, screen: true},
      {isCrit: false, isSpread: false, weather: 'sand', terrain: 'misty', atkBoost: 1, defBoost: 1, burned: true, screen: false},
      {isCrit: false, isSpread: false, weather: 'snow', terrain: 'psychic', atkBoost: -1, defBoost: -2, burned: false, screen: false},
    ];

    for (const fix of fixtures) {
      const battle = createChampionsBattle(fix);
      const ctx = compileContextFromBattle(battle);
      const baseState = stateFromBattle(ctx, battle);

      for (const atkSide of [0, 1] as const) {
        const defSide = (1 - atkSide) as 0 | 1;
        const atkStatic = ctx.sides[atkSide].team[0];
        const defStatic = ctx.sides[defSide].team[0];
        const atkAb = atkStatic.abilitySpec;
        const defAb = defStatic.abilitySpec;
        const atkItem = atkStatic.itemSpec;
        const defItem = defStatic.itemSpec;

        // Gate to standard mechanics supported by the flat GPU damage kernel
        const unsupportedAtkAb =
          atkAb.technician || atkAb.toughClaws || atkAb.sheerForce || atkAb.sharpness ||
          atkAb.strongJaw || atkAb.ironFist || atkAb.megaLauncher || atkAb.reckless ||
          atkAb.punkRock || atkAb.toxicBoost || atkAb.analytic || atkAb.rivalry ||
          atkAb.supremeOverlord || atkAb.sandForce || atkAb.waterBubble || atkAb.solarPower ||
          atkAb.stakeout || atkAb.plusMinus || atkAb.offenseTypeBoost || atkAb.ateType ||
          atkAb.liquidVoice || atkAb.megaSol || atkAb.unaware || atkAb.infiltrator ||
          atkAb.moldBreaker || atkAb.cloudNine || atkAb.fairyAura || atkAb.steelySpirit ||
          atkAb.slowStart || atkAb.hustle;
        const unsupportedDefAb =
          defAb.drySkin || defAb.heatproof || defAb.waterBubble || defAb.purifyingSalt ||
          defAb.marvelScale || defAb.grassPelt || defAb.auraGuard || defAb.fluffy ||
          defAb.punkRock || defAb.unaware || defAb.cloudNine || defAb.fairyAura ||
          defAb.friendGuard || defAb.teraShell || defAb.ripen;
        const unsupportedItem =
          atkItem.archetype === 'type-boost' || atkItem.archetype === 'muscle-band' ||
          atkItem.archetype === 'wise-glasses' || atkItem.archetype === 'normal-gem' ||
          atkItem.archetype === 'light-ball';
        if (unsupportedAtkAb || unsupportedDefAb || unsupportedItem) continue;

        for (const move of atkStatic.moves) {
          if (move.category === 'Status' || move.fixedDamage !== null) continue;
          if (move.specialKind !== 'standard') continue;
          if (move.knockOff) continue;
          if (move.id === 'earthquake' || move.id === 'bulldoze' || move.id === 'mistyexplosion') continue;

          for (const sc of scenarios) {
            const st = structuredClone(baseState);
            st.field.weather = sc.weather;
            st.field.weatherTurns = sc.weather ? 5 : 0;
            st.field.terrain = sc.terrain;
            st.field.terrainTurns = sc.terrain ? 5 : 0;
            const aPoke = st.sides[atkSide].pokemon[0];
            const dPoke = st.sides[defSide].pokemon[0];
            const isPhys = move.category === 'Physical';
            aPoke.boosts[isPhys ? 0 : 2] = sc.atkBoost;
            dPoke.boosts[isPhys ? 1 : 3] = sc.defBoost;
            aPoke.status = sc.burned ? 'brn' : '';
            if (sc.screen) {
              if (isPhys) st.sides[defSide].reflectTurns = 5;
              else st.sides[defSide].lightScreenTurns = 5;
            }

            const cpuRes = computeDamageRolls(ctx, st, atkSide, 0, defSide, 0, move, {
              isCrit: sc.isCrit,
              isSpread: sc.isSpread,
              pinchActive: false,
              multiscaleActive: false,
              bypassProtect: false,
              resistBerryActive: false,
            });

            const aTypes = activeTypes(atkStatic, aPoke);
            const dTypes = activeTypes(defStatic, dPoke);
            const aStats = activeStats(atkStatic, aPoke);
            const dStats = activeStats(defStatic, dPoke);
            const aAb = activeAbilitySpec(atkStatic, aPoke);
            const dAb = activeAbilitySpec(defStatic, dPoke);
            const aItem = activeItemSpec(ctx, atkStatic, aPoke);
            const dItem = activeItemSpec(ctx, defStatic, dPoke);
            const aItemOn = isItemEffectActive(st, atkStatic, aPoke);
            const dItemOn = isItemEffectActive(st, defStatic, dPoke);

            let flags = 0;
            if (isPhys) flags |= DMG_FLAG_PHYSICAL;
            if (sc.isCrit) flags |= DMG_FLAG_CRIT;
            if (sc.isSpread) flags |= DMG_FLAG_SPREAD;
            if (sc.burned && isPhys && !aAb.guts) flags |= DMG_FLAG_BURNED_PHYS;
            if (sc.screen) flags |= DMG_FLAG_SCREEN;
            if (ctx.gameType === 'doubles') flags |= DMG_FLAG_DOUBLES;
            if (dAb.filter) flags |= DMG_FLAG_FILTER;
            if (aAb.sniper) flags |= DMG_FLAG_SNIPER;
            if (aAb.tintedLens) flags |= DMG_FLAG_TINTED_LENS;
            if (aAb.adaptability) flags |= DMG_FLAG_ADAPTABILITY;
            if (aItemOn && aItem.archetype === 'life-orb') flags |= DMG_FLAG_LIFE_ORB;
            if (aItemOn && aItem.archetype === 'expert-belt') flags |= DMG_FLAG_EXPERT_BELT;
            if (isGrounded(atkStatic, aPoke, st)) flags |= DMG_FLAG_ATK_GROUNDED;
            if (isGrounded(defStatic, dPoke, st)) flags |= DMG_FLAG_DEF_GROUNDED;
            if (aAb.hugePower) flags |= DMG_FLAG_HUGE_POWER;
            if (aAb.guts && sc.burned) flags |= DMG_FLAG_GUTS;
            if (aItemOn && ((isPhys && aItem.archetype === 'choice-band') || (!isPhys && aItem.archetype === 'choice-specs'))) {
              flags |= DMG_FLAG_CHOICE_OFFENSE;
            }
            if (dItemOn && dItem.archetype === 'assault-vest') flags |= DMG_FLAG_ASSAULT_VEST;
            if (dAb.thickFat) flags |= DMG_FLAG_THICK_FAT;
            if (dAb.furCoat) flags |= DMG_FLAG_FUR_COAT;
            if (dAb.iceScales) flags |= DMG_FLAG_ICE_SCALES;
            if (aAb.scrappy) flags |= DMG_FLAG_SCRAPPY;
            // Silence unused flag imports while covering flag mask bit positions
            void (DMG_FLAG_MULTISCALE | DMG_FLAG_RESIST_BERRY | DMG_FLAG_PINCH_BOOST);

            queries.push({
              level: atkStatic.level,
              basePower: move.basePower,
              atkStat: isPhys ? aStats.atk : aStats.spa,
              defStat: isPhys ? dStats.def : dStats.spd,
              atkBoost: sc.atkBoost,
              defBoost: sc.defBoost,
              moveType: typeNameToId(move.type),
              atkType1: typeNameToId(aTypes[0]),
              atkType2: typeNameToId(aTypes[1]),
              defType1: typeNameToId(dTypes[0]),
              defType2: typeNameToId(dTypes[1]),
              weather: weatherMap[sc.weather],
              terrain: terrainMap[sc.terrain],
              friendGuardCount: 0,
              flags,
            });
            expected.push({
              id: `${fix.id}:${atkSide}:${move.id}:w=${sc.weather}:t=${sc.terrain}:c=${sc.isCrit}`,
              immune: cpuRes.immune,
              typeMod: cpuRes.typeMod,
              rolls: cpuRes.rolls,
            });
          }
        }
      }
    }

    assert.ok(queries.length >= 20, `Expected >= 20 parity queries, got ${queries.length}`);
    const {results} = gpuBattle.computeDamageBatch(queries);
    for (let i = 0; i < queries.length; i++) {
      const exp = expected[i];
      const got = results[i];
      assert.equal(got.immune, exp.immune, `${exp.id}: immune mismatch`);
      assert.equal(got.typeMod, exp.typeMod, `${exp.id}: typeMod mismatch`);
      assert.deepEqual(got.rolls, [...exp.rolls], `${exp.id}: 16-roll damage mismatch`);
    }
  });

  it('GpuBattleKernel step_flat_battle_batch executes deterministic multi-turn rollouts with Focus Sash, Protect, and Burn', () => {
    const gpuBattle = new GpuBattleKernel(backend!);
    const N = 128;
    const states = gpuBattle.acquireBattleStateBuffer(N);

    const writeBattle = (slot: number, seed: number, p1Sash: boolean, p1Protect: boolean) => {
      const off = slot * FLAT_BATTLE_U32_STRIDE;
      // P1: Lv50, 150 HP, 140 Atk, 100 Def, 100 SpA, 100 SpD, 120 Spe, Water
      states[off + 0] = 150 | (150 << 16);
      states[off + 1] = 140 | (100 << 16);
      states[off + 2] = 100 | (100 << 16);
      states[off + 3] = 120 | (50 << 16) | (FLAT_STATUS_BRN << 24);
      states[off + 4] = typeNameToId('Water') | (TYPE_NONE << 8);
      states[off + 5] = packFlatBoosts(0, 0, 0, 0, 0);
      states[off + 6] = FLAT_ITEM_ACTIVE | FLAT_FLAG_GROUNDED | (p1Sash ? FLAT_ITEM_FOCUS_SASH : FLAT_ITEM_LEFTOVERS);
      states[off + 7] = packFlatMove(90, typeNameToId('Water'), 0, 100, 0, 0);
      states[off + 8] = packFlatMove(0, typeNameToId('Normal'), 2, 0, 4, FLAT_MOVE_PROTECT);
      states[off + 9] = 0;
      states[off + 10] = 0;
      states[off + 11] = 15 | (10 << 8);

      // P2: Lv50, 150 HP, 220 Atk, 90 Def, 100 SpA, 90 SpD, 110 Spe, Electric (super effective Thunderbolt/Wild Charge)
      const p2 = off + 12;
      states[p2 + 0] = 150 | (150 << 16);
      states[p2 + 1] = 220 | (90 << 16);
      states[p2 + 2] = 220 | (90 << 16);
      states[p2 + 3] = 110 | (50 << 16);
      states[p2 + 4] = typeNameToId('Electric') | (TYPE_NONE << 8);
      states[p2 + 5] = packFlatBoosts(0, 0, 0, 0, 0);
      states[p2 + 6] = FLAT_ITEM_ACTIVE | FLAT_FLAG_GROUNDED | FLAT_ITEM_LIFE_ORB;
      states[p2 + 7] = packFlatMove(120, typeNameToId('Electric'), 1, 100, 0, 0);
      states[p2 + 8] = 0;
      states[p2 + 9] = 0;
      states[p2 + 10] = 0;
      states[p2 + 11] = 15;

      states[off + 24] = 0;
      states[off + 25] = 0;
      states[off + 26] = seed >>> 0;
      states[off + 27] = (p1Protect ? 1 : 0) | (0 << 8);
    };

    // Slot 0: P1 uses Protect (prio +4) -> takes 0 attack damage, only Burn tick (floor(150/16)=9)
    writeBattle(0, 12345, false, true);
    // Slot 1 & 2: identical seeds -> bit-exact deterministic outputs
    writeBattle(1, 99999, true, false);
    writeBattle(2, 99999, true, false);
    for (let i = 3; i < N; i++) writeBattle(i, 1000 + i * 17, i % 2 === 0, false);

    gpuBattle.dispatchFlatBattleBatch(N, 1, false);

    // Slot 0: Protect blocked P2's Electric attack; Leftovers +9 then Burn -9 => stays 150 HP!
    // Wait: P1 started at full HP so Leftovers didn't trigger, Burn took floor(150/16) = 9 -> 141 HP
    const p1Hp0 = states[0] & 0xffff;
    assert.equal(p1Hp0, 150 - Math.floor(150 / 16));
    // P2 took no damage because P1 used Protect
    const p2Hp0 = states[12] & 0xffff;
    assert.equal(p2Hp0, 150);

    // Determinism check: slot 1 and slot 2 must be bit-for-bit identical
    for (let w = 0; w < FLAT_BATTLE_U32_STRIDE; w++) {
      assert.equal(states[FLAT_BATTLE_U32_STRIDE + w], states[2 * FLAT_BATTLE_U32_STRIDE + w]);
    }

    // Now run multi-turn random rollouts (up to 16 turns) across all 128 lanes -> all should terminate
    for (let i = 0; i < N; i++) writeBattle(i, 4242 + i * 31, false, false);
    gpuBattle.dispatchFlatBattleBatch(N, 16, true);
    let finished = 0;
    for (let i = 0; i < N; i++) {
      const outcome = (states[i * FLAT_BATTLE_U32_STRIDE + 27] >>> 16) & 0xff;
      if (outcome !== 0) finished++;
    }
    assert.ok(finished > N * 0.9, `Expected >90% rollouts to finish within 16 turns, got ${finished}/${N}`);
  });

  it('GpuDoublesRolloutOracle ranks foe attacks over ally self-hits and integrates losslessly with BoundedSolver', () => {
    const team1 = [
      {
        name: 'Indeedee',
        species: 'Indeedee',
        item: 'Twisted Spoon',
        ability: 'Psychic Surge',
        moves: ['Expanding Force', 'Psychic', 'Protect', 'Helping Hand'],
        nature: 'Timid',
        evs: {hp: 0, atk: 0, def: 0, spa: 252, spd: 4, spe: 252},
        ivs: {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31},
        level: 50,
      },
      {
        name: 'Salamence',
        species: 'Salamence',
        item: 'Salamencite',
        ability: 'Intimidate',
        moves: ['Hyper Voice', 'Draco Meteor', 'Tailwind', 'Protect'],
        nature: 'Timid',
        evs: {hp: 0, atk: 0, def: 0, spa: 252, spd: 4, spe: 252},
        ivs: {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31},
        level: 50,
      },
    ];
    const team2 = [
      {
        name: 'Garchomp',
        species: 'Garchomp',
        item: 'Choice Scarf',
        ability: 'Rough Skin',
        moves: ['Dragon Claw', 'Earthquake', 'Rock Slide', 'Stomping Tantrum'],
        nature: 'Jolly',
        evs: {hp: 0, atk: 252, def: 0, spa: 0, spd: 4, spe: 252},
        ivs: {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31},
        level: 50,
      },
      {
        name: 'Charizard',
        species: 'Charizard',
        item: 'Charizardite Y',
        ability: 'Blaze',
        moves: ['Weather Ball', 'Heat Wave', 'Solar Beam', 'Protect'],
        nature: 'Timid',
        evs: {hp: 0, atk: 0, def: 0, spa: 252, spd: 4, spe: 252},
        ivs: {hp: 31, atk: 31, def: 31, spa: 31, spd: 31, spe: 31},
        level: 50,
      },
    ];
    const makeBattle = () => {
      const b = createChampionsModBattle(team1, team2, {doubles: true});
      // Set low endgame HP so both solvers converge quickly
      b.p1.pokemon[0].hp = 45;
      b.p1.pokemon[1].hp = 45;
      b.p2.pokemon[0].hp = 35;
      b.p2.pokemon[1].hp = 35;
      return b;
    };

    const b0 = makeBattle();
    const ctx = compileContextFromBattle(b0);
    const ad = createEngineBoundedAdapter(b0)!;
    const st = ad.snapshotBattle!(b0);
    const a1 = ad.legalActions!(st, 0) as any[];
    const a2 = ad.legalActions!(st, 1) as any[];
    assert.ok(a1.length * a2.length >= 250, `expected large doubles matrix, got ${a1.length}x${a2.length}`);

    const oracle = new GpuDoublesRolloutOracle(backend!);
    const prior1 = oracle.computeOrderingPrior(ctx, st, a1.map(x => x.sideAction), a2.map(x => x.sideAction), {
      rolloutsPerCell: 4,
      horizonTurns: 5,
    });
    const prior2 = oracle.computeOrderingPrior(ctx, st, a1.map(x => x.sideAction), a2.map(x => x.sideAction), {
      rolloutsPerCell: 4,
      horizonTurns: 5,
    });
    assert.ok(prior1 && prior2);
    assert.equal(prior1.payoff.length, a1.length * a2.length);
    // CRN determinism: two identical calls produce identical payoffs
    for (let k = 0; k < prior1.payoff.length; k++) {
      assert.equal(prior1.payoff[k], prior2.payoff[k]);
      assert.ok(prior1.payoff[k] >= -1.001 && prior1.payoff[k] <= 1.001);
    }
    // Strategies normalize to ~1
    const sumP1 = prior1.p1Strategy.reduce((a, b) => a + b, 0);
    const sumP2 = prior1.p2Strategy.reduce((a, b) => a + b, 0);
    assert.ok(Math.abs(sumP1 - 1) < 1e-3, `sumP1=${sumP1}`);
    assert.ok(Math.abs(sumP2 - 1) < 1e-3, `sumP2=${sumP2}`);

    // Ally-targeting attacks must not beat equivalent foe-targeting attacks
    const topI = prior1.rowPrior.reduce((best, v, idx, arr) => (v > arr[best] ? idx : best), 0);
    const topActionName = a1[topI].name as string;
    assert.ok(!topActionName.includes('-1') && !topActionName.includes('-2'), `top P1 action should not self-hit ally: ${topActionName}`);

    // End-to-end lossless agreement between baseline and gpuOrderingPrior=true
    const resBase = new BoundedSolver({engine: 'compact', tolerance: 0.04, maxSearchMs: 1500, gpuOrderingPrior: false}).solve(makeBattle());
    const resGpu = new BoundedSolver({engine: 'compact', tolerance: 0.04, maxSearchMs: 1500, gpuOrderingPrior: true}).solve(makeBattle());
    assert.equal(resGpu.stats.gpuPriorCalls, 1);
    assert.ok(resBase.lowerBound <= resGpu.upperBound + 1e-6 && resGpu.lowerBound <= resBase.upperBound + 1e-6,
      `sound intervals must overlap: base=[${resBase.lowerBound},${resBase.upperBound}] gpu=[${resGpu.lowerBound},${resGpu.upperBound}]`);
  });
});
