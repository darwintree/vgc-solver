#!/usr/bin/env node
import {fork} from 'node:child_process';
import {createHash} from 'node:crypto';
import * as fs from 'node:fs';
import {createRequire} from 'node:module';
import * as os from 'node:os';
import * as path from 'node:path';
import {performance} from 'node:perf_hooks';
import {fileURLToPath} from 'node:url';

const require = createRequire(import.meta.url);
const {BoundedSolver} = require('../dist/src/bounded-solver.js');
const {
  canRunInEngine,
  cloneState,
  createDoublesActionScorer,
  createEngineBoundedAdapter,
  legalSideActions,
  stepBattle,
} = require('../dist/src/engine/index.js');
const {
  ACTION_FEATURE_DIM,
  ENTITY_COUNT,
  ENTITY_FEATURE_DIM,
  FEATURE_SCHEMA_VERSION,
  categorizeSideAction,
  extractBattleFeatures,
  extractReplayTurnStates,
  generateSyntheticMatchup,
  getSpeciesSplit,
  sideActionKey,
} = require('../dist/src/pruning/index.js');

const API_ORIGIN = 'https://replay.pokemonshowdown.com';
const USER_AGENT = 'curl/8.5.0';
const IS_LITTLE_ENDIAN = os.endianness() === 'LE';
const __filename = fileURLToPath(import.meta.url);

const CATEGORY_TO_U8 = Object.freeze({
  Attack: 0,
  Protect: 1,
  Switch: 2,
  'SpeedControl/Support': 3,
});

const TARGET_ENDGAME_SHAPES = new Set(['2v2', '3v2', '2v3', '1v2', '2v1', '1v3', '3v1']);
const ENDGAME_BUCKETS = Object.freeze({
  '2v2': '2v2',
  '3v2': '3v2',
  '2v3': '3v2',
  '1v2': 'small',
  '2v1': 'small',
  '1v3': 'small',
  '3v1': 'small',
});

const DEFAULT_QUOTA_2V2 = 144;
const DEFAULT_QUOTA_3V2 = 72;
const DEFAULT_QUOTA_SMALL = 250;

function parseBoolFlagVal(val, flagName) {
  if (val === 'true' || val === '1') return true;
  if (val === 'false' || val === '0') return false;
  throw new Error(`Invalid boolean value "${val}" for --${flagName}`);
}

function parseArgs(argv) {
  const opts = {
    mode: 'all',
    heldOutDir: 'data/champions-replays/doubles',
    trainReplaysDir: '.pruning-cache/train-replays/doubles',
    outDir: '.pruning-cache/step2-data-v3',
    formats: ['gen9championsvgc2026regmcbo3', 'gen9championsvgc2026regmdbo3'],
    targetReplays: 240,
    minRating: 1450,
    minTurns: 5,
    maxPages: 25,
    delayMs: 90,
    fetchOnly: false,
    skipFetch: false,
    refreshReplays: false,
    reuseCachedReplays: null,
    targetEndgames: null,
    quota2v2: DEFAULT_QUOTA_2V2,
    quota3v2: DEFAULT_QUOTA_3V2,
    quotaSmall: DEFAULT_QUOTA_SMALL,
    hasExplicitQuotas: false,
    solverMaxMsSmall: 1200,
    solverMaxMs2v2: 2000,
    solverMaxMs3v2: 2000,
    maxProd2v2: 4800,
    maxProd3v2: 3600,
    workerDeadlineMs: 190_000,
    solverTol: 0.05,
    brTol: 0.05,
    minEvSpread: 0.05,
    minActions: 4,
    workers: Math.min(os.cpus().length, 10),
    seed: 202602,
    valFraction: 0.1,
    workerShard: -1,
    workerTarget: 0,
    workerOut: '',
    help: false,
  };

  for (let i = 0; i < argv.length; i++) {
    const raw = argv[i];
    if (raw === '--help' || raw === '-h') {
      opts.help = true;
      continue;
    }
    if (raw === '--fetch-only') {
      opts.fetchOnly = true;
      continue;
    }
    if (raw === '--skip-fetch') {
      opts.skipFetch = true;
      continue;
    }
    if (raw === '--refresh-replays') {
      opts.refreshReplays = true;
      continue;
    }
    if (raw === '--reuse-cached-replays') {
      opts.reuseCachedReplays = true;
      continue;
    }
    if (raw === '--no-reuse-cached-replays') {
      opts.reuseCachedReplays = false;
      continue;
    }
    if (!raw.startsWith('--')) {
      throw new Error(`Unexpected positional argument: ${raw}`);
    }
    const eqIdx = raw.indexOf('=');
    const key = eqIdx >= 0 ? raw.slice(2, eqIdx) : raw.slice(2);
    const val = eqIdx >= 0 ? raw.slice(eqIdx + 1) : argv[++i];
    if (val === undefined) throw new Error(`Missing value for --${key}`);

    switch (key) {
      case 'mode':
        if (!['replays', 'endgames', 'all', 'endgames-worker'].includes(val)) {
          throw new Error(`Invalid --mode "${val}". Expected replays, endgames, or all.`);
        }
        opts.mode = val;
        break;
      case 'held-out-dir':
        opts.heldOutDir = val;
        break;
      case 'train-replays-dir':
        opts.trainReplaysDir = val;
        break;
      case 'out':
      case 'out-dir':
        opts.outDir = val;
        break;
      case 'reuse-cached-replays':
        opts.reuseCachedReplays = parseBoolFlagVal(val, 'reuse-cached-replays');
        break;
      case 'target-replays':
        opts.targetReplays = Number(val);
        break;
      case 'min-rating':
        opts.minRating = Number(val);
        break;
      case 'min-turns':
        opts.minTurns = Number(val);
        break;
      case 'max-pages':
        opts.maxPages = Number(val);
        break;
      case 'delay-ms':
        opts.delayMs = Number(val);
        break;
      case 'target-endgames':
        opts.targetEndgames = Number(val);
        break;
      case 'quota-2v2':
        opts.quota2v2 = Math.max(0, Number(val));
        opts.hasExplicitQuotas = true;
        break;
      case 'quota-3v2':
        opts.quota3v2 = Math.max(0, Number(val));
        opts.hasExplicitQuotas = true;
        break;
      case 'quota-small':
        opts.quotaSmall = Math.max(0, Number(val));
        opts.hasExplicitQuotas = true;
        break;
      case 'solver-max-ms':
        opts.solverMaxMsSmall = Number(val);
        break;
      case 'solver-max-ms-2v2':
        opts.solverMaxMs2v2 = Number(val);
        break;
      case 'solver-max-ms-3v2':
        opts.solverMaxMs3v2 = Number(val);
        break;
      case 'solver-max-ms-small':
        opts.solverMaxMsSmall = Number(val);
        break;
      case 'max-prod-2v2':
        opts.maxProd2v2 = Number(val);
        break;
      case 'max-prod-3v2':
        opts.maxProd3v2 = Number(val);
        break;
      case 'worker-deadline-ms':
        opts.workerDeadlineMs = Number(val);
        break;
      case 'solver-tol':
        opts.solverTol = Number(val);
        break;
      case 'br-tol':
        opts.brTol = Number(val);
        break;
      case 'min-ev-spread':
        opts.minEvSpread = Number(val);
        break;
      case 'min-actions':
        opts.minActions = Number(val);
        break;
      case 'workers':
        opts.workers = Math.max(1, Number(val));
        break;
      case 'seed':
        opts.seed = Number(val);
        break;
      case 'val-fraction':
        opts.valFraction = Number(val);
        break;
      case 'worker-shard':
        opts.workerShard = Number(val);
        break;
      case 'worker-target':
        opts.workerTarget = Number(val);
        break;
      case 'worker-out':
        opts.workerOut = val;
        break;
      default:
        throw new Error(`Unknown option: --${key}`);
    }
  }

  if (opts.refreshReplays && opts.reuseCachedReplays === true) {
    throw new Error('Conflicting options: --refresh-replays cannot be combined with --reuse-cached-replays');
  }

  if (opts.targetEndgames !== null && !opts.hasExplicitQuotas) {
    const total = Math.max(1, Math.round(opts.targetEndgames));
    const baseSum = DEFAULT_QUOTA_2V2 + DEFAULT_QUOTA_3V2 + DEFAULT_QUOTA_SMALL;
    opts.quota2v2 = Math.round((total * DEFAULT_QUOTA_2V2) / baseSum);
    opts.quota3v2 = Math.round((total * DEFAULT_QUOTA_3V2) / baseSum);
    opts.quotaSmall = Math.max(0, total - opts.quota2v2 - opts.quota3v2);
  }
  opts.targetEndgames = opts.quota2v2 + opts.quota3v2 + opts.quotaSmall;

  return opts;
}

function countCachedReplayJsonFiles(trainReplaysDir) {
  const absDir = path.resolve(trainReplaysDir);
  if (!fs.existsSync(absDir)) return 0;
  let count = 0;
  for (const name of fs.readdirSync(absDir)) {
    if (name.endsWith('.json')) count++;
  }
  return count;
}

function resolveReuseCachedReplays(opts) {
  if (opts.refreshReplays) return false;
  if (opts.reuseCachedReplays !== null) return opts.reuseCachedReplays;
  return countCachedReplayJsonFiles(opts.trainReplaysDir) >= 200;
}

function toLittleEndianBuffer(typedArray) {
  if (IS_LITTLE_ENDIAN) {
    return Buffer.from(typedArray.buffer, typedArray.byteOffset, typedArray.byteLength);
  }
  if (typedArray instanceof Uint8Array) {
    return Buffer.from(typedArray);
  }
  const buf = Buffer.allocUnsafe(typedArray.byteLength);
  if (typedArray instanceof Float32Array) {
    for (let i = 0; i < typedArray.length; i++) buf.writeFloatLE(typedArray[i], i * 4);
  } else if (typedArray instanceof Int32Array) {
    for (let i = 0; i < typedArray.length; i++) buf.writeInt32LE(typedArray[i], i * 4);
  } else {
    throw new Error(`Unsupported TypedArray: ${typedArray.constructor.name}`);
  }
  return buf;
}

function assertAllFinite(arr, label, context = '') {
  for (let i = 0; i < arr.length; i++) {
    if (!Number.isFinite(arr[i])) {
      throw new Error(`Non-finite value (${arr[i]}) in ${label}${context ? ` (${context})` : ''} at index ${i}`);
    }
  }
}

function deterministicScore(seed, id) {
  return createHash('sha256').update(`${seed}:${id}`).digest('hex');
}

function toId(text) {
  return String(text ?? '').toLowerCase().replace(/[^a-z0-9]/g, '');
}

function pairKey(players) {
  const ids = (Array.isArray(players) ? players : []).map(toId).filter(Boolean).sort();
  return ids.join('::');
}

function sleep(ms) {
  return new Promise(resolve => setTimeout(resolve, ms));
}

// ============================================================================
// Mode A: Public Champions VGC OTS Replays
// ============================================================================

function loadHeldOutDenyList(heldOutDir) {
  const absDir = path.resolve(heldOutDir);
  if (!fs.existsSync(absDir)) {
    throw new Error(`Held-out replay directory not found: ${absDir}`);
  }
  const files = fs.readdirSync(absDir).filter(f => f.endsWith('.json')).sort();
  if (files.length === 0) {
    throw new Error(`No held-out replay JSON files found in ${absDir}`);
  }

  const fullIds = new Set();
  const shortIds = new Set();
  for (const file of files) {
    const stem = path.basename(file, '.json');
    fullIds.add(stem);
    const tail = stem.split('-').pop();
    if (tail) shortIds.add(tail);

    const raw = JSON.parse(fs.readFileSync(path.join(absDir, file), 'utf8'));
    if (typeof raw.id === 'string' && raw.id.length > 0) {
      fullIds.add(raw.id);
      const rawTail = raw.id.split('-').pop();
      if (rawTail) shortIds.add(rawTail);
    }
  }

  const frozenFull = Object.freeze([...fullIds].sort());
  const frozenShort = Object.freeze([...shortIds].sort());

  return Object.freeze({
    count: files.length,
    fullIds: frozenFull,
    has(replayId) {
      const id = String(replayId ?? '');
      if (fullIds.has(id)) return true;
      const tail = id.split('-').pop();
      return Boolean(tail && shortIds.has(tail));
    },
    assertNoOverlap(candidateIds, label) {
      const overlaps = [];
      for (const id of candidateIds) {
        if (this.has(id)) overlaps.push(id);
      }
      if (overlaps.length > 0) {
        throw new Error(
          `HARD INVARIANT VIOLATION (${label}): ${overlaps.length} held-out replay IDs overlapped: ${overlaps.slice(0, 5).join(', ')}`
        );
      }
      return 0;
    },
    _shortIdsCount: frozenShort.length,
  });
}

function analyzeReplayQuick(replay) {
  const log = typeof replay?.log === 'string' ? replay.log : '';
  const lines = log.split(/\r?\n/);
  let winner = null;
  let tied = false;
  let inactivity = false;
  let turns = 0;
  const showteamSides = new Set();

  for (const line of lines) {
    if (!line.startsWith('|')) continue;
    const parts = line.split('|');
    const cmd = parts[1] ?? '';
    if (cmd === 'win') winner = parts[2] ?? null;
    else if (cmd === 'tie') tied = true;
    else if (cmd === 'turn') {
      const n = Number(parts[2]);
      if (Number.isInteger(n) && n > turns) turns = n;
    } else if (cmd === 'showteam') {
      if (parts[2] === 'p1' || parts[2] === 'p2') showteamSides.add(parts[2]);
    } else if (cmd === '-message' || cmd === 'inactive') {
      const msg = parts.slice(2).join('|');
      if (/lost due to inactivity/i.test(msg)) inactivity = true;
    }
  }

  return {
    winner,
    tied,
    inactivity,
    turns,
    hasShowteam: showteamSides.has('p1') && showteamSides.has('p2'),
  };
}

async function fetchText(url, retries = 3) {
  for (let attempt = 1; attempt <= retries; attempt++) {
    const res = await fetch(url, {
      headers: {
        'User-Agent': USER_AGENT,
        Accept: 'application/json',
      },
      signal: AbortSignal.timeout(30_000),
    });
    if (res.ok) return await res.text();
    if ((res.status === 429 || res.status >= 500) && attempt < retries) {
      await sleep(500 * attempt);
      continue;
    }
    throw new Error(`HTTP ${res.status} for ${url}`);
  }
  throw new Error(`Failed after ${retries} attempts: ${url}`);
}

async function fetchSearchCandidates(formatid, minRating, maxPages, delayMs) {
  const byId = new Map();
  let pagesFetched = 0;

  for (let page = 1; page <= maxPages; page++) {
    const url = `${API_ORIGIN}/search.json?format=${encodeURIComponent(formatid)}&sort=rating&page=${page}`;
    const text = await fetchText(url);
    const items = JSON.parse(text);
    pagesFetched++;
    if (!Array.isArray(items) || items.length === 0) break;

    let pageMinRating = Infinity;
    for (const item of items) {
      if (typeof item.rating === 'number' && item.rating < pageMinRating) {
        pageMinRating = item.rating;
      }
      if (item?.id && !byId.has(item.id)) {
        byId.set(item.id, item);
      }
    }

    if (items.length < 51 || pageMinRating < minRating) {
      break;
    }
    if (delayMs > 0) await sleep(delayMs);
  }

  const sorted = [...byId.values()].sort((a, b) => {
    const ratingDiff = (b.rating ?? -1) - (a.rating ?? -1);
    if (ratingDiff !== 0) return ratingDiff;
    const timeDiff = (b.uploadtime ?? 0) - (a.uploadtime ?? 0);
    if (timeDiff !== 0) return timeDiff;
    return String(a.id).localeCompare(String(b.id));
  });

  return {candidates: sorted, pagesFetched};
}

function scanCachedTrainReplays(trainReplaysDir, HELD_OUT_IDS, minRating, minTurns) {
  const absDir = path.resolve(trainReplaysDir);
  if (!fs.existsSync(absDir)) return [];
  const files = fs.readdirSync(absDir).filter(f => f.endsWith('.json')).sort();
  const valid = [];
  const ids = [];

  for (const file of files) {
    const filePath = path.join(absDir, file);
    const raw = JSON.parse(fs.readFileSync(filePath, 'utf8'));
    const id = raw.id || path.basename(file, '.json');
    ids.push(id);
    if (HELD_OUT_IDS.has(id)) {
      throw new Error(`HARD INVARIANT VIOLATION: cached replay ${id} is in HELD_OUT_IDS`);
    }
    const analysis = analyzeReplayQuick(raw);
    const rating = typeof raw.rating === 'number' ? raw.rating : 0;
    if (!analysis.winner || analysis.tied || analysis.inactivity) continue;
    if (rating < minRating || analysis.turns < minTurns || !analysis.hasShowteam) continue;
    valid.push({id, filePath, raw, analysis});
  }

  HELD_OUT_IDS.assertNoOverlap(ids, 'cached train replays');
  return valid;
}

async function fetchTrainingReplays(opts, HELD_OUT_IDS) {
  const absDir = path.resolve(opts.trainReplaysDir);
  fs.mkdirSync(absDir, {recursive: true});

  if (opts.refreshReplays) {
    for (const name of fs.readdirSync(absDir)) {
      if (name.endsWith('.json')) fs.rmSync(path.join(absDir, name));
    }
  }

  const existing = scanCachedTrainReplays(absDir, HELD_OUT_IDS, opts.minRating, opts.minTurns);
  const existingIds = new Set(existing.map(e => e.id));
  const pairCounts = new Map();
  for (const e of existing) {
    const pk = pairKey(e.raw.players);
    if (pk) pairCounts.set(pk, (pairCounts.get(pk) ?? 0) + 1);
  }

  if (!opts.refreshReplays && existing.length >= opts.targetReplays) {
    console.log(`[replays] Using ${existing.length} already-cached replays in ${absDir} (heldOutOverlap=0).`);
    return existing;
  }

  console.log(
    `[replays] Cached=${existing.length}/${opts.targetReplays}; fetching from ${opts.formats.join(', ')} ` +
      `(rating>=${opts.minRating}, turns>=${opts.minTurns})...`
  );

  const allCandidates = [];
  const seenCandidateIds = new Set(existingIds);
  for (const formatid of opts.formats) {
    const {candidates, pagesFetched} = await fetchSearchCandidates(
      formatid,
      opts.minRating,
      opts.maxPages,
      opts.delayMs
    );
    let eligibleCount = 0;
    for (const item of candidates) {
      if (!item?.id || seenCandidateIds.has(item.id)) continue;
      if (item.private || item.password) continue;
      if (typeof item.rating !== 'number' || item.rating < opts.minRating) continue;
      if (HELD_OUT_IDS.has(item.id)) continue;
      seenCandidateIds.add(item.id);
      allCandidates.push(item);
      eligibleCount++;
    }
    console.log(
      `[replays] Search format=${formatid}: pages=${pagesFetched}, total=${candidates.length}, eligible=${eligibleCount}`
    );
  }

  allCandidates.sort((a, b) => {
    const r = (b.rating ?? -1) - (a.rating ?? -1);
    if (r !== 0) return r;
    const t = (b.uploadtime ?? 0) - (a.uploadtime ?? 0);
    if (t !== 0) return t;
    return String(a.id).localeCompare(String(b.id));
  });

  // Two passes over player-pair caps so we prefer unique player pairs first, then allow up to 4 per pair if needed
  const rejections = {
    heldout_denied: 0,
    fetch_error: 0,
    no_win: 0,
    inactivity: 0,
    too_few_turns: 0,
    missing_showteam: 0,
    pair_capped: 0,
  };

  let fetchedCount = 0;
  const savedSet = new Set(existingIds);
  const deferredForPairCap = [];

  const tryFetchCandidate = async (item, maxPerPair) => {
    if (HELD_OUT_IDS.has(item.id)) {
      rejections.heldout_denied++;
      return false;
    }
    const pk = pairKey(item.players);
    if (pk && (pairCounts.get(pk) ?? 0) >= maxPerPair) {
      rejections.pair_capped++;
      return 'pair_capped';
    }
    const apiUrl = `${API_ORIGIN}/${encodeURIComponent(item.id)}.json`;
    let rawText;
    let replay;
    try {
      rawText = await fetchText(apiUrl);
      replay = JSON.parse(rawText);
      fetchedCount++;
    } catch (err) {
      rejections.fetch_error++;
      return false;
    }
    if (opts.delayMs > 0) await sleep(opts.delayMs);

    const replayId = replay.id || item.id;
    if (HELD_OUT_IDS.has(replayId)) {
      rejections.heldout_denied++;
      return false;
    }
    const analysis = analyzeReplayQuick(replay);
    if (!analysis.winner || analysis.tied) {
      rejections.no_win++;
      return false;
    }
    if (analysis.inactivity) {
      rejections.inactivity++;
      return false;
    }
    if (analysis.turns < opts.minTurns) {
      rejections.too_few_turns++;
      return false;
    }
    if (!analysis.hasShowteam) {
      rejections.missing_showteam++;
      return false;
    }

    const actualPair = pairKey(replay.players ?? item.players);
    if (actualPair && (pairCounts.get(actualPair) ?? 0) >= maxPerPair) {
      rejections.pair_capped++;
      return 'pair_capped';
    }
    if (actualPair) pairCounts.set(actualPair, (pairCounts.get(actualPair) ?? 0) + 1);

    const outPath = path.join(absDir, `${replayId}.json`);
    fs.writeFileSync(outPath, rawText, 'utf8');
    savedSet.add(replayId);
    return true;
  };

  for (const item of allCandidates) {
    if (savedSet.size >= opts.targetReplays) break;
    const status = await tryFetchCandidate(item, 2);
    if (status === 'pair_capped') deferredForPairCap.push(item);
  }
  if (savedSet.size < opts.targetReplays && deferredForPairCap.length > 0) {
    for (const item of deferredForPairCap) {
      if (savedSet.size >= opts.targetReplays) break;
      await tryFetchCandidate(item, 5);
    }
  }

  const finalCached = scanCachedTrainReplays(absDir, HELD_OUT_IDS, opts.minRating, opts.minTurns);
  const manifestPath = path.join(path.dirname(absDir), 'manifest.json');
  const ratings = finalCached.map(c => c.raw.rating).filter(r => typeof r === 'number');
  const turnList = finalCached.map(c => c.analysis.turns);
  fs.writeFileSync(
    manifestPath,
    `${JSON.stringify(
      {
        schemaVersion: 1,
        source: API_ORIGIN,
        retrievedAt: new Date().toISOString(),
        totalCount: finalCached.length,
        heldOutCount: HELD_OUT_IDS.count,
        heldOutOverlap: 0,
        ratingRange: ratings.length ? {min: Math.min(...ratings), max: Math.max(...ratings)} : null,
        turnRange: turnList.length ? {min: Math.min(...turnList), max: Math.max(...turnList)} : null,
        fetchedThisRun: fetchedCount,
        rejections,
        replayIds: finalCached.map(c => c.id),
      },
      null,
      2
    )}\n`,
    'utf8'
  );
  console.log(
    `[replays] Cached ${finalCached.length} valid replays in ${absDir} (fetched=${fetchedCount}, heldOutOverlap=0).`
  );
  return finalCached;
}

function writeReplaySplitDataset(splitName, replayEntries, outDir, heldOutOverlap) {
  const absOut = path.resolve(outDir);
  fs.mkdirSync(absOut, {recursive: true});

  const numStates = replayEntries.reduce((acc, r) => acc + r.samples.length, 0);
  const totalActions = replayEntries.reduce(
    (acc, r) => acc + r.samples.reduce((s, st) => s + st.numActions, 0),
    0
  );

  const entities = new Float32Array(numStates * ENTITY_COUNT * ENTITY_FEATURE_DIM);
  const actions = new Float32Array(totalActions * ACTION_FEATURE_DIM);
  const offsets = new Int32Array(numStates + 1);
  const humanActionIdx = new Int32Array(numStates);
  const categories = new Uint8Array(numStates);
  const actionCategories = new Uint8Array(totalActions);

  const catCounts = [0, 0, 0, 0];
  let stateCursor = 0;
  let actionCursor = 0;
  offsets[0] = 0;

  for (const r of replayEntries) {
    for (const s of r.samples) {
      assertAllFinite(s.entities, 'entities', `${r.id}:T${s.turn}:s${s.sideIdx}`);
      assertAllFinite(s.actions, 'actions', `${r.id}:T${s.turn}:s${s.sideIdx}`);

      entities.set(s.entities, stateCursor * ENTITY_COUNT * ENTITY_FEATURE_DIM);
      actions.set(s.actions, actionCursor * ACTION_FEATURE_DIM);
      actionCategories.set(s.actionCategories, actionCursor);
      humanActionIdx[stateCursor] = s.humanActionIdx;
      categories[stateCursor] = s.categoryCode;
      if (actionCategories[actionCursor + s.humanActionIdx] !== s.categoryCode) {
        throw new Error(
          `Category mismatch at ${r.id} T${s.turn}: human=${s.categoryCode} vs legal=${actionCategories[actionCursor + s.humanActionIdx]}`
        );
      }

      catCounts[s.categoryCode]++;
      actionCursor += s.numActions;
      stateCursor++;
      offsets[stateCursor] = actionCursor;
    }
  }

  if (stateCursor !== numStates || actionCursor !== totalActions) {
    throw new Error(`Size mismatch writing ${splitName}: states=${stateCursor}/${numStates}, actions=${actionCursor}/${totalActions}`);
  }

  fs.writeFileSync(path.join(absOut, 'entities.f32'), toLittleEndianBuffer(entities));
  fs.writeFileSync(path.join(absOut, 'actions.f32'), toLittleEndianBuffer(actions));
  fs.writeFileSync(path.join(absOut, 'offsets.i32'), toLittleEndianBuffer(offsets));
  fs.writeFileSync(path.join(absOut, 'human_action_idx.i32'), toLittleEndianBuffer(humanActionIdx));
  fs.writeFileSync(path.join(absOut, 'categories.u8'), toLittleEndianBuffer(categories));
  fs.writeFileSync(path.join(absOut, 'action_categories.u8'), toLittleEndianBuffer(actionCategories));

  const categoryCounts = {
    Protect: catCounts[1],
    Switch: catCounts[2],
    SpeedControl: catCounts[3],
    Attack: catCounts[0],
  };

  const meta = {
    schemaVersion: FEATURE_SCHEMA_VERSION,
    split: splitName,
    entityCount: ENTITY_COUNT,
    entityDim: ENTITY_FEATURE_DIM,
    actionDim: ACTION_FEATURE_DIM,
    numStates,
    totalActions,
    categoryCounts,
    numReplays: replayEntries.length,
    heldOutOverlap,
    replayIds: replayEntries.map(r => r.id),
  };

  fs.writeFileSync(path.join(absOut, 'meta.json'), `${JSON.stringify(meta, null, 2)}\n`, 'utf8');
  return meta;
}

async function runReplaysMode(opts) {
  const t0 = performance.now();
  const HELD_OUT_IDS = loadHeldOutDenyList(opts.heldOutDir);
  console.log(`[replays] Loaded immutable HELD_OUT_IDS (${HELD_OUT_IDS.count} replays, ${HELD_OUT_IDS.fullIds.length} keys).`);

  const reuseCached = resolveReuseCachedReplays(opts);
  let cachedReplays;
  if (opts.skipFetch || reuseCached) {
    const jsonCount = countCachedReplayJsonFiles(opts.trainReplaysDir);
    cachedReplays = scanCachedTrainReplays(opts.trainReplaysDir, HELD_OUT_IDS, opts.minRating, opts.minTurns);
    const reason = opts.skipFetch ? '--skip-fetch' : `--reuse-cached-replays (cachedFiles=${jsonCount})`;
    console.log(
      `[replays] ${reason}: loaded ${cachedReplays.length} valid cached replays from ${opts.trainReplaysDir} (0 network requests, heldOutOverlap=0).`
    );
  } else {
    cachedReplays = await fetchTrainingReplays(opts, HELD_OUT_IDS);
  }

  const heldOutOverlap = HELD_OUT_IDS.assertNoOverlap(
    cachedReplays.map(r => r.id),
    'final replay corpus'
  );

  if (opts.fetchOnly) {
    console.log(`[replays] --fetch-only complete (${cachedReplays.length} replays, heldOutOverlap=${heldOutOverlap}).`);
    return {cachedCount: cachedReplays.length, heldOutOverlap};
  }

  if (cachedReplays.length === 0) {
    throw new Error(`No cached replays found in ${opts.trainReplaysDir}. Run without --skip-fetch first.`);
  }

  const validReplays = [];
  let totalTurnSamplesRaw = 0;

  for (const entry of cachedReplays) {
    const rawSamples = extractReplayTurnStates(entry.filePath);
    totalTurnSamplesRaw += rawSamples.length;
    const processed = [];

    for (const s of rawSamples) {
      if (s.state.phase.kind !== 'turn') continue;
      if (s.legalActions.length <= 1) continue;

      let humanActionIdx = s.legalActions.indexOf(s.humanAction);
      if (humanActionIdx < 0) {
        humanActionIdx = s.legalActions.findIndex(la => sideActionKey(la) === s.humanActionKey);
      }
      if (humanActionIdx < 0) continue;

      const feats = extractBattleFeatures(s.ctx, s.state, s.sideIdx, s.legalActions);
      if (
        feats.entityCount !== ENTITY_COUNT ||
        feats.entityFeatureDim !== ENTITY_FEATURE_DIM ||
        feats.actionFeatureDim !== ACTION_FEATURE_DIM ||
        feats.actionCount !== s.legalActions.length
      ) {
        throw new Error(`Feature shape mismatch in replay ${entry.id} T${s.turn}`);
      }
      assertAllFinite(feats.entities, 'entities', `${entry.id}:T${s.turn}`);
      assertAllFinite(feats.actions, 'actions', `${entry.id}:T${s.turn}`);

      const catStr = categorizeSideAction(s.ctx, s.state, s.sideIdx, s.humanAction);
      const categoryCode = CATEGORY_TO_U8[catStr];
      if (categoryCode === undefined) {
        throw new Error(`Unknown action category: ${catStr}`);
      }

      const actionCats = new Uint8Array(s.legalActions.length);
      for (let j = 0; j < s.legalActions.length; j++) {
        const cStr = categorizeSideAction(s.ctx, s.state, s.sideIdx, s.legalActions[j]);
        const cCode = CATEGORY_TO_U8[cStr];
        if (cCode === undefined) throw new Error(`Unknown legal action category: ${cStr}`);
        actionCats[j] = cCode;
      }

      processed.push({
        turn: s.turn,
        sideIdx: s.sideIdx,
        numActions: s.legalActions.length,
        entities: feats.entities,
        actions: feats.actions,
        humanActionIdx,
        categoryCode,
        actionCategories: actionCats,
      });
    }

    if (processed.length > 0) {
      validReplays.push({id: entry.id, samples: processed});
    }
  }

  if (validReplays.length < 2) {
    throw new Error(`Need at least 2 valid replays to split train/val, got ${validReplays.length}`);
  }

  const ordered = validReplays
    .slice()
    .sort((a, b) => deterministicScore(opts.seed, a.id).localeCompare(deterministicScore(opts.seed, b.id)));
  const valCount = Math.max(1, Math.round(ordered.length * opts.valFraction));
  const valReplays = ordered.slice(0, valCount);
  const trainReplays = ordered.slice(valCount);

  // Verify disjointness across splits and against HELD_OUT_IDS
  const valSet = new Set(valReplays.map(r => r.id));
  for (const r of trainReplays) {
    if (valSet.has(r.id)) throw new Error(`Split overlap detected for ${r.id}`);
  }
  HELD_OUT_IDS.assertNoOverlap(trainReplays.map(r => r.id), 'replays-train');
  HELD_OUT_IDS.assertNoOverlap(valReplays.map(r => r.id), 'replays-val');

  const trainMeta = writeReplaySplitDataset(
    'replays-train',
    trainReplays,
    path.join(opts.outDir, 'replays-train'),
    0
  );
  const valMeta = writeReplaySplitDataset(
    'replays-val',
    valReplays,
    path.join(opts.outDir, 'replays-val'),
    0
  );

  const elapsedSec = ((performance.now() - t0) / 1000).toFixed(2);
  console.log(
    `[replays] Exported replays-train (${trainMeta.numReplays} replays, ${trainMeta.numStates} states, ` +
      `${trainMeta.totalActions} actions, cats=${JSON.stringify(trainMeta.categoryCounts)}) ` +
      `& replays-val (${valMeta.numReplays} replays, ${valMeta.numStates} states, ` +
      `${valMeta.totalActions} actions, cats=${JSON.stringify(valMeta.categoryCounts)}) ` +
      `in ${elapsedSec}s (rawSamples=${totalTurnSamplesRaw}, heldOutOverlap=0).`
  );

  return {trainMeta, valMeta, elapsedSec: Number(elapsedSec)};
}

// ============================================================================
// Mode B: Synthetic Exact 2v2/3v2/2v1 Endgames
// ============================================================================

class FastRng {
  constructor(seed) {
    this.state = (seed >>> 0) || 1;
  }
  next() {
    let t = (this.state += 0x6d2b79f5);
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  }
  int(maxExclusive) {
    if (maxExclusive <= 1) return 0;
    return Math.floor(this.next() * maxExclusive);
  }
  chance(p) {
    return this.next() < p;
  }
  pick(arr) {
    return arr[this.int(arr.length)];
  }
}

function countAlive(state, sideIdx) {
  let n = 0;
  const mons = state.sides[sideIdx].pokemon;
  for (let i = 0; i < mons.length; i++) {
    if (!mons[i].fainted && mons[i].hp > 0) n++;
  }
  return n;
}

function assertTrainOnlyMatchup(matchup, splitInfo) {
  for (const sideTeam of [matchup.p1, matchup.p2]) {
    for (const id of sideTeam.speciesIds) {
      if (splitInfo.holdoutSpecies.has(id) || !splitInfo.trainSpecies.has(id)) {
        throw new Error(`HOLDOUT LEAKAGE DETECTED in speciesIds: ${id}`);
      }
    }
    for (const fid of sideTeam.baseSpeciesIds) {
      if (splitInfo.holdoutFamilies.has(fid) || !splitInfo.trainFamilies.has(fid)) {
        throw new Error(`HOLDOUT LEAKAGE DETECTED in baseSpeciesIds: ${fid}`);
      }
    }
    if (sideTeam.megaSpeciesId) {
      if (
        splitInfo.holdoutSpecies.has(sideTeam.megaSpeciesId) ||
        !splitInfo.trainSpecies.has(sideTeam.megaSpeciesId)
      ) {
        throw new Error(`HOLDOUT LEAKAGE DETECTED in megaSpeciesId: ${sideTeam.megaSpeciesId}`);
      }
    }
  }
  for (const sideIdx of [0, 1]) {
    for (const mon of matchup.ctx.sides[sideIdx].team) {
      if (splitInfo.holdoutSpecies.has(mon.speciesId)) {
        throw new Error(`HOLDOUT LEAKAGE DETECTED in ctx.team: ${mon.speciesId}`);
      }
      if (mon.megaForme && splitInfo.holdoutSpecies.has(mon.megaForme.speciesId)) {
        throw new Error(`HOLDOUT LEAKAGE DETECTED in ctx.team megaForme: ${mon.megaForme.speciesId}`);
      }
    }
  }
}

function pickRolloutSideAction(ctx, state, sideIdx, legalActions, rng) {
  if (legalActions.length <= 1) return legalActions[0];
  if (state.phase.kind !== 'turn' || rng.chance(0.18)) {
    return rng.pick(legalActions);
  }
  const scorer = createDoublesActionScorer(ctx, state, sideIdx);
  // createDoublesActionScorer assigns LOWER score to better actions
  const scores = new Float64Array(legalActions.length);
  let minScore = Infinity;
  for (let i = 0; i < legalActions.length; i++) {
    const s = scorer(legalActions[i]);
    scores[i] = s;
    if (s < minScore) minScore = s;
  }
  const temp = 25;
  let sumW = 0;
  const weights = new Float64Array(legalActions.length);
  for (let i = 0; i < legalActions.length; i++) {
    const w = Math.exp(Math.max(-30, -(scores[i] - minScore) / temp));
    weights[i] = w;
    sumW += w;
  }
  let r = rng.next() * sumW;
  for (let i = 0; i < legalActions.length; i++) {
    r -= weights[i];
    if (r <= 0) return legalActions[i];
  }
  return legalActions[legalActions.length - 1];
}

function extractSideSolveRecords(res, solver, ctx, state, matchupKey, shape, opts) {
  const root = solver.rootNode;
  if (!res.converged || !root) return [];
  const actions1 = root.actions1 || [];
  const actions2 = root.actions2 || [];
  const mat = res.payoffMatrix || [];
  if (!actions1.length || !actions2.length || mat.length !== actions1.length) return [];
  if (res.p1Strategy.length !== actions1.length || res.p2Strategy.length !== actions2.length) return [];

  const normalizeWeights = rawWeights => {
    let sum = 0;
    for (let i = 0; i < rawWeights.length; i++) {
      const w = rawWeights[i];
      if (!Number.isFinite(w) || w < -1e-7) return null;
      sum += Math.max(0, w);
    }
    if (sum <= 0.99 || sum > 1.01) return null;
    const out = new Float32Array(rawWeights.length);
    for (let i = 0; i < rawWeights.length; i++) {
      out[i] = Math.max(0, rawWeights[i]) / sum;
    }
    // Fix minor float32 normalization residual on argmax
    let f32Sum = 0;
    let maxIdx = 0;
    for (let i = 0; i < out.length; i++) {
      f32Sum += out[i];
      if (out[i] > out[maxIdx]) maxIdx = i;
    }
    out[maxIdx] = Math.max(0, out[maxIdx] + (1 - f32Sum));
    return out;
  };

  const p1Weights = normalizeWeights(res.p1Strategy.map(e => e.probability));
  const p2Weights = normalizeWeights(res.p2Strategy.map(e => e.probability));
  if (!p1Weights || !p2Weights) return [];

  const records = [];

  const buildSide = (sideIdx, actions, oppWeights, ownWeights) => {
    if (actions.length < opts.minActions) return;
    const numActions = actions.length;
    const evs = new Float32Array(numActions);
    let bestEv = -Infinity;
    let worstEv = Infinity;

    for (let i = 0; i < numActions; i++) {
      let ev = 0;
      if (sideIdx === 0) {
        const row = mat[i];
        for (let j = 0; j < oppWeights.length; j++) {
          ev += row[j] * oppWeights[j];
        }
      } else {
        for (let r = 0; r < oppWeights.length; r++) {
          ev -= mat[r][i] * oppWeights[r];
        }
      }
      if (!Number.isFinite(ev) || ev < -1 - 1e-4 || ev > 1 + 1e-4) return;
      ev = Math.max(-1, Math.min(1, ev));
      evs[i] = ev;
      if (ev > bestEv) bestEv = ev;
      if (ev < worstEv) worstEv = ev;
    }

    const evSpread = bestEv - worstEv;
    if (!(evSpread > opts.minEvSpread)) return;

    const brMask = new Uint8Array(numActions);
    let brCount = 0;
    for (let i = 0; i < numActions; i++) {
      if (evs[i] >= bestEv - opts.brTol) {
        brMask[i] = 1;
        brCount++;
      }
    }
    if (brCount === 0) return;

    const legalActions = actions.map(a => a.sideAction);
    const feats = extractBattleFeatures(ctx, state, sideIdx, legalActions);
    if (
      feats.entityCount !== ENTITY_COUNT ||
      feats.entityFeatureDim !== ENTITY_FEATURE_DIM ||
      feats.actionFeatureDim !== ACTION_FEATURE_DIM ||
      feats.actionCount !== numActions
    ) {
      throw new Error(`Endgame feature shape mismatch: ${feats.actionCount} vs ${numActions}`);
    }
    assertAllFinite(feats.entities, 'endgame entities', matchupKey);
    assertAllFinite(feats.actions, 'endgame actions', matchupKey);
    assertAllFinite(ownWeights, 'eq_weights', matchupKey);
    assertAllFinite(evs, 'action_evs', matchupKey);

    records.push({
      matchupKey,
      shape,
      sideIdx,
      numActions,
      evSpread,
      entities: feats.entities,
      actions: feats.actions,
      eqWeights: ownWeights,
      brMask,
      actionEvs: evs,
    });
  };

  buildSide(0, actions1, p2Weights, p1Weights);
  buildSide(1, actions2, p1Weights, p2Weights);
  return records;
}

function writeEndgameShardBinary(outFile, records, stats) {
  const numStates = records.length;
  const totalActions = records.reduce((acc, r) => acc + r.numActions, 0);

  const entities = new Float32Array(numStates * ENTITY_COUNT * ENTITY_FEATURE_DIM);
  const actions = new Float32Array(totalActions * ACTION_FEATURE_DIM);
  const offsets = new Int32Array(numStates + 1);
  const eqWeights = new Float32Array(totalActions);
  const brMask = new Uint8Array(totalActions);
  const actionEvs = new Float32Array(totalActions);
  const metaRows = [];

  offsets[0] = 0;
  let actionCursor = 0;
  for (let i = 0; i < numStates; i++) {
    const r = records[i];
    entities.set(r.entities, i * ENTITY_COUNT * ENTITY_FEATURE_DIM);
    actions.set(r.actions, actionCursor * ACTION_FEATURE_DIM);
    eqWeights.set(r.eqWeights, actionCursor);
    brMask.set(r.brMask, actionCursor);
    actionEvs.set(r.actionEvs, actionCursor);
    metaRows.push({
      matchupKey: r.matchupKey,
      shape: r.shape,
      sideIdx: r.sideIdx,
      numActions: r.numActions,
      evSpread: r.evSpread,
    });
    actionCursor += r.numActions;
    offsets[i + 1] = actionCursor;
  }

  fs.writeFileSync(`${outFile}.entities.f32`, toLittleEndianBuffer(entities));
  fs.writeFileSync(`${outFile}.actions.f32`, toLittleEndianBuffer(actions));
  fs.writeFileSync(`${outFile}.offsets.i32`, toLittleEndianBuffer(offsets));
  fs.writeFileSync(`${outFile}.eq_weights.f32`, toLittleEndianBuffer(eqWeights));
  fs.writeFileSync(`${outFile}.br_mask.u8`, toLittleEndianBuffer(brMask));
  fs.writeFileSync(`${outFile}.action_evs.f32`, toLittleEndianBuffer(actionEvs));
  fs.writeFileSync(`${outFile}.meta.json`, JSON.stringify({numStates, totalActions, rows: metaRows, stats}));
}

function readEndgameShardBinary(shardPrefix) {
  const meta = JSON.parse(fs.readFileSync(`${shardPrefix}.meta.json`, 'utf8'));
  const readF32 = p => {
    const buf = fs.readFileSync(p);
    return new Float32Array(buf.buffer, buf.byteOffset, buf.byteLength / 4);
  };
  const readI32 = p => {
    const buf = fs.readFileSync(p);
    return new Int32Array(buf.buffer, buf.byteOffset, buf.byteLength / 4);
  };
  const readU8 = p => new Uint8Array(fs.readFileSync(p));

  return {
    meta,
    entities: readF32(`${shardPrefix}.entities.f32`),
    actions: readF32(`${shardPrefix}.actions.f32`),
    offsets: readI32(`${shardPrefix}.offsets.i32`),
    eqWeights: readF32(`${shardPrefix}.eq_weights.f32`),
    brMask: readU8(`${shardPrefix}.br_mask.u8`),
    actionEvs: readF32(`${shardPrefix}.action_evs.f32`),
  };
}

async function runEndgameWorkerShard(opts) {
  const splitInfo = getSpeciesSplit({ruleset: 'regmd'});
  const shardSeed = (opts.seed + Math.imul(opts.workerShard + 1, 1000003)) >>> 0 || 1;
  const rng = new FastRng(shardSeed);
  const records = [];
  const stats = {
    shard: opts.workerShard,
    matchupsRun: 0,
    solveAttempts: 0,
    converged: 0,
    keptStates: 0,
    shapeCounts: {},
    bucketCounts: {'2v2': 0, '3v2': 0, small: 0},
  };

  let stopped = false;
  const needs = {
    '2v2': opts.quota2v2,
    '3v2': opts.quota3v2,
    small: opts.quotaSmall,
  };
  if (typeof process.on === 'function') {
    process.on('message', msg => {
      if (!msg || typeof msg !== 'object') return;
      if (msg.type === 'stop') {
        stopped = true;
      } else if (msg.type === 'needs' && msg.remaining) {
        needs['2v2'] = Math.max(0, Number(msg.remaining['2v2'] ?? 0));
        needs['3v2'] = Math.max(0, Number(msg.remaining['3v2'] ?? 0));
        needs.small = Math.max(0, Number(msg.remaining.small ?? 0));
      }
    });
  }

  const anyNeeded = () => !stopped && (needs['2v2'] > 0 || needs['3v2'] > 0 || needs.small > 0);
  const totalQuota = Math.max(1, opts.quota2v2 + opts.quota3v2 + opts.quotaSmall);
  const maxMatchups = Math.max(2500, totalQuota * 40);
  const deadlineMs = performance.now() + opts.workerDeadlineMs;

  while (anyNeeded() && stats.matchupsRun < maxMatchups && performance.now() < deadlineMs) {
    // Yield to event loop once per matchup so IPC needs/stop updates from coordinator arrive promptly
    await new Promise(resolve => setImmediate(resolve));
    if (!anyNeeded() || performance.now() >= deadlineMs) break;

    const matchupIdx = stats.matchupsRun++;
    const matchupSeed = ((shardSeed ^ Math.imul(matchupIdx + 1, 0x9e3779b9)) >>> 0) || 1;
    const matchup = generateSyntheticMatchup({
      split: 'train',
      seed: matchupSeed,
      ruleset: 'regmd',
    });
    assertTrainOnlyMatchup(matchup, splitInfo);

    const adapter = createEngineBoundedAdapter(matchup.battle);
    if (!adapter) continue;
    const matchupKey = `s${opts.workerShard}-m${matchupIdx}-${matchupSeed}`;

    let cur = cloneState(matchup.initialState);
    const triedBuckets = new Set();

    for (let turn = 1; turn <= 14 && anyNeeded() && performance.now() < deadlineMs; turn++) {
      let guard = 0;
      while (cur.phase.kind === 'switch' && guard++ < 12) {
        const sw0 = legalSideActions(matchup.ctx, cur, 0);
        const sw1 = legalSideActions(matchup.ctx, cur, 1);
        const a0 = sw0.length > 0 ? rng.pick(sw0) : [{kind: 'pass', slot: 0}, {kind: 'pass', slot: 1}];
        const a1 = sw1.length > 0 ? rng.pick(sw1) : [{kind: 'pass', slot: 0}, {kind: 'pass', slot: 1}];
        cur = stepBattle(matchup.ctx, cur, a0, a1, {
          mode: 'compute',
          hpOutputMode: 'discrete',
          rng: () => rng.next(),
        }).outcomes[0].state;
      }
      if (cur.phase.kind !== 'turn') break;

      const alive0 = countAlive(cur, 0);
      const alive1 = countAlive(cur, 1);
      const shape = `${alive0}v${alive1}`;
      const bucket = ENDGAME_BUCKETS[shape];

      const legal0 = legalSideActions(matchup.ctx, cur, 0);
      const legal1 = legalSideActions(matchup.ctx, cur, 1);
      if (legal0.length === 0 || legal1.length === 0) break;

      if (
        bucket &&
        needs[bucket] > 0 &&
        !triedBuckets.has(bucket) &&
        (legal0.length >= opts.minActions || legal1.length >= opts.minActions)
      ) {
        const prod = legal0.length * legal1.length;
        const maxProd =
          bucket === '2v2' ? opts.maxProd2v2 : bucket === '3v2' ? opts.maxProd3v2 : Infinity;

        if (prod <= maxProd) {
          triedBuckets.add(bucket);
          const maxMs =
            bucket === '2v2'
              ? opts.solverMaxMs2v2
              : bucket === '3v2'
                ? opts.solverMaxMs3v2
                : opts.solverMaxMsSmall;

          stats.solveAttempts++;
          const solver = new BoundedSolver({
            adapter,
            tolerance: opts.solverTol,
            maxSearchMs: maxMs,
          });
          const res = solver.solve(cur);
          if (res.converged) {
            stats.converged++;
            const recs = extractSideSolveRecords(res, solver, matchup.ctx, cur, matchupKey, shape, opts);
            if (recs.length > 0) {
              for (const r of recs) {
                records.push(r);
                stats.keptStates++;
                stats.shapeCounts[r.shape] = (stats.shapeCounts[r.shape] ?? 0) + 1;
                stats.bucketCounts[bucket] = (stats.bucketCounts[bucket] ?? 0) + 1;
              }
              needs[bucket] = Math.max(0, needs[bucket] - recs.length);
              if (typeof process.send === 'function') {
                process.send({type: 'collected', bucket, count: recs.length});
              }
              await new Promise(resolve => setImmediate(resolve));
              if (!anyNeeded()) break;
            }
          }
        }
      }

      const act0 = pickRolloutSideAction(matchup.ctx, cur, 0, legal0, rng);
      const act1 = pickRolloutSideAction(matchup.ctx, cur, 1, legal1, rng);
      cur = stepBattle(matchup.ctx, cur, act0, act1, {
        mode: 'compute',
        hpOutputMode: 'discrete',
        rng: () => rng.next(),
      }).outcomes[0].state;
    }
  }

  writeEndgameShardBinary(opts.workerOut, records, stats);
  if (typeof process.disconnect === 'function' && process.connected) {
    process.disconnect();
  }
}

function writeEndgameSplitDataset(splitName, selectedRows, shards, outDir) {
  const absOut = path.resolve(outDir);
  fs.mkdirSync(absOut, {recursive: true});

  const numStates = selectedRows.length;
  const totalActions = selectedRows.reduce((acc, r) => acc + r.numActions, 0);

  const entities = new Float32Array(numStates * ENTITY_COUNT * ENTITY_FEATURE_DIM);
  const actions = new Float32Array(totalActions * ACTION_FEATURE_DIM);
  const offsets = new Int32Array(numStates + 1);
  const eqWeights = new Float32Array(totalActions);
  const brMask = new Uint8Array(totalActions);
  const actionEvs = new Float32Array(totalActions);

  const shapeCounts = {};
  const bucketCounts = {'2v2': 0, '3v2_2v3': 0, small: 0};
  let actionCursor = 0;
  offsets[0] = 0;

  for (let i = 0; i < numStates; i++) {
    const ref = selectedRows[i];
    const sh = shards[ref.shardIdx];
    const sIdx = ref.localIdx;
    const start = sh.offsets[sIdx];
    const end = sh.offsets[sIdx + 1];
    const nActs = end - start;
    if (nActs !== ref.numActions) {
      throw new Error(`Offset length mismatch for ${ref.matchupKey}`);
    }

    const entStart = sIdx * ENTITY_COUNT * ENTITY_FEATURE_DIM;
    entities.set(
      sh.entities.subarray(entStart, entStart + ENTITY_COUNT * ENTITY_FEATURE_DIM),
      i * ENTITY_COUNT * ENTITY_FEATURE_DIM
    );
    actions.set(
      sh.actions.subarray(start * ACTION_FEATURE_DIM, end * ACTION_FEATURE_DIM),
      actionCursor * ACTION_FEATURE_DIM
    );

    const eqSlice = sh.eqWeights.subarray(start, end);
    let eqSum = 0;
    for (let k = 0; k < nActs; k++) eqSum += eqSlice[k];
    if (Math.abs(eqSum - 1) > 1e-4) {
      throw new Error(`eq_weights sum=${eqSum} != 1 at ${ref.matchupKey}`);
    }
    eqWeights.set(eqSlice, actionCursor);
    brMask.set(sh.brMask.subarray(start, end), actionCursor);

    const evSlice = sh.actionEvs.subarray(start, end);
    for (let k = 0; k < nActs; k++) {
      if (!Number.isFinite(evSlice[k]) || evSlice[k] < -1.0001 || evSlice[k] > 1.0001) {
        throw new Error(`action_ev out of range (${evSlice[k]}) at ${ref.matchupKey}`);
      }
    }
    actionEvs.set(evSlice, actionCursor);

    shapeCounts[ref.shape] = (shapeCounts[ref.shape] ?? 0) + 1;
    const b = ENDGAME_BUCKETS[ref.shape];
    if (b === '2v2') bucketCounts['2v2']++;
    else if (b === '3v2') bucketCounts['3v2_2v3']++;
    else if (b === 'small') bucketCounts.small++;

    actionCursor += nActs;
    offsets[i + 1] = actionCursor;
  }

  assertAllFinite(entities, `${splitName}/entities`);
  assertAllFinite(actions, `${splitName}/actions`);
  assertAllFinite(eqWeights, `${splitName}/eq_weights`);
  assertAllFinite(actionEvs, `${splitName}/action_evs`);

  fs.writeFileSync(path.join(absOut, 'entities.f32'), toLittleEndianBuffer(entities));
  fs.writeFileSync(path.join(absOut, 'actions.f32'), toLittleEndianBuffer(actions));
  fs.writeFileSync(path.join(absOut, 'offsets.i32'), toLittleEndianBuffer(offsets));
  fs.writeFileSync(path.join(absOut, 'eq_weights.f32'), toLittleEndianBuffer(eqWeights));
  fs.writeFileSync(path.join(absOut, 'br_mask.u8'), toLittleEndianBuffer(brMask));
  fs.writeFileSync(path.join(absOut, 'action_evs.f32'), toLittleEndianBuffer(actionEvs));

  const meta = {
    schemaVersion: FEATURE_SCHEMA_VERSION,
    split: splitName,
    entityCount: ENTITY_COUNT,
    entityDim: ENTITY_FEATURE_DIM,
    actionDim: ACTION_FEATURE_DIM,
    numStates,
    totalActions,
    zeroHoldoutLeakage: true,
    shapeCounts,
    bucketCounts,
  };
  fs.writeFileSync(path.join(absOut, 'meta.json'), `${JSON.stringify(meta, null, 2)}\n`, 'utf8');
  return meta;
}

async function runEndgamesMode(opts) {
  const t0 = performance.now();
  const numWorkers = Math.max(1, Math.min(opts.workers, Math.max(1, opts.targetEndgames)));
  const shardDir = path.resolve(opts.outDir, '.shards');
  fs.rmSync(shardDir, {recursive: true, force: true});
  fs.mkdirSync(shardDir, {recursive: true});

  console.log(
    `[endgames] Collecting shape-stratified converged non-degenerate side-states across ${numWorkers} workers ` +
      `(quotas: 2v2=${opts.quota2v2}@${opts.solverMaxMs2v2}ms, 3v2/2v3=${opts.quota3v2}@${opts.solverMaxMs3v2}ms, ` +
      `small=${opts.quotaSmall}@${opts.solverMaxMsSmall}ms, total=${opts.targetEndgames}, tol=${opts.solverTol}, ` +
      `evSpread>${opts.minEvSpread}, minActions>=${opts.minActions})...`
  );

  const globalRemaining = {
    '2v2': opts.quota2v2,
    '3v2': opts.quota3v2,
    small: opts.quotaSmall,
  };
  const liveChildren = new Set();
  const shardPrefixes = [];

  const broadcastNeeds = () => {
    const doneAll = globalRemaining['2v2'] <= 0 && globalRemaining['3v2'] <= 0 && globalRemaining.small <= 0;
    const msg = doneAll ? {type: 'stop'} : {type: 'needs', remaining: {...globalRemaining}};
    for (const ch of liveChildren) {
      if (ch.connected) {
        try {
          ch.send(msg);
        } catch {
          // Ignore channel closed concurrently
        }
      }
    }
  };

  await Promise.all(
    Array.from({length: numWorkers}, (_, w) => {
      const shardPrefix = path.join(shardDir, `shard-${w}`);
      shardPrefixes.push(shardPrefix);
      return new Promise((resolve, reject) => {
        const child = fork(
          __filename,
          [
            '--mode',
            'endgames-worker',
            '--worker-shard',
            String(w),
            '--worker-out',
            shardPrefix,
            '--quota-2v2',
            String(opts.quota2v2),
            '--quota-3v2',
            String(opts.quota3v2),
            '--quota-small',
            String(opts.quotaSmall),
            '--solver-max-ms-2v2',
            String(opts.solverMaxMs2v2),
            '--solver-max-ms-3v2',
            String(opts.solverMaxMs3v2),
            '--solver-max-ms-small',
            String(opts.solverMaxMsSmall),
            '--max-prod-2v2',
            String(opts.maxProd2v2),
            '--max-prod-3v2',
            String(opts.maxProd3v2),
            '--worker-deadline-ms',
            String(opts.workerDeadlineMs),
            '--solver-tol',
            String(opts.solverTol),
            '--br-tol',
            String(opts.brTol),
            '--min-ev-spread',
            String(opts.minEvSpread),
            '--min-actions',
            String(opts.minActions),
            '--seed',
            String(opts.seed),
          ],
          {stdio: ['ignore', 'inherit', 'inherit', 'ipc']}
        );
        liveChildren.add(child);
        child.on('message', msg => {
          if (!msg || typeof msg !== 'object' || msg.type !== 'collected') return;
          const b = msg.bucket;
          const c = Number(msg.count ?? 0);
          if (b in globalRemaining && c > 0) {
            globalRemaining[b] = Math.max(0, globalRemaining[b] - c);
            broadcastNeeds();
          }
        });
        child.on('exit', code => {
          liveChildren.delete(child);
          if (code === 0) resolve();
          else reject(new Error(`Endgame worker ${w} exited with code ${code}`));
        });
        child.on('error', err => {
          liveChildren.delete(child);
          reject(err);
        });
      });
    })
  );

  const shards = shardPrefixes.map(readEndgameShardBinary);
  const allRows = [];
  const totalStats = {matchupsRun: 0, solveAttempts: 0, converged: 0, keptStates: 0};

  for (let shardIdx = 0; shardIdx < shards.length; shardIdx++) {
    const sh = shards[shardIdx];
    totalStats.matchupsRun += sh.meta.stats.matchupsRun;
    totalStats.solveAttempts += sh.meta.stats.solveAttempts;
    totalStats.converged += sh.meta.stats.converged;
    totalStats.keptStates += sh.meta.stats.keptStates;
    for (let localIdx = 0; localIdx < sh.meta.rows.length; localIdx++) {
      allRows.push({shardIdx, localIdx, ...sh.meta.rows[localIdx]});
    }
  }

  if (allRows.length < 4) {
    throw new Error(`Too few converged non-degenerate endgame side-states collected: ${allRows.length}`);
  }

  // Group by matchupKey so side 0 and side 1 of the same matchup never split across train and val,
  // and stratify val split across primary buckets ('3v2', '2v2', 'small').
  const byMatchup = new Map();
  for (const row of allRows) {
    let arr = byMatchup.get(row.matchupKey);
    if (!arr) {
      arr = [];
      byMatchup.set(row.matchupKey, arr);
    }
    arr.push(row);
  }
  const bucketMatchups = {'3v2': [], '2v2': [], small: []};
  for (const [mk, rows] of byMatchup.entries()) {
    const buckets = new Set(rows.map(r => ENDGAME_BUCKETS[r.shape] ?? 'small'));
    const primary = buckets.has('3v2') ? '3v2' : buckets.has('2v2') ? '2v2' : 'small';
    bucketMatchups[primary].push(mk);
  }
  const valMatchups = new Set();
  for (const keys of Object.values(bucketMatchups)) {
    if (keys.length < 2) continue;
    keys.sort((a, b) => deterministicScore(opts.seed, a).localeCompare(deterministicScore(opts.seed, b)));
    const valCnt = Math.max(1, Math.round(keys.length * opts.valFraction));
    for (const mk of keys.slice(0, valCnt)) valMatchups.add(mk);
  }
  if (valMatchups.size === 0 && byMatchup.size >= 2) {
    const allKeys = [...byMatchup.keys()].sort((a, b) =>
      deterministicScore(opts.seed, a).localeCompare(deterministicScore(opts.seed, b))
    );
    valMatchups.add(allKeys[0]);
  }

  const orderedMatchupKeys = [...byMatchup.keys()].sort((a, b) =>
    deterministicScore(opts.seed, a).localeCompare(deterministicScore(opts.seed, b))
  );
  const trainRows = [];
  const valRows = [];
  for (const mk of orderedMatchupKeys) {
    const targetArr = valMatchups.has(mk) ? valRows : trainRows;
    targetArr.push(...byMatchup.get(mk));
  }

  const trainMeta = writeEndgameSplitDataset(
    'endgames-train',
    trainRows,
    shards,
    path.join(opts.outDir, 'endgames-train')
  );
  const valMeta = writeEndgameSplitDataset(
    'endgames-val',
    valRows,
    shards,
    path.join(opts.outDir, 'endgames-val')
  );

  fs.rmSync(shardDir, {recursive: true, force: true});

  const elapsedSec = ((performance.now() - t0) / 1000).toFixed(2);
  console.log(
    `[endgames] Collected ${allRows.length} non-degenerate side-states from ${totalStats.converged}/${totalStats.solveAttempts} ` +
      `converged solves (${totalStats.matchupsRun} matchups) in ${elapsedSec}s.`
  );
  console.log(
    `[endgames] Exported endgames-train (${trainMeta.numStates} states, ${trainMeta.totalActions} actions, shapes=${JSON.stringify(trainMeta.shapeCounts)}) ` +
      `& endgames-val (${valMeta.numStates} states, ${valMeta.totalActions} actions, shapes=${JSON.stringify(valMeta.shapeCounts)}), zeroHoldoutLeakage=true.`
  );

  return {trainMeta, valMeta, totalStats, elapsedSec: Number(elapsedSec)};
}

function usage() {
  return [
    'Usage: node scripts/collect-step2-data.mjs --mode replays|endgames|all [options]',
    '',
    'Options:',
    '  --mode replays|endgames|all   Collection mode (default: all)',
    '  --reuse-cached-replays        Reuse cached replays with 0 network requests (default: true if >=200 cached JSONs)',
    '  --no-reuse-cached-replays     Disable auto-reusing cached replays',
    '  --target-replays N            Target public Bo3 OTS replays (default: 240)',
    '  --min-rating N                Minimum replay rating (default: 1450)',
    '  --min-turns N                 Minimum replay turns (default: 5)',
    '  --fetch-only                  Only fetch & cache replays (Mode A)',
    '  --skip-fetch                  Only process cached replays (Mode A)',
    '  --refresh-replays             Clear and re-fetch cached replays',
    '  --quota-2v2 N                 Target converged 2v2 side-states (default: 144)',
    '  --quota-3v2 N                 Target converged 3v2/2v3 side-states (default: 72)',
    '  --quota-small N               Target converged 1v2/2v1/1v3/3v1 side-states (default: 250)',
    '  --target-endgames N           Total endgame target scaling the 3 bucket quotas proportionally',
    '  --solver-max-ms-2v2 N         BoundedSolver maxSearchMs for 2v2 (default: 2000)',
    '  --solver-max-ms-3v2 N         BoundedSolver maxSearchMs for 3v2/2v3 (default: 2000)',
    '  --solver-max-ms N             BoundedSolver maxSearchMs for 1v2/2v1/1v3/3v1 (default: 1200)',
    '  --solver-tol F                BoundedSolver tolerance (default: 0.05)',
    '  --workers N                   Parallel child workers for endgames (default: min(cpus,10))',
    '  --out-dir <dir>               Output directory (default: .pruning-cache/step2-data-v3; alias: --out)',
    '  --seed S                      Deterministic split/sampling seed (default: 202602)',
  ].join('\n');
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    console.log(usage());
    return;
  }
  if (opts.mode === 'endgames-worker') {
    await runEndgameWorkerShard(opts);
    return;
  }

  const tAll = performance.now();
  if (opts.mode === 'replays' || opts.mode === 'all') {
    await runReplaysMode(opts);
  }
  if ((opts.mode === 'endgames' || opts.mode === 'all') && !opts.fetchOnly) {
    await runEndgamesMode(opts);
  }
  const totalSec = ((performance.now() - tAll) / 1000).toFixed(2);
  console.log(`[collect-step2-data] Done in ${totalSec}s.`);
}

const isEntrypoint =
  typeof process.argv[1] === 'string' &&
  fs.realpathSync(process.argv[1]) === fs.realpathSync(__filename);

if (isEntrypoint) {
  await main();
}
