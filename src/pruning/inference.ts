import * as fs from 'node:fs';
import * as path from 'node:path';
import type {SideAction, SlotAction} from '../engine/types';
import {
  ACTION_FEATURE_DIM,
  ENTITY_COUNT,
  ENTITY_FEATURE_DIM,
  FEATURE_SCHEMA_VERSION,
  PROXY_SIGNAL_DIM,
  type ActionPruningModel,
  type ActionPruningPrediction,
  type ExtractedFeatures,
} from './features';
import {DEFAULT_TACTICAL_VIEWS} from './signals';

export interface PrunerWeightTensorEntry {
  shape: number[];
  offsetBytes: number;
  length: number;
}

export interface PrunerWeightManifest {
  format: 'vgc-pruner-v1' | 'vgc-pruner-v2';
  schemaVersion: number;
  entityCount: number;
  entityDim: number;
  actionDim: number;
  signalDim: number;
  signalNames: readonly string[];
  hiddenDim: number;
  numHeads: number;
  ffnDim: number;
  hasSignalHead?: boolean;
  hasPruneHead: boolean;
  pruneHiddenDim: number;
  weightsFile: string;
  tensors: Record<string, PrunerWeightTensorEntry>;
}

export interface PruningSignalsAndScores {
  readonly signals: Float32Array;
  readonly pruneScores: Float32Array | null;
}

export interface PruningBackend extends ActionPruningModel {
  readonly kind: 'float32' | 'onnx';
  readonly hasSignalHead: boolean;
  readonly hasPruneHead: boolean;
  readonly manifest: PrunerWeightManifest;
  predictSignalsAndScores(features: ExtractedFeatures): PruningSignalsAndScores;
}

export interface PruningBackendConfig {
  kind: 'float32' | 'onnx';
  modelPath: string;
}

interface ParsedPrunerTensors {
  entityMean: Float32Array;
  entityInvStd: Float32Array;
  actionMean: Float32Array;
  actionInvStd: Float32Array;
  signalMean: Float32Array | null;
  signalStd: Float32Array | null;
  eInW: Float32Array;
  eInB: Float32Array;
  ln1G: Float32Array;
  ln1B: Float32Array;
  qW: Float32Array;
  qB: Float32Array;
  kW: Float32Array;
  kB: Float32Array;
  vW: Float32Array;
  vB: Float32Array;
  oW: Float32Array;
  oB: Float32Array;
  ln2G: Float32Array;
  ln2B: Float32Array;
  ff1W: Float32Array;
  ff1B: Float32Array;
  ff2W: Float32Array;
  ff2B: Float32Array;
  lnOutG: Float32Array;
  lnOutB: Float32Array;
  poolW: Float32Array;
  poolB: Float32Array;
  filmGW: Float32Array;
  filmGB: Float32Array;
  filmBW: Float32Array;
  filmBB: Float32Array;
  aInW: Float32Array;
  aInB: Float32Array;
  lnA1G: Float32Array;
  lnA1B: Float32Array;
  aH1W: Float32Array;
  aH1B: Float32Array;
  lnA2G: Float32Array;
  lnA2B: Float32Array;
  sigW: Float32Array | null;
  sigB: Float32Array | null;
  p1W: Float32Array | null;
  p1B: Float32Array | null;
  p2W: Float32Array | null;
  p2B: Float32Array | null;
}

const LAYER_NORM_EPS = 1e-5;
const STD_MIN = 1e-5;
const NATURAL_SCALE_FLOORS: readonly [number, number, number, number, number] = [
  0.25,
  0.20,
  0.15,
  0.15,
  0.25,
];

function pad4(n: number): number {
  return (n + 3) & ~3;
}

type SimdMatvecFn = (
  xPtr: number,
  wPtr: number,
  bPtr: number,
  outPtr: number,
  inBytesAligned16: number,
  outDim: number
) => void;

interface SimdKernelInstance {
  memory: WebAssembly.Memory;
  f32: Float32Array;
  matvec: SimdMatvecFn;
}

/**
 * Builds a minimal synchronous WebAssembly SIMD (`f32x4`) 4-row-tiled matvec module:
 * out[o] = b[o] + dot(x[0..inDim-1], W[o, 0..inDim-1]) where input & weight rows are 0-padded to a multiple of 4 floats.
 */
function buildSimdMatvecWasmBytes(): Uint8Array {
  const bytes: number[] = [];
  const push = (...a: number[]) => bytes.push(...a);
  const uleb = (n: number) => {
    let v = n >>> 0;
    do {
      let b = v & 0x7f;
      v >>>= 7;
      if (v) b |= 0x80;
      bytes.push(b);
    } while (v);
  };
  const pushSec = (id: number, body: number[]) => {
    push(id);
    uleb(body.length);
    push(...body);
  };
  const pushStr = (arr: number[], s: string) => {
    arr.push(s.length);
    for (let i = 0; i < s.length; i++) arr.push(s.charCodeAt(i));
  };

  // WASM magic + version
  push(0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00);
  // Section 1 (Type): (i32, i32, i32, i32, i32, i32) -> ()
  pushSec(0x01, [0x01, 0x60, 0x06, 0x7f, 0x7f, 0x7f, 0x7f, 0x7f, 0x7f, 0x00]);
  // Section 2 (Import): ("env", "mem", memory min=1 page)
  const imp: number[] = [0x01];
  pushStr(imp, 'env');
  pushStr(imp, 'mem');
  imp.push(0x02, 0x00, 0x01);
  pushSec(0x02, imp);
  // Section 3 (Function): func 0 has type 0
  pushSec(0x03, [0x01, 0x00]);

  // Section 7 (Export): func 0 as "matvec"
  const exp: number[] = [0x01];
  pushStr(exp, 'matvec');
  exp.push(0x00, 0x00);
  pushSec(0x07, exp);

  // Code section:
  // params: 0=xPtr, 1=wPtr, 2=bPtr, 3=outPtr, 4=inBytes(mult 16), 5=outDim
  // locals: 6=o(i32), 7=j(i32), 8=w0(i32), 9=w1(i32), 10=w2(i32), 11=w3(i32), 12=limit4(i32)
  //         13=a0(v128), 14=a1(v128), 15=a2(v128), 16=a3(v128), 17=xv(v128)
  const fn: number[] = [];
  const fp = (...a: number[]) => fn.push(...a);
  fp(0x02, 0x07, 0x7f, 0x05, 0x7b);

  // limit4 = outDim & -4
  fp(0x20, 0x05, 0x41, 0x7c, 0x71, 0x21, 0x0c);
  // o = 0
  fp(0x41, 0x00, 0x21, 0x06);

  const zeroV = [0xfd, 0x0c, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

  // 4-row outer loop
  fp(0x02, 0x40, 0x03, 0x40);
  fp(0x20, 0x06, 0x20, 0x0c, 0x4f, 0x0d, 0x01); // if o >= limit4 break
  fp(...zeroV, 0x21, 0x0d, ...zeroV, 0x21, 0x0e, ...zeroV, 0x21, 0x0f, ...zeroV, 0x21, 0x10);
  fp(0x20, 0x01, 0x20, 0x06, 0x20, 0x04, 0x6c, 0x6a, 0x22, 0x08);
  fp(0x20, 0x04, 0x6a, 0x22, 0x09);
  fp(0x20, 0x04, 0x6a, 0x22, 0x0a);
  fp(0x20, 0x04, 0x6a, 0x21, 0x0b);

  // j = 0
  fp(0x41, 0x00, 0x21, 0x07);
  fp(0x02, 0x40, 0x03, 0x40);
  fp(0x20, 0x07, 0x20, 0x04, 0x4f, 0x0d, 0x01);
  fp(0x20, 0x00, 0x20, 0x07, 0x6a, 0xfd, 0x00, 0x02, 0x00, 0x21, 0x11);
  fp(0x20, 0x0d, 0x20, 0x11, 0x20, 0x08, 0x20, 0x07, 0x6a, 0xfd, 0x00, 0x02, 0x00, 0xfd, 0xe6, 0x01, 0xfd, 0xe4, 0x01, 0x21, 0x0d);
  fp(0x20, 0x0e, 0x20, 0x11, 0x20, 0x09, 0x20, 0x07, 0x6a, 0xfd, 0x00, 0x02, 0x00, 0xfd, 0xe6, 0x01, 0xfd, 0xe4, 0x01, 0x21, 0x0e);
  fp(0x20, 0x0f, 0x20, 0x11, 0x20, 0x0a, 0x20, 0x07, 0x6a, 0xfd, 0x00, 0x02, 0x00, 0xfd, 0xe6, 0x01, 0xfd, 0xe4, 0x01, 0x21, 0x0f);
  fp(0x20, 0x10, 0x20, 0x11, 0x20, 0x0b, 0x20, 0x07, 0x6a, 0xfd, 0x00, 0x02, 0x00, 0xfd, 0xe6, 0x01, 0xfd, 0xe4, 0x01, 0x21, 0x10);
  fp(0x20, 0x07, 0x41, 0x10, 0x6a, 0x21, 0x07, 0x0c, 0x00, 0x0b, 0x0b);

  for (let r = 0; r < 4; r++) {
    const aLocal = 0x0d + r;
    const byteOff = r * 4;
    fp(0x20, 0x03, 0x20, 0x06, 0x41, 0x02, 0x74, 0x6a);
    fp(0x20, 0x02, 0x20, 0x06, 0x41, 0x02, 0x74, 0x6a, 0x2a, 0x02, byteOff);
    fp(0x20, aLocal, 0xfd, 0x1f, 0x00, 0x92);
    fp(0x20, aLocal, 0xfd, 0x1f, 0x01, 0x92);
    fp(0x20, aLocal, 0xfd, 0x1f, 0x02, 0x92);
    fp(0x20, aLocal, 0xfd, 0x1f, 0x03, 0x92);
    fp(0x38, 0x02, byteOff);
  }
  fp(0x20, 0x06, 0x41, 0x04, 0x6a, 0x21, 0x06, 0x0c, 0x00, 0x0b, 0x0b);

  // Tail 1-row loop
  fp(0x02, 0x40, 0x03, 0x40);
  fp(0x20, 0x06, 0x20, 0x05, 0x4f, 0x0d, 0x01);
  fp(...zeroV, 0x21, 0x0d);
  fp(0x20, 0x01, 0x20, 0x06, 0x20, 0x04, 0x6c, 0x6a, 0x21, 0x08);
  fp(0x41, 0x00, 0x21, 0x07);
  fp(0x02, 0x40, 0x03, 0x40);
  fp(0x20, 0x07, 0x20, 0x04, 0x4f, 0x0d, 0x01);
  fp(0x20, 0x0d);
  fp(0x20, 0x00, 0x20, 0x07, 0x6a, 0xfd, 0x00, 0x02, 0x00);
  fp(0x20, 0x08, 0x20, 0x07, 0x6a, 0xfd, 0x00, 0x02, 0x00);
  fp(0xfd, 0xe6, 0x01, 0xfd, 0xe4, 0x01, 0x21, 0x0d);
  fp(0x20, 0x07, 0x41, 0x10, 0x6a, 0x21, 0x07, 0x0c, 0x00, 0x0b, 0x0b);
  fp(0x20, 0x03, 0x20, 0x06, 0x41, 0x02, 0x74, 0x6a);
  fp(0x20, 0x02, 0x20, 0x06, 0x41, 0x02, 0x74, 0x6a, 0x2a, 0x02, 0x00);
  fp(0x20, 0x0d, 0xfd, 0x1f, 0x00, 0x92);
  fp(0x20, 0x0d, 0xfd, 0x1f, 0x01, 0x92);
  fp(0x20, 0x0d, 0xfd, 0x1f, 0x02, 0x92);
  fp(0x20, 0x0d, 0xfd, 0x1f, 0x03, 0x92);
  fp(0x38, 0x02, 0x00);
  fp(0x20, 0x06, 0x41, 0x01, 0x6a, 0x21, 0x06, 0x0c, 0x00, 0x0b, 0x0b);

  fp(0x0b);

  const codeBody: number[] = [0x01];
  let fnLen = fn.length;
  do {
    let b = fnLen & 0x7f;
    fnLen >>>= 7;
    if (fnLen) b |= 0x80;
    codeBody.push(b);
  } while (fnLen);
  codeBody.push(...fn);
  pushSec(0x0a, codeBody);

  return new Uint8Array(bytes);
}

let cachedSimdModule: WebAssembly.Module | null = null;
let simdSupported: boolean | null = null;

function tryCreateSimdKernel(requiredBytes: number): SimdKernelInstance | null {
  if (simdSupported === false) return null;
  try {
    if (!cachedSimdModule) {
      cachedSimdModule = new WebAssembly.Module(buildSimdMatvecWasmBytes() as BufferSource);
    }
    const pages = Math.max(16, Math.ceil(requiredBytes / 65536));
    const memory = new WebAssembly.Memory({initial: pages});
    const inst = new WebAssembly.Instance(cachedSimdModule, {env: {mem: memory}});
    simdSupported = true;
    return {
      memory,
      f32: new Float32Array(memory.buffer),
      matvec: inst.exports.matvec as SimdMatvecFn,
    };
  } catch {
    simdSupported = false;
    return null;
  }
}

function shapesEqual(actual: unknown, expected: readonly number[]): boolean {
  if (!Array.isArray(actual) || actual.length !== expected.length) return false;
  for (let i = 0; i < expected.length; i++) {
    if (actual[i] !== expected[i]) return false;
  }
  return true;
}

function readTensorFloat32LE(
  manifest: PrunerWeightManifest,
  view: DataView,
  byteLength: number,
  name: string,
  expectedShape: readonly number[]
): Float32Array {
  const entry = manifest.tensors[name];
  if (!entry || typeof entry !== 'object') {
    throw new Error(`Missing required tensor "${name}" in ${manifest.format} manifest`);
  }
  if (!shapesEqual(entry.shape, expectedShape)) {
    throw new Error(
      `Tensor "${name}" shape mismatch: expected [${expectedShape.join(', ')}], got [${Array.isArray(entry.shape) ? entry.shape.join(', ') : String(entry.shape)}]`
    );
  }
  const expectedLength = expectedShape.reduce((acc, dim) => acc * dim, 1);
  if (entry.length !== expectedLength) {
    throw new Error(
      `Tensor "${name}" length mismatch: expected ${expectedLength}, got ${entry.length}`
    );
  }
  if (!Number.isInteger(entry.offsetBytes) || entry.offsetBytes < 0 || entry.offsetBytes % 4 !== 0) {
    throw new Error(
      `Tensor "${name}" invalid offsetBytes (${entry.offsetBytes}): must be non-negative multiple of 4`
    );
  }
  const endByte = entry.offsetBytes + expectedLength * 4;
  if (endByte > byteLength) {
    throw new Error(
      `Tensor "${name}" exceeds binary buffer bounds: end=${endByte} > byteLength=${byteLength}`
    );
  }

  const out = new Float32Array(expectedLength);
  for (let i = 0; i < expectedLength; i++) {
    const val = view.getFloat32(entry.offsetBytes + i * 4, true);
    if (!Number.isFinite(val)) {
      throw new Error(`Tensor "${name}" contains non-finite value at index ${i}: ${val}`);
    }
    out[i] = val;
  }
  return out;
}

function validateAndParseWeights(
  manifest: PrunerWeightManifest,
  weightsData: Uint8Array | ArrayBuffer
): ParsedPrunerTensors {
  if (!manifest || typeof manifest !== 'object') {
    throw new Error('Invalid manifest: expected object');
  }
  if (manifest.format !== 'vgc-pruner-v1' && manifest.format !== 'vgc-pruner-v2') {
    throw new Error(
      `Unsupported manifest format "${String((manifest as any).format)}": expected "vgc-pruner-v1" or "vgc-pruner-v2"`
    );
  }
  const isV2 = manifest.format === 'vgc-pruner-v2';
  const hasSignalHead = isV2
    ? (manifest.hasSignalHead ?? false)
    : (manifest.hasSignalHead ?? true);

  if (manifest.schemaVersion !== FEATURE_SCHEMA_VERSION) {
    throw new Error(
      `Schema version mismatch: expected ${FEATURE_SCHEMA_VERSION}, got ${manifest.schemaVersion}`
    );
  }
  if (manifest.entityCount !== ENTITY_COUNT) {
    throw new Error(`entityCount mismatch: expected ${ENTITY_COUNT}, got ${manifest.entityCount}`);
  }
  if (manifest.entityDim !== ENTITY_FEATURE_DIM) {
    throw new Error(`entityDim mismatch: expected ${ENTITY_FEATURE_DIM}, got ${manifest.entityDim}`);
  }
  if (manifest.actionDim !== ACTION_FEATURE_DIM) {
    throw new Error(`actionDim mismatch: expected ${ACTION_FEATURE_DIM}, got ${manifest.actionDim}`);
  }
  if (isV2) {
    if (hasSignalHead) {
      throw new Error('vgc-pruner-v2 manifest must have hasSignalHead=false');
    }
    if (manifest.signalDim !== 0) {
      throw new Error(`vgc-pruner-v2 signalDim mismatch: expected 0, got ${manifest.signalDim}`);
    }
    if (!Array.isArray(manifest.signalNames) || manifest.signalNames.length !== 0) {
      throw new Error('vgc-pruner-v2 signalNames must be an empty array');
    }
    if (manifest.hasPruneHead !== true) {
      throw new Error('vgc-pruner-v2 manifest requires hasPruneHead=true');
    }
  } else {
    if (!hasSignalHead) {
      throw new Error('vgc-pruner-v1 manifest requires hasSignalHead=true');
    }
    if (manifest.signalDim !== PROXY_SIGNAL_DIM) {
      throw new Error(`signalDim mismatch: expected ${PROXY_SIGNAL_DIM}, got ${manifest.signalDim}`);
    }
    if (!Array.isArray(manifest.signalNames) || manifest.signalNames.length !== manifest.signalDim) {
      throw new Error(`signalNames must be an array of length ${manifest.signalDim}`);
    }
  }

  const D = manifest.hiddenDim;
  const H = manifest.numHeads;
  const F = manifest.ffnDim;
  const P = manifest.pruneHiddenDim;
  if (!Number.isInteger(D) || D <= 0) {
    throw new Error(`Invalid hiddenDim: ${D}`);
  }
  if (!Number.isInteger(H) || H <= 0 || D % H !== 0) {
    throw new Error(`Invalid numHeads (${H}) for hiddenDim (${D}): hiddenDim must be divisible by numHeads`);
  }
  if (!Number.isInteger(F) || F <= 0) {
    throw new Error(`Invalid ffnDim: ${F}`);
  }
  if (typeof manifest.hasPruneHead !== 'boolean') {
    throw new Error(`Invalid hasPruneHead flag: ${String(manifest.hasPruneHead)}`);
  }
  if (manifest.hasPruneHead) {
    if (!Number.isInteger(P) || P <= 0) {
      throw new Error(`Invalid pruneHiddenDim (${P}) when hasPruneHead=true`);
    }
  } else if (!Number.isInteger(P) || P < 0) {
    throw new Error(`Invalid pruneHiddenDim (${P})`);
  }
  if (typeof manifest.weightsFile !== 'string' || manifest.weightsFile.length === 0) {
    throw new Error('Manifest weightsFile must be a non-empty relative path');
  }
  if (!manifest.tensors || typeof manifest.tensors !== 'object') {
    throw new Error('Manifest tensors map is missing');
  }

  const bytes = weightsData instanceof Uint8Array ? weightsData : new Uint8Array(weightsData);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const E = manifest.entityDim;
  const A = manifest.actionDim;
  const S = manifest.signalDim;

  const read = (name: string, shape: readonly number[]): Float32Array =>
    readTensorFloat32LE(manifest, view, bytes.byteLength, name, shape);

  const entityMean = read('entity_mean', [E]);
  const entityStdRaw = read('entity_std', [E]);
  const actionMean = read('action_mean', [A]);
  const actionStdRaw = read('action_std', [A]);
  const signalMean = hasSignalHead ? read('signal_mean', [S]) : null;
  const signalStd = hasSignalHead ? read('signal_std', [S]) : null;

  const entityInvStd = new Float32Array(E);
  for (let i = 0; i < E; i++) {
    entityInvStd[i] = 1 / (entityStdRaw[i] >= STD_MIN ? entityStdRaw[i] : STD_MIN);
  }
  const actionInvStd = new Float32Array(A);
  for (let i = 0; i < A; i++) {
    actionInvStd[i] = 1 / (actionStdRaw[i] >= STD_MIN ? actionStdRaw[i] : STD_MIN);
  }

  const pInDim = hasSignalHead ? D + S : D;

  return {
    entityMean,
    entityInvStd,
    actionMean,
    actionInvStd,
    signalMean,
    signalStd,
    eInW: read('e_in_w', [D, E]),
    eInB: read('e_in_b', [D]),
    ln1G: read('ln1_g', [D]),
    ln1B: read('ln1_b', [D]),
    qW: read('q_w', [D, D]),
    qB: read('q_b', [D]),
    kW: read('k_w', [D, D]),
    kB: read('k_b', [D]),
    vW: read('v_w', [D, D]),
    vB: read('v_b', [D]),
    oW: read('o_w', [D, D]),
    oB: read('o_b', [D]),
    ln2G: read('ln2_g', [D]),
    ln2B: read('ln2_b', [D]),
    ff1W: read('ff1_w', [F, D]),
    ff1B: read('ff1_b', [F]),
    ff2W: read('ff2_w', [D, F]),
    ff2B: read('ff2_b', [D]),
    lnOutG: read('ln_out_g', [D]),
    lnOutB: read('ln_out_b', [D]),
    poolW: read('pool_w', [D, 3 * D]),
    poolB: read('pool_b', [D]),
    filmGW: read('film_g_w', [D, D]),
    filmGB: read('film_g_b', [D]),
    filmBW: read('film_b_w', [D, D]),
    filmBB: read('film_b_b', [D]),
    aInW: read('a_in_w', [D, A]),
    aInB: read('a_in_b', [D]),
    lnA1G: read('ln_a1_g', [D]),
    lnA1B: read('ln_a1_b', [D]),
    aH1W: read('a_h1_w', [D, D]),
    aH1B: read('a_h1_b', [D]),
    lnA2G: read('ln_a2_g', [D]),
    lnA2B: read('ln_a2_b', [D]),
    sigW: hasSignalHead ? read('sig_w', [S, D]) : null,
    sigB: hasSignalHead ? read('sig_b', [S]) : null,
    p1W: manifest.hasPruneHead ? read('p1_w', [P, pInDim]) : null,
    p1B: manifest.hasPruneHead ? read('p1_b', [P]) : null,
    p2W: manifest.hasPruneHead ? read('p2_w', [1, P]) : null,
    p2B: manifest.hasPruneHead ? read('p2_b', [1]) : null,
  };
}

function jsMatVec4Row(
  x: Float32Array,
  xOff: number,
  w: Float32Array,
  b: Float32Array,
  out: Float32Array,
  outOff: number,
  inStride: number,
  inDim: number,
  outDim: number
): void {
  let o = 0;
  for (; o + 3 < outDim; o += 4) {
    const w0 = o * inStride;
    const w1 = w0 + inStride;
    const w2 = w1 + inStride;
    const w3 = w2 + inStride;
    let s0 = b[o];
    let s1 = b[o + 1];
    let s2 = b[o + 2];
    let s3 = b[o + 3];
    for (let j = 0; j < inDim; j++) {
      const xv = x[xOff + j];
      s0 += xv * w[w0 + j];
      s1 += xv * w[w1 + j];
      s2 += xv * w[w2 + j];
      s3 += xv * w[w3 + j];
    }
    out[outOff + o] = s0;
    out[outOff + o + 1] = s1;
    out[outOff + o + 2] = s2;
    out[outOff + o + 3] = s3;
  }
  for (; o < outDim; o++) {
    const wOff = o * inStride;
    let sum = b[o];
    for (let j = 0; j < inDim; j++) {
      sum += x[xOff + j] * w[wOff + j];
    }
    out[outOff + o] = sum;
  }
}

function layerNormVec(
  x: Float32Array,
  xOff: number,
  g: Float32Array,
  b: Float32Array,
  out: Float32Array,
  outOff: number,
  dim: number
): void {
  const invDim = 1 / dim;
  let mean = 0;
  for (let d = 0; d < dim; d++) mean += x[xOff + d];
  mean *= invDim;

  let varSum = 0;
  for (let d = 0; d < dim; d++) {
    const diff = x[xOff + d] - mean;
    varSum += diff * diff;
  }
  const invStd = 1 / Math.sqrt(varSum * invDim + LAYER_NORM_EPS);
  for (let d = 0; d < dim; d++) {
    out[outOff + d] = (x[xOff + d] - mean) * invStd * g[d] + b[d];
  }
}

/**
 * Pure Float32Array synchronous neural inference backend for `vgc-pruner-v1`.
 * Uses a zero-dependency WebAssembly SIMD (`f32x4`) matvec kernel over a pre-allocated
 * linear buffer when available (falling back cleanly to 4-row unrolled JS), avoiding
 * per-action GC allocations.
 */
export class Float32PrunerBackend implements PruningBackend {
  readonly kind = 'float32' as const;
  readonly schemaVersion: number;
  readonly entityFeatureDim: number;
  readonly actionFeatureDim: number;
  readonly signalDim: number;
  readonly hasSignalHead: boolean;
  readonly hasPruneHead: boolean;
  readonly manifest: PrunerWeightManifest;

  private readonly D: number;
  private readonly H: number;
  private readonly Dh: number;
  private readonly F: number;
  private readonly P: number;
  private readonly weights: ParsedPrunerTensors;

  // Shared Float32Array backing buffer (either WASM linear memory or standalone JS buffer)
  private readonly buf: Float32Array;
  private readonly simd: SimdKernelInstance | null;

  // Byte pointers (divisible by 16) and corresponding Float32 indices
  private readonly eStride: number;
  private readonly aStride: number;
  private readonly dStride: number;
  private readonly fStride: number;
  private readonly poolStride: number;
  private readonly pInDim: number;
  private readonly pInStride: number;

  // Weight & bias byte offsets
  private readonly eInWPtr: number;
  private readonly eInBPtr: number;
  private readonly qWPtr: number;
  private readonly qBPtr: number;
  private readonly kWPtr: number;
  private readonly kBPtr: number;
  private readonly vWPtr: number;
  private readonly vBPtr: number;
  private readonly oWPtr: number;
  private readonly oBPtr: number;
  private readonly ff1WPtr: number;
  private readonly ff1BPtr: number;
  private readonly ff2WPtr: number;
  private readonly ff2BPtr: number;
  private readonly poolWPtr: number;
  private readonly poolBPtr: number;
  private readonly filmGWPtr: number;
  private readonly filmGBPtr: number;
  private readonly filmBWPtr: number;
  private readonly filmBBPtr: number;
  private readonly aInWPtr: number;
  private readonly aInBPtr: number;
  private readonly aH1WPtr: number;
  private readonly aH1BPtr: number;
  private readonly sigWPtr: number;
  private readonly sigBPtr: number;
  private readonly p1WPtr: number;
  private readonly p1BPtr: number;
  private readonly p2WPtr: number;
  private readonly p2BPtr: number;

  // Scratch buffer byte offsets & Float32 element indices
  private readonly xETokPtr: number;
  private readonly xETokIdx: number;
  private readonly linOutDPtr: number;
  private readonly linOutDIdx: number;
  private readonly ln1TokPtr: number;
  private readonly ln1TokIdx: number;
  private readonly ffHidPtr: number;
  private readonly ffHidIdx: number;
  private readonly poolPtr: number;
  private readonly poolIdx: number;
  private readonly ctxPtr: number;
  private readonly ctxIdx: number;
  private readonly fgPtr: number;
  private readonly fgIdx: number;
  private readonly fbPtr: number;
  private readonly fbIdx: number;

  private readonly xAPtr: number;
  private readonly xAIdx: number;
  private readonly a0Ptr: number;
  private readonly a0Idx: number;
  private readonly a1Ptr: number;
  private readonly a1Idx: number;
  private readonly a2Ptr: number;
  private readonly a2Idx: number;
  private readonly a3Ptr: number;
  private readonly a3Idx: number;
  private readonly predNormPtr: number;
  private readonly predNormIdx: number;
  private readonly pInPtr: number;
  private readonly pInIdx: number;
  private readonly pOutPtr: number;
  private readonly pOutIdx: number;

  // Additional JS-side state encoder scratch buffers (tiny fixed size)
  private readonly h0: Float32Array;
  private readonly qBuf: Float32Array;
  private readonly kBuf: Float32Array;
  private readonly vBuf: Float32Array;
  private readonly attnScores: Float32Array;
  private readonly attnOut: Float32Array;
  private readonly h1: Float32Array;
  private readonly ln2: Float32Array;
  private readonly h2: Float32Array;
  private readonly hn: Float32Array;

  private constructor(manifest: PrunerWeightManifest, weights: ParsedPrunerTensors) {
    this.manifest = manifest;
    this.schemaVersion = manifest.schemaVersion;
    this.entityFeatureDim = manifest.entityDim;
    this.actionFeatureDim = manifest.actionDim;
    this.signalDim = manifest.signalDim;
    this.hasSignalHead = manifest.format === 'vgc-pruner-v2'
      ? (manifest.hasSignalHead ?? false)
      : (manifest.hasSignalHead ?? true);
    this.hasPruneHead = manifest.hasPruneHead;

    const E = this.entityFeatureDim;
    const A = this.actionFeatureDim;
    const S = this.signalDim;
    const D = manifest.hiddenDim;
    const H = manifest.numHeads;
    const F = manifest.ffnDim;
    const P = manifest.pruneHiddenDim;

    this.D = D;
    this.H = H;
    this.Dh = D / H;
    this.F = F;
    this.P = P;
    this.weights = weights;

    this.eStride = pad4(E);
    this.aStride = pad4(A);
    this.dStride = pad4(D);
    this.fStride = pad4(F);
    this.poolStride = pad4(3 * D);
    this.pInDim = this.hasSignalHead ? D + S : D;
    this.pInStride = pad4(this.pInDim);
    const pStride = pad4(P);

    // Plan packed 16-byte-aligned arena layout
    let cursor = 0;
    const alloc = (numFloats: number): number => {
      const ptr = cursor;
      cursor += pad4(numFloats) * 4;
      return ptr;
    };

    this.eInWPtr = alloc(D * this.eStride);
    this.eInBPtr = alloc(D);
    this.qWPtr = alloc(D * this.dStride);
    this.qBPtr = alloc(D);
    this.kWPtr = alloc(D * this.dStride);
    this.kBPtr = alloc(D);
    this.vWPtr = alloc(D * this.dStride);
    this.vBPtr = alloc(D);
    this.oWPtr = alloc(D * this.dStride);
    this.oBPtr = alloc(D);
    this.ff1WPtr = alloc(F * this.dStride);
    this.ff1BPtr = alloc(F);
    this.ff2WPtr = alloc(D * this.fStride);
    this.ff2BPtr = alloc(D);
    this.poolWPtr = alloc(D * this.poolStride);
    this.poolBPtr = alloc(D);
    this.filmGWPtr = alloc(D * this.dStride);
    this.filmGBPtr = alloc(D);
    this.filmBWPtr = alloc(D * this.dStride);
    this.filmBBPtr = alloc(D);
    this.aInWPtr = alloc(D * this.aStride);
    this.aInBPtr = alloc(D);
    this.aH1WPtr = alloc(D * this.dStride);
    this.aH1BPtr = alloc(D);
    this.sigWPtr = this.hasSignalHead ? alloc(S * this.dStride) : 0;
    this.sigBPtr = this.hasSignalHead ? alloc(S) : 0;
    this.p1WPtr = manifest.hasPruneHead ? alloc(P * this.pInStride) : 0;
    this.p1BPtr = manifest.hasPruneHead ? alloc(P) : 0;
    this.p2WPtr = manifest.hasPruneHead ? alloc(1 * pStride) : 0;
    this.p2BPtr = manifest.hasPruneHead ? alloc(1) : 0;

    this.xETokPtr = alloc(this.eStride);
    this.xETokIdx = this.xETokPtr >> 2;
    this.linOutDPtr = alloc(this.dStride);
    this.linOutDIdx = this.linOutDPtr >> 2;
    this.ln1TokPtr = alloc(this.dStride);
    this.ln1TokIdx = this.ln1TokPtr >> 2;
    this.ffHidPtr = alloc(this.fStride);
    this.ffHidIdx = this.ffHidPtr >> 2;
    this.poolPtr = alloc(this.poolStride);
    this.poolIdx = this.poolPtr >> 2;
    this.ctxPtr = alloc(this.dStride);
    this.ctxIdx = this.ctxPtr >> 2;
    this.fgPtr = alloc(this.dStride);
    this.fgIdx = this.fgPtr >> 2;
    this.fbPtr = alloc(this.dStride);
    this.fbIdx = this.fbPtr >> 2;

    this.xAPtr = alloc(this.aStride);
    this.xAIdx = this.xAPtr >> 2;
    this.a0Ptr = alloc(this.dStride);
    this.a0Idx = this.a0Ptr >> 2;
    this.a1Ptr = alloc(this.dStride);
    this.a1Idx = this.a1Ptr >> 2;
    this.a2Ptr = alloc(this.dStride);
    this.a2Idx = this.a2Ptr >> 2;
    this.a3Ptr = alloc(this.dStride);
    this.a3Idx = this.a3Ptr >> 2;
    this.predNormPtr = this.hasSignalHead ? alloc(S) : 0;
    this.predNormIdx = this.predNormPtr >> 2;
    this.pInPtr = this.hasSignalHead && manifest.hasPruneHead ? alloc(this.pInStride) : 0;
    this.pInIdx = this.pInPtr >> 2;
    this.pOutPtr = manifest.hasPruneHead ? alloc(pStride) : 0;
    this.pOutIdx = this.pOutPtr >> 2;

    this.simd = tryCreateSimdKernel(cursor);
    this.buf = this.simd ? this.simd.f32 : new Float32Array(cursor >> 2);

    const copyMat = (src: Float32Array, dstPtr: number, rows: number, cols: number, stride: number) => {
      const dstIdx = dstPtr >> 2;
      if (cols === stride) {
        this.buf.set(src, dstIdx);
        return;
      }
      for (let r = 0; r < rows; r++) {
        const sOff = r * cols;
        const dOff = dstIdx + r * stride;
        for (let c = 0; c < cols; c++) {
          this.buf[dOff + c] = src[sOff + c];
        }
      }
    };
    const copyVec = (src: Float32Array, dstPtr: number) => {
      this.buf.set(src, dstPtr >> 2);
    };

    copyMat(weights.eInW, this.eInWPtr, D, E, this.eStride);
    copyVec(weights.eInB, this.eInBPtr);
    copyMat(weights.qW, this.qWPtr, D, D, this.dStride);
    copyVec(weights.qB, this.qBPtr);
    copyMat(weights.kW, this.kWPtr, D, D, this.dStride);
    copyVec(weights.kB, this.kBPtr);
    copyMat(weights.vW, this.vWPtr, D, D, this.dStride);
    copyVec(weights.vB, this.vBPtr);
    copyMat(weights.oW, this.oWPtr, D, D, this.dStride);
    copyVec(weights.oB, this.oBPtr);
    copyMat(weights.ff1W, this.ff1WPtr, F, D, this.dStride);
    copyVec(weights.ff1B, this.ff1BPtr);
    copyMat(weights.ff2W, this.ff2WPtr, D, F, this.fStride);
    copyVec(weights.ff2B, this.ff2BPtr);
    copyMat(weights.poolW, this.poolWPtr, D, 3 * D, this.poolStride);
    copyVec(weights.poolB, this.poolBPtr);
    copyMat(weights.filmGW, this.filmGWPtr, D, D, this.dStride);
    copyVec(weights.filmGB, this.filmGBPtr);
    copyMat(weights.filmBW, this.filmBWPtr, D, D, this.dStride);
    copyVec(weights.filmBB, this.filmBBPtr);
    copyMat(weights.aInW, this.aInWPtr, D, A, this.aStride);
    copyVec(weights.aInB, this.aInBPtr);
    copyMat(weights.aH1W, this.aH1WPtr, D, D, this.dStride);
    copyVec(weights.aH1B, this.aH1BPtr);
    if (this.hasSignalHead && weights.sigW && weights.sigB) {
      copyMat(weights.sigW, this.sigWPtr, S, D, this.dStride);
      copyVec(weights.sigB, this.sigBPtr);
    }
    if (manifest.hasPruneHead && weights.p1W && weights.p1B && weights.p2W && weights.p2B) {
      copyMat(weights.p1W, this.p1WPtr, P, this.pInDim, this.pInStride);
      copyVec(weights.p1B, this.p1BPtr);
      copyMat(weights.p2W, this.p2WPtr, 1, P, pStride);
      copyVec(weights.p2B, this.p2BPtr);
    }

    this.h0 = new Float32Array(ENTITY_COUNT * D);
    this.qBuf = new Float32Array(ENTITY_COUNT * D);
    this.kBuf = new Float32Array(ENTITY_COUNT * D);
    this.vBuf = new Float32Array(ENTITY_COUNT * D);
    this.attnScores = new Float32Array(ENTITY_COUNT);
    this.attnOut = new Float32Array(ENTITY_COUNT * D);
    this.h1 = new Float32Array(ENTITY_COUNT * D);
    this.ln2 = new Float32Array(ENTITY_COUNT * D);
    this.h2 = new Float32Array(ENTITY_COUNT * D);
    this.hn = new Float32Array(ENTITY_COUNT * D);
  }

  static fromBinary(
    manifest: PrunerWeightManifest,
    weightsData: Uint8Array | ArrayBuffer
  ): Float32PrunerBackend {
    const parsed = validateAndParseWeights(manifest, weightsData);
    return new Float32PrunerBackend(manifest, parsed);
  }

  private runMatvec(
    xPtr: number,
    wPtr: number,
    bPtr: number,
    outPtr: number,
    inStride: number,
    inDim: number,
    outDim: number,
    fallbackW: Float32Array,
    fallbackB: Float32Array
  ): void {
    if (this.simd) {
      this.simd.matvec(xPtr, wPtr, bPtr, outPtr, inStride * 4, outDim);
    } else {
      jsMatVec4Row(this.buf, xPtr >> 2, fallbackW, fallbackB, this.buf, outPtr >> 2, inDim, inDim, outDim);
    }
  }

  predictSignalsAndScores(features: ExtractedFeatures): PruningSignalsAndScores {
    if (features.schemaVersion !== this.schemaVersion) {
      throw new Error(
        `Schema version mismatch: expected ${this.schemaVersion}, got ${features.schemaVersion}`
      );
    }
    if (features.entityCount !== ENTITY_COUNT) {
      throw new Error(
        `Entity count mismatch: expected ${ENTITY_COUNT}, got ${features.entityCount}`
      );
    }
    if (
      features.entityFeatureDim !== this.entityFeatureDim ||
      features.actionFeatureDim !== this.actionFeatureDim
    ) {
      throw new Error(
        `Feature dim mismatch: expected (${this.entityFeatureDim}, ${this.actionFeatureDim}), got (${features.entityFeatureDim}, ${features.actionFeatureDim})`
      );
    }

    const n = features.actionCount;
    const S = this.signalDim;
    const E = this.entityFeatureDim;
    const A = this.actionFeatureDim;

    if (features.entities.length < ENTITY_COUNT * E) {
      throw new Error(
        `Entities buffer too short: expected >= ${ENTITY_COUNT * E}, got ${features.entities.length}`
      );
    }
    if (features.actions.length < n * A) {
      throw new Error(
        `Actions buffer too short: expected >= ${n * A}, got ${features.actions.length}`
      );
    }

    const signals = new Float32Array(n * S);
    const pruneScores = this.hasPruneHead ? new Float32Array(n) : null;
    if (n === 0) {
      return {signals, pruneScores};
    }

    const w = this.weights;
    const buf = this.buf;
    const D = this.D;
    const H = this.H;
    const Dh = this.Dh;
    const F = this.F;
    const P = this.P;

    // 1. State encoder tokens 0..8
    const entities = features.entities;
    const eMean = w.entityMean;
    const eInvStd = w.entityInvStd;
    const h0 = this.h0;
    const qBuf = this.qBuf;
    const kBuf = this.kBuf;
    const vBuf = this.vBuf;

    for (let t = 0; t < ENTITY_COUNT; t++) {
      const eBase = t * E;
      for (let j = 0; j < E; j++) {
        const raw = (entities[eBase + j] - eMean[j]) * eInvStd[j];
        buf[this.xETokIdx + j] = raw >= -10 ? (raw <= 10 ? raw : 10) : (raw < -10 ? -10 : 0);
      }

      // h0[t] = SiLU(x_e[t] @ e_in_w^T + e_in_b)
      this.runMatvec(this.xETokPtr, this.eInWPtr, this.eInBPtr, this.linOutDPtr, this.eStride, E, D, w.eInW, w.eInB);
      const dOff = t * D;
      for (let d = 0; d < D; d++) {
        const z = buf[this.linOutDIdx + d];
        h0[dOff + d] = z / (1 + Math.exp(-z));
      }

      // ln1[t] = LN(h0[t])
      layerNormVec(h0, dOff, w.ln1G, w.ln1B, buf, this.ln1TokIdx, D);

      // Q, K, V projections
      this.runMatvec(this.ln1TokPtr, this.qWPtr, this.qBPtr, this.linOutDPtr, this.dStride, D, D, w.qW, w.qB);
      for (let d = 0; d < D; d++) qBuf[dOff + d] = buf[this.linOutDIdx + d];

      this.runMatvec(this.ln1TokPtr, this.kWPtr, this.kBPtr, this.linOutDPtr, this.dStride, D, D, w.kW, w.kB);
      for (let d = 0; d < D; d++) kBuf[dOff + d] = buf[this.linOutDIdx + d];

      this.runMatvec(this.ln1TokPtr, this.vWPtr, this.vBPtr, this.linOutDPtr, this.dStride, D, D, w.vW, w.vB);
      for (let d = 0; d < D; d++) vBuf[dOff + d] = buf[this.linOutDIdx + d];
    }

    // 2. H-head self-attention across 9 entity tokens
    const attnScale = 1 / Math.sqrt(Dh);
    const attnScores = this.attnScores;
    const attnOut = this.attnOut;
    for (let h = 0; h < H; h++) {
      const hOff = h * Dh;
      for (let tq = 0; tq < ENTITY_COUNT; tq++) {
        const qBase = tq * D + hOff;
        let maxScore = -Infinity;
        for (let tk = 0; tk < ENTITY_COUNT; tk++) {
          const kBase = tk * D + hOff;
          let dot = 0;
          for (let m = 0; m < Dh; m++) {
            dot += qBuf[qBase + m] * kBuf[kBase + m];
          }
          const sc = dot * attnScale;
          attnScores[tk] = sc;
          if (sc > maxScore) maxScore = sc;
        }
        let expSum = 0;
        for (let tk = 0; tk < ENTITY_COUNT; tk++) {
          const ew = Math.exp(attnScores[tk] - maxScore);
          attnScores[tk] = ew;
          expSum += ew;
        }
        const invExpSum = expSum > 0 ? 1 / expSum : 1 / ENTITY_COUNT;
        const outBase = tq * D + hOff;
        for (let m = 0; m < Dh; m++) attnOut[outBase + m] = 0;
        for (let tk = 0; tk < ENTITY_COUNT; tk++) {
          const prob = attnScores[tk] * invExpSum;
          const vBase = tk * D + hOff;
          for (let m = 0; m < Dh; m++) {
            attnOut[outBase + m] += prob * vBuf[vBase + m];
          }
        }
      }
    }

    // 3. O-proj + residual -> LN2 -> FFN -> LN_out
    const h1 = this.h1;
    const ln2 = this.ln2;
    const h2 = this.h2;
    const hn = this.hn;
    for (let t = 0; t < ENTITY_COUNT; t++) {
      const dOff = t * D;
      for (let d = 0; d < D; d++) buf[this.ln1TokIdx + d] = attnOut[dOff + d];
      this.runMatvec(this.ln1TokPtr, this.oWPtr, this.oBPtr, this.linOutDPtr, this.dStride, D, D, w.oW, w.oB);
      for (let d = 0; d < D; d++) {
        h1[dOff + d] = h0[dOff + d] + buf[this.linOutDIdx + d];
      }
      layerNormVec(h1, dOff, w.ln2G, w.ln2B, ln2, dOff, D);
      for (let d = 0; d < D; d++) buf[this.ln1TokIdx + d] = ln2[dOff + d];
      this.runMatvec(this.ln1TokPtr, this.ff1WPtr, this.ff1BPtr, this.ffHidPtr, this.dStride, D, F, w.ff1W, w.ff1B);
      for (let f = 0; f < F; f++) {
        const z = buf[this.ffHidIdx + f];
        buf[this.ffHidIdx + f] = z / (1 + Math.exp(-z));
      }
      this.runMatvec(this.ffHidPtr, this.ff2WPtr, this.ff2BPtr, this.linOutDPtr, this.fStride, F, D, w.ff2W, w.ff2B);
      for (let d = 0; d < D; d++) {
        h2[dOff + d] = h1[dOff + d] + buf[this.linOutDIdx + d];
      }
      layerNormVec(h2, dOff, w.lnOutG, w.lnOutB, hn, dOff, D);
    }

    // 4. Pool (own[0..3], foe[4..7], field[8]) -> ctx -> FiLM fg, fb
    const o0 = 0;
    const o1 = D;
    const o2 = 2 * D;
    const o3 = 3 * D;
    const o4 = 4 * D;
    const o5 = 5 * D;
    const o6 = 6 * D;
    const o7 = 7 * D;
    const o8 = 8 * D;
    for (let d = 0; d < D; d++) {
      buf[this.poolIdx + d] = (hn[o0 + d] + hn[o1 + d] + hn[o2 + d] + hn[o3 + d]) * 0.25;
      buf[this.poolIdx + D + d] = (hn[o4 + d] + hn[o5 + d] + hn[o6 + d] + hn[o7 + d]) * 0.25;
      buf[this.poolIdx + 2 * D + d] = hn[o8 + d];
    }

    this.runMatvec(this.poolPtr, this.poolWPtr, this.poolBPtr, this.ctxPtr, this.poolStride, 3 * D, D, w.poolW, w.poolB);
    for (let d = 0; d < D; d++) {
      const z = buf[this.ctxIdx + d];
      buf[this.ctxIdx + d] = z / (1 + Math.exp(-z));
    }

    this.runMatvec(this.ctxPtr, this.filmGWPtr, this.filmGBPtr, this.fgPtr, this.dStride, D, D, w.filmGW, w.filmGB);
    this.runMatvec(this.ctxPtr, this.filmBWPtr, this.filmBBPtr, this.fbPtr, this.dStride, D, D, w.filmBW, w.filmBB);
    for (let d = 0; d < D; d++) {
      buf[this.fgIdx + d] += 1;
    }

    // 5. Per-action hot loop
    const actions = features.actions;
    const aMean = w.actionMean;
    const aInvStd = w.actionInvStd;
    const sMean = w.signalMean;
    const sStd = w.signalStd;
    const lnA1G = w.lnA1G;
    const lnA1B = w.lnA1B;
    const lnA2G = w.lnA2G;
    const lnA2B = w.lnA2B;
    const invD = 1 / D;

    const xAIdx = this.xAIdx;
    const a0Idx = this.a0Idx;
    const a1Idx = this.a1Idx;
    const a2Idx = this.a2Idx;
    const a3Idx = this.a3Idx;
    const fgIdx = this.fgIdx;
    const fbIdx = this.fbIdx;
    const predNormIdx = this.predNormIdx;
    const pInIdx = this.pInIdx;
    const pOutIdx = this.pOutIdx;

    const simdMatvec = this.simd ? this.simd.matvec : null;
    const aStrideBytes = this.aStride * 4;
    const dStrideBytes = this.dStride * 4;
    const pInStrideBytes = this.pInStride * 4;

    for (let i = 0; i < n; i++) {
      const actOff = i * A;
      for (let j = 0; j < A; j++) {
        const raw = (actions[actOff + j] - aMean[j]) * aInvStd[j];
        buf[xAIdx + j] = raw >= -10 ? (raw <= 10 ? raw : 10) : (raw < -10 ? -10 : 0);
      }

      // a0 = SiLU(x_a @ a_in_w^T + a_in_b)
      if (simdMatvec) {
        simdMatvec(this.xAPtr, this.aInWPtr, this.aInBPtr, this.a0Ptr, aStrideBytes, D);
      } else {
        jsMatVec4Row(buf, xAIdx, w.aInW, w.aInB, buf, a0Idx, A, A, D);
      }

      let mean0 = 0;
      for (let d = 0; d < D; d++) {
        const z = buf[a0Idx + d];
        const v = z / (1 + Math.exp(-z));
        buf[a0Idx + d] = v;
        mean0 += v;
      }
      mean0 *= invD;

      let var0 = 0;
      for (let d = 0; d < D; d++) {
        const diff = buf[a0Idx + d] - mean0;
        var0 += diff * diff;
      }
      const invStd0 = 1 / Math.sqrt(var0 * invD + LAYER_NORM_EPS);
      for (let d = 0; d < D; d++) {
        const normed = (buf[a0Idx + d] - mean0) * invStd0 * lnA1G[d] + lnA1B[d];
        buf[a1Idx + d] = normed * buf[fgIdx + d] + buf[fbIdx + d];
      }

      // a2 = a1 + SiLU(a1 @ a_h1_w^T + a_h1_b)
      if (simdMatvec) {
        simdMatvec(this.a1Ptr, this.aH1WPtr, this.aH1BPtr, this.a2Ptr, dStrideBytes, D);
      } else {
        jsMatVec4Row(buf, a1Idx, w.aH1W, w.aH1B, buf, a2Idx, D, D, D);
      }

      let mean2 = 0;
      for (let d = 0; d < D; d++) {
        const z = buf[a2Idx + d];
        const v = buf[a1Idx + d] + z / (1 + Math.exp(-z));
        buf[a2Idx + d] = v;
        mean2 += v;
      }
      mean2 *= invD;

      let var2 = 0;
      for (let d = 0; d < D; d++) {
        const diff = buf[a2Idx + d] - mean2;
        var2 += diff * diff;
      }
      const invStd2 = 1 / Math.sqrt(var2 * invD + LAYER_NORM_EPS);
      for (let d = 0; d < D; d++) {
        buf[a3Idx + d] = (buf[a2Idx + d] - mean2) * invStd2 * lnA2G[d] + lnA2B[d];
      }

      // Optional v1 signal head: pred_norm = a3 @ sig_w^T + sig_b; signals[i] = pred_norm * signal_std + signal_mean
      if (this.hasSignalHead && w.sigW && w.sigB && sMean && sStd) {
        if (simdMatvec) {
          simdMatvec(this.a3Ptr, this.sigWPtr, this.sigBPtr, this.predNormPtr, dStrideBytes, S);
        } else {
          jsMatVec4Row(buf, a3Idx, w.sigW, w.sigB, buf, predNormIdx, D, D, S);
        }

        const sigOff = i * S;
        for (let s = 0; s < S; s++) {
          const pn = buf[predNormIdx + s];
          const outSig = pn * sStd[s] + sMean[s];
          signals[sigOff + s] = Number.isFinite(outSig) ? outSig : 0;
        }
      }

      // Prune head:
      // - v1: p_in = concat(a3, pred_norm); p_h = SiLU(p1(p_in)); score = p2(p_h)[0]
      // - v2: p_h = SiLU(p1(a3)); score = p2(p_h)[0]
      if (pruneScores && w.p1W && w.p1B && w.p2W && w.p2B) {
        if (this.hasSignalHead) {
          for (let d = 0; d < D; d++) buf[pInIdx + d] = buf[a3Idx + d];
          for (let s = 0; s < S; s++) buf[pInIdx + D + s] = buf[predNormIdx + s];

          if (simdMatvec) {
            simdMatvec(this.pInPtr, this.p1WPtr, this.p1BPtr, this.pOutPtr, pInStrideBytes, P);
          } else {
            jsMatVec4Row(buf, pInIdx, w.p1W, w.p1B, buf, pOutIdx, D + S, D + S, P);
          }
        } else {
          if (simdMatvec) {
            simdMatvec(this.a3Ptr, this.p1WPtr, this.p1BPtr, this.pOutPtr, dStrideBytes, P);
          } else {
            jsMatVec4Row(buf, a3Idx, w.p1W, w.p1B, buf, pOutIdx, D, D, P);
          }
        }

        let score = w.p2B[0];
        const p2W = w.p2W;
        for (let p = 0; p < P; p++) {
          const z = buf[pOutIdx + p];
          score += (z / (1 + Math.exp(-z))) * p2W[p];
        }
        pruneScores[i] = Number.isFinite(score) ? score : 0;
      }
    }

    return {signals, pruneScores};
  }

  predict(features: ExtractedFeatures): ActionPruningPrediction {
    const {signals, pruneScores} = this.predictSignalsAndScores(features);
    const n = features.actionCount;
    const S = this.signalDim;
    if (pruneScores) {
      return {scores: pruneScores, signals, signalDim: S};
    }

    const scores = new Float32Array(n);
    if (n === 0) return {scores, signals, signalDim: S};

    const colMean = new Float64Array(S);
    const colScale = new Float64Array(S);
    for (let d = 0; d < S; d++) {
      let sum = 0;
      for (let i = 0; i < n; i++) sum += signals[i * S + d];
      const mean = sum / n;
      colMean[d] = mean;
      let varSum = 0;
      for (let i = 0; i < n; i++) {
        const diff = signals[i * S + d] - mean;
        varSum += diff * diff;
      }
      const std = Math.sqrt(varSum / n);
      colScale[d] = Math.max(std, NATURAL_SCALE_FLOORS[d] ?? 0.2);
    }

    for (let i = 0; i < n; i++) {
      let best = -Infinity;
      const base = i * S;
      for (let v = 0; v < DEFAULT_TACTICAL_VIEWS.length; v++) {
        const vw = DEFAULT_TACTICAL_VIEWS[v].weights;
        let sc = 0;
        for (let d = 0; d < S; d++) {
          sc += vw[d] * ((signals[base + d] - colMean[d]) / colScale[d]);
        }
        if (sc > best) best = sc;
      }
      scores[i] = Number.isFinite(best) ? best : 0;
    }

    return {scores, signals, signalDim: S};
  }
}

export function loadFloat32PrunerFromFile(manifestPath: string): Float32PrunerBackend {
  const resolvedManifestPath = path.resolve(manifestPath);
  const rawJson = fs.readFileSync(resolvedManifestPath, 'utf8');
  const manifest = JSON.parse(rawJson) as PrunerWeightManifest;
  if (!manifest || typeof manifest.weightsFile !== 'string' || manifest.weightsFile.length === 0) {
    throw new Error(`Invalid manifest at "${resolvedManifestPath}": missing weightsFile`);
  }
  const weightsPath = path.resolve(path.dirname(resolvedManifestPath), manifest.weightsFile);
  const binBuf = fs.readFileSync(weightsPath);
  return Float32PrunerBackend.fromBinary(manifest, binBuf);
}

export interface SlotDiversityRerankOptions {
  /** Maximum times any single Slot-0 or Slot-1 action may appear in the top window (default 3). */
  maxPerSlot?: number;
  /** Number of leading positions governed by the per-slot cap (default 24). */
  topWindow?: number;
}

function slotActionIdentityKey(a: SlotAction): string {
  if (a.kind === 'pass') return `P:${a.slot}`;
  if (a.kind === 'switch') return `S:${a.slot}:${a.benchIndex}`;
  return `M:${a.slot}:${a.moveIndex}:${a.mega ? 1 : 0}:${a.targetSide ?? ''}:${a.targetSlot ?? ''}`;
}

/**
 * Anti-flooding slot-diversity reranker for 2-slot turns.
 *
 * Only activates on 2-slot turns when `rankedActions.length > 16`; leaves
 * 1-slot turns or small endgames (`<= 16`) untouched. Greedily fills the first
 * `topWindow` positions allowing any individual Slot-0 or Slot-1 action to
 * appear at most `maxPerSlot` times, then appends all deferred actions
 * immediately after in original score order.
 */
export function rerankWithSlotDiversity(
  rankedActions: readonly SideAction[],
  options: SlotDiversityRerankOptions = {}
): SideAction[] {
  const maxPerSlot = options.maxPerSlot ?? 3;
  const topWindow = options.topWindow ?? 24;
  if (
    rankedActions.length <= 16 ||
    !Number.isFinite(maxPerSlot) ||
    !Number.isFinite(topWindow) ||
    maxPerSlot <= 0 ||
    topWindow <= 0
  ) {
    return rankedActions.slice();
  }

  const n = rankedActions.length;
  const keys0 = new Array<string>(n);
  const keys1 = new Array<string>(n);
  const distinct0 = new Set<string>();
  const distinct1 = new Set<string>();
  for (let i = 0; i < n; i++) {
    const sa = rankedActions[i];
    if (sa.length < 2) {
      return rankedActions.slice();
    }
    const k0 = slotActionIdentityKey(sa[0]);
    const k1 = slotActionIdentityKey(sa[1]);
    keys0[i] = k0;
    keys1[i] = k1;
    distinct0.add(k0);
    distinct1.add(k1);
  }
  if (distinct0.size <= 1 || distinct1.size <= 1) {
    return rankedActions.slice();
  }

  const count0 = new Map<string, number>();
  const count1 = new Map<string, number>();
  const selected: SideAction[] = [];
  const deferred: SideAction[] = [];

  for (let i = 0; i < n; i++) {
    const k0 = keys0[i];
    const k1 = keys1[i];
    const c0 = count0.get(k0) ?? 0;
    const c1 = count1.get(k1) ?? 0;
    if (selected.length < topWindow && c0 < maxPerSlot && c1 < maxPerSlot) {
      selected.push(rankedActions[i]);
      count0.set(k0, c0 + 1);
      count1.set(k1, c1 + 1);
    } else {
      deferred.push(rankedActions[i]);
    }
  }

  return selected.concat(deferred);
}

export function createPruningBackend(config: PruningBackendConfig): PruningBackend {
  if (config.kind === 'float32') {
    return loadFloat32PrunerFromFile(config.modelPath);
  }
  if (config.kind === 'onnx') {
    throw new Error(
      `ONNX pruning backend is not configured for "${config.modelPath}": install and wire optional "onnxruntime-node" dependency, or use kind: "float32" with a vgc-pruner-v1 manifest.`
    );
  }
  throw new Error(`Unsupported pruning backend kind: "${String((config as any).kind)}"`);
}
