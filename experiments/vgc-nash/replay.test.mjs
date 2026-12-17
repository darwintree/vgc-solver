import assert from 'node:assert/strict';
import test from 'node:test';
import {checkSupport, replayGain} from './replay.mjs';

const S = 1n << 63n;
const header = 'node=1 rows=62 cols=80 scale=' + S + '\n';
const win = header + `event 0 ${S} 1 0 0 ${S} ${S} 1\n`;

test('one certain sampled win at the first allocation gives a one-sided bound of 1/2000000', () => {
  const result = replayGain(win, {side: 0, slot: 1n, offset: 0n, draws: [0n]});
  assert.equal(result.gain, S / 2000000n);
});

test('the upper side counts a repeated proven loss twice and leaves the uncovered half in the draw space', () => {
  const partial = header + `event 0 ${S/2n} 2 0 0 0 0 1\n`;
  const cfg = {side: 1, slot: 2n, offset: 0n};
  const two = replayGain(partial, {...cfg, draws: [1n, 1n]});
  assert.equal(two.distinct, 1);
  assert.equal(two.covered, 2);
  assert.equal(two.direct, S / 2n);
  assert.ok(two.gain ** 2n * 6000000n <= S ** 2n);
  assert.ok((two.gain + 1n) ** 2n * 6000000n > S ** 2n);
  const mix = replayGain(partial, {...cfg, draws: [S/2n - 1n, S/2n]});
  assert.equal(mix.covered, 1);
  assert.equal(mix.gain, 0n);
});

test('a shifted diagonal equilibrium must withstand a third action on either side', () => {
  const pair = `node=1 rows=3 cols=3 scale=${S}
rows=[1,1,1]
cols=[1,1,1]
cell 0 0 ${S} ${S}
cell 1 1 ${S/2n} ${S/2n}
cell 0 1 0 0
cell 1 0 0 0
`;
  const certify = (dump, side) => checkSupport(dump, side, [0, 1], [0, 1]);
  assert.throws(() => certify(pair, 0), /column 2/);
  assert.throws(() => certify(pair, 1), /row 2/);
  const r = certify(pair + `cell 0 2 ${S} ${S}\n`, 0);
  assert.equal(3n * r.numerator, S * r.denominator);
  assert.equal(r.x[0] * 2n, r.x[1]);
  assert.equal(r.y[0] * 2n, r.y[1]);
});
