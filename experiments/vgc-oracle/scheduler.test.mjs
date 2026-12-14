import test from 'node:test';
import assert from 'node:assert/strict';
import {trivialPriorityKO} from '../../dist/src/cases.js';
import {OneVsOneSolver} from '../../dist/src/solver.js';
import {RootLedger} from './ledger.mjs';
import {campaignTasks, challengerTask, lowerTasks, residualTargets, Scheduler, uncoveredColumns} from './scheduler.mjs';
import {defaults, MiB, peakRssBytes, runCase} from './worker.mjs';
import {parseOptions} from './run.mjs';

function setup(L, U, options = {}) {
  const s = {
    fingerprint: 'synthetic',
    p1Strategy: L.map((_, i) => ({action: String(i)})),
    p2Strategy: L[0].map((_, j) => ({action: String(j)})),
    payoffMatrixLower: L, payoffMatrixUpper: U,
  };
  const g = new RootLedger(s);
  g.merge(s);
  const scheduler = new Scheduler(g, {...defaults, ...options});
  return {g, scheduler, s};
}

function finishDiscovery(scheduler) {
  assert.equal(scheduler.probe().focus.kind, 'root');
  while (scheduler.probe()) {}
}

test('discovery seeds root, then probes both directions with short deadlines', () => {
  const {scheduler} = setup([[-1, -1], [-1, -1]], [[1, 1], [1, 1]]);
  const tasks = Array.from({length: 5}, () => scheduler.next());
  assert.deepEqual(tasks.map(t => t.focus.kind), ['root', 'row', 'row', 'col', 'col']);
  assert.ok(tasks.slice(1).every(t => t.ms < tasks[0].ms));
  assert.equal(scheduler.next().focus.kind, 'pair');
  assert.equal(scheduler.support.length, 1);
  scheduler.next();
  assert.equal(scheduler.support.length, 2);
});

test('column tournament uses reduction per millisecond and marginal escaping-row coverage', () => {
  const {scheduler} = setup([[-1, -1, -1], [-1, -1, -1]], [[-1, -1, 1], [1, 1, -1]]);
  const rows = [{i: 0, qU: 1, deficit: 1}, {i: 1, qU: 1, deficit: 1}];
  scheduler.observe({focus: {kind: 'col', col: 0}}, {reductions: [2, 0, 0]}, 100);
  scheduler.observe({focus: {kind: 'col', col: 1}}, {reductions: [0, 2, 0]}, 5);
  assert.equal(scheduler.rankColumns([], rows)[0], 1);
  scheduler.support = [1];
  const d = scheduler.diagnose();
  assert.equal(scheduler.rankColumns([1], d.rows)[0], 2);
});

test('infeasible support discovers a counter against the escaping mixture', () => {
  const {scheduler, g} = setup([[1, -1, -1], [-1, 1, -1]], [[1, -1, 1], [-1, 1, 1]],
    {targets: [-0.25], supportCols: 3});
  finishDiscovery(scheduler);
  scheduler.support = [0, 1];
  assert.equal(scheduler.diagnose().status, 'infeasible');
  const task = scheduler.next();
  assert.equal(task.stage, 'counter');
  assert.equal(task.focus.col, 2);
  assert.equal(g.certifiedLower, -1);
  assert.deepEqual(scheduler.support, [0, 1, 2]);
});

test('shared upper witness stops certified rows and advances the target', () => {
  const {scheduler, g, s} = setup([[-1], [-1]], [[-0.5], [1]], {targets: [0, -0.4]});
  finishDiscovery(scheduler);
  const task = scheduler.next();
  assert.equal(task.focus.row, 1);
  assert.equal(task.threshold, 0);
  g.merge({...s, payoffMatrixUpper: [[-0.5], [-0.2]]});
  const next = scheduler.next();
  assert.equal(scheduler.target, -0.4);
  assert.equal(next.focus.row, 1);
  assert.equal(next.threshold, -0.4);
  g.merge({...s, payoffMatrixUpper: [[-0.5], [-0.4]]});
  assert.equal(scheduler.next(), null);
});

test('a shared mixed witness skips a row even when one of its cells is wide', () => {
  const {scheduler} = setup([[-1, -1], [-1, -1], [-1, -1]],
    [[1, -1], [-1, 1], [0.75, -1]], {targets: [-0.1]});
  finishDiscovery(scheduler);
  scheduler.support = [0, 1];
  const d = scheduler.diagnose();
  assert.deepEqual(d.y, [0.5, 0.5]);
  assert.equal(d.rows[2].deficit, 0);
  assert.ok([0, 1].includes(scheduler.next().focus.row));
});

test('escalation backs off expensive outliers while other rows remain open', () => {
  const {scheduler} = setup([[-1], [-1]], [[1], [1]]);
  finishDiscovery(scheduler);
  const task = scheduler.next();
  const slices = [];
  for (let n = 0; n < 6; n++) {
    slices.push(scheduler.pair(0, 0, 'upper').ms);
    scheduler.observe(task, {reductions: [0]}, 50);
  }
  assert.deepEqual(slices, [50, 100, 250, 500, 1000, 1000]);
  assert.notEqual(scheduler.next().focus.row, task.focus.row);
});

test('both sides reserve time to probe lower support against all columns', () => {
  const {scheduler} = setup([[-1, -1, -1]], [[1, 1, 1]], {side: 'both', lowerShare: 0.25});
  finishDiscovery(scheduler);
  const merge = {reductions: [0, 0, 0]};
  scheduler.observe({focus: {kind: 'root'}}, merge, 150);
  const lower = scheduler.next();
  assert.equal(lower.stage, 'lower');
  scheduler.observe(lower, merge, 50);
  assert.notEqual(scheduler.next().stage, 'lower');
  const second = scheduler.nextLower();
  scheduler.observe(second, merge, 50);
  assert.deepEqual([lower, second, scheduler.nextLower()].map(t => t.focus.col), [0, 1, 2]);
});

test('both column controls use the same traversal and skip exact cells', () => {
  for (const mode of ['fresh-cell', 'col-batch']) {
    const {scheduler} = setup([[0, -1], [-1, -1]], [[0, 1], [1, 1]], {mode});
    assert.deepEqual(Array.from({length: 3}, () => scheduler.next().focus), [
      {kind: 'pair', row: 1, col: 0}, {kind: 'pair', row: 0, col: 1}, {kind: 'pair', row: 1, col: 1},
    ]);
  }
});

test('CLI validates budgets and preserves explicit false, ordered targets and isolation', () => {
  const args = ['--cases', 'a_r1,b_r2'];
  const {options} = parseOptions([...args, '--max-nodes', '99', '--enable-prior', 'false',
    '--isolate-batches', '--targets', '0,-0.3', '--checkpoints', '10,20']);
  assert.equal(options.maxNodes, 99);
  assert.equal(options.enablePrior, false);
  assert.equal(options.isolateBatches, true);
  assert.deepEqual(options.targets, [0, -0.3]);
  assert.deepEqual(options.checkpoints, [10, 20]);
  for (const [key, value] of [['batch-mib', '0'], ['threads', '65'], ['slice-ms', '0'],
    ['targets', '0,1'], ['budget-ms', 'NaN'], ['enable-prior', 'no'], ['mode', 'bad']]) {
    assert.throws(() => parseOptions([...args, '--' + key, value]), /Invalid/);
  }
});

test('RSS accounting converts the Node high-water mark from KiB to bytes', () => {
  const before = process.resourceUsage().maxRSS * 1024;
  const peak = peakRssBytes();
  assert.ok(peak >= before);
  assert.ok(peak <= Math.max(process.resourceUsage().maxRSS * 1024, process.memoryUsage.rss()));
});

test('tiny native battle encloses the exact result in every mode without anomalies', async () => {
  const fixture = trivialPriorityKO();
  const {value} = new OneVsOneSolver().solve(fixture.battle);
  for (const mode of ['baseline', 'fresh-cell', 'col-batch', 'adaptive']) {
    const run = await runCase(fixture, {mode, budgetMs: 2500, maxNodes: 256, batchMiB: 32, enablePrior: false});
    const c = run.checkpoints.at(-1);
    assert.deepEqual(c.anomalies, []);
    assert.ok(c.certifiedLower <= value && value <= c.certifiedUpper);
    assert.equal(c.converged, true, mode);
    assert.equal(c.sessionsCreated, 1);
    assert.equal(c.sessionsRetired, 1);
    assert.ok(c.peakRetainedBytes > 0 && c.peakRetainedBytes <= 32 * MiB);
    assert.equal(c.uniqueCellsImproved, 1);
    assert.equal(c.repeatedAttempts, 0);
    assert.equal(c.pairAttempts, Number(['fresh-cell', 'col-batch'].includes(mode)));
    assert.ok(c.wallMs >= c.nativeSearchMs);
  }
});

test('dynamic support retains five positive masses and grows to a sixth counter', () => {
  const {g, scheduler} = setup([Array(6).fill(-1)], [[0, 0, 0, 0, 0, 1]]);
  g.verify({y: [0.2, 0.2, 0.2, 0.2, 0.2, 0]});
  finishDiscovery(scheduler);
  scheduler.next();
  assert.deepEqual(scheduler.support, [0, 1, 2, 3, 4]);
  assert.ok(scheduler.expand(scheduler.diagnose()));
  assert.deepEqual(scheduler.support, [0, 1, 2, 3, 4, 5]);
});

test('residual allocation shares an unattainable individual deficit across the open mass', () => {
  const terms = [0.25, 0.5, 0.25].map(weight => ({weight, lower: -1, upper: 1}));
  for (const side of ['upper', 'lower']) {
    const sign = side === 'upper' ? 1 : -1;
    const tasks = residualTargets(side, -0.5 * sign, sign, terms);
    assert.equal(tasks[0].weight, 0.5);
    assert.deepEqual(tasks.map(t => t.threshold), Array(3).fill(-0.5 * sign));
  }
});

test('sub-ulp residuals request strict movement on both sides of a mixed milestone', () => {
  const U = [[0.46, -0.5], [-0.5, 0.46]];
  const L = U.map(row => row.map(v => -v));
  const unknown = [[-1, -1], [-1, -1]];
  const upper = setup(unknown, U).g, lower = setup(L, [[1, 1], [1, 1]]).g;
  upper.solveFull();
  lower.solveFull();
  assert.ok(upper.certifiedUpper > -0.02 && lower.certifiedLower < 0.02);
  const down = campaignTasks(upper, 'upper', -0.02, {});
  const up = lowerTasks(lower, 0.02, {});
  assert.ok(down.length && up.length);
  for (const {row, col, threshold} of down) assert.ok(threshold < U[row][col] && threshold >= -1);
  for (const {row, col, threshold} of up) assert.ok(threshold > L[row][col] && threshold <= 1);
});

test('lower seeds cover every opposing column and grow when a row is blocked', () => {
  const {g} = setup([[-1, -1, -1], [-1, -1, -1]], [[1, 1, 1], [1, 1, 1]]);
  const tasks = campaignTasks(g, 'lower', -0.4, {}, [1]);
  assert.deepEqual(tasks.map(t => [t.row, t.col, t.threshold]), [[1, 0, -0.4], [1, 1, -0.4], [1, 2, -0.4]]);
  g.intersect(g.L, [[1, 1, 1], [-1, 1, 1]]);
  assert.equal(campaignTasks(g, 'lower', -0.4, {}, [1])[0].row, 0);
});

test('a mixed lower candidate survives separate refutations of both pure rows', () => {
  const {g} = setup([[-1, -1], [-1, -1]], [[1, -1], [-1, 1]]);
  const tasks = campaignTasks(g, 'lower', -0.25, {}, [0, 1]);
  assert.deepEqual(tasks.map(t => [t.row, t.col, t.weight, t.threshold]), [[0, 0, 0.5, 0.5], [1, 1, 0.5, 0.5]]);
});

test('adaptive escalation selects a viable mixture across all replies', () => {
  // Column 0 has the better upper bound but its first row already refutes 0.
  const {scheduler, g} = setup([[0.25, -1], [-1, -1]], [[0.5, 1], [0.5, 1]], {targets: [0]});
  finishDiscovery(scheduler);
  for (let n = 0; n < 4; n++) {
    const task = scheduler.next();
    assert.equal(task.focus.col, 1);
    assert.deepEqual(task.y, [0, 1]);
    assert.equal(task.threshold, 0);
    scheduler.observe(task, {reductions: [0, 0]}, task.ms);
  }
  g.intersect([[0.25, 0.1], [-1, -1]], g.U);
  assert.equal(scheduler.next(), null);
});

test('challengers follow the binding row, incumbent support, eligibility and probe history', () => {
  const {g} = setup([[-1, -1, 0], [-1, 0, -1]], [[0.75, 1, 1], [0.5, 1, 1]]);
  g.verify({y: [1, 0, 0]});
  const pick = (attempts, columns) => challengerTask(g, -0.2, attempts, columns);
  assert.equal(pick({}).col, 1);
  assert.equal(pick({'0,1': 5}).col, 2);
  assert.equal(pick({}, [0, 2]).col, 2);
  g.intersect(g.L, [[0, 1, 1], [0.5, 1, 1]]);
  const {row, col} = pick({});
  assert.deepEqual([row, col], [1, 2]);
});

test('lower sweep covers only missing replies, falls back on refutation, then lifts the LP floor', () => {
  const {g} = setup([[0.5, -1, -1], [0.5, -1, -1], [-1, 0, 0]], [[1, 1, 1], [1, 1, 1], [1, 1, 1]]);
  const rows = [0, 1];
  const next = () => lowerTasks(g, -0.5, {}, rows);
  assert.deepEqual(uncoveredColumns(g, rows), [1, 2]);
  assert.ok(next().every(t => t.col !== 0 && t.threshold === -0.98 && t.sweep));
  g.intersect(g.L, [[1, -0.99, 1], [1, 1, -1], [1, 1, 1]]);
  assert.deepEqual(next().map(t => [t.row, t.col]), [[1, 1], [0, 2]]);
  g.intersect([[0.5, -1, -0.75], [0.5, -0.5, -1], [-1, 0, 0]], g.U);
  assert.deepEqual(uncoveredColumns(g, rows), []);
  const tasks = next();
  assert.ok(g.certifiedLower > -1);
  assert.ok(tasks.length && tasks.every(t => t.col === 1 || t.col === 2));
  assert.deepEqual(g.audit().anomalies, []);
});
