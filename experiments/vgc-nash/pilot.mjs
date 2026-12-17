// Arithmetic pilot on a frozen snapshot. No publication or formal risk allocation.
import {createHash, randomBytes} from 'node:crypto';
import {execFileSync} from 'node:child_process';
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {checkSupport, replayGain} from './replay.mjs';

const [, , snapshot, record] = process.argv;
const prior = record && JSON.parse(readFileSync(record, 'utf8'));
const inspect = (...flags) => execFileSync('native/vgc-core/target/release/vgc-proof', [
  'inspect', '--store', join(snapshot, 'store'), '--ram-mib', '96', '--quick-status', ...flags,
], {encoding: 'utf8'});
const hash = s => createHash('sha256').update(s).digest('hex');
const S = 1n << 63n;
const root = inspect('--cells');
const lower = checkSupport(root, 0, [1, 49], [9, 69]);
const upper = checkSupport(root, 1, [1, 49], [45, 73]);
const paths = ['1,9,0', '1,12,0', '1,69,0', '1,45,1', '1,73,1', '50,73,1',
  '49,9,0,0:1,40,0', '49,12,0,0:1,40,0', '49,9,0,0:1,41,0', '49,9,0,0:1,69,0'];
const n = 256, offset = S / 16n;
const trials = paths.map((path, i) => {
  const parts = path.split(':');
  const events = parts.pop();
  const dump = inspect(...(parts.length ? ['--path', parts.join(':')] : []), '--events', events);
  const slot = BigInt(i + 1);
  const stream = record ? prior.trials[i].stream : randomBytes(8 * n).toString('base64');
  const bytes = Buffer.from(stream, 'base64');
  if (bytes.length !== 8 * n) throw Error('wrong number of tickets');
  const draws = Array.from({length: n}, (_, j) => bytes.readBigUInt64LE(8 * j) >> 1n);
  const result = replayGain(dump, {side: Number(events.at(-1)), slot, offset, draws});
  return {path, slot, sha256: hash(dump), ...result, stream};
});
const report = {mode: 'offline', scale: S, rootSha256: hash(root), lower, upper, n, offset, trials};
const json = JSON.stringify(report, (_, v) => typeof v === 'bigint' ? String(v) : v, 2);
if (record && JSON.stringify(prior, null, 2) !== json) throw Error('pilot replay mismatch');
console.log(json);
