import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {dirname, join, resolve} from 'node:path';

assert(Number(process.versions.node.split('.')[0]) >= 24, 'Node.js 24+ required');

export const sha = bytes => createHash('sha256').update(bytes).digest('hex');
export const json = data => Buffer.from(JSON.stringify(data, null, 2) + '\n');

export function outputDirectory(out) {
  assert(out, 'Expected --out DIR');
  return resolve(out);
}

// Assemble the whole batch first. Only a new directory may be published,
// and index.json is the final completion marker. Checking never writes.
export function emitBatch(dir, check, inputs, index) {
  function emit(path, bytes) {
    if (check) assert(readFileSync(path).equals(bytes), 'Mismatch ' + path);
    else writeFileSync(path, bytes, {flag: 'wx'});
  }

  if (!check) {
    mkdirSync(dirname(dir), {recursive: true});
    mkdirSync(dir);
  }
  for (const {path, ctxBuf, stateBuf, manifestBytes} of inputs) {
    const target = join(dir, path);
    if (!check) mkdirSync(target, {recursive: true});
    emit(join(target, 'ctx.bin'), ctxBuf);
    emit(join(target, 'state.bin'), stateBuf);
    emit(join(target, 'manifest.json'), manifestBytes);
  }
  emit(join(dir, 'index.json'), index);
}
