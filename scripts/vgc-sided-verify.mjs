// Reprice a native "both" report against the ABI and every root reply.
// This checks the witnesses given the recursive score matrices. Recomputing
// the recursive proofs themselves requires running the solver.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {difference, verifyWeights} from '../dist/src/analysis/certificate-math.js';
import {decodeSideActionList} from '../dist/src/native/codec.js';

const unit = x => Number.isFinite(x) && x >= 0 && x <= 1;

// Paired searches run the two sides concurrently. Direct proof helpers
// are in addition to the caller. Sampling pools include the caller.
export function pairedThreads(sides, workers) {
  assert.equal(sides.length, 2);
  return sides.reduce((sum, {stats}) => {
    const parallel = workers === 4 && stats.direct;
    const pool = stats.directPool ?? Number(parallel);
    assert(Number.isSafeInteger(pool) && pool >= 0 && pool <= 16, 'Invalid direct pool');
    if (stats.approximate) {
      assert(stats.direct && pool > 0, 'Missing sampling workers');
      return sum + pool;
    }
    assert.equal(pool > 0, parallel, 'Unexpected proof helpers');
    return sum + 1 + pool;
  }, 0);
}

export function reprice({input, witnesses, sides, weightScale, root, approxRoot}, dir) {
  const ctx = readFileSync(join(dir, 'ctx.bin')), state = readFileSync(join(dir, 'state.bin'));
  assert.deepEqual(input.context, [...ctx]);
  assert.deepEqual(input.state, [...state]);
  const addon = createRequire(import.meta.url)(resolve('dist/native/vgc_core.node'));
  const bytes = [0, 1].map(i => addon.legalActionsNative(ctx, state, i));
  const counts = bytes.map(b => decodeSideActionList(b).length);
  assert.equal(weightScale, 2 ** 32);
  assert.equal(sides.length, 2);
  assert.equal(witnesses.length, 2);
  const floors = [0, 1].map(i => {
    const {rows, side, scores, actionBytes} = sides[i];
    assert.equal(i, side);
    assert.deepEqual(actionBytes, bytes.map(b => [...b]));
    const {weightUnits, replyScores, guarantee} = witnesses[i];
    const n = counts[1 - i];
    assert.equal(rows.length, scores.length);
    assert.equal(new Set(rows).size, rows.length);
    assert.ok(rows.every(j => Number.isInteger(j) && j >= 0 && j < counts[i]));
    assert.ok(scores.every(row => row.length === n && row.every(unit)));
    assert.equal(n, replyScores.length);
    assert.ok(replyScores.every(unit));
    assert.ok(weightUnits.every(Number.isSafeInteger));
    const mix = verifyWeights(weightUnits.map(w => w / weightScale), rows.length);
    assert.ok(mix && !mix.normalized);
    const pure = weightUnits.indexOf(weightScale);
    const replies = replyScores.map((v, j) => {
      const expected = pure >= 0 ? scores[pure][j] : Number(weightUnits.reduce(
        (s, w, k) => s + BigInt(w) * BigInt(Math.floor(scores[k][j] * weightScale)), 0n,
      ) >> 32n) / weightScale;
      assert.equal(v, expected, `Inconsistent reply ${j} on side ${i}`);
      const checked = mix.expectation(scores.map(r => r[j]), false);
      assert.ok(v <= checked, `Overstated reply ${j} on side ${i}`);
      return checked;
    });
    assert.equal(guarantee, Math.min(...replyScores));
    return Math.min(...replies);
  });
  for (const [r, i] of sides[0].rows.entries()) {
    for (const [c, j] of sides[1].rows.entries()) {
      assert.ok(sides[0].scores[r][j] <= difference(1, sides[1].scores[c][i], false));
    }
  }
  assert.ok(unit(root.lower) && unit(root.upper));
  const exactUpper = difference(1, witnesses[1].guarantee, true);
  assert.equal(root.lower, witnesses[0].guarantee);
  assert.equal(root.upper, exactUpper);
  assert.equal(root.widthPp, root.width * 100);
  assert.equal(root.under10pp, root.width < 0.1);
  const approximate = sides.every(side => side.stats?.approximate === true);
  if (approximate) {
    const fields = ['approxEstimate', 'approxLower', 'approxUpper', 'approxWidth', 'approxEpsilon', 'approxDelta',
      'approxStatisticalRadius', 'approxBaseLower', 'approxBaseUpper'];
    for (const side of sides) {
      for (const field of fields) assert(Number.isFinite(side.stats[field]), `Invalid ${field}`);
      assert(Number.isSafeInteger(side.stats.approxSamples) && side.stats.approxSamples >= 0,
        'Invalid approximate sample count');
      assert(Number.isSafeInteger(side.stats.approxAttemptedSamples) &&
        side.stats.approxAttemptedSamples > 0 && side.stats.approxAttemptedSamples >= side.stats.approxSamples,
      'Invalid attempted sample count');
      assert.equal(side.stats.approximateContract, false,
        'Rollout-policy estimates cannot claim the full-game epsilon-delta contract');
      assert.equal(typeof side.stats.approxP1ResponseComplete, 'boolean');
      assert.equal(typeof side.stats.approxP2ResponseComplete, 'boolean');
      assert.equal(side.stats.approxContinuationSearch, false);
      assert.equal(side.stats.approxContinuationPhaseStride, 0);
      assert.equal(side.stats.approxContinuationMinWidth, 1);
      assert.equal(side.stats.approxContinuationMaxWidth, 1);
      for (const player of ['P1', 'P2']) {
        const lower = side.stats[`approx${player}ResponseLower`];
        const upper = side.stats[`approx${player}ResponseUpper`];
        const unexpanded = side.stats[`approx${player}ResponseUnexpandedContinuations`];
        assert(Number.isFinite(lower) && Number.isFinite(upper) && lower <= upper,
          `Invalid fail-closed ${player} response interval`);
        assert(Number.isSafeInteger(unexpanded) && unexpanded >= 0,
          `Invalid ${player} unexpanded continuation count`);
        if (!side.stats[`approx${player}ResponseComplete`]) {
          assert.equal(lower, 0, `Incomplete ${player} response lower bound must be zero`);
          assert.equal(upper, 1, `Incomplete ${player} response upper bound must be one`);
          assert(unexpanded > 0, `Incomplete ${player} response must name unresolved continuations`);
        }
      }
      assert.equal(side.stats.approxModelResidual, null,
        'Approximate reports must not use an unproved model residual');
      assert(Number.isSafeInteger(side.stats.approxObservedCells) && side.stats.approxObservedCells > 0,
        'Invalid observed-cell count');
      assert(Number.isSafeInteger(side.stats.approxCensored) && side.stats.approxCensored >= 0,
        'Invalid censored-trajectory count');
      assert.equal(side.stats.approxAttemptedSamples,
        side.stats.approxSamples + side.stats.approxCensored);
      assert.equal(side.stats.approxEstimate,
        (side.stats.approxBaseLower + side.stats.approxBaseUpper) * 0.5);
      assert.equal(side.stats.approxLower,
        Math.max(side.stats.approxBaseLower - side.stats.approxStatisticalRadius, 0));
      assert.equal(side.stats.approxUpper,
        Math.min(side.stats.approxBaseUpper + side.stats.approxStatisticalRadius, 1));
      const expectedWidth = difference(side.stats.approxUpper, side.stats.approxLower, true);
      assert(side.stats.approxWidth >= expectedWidth &&
        side.stats.approxWidth - expectedWidth <= Number.EPSILON * 4,
      'Approximate width must be the rounded statistical interval width');
    }
    const lower = Math.min(...sides.map(side => side.stats.approxLower));
    const upper = Math.max(...sides.map(side => side.stats.approxUpper));
    const width = difference(upper, lower, true);
    assert(approxRoot && unit(approxRoot.lower) && unit(approxRoot.upper));
    assert.equal(approxRoot.lower, lower);
    assert.equal(approxRoot.upper, upper);
    assert.equal(approxRoot.width, width);
    assert.equal(approxRoot.widthPp, width * 100);
    assert.equal(approxRoot.under10pp, width < 0.1);
    return {
      counts,
      lower,
      upper,
      width,
      approximate: true,
      exactRoot: {lower: root.lower, upper: root.upper, width: root.width},
    };
  }
  const lower = floors[0], upper = difference(1, floors[1], true);
  assert.ok(0 <= root.lower && root.lower <= lower && lower <= upper &&
    upper <= root.upper && root.upper <= 1);
  assert.ok(Number.isFinite(root.width) && root.width >= difference(root.upper, root.lower, true));
  return {counts, lower, upper, width: difference(upper, lower, true)};
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [dir, ...files] = process.argv.slice(2);
  if (!files.length) throw new Error('Usage: node scripts/vgc-sided-verify.mjs DIR REPORT...');
  for (const file of files) {
    const result = reprice(JSON.parse(readFileSync(file, 'utf8')), dir);
    console.log(JSON.stringify({file, ...result}));
  }
}
