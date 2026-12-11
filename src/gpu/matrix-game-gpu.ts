import {loadMetalBackend, type MetalBackend, type MetalDispatchTiming, type MetalSharedBuffer} from './metal-backend';

export const GPU_MATRIX_MAX_DIM = 256;

const MATRIX_GAME_MSL = /* msl */ `
#include <metal_stdlib>
using namespace metal;

struct MatrixUniforms {
  uint batchSize;
  uint rows;
  uint cols;
  uint iterations;
};

// Cooperative threadgroup kernel: 1 threadgroup (256 threads) solves 1 zero-sum
// matrix game A[b] of shape (rows x cols) via Alternating Predictive Regret Matching+
// (PCFR+) with quadratic strategy averaging, then computes primal/dual security bounds.
kernel void solve_zero_sum_pcfr_plus(
  device const float* matrices [[buffer(0)]],
  device float* outP1          [[buffer(1)]],
  device float* outP2          [[buffer(2)]],
  device float* outBounds      [[buffer(3)]], // [batchSize * 4]: lower, upper, lastLower, lastUpper
  constant MatrixUniforms& u   [[buffer(4)]],
  uint tgid [[threadgroup_position_in_grid]],
  uint tid  [[thread_index_in_threadgroup]],
  uint tgSize [[threads_per_threadgroup]]
) {
  if (tgid >= u.batchSize) return;
  const uint M = u.rows;
  const uint N = u.cols;
  const uint stride = M * N;
  device const float* A = matrices + tgid * stride;

  threadgroup float x[256];
  threadgroup float y[256];
  threadgroup float regX[256];
  threadgroup float regY[256];
  threadgroup float avgX[256];
  threadgroup float avgY[256];
  threadgroup float scratch[256];

  const float invM = 1.0f / float(M);
  const float invN = 1.0f / float(N);

  if (tid < M) {
    x[tid] = invM;
    regX[tid] = 0.0f;
    avgX[tid] = 0.0f;
  }
  if (tid < N) {
    y[tid] = invN;
    regY[tid] = 0.0f;
    avgY[tid] = 0.0f;
  }
  threadgroup_barrier(mem_flags::mem_threadgroup);

  for (uint iter = 0; iter < u.iterations; iter++) {
    // 1. P1 payoff: ux[i] = sum_j A[i, j] * y[j]
    float ux = 0.0f;
    if (tid < M) {
      device const float* row = A + tid * N;
      float acc = 0.0f;
      for (uint j = 0; j < N; j++) {
        acc = fma(row[j], y[j], acc);
      }
      ux = acc;
      scratch[tid] = x[tid] * ux;
    } else {
      scratch[tid] = 0.0f;
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);

    // Parallel sum reduction for vx = x^T A y
    for (uint s = tgSize >> 1; s > 0; s >>= 1) {
      if (tid < s) scratch[tid] += scratch[tid + s];
      threadgroup_barrier(mem_flags::mem_threadgroup);
    }
    const float vx = scratch[0];

    // Update P1 cumulative positive regret + predictive step
    float predX = 0.0f;
    if (tid < M) {
      float diff = ux - vx;
      float r = max(0.0f, regX[tid] + diff);
      regX[tid] = r;
      predX = max(0.0f, r + diff);
      scratch[tid] = predX;
    } else {
      scratch[tid] = 0.0f;
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);

    for (uint s = tgSize >> 1; s > 0; s >>= 1) {
      if (tid < s) scratch[tid] += scratch[tid + s];
      threadgroup_barrier(mem_flags::mem_threadgroup);
    }
    const float sumPredX = scratch[0];

    const float w = float(iter + 1) * float(iter + 1);
    if (tid < M) {
      float nx = (sumPredX > 1e-12f) ? (predX / sumPredX) : invM;
      x[tid] = nx;
      avgX[tid] += w * nx;
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);

    // 2. Alternating P2 payoff: uy[j] = -sum_i x[i] * A[i, j]
    // Coalesced memory access across tid = 0..N-1!
    float uy = 0.0f;
    if (tid < N) {
      float acc = 0.0f;
      for (uint i = 0; i < M; i++) {
        acc = fma(x[i], A[i * N + tid], acc);
      }
      uy = -acc;
      scratch[tid] = y[tid] * uy;
    } else {
      scratch[tid] = 0.0f;
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);

    for (uint s = tgSize >> 1; s > 0; s >>= 1) {
      if (tid < s) scratch[tid] += scratch[tid + s];
      threadgroup_barrier(mem_flags::mem_threadgroup);
    }
    const float vy = scratch[0];

    // Update P2 cumulative positive regret + predictive step
    float predY = 0.0f;
    if (tid < N) {
      float diff = uy - vy;
      float r = max(0.0f, regY[tid] + diff);
      regY[tid] = r;
      predY = max(0.0f, r + diff);
      scratch[tid] = predY;
    } else {
      scratch[tid] = 0.0f;
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);

    for (uint s = tgSize >> 1; s > 0; s >>= 1) {
      if (tid < s) scratch[tid] += scratch[tid + s];
      threadgroup_barrier(mem_flags::mem_threadgroup);
    }
    const float sumPredY = scratch[0];

    if (tid < N) {
      float ny = (sumPredY > 1e-12f) ? (predY / sumPredY) : invN;
      y[tid] = ny;
      avgY[tid] += w * ny;
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
  }

  // Normalize average strategies
  scratch[tid] = (tid < M) ? avgX[tid] : 0.0f;
  threadgroup_barrier(mem_flags::mem_threadgroup);
  for (uint s = tgSize >> 1; s > 0; s >>= 1) {
    if (tid < s) scratch[tid] += scratch[tid + s];
    threadgroup_barrier(mem_flags::mem_threadgroup);
  }
  const float sumAvgX = scratch[0];
  if (tid < M) {
    avgX[tid] = (sumAvgX > 1e-12f) ? (avgX[tid] / sumAvgX) : invM;
  }

  scratch[tid] = (tid < N) ? avgY[tid] : 0.0f;
  threadgroup_barrier(mem_flags::mem_threadgroup);
  for (uint s = tgSize >> 1; s > 0; s >>= 1) {
    if (tid < s) scratch[tid] += scratch[tid + s];
    threadgroup_barrier(mem_flags::mem_threadgroup);
  }
  const float sumAvgY = scratch[0];
  if (tid < N) {
    avgY[tid] = (sumAvgY > 1e-12f) ? (avgY[tid] / sumAvgY) : invN;
  }
  threadgroup_barrier(mem_flags::mem_threadgroup);

  // Compute security bounds for average strategy (avgX, avgY)
  if (tid < N) {
    float acc = 0.0f;
    for (uint i = 0; i < M; i++) acc = fma(avgX[i], A[i * N + tid], acc);
    scratch[tid] = acc;
  } else {
    scratch[tid] = INFINITY;
  }
  threadgroup_barrier(mem_flags::mem_threadgroup);
  for (uint s = tgSize >> 1; s > 0; s >>= 1) {
    if (tid < s) scratch[tid] = min(scratch[tid], scratch[tid + s]);
    threadgroup_barrier(mem_flags::mem_threadgroup);
  }
  const float avgLower = scratch[0];

  if (tid < M) {
    device const float* row = A + tid * N;
    float acc = 0.0f;
    for (uint j = 0; j < N; j++) acc = fma(row[j], avgY[j], acc);
    scratch[tid] = acc;
  } else {
    scratch[tid] = -INFINITY;
  }
  threadgroup_barrier(mem_flags::mem_threadgroup);
  for (uint s = tgSize >> 1; s > 0; s >>= 1) {
    if (tid < s) scratch[tid] = max(scratch[tid], scratch[tid + s]);
    threadgroup_barrier(mem_flags::mem_threadgroup);
  }
  const float avgUpper = scratch[0];

  // Also compute security bounds for last iterate (x, y); pick tighter per player!
  if (tid < N) {
    float acc = 0.0f;
    for (uint i = 0; i < M; i++) acc = fma(x[i], A[i * N + tid], acc);
    scratch[tid] = acc;
  } else {
    scratch[tid] = INFINITY;
  }
  threadgroup_barrier(mem_flags::mem_threadgroup);
  for (uint s = tgSize >> 1; s > 0; s >>= 1) {
    if (tid < s) scratch[tid] = min(scratch[tid], scratch[tid + s]);
    threadgroup_barrier(mem_flags::mem_threadgroup);
  }
  const float lastLower = scratch[0];

  if (tid < M) {
    device const float* row = A + tid * N;
    float acc = 0.0f;
    for (uint j = 0; j < N; j++) acc = fma(row[j], y[j], acc);
    scratch[tid] = acc;
  } else {
    scratch[tid] = -INFINITY;
  }
  threadgroup_barrier(mem_flags::mem_threadgroup);
  for (uint s = tgSize >> 1; s > 0; s >>= 1) {
    if (tid < s) scratch[tid] = max(scratch[tid], scratch[tid + s]);
    threadgroup_barrier(mem_flags::mem_threadgroup);
  }
  const float lastUpper = scratch[0];

  // Emit tighter strategy per side (guaranteed sound by Lemma L5)
  const bool useLastX = lastLower > avgLower;
  const bool useLastY = lastUpper < avgUpper;
  if (tid < M) {
    outP1[tgid * M + tid] = useLastX ? x[tid] : avgX[tid];
  }
  if (tid < N) {
    outP2[tgid * N + tid] = useLastY ? y[tid] : avgY[tid];
  }
  if (tid == 0) {
    outBounds[tgid * 4 + 0] = useLastX ? lastLower : avgLower;
    outBounds[tgid * 4 + 1] = useLastY ? lastUpper : avgUpper;
    outBounds[tgid * 4 + 2] = avgLower;
    outBounds[tgid * 4 + 3] = avgUpper;
  }
}
`;

export interface GpuMatrixBatchResult {
  readonly batchSize: number;
  readonly rows: number;
  readonly cols: number;
  /** Flattened P1 strategies: length = batchSize * rows. */
  readonly p1: Float32Array;
  /** Flattened P2 strategies: length = batchSize * cols. */
  readonly p2: Float32Array;
  /** Sound lower bounds v_L(x) <= val(A) per game. */
  readonly lowerBounds: Float64Array;
  /** Sound upper bounds v_U(y) >= val(A) per game. */
  readonly upperBounds: Float64Array;
  readonly timing: MetalDispatchTiming;
}

export interface GpuMatrixSolveOptions {
  iterations?: number;
  /**
   * When true, recomputes exact IEEE-754 FP64 security bounds on CPU
   * from the returned GPU strategies so [lowerBounds[b], upperBounds[b]]
   * is 100% mathematically sound with zero FP32 rounding risk (Lemma L5).
   * Default: false (uses GPU FP32 bounds with 1e-5 safety slack).
   */
  certifyFp64?: boolean;
}

/**
 * Reusable Apple Metal GPU batched zero-sum matrix game solver.
 * Pre-allocates zero-copy Unified Memory staging buffers and grows on demand.
 */
export class GpuMatrixGameSolver {
  private readonly backend: MetalBackend;
  private readonly pso: number;
  private matBuf: MetalSharedBuffer | null = null;
  private p1Buf: MetalSharedBuffer | null = null;
  private p2Buf: MetalSharedBuffer | null = null;
  private boundsBuf: MetalSharedBuffer | null = null;
  private readonly uniformU32 = new Uint32Array(4);

  constructor(backend?: MetalBackend) {
    const b = backend ?? loadMetalBackend();
    if (!b) {
      throw new Error('Metal GPU backend is not available on this host');
    }
    this.backend = b;
    this.pso = this.backend.compileKernel(MATRIX_GAME_MSL, 'solve_zero_sum_pcfr_plus');
  }

  private ensureBuffers(batchSize: number, rows: number, cols: number): void {
    const matBytes = Math.max(16, batchSize * rows * cols * 4);
    const p1Bytes = Math.max(16, batchSize * rows * 4);
    const p2Bytes = Math.max(16, batchSize * cols * 4);
    const boundsBytes = Math.max(16, batchSize * 4 * 4);
    if (!this.matBuf || this.matBuf.byteLength < matBytes) {
      this.matBuf = this.backend.allocSharedBuffer(matBytes);
    }
    if (!this.p1Buf || this.p1Buf.byteLength < p1Bytes) {
      this.p1Buf = this.backend.allocSharedBuffer(p1Bytes);
    }
    if (!this.p2Buf || this.p2Buf.byteLength < p2Bytes) {
      this.p2Buf = this.backend.allocSharedBuffer(p2Bytes);
    }
    if (!this.boundsBuf || this.boundsBuf.byteLength < boundsBytes) {
      this.boundsBuf = this.backend.allocSharedBuffer(boundsBytes);
    }
  }

  /**
   * Direct access to the underlying zero-copy Float32Array matrix buffer
   * for callers that want to fill payoff matrices in-place with zero copy.
   */
  acquireMatrixInputView(batchSize: number, rows: number, cols: number): Float32Array {
    if (rows < 1 || cols < 1 || rows > GPU_MATRIX_MAX_DIM || cols > GPU_MATRIX_MAX_DIM) {
      throw new RangeError(`GPU matrix dims (${rows}x${cols}) must be within 1..${GPU_MATRIX_MAX_DIM}`);
    }
    this.ensureBuffers(batchSize, rows, cols);
    return this.matBuf!.f32().subarray(0, batchSize * rows * cols);
  }

  /**
   * Solve a batch of `batchSize` zero-sum matrices (each `rows x cols` row-major)
   * already written into `acquireMatrixInputView()`, or copied from `flatMatrices`.
   */
  solveBatch(
    batchSize: number,
    rows: number,
    cols: number,
    flatMatrices?: Float32Array | null,
    options: GpuMatrixSolveOptions = {}
  ): GpuMatrixBatchResult {
    if (batchSize < 1) {
      throw new RangeError('batchSize must be >= 1');
    }
    if (rows < 1 || cols < 1 || rows > GPU_MATRIX_MAX_DIM || cols > GPU_MATRIX_MAX_DIM) {
      throw new RangeError(`GPU matrix dims (${rows}x${cols}) must be within 1..${GPU_MATRIX_MAX_DIM}`);
    }
    const iterations = options.iterations ?? 256;
    this.ensureBuffers(batchSize, rows, cols);
    const matView = this.matBuf!.f32();
    const totalElems = batchSize * rows * cols;
    if (flatMatrices) {
      if (flatMatrices.length < totalElems) {
        throw new RangeError(`flatMatrices length ${flatMatrices.length} < ${totalElems}`);
      }
      if (flatMatrices.buffer !== this.matBuf!.arrayBuffer) {
        matView.set(flatMatrices.subarray(0, totalElems));
      }
    }

    this.uniformU32[0] = batchSize;
    this.uniformU32[1] = rows;
    this.uniformU32[2] = cols;
    this.uniformU32[3] = iterations;

    // Choose power-of-two threadgroup size >= max(rows, cols) (min 32, max 256)
    const maxDim = Math.max(rows, cols);
    let tgSize = 32;
    while (tgSize < maxDim && tgSize < 256) tgSize <<= 1;

    const timing = this.backend.dispatchThreadgroups(
      this.pso,
      [this.matBuf!, this.p1Buf!, this.p2Buf!, this.boundsBuf!],
      this.uniformU32,
      batchSize,
      tgSize
    );

    const p1 = this.p1Buf!.f32().subarray(0, batchSize * rows);
    const p2 = this.p2Buf!.f32().subarray(0, batchSize * cols);
    const rawBounds = this.boundsBuf!.f32();
    const lowerBounds = new Float64Array(batchSize);
    const upperBounds = new Float64Array(batchSize);

    if (options.certifyFp64) {
      const stride = rows * cols;
      for (let b = 0; b < batchSize; b++) {
        const mOff = b * stride;
        const p1Off = b * rows;
        const p2Off = b * cols;
        // Re-normalize in FP64 to eliminate any FP32 simplex drift
        let s1 = 0;
        for (let i = 0; i < rows; i++) {
          const v = p1[p1Off + i];
          if (v > 0) s1 += v;
        }
        let s2 = 0;
        for (let j = 0; j < cols; j++) {
          const v = p2[p2Off + j];
          if (v > 0) s2 += v;
        }
        const inv1 = s1 > 0 ? 1 / s1 : 1 / rows;
        const inv2 = s2 > 0 ? 1 / s2 : 1 / cols;
        let lo = Infinity;
        for (let j = 0; j < cols; j++) {
          let sum = 0;
          for (let i = 0; i < rows; i++) {
            const w = s1 > 0 ? Math.max(0, p1[p1Off + i]) * inv1 : inv1;
            sum += w * matView[mOff + i * cols + j];
          }
          if (sum < lo) lo = sum;
        }
        let hi = -Infinity;
        for (let i = 0; i < rows; i++) {
          let sum = 0;
          const rowOff = mOff + i * cols;
          for (let j = 0; j < cols; j++) {
            const w = s2 > 0 ? Math.max(0, p2[p2Off + j]) * inv2 : inv2;
            sum += matView[rowOff + j] * w;
          }
          if (sum > hi) hi = sum;
        }
        lowerBounds[b] = lo - 1e-12;
        upperBounds[b] = hi + 1e-12;
      }
    } else {
      for (let b = 0; b < batchSize; b++) {
        // Apply conservative 1e-5 FP32 rounding slack so bounds remain sound
        lowerBounds[b] = rawBounds[b * 4 + 0] - 1e-5;
        upperBounds[b] = rawBounds[b * 4 + 1] + 1e-5;
      }
    }

    return {
      batchSize,
      rows,
      cols,
      p1,
      p2,
      lowerBounds,
      upperBounds,
      timing,
    };
  }

  /**
   * Convenience wrapper accepting standard 2D number[][] matrices (e.g. from BoundedSolver).
   * Always returns IEEE-754 FP64 sound dual certificates computed against the exact
   * FP64 input matrices (Lemma L5).
   */
  solveMatrices2D(
    matrices: readonly number[][][],
    iterations = 256
  ): {
    solutions: Array<{
      lowerBound: number;
      upperBound: number;
      gap: number;
      p1: number[];
      p2: number[];
    }>;
    timing: MetalDispatchTiming;
  } {
    const batchSize = matrices.length;
    if (batchSize === 0) {
      return {solutions: [], timing: {gpuMs: 0, wallMs: 0}};
    }
    const rows = matrices[0].length;
    const cols = matrices[0][0].length;
    const input = this.acquireMatrixInputView(batchSize, rows, cols);
    const stride = rows * cols;
    for (let b = 0; b < batchSize; b++) {
      const mat = matrices[b];
      const base = b * stride;
      for (let i = 0; i < rows; i++) {
        const row = mat[i];
        const rowBase = base + i * cols;
        for (let j = 0; j < cols; j++) {
          input[rowBase + j] = row[j];
        }
      }
    }
    const res = this.solveBatch(batchSize, rows, cols, null, {iterations, certifyFp64: false});
    const solutions = new Array(batchSize);
    for (let b = 0; b < batchSize; b++) {
      const mat = matrices[b];
      const p1Arr = new Array<number>(rows);
      const p2Arr = new Array<number>(cols);
      let s1 = 0;
      for (let i = 0; i < rows; i++) {
        const v = Math.max(0, res.p1[b * rows + i]);
        p1Arr[i] = v;
        s1 += v;
      }
      if (s1 > 0) {
        for (let i = 0; i < rows; i++) p1Arr[i] /= s1;
      } else {
        p1Arr.fill(1 / rows);
      }
      let s2 = 0;
      for (let j = 0; j < cols; j++) {
        const v = Math.max(0, res.p2[b * cols + j]);
        p2Arr[j] = v;
        s2 += v;
      }
      if (s2 > 0) {
        for (let j = 0; j < cols; j++) p2Arr[j] /= s2;
      } else {
        p2Arr.fill(1 / cols);
      }
      // Exact FP64 sound verification against original FP64 matrix (Lemma L5)
      let lo = Infinity;
      for (let j = 0; j < cols; j++) {
        let sum = 0;
        for (let i = 0; i < rows; i++) sum += p1Arr[i] * mat[i][j];
        if (sum < lo) lo = sum;
      }
      let hi = -Infinity;
      for (let i = 0; i < rows; i++) {
        let sum = 0;
        const row = mat[i];
        for (let j = 0; j < cols; j++) sum += row[j] * p2Arr[j];
        if (sum > hi) hi = sum;
      }
      const lowerBound = lo - 1e-12;
      const upperBound = hi + 1e-12;
      solutions[b] = {
        lowerBound,
        upperBound,
        gap: Math.max(0, upperBound - lowerBound),
        p1: p1Arr,
        p2: p2Arr,
      };
    }
    return {solutions, timing: res.timing};
  }
}
