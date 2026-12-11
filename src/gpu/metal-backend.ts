import * as fs from 'node:fs';
import * as path from 'node:path';

export interface MetalDeviceInfo {
  readonly name: string;
  readonly hasUnifiedMemory: boolean;
  readonly maxThreadsPerThreadgroup: number;
  readonly recommendedMaxWorkingSetSize: number;
  readonly maxBufferLength: number;
}

export interface MetalDispatchTiming {
  readonly gpuMs: number;
  readonly wallMs: number;
}

interface RawMetalAddon {
  deviceInfo(): MetalDeviceInfo;
  allocSharedBuffer(byteLength: number): {
    handle: number;
    arrayBuffer: ArrayBuffer;
    byteLength: number;
  };
  compileKernel(mslSource: string, fnName: string): number;
  dispatch1D(
    psoHandle: number,
    bufferHandles: number[],
    uniforms: ArrayBufferView | ArrayBuffer | null,
    gridWidth: number,
    threadgroupWidth: number
  ): MetalDispatchTiming;
  dispatchThreadgroups(
    psoHandle: number,
    bufferHandles: number[],
    uniforms: ArrayBufferView | ArrayBuffer | null,
    threadgroupCount: number,
    threadsPerThreadgroup: number
  ): MetalDispatchTiming;
}

/**
 * Zero-copy shared memory buffer backed directly by an Apple Metal
 * `MTLResourceStorageModeShared` buffer on unified memory.
 * CPU TypedArray views and Metal GPU kernels read/write the exact same RAM.
 */
export class MetalSharedBuffer {
  readonly handle: number;
  readonly arrayBuffer: ArrayBuffer;
  readonly byteLength: number;

  constructor(handle: number, arrayBuffer: ArrayBuffer, byteLength: number) {
    this.handle = handle;
    this.arrayBuffer = arrayBuffer;
    this.byteLength = byteLength;
  }

  f32(): Float32Array {
    return new Float32Array(this.arrayBuffer);
  }

  i32(): Int32Array {
    return new Int32Array(this.arrayBuffer);
  }

  u32(): Uint32Array {
    return new Uint32Array(this.arrayBuffer);
  }

  u16(): Uint16Array {
    return new Uint16Array(this.arrayBuffer);
  }

  u8(): Uint8Array {
    return new Uint8Array(this.arrayBuffer);
  }
}

export class MetalBackend {
  private readonly raw: RawMetalAddon;
  private readonly pipelineCache = new Map<string, number>();
  readonly info: MetalDeviceInfo;

  constructor(raw: RawMetalAddon) {
    this.raw = raw;
    this.info = raw.deviceInfo();
  }

  allocSharedBuffer(byteLength: number): MetalSharedBuffer {
    const res = this.raw.allocSharedBuffer(byteLength);
    return new MetalSharedBuffer(res.handle, res.arrayBuffer, res.byteLength);
  }

  compileKernel(mslSource: string, fnName: string): number {
    const key = `${fnName}\0${mslSource}`;
    const cached = this.pipelineCache.get(key);
    if (cached !== undefined) return cached;
    const handle = this.raw.compileKernel(mslSource, fnName);
    this.pipelineCache.set(key, handle);
    return handle;
  }

  dispatch1D(
    pipelineHandle: number,
    buffers: readonly MetalSharedBuffer[],
    uniforms: ArrayBufferView | ArrayBuffer | null,
    gridWidth: number,
    threadgroupWidth = 256
  ): MetalDispatchTiming {
    const handles = buffers.map(b => b.handle);
    return this.raw.dispatch1D(pipelineHandle, handles, uniforms, gridWidth, threadgroupWidth);
  }

  dispatchThreadgroups(
    pipelineHandle: number,
    buffers: readonly MetalSharedBuffer[],
    uniforms: ArrayBufferView | ArrayBuffer | null,
    threadgroupCount: number,
    threadsPerThreadgroup = 256
  ): MetalDispatchTiming {
    const handles = buffers.map(b => b.handle);
    return this.raw.dispatchThreadgroups(pipelineHandle, handles, uniforms, threadgroupCount, threadsPerThreadgroup);
  }
}

let cachedBackend: MetalBackend | null | undefined = undefined;

function resolveAddonPath(): string | null {
  const candidates = [
    // Compiled JS location: dist/src/gpu/metal-backend.js -> dist/native/metal_backend.node
    path.resolve(__dirname, '..', '..', 'native', 'metal_backend.node'),
    // Repo root fallback
    path.resolve(process.cwd(), 'dist', 'native', 'metal_backend.node'),
  ];
  for (const p of candidates) {
    if (fs.existsSync(p)) return p;
  }
  return null;
}

/**
 * Load the native Apple Metal compute backend if available on this host.
 * Returns null cleanly on non-macOS hosts or when the native addon has not been built.
 */
export function loadMetalBackend(): MetalBackend | null {
  if (cachedBackend !== undefined) return cachedBackend;
  if (process.platform !== 'darwin') {
    cachedBackend = null;
    return null;
  }
  const addonPath = resolveAddonPath();
  if (!addonPath) {
    cachedBackend = null;
    return null;
  }
  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const raw = require(addonPath) as RawMetalAddon;
    cachedBackend = new MetalBackend(raw);
    return cachedBackend;
  } catch {
    cachedBackend = null;
    return null;
  }
}
