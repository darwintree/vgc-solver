#!/usr/bin/env node
import {performance} from 'node:perf_hooks';
import {createRequire} from 'node:module';

const require = createRequire(import.meta.url);
const {
  DMG_FLAG_ATK_GROUNDED,
  DMG_FLAG_DEF_GROUNDED,
  DMG_FLAG_LIFE_ORB,
  DMG_FLAG_PHYSICAL,
  FLAT_BATTLE_U32_STRIDE,
  FLAT_FLAG_GROUNDED,
  FLAT_ITEM_ACTIVE,
  FLAT_ITEM_LEFTOVERS,
  FLAT_ITEM_LIFE_ORB,
  FLAT_MOVE_PROTECT,
  GpuBattleKernel,
  GpuMatrixGameSolver,
  TYPE_NONE,
  loadMetalBackend,
  packFlatBoosts,
  packFlatMove,
  typeNameToId,
} = require('../dist/src/gpu');
const {solveZeroSumMatrix} = require('../dist/src/matrix-game');
const {championsCases, createChampionsBattle} = require('../dist/src/champions-cases');
const {compileContextFromBattle, stateFromBattle, legalSideActions} = require('../dist/src/engine');
const {computeDamageRolls} = require('../dist/src/engine/damage');
const {stepBattle} = require('../dist/src/engine/turn');

function mulberry32(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function median(arr) {
  const s = [...arr].sort((a, b) => a - b);
  return s[Math.floor(s.length / 2)];
}

const backend = loadMetalBackend();
if (!backend) {
  console.error('Metal backend unavailable. Run `node scripts/build-metal.mjs` on macOS first.');
  process.exit(1);
}

console.log('=== Apple Metal GPU Foundational PoC Benchmark ===');
console.log(
  `Device: ${backend.info.name} | UnifiedMemory=${backend.info.hasUnifiedMemory} | ` +
  `MaxThreadsPerTG=${backend.info.maxThreadsPerThreadgroup} | ` +
  `WorkingSet=${(backend.info.recommendedMaxWorkingSetSize / (1024 ** 3)).toFixed(1)} GB | Node ${process.version}\n`
);

// 1. Metal dispatch latency floor
{
  const pso = backend.compileKernel(
    `#include <metal_stdlib>
    using namespace metal;
    kernel void noop(device uint* a [[buffer(0)]], uint i [[thread_position_in_grid]]) { a[i] += 1u; }`,
    'noop'
  );
  const buf = backend.allocSharedBuffer(64 * 4);
  for (let i = 0; i < 10; i++) backend.dispatch1D(pso, [buf], null, 64, 64); // warmup
  const walls = [];
  const gpus = [];
  for (let i = 0; i < 50; i++) {
    const t = backend.dispatch1D(pso, [buf], null, 64, 64);
    walls.push(t.wallMs);
    gpus.push(t.gpuMs);
  }
  console.log(
    `[1] Steady-State Metal Dispatch Latency (64 threads, 50 runs):\n` +
    `    median wall = ${(median(walls) * 1000).toFixed(1)} µs | median gpu = ${(median(gpus) * 1000).toFixed(1)} µs\n`
  );
}

// 2. Kernel A: Batched Zero-Sum Matrix Game Solving (PCFR+ on GPU vs Exact Simplex on CPU)
{
  console.log('[2] Kernel A: Batched Zero-Sum Matrix Game Solver (GPU PCFR+ iter=256 vs CPU Simplex)');
  console.log('    Dim      Batch   CPU_Simplex(ms)   GPU_gpu(ms)   GPU_wall(ms)   GPU+FP64Cert(ms)   Speedup(wall)   MedGap');
  const gpuMat = new GpuMatrixGameSolver(backend);
  const rng = mulberry32(42);

  // Warmup GPU kernel
  gpuMat.solveBatch(4, 16, 16, new Float32Array(4 * 16 * 16), {iterations: 64});

  const configs = [
    {dim: 16, batches: [1, 16, 64, 256]},
    {dim: 64, batches: [1, 16, 64, 256]},
    {dim: 128, batches: [1, 16, 64, 128]},
    {dim: 160, batches: [1, 16, 64]},
  ];

  for (const {dim, batches} of configs) {
    // Measure CPU Simplex per-matrix cost on a few samples so large dims don't stall for minutes
    const cpuSamples = dim <= 16 ? 16 : dim <= 64 ? 4 : 2;
    const sampleMats = [];
    for (let s = 0; s < cpuSamples; s++) {
      const m = [];
      for (let i = 0; i < dim; i++) {
        const row = [];
        for (let j = 0; j < dim; j++) row.push(rng() * 2 - 1);
        m.push(row);
      }
      sampleMats.push(m);
    }
    // Warmup 1 solve
    solveZeroSumMatrix(sampleMats[0]);
    const tCpu0 = performance.now();
    for (let s = 0; s < cpuSamples; s++) solveZeroSumMatrix(sampleMats[s]);
    const cpuPerMatMs = (performance.now() - tCpu0) / cpuSamples;

    for (const B of batches) {
      const input = gpuMat.acquireMatrixInputView(B, dim, dim);
      for (let k = 0; k < input.length; k++) input[k] = rng() * 2 - 1;

      // Warmup
      gpuMat.solveBatch(B, dim, dim, null, {iterations: 256, certifyFp64: false});

      const gpuTimes = [];
      const wallTimes = [];
      const certTimes = [];
      let lastRes = null;
      for (let r = 0; r < 5; r++) {
        const resNoCert = gpuMat.solveBatch(B, dim, dim, null, {iterations: 256, certifyFp64: false});
        gpuTimes.push(resNoCert.timing.gpuMs);
        wallTimes.push(resNoCert.timing.wallMs);

        const tc0 = performance.now();
        lastRes = gpuMat.solveBatch(B, dim, dim, null, {iterations: 256, certifyFp64: true});
        certTimes.push(performance.now() - tc0);
      }

      const gaps = [];
      for (let b = 0; b < B; b++) gaps.push(lastRes.upperBounds[b] - lastRes.lowerBounds[b]);
      const estCpuMs = cpuPerMatMs * B;
      const medWall = median(wallTimes);
      const medGpu = median(gpuTimes);
      const medCert = median(certTimes);
      console.log(
        `    ${`${dim}x${dim}`.padEnd(8)} ${String(B).padStart(5)}   ` +
        `${estCpuMs.toFixed(2).padStart(15)}   ${medGpu.toFixed(3).padStart(11)}   ` +
        `${medWall.toFixed(3).padStart(12)}   ${medCert.toFixed(3).padStart(16)}   ` +
        `${(estCpuMs / medWall).toFixed(1).padStart(12)}x   ${median(gaps).toFixed(4)}`
      );
    }
  }
  console.log('');
}

// 3. Kernel B1: Exact 16-Roll Champions Damage Calculation (GPU vs TS src/engine/damage.ts)
{
  console.log('[3] Kernel B1: Exact 16-Roll Showdown/Champions Damage (GPU vs TS computeDamageRolls)');
  console.log('    Batch     CPU_TS(ms)   GPU_gpu(ms)   GPU_wall(ms)   Speedup(wall)   Throughput(M queries/s)');
  const gpuBattle = new GpuBattleKernel(backend);
  const fix = championsCases('2026-11').find(c => c.id === 'primarina-100-vs-mimikyu-100');
  const battle = createChampionsBattle(fix);
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  const move = ctx.sides[0].team[0].moves[0]; // Moonblast

  // Warmup CPU
  for (let i = 0; i < 200; i++) {
    computeDamageRolls(ctx, state, 0, 0, 1, 0, move, {
      isCrit: false, isSpread: false, pinchActive: false,
      multiscaleActive: false, bypassProtect: false, resistBerryActive: false,
    });
  }
  // Measure CPU per-call rate on 4096 calls
  const cpuN = 4096;
  const tc0 = performance.now();
  for (let i = 0; i < cpuN; i++) {
    computeDamageRolls(ctx, state, 0, 0, 1, 0, move, {
      isCrit: (i & 1) !== 0, isSpread: false, pinchActive: false,
      multiscaleActive: false, bypassProtect: false, resistBerryActive: false,
    });
  }
  const cpuPerCallMs = (performance.now() - tc0) / cpuN;

  // Warmup GPU
  gpuBattle.acquireDamageQueryBuffer(64);
  gpuBattle.dispatchDamageBatch(64);

  for (const B of [64, 512, 4096, 16384, 65536]) {
    const qBuf = gpuBattle.acquireDamageQueryBuffer(B);
    for (let i = 0; i < B; i++) {
      const off = i * 16;
      qBuf[off + 0] = 50;
      qBuf[off + 1] = 95;
      qBuf[off + 2] = 195;
      qBuf[off + 3] = 125;
      qBuf[off + 4] = 0;
      qBuf[off + 5] = 0;
      qBuf[off + 6] = typeNameToId('Fairy') | (typeNameToId('Water') << 8) | (typeNameToId('Fairy') << 16) | (typeNameToId('Ghost') << 24);
      qBuf[off + 7] = typeNameToId('Fairy');
      qBuf[off + 8] = DMG_FLAG_ATK_GROUNDED | DMG_FLAG_DEF_GROUNDED | (i & 1 ? 2 : 0);
    }
    const gpus = [];
    const walls = [];
    for (let r = 0; r < 9; r++) {
      const t = gpuBattle.dispatchDamageBatch(B);
      gpus.push(t.gpuMs);
      walls.push(t.wallMs);
    }
    const medGpu = median(gpus);
    const medWall = median(walls);
    const estCpu = cpuPerCallMs * B;
    const mqps = (B / (medWall / 1000)) / 1e6;
    console.log(
      `    ${String(B).padStart(6)}   ${estCpu.toFixed(3).padStart(11)}   ` +
      `${medGpu.toFixed(3).padStart(11)}   ${medWall.toFixed(3).padStart(12)}   ` +
      `${(estCpu / medWall).toFixed(1).padStart(12)}x   ${mqps.toFixed(2).padStart(23)}`
    );
  }
  console.log('');
}

// 4. Kernel B2: Flat-Struct SIMT Battle Transitions & Multi-Turn Rollouts (GPU vs TS stepBattle compute mode)
{
  console.log('[4] Kernel B2: Flat-Struct SIMT Battle Rollout Kernel (GPU vs TS stepBattle compute mode)');
  const gpuBattle = new GpuBattleKernel(backend);
  const fix = championsCases('2026-11').find(c => c.id === 'primarina-100-vs-mimikyu-100');
  const battle = createChampionsBattle(fix);
  const ctx = compileContextFromBattle(battle);
  const state = stateFromBattle(ctx, battle);
  const p1Acts = legalSideActions(ctx, state, 0);
  const p2Acts = legalSideActions(ctx, state, 1);

  // Measure CPU TS `stepBattle(..., mode='compute')` single-turn throughput
  const cpuSteps = 1000;
  for (let i = 0; i < 100; i++) {
    stepBattle(ctx, state, p1Acts[0], p2Acts[0], {mode: 'compute', rng: () => 0.5});
  }
  const tc0 = performance.now();
  let sSeed = 12345;
  const fastRng = () => {
    sSeed = (Math.imul(sSeed, 1664525) + 1013904223) >>> 0;
    return sSeed / 4294967296;
  };
  for (let i = 0; i < cpuSteps; i++) {
    stepBattle(ctx, state, p1Acts[i % p1Acts.length], p2Acts[i % p2Acts.length], {mode: 'compute', rng: fastRng});
  }
  const cpuStepMs = (performance.now() - tc0) / cpuSteps;
  console.log(`    CPU TS stepBattle(mode=compute): ${(cpuStepMs * 1000).toFixed(1)} µs/turn (${(1000 / cpuStepMs / 1e3).toFixed(1)}k turns/sec)`);
  console.log('    Batch    MaxTurns   GPU_gpu(ms)   GPU_wall(ms)   GPU_Turns/sec     vs_CPU_TS');

  const fillBattles = (buf, N) => {
    for (let i = 0; i < N; i++) {
      const off = i * FLAT_BATTLE_U32_STRIDE;
      buf[off + 0] = 187 | (187 << 16);
      buf[off + 1] = 94 | (94 << 16);
      buf[off + 2] = 195 | (136 << 16);
      buf[off + 3] = 80 | (50 << 16);
      buf[off + 4] = typeNameToId('Water') | (typeNameToId('Fairy') << 8);
      buf[off + 5] = packFlatBoosts(0, 0, 0, 0, 0);
      buf[off + 6] = FLAT_ITEM_ACTIVE | FLAT_FLAG_GROUNDED | FLAT_ITEM_LEFTOVERS;
      buf[off + 7] = packFlatMove(95, typeNameToId('Fairy'), 1, 100, 0, 0);
      buf[off + 8] = packFlatMove(90, typeNameToId('Water'), 1, 100, 0, 0);
      buf[off + 9] = packFlatMove(40, typeNameToId('Water'), 0, 100, 1, 0);
      buf[off + 10] = packFlatMove(0, typeNameToId('Normal'), 2, 0, 4, FLAT_MOVE_PROTECT);
      buf[off + 11] = 15 | (10 << 8) | (20 << 16) | (10 << 24);

      const p2 = off + 12;
      buf[p2 + 0] = 131 | (131 << 16);
      buf[p2 + 1] = 142 | (100 << 16);
      buf[p2 + 2] = 70 | (125 << 16);
      buf[p2 + 3] = 162 | (50 << 16);
      buf[p2 + 4] = typeNameToId('Ghost') | (typeNameToId('Fairy') << 8);
      buf[p2 + 5] = packFlatBoosts(0, 0, 0, 0, 0);
      buf[p2 + 6] = FLAT_ITEM_ACTIVE | FLAT_FLAG_GROUNDED | FLAT_ITEM_LIFE_ORB;
      buf[p2 + 7] = packFlatMove(90, typeNameToId('Fairy'), 0, 90, 0, 0);
      buf[p2 + 8] = packFlatMove(40, typeNameToId('Ghost'), 0, 100, 1, 0);
      buf[p2 + 9] = packFlatMove(70, typeNameToId('Ghost'), 0, 100, 0, 0);
      buf[p2 + 10] = 0;
      buf[p2 + 11] = 10 | (30 << 8) | (15 << 16);

      buf[off + 24] = 0;
      buf[off + 25] = 0;
      buf[off + 26] = (100003 + i * 2654435761) >>> 0;
      buf[off + 27] = 0;
    }
  };

  for (const [B, turns] of [[1024, 1], [4096, 1], [16384, 1], [65536, 1], [16384, 8], [65536, 8]]) {
    const buf = gpuBattle.acquireBattleStateBuffer(B);
    fillBattles(buf, B);
    gpuBattle.dispatchFlatBattleBatch(B, turns, true); // warmup

    const gpus = [];
    const walls = [];
    let avgTurns = turns;
    for (let r = 0; r < 7; r++) {
      fillBattles(buf, B);
      const t = gpuBattle.dispatchFlatBattleBatch(B, turns, true);
      gpus.push(t.gpuMs);
      walls.push(t.wallMs);
      if (r === 0) {
        let sumT = 0;
        for (let i = 0; i < B; i++) sumT += (buf[i * FLAT_BATTLE_U32_STRIDE + 25] >>> 24) & 0xff;
        avgTurns = sumT / B;
      }
    }
    const medGpu = median(gpus);
    const medWall = median(walls);
    const totalTurns = B * avgTurns;
    const gpuTps = totalTurns / (medWall / 1000);
    const cpuTps = 1000 / cpuStepMs;
    console.log(
      `    ${String(B).padStart(6)}   ${String(turns).padStart(8)}   ` +
      `${medGpu.toFixed(3).padStart(11)}   ${medWall.toFixed(3).padStart(12)}   ` +
      `${(gpuTps / 1e6).toFixed(2).padStart(10)}M/s   ${(gpuTps / cpuTps).toFixed(0).padStart(10)}x`
    );
  }
}
