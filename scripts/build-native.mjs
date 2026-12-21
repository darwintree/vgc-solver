#!/usr/bin/env node
import {spawnSync} from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const repoRoot = path.resolve(import.meta.dirname, '..');
const crateDir = path.join(repoRoot, 'native', 'vgc-core');
const manifestPath = path.join(crateDir, 'Cargo.toml');
const outDir = path.join(repoRoot, 'dist', 'native');
const outPath = path.join(outDir, 'vgc_core.node');
const profileFlag = process.argv.slice(2).find(arg => arg.startsWith('--profile='));
const targetFlag = process.argv.slice(2).find(arg => arg.startsWith('--target-dir='));
const profile = profileFlag ? profileFlag.slice('--profile='.length) : 'release';
if (!/^[A-Za-z0-9_-]+$/.test(profile)) {
  throw new Error(`Invalid Cargo profile: ${profile}`);
}
const targetDirValue = targetFlag?.slice('--target-dir='.length) || process.env.VGC_CARGO_TARGET_DIR;
const targetDir = targetDirValue && path.resolve(crateDir, targetDirValue);

function libFileName() {
  if (process.platform === 'darwin') return 'libvgc_core.dylib';
  if (process.platform === 'win32') return 'vgc_core.dll';
  return 'libvgc_core.so';
}

function runCargo(extraArgs) {
  return spawnSync(
    'cargo',
    ['build', '--profile', profile, '--manifest-path', manifestPath,
      ...(targetDir ? ['--target-dir', targetDir] : []), ...extraArgs],
    {cwd: crateDir, stdio: 'inherit'}
  );
}

console.log(`[build-native] Building ${path.relative(repoRoot, manifestPath)} (${profile})...`);
let res = runCargo(['--offline']);
if (res.status !== 0) {
  console.log('[build-native] Offline build did not succeed; retrying online...');
  res = runCargo([]);
}
if (res.status !== 0) {
  process.exit(res.status ?? 1);
}

const builtLib = path.join(targetDir || path.join(crateDir, 'target'), profile, libFileName());
if (!fs.existsSync(builtLib)) {
  console.error(`[build-native] Expected compiled library at ${builtLib}`);
  process.exit(1);
}

fs.mkdirSync(outDir, {recursive: true});
if (fs.existsSync(outPath)) {
  fs.unlinkSync(outPath);
}
fs.copyFileSync(builtLib, outPath);
console.log(`[build-native] Copied ${path.relative(repoRoot, builtLib)} -> ${path.relative(repoRoot, outPath)}`);
