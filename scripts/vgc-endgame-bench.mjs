import fs from 'node:fs';
import {witnessedBattle} from './vgc-replay-witness.mjs';
import path from 'node:path';
import {performance} from 'node:perf_hooks';
import {createRequire} from 'node:module';
import {pathToFileURL} from 'node:url';

const require = createRequire(import.meta.url);
const {BoundedSolver} = require('../dist/src/bounded-solver');
const {canRunInEngine, compileContextFromBattle, stateFromBattle, legalSideActions} = require('../dist/src/engine');
const {extractReplayEndgameState} = require('../dist/src/replay-endgame');
const {checkAdmission, encodeStaticContext} = require('../dist/src/native');

const REPLAY_DIR = path.resolve('data/champions-replays/doubles');

function parseArgs(argv) {
  const opts = {
    rem: 2,
    maxMs: 5000,
    tol: 0.04,
    limit: 0,
    filter: '',
    includeForfeit: false,
    profile: false,
    engine: 'compact',
    threads: 1,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--rem' && argv[i + 1]) opts.rem = Number(argv[++i]);
    else if (a === '--max-ms' && argv[i + 1]) opts.maxMs = Number(argv[++i]);
    else if (a === '--tol' && argv[i + 1]) opts.tol = Number(argv[++i]);
    else if (a === '--limit' && argv[i + 1]) opts.limit = Number(argv[++i]);
    else if (a === '--filter' && argv[i + 1]) opts.filter = argv[++i];
    else if (a === '--engine' && argv[i + 1]) opts.engine = argv[++i];
    else if (a === '--threads' && argv[i + 1]) opts.threads = Number(argv[++i]);
    else if (a === '--include-forfeit') opts.includeForfeit = true;
    else if (a === '--profile') opts.profile = true;
  }
  return opts;
}

export function extractEndgameFromReplay(replayPath, rem, includeForfeit = false) {
  const parsed = extractReplayEndgameState(replayPath, rem, includeForfeit);
  if (!parsed) return null;
  const file = path.resolve('fixtures/replays', `${parsed.shortId}_r${rem}.json`);
  if (!fs.existsSync(file)) return parsed;
  const witness = JSON.parse(fs.readFileSync(file, 'utf8'));
  if (witness.turn !== parsed.targetTurn) throw new Error('Mismatched replay turn');
  return {...parsed, ...witnessedBattle(replayPath, witness), witness};
}

export function loadReplayCase(caseId) {
  const match = /^(.+)_r([1-9]\d*)$/.exec(caseId);
  if (!match) throw new Error(`Expected replay id_rN, got ${caseId}`);
  const files = fs.readdirSync(REPLAY_DIR).filter(f =>
    f === `${match[1]}.json` || f.endsWith(`-${match[1]}.json`));
  if (files.length !== 1) throw new Error(`Expected one replay for ${caseId}, found ${files.length}`);
  const result = extractEndgameFromReplay(path.join(REPLAY_DIR, files[0]), Number(match[2]));
  if (!result) throw new Error(`Cannot reconstruct endgame for ${caseId}`);
  return result;
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const files = fs.readdirSync(REPLAY_DIR).filter(f => f.endsWith('.json')).sort();
  const cases = [];
  for (const f of files) {
    if (opts.filter && !f.includes(opts.filter)) continue;
    const c = extractEndgameFromReplay(path.join(REPLAY_DIR, f), opts.rem, opts.includeForfeit);
    if (!c) continue;
    const adm = canRunInEngine(c.battle);
    if (!adm.supported) {
      console.log(`[SKIP] ${c.shortId} T${c.targetTurn} (${c.shape}): ${adm.reason}`);
      continue;
    }
    if (opts.engine === 'native') {
      const ctx = compileContextFromBattle(c.battle);
      const nativeAdm = checkAdmission(encodeStaticContext(ctx));
      if (!nativeAdm.supported) {
        console.log(`[SKIP-NATIVE] ${c.shortId} T${c.targetTurn} (${c.shape}): ${nativeAdm.reason}`);
        continue;
      }
    }
    cases.push(c);
    if (opts.limit > 0 && cases.length >= opts.limit) break;
  }

  console.log(`VGC <=3v3 Endgame Benchmark | engine=${opts.engine} | threads=${opts.threads} | rem=${opts.rem} | maxSearchMs=${opts.maxMs} | tol=${opts.tol} | cases=${cases.length}`);
  console.log('─'.repeat(118));
  console.log(
    'ID'.padEnd(12),
    'Turn'.padEnd(6),
    'Fmt'.padEnd(5),
    'Matrix'.padEnd(9),
    'Prep'.padStart(7),
    'Search'.padStart(9),
    'Total'.padStart(9),
    'Conv'.padEnd(5),
    'Bounds'.padEnd(19),
    'Width'.padStart(7),
    'Nodes'.padStart(7),
    'Cells'.padStart(7),
    'Reason'
  );
  console.log('─'.repeat(118));

  let convergedCount = 0;
  let totalSearchMs = 0;
  let totalWallMs = 0;
  let totalWidth = 0;
  let wrLe5 = 0;
  let wrLe12_5 = 0;
  let wrLe25 = 0;
  let signCert = 0;
  let maxDropMs = 0;
  const byShape = new Map();

  for (const c of cases) {
    const ctx = compileContextFromBattle(c.battle);
    const st = stateFromBattle(ctx, c.battle);
    const m = legalSideActions(ctx, st, 0).length;
    const n = legalSideActions(ctx, st, 1).length;

    const solver = new BoundedSolver({
      engine: opts.engine,
      threads: opts.threads,
      tolerance: opts.tol,
      maxSearchMs: opts.maxMs,
    });
    const t0 = performance.now();
    const res = solver.solve(c.battle);
    const totalMs = performance.now() - t0;

    if (res.converged) convergedCount++;
    totalSearchMs += res.stats.searchMs;
    totalWallMs += totalMs;
    const width = res.upperBound - res.lowerBound;
    totalWidth += width;
    if (width <= 0.10 + 1e-9) wrLe5++;
    if (width <= 0.25 + 1e-9) wrLe12_5++;
    if (width <= 0.50 + 1e-9) wrLe25++;
    if (res.lowerBound > 1e-9 || res.upperBound < -1e-9) signCert++;
    const dropMs = Math.max(0, totalMs - res.stats.searchMs - res.stats.prepareMs);
    if (dropMs > maxDropMs) maxDropMs = dropMs;
    const sStat = byShape.get(c.shape) || {total: 0, conv: 0, sumWidth: 0, sumMs: 0};
    sStat.total++;
    if (res.converged) sStat.conv++;
    sStat.sumWidth += width;
    sStat.sumMs += res.stats.searchMs;
    byShape.set(c.shape, sStat);

    console.log(
      c.shortId.padEnd(12),
      `T${c.targetTurn}/${c.finalTurn}`.padEnd(6),
      c.shape.padEnd(5),
      `${m}x${n}`.padEnd(9),
      `${res.stats.prepareMs.toFixed(1)}ms`.padStart(7),
      `${res.stats.searchMs.toFixed(1)}ms`.padStart(9),
      `${totalMs.toFixed(1)}ms`.padStart(9),
      (res.converged ? 'YES' : 'NO').padEnd(5),
      `[${res.lowerBound.toFixed(4)}, ${res.upperBound.toFixed(4)}]`.padEnd(19),
      width.toFixed(4).padStart(7),
      String(res.stats.nodes).padStart(7),
      String(res.stats.expandedCells).padStart(7),
      res.stopReason || (res.exact ? 'exact' : 'tol')
    );
    if (opts.profile && solver.rootNode) {
      const root = solver.rootNode;
      const cells = root.cells;
      let expRoot = 0, tightRoot = 0, winRoot = 0, lossRoot = 0;
      const rowBest = [];
      for (let i = 0; i < m; i++) {
        let minL = 1, maxL = -1, minU = 1, maxU = -1, exp = 0;
        for (let j = 0; j < n; j++) {
          const ce = cells[i][j];
          if (ce.outcomes) { exp++; expRoot++; }
          if (ce.upper - ce.lower < 1.99) tightRoot++;
          if (ce.lower > 0.5) winRoot++;
          if (ce.upper < -0.5) lossRoot++;
          if (ce.lower < minL) minL = ce.lower;
          if (ce.lower > maxL) maxL = ce.lower;
          if (ce.upper < minU) minU = ce.upper;
          if (ce.upper > maxU) maxU = ce.upper;
        }
        if (exp > 0) rowBest.push({i, name: root.actions1[i].name, exp, minL, maxL, minU, maxU});
      }
      const colBest = [];
      for (let j = 0; j < n; j++) {
        let minU = 1, maxU = -1, exp = 0;
        for (let i = 0; i < m; i++) {
          const ce = cells[i][j];
          if (ce.outcomes) exp++;
          if (ce.upper < minU) minU = ce.upper;
          if (ce.upper > maxU) maxU = ce.upper;
        }
        if (exp > 0) colBest.push({j, name: root.actions2[j].name, exp, minU, maxU});
      }
      console.log(`   DIAG: rootExp=${expRoot}/${m * n} tight=${tightRoot} win=${winRoot} loss=${lossRoot} equivFill=${res.stats.equivCellsFilled || 0} protCont=${res.stats.protectContractions || 0} ppHits=${res.stats.ppCacheHits} monoUpd=${res.stats.monotoneUpdates} ppUpd=${res.stats.ppBoundUpdates} boxSplits=${res.stats.boxSplits} matSolves=${res.stats.matrixSolves} gpuCalls=${res.stats.gpuPriorCalls || 0} gpuMs=${(res.stats.gpuPriorMs || 0).toFixed(1)}`);
      console.log('   Rows:', rowBest.sort((a, b) => b.exp - a.exp).slice(0, 4).map(r => `[${r.i}]${r.name}(e=${r.exp},L=${r.minL.toFixed(2)}..${r.maxL.toFixed(2)},U=${r.minU.toFixed(2)}..${r.maxU.toFixed(2)})`).join(' | '));
      console.log('   Cols:', colBest.sort((a, b) => b.exp - a.exp).slice(0, 4).map(r => `[${r.j}]${r.name}(e=${r.exp},U=${r.minU.toFixed(2)}..${r.maxU.toFixed(2)})`).join(' | '));
    } else if (opts.profile) {
      let tightRoot = 0, winRoot = 0, lossRoot = 0;
      const rowBest = [];
      for (let i = 0; i < res.payoffMatrixLower.length; i++) {
        let minL = 1, maxL = -1, minU = 1, maxU = -1, tight = 0;
        for (let j = 0; j < res.payoffMatrixLower[i].length; j++) {
          const lo = res.payoffMatrixLower[i][j];
          const hi = res.payoffMatrixUpper[i][j];
          if (hi - lo < 1.99) { tight++; tightRoot++; }
          if (lo > 0.5) winRoot++;
          if (hi < -0.5) lossRoot++;
          if (lo < minL) minL = lo;
          if (lo > maxL) maxL = lo;
          if (hi < minU) minU = hi;
          if (hi > maxU) maxU = hi;
        }
        if (tight > 0) rowBest.push({i, name: res.p1Strategy[i]?.action ?? `#${i}`, tight, minL, maxL, minU, maxU});
      }
      const colBest = [];
      for (let j = 0; j < (res.payoffMatrixLower[0]?.length || 0); j++) {
        let minU = 1, maxU = -1, tight = 0;
        for (let i = 0; i < res.payoffMatrixLower.length; i++) {
          const lo = res.payoffMatrixLower[i][j];
          const hi = res.payoffMatrixUpper[i][j];
          if (hi - lo < 1.99) tight++;
          if (hi < minU) minU = hi;
          if (hi > maxU) maxU = hi;
        }
        if (tight > 0) colBest.push({j, name: res.p2Strategy[j]?.action ?? `#${j}`, tight, minU, maxU});
      }
      console.log(`   DIAG: tight=${tightRoot}/${m * n} win=${winRoot} loss=${lossRoot} equivFill=${res.stats.equivCellsFilled || 0} protCont=${res.stats.protectContractions || 0} ppHits=${res.stats.ppCacheHits} monoUpd=${res.stats.monotoneUpdates} ppUpd=${res.stats.ppBoundUpdates} boxSplits=${res.stats.boxSplits} matSolves=${res.stats.matrixSolves}`);
      console.log('   Rows:', rowBest.sort((a, b) => b.tight - a.tight).slice(0, 4).map(r => `[${r.i}]${r.name}(t=${r.tight},L=${r.minL.toFixed(2)}..${r.maxL.toFixed(2)},U=${r.minU.toFixed(2)}..${r.maxU.toFixed(2)})`).join(' | '));
      console.log('   Cols:', colBest.sort((a, b) => b.tight - a.tight).slice(0, 4).map(r => `[${r.j}]${r.name}(t=${r.tight},U=${r.minU.toFixed(2)}..${r.maxU.toFixed(2)})`).join(' | '));
    }
  }

  console.log('─'.repeat(118));
  const nCases = Math.max(1, cases.length);
  const avgWrWidthPct = ((totalWidth / nCases) / 2) * 100;
  console.log(`Summary: ${convergedCount}/${cases.length} converged | avgWinRateWidth=${avgWrWidthPct.toFixed(1)}% | wr<=5%:${wrLe5} wr<=12.5%:${wrLe12_5} wr<=25%:${wrLe25} signCert:${signCert}/${cases.length} | totalSearchMs=${(totalSearchMs / 1000).toFixed(2)}s totalWallMs=${(totalWallMs / 1000).toFixed(2)}s maxOverhead=${maxDropMs.toFixed(0)}ms`);
  for (const [shape, s] of [...byShape.entries()].sort()) {
    console.log(`  ${shape}: ${s.conv}/${s.total} converged | avgWidth=${(s.sumWidth / s.total).toFixed(4)} | avgSearchMs=${(s.sumMs / s.total).toFixed(1)}ms`);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main();
