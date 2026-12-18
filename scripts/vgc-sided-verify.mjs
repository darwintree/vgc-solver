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

export function reprice({input, witnesses, sides, weightScale, root}, dir) {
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
  const lower = floors[0], upper = difference(1, floors[1], true);
  assert.ok(unit(root.lower) && unit(root.upper));
  assert.equal(root.lower, witnesses[0].guarantee);
  assert.equal(root.upper, difference(1, witnesses[1].guarantee, true));
  assert.ok(0 <= root.lower && root.lower <= lower && lower <= upper &&
    upper <= root.upper && root.upper <= 1);
  assert.ok(Number.isFinite(root.width) && root.width >= difference(root.upper, root.lower, true));
  assert.equal(root.widthPp, root.width * 100);
  assert.equal(root.under10pp, root.width < 0.1);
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
