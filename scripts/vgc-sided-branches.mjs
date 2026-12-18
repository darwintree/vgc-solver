// Inspect the current support and tight replies. Keep the full response
// matrices for every re-solve, even when only one pair has been refined.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {difference, verifyWeights} from '../dist/src/analysis/certificate-math.js';
import {encodeSideAction, stepBattleNative} from '../dist/src/native/index.js';
import {decodeSideActionList} from '../dist/src/native/codec.js';
import {certify, checkCells, rootOf} from './vgc-sided.mjs';

const hash = bytes => createHash('sha256').update(bytes).digest('hex');
const require = createRequire(import.meta.url);
const addonPath = require.resolve('../dist/native/vgc_core.node');

export function divide(ctx, state, input, sides) {
  // The same ABI bytes can acquire different semantics after a rule fix.
  // Bind re-expansion to the current addon and cross-run scores to one build.
  assert.equal(hash(readFileSync(addonPath)), input.addonSha256, 'Battle engine mismatch');
  assert.match(input.binarySha256, /^[a-f0-9]{64}$/);
  return analyzeMatrices(ctx, state, input, sides, other => {
    assert.equal(other.addonSha256, input.addonSha256, 'Battle engine mismatch');
    assert.equal(other.binarySha256, input.binarySha256, 'Solver build mismatch');
  });
}

// Arithmetic for trusted matrices. Historical replay pins the full archive
// by digest and checks its receipt identities. Use divide for live scores.
export function analyzeMatrices(ctx, state, input, sides, checkOrigin) {
  assert.equal(hash(ctx), input.contextSha256);
  assert.equal(hash(state), input.stateSha256);
  checkOrigin(input);
  const addon = require(addonPath);
  const actions = [0, 1].map(side => {
    const bytes = addon.legalActionsNative(ctx, state, side);
    assert.equal(hash(bytes), input.actionBytesSha256[side]);
    return decodeSideActionList(bytes).map((slots, index) => ({index, slots}));
  });
  function copyMatrices(source, preserveWeights = true) {
    assert.equal(source.length, 2);
    return source.map(({rows, scores, witness, side: label}, side) => {
      if (label !== undefined) assert.equal(label, side);
      assert.equal(new Set(rows).size, rows.length);
      assert.equal(rows.length, scores.length);
      assert(rows.every(i => Number.isInteger(i) && actions[side][i]));
      assert(scores.every(row => row.length === actions[1 - side].length &&
        row.every(v => Number.isFinite(v) && v >= 0 && v <= 1)));
      // The paired solver's dyadic weights and per-column truncation are
      // part of the witness. Retain them only for the original matrix.
      const proof = preserveWeights && witness?.weightUnits ? structuredClone(witness) : undefined;
      return {side, rows: rows.slice(), scores: scores.map(row => row.slice()), witness: proof};
    });
  }
  let matrices = copyMatrices(sides);

  // Accept only trusted certificates for the same game and legal order.
  // Alternative continuation proofs can be combined cell by cell (L5/L8).
  function merge({input: other, sides, sidedRoot}) {
    checkOrigin(other);
    for (const key of ['contextSha256', 'stateSha256', 'actionBytesSha256']) {
      assert.deepEqual(other[key], input[key], 'Different root or action order: ' + key);
    }
    const incoming = copyMatrices(sides);
    checkCells(incoming);
    assert.deepEqual(rootOf(incoming.map(m => certify(m, actions))), sidedRoot);
    const combined = copyMatrices(matrices, false);
    for (const {side, rows, scores} of combined) {
      const source = incoming[side];
      for (const [r, i] of source.rows.entries()) {
        const pos = rows.indexOf(i);
        if (pos < 0) {
          rows.push(i);
          scores.push(source.scores[r]);
        } else {
          scores[pos] = scores[pos].map((v, j) => Math.max(v, source.scores[r][j]));
        }
      }
    }
    checkCells(combined);
    matrices = combined;
  }

  function plan() {
    checkCells(matrices);
    const witnesses = matrices.map(m => certify(m, actions));
    const focus = witnesses.map(({side, support}) => {
      const other = witnesses[1 - side];
      const tight = other.replyScores.flatMap((v, i) => v <= other.guarantee + 1e-8 ? [i] : []);
      return [...new Set([...support.map(a => a.index), ...tight])];
    });
    return {root: rootOf(witnesses), witnesses, focus};
  }

  // Try the opposite endpoint separately for each floor. Changing one pair
  // can bring a different pure reply into play. Always re-mix against all
  // replies, including when the trial introduces a new proposing action.
  function priorities() {
    const start = performance.now();
    const {root, witnesses, focus: [rows, cols]} = plan();
    // With two uncovered replies, any single edit still leaves a zero
    // column. This avoids thousands of identical solves at a cold start.
    const blocked = matrices.map(({side, scores}) =>
      actions[1 - side].filter((_, j) => scores.every(row => row[j] === 0)).length >= 2);
    const pairs = [];
    for (const i of rows) for (const j of cols) {
      const current = matrices.map(({rows, scores}, side) =>
        scores[rows.indexOf(side ? j : i)]?.[side ? i : j] ?? 0);
      const gains = matrices.map((m, side) => {
        if (blocked[side]) return 0;
        const [own, reply] = side ? [j, i] : [i, j];
        const rows = m.rows.slice(), scores = m.scores.slice();
        let r = rows.indexOf(own);
        if (r < 0) {
          rows.push(own);
          r = scores.push(Array(actions[1 - side].length).fill(0)) - 1;
        }
        scores[r] = scores[r].slice();
        scores[r][reply] = difference(1, current[1 - side], true);
        const trial = certify({side, rows, scores}, actions);
        return Math.max(0, trial.guarantee - witnesses[side].guarantee) * 100;
      });
      // The two optimistic endpoint moves are mutually exclusive.
      pairs.push({i, j, lowerGainPp: gains[0], upperGainPp: gains[1], priority: Math.max(...gains)});
    }
    pairs.sort((a, b) => b.priority - a.priority);
    return {root, pairs, rankingMs: performance.now() - start};
  }

  function expand(i, j) {
    assert(Number.isInteger(i) && actions[0][i] && Number.isInteger(j) && actions[1][j]);
    const step = stepBattleNative(ctx, state, encodeSideAction(actions[0][i].slots),
      encodeSideAction(actions[1][j].slots));
    // A complete native distribution can be evaluated with exact relative
    // binary64 weights. Refuse truncation rather than normalizing a subset.
    assert.equal(step.remainingMass, 0);
    const events = step.outcomes.map(({prob, stateBuf, terminal}) => terminal === null
      ? {prob, stateBuf, key: hash(stateBuf)}
      : {prob, terminal: (1 + terminal) / 2});
    const weights = verifyWeights(events.map(e => e.prob), events.length);
    assert(weights);
    return {i, j, events, weights};
  }

  // Receipts must be trusted solver outputs. Check their identities and
  // intersect repeat runs. Every unmeasured successor still costs [0,1].
  function refine(i, j, receipts) {
    const {events, weights} = expand(i, j);
    const bounds = new Map(events.filter(e => e.key).map(e => [e.key, [0, 1]]));
    for (const {input: child, root: {lower, upper}} of receipts) {
      checkOrigin(child);
      assert.equal(child.contextSha256, input.contextSha256);
      assert(bounds.has(child.stateSha256), 'Unrelated successor');
      assert(Number.isFinite(lower) && Number.isFinite(upper) && lower >= 0 && lower <= upper && upper <= 1);
      const pair = bounds.get(child.stateSha256);
      pair[0] = Math.max(pair[0], lower);
      pair[1] = Math.min(pair[1], upper);
      assert(pair[0] <= pair[1], 'Conflicting successor bounds');
    }
    const intervals = events.map(e => e.key ? bounds.get(e.key) : [e.terminal, e.terminal]);
    const lower = weights.expectation(intervals.map(x => x[0]), false);
    const upper = weights.expectation(intervals.map(x => x[1]), true);
    for (const {side, rows, scores} of matrices) {
      const [own, reply] = side === 0 ? [i, j] : [j, i];
      let r = rows.indexOf(own);
      if (r < 0) {
        rows.push(own);
        r = scores.push(Array(actions[1 - side].length).fill(0)) - 1;
      }
      scores[r][reply] = Math.max(scores[r][reply], side ? difference(1, upper, false) : lower);
    }
    checkCells(matrices);
    return {lower, upper};
  }
  return {plan, expand, refine, priorities, merge};
}

// Export a queue for one cell, or the union of both supports and tight
// replies. The same successor may contribute to several different cells.
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [dir, report, out, row, col] = process.argv.slice(2);
  const ranked = row === '--top';
  if (!out || process.argv.length > 7 || (row === undefined) !== (col === undefined) ||
      (ranked && (!Number.isSafeInteger(Number(col)) || Number(col) <= 0))) {
    throw new Error('Usage: node scripts/vgc-sided-branches.mjs PREPARED REPORT OUT_DIR [ROW COL | --top N]');
  }
  const {input, sides, sidedRoot} = JSON.parse(readFileSync(report));
  const ctx = readFileSync(join(dir, 'ctx.bin'));
  const {plan, expand, priorities} = divide(ctx, readFileSync(join(dir, 'state.bin')), input, sides);
  const {root, focus} = plan();
  assert.deepEqual(root, sidedRoot);
  const ranking = ranked ? priorities() : undefined;
  const [rows, cols] = focus;
  const queue = ranked ? ranking.pairs.slice(0, Number(col)) : row === undefined
    ? rows.flatMap(i => cols.map(j => ({i, j}))) : [{i: Number(row), j: Number(col)}];
  const cells = [], seen = new Set();
  mkdirSync(out, {recursive: true});
  for (const {i, j} of queue) {
    const {events} = expand(i, j);
    for (const {stateBuf, key} of events) {
      if (!key || seen.has(key)) continue;
      seen.add(key);
      const path = join(out, key);
      mkdirSync(path, {recursive: true});
      writeFileSync(join(path, 'ctx.bin'), ctx);
      writeFileSync(join(path, 'state.bin'), stateBuf);
      writeFileSync(join(path, 'manifest.json'), JSON.stringify({
        contextSha256: input.contextSha256, stateSha256: key,
      }));
    }
    cells.push({i, j, outcomes: events.map(({prob, key, terminal}) => ({prob, key, terminal}))});
  }
  const summary = {root, focus, states: seen.size, ranking};
  writeFileSync(join(out, 'cells.json'), JSON.stringify({...summary, cells}));
  console.log(JSON.stringify(summary));
}
