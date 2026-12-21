// Offline proof for the three Protect replies of dev/13-bulk. Reprice all
// supplied witnesses and recompute the first turn before using any child.
// This code has no dependency from the solver or the timed benchmark runner.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {difference, eventAverage} from '../../dist/src/analysis/certificate-math.js';
import {encodeSideAction, legalActionsNative, stepBattleNative} from '../../dist/src/native/index.js';
import {reprice} from '../vgc-sided-verify.mjs';
import {sha} from './inputs.mjs';

const load = path => JSON.parse(readFileSync(path));
const read = (dir, name) => readFileSync(join(dir, name));
const replies = [36, 30, 31];
const p2 = 37;

// In these cells two moves hit Protect, and only Houndstone's single
// accurate hit rolls damage. Its discrete law has denominator 24 * 16.
export function conditionalFloor(step, guarantees) {
  assert.equal(step.remainingMass, 0);
  let total = 0;
  const events = step.outcomes.map(o => {
    assert(o.terminal === null && o.prob > 0);
    const count = Math.round(384 * o.prob);
    assert(count > 0 && Math.abs(count - 384 * o.prob) < 1e-10);
    total += count;
    const floor = guarantees.get(sha(o.stateBuf));
    assert(floor >= 0 && floor <= 1, 'Missing or invalid continuation proof');
    return [count, floor];
  });
  assert.equal(total, 384);
  return eventAverage(false, ...events);
}

export function backup(parent, parentReport, families, ...runs) {
  const start = performance.now();
  const ctx = read(parent, 'ctx.bin'), state = read(parent, 'state.bin');
  assert.equal(sha(ctx), 'fb431d330814050e7fe59d0e1fe0bd0ee72081c66992686680b1ad2ca8514c9c');
  assert.equal(sha(state), '274ff45374b9226ae189df26703b791f542dfd3de73fe9115508af7de782e06e');
  const root = load(parentReport);
  assert(!reprice(root, parent).approximate);
  const {rows, scores} = root.sides[1];
  assert(rows.includes(p2), 'Missing P2 opening row');
  const row = scores[rows.indexOf(p2)].slice();
  const entries = load(join(families, 'index.json')).entries;
  const guarantees = new Map();
  let childMs = 0, reports = 0;
  for (const run of runs) {
    const summary = load(join(run, 'summary.json'));
    for (const r of summary.results) {
      const entry = entries.find(e => e.id === r.id);
      assert(entry && entry.contextSha256 === sha(ctx));
      const report = load(join(run, r.report));
      assert(!reprice(report, join(families, entry.path)).approximate);
      assert.equal(sha(Buffer.from(report.input.context)), sha(ctx));
      const hash = sha(Buffer.from(report.input.state));
      assert.equal(hash, entry.stateSha256);
      const floor = report.witnesses[1].guarantee;
      guarantees.set(hash, Math.max(guarantees.get(hash) ?? 0, floor));
      childMs += report.timing.totalMs;
      reports++;
    }
  }
  const legal = [0, 1].map(s => legalActionsNative(ctx, state, s));
  const cells = replies.map(p1 => {
    const pair = [p1, p2].map((i, s) => encodeSideAction(legal[s][i]));
    const step = stepBattleNative(ctx, state, ...pair);
    const proved = conditionalFloor(step, guarantees);
    const previous = row[p1];
    row[p1] = Math.max(previous, proved);
    return {p1, previous, proved, retained: row[p1]};
  });
  // A fixed legal P2 command still faces every P1 response. Also retain
  // the original mixed strategy if it has the stronger guarantee.
  const floor = Math.min(...row);
  const upper = Math.min(root.root.upper, difference(1, floor, true));
  const lower = root.root.lower;
  assert(lower <= upper);
  return {p2, cells, worstReply: row.indexOf(floor), replyCount: row.length,
    reports, states: guarantees.size, original: root.root, lower, upper,
    width: difference(upper, lower, true), parentMs: root.timing.totalMs,
    childMs, backupMs: performance.now() - start};
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  assert(process.argv.length >= 6, 'Expected PARENT PARENT_REPORT FAMILIES RUN_DIR ...');
  console.log(JSON.stringify(backup(...process.argv.slice(2)), null, 2));
}
