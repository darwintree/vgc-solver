import {testThreads} from './helpers/thread-budget';
import {test} from 'node:test';
import * as assert from 'node:assert/strict';
import {Worker} from 'node:worker_threads';
import {OneVsOneSolver} from '../src/solver';
import {leftoversThreeHKO, suckerPunchGame, trivialPriorityKO} from '../src/cases';
import {compileContextFromBattle, stateFromBattle} from '../src/engine';
import {createBattle, refreshMoveRequest, setHP} from '../src/showdown-adapter';
import {
  createNativeSession, decodeSessionSnapshot, encodeAdvanceOptions, encodePersistentState, encodeSolveOptions,
  encodeSessionOptions, encodeStaticContext, hasNativeSessions, loadNativeCore, solveBoundedNative,
  type FocusGoal, type FocusTarget, type SnapshotResult,
} from '../src/native';

const core = loadNativeCore();
const skip = !core;

function buffers() {
  const {battle} = trivialPriorityKO();
  const ctx = compileContextFromBattle(battle);
  return [encodeStaticContext(ctx), encodePersistentState(ctx, stateFromBattle(ctx, battle))] as const;
}

function nested(a: SnapshotResult, b: SnapshotResult) {
  assert.ok(b.lowerBound >= a.lowerBound && b.upperBound <= a.upperBound);
  assert.ok(b.lowerBound <= b.upperBound);
  for (const key of ['p1Strategy', 'p2Strategy'] as const) {
    assert.deepEqual(b[key].map(s => s.action), a[key].map(s => s.action));
  }
  a.payoffMatrixIntervals.forEach((row, i) => row.forEach((old, j) => {
    const {lowerBound, upperBound} = b.payoffMatrixIntervals[i][j];
    assert.ok(old.lowerBound <= lowerBound && lowerBound <= upperBound && upperBound <= old.upperBound);
  }));
  assert.equal(a.stats.prepareMs, b.stats.prepareMs);
  for (const key of ['searchMs', 'nodes', 'transitionCalls', 'simulatorRuns', 'backupUpdates',
    'expandedCells', 'boxSplits', 'matrixSolves', 'memoHits'] as const) {
    assert.ok(b.stats[key] >= a.stats[key], key);
  }
  assert.equal(b.stats.searchMs, a.stats.searchMs + b.stats.advanceSearchMs);
  assert.equal(b.converged, b.rootConverged);
}

for (const threads of [1, testThreads(8)]) {
  test(`native session retains certificates and cumulative counters at ${threads}T`, {skip}, t => {
    const {battle} = suckerPunchGame();
    const s = createNativeSession(battle, {threads, tolerance: 1e-6, enablePrior: false});
    t.after(() => s.close());
    let previous = s.snapshot();
    assert.equal(previous.stats.searchMs, 0);
    assert.ok(previous.stats.retainedBytes > 0);
    // Later caller edits must not affect the captured state or action indices.
    battle.p1.active[0].moveSlots.reverse();
    for (const maxNodes of [4, 16, 64, 256, 2048]) {
      const next = s.advance({maxNodes, maxSearchMs: 500});
      nested(previous, next);
      const analysis = s.analyze(0.04);
      assert.deepEqual(analysis.anomalies, []);
      assert.equal(analysis.epsilon, 0.04);
      assert.deepEqual(s.snapshot(), {...next, stats: {...next.stats, advanceSearchMs: 0}});
      previous = next;
    }
    assert.ok(previous.stats.nodes > 4 && previous.stats.expandedCells > 0);
    assert.ok(previous.lowerBound <= 0.601097268633219 && previous.upperBound >= 0.601097268633219);
  });
}

// The 1 HP opponent moves first but cannot KO a full-health Scizor.
// Both replies execute, so either player can have a distinct unresolved action.
function winningBattle(p2Wins: boolean) {
  const winner = {species: 'Scizor', ability: 'Swarm', level: 50, moves: ['Tackle', 'Scratch']};
  const loser = {species: 'Blissey', ability: 'Natural Cure', level: 50, moves: ['Quick Attack', 'Mach Punch']};
  const battle = p2Wins ? createBattle(loser, winner) : createBattle(winner, loser);
  setHP(battle, p2Wins ? 'p1' : 'p2', 1);
  refreshMoveRequest(battle);
  return battle;
}

for (const kind of ['pair', 'row', 'col'] as const) {
  test(`native session refines a ${kind} after proving a win`, {skip}, t => {
    const s = createNativeSession(winningBattle(kind === 'col'), {threads: testThreads(8)});
    t.after(() => s.close());
    const first = s.advance({focus: kind === 'col' ? {kind: 'col', col: 0} : {kind: 'row', row: 0}});
    assert.ok(first.rootConverged && first.focusSatisfied && !first.exact);
    const focus: FocusTarget = kind === 'pair' ? {kind, row: 1, col: 1} :
      kind === 'row' ? {kind, row: 1} : {kind, col: 1};
    const width = () => {
      const a = s.analyze();
      assert.deepEqual(a.anomalies, []);
      if (kind === 'pair') return a.pairIntervals[1][1].width;
      return (kind === 'row' ? a.p1Actions : a.p2Actions)[1].securityInterval.width;
    };
    const before = width();
    assert.ok(before > 0.1);
    const blocked = s.advance({focus, maxBytes: first.stats.retainedBytes - 1});
    assert.equal(blocked.stopReason, 'memory_limit');
    assert.ok(blocked.rootConverged && !blocked.focusSatisfied && !blocked.exact);
    assert.equal(s.snapshot().stopReason, 'memory_limit');
    assert.equal(s.snapshot().focusSatisfied, false);
    const after = s.advance({focus, focusTolerance: 1e-6, maxBytes: 128 * 1024 * 1024, maxSearchMs: 500});
    nested(blocked, after);
    assert.ok(after.rootConverged && after.focusSatisfied);
    assert.equal(after.stopReason, null);
    assert.ok(width() <= 1e-6);
    assert.equal(s.snapshot().focusSatisfied, true);
  });
}

const pair = {kind: 'pair', row: 1, col: 1} as const;

function classifyPair(result: SnapshotResult, goal: FocusGoal) {
  const {lowerBound, upperBound} = result.payoffMatrixIntervals[pair.row][pair.col];
  if (result.focusSatisfied) return 'satisfied';
  const refuted = goal.kind === 'upperAtMost' ? lowerBound > goal.target : upperBound < goal.target;
  return refuted ? 'refuted' : 'pending';
}

test('pair callers classify the latest request from its published interval', {skip}, t => {
  const s = createNativeSession(winningBattle(false), {enablePrior: false});
  t.after(() => s.close());
  // Initially [-1, 1]. Equality at the opposite endpoint still permits either outcome.
  for (const [kind, target, limits, status, reason] of [
    ['upperAtMost', 1, {maxBytes: 1}, 'satisfied', null],
    ['lowerAtLeast', 1, {maxNodes: 1}, 'pending', 'max_nodes'],
    ['lowerAtLeast', -1, {maxNodes: 1}, 'satisfied', null],
    ['upperAtMost', -1, {maxBytes: 1}, 'pending', 'memory_limit'],
    ['lowerAtLeast', 1, {}, 'satisfied', null],
    ['upperAtMost', 1 - Number.EPSILON / 2, {maxBytes: 1}, 'refuted', 'stalled'],
    ['upperAtMost', 1, {maxBytes: 1}, 'satisfied', null],
  ] as const) {
    const focusGoal = {kind, target};
    const result = s.advance({focus: pair, focusGoal, ...limits});
    assert.equal(result.focusSatisfied, status === 'satisfied');
    assert.equal(result.stopReason, reason);
    assert.equal(classifyPair(result, focusGoal), status);
    assert.deepEqual(s.snapshot(), {...result, stats: {...result.stats, advanceSearchMs: 0}});
  }
  // A subsequent request for root width has its own stopping condition.
  const root = s.advance({maxBytes: 1});
  assert.ok(!root.focusSatisfied);
  assert.equal(root.stopReason, 'memory_limit');
  assert.deepEqual(s.snapshot(), {...root, stats: {...root.stats, advanceSearchMs: 0}});
});

for (const threads of [1, testThreads(8)]) {
  for (const p2Wins of [false, true]) {
    test(`pair thresholds stop on either certificate at ${threads}T with P${p2Wins ? 2 : 1} winning`, {skip}, t => {
      const success: FocusGoal = p2Wins ? {kind: 'upperAtMost', target: -1} : {kind: 'lowerAtLeast', target: 1};
      const impossible: FocusGoal = p2Wins ? {kind: 'lowerAtLeast', target: 0} : {kind: 'upperAtMost', target: 0};
      for (const focusGoal of [success, impossible]) {
        const s = createNativeSession(winningBattle(p2Wins), {threads, enablePrior: false});
        t.after(() => s.close());
        const before = s.snapshot();
        const result = s.advance({focus: pair, focusGoal, maxSearchMs: 1000});
        nested(before, result);
        assert.equal(result.focusSatisfied, focusGoal === success);
        assert.equal(result.stopReason, focusGoal === success ? null : 'stalled');
        assert.equal(classifyPair(result, focusGoal), focusGoal === success ? 'satisfied' : 'refuted');
        assert.ok(!result.rootConverged && !result.exact);
        const {lowerBound, upperBound} = result.payoffMatrixIntervals[1][1];
        assert.equal(lowerBound, p2Wins ? -1 : 1);
        assert.equal(upperBound, lowerBound);
        assert.equal(result.stats.expandedCells, 1);
        assert.deepEqual(s.snapshot(), {...result, stats: {...result.stats, advanceSearchMs: 0}});

        // Both decisions are now known, even under a cap that excludes the graph.
        for (const goal of [impossible, success]) {
          const next = s.advance({focus: pair, focusGoal: goal, maxBytes: 1});
          assert.equal(next.stats.backupUpdates, result.stats.backupUpdates);
          assert.equal(next.stats.transitionCalls, result.stats.transitionCalls);
          assert.equal(next.focusSatisfied, goal === success);
          assert.equal(next.stopReason, goal === success ? null : 'stalled');
          assert.equal(s.snapshot().focusSatisfied, next.focusSatisfied);
        }
      }
    });
  }
}

test('pair goals validate atomically and do not inherit the root tolerance', {skip}, t => {
  const s = createNativeSession(winningBattle(false), {tolerance: 2});
  t.after(() => s.close());
  const focusGoal = {kind: 'upperAtMost', target: -0.25} as const;
  const blocked = s.advance({focus: pair, focusGoal, maxBytes: 1});
  assert.ok(blocked.rootConverged && !blocked.focusSatisfied && !blocked.exact);
  assert.equal(blocked.stopReason, 'memory_limit');
  const before = s.snapshot();
  for (const focus of [{kind: 'row', row: 1}, {kind: 'col', col: 1}] as const) {
    assert.throws(() => s.advance({focus, focusGoal}), /pair/);
  }
  assert.throws(() => s.advance({focus: pair, focusGoal, focusTolerance: 0}), /focusTolerance/);
  assert.throws(() => s.advance({focus: {...pair, col: 2}, focusGoal}), /out of range/);
  assert.throws(() => s.advance({focus: pair, focusGoal: {kind: 'bad', target: 0} as any}), /kind/);
  for (const target of [NaN, Infinity, -Infinity, 1.01, -1.01]) {
    assert.throws(() => s.advance({focus: pair, focusGoal: {...focusGoal, target}}), /target/);
  }
  assert.deepEqual(s.snapshot(), before);
  const result = s.advance({focus: pair, focusGoal});
  assert.ok(result.rootConverged && !result.focusSatisfied && !result.exact);
  assert.equal(result.stopReason, 'stalled');
  assert.ok(s.advance({focus: pair, focusTolerance: 0}).focusSatisfied);
});

test('ABI v2 advance uses a shared f64 slot for pair thresholds', () => {
  for (const [tag, kind] of [[4, 'upperAtMost'], [5, 'lowerAtLeast']] as const) {
    const frame = encodeAdvanceOptions({focus: pair, focusGoal: {kind, target: -0.25}});
    assert.equal(frame.length, 42);
    assert.deepEqual([...frame.subarray(28, 34)], [tag, 1, 0, 1, 0, 0]);
    assert.equal(frame.readDoubleLE(34), -0.25);
  }
});

test('native session rejects malformed options, preserves last snapshot and closes idempotently', {skip}, t => {
  const {battle} = trivialPriorityKO();
  const s = createNativeSession(battle, {tolerance: 2});
  t.after(() => s.close());
  const initial = s.snapshot();
  assert.ok(initial.rootConverged);
  for (const focus of [{kind: 'pair', row: 1, col: 0}, {kind: 'row', row: 1}, {kind: 'col', col: 1}] as const) {
    assert.throws(() => s.advance({focus}), /out of range/);
  }
  assert.deepEqual(s.snapshot(), initial);
  const complete = s.advance({focusTolerance: 0});
  assert.ok(complete.exact && complete.focusSatisfied);
  s.close();
  s.close();
  for (const fn of [() => s.snapshot(), () => s.advance(), () => s.analyze()]) {
    assert.throws(fn, /closed/);
  }
});

test('session input codec validates budgets, flags, targets and tolerances', () => {
  for (const n of [NaN, Infinity, -1, 1.5, 2 ** 53]) {
    for (const field of ['maxSearchMs', 'maxBytes', 'maxNodes']) {
      assert.throws(() => encodeAdvanceOptions({[field]: n}), RangeError);
    }
    assert.throws(() => encodeAdvanceOptions({focus: {kind: 'col', col: n}}), RangeError);
  }
  for (const n of [NaN, Infinity, -1]) {
    assert.throws(() => encodeSessionOptions({tolerance: n}), RangeError);
    assert.throws(() => encodeAdvanceOptions({focusTolerance: n}), RangeError);
  }
  for (const threads of [0, 65, 1.5]) assert.throws(() => encodeSessionOptions({threads}), RangeError);
  assert.throws(() => encodeAdvanceOptions({maxNodes: 2 ** 32}), RangeError);
  assert.throws(() => encodeAdvanceOptions({focus: {kind: 'row', row: 65536}}), RangeError);
  assert.throws(() => encodeAdvanceOptions({focus: {kind: 'bad'} as any}), RangeError);
  assert.throws(() => encodeSessionOptions({selectionPolicy: 'bad' as any}), RangeError);
  assert.throws(() => encodeSessionOptions({enablePrior: 1 as any}), TypeError);
});

test('opaque BigInt handles, payload validation and legacy ABI v2 solve', {skip}, t => {
  assert.ok(hasNativeSessions(core));
  const [ctx, state] = buffers();
  const id = core.createSessionNative(ctx, state, encodeSessionOptions());
  t.after(() => {core.closeSessionNative(id);});
  assert.equal(typeof id, 'bigint');
  for (const invalid of [0n, -1n, id + (1n << 64n), Number(id) as any, (1n << 64n) - 1n]) {
    assert.throws(() => core.snapshotSessionNative(invalid), /handle/i);
    assert.throws(() => core.closeSessionNative(invalid), /handle/i);
  }
  const options = encodeAdvanceOptions();
  const initial = core.snapshotSessionNative(id);
  for (const tag of [4, 5, 6, 7]) {
    const invalid = Buffer.from(options);
    invalid[28] = tag;
    invalid[33] = 1;
    assert.throws(() => core.advanceSessionNative(id, invalid), /focus/);
    invalid[33] = 0;
    for (const value of [NaN, -1.01, 1.01]) {
      invalid.writeDoubleLE(value, 34);
      assert.throws(() => core.advanceSessionNative(id, invalid), /target/);
    }
  }
  for (const tag of [6, 7]) {
    const frame = Buffer.from(options);
    frame[28] = tag;
    for (const [index, byte] of [[28, 8], [29, 1], [31, 1], [33, 2]]) {
      const invalid = Buffer.from(frame);
      invalid[index] = byte;
      assert.throws(() => core.advanceSessionNative(id, invalid));
    }
    assert.throws(() => core.advanceSessionNative(id, frame.subarray(0, 41)), /EOF/);
    assert.throws(() => core.advanceSessionNative(id, Buffer.concat([frame, Buffer.of(0)])), /trailing/);
  }
  assert.deepEqual(core.snapshotSessionNative(id), initial);
  assert.throws(() => core.advanceSessionNative(id, Buffer.concat([options, Buffer.of(0)])), /trailing/);
  const bytes = core.advanceSessionNative(id, options);
  assert.equal(bytes[6], 9);
  assert.throws(() => decodeSessionSnapshot(bytes.subarray(0, -1)), /EOF/);
  assert.throws(() => decodeSessionSnapshot(Buffer.concat([bytes, Buffer.of(0)])), /trailing/);
  const corrupt = Buffer.from(bytes);
  corrupt.writeBigUInt64LE(1n << 53n, bytes.length - 16);
  assert.throws(() => decodeSessionSnapshot(corrupt), /retainedBytes/);
  assert.equal(core.closeSessionNative(id), true);
  assert.equal(core.closeSessionNative(id), false);
  assert.throws(() => core.snapshotSessionNative(id), /closed/);
  assert.throws(() => core.advanceSessionNative(id, options), /closed/);
  assert.equal(core.nativeEngineInfo().abiVersion, 2);
  const result = solveBoundedNative(ctx, state, {
    tolerance: 0.02, maxNodes: 100, maxSearchMs: Infinity, warmStartRoot: true,
    lazyCells: true, selectionPolicy: 'auto', threads: 1,
  });
  assert.equal(result.value, 1);
  assert.deepEqual(result.payoffMatrix, decodeSessionSnapshot(bytes).result.payoffMatrix);
});

test('worker environments reject foreign handles and retire live sessions on exit', {skip}, async t => {
  assert.ok(hasNativeSessions(core));
  const [ctx, state] = buffers();
  const id = core.createSessionNative(ctx, state, encodeSessionOptions());
  t.after(() => {core.closeSessionNative(id);});
  const diagnostic = core as typeof core & {liveSessionCount(): number};
  const baseline = diagnostic.liveSessionCount();
  const worker = new Worker(`
    const {workerData: data, parentPort} = require('node:worker_threads');
    const addon = require(data.path);
    const retired = addon.createSessionNative(...data.args);
    addon.advanceSessionNative(retired, data.limits);
    addon.closeSessionNative(retired);
    const own = addon.createSessionNative(...data.args);
    addon.advanceSessionNative(own, data.limits);
    require('node:assert/strict').throws(() => addon.closeSessionNative(data.id), /handle/i);
    parentPort.postMessage({own, live: addon.liveSessionCount()});
  `, {eval: true, workerData: {
    path: require.resolve('../native/vgc_core.node'), args: [ctx, state, encodeSessionOptions()],
    limits: encodeAdvanceOptions(), id,
  }});
  let other: bigint;
  let during: number;
  worker.once('message', ({own, live}) => {other = own; during = live;});
  await new Promise<void>((resolve, reject) => {
    worker.once('error', reject);
    worker.once('exit', code => code === 0 ? resolve() : reject(new Error(`worker exit ${code}`)));
  });
  assert.equal(during, baseline + 1);
  assert.equal(diagnostic.liveSessionCount(), baseline);
  assert.equal(typeof other, 'bigint');
  assert.notEqual(other, id);
  assert.throws(() => core.snapshotSessionNative(other), /handle/i);
  assert.equal(decodeSessionSnapshot(core.snapshotSessionNative(id)).result.stats.nodes, 1);
});

test('session admission checks the stock rules before capturing state', {skip}, () => {
  const {battle} = trivialPriorityKO();
  battle.random = (() => 0) as any;
  assert.throws(() => createNativeSession(battle), /audit|cannot run/);
});

test('native calls reject shared byte views before decoding', {skip}, t => {
  assert.ok(hasNativeSessions(core));
  const [ctx, state] = buffers();
  const sessionOptions = encodeSessionOptions();
  const solveOptions = encodeSolveOptions({
    tolerance: 0.02, maxSearchMs: 0, maxNodes: 100, warmStartRoot: true,
    lazyCells: true, selectionPolicy: 'auto', threads: 1,
  });
  const handle = core.createSessionNative(ctx, state, sessionOptions);
  t.after(() => {core.closeSessionNative(handle);});
  for (const shared of [Buffer.from(new SharedArrayBuffer(64)), new Uint8Array(new SharedArrayBuffer(64))]) {
    const invalid = {name: 'TypeError', message: /SharedArrayBuffer/};
    for (const i of [0, 1, 2]) {
      const solve: [Uint8Array, Uint8Array, Uint8Array] = [ctx, state, solveOptions];
      const create: [Uint8Array, Uint8Array, Uint8Array] = [ctx, state, sessionOptions];
      solve[i] = create[i] = shared;
      assert.throws(() => core.solveBoundedNative(...solve), invalid);
      assert.throws(() => core.createSessionNative(...create), invalid);
    }
    assert.throws(() => core.advanceSessionNative(handle, shared), invalid);
  }
  assert.ok(decodeSessionSnapshot(core.advanceSessionNative(handle, encodeAdvanceOptions())).result.exact);
});

test('trivialPriorityKO stays within a small retained allocation budget', {skip}, t => {
  for (const extra of [4096, 32 * 1024]) {
    const s = createNativeSession(trivialPriorityKO().battle, {tolerance: 2});
    t.after(() => s.close());
    const initial = s.snapshot().stats.retainedBytes;
    const equal = s.advance({maxBytes: initial});
    assert.equal(equal.stopReason, null);
    assert.equal(equal.stats.retainedBytes, initial);
    const blocked = s.advance({maxBytes: initial, focusTolerance: 0});
    assert.equal(blocked.stopReason, 'memory_limit');
    assert.equal(blocked.stats.retainedBytes, initial);
    const maxBytes = initial + extra;
    const solved = s.advance({maxBytes, focusTolerance: 0});
    assert.equal(solved.exact, true);
    assert.equal(solved.stopReason, null);
    assert.ok(solved.stats.retainedBytes <= maxBytes);
  }
});

test('advance codec reads the focus and goal fields once', () => {
  let reads = 0;
  const focus = {get kind() { return ++reads === 1 ? 'root' : 'pair'; }} as FocusTarget;
  assert.equal(encodeAdvanceOptions({focus, focusGoal: {kind: 'lowerAtLeast', target: 0}})[28], 7);
  assert.equal(reads, 1);
  const once = <T extends object>(obj: T) => {
    const fields = new Set<PropertyKey>();
    return new Proxy(obj, {get(target, key) {
      assert.ok(!fields.has(key));
      fields.add(key);
      return Reflect.get(target, key);
    }});
  };
  for (const target of [{kind: 'root'}, {kind: 'pair', row: 1, col: 2}] as const) {
    const options = {focus: target, focusGoal: {kind: 'lowerAtLeast', target: -0.2}} as const;
    assert.deepEqual(encodeAdvanceOptions(once({focus: once(options.focus), focusGoal: once(options.focusGoal)})),
      encodeAdvanceOptions(options));
  }
});

test('ABI v2 encodes implicit and explicit directional roots identically', () => {
  for (const [tag, kind] of [['06', 'upperAtMost'], ['07', 'lowerAtLeast']] as const) {
    for (const focus of [undefined, {kind: 'root'}] as const) {
      const options = {maxSearchMs: 1, maxNodes: 2, maxBytes: 3, focus, focusGoal: {kind, target: -0.25}};
      assert.equal(encodeAdvanceOptions(options).toString('hex'),
        '5647434e020008000100000000000000020000000300000000000000' + tag + '0000000000000000000000d0bf');
      assert.throws(() => encodeAdvanceOptions({...options, focusTolerance: 0}), /focusTolerance/);
      for (const target of [NaN, Infinity, -Infinity, -1 - Number.EPSILON, 1 + Number.EPSILON]) {
        assert.throws(() => encodeAdvanceOptions({...options, focusGoal: {kind, target}}), /target/);
      }
    }
  }
});

for (const threads of [1, testThreads(8)]) {
  test(`root goals resolve before caps and resume a width-converged session at ${threads}T`, {skip}, t => {
    for (const p2Wins of [false, true]) {
      const s = createNativeSession(winningBattle(p2Wins), {threads, tolerance: 2, enablePrior: false});
      t.after(() => s.close());
      const win: FocusGoal = p2Wins ? {kind: 'upperAtMost', target: -1} : {kind: 'lowerAtLeast', target: 1};
      const opposite: FocusGoal = p2Wins ? {kind: 'lowerAtLeast', target: -1 + Number.EPSILON / 2}
        : {kind: 'upperAtMost', target: 1 - Number.EPSILON / 2};
      let last = s.snapshot();
      for (const [focusGoal, limits, reason] of [
        [{kind: 'upperAtMost', target: 1}, {maxBytes: 1}, null],
        [{kind: 'lowerAtLeast', target: -1}, {maxNodes: 1}, null],
        [win, {maxNodes: 1}, 'max_nodes'],
        [opposite, {maxBytes: 1}, 'memory_limit'],
        [win, {focus: {kind: 'root'}, maxSearchMs: 1000}, null],
        [opposite, {maxBytes: 1}, 'stalled'],
        [win, {maxBytes: 1}, null],
        [undefined, {focusTolerance: 0}, null],
      ] as const) {
        const result = s.advance({focusGoal, ...limits});
        nested(last, result);
        assert.ok(result.rootConverged);
        assert.equal(result.stopReason, reason);
        assert.equal(result.focusSatisfied, reason === null);
        if (reason === 'stalled') assert.deepEqual([result.lowerBound, result.upperBound], [win.target, win.target]);
        last = result;
      }
      const before = s.snapshot();
      assert.throws(() => s.advance({focusGoal: win, focusTolerance: 0}), /focusTolerance/);
      assert.deepEqual(s.snapshot(), before);
    }
  });
}

for (const fixture of [trivialPriorityKO, leftoversThreeHKO, suckerPunchGame]) {
  test(`directional root publications enclose the exact ${fixture.name} solution at 1T and ${testThreads(8)}T`, {skip}, t => {
    const exact = new OneVsOneSolver().solve(fixture().battle).value;
    for (const threads of [1, testThreads(8)]) {
      const s = createNativeSession(fixture().battle, {threads, enablePrior: false, tolerance: 0.01});
      t.after(() => s.close());
      let last = s.snapshot();
      const check = (result: SnapshotResult) => {
        assert.ok(result.lowerBound <= exact && exact <= result.upperBound);
        assert.deepEqual(s.analyze().anomalies, []);
      };
      check(last);
      for (const maxNodes of [1, 4, 16, 64, 256, 4096, 100000]) {
        for (const kind of ['upperAtMost', 'lowerAtLeast'] as const) {
          const target = kind === 'upperAtMost' ? Math.min(1, exact + 0.005) : Math.max(-1, exact - 0.005);
          const result = s.advance({maxNodes, maxSearchMs: 1000, focusGoal: {kind, target}});
          nested(last, result);
          check(result);
          assert.equal(result.focusSatisfied, kind === 'upperAtMost' ? result.upperBound <= target : result.lowerBound >= target);
          last = result;
        }
        if (last.rootConverged) break;
      }
      const width = s.advance({maxSearchMs: 1000});
      nested(last, width);
      check(width);
      assert.ok(width.rootConverged && width.focusSatisfied);
    }
  });
}
