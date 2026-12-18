import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {test} from 'node:test';
import {difference, verifyWeights} from '../src/analysis/certificate-math';

const skip = !existsSync('dist/native/vgc_core.node') || !existsSync('native/vgc-core/target/release/vgc-sided');

test('an equilibrium can require mass on a set without requiring any particular action in it', async () => {
  const {groupInterval} = await import(resolve('scripts/vgc-sided-groups.mjs'));
  // Matching pennies, with two interchangeable columns for heads.
  const scores = [[1, 0, 1], [0, 1, 0]];
  const group = groupInterval(scores, 0.5, [0, 2]);
  assert.ok(group.lower <= 0.5 && group.lower > 0.499999);
  assert.ok(group.upper >= 0.5 && group.upper < 0.500001);
  for (const j of [0, 2]) {
    const action = groupInterval(scores, 0.5, [j]);
    assert.equal(action.lower, 0);
    assert.ok(action.upper >= 0.5 && action.upper < 0.500001);
  }
  const all = groupInterval(scores, 0.5, [0, 1, 2]);
  assert.deepEqual([all.lower, all.upper], [1, 1]);
});

test('a group witness uses one mixture and the unmodified scores against every deviation', async () => {
  const {groupInterval} = await import(resolve('scripts/vgc-sided-groups.mjs'));
  const scores = [[0, 1, 0], [0, 0, 1]];
  const {lower, included} = groupInterval(scores, 0.75, [0]);
  assert.ok(lower <= 0.5 && lower > 0.499999);
  const mix = verifyWeights(included.weights, scores.length);
  assert.ok(mix);
  const caps = scores[0].map((_, j) => difference(1, mix.expectation(scores.map(row => row[j]), false), true));
  assert.equal(included.inside, caps[0]);
  assert.equal(included.outside, Math.max(caps[1], caps[2]));
  const unknown = groupInterval([[0, 0], [0, 0]], 0.75, [1]);
  assert.deepEqual([unknown.lower, unknown.upper], [0, 1]);
  assert.throws(() => groupInterval(scores, 0.5, [3]));
});

test('adaptive proof checks every response to the proposed strategy on a different team', {skip}, t => {
  const dir = mkdtempSync(join(tmpdir(), 'vgc-sided-general-'));
  t.after(() => rmSync(dir, {recursive: true, force: true}));
  const file = join(dir, 'report.json');
  execFileSync(process.execPath, [
    'scripts/vgc-sided.mjs', '2698512543_r2', '--depth', '3', '--seconds', '60', '--out', file,
  ]);
  const {root, input, sides} = JSON.parse(readFileSync(file, 'utf8'));
  assert.ok(root.under10pp && root.upper < 0.1);
  for (const {side, stats, scores, witness} of sides) {
    assert.ok(stats.adaptive);
    assert.ok(scores.every(row => row.length === input.actions[1 - side].length));
    assert.equal(witness.replyScores.length, input.actions[1 - side].length);
    assert.equal(witness.guarantee, Math.min(...witness.replyScores));
  }
});

test('priority and focus fire certify opposite continuations against the same reply', {skip}, t => {
  const dir = mkdtempSync(join(tmpdir(), 'vgc-sided-focus-'));
  t.after(() => rmSync(dir, {recursive: true, force: true}));
  const file = join(dir, 'report.json');
  execFileSync(process.execPath, ['scripts/vgc-proof-input.mjs', '2699726408_r2', dir]);
  execFileSync(process.execPath, [
    'scripts/vgc-sided.mjs', '--prepared', dir, '--depth', '4', '--seconds', '60', '--out', file,
  ]);
  const {input, sides: [p1, p2]} = JSON.parse(readFileSync(file, 'utf8'));
  assert.deepEqual(input.actions.map((a: unknown[]) => a.length), [100, 96]);
  for (const side of [p1, p2]) {
    assert.ok(side.stats.finishingCalls > 0);
    assert.equal(side.witness.guarantee, Math.min(...side.witness.replyScores));
  }
  // Grassy Glide and Bitter Blade both target Kingambit. The partner can
  // remove Ceruledge with Aqua Jet (7), or leave it free by protecting (9).
  const attack = p1.scores[p1.rows.indexOf(7)];
  const focus = p2.scores[p2.rows.indexOf(24)];
  assert.ok(attack[24] > 0.95 && focus[9] > 0.95);
  assert.ok(attack[24] + focus[7] <= 1);
  assert.ok(p1.scores[p1.rows.indexOf(9)][24] + focus[9] <= 1);
  const out = join(dir, 'children');
  execFileSync(process.execPath, ['scripts/vgc-sided-branches.mjs', dir, file, out, '7', '35']);
  const {cells, states} = JSON.parse(readFileSync(join(out, 'cells.json'), 'utf8'));
  assert.equal(states, 25);
  assert.equal(cells.length, 1);
  const {outcomes} = cells[0];
  assert.ok(Math.abs(outcomes.reduce((sum: number, o: {prob: number}) => sum + o.prob, 0) - 1) < 1e-12);
  for (const {key} of outcomes) {
    const manifest = JSON.parse(readFileSync(join(out, key, 'manifest.json'), 'utf8'));
    assert.equal(manifest.stateSha256, key);
    assert.equal(manifest.contextSha256, input.contextSha256);
  }
});

test('prepared 2v2 verification reproduces every root score and binds the input files', {skip}, async t => {
  const dir = mkdtempSync(join(tmpdir(), 'vgc-sided-test-'));
  t.after(() => rmSync(dir, {recursive: true, force: true}));
  const key = '2700388082_r2';
  const run = (...args: string[]) => execFileSync(process.execPath, args, {stdio: 'pipe'});
  run('scripts/vgc-proof-input.mjs', key, dir);
  const solve = (tag: string, ...args: string[]) => {
    const file = join(dir, tag + '.json');
    run('scripts/vgc-sided.mjs', ...args, '--depth', '10', '--seconds', '60', '--out', file);
    return JSON.parse(readFileSync(file, 'utf8'));
  };
  const replay = solve('replay', key);
  const binary = solve('binary', '--prepared', dir);
  assert.ok(replay.root.width < 0.1);
  assert.deepEqual(binary.root, replay.root);
  for (const field of ['contextSha256', 'stateSha256', 'actionBytesSha256']) {
    assert.deepEqual(binary.input[field], replay.input[field]);
  }
  for (const i of [0, 1]) {
    const side = binary.sides[i];
    assert.ok(side.actionBytesVerified && side.stats.compact);
    assert.equal(side.stopReason, 'completed');
    assert.deepEqual(side.rows, replay.sides[i].rows);
    assert.deepEqual(side.scores, replay.sides[i].scores);
    assert.deepEqual(side.witness.replyScores, replay.sides[i].witness.replyScores);
    for (const a of side.witness.support) {
      assert.deepEqual(a.slots, replay.input.actions[i][a.index].slots);
    }
  }
  const queue = join(dir, 'ranked');
  run('scripts/vgc-sided-branches.mjs', dir, join(dir, 'binary.json'), queue, '--top', '1');
  const {root, cells, ranking} = JSON.parse(readFileSync(join(queue, 'cells.json'), 'utf8'));
  assert.deepEqual(root, binary.root);
  assert.deepEqual(ranking.root, root);
  assert.equal(cells.length, 1);
  const [first] = ranking.pairs;
  assert.deepEqual([cells[0].i, cells[0].j], [first.i, first.j]);
  const {divide} = await import(resolve('scripts/vgc-sided-branches.mjs'));
  const context = readFileSync(join(dir, 'ctx.bin')), state = readFileSync(join(dir, 'state.bin'));
  const branches = divide(context, state, binary.input, binary.sides);
  branches.merge(replay);
  assert.deepEqual(branches.plan().root, replay.sidedRoot);
  const other = {...binary.input, binarySha256: '0'.repeat(64)};
  assert.throws(() => branches.merge({...binary, input: other}), /Solver build mismatch/);
  assert.throws(() => branches.refine(first.i, first.j, [{input: other, root}]), /Solver build mismatch/);
  const stale = {...binary.input, addonSha256: '0'.repeat(64)};
  assert.throws(() => divide(context, state, stale, binary.sides), /Battle engine mismatch/);
  for (const pair of ranking.pairs) {
    assert.equal(pair.priority, Math.max(pair.upperGainPp, pair.lowerGainPp));
    assert.ok(pair.priority <= first.priority && pair.priority <= root.widthPp + 1e-8);
  }
  writeFileSync(join(dir, 'state.bin'), Buffer.alloc(1));
  assert.throws(() => solve('mixed', '--prepared', dir), /does not match manifest/);
});

test('an integer witness keeps even one unit of support and prices each reply in native order', async () => {
  const {certify} = await import(resolve('scripts/vgc-sided.mjs'));
  const actions = [3, 4].map(n => Array.from({length: n}, (_, index) => ({index, slots: [index]})));
  const scale = 2 ** 32, unit = 1 / scale;
  const matrix = {
    side: 0, rows: [2, 1, 0],
    scores: [[1, 0.5, 0.25 + unit / 2, 0], [0, 1, 0, 0.9], [0, 0.5 - unit / 2, 0.75 + unit / 2, 1]],
    witness: {weightUnits: [scale - 1, 0, 1], replyScores: [1 - unit, 0.5 - unit, 0.25, unit], guarantee: unit},
  };
  const proof = certify(matrix, actions);
  assert.deepEqual(proof.support, [
    {...actions[0][2], weight: 1 - unit, scores: matrix.scores[0]},
    {...actions[0][0], weight: unit, scores: matrix.scores[2]},
  ]);
  assert.deepEqual(proof.worstReplies, [actions[1][3]]);
  assert.deepEqual(proof.replyScores, matrix.witness.replyScores);
  assert.equal(proof.guarantee, unit);
  const changed = structuredClone(matrix);
  changed.witness.replyScores[1] = 0.5;
  assert.throws(() => certify(changed, actions), /reply scores/);
  const excess = structuredClone(matrix);
  excess.witness.weightUnits[1] = 1;
  assert.throws(() => certify(excess, actions), /strategy/);
  const pure = [0.3, 0.1, 0.1];
  const other = certify({
    side: 1, rows: [3], scores: [pure],
    witness: {weightUnits: [scale], replyScores: pure, guarantee: 0.1},
  }, actions);
  assert.deepEqual(other.replyScores, pure);
  assert.deepEqual(other.worstReplies, actions[0].slice(1));
});

test('parallel direct certificates reprice every reply with and without a sampled guide', {skip}, t => {
  const dir = mkdtempSync(join(tmpdir(), 'vgc-direct-'));
  t.after(() => rmSync(dir, {recursive: true, force: true}));
  execFileSync(process.execPath, ['scripts/vgc-proof-input.mjs', '2699726408_r2', dir]);
  for (const [requested, rollouts] of [[2, 0], [4, 0], [4, 16]]) {
    const file = join(dir, `direct-${requested}-${rollouts}.json`);
    execFileSync(process.execPath, [
      'scripts/vgc-sided.mjs', '--prepared', dir, '--direct', '--workers', String(requested), '--seed', '15',
      '--rollouts', String(rollouts), '--depth', '3', '--seconds', '4', '--out', file,
    ]);
    const {options, input, workers, threadsPerWorker, threads, sides, root, sidedRoot, timing} =
      JSON.parse(readFileSync(file, 'utf8'));
    assert.deepEqual([options.seed, workers, threadsPerWorker, threads], [15, 2, requested / 2, requested]);
    assert.equal(timing.prepareMs, timing.inputPrepareMs + timing.paired.prepareMs);
    assert.equal(timing.searchMs, timing.paired.searchMs);
    assert.ok(timing.sidedVerifyMs >= timing.paired.sidedVerifyMs);
    assert.ok(timing.totalMs >= timing.prepareMs + timing.searchMs + timing.sidedVerifyMs);
    for (const {side, stats, rows, scores, witness, elapsedMs} of sides) {
      assert.ok(stats.direct && stats.relaxedReplyPp && stats.transitions > 0);
      assert.equal(elapsedMs, stats.prepareMs + stats.searchMs);
      assert.equal(stats.horizon, 3);
      assert.equal(stats.rollouts, rollouts);
      assert.equal(stats.policySamples > 0, rollouts > 0);
      assert.ok(witness.support.length > 0 && scores.length === rows.length);
      assert.equal(witness.replyScores.length, input.actions[1 - side].length);
      assert.equal(witness.guarantee, Math.min(...witness.replyScores));
      const {weightUnits, weightScale} = witness;
      assert.equal(weightScale, 2 ** 32);
      const weights = weightUnits.map((w: number) => w / weightScale);
      const mix = verifyWeights(weights, rows.length);
      assert.ok(mix && !mix.normalized);
      assert.deepEqual(witness.support, weights.flatMap((weight: number, k: number) =>
        weight ? [{...input.actions[side][rows[k]], weight, scores: scores[k]}] : []));
      const pure = weights.indexOf(1);
      assert.deepEqual(witness.replyScores, input.actions[1 - side].map((_, j) => {
        if (pure >= 0) return scores[pure][j];
        const column = scores.map(row => Math.floor(row[j] * weightScale) / weightScale);
        return Math.floor(mix.expectation(column, false) * weightScale) / weightScale;
      }));
      assert.deepEqual(witness.worstReplies, input.actions[1 - side].filter((_, j) =>
        witness.replyScores[j] === witness.guarantee));
    }
    assert.deepEqual(root, sidedRoot);
    assert.equal(root.lower, sides[0].witness.guarantee);
    assert.equal(root.upper, difference(1, sides[1].witness.guarantee, true));
    assert.equal(root.width, difference(root.upper, root.lower, true));
    assert.ok(root.lower <= root.upper && root.upper <= 1);
    assert.equal(root.under10pp, root.width < 0.1);
  }
});

test('paired fallback reports two threads and keeps sided evidence separate from the native merge', {skip}, t => {
  const dir = mkdtempSync(join(tmpdir(), 'vgc-paired-merge-'));
  t.after(() => rmSync(dir, {recursive: true, force: true}));
  const file = join(dir, 'report.json');
  execFileSync(process.execPath, ['scripts/vgc-proof-input.mjs', '2699726408_r2', dir]);
  execFileSync(process.execPath, [
    'scripts/vgc-sided.mjs', '--prepared', dir, '--direct', '--workers', '4', '--depth', '1',
    '--seconds', '0.1', '--native-mib', '16', '--out', file,
  ]);
  const {threads, threadsPerWorker, sides, root, sidedRoot, native, merged, timing} =
    JSON.parse(readFileSync(file, 'utf8'));
  assert.deepEqual([threads, threadsPerWorker], [2, 1]);
  assert.ok(sides.every(s => s.stats.direct === false && s.witness.weightScale === 2 ** 32));
  assert.equal(native.limits.maxBytes, 16 * 1024 ** 2);
  assert.equal(timing.searchMs, timing.paired.searchMs + native.advanceSearchMs);
  assert.equal(root.lower, Math.max(sidedRoot.lower, merged.root.lower));
  assert.equal(root.upper, Math.min(sidedRoot.upper, merged.root.upper));
  const out = join(dir, 'children');
  // Use the same small export as the focus-fire test, independently of the support size.
  execFileSync(process.execPath, ['scripts/vgc-sided-branches.mjs', dir, file, out, '7', '35']);
  const branches = JSON.parse(readFileSync(join(out, 'cells.json'), 'utf8'));
  assert.deepEqual(branches.root, sidedRoot);
  for (const {side, witness} of sides) {
    const other = sides[1 - side].witness;
    const tight = other.replyScores.flatMap((v, i) => v <= other.guarantee + 1e-8 ? [i] : []);
    assert.deepEqual(branches.focus[side], [...new Set([...witness.support.map(a => a.index), ...tight])]);
  }
});

test('native paired output can be checked against the input and all root deviations', {skip}, t => {
  const dir = mkdtempSync(join(tmpdir(), 'vgc-pair-'));
  t.after(() => rmSync(dir, {recursive: true, force: true}));
  const file = join(dir, 'report.json');
  const input = 'native/vgc-core/tests/fixtures/2699726408_r2';
  const bytes = execFileSync('native/vgc-core/target/release/vgc-sided', [
    join(input, 'ctx.bin'), join(input, 'state.bin'), 'both', '3', '2000', '--direct', '16', '42', '--parallel',
    '--target-pp', '99',
  ]);
  const report = JSON.parse(bytes.toString());
  assert.equal(report.threads, 4);
  assert.equal(report.targetPp, 99);
  if (report.sides[0].stopReason === 'target') assert.ok(report.root.width < 0.99);
  assert.equal(report.weightScale, 2 ** 32);
  writeFileSync(file, bytes);
  const verify = () => execFileSync(process.execPath, [
    'scripts/vgc-sided-verify.mjs', input, file,
  ], {encoding: 'utf8', stdio: 'pipe'});
  const checked = JSON.parse(verify());
  assert.deepEqual(checked.counts, [100, 96]);
  assert.ok(checked.lower >= report.root.lower && checked.upper <= report.root.upper);
  const {weightUnits} = report.witnesses[0];
  assert.equal(weightUnits.reduce((v: number, w: number) => v + w, 0), report.weightScale);
  const detached = structuredClone(report);
  detached.witnesses[0].guarantee = 0;
  detached.witnesses[0].replyScores.fill(0);
  if (report.witnesses[0].replyScores.every((s: number) => s === 0)) {
    detached.root.lower = '0';
  }
  writeFileSync(file, JSON.stringify(detached));
  assert.throws(verify);
  weightUnits[0]++;
  writeFileSync(file, JSON.stringify(report));
  assert.throws(verify);
});

test('benchmark checks every seed in a fresh process and includes the extra root check', {skip}, t => {
  const temp = mkdtempSync(join(tmpdir(), 'vgc-sided-bench-'));
  t.after(() => rmSync(temp, {recursive: true, force: true}));
  const input = 'native/vgc-core/tests/fixtures/2699726408_r2';
  const out = join(temp, 'results');
  const args = ['scripts/vgc-sided-bench/run.mjs', '--prepared', input, '--out', out,
    '--depth', '3', '--ms', '30', '--workers', '4', '--seeds', '0,1', '--rollouts', '8', '--target-pp', '10'];
  execFileSync(process.execPath, args);
  const {counts, results, inputs} = JSON.parse(readFileSync(join(out, 'summary.json'), 'utf8'));
  assert.equal(counts.error, 0);
  assert.equal(counts.met + counts.miss, 2);
  assert.equal(results.length, 2);
  assert.match(inputs[0].stateSha256, /^[a-f0-9]{64}$/);
  for (const [i, run] of results.entries()) {
    const report = JSON.parse(readFileSync(join(out, run.report), 'utf8'));
    assert.equal(run.seed, i);
    assert.equal(run.threads, 4);
    assert.deepEqual(run.root, report.root);
    assert.equal(run.status, report.root.width < 0.1 ? 'met' : 'miss');
    assert.ok(run.repriced.lower >= report.root.lower && run.repriced.upper <= report.root.upper);
    assert.ok(run.totalMs >= run.wallMs + run.repriceMs && run.repriceMs >= 0);
  }
});

test('paired stopping requires both directions and a valid percentage threshold', {skip}, () => {
  const input = 'native/vgc-core/tests/fixtures/2699726408_r2';
  for (const [who, goal] of [['both', '0'], ['both', '101'], ['0', '10']]) {
    assert.throws(() => execFileSync('native/vgc-core/target/release/vgc-sided', [
      join(input, 'ctx.bin'), join(input, 'state.bin'), who, '3', '20', '--direct', '--target-pp', goal,
    ], {stdio: 'pipe'}), /paired direct proof/);
  }
});
