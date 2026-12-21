import assert from 'node:assert/strict';
import {test} from 'node:test';
import {pairedThreads} from '../vgc-sided-verify.mjs';

const pair = stats => [{stats}, {stats}];

test('direct proofs count one coordinator plus their own helpers on both sides', () => {
  assert.equal(pairedThreads(pair({direct: true, directPool: 0}), 2), 2);
  assert.equal(pairedThreads(pair({direct: true, directPool: 1}), 4), 4);
  assert.equal(pairedThreads(pair({direct: true, directPool: 7}), 4), 16);
  assert.equal(pairedThreads(pair({direct: false, directPool: 0}), 4), 2);
  assert.throws(() => pairedThreads(pair({direct: true, directPool: 1}), 2));
});

test('rollout pools count the caller among sampling workers', () => {
  assert.equal(pairedThreads(pair({direct: true, approximate: true, directPool: 10}), 4), 20);
  assert.throws(() => pairedThreads(pair({direct: true, approximate: true, directPool: 0}), 4));
});
