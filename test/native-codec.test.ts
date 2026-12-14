import * as assert from 'node:assert/strict';
import {test} from 'node:test';
import {BinWriter} from '../src/native/codec';
import {decodeSolveResult, encodeSolveOptions, PAYLOAD_SOLVE_RESULT} from '../src/native/solver-codec';

test('solve options encode default and explicit scheduling flags', () => {
  const opts = {
    tolerance: 0.04, maxSearchMs: 250, maxNodes: 128, threads: 2,
    warmStartRoot: true, lazyCells: true, selectionPolicy: 'security' as const,
  };
  const enabled = encodeSolveOptions(opts);
  assert.deepEqual(enabled, encodeSolveOptions({...opts, enablePrior: true}));
  assert.deepEqual([...enabled.subarray(28)], [3, 1, 2, 0]);
  assert.deepEqual([...encodeSolveOptions({...opts, enablePrior: false}).subarray(28)], [7, 1, 2, 0]);
});

test('solve result reads prior attempts and elapsed milliseconds from the stats tail', () => {
  const w = new BinWriter();
  w.writeHeader(PAYLOAD_SOLVE_RESULT);
  for (const v of [0, -1, 1, 1]) w.writeF64(v);
  w.writeU8(0);
  for (let i = 0; i < 5; i++) w.writeU16(0); // reason, actions and strategies
  for (let i = 0; i < 3; i++) w.writeU32(0); // matrices
  for (let i = 0; i < 11; i++) w.writeU64(BigInt(i));
  w.writeF64(44);
  w.writeF64(0.5);
  for (let i = 0; i < 6; i++) w.writeU64(BigInt(i));
  w.writeU64(2n ** 32n + 3n);
  w.writeF64(7.25);
  const buf = w.finish();
  assert.equal(buf.readUInt16LE(4), 2);
  const incompatible = Buffer.from(buf);
  incompatible.writeUInt16LE(1, 4);
  assert.throws(() => decodeSolveResult(incompatible), /Unsupported ABI version 1/);
  const {stats} = decodeSolveResult(buf);
  assert.equal(stats.protectContractions, 5);
  assert.equal(stats.gpuPriorCalls, 2 ** 32 + 3);
  assert.equal(stats.gpuPriorMs, 7.25);
  assert.throws(() => decodeSolveResult(buf.subarray(0, -1)));
});
