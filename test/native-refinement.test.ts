import {test} from 'node:test';
import assert from 'node:assert/strict';
import {analyzeBoundedResult} from '../src/analysis/decision-analysis';
import {suckerPunchGame, trivialPriorityKO} from '../src/cases';
import {loadNativeCore, refineNativeBattle} from '../src/native';

const core = loadNativeCore() as ReturnType<typeof loadNativeCore> & {liveSessionCount(): number};
const skip = !core;
const limits = {maxSearchMs: 2000, maxBytes: 8 * 1024 ** 2, tolerance: 1e-7, threads: 1};

test('targeted passes preserve the full mixed game and improve the capped certificate', {skip}, () => {
  const {battle} = suckerPunchGame();
  const count = core.liveSessionCount();
  const result = refineNativeBattle(battle, {...limits, maxNodes: 64, maxPasses: 5});
  const first = result.passes[0];
  assert.equal(first.stopReason, 'max_nodes');
  assert.ok(result.passes.length > 1 && result.passes.length <= 5);
  const value = 0.601097268633219;
  let lo = -1, hi = 1;
  const seen = new Set<string>();
  for (const pass of result.passes) {
    const key = JSON.stringify(pass.focus);
    assert.ok(!seen.has(key));
    seen.add(key);
    assert.ok(lo <= pass.lowerBound && pass.lowerBound <= value);
    assert.ok(value <= pass.upperBound && pass.upperBound <= hi);
    lo = pass.lowerBound;
    hi = pass.upperBound;
  }
  assert.ok(hi - lo < first.upperBound - first.lowerBound);
  assert.equal(result.lowerBound, lo);
  assert.equal(result.upperBound, hi);
  assert.ok(!result.exact && !result.converged);
  assert.ok(result.value - result.valueErrorBound <= lo && result.value + result.valueErrorBound >= hi);
  const analysis = analyzeBoundedResult(result);
  assert.deepEqual(analysis.anomalies, []);
  assert.ok(analysis.witnesses.p1.valid && analysis.witnesses.p2.valid);
  assert.equal(core.liveSessionCount(), count);
});

test('a resolved root needs one pass and no additional graph', {skip}, () => {
  const result = refineNativeBattle(trivialPriorityKO().battle, limits);
  assert.equal(result.passes.length, 1);
  assert.equal(result.lowerBound, 1);
  assert.equal(result.upperBound, 1);
  assert.ok(result.exact && result.converged);
  assert.equal(result.stopReason, null);
});

test('invalid limits fail without leaking a native graph', {skip}, () => {
  const count = core.liveSessionCount();
  const {battle} = suckerPunchGame();
  for (const arg of [{maxSearchMs: 0}, {maxBytes: -1}, {maxPasses: 0}, {maxNodes: -1}]) {
    assert.throws(() => refineNativeBattle(battle, {...limits, ...arg}), RangeError);
    assert.equal(core.liveSessionCount(), count);
  }
});
