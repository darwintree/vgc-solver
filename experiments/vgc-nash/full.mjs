// Unpublished paired experiment. Reuse the original ticket streams, now
// materializing continuations beyond the stored prefix from the input alone.
import {createHash} from 'node:crypto';
import {execFileSync} from 'node:child_process';
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {replayGain} from './replay.mjs';

const [input, budget, schedule, ...ids] = process.argv.slice(2);
const record = JSON.parse(readFileSync(new URL(
  '../../docs/optimization-records/data/2698386833-r3-v3-nash-pilot.json', import.meta.url)));
const S = BigInt(record.scale);
const manifest = JSON.parse(readFileSync(join(input, 'manifest.json')));
const hash = data => createHash('sha256').update(data).digest('hex');
for (const [name, key] of [['ctx.bin', 'contextSha256'], ['state.bin', 'stateSha256']]) {
  if (hash(readFileSync(join(input, name))) !== manifest[key]) throw Error('input hash mismatch');
}
if (ids.length === 0) throw Error('supply pilot slot numbers');
for (const id of ids) {
  const trial = record.trials.find(x => x.slot === id);
  if (!trial) throw Error('unknown pilot slot');
  const bytes = Buffer.from(trial.stream, 'base64');
  if (bytes.length !== record.n * 8) throw Error('truncated stream');
  const draws = Array.from({length: record.n}, (_, i) => bytes.readBigUInt64LE(i * 8) >> 1n);
  const output = execFileSync('native/vgc-core/target/release/examples/vgc_draw',
    [input, trial.path, budget, schedule], {encoding: 'utf8', input: bytes});
  const [header, ...lines] = output.trim().split('\n');
  const [total, mass, covered, work] = header.split(' ').map(BigInt);
  if (mass < 0n || mass > S || total < 1n) throw Error('bad distribution');
  // Reinsert every unsampled interval with zero gain on the chosen side.
  // replayGain computes the product using the original unsorted tickets.
  const side = Number(trial.path.at(-1));
  let next = 0n, serial = 0, previous = -1n, hits = 0, nonzero = 0;
  const shape = {};
  let dump = 'node=1 scale=' + S + '\n';
  function append(end, value) {
    const lo = side ? 0n : value;
    const hi = side ? S - value : S;
    dump += `event ${serial++} ${end - next} 1 0 0 ${lo} ${hi} 0\n`;
    next = end;
  }
  for (const line of lines) {
    const [index, start, end, rows, cols, gain] = line.split(' ').map(BigInt);
    if (index <= previous || index >= total || start < next || start >= end || end > mass ||
        gain < 0n || gain > S) throw Error('bad sampled event');
    const count = draws.filter(x => start <= x && x < end).length;
    if (!count) throw Error('event without ticket');
    hits += count;
    if (gain > 0n) nonzero += count;
    const k = rows + 'x' + cols;
    shape[k] = (shape[k] ?? 0) + count;
    if (start > next) append(start, 0n);
    append(end, gain);
    previous = index;
  }
  if (hits !== draws.filter(x => x < mass).length || BigInt(hits) !== covered)
    throw Error('missing sampled event');
  const result = replayGain(dump, {
    side, slot: BigInt(id), offset: BigInt(record.offset), draws,
  });
  const report = {
    mode: 'offline', slot: id, path: trial.path, budget, schedule, total, mass, hits,
    distinct: lines.length, work, nonzero, shape, direct: result.direct,
    sampled: result.gain, sha256: hash(output),
  };
  console.log(JSON.stringify(report, (_, v) => typeof v === 'bigint' ? String(v) : v));
}
