import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {test} from 'node:test';

const skip = !existsSync('dist/native/vgc_core.node') || !existsSync('native/vgc-core/target/release/vgc-sided');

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

test('prepared 2v2 verification reproduces every root score and binds the input files', {skip}, t => {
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
  writeFileSync(join(dir, 'state.bin'), Buffer.alloc(1));
  assert.throws(() => solve('mixed', '--prepared', dir), /does not match manifest/);
});
