/**
 * Every finite binary64 is an integer multiple of 2^-1074. Keep weighted
 * sums and normalization exact in those units, then round once outwards.
 * This also preserves exact ties and cancellations for zero-weight proofs.
 */
const bits = new DataView(new ArrayBuffer(8));
const hidden = 1n << 52n;
const one = 1n << 1074n;

function units(x: number): bigint {
  if (x === 0) return 0n;
  bits.setFloat64(0, Math.abs(x));
  const raw = bits.getBigUint64(0);
  const exponent = raw >> 52n;
  const significand = raw & (hidden - 1n);
  const magnitude = exponent === 0n ? significand : (hidden + significand) << (exponent - 1n);
  return x < 0 ? -magnitude : magnitude;
}

/** Round (numerator / denominator) units, with denominator strictly positive. */
function rounded(numerator: bigint, denominator: bigint, up: boolean): number {
  if (numerator === 0n) return 0;
  if (numerator < 0n) return -rounded(-numerator, denominator, !up);
  const whole = numerator / denominator;
  const shift = Math.max(0, whole.toString(2).length - 53);
  let significand = whole >> BigInt(shift);
  if (up && (significand << BigInt(shift)) * denominator < numerator) significand++;
  return Number(significand) * 2 ** (shift - 1074);
}

export const EPS = 1e-11;

export function difference(a: number, b: number, up: boolean): number {
  return rounded(units(a) - units(b), 1n, up);
}

export function verifyWeights(weights: number[], size: number) {
  if (weights.length !== size || !size ||
      !weights.every(p => Number.isFinite(p) && p >= 0 && p <= 1)) return null;
  const mass = weights.map(units);
  const total = mass.reduce((a, b) => a + b, 0n);
  const tolerance = units(EPS);
  if (total < one - tolerance || total > one + tolerance) return null;
  return {
    normalized: total !== one,
    expectation(values: readonly number[], up: boolean) {
      let sum = 0n;
      for (let i = 0; i < size; i++) {
        if (mass[i]) sum += mass[i] * units(values[i]);
      }
      return rounded(sum, total, up);
    },
  };
}

/**
 * In the acting player's utility, v >= floor and
 * v <= weight * deviation + (1 - weight) * ceiling.
 * The ratio is monotone in both upper estimates while deviation < floor.
 */
export function probabilityCap(floor: number, ceiling: number, deviation: number): number {
  if (floor > ceiling || deviation >= floor) return 1;
  if (ceiling === floor) return floor - deviation > EPS ? 0 : 1;
  const numerator = units(ceiling) - units(floor);
  const denominator = units(ceiling) - units(deviation);
  return Math.min(1, rounded(numerator * one, denominator, true) + EPS);
}

export function expectedScore(utility: number, up: boolean): number {
  return rounded(one + units(utility), 2n, up);
}

/** Exact relative weights for a stochastic cell. Floating-point
 * probabilities are retained for scheduling and pattern recognition. */
export class TransitionWeights {
  private weights: bigint[];
  private total: bigint;
  private unknown: bigint;

  constructor(
    outcomes: readonly {probability: number}[],
    batch?: {remaining: number; incomplete: boolean; tolerance: number},
  ) {
    this.weights = outcomes.map(o => units(o.probability));
    const completed = this.weights.reduce((a, b) => a + b, 0n);
    this.total = completed;
    if (batch) {
      // A rounded total could admit a completion above the denominator
      // used for earlier batches, invalidating their monotone intersection.
      const actual = completed + units(batch.remaining);
      const tolerance = units(batch.tolerance);
      if (actual < one - tolerance || actual > one + tolerance) {
        throw new Error('Transition probabilities exceed the allowed sum tolerance');
      }
      if (batch.incomplete) this.total = one + tolerance;
    }
    this.unknown = this.total - completed;
    if (this.total <= 0n || this.unknown < 0n) throw new Error('Invalid transition mass');
  }

  get remaining(): number {
    return rounded(this.unknown * one, this.total, true);
  }

  /** Subdivide exactly the parent mass, even if the provided subtotals
   * need renormalization. Reduce the scale before extending all weights. */
  split(index: number, children: readonly {probability: number}[]) {
    const parts = children.map(c => units(c.probability));
    const sum = parts.reduce((a, b) => a + b, 0n);
    const parent = this.weights[index];
    let a = parent;
    let b = sum;
    while (b) [a, b] = [b, a % b];
    const scale = sum / a;
    if (scale !== 1n) {
      this.weights = this.weights.map(w => w * scale);
      this.total *= scale;
      this.unknown *= scale;
    }
    this.weights.splice(index, 1, ...parts.map(w => w * (parent / a)));
  }

  /** A subset of outcomes belonging to an event of known rational mass.
   * Charge a deficit at the adverse endpoint. For excess mass, removing
   * that much of the most favorable utility gives the same correction. */
  event(up: boolean) {
    let mass = 0n;
    let sum = 0n;
    return {
      add: (index: number, value: number) => {
        const w = this.weights[index];
        sum += w * units(value);
        mass += w;
      },
      conditional: (count: number, total: number) => {
        const target = this.total * BigInt(count);
        const gap = target - mass * BigInt(total);
        const correction = (gap < 0n ? -gap : gap) * (up ? one : -one);
        const value = rounded(sum * BigInt(total) + correction, target, up);
        return Math.max(-1, Math.min(1, value));
      },
    };
  }

  accumulator() {
    let lower = -this.unknown * one;
    let upper = -lower;
    return {
      add: (index: number, lo: number, hi: number) => {
        const w = this.weights[index];
        lower += w * units(lo);
        upper += w * units(hi);
      },
      bounds: () => [rounded(lower, this.total, false), rounded(upper, this.total, true)] as const,
    };
  }
}

/** Directed average for events with integer multiplicities (e.g. Protect). */
export function eventAverage(up: boolean, ...events: [number, number][]): number {
  let sum = 0n;
  let total = 0n;
  for (const [count, value] of events) {
    total += BigInt(count);
    sum += BigInt(count) * units(value);
  }
  return rounded(sum, total, up);
}

/** Unnormalized binary64 expectation, charging any missing mass as unknown.
 * Unlike split weights, these probabilities are absolute, in units of 2^-1074. */
export function rawTransitionBounds(outcomes: readonly {probability: number}[], intervals: readonly (readonly [number, number])[]) {
  let missing = one, lower = 0n, upper = 0n;
  for (const [i, {probability}] of outcomes.entries()) {
    const mass = units(probability);
    missing -= mass;
    lower += mass * units(intervals[i][0]);
    upper += mass * units(intervals[i][1]);
  }
  const reserve = missing > 0n ? missing * one : 0n;
  return [rounded(lower - reserve, one, false), rounded(upper + reserve, one, true)] as const;
}
