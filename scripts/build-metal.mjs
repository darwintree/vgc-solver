#!/usr/bin/env node
import {execFileSync} from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

if (process.platform !== 'darwin') {
  console.log('[build-metal] Skipping Metal native addon build on non-macOS platform:', process.platform);
  process.exit(0);
}

const repoRoot = path.resolve(import.meta.dirname, '..');
const srcPath = path.join(repoRoot, 'native', 'metal', 'metal_backend.mm');
const outDir = path.join(repoRoot, 'dist', 'native');
const outPath = path.join(outDir, 'metal_backend.node');

const nodePrefix = process.config?.variables?.node_prefix;
const candidateIncludeDirs = [
  nodePrefix ? path.join(nodePrefix, 'include', 'node') : null,
  path.join(path.dirname(path.dirname(process.execPath)), 'include', 'node'),
  '/opt/homebrew/include/node',
  '/usr/local/include/node',
].filter(Boolean);

const nodeIncludeDir = candidateIncludeDirs.find(d => fs.existsSync(path.join(d, 'node_api.h')));
if (!nodeIncludeDir) {
  console.error('[build-metal] Could not find node_api.h in:', candidateIncludeDirs);
  process.exit(1);
}

fs.mkdirSync(outDir, {recursive: true});

const args = [
  '-std=c++17',
  '-O3',
  '-fobjc-arc',
  '-bundle',
  '-undefined',
  'dynamic_lookup',
  `-I${nodeIncludeDir}`,
  '-DNAPI_VERSION=8',
  srcPath,
  '-framework',
  'Metal',
  '-framework',
  'Foundation',
  '-o',
  outPath,
];

console.log(`[build-metal] Compiling ${path.relative(repoRoot, srcPath)} -> ${path.relative(repoRoot, outPath)}`);
execFileSync('clang++', args, {stdio: 'inherit'});
console.log('[build-metal] Done.');
