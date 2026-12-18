// Optional postprocessing of a paired certificate. This never enters the
// search. The selected side is the column player of the opposing proof.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
import {difference, probabilityCap, verifyWeights} from '../dist/src/analysis/certificate-math.js';
import {solveZeroSumMatrix} from '../dist/src/matrix-game.js';
import {reprice} from './vgc-sided-verify.mjs';

// A single opposing strategy must cover every response inside AND outside
// the set. If their respective ceilings are a, b and the selected side can
// guarantee g, then g <= p*a + (1-p)*b. Bound 1-p, rounding outwards.
function minimum(scores, columns, member, guarantee) {
  if (member.every(Boolean)) return {bound: 1};
  let best = {bound: 0};
  let left = 0, right = 1;
  for (let i = 0; i <= 16; i++) {
    // Only a proposal. Adding a bonus to the selected columns exposes
    // opposing strategies strong against alternatives to this set.
    const bonus = i === 0 ? right : (left + right) / 2;
    const proposal = scores.map(row => row.map((v, j) => member[j] ? v + bonus : v));
    const {p1, p2, value} = solveZeroSumMatrix(proposal);
    const mix = verifyWeights(p1, scores.length);
    assert.ok(mix, 'Invalid opposing mixture');
    let inside = 0, outside = 0;
    for (const [j, col] of columns.entries()) {
      const ceiling = difference(1, mix.expectation(col, false), true);
      if (member[j]) inside = Math.max(inside, ceiling);
      else outside = Math.max(outside, ceiling);
    }
    assert.ok(Math.max(inside, outside) >= guarantee, 'Conflicting guarantees');
    const bound = difference(1, probabilityCap(guarantee, inside, outside), false);
    if (bound > best.bound) best = {bound, inside, outside, weights: p1};
    // The dual mass is a supergradient of the concave game value in the
    // bonus. Use its tangent intercept to refine the proposal only.
    const mass = p2.reduce((sum, p, j) => sum + (member[j] ? p : 0), 0);
    if (value - bonus * mass > 1 - guarantee) right = bonus;
    else left = bonus;
    if (left === right || best.bound === 1) break;
  }
  return best;
}

// Opposing scores are lower bounds, with missing proofs represented by 0.
// The caller supplies a certified lower bound in the selected side's units.
export function groupInterval(scores, guarantee, ids) {
  const unit = v => Number.isFinite(v) && v >= 0 && v <= 1;
  const n = scores[0]?.length;
  assert.ok(n && scores.every(row => row.length === n && row.every(unit)) && unit(guarantee));
  assert.ok(ids.length && ids.every(j => Number.isSafeInteger(j) && j >= 0 && j < n));
  const group = new Set(ids);
  const columns = Array.from({length: n}, (_, j) => scores.map(row => row[j]));
  const member = columns.map((_, j) => group.has(j));
  const included = minimum(scores, columns, member, guarantee);
  const excluded = group.size === n ? {bound: 0} : minimum(scores, columns, member.map(v => !v), guarantee);
  const lower = included.bound, upper = difference(1, excluded.bound, true);
  assert.ok(lower <= upper);
  return {lower, upper, included, excluded};
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [dir, file, which, ...numbers] = process.argv.slice(2);
  if (!['0', '1'].includes(which) || !numbers.length || numbers.some(s => !/^\d+$/.test(s))) {
    throw new Error('Usage: node scripts/vgc-sided-groups.mjs DIR PAIRED_REPORT 0|1 ACTION_ID...');
  }
  const report = JSON.parse(readFileSync(file, 'utf8'));
  reprice(report, dir);
  const side = Number(which), actions = [...new Set(numbers.map(Number))];
  const {rows, scores} = report.sides[1 - side];
  const guarantee = report.witnesses[side].guarantee;
  const result = groupInterval(scores, guarantee, actions);
  console.log(JSON.stringify({side, actions, guarantee, opposingRows: rows, ...result}));
}
