// Reproduce the offline results from the same tickets and input. The recorded
// process time and peak memory describe the original run only.
import {deepStrictEqual, ok} from 'node:assert';
import {execFileSync} from 'node:child_process';
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';

const [input, ...slots] = process.argv.slice(2);
const {runs} = JSON.parse(readFileSync(new URL(
  '../../docs/optimization-records/data/2698386833-r3-v3-nash-full.json', import.meta.url)));
const script = fileURLToPath(new URL('./full.mjs', import.meta.url));
ok(input && slots.every(id => runs.some(x => x.slot === id)), 'expected INPUT [slot ...]');
let checked = 0;
for (const {seconds, maxRssBytes, ...expected} of runs) {
  const {slot, schedule, budget} = expected;
  if (slots.length && !slots.includes(slot)) continue;
  const output = execFileSync(process.execPath, [script, input, budget, schedule, slot]);
  deepStrictEqual(JSON.parse(output), expected);
  console.log('verified', slot, schedule, budget);
  ++checked;
}
ok(checked > 0);
console.log('verified runs', checked);
