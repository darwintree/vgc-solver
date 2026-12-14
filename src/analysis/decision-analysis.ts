import type {StrategyEntry} from '../types';
import {difference, EPS, expectedScore, probabilityCap, verifyWeights} from './certificate-math';

type Matrix = readonly (readonly number[])[];
type Label = string | number;
type Strategy = readonly (number | StrategyEntry)[];

export interface DecisionInput {
  payoffMatrixLower: Matrix;
  payoffMatrixUpper: Matrix;
  lowerBound: number;
  upperBound: number;
  p1Strategy?: Strategy;
  p2Strategy?: Strategy;
  p1Labels?: readonly Label[];
  p2Labels?: readonly Label[];
  /** Maximum pure commitment regret in utility units. Defaults to zero. */
  epsilon?: number;
}

export interface Interval {
  lowerBound: number;
  upperBound: number;
  width: number;
}

export interface StrictDominance {
  round: number;
  dominatorIndex: number;
  margin: number;
}

export type DecisionStatus = 'excluded' | 'bounded_weight' | 'pure_suboptimal' | 'guaranteed_safe' | 'unresolved';

export interface ActionAnalysis {
  index: number;
  label: Label;
  counterLabel: Label;
  /** Security and regret are in the acting player's utility. */
  securityInterval: Interval;
  regretInterval: Interval;
  /** Committing with probability one loses value. Mixing can still be optimal. */
  pureSuboptimal: boolean;
  /** From the opposing witness alone, independent of dominance. */
  equilibriumProbUpperBound: number;
  strictDominance: StrictDominance | null;
  excludedFromEquilibrium: boolean;
  guaranteedEpsilonOptimal: boolean;
  status: DecisionStatus;
}

export interface RowAnalysis extends ActionAnalysis {
  worstFloorCol: number;
  bestCounterCol: number;
  bestP2ResponseCeil: number;
  excludedP2Responses: number[];
}

export interface ColumnAnalysis extends ActionAnalysis {
  securityIntervalP1: Interval;
  worstCeilRow: number;
  bestCounterRow: number;
  bestP1ResponseFloor: number;
  excludedP1Responses: number[];
}

export interface ActionSummary {
  totalActions: number;
  excludedCount: number;
  /** Counts include certified zero caps. Thresholds are 5% and 20%. */
  probCapBelow05Count: number;
  probCapBelow20Count: number;
  pureSuboptimalCount: number;
  guaranteedSafeCount: number;
  unresolvedCount: number;
  conditionalExclusionPairs: number;
  conditionalExclusionRate: number;
}

export interface MatrixSummary {
  totalCells: number;
  unknownCells: number;
  fractionUnknown: number;
  /** Linearly interpolated empirical quantiles in utility units. */
  widthQuantiles: {p10: number; p25: number; p50: number; p75: number; p90: number; mean: number} | null;
  /** Utility width at most 0.5, 0.2 and 0.04 respectively. */
  cellsWithin05: number;
  cellsWithin02: number;
  cellsWithin004: number;
}

export interface StrategyWitness {
  source: 'lower_matrix' | 'upper_matrix';
  valid: boolean;
  normalized: boolean;
  /** Whether this strategy by itself proves the solver's corresponding endpoint. */
  supportsReportedBound: boolean;
  /** P1 utility against each pure opposing action, rounded towards safety. */
  payoffs: number[];
}

export interface DecisionAnalysis {
  utilityInterval: Interval;
  /** P(win) + 0.5 * P(draw), from P1's perspective. */
  expectedScoreInterval: Interval;
  certifiedLower: number;
  certifiedUpper: number;
  p1WitnessLower: number | null;
  p2WitnessUpper: number | null;
  witnesses: {p1: StrategyWitness; p2: StrategyWitness};
  anomalies: string[];
  epsilon: number;
  p1Actions: RowAnalysis[];
  p2Actions: ColumnAnalysis[];
  pairIntervals: Interval[][];
  matrix: MatrixSummary;
  p1Summary: ActionSummary;
  p2Summary: ActionSummary;
}

function interval(lowerBound: number, upperBound: number): Interval {
  return {lowerBound, upperBound, width: upperBound - lowerBound};
}

function validUtility(value: number) {
  return Number.isFinite(value) && value >= -1 && value <= 1;
}

function dimensions(L: Matrix, U: Matrix) {
  const m = L.length;
  const n = L[0]?.length ?? 0;
  if (U.length !== m || (m && !n)) throw new RangeError('Incompatible payoff matrices');
  for (let i = 0; i < m; i++) {
    if (L[i]?.length !== n || U[i]?.length !== n) throw new RangeError('Expected rectangular payoff matrices');
    for (let j = 0; j < n; j++) {
      if (!validUtility(L[i][j]) || !validUtility(U[i][j]) || L[i][j] > U[i][j]) {
        throw new RangeError(`Invalid utility interval at [${i}, ${j}]`);
      }
    }
  }
  return {m, n};
}

function labels(size: number, strategy?: Strategy, names?: readonly Label[]): Label[] {
  return Array.from({length: size}, (_, i) => {
    const entry = strategy?.[i];
    return names?.[i] ?? (typeof entry === 'object' ? entry?.action : undefined) ?? i;
  });
}

function verify(
  side: 'p1' | 'p2', strategy: Strategy | undefined, size: number, replies: Matrix,
  reported: number, anomalies: string[],
): StrategyWitness {
  const up = side === 'p2';
  const source = up ? 'upper_matrix' : 'lower_matrix';
  const weights = Array.from(strategy ?? [], entry => typeof entry === 'number' ? entry : entry?.probability);
  const simplex = verifyWeights(weights, size);
  if (!simplex) {
    if (size || weights.length) anomalies.push(`${side} strategy is missing or outside the simplex`);
    return {source, valid: false, normalized: false, supportsReportedBound: false, payoffs: []};
  }
  const payoffs = replies.map(values => simplex.expectation(values, up));
  const supportsReportedBound = payoffs.every(v => up ? v <= reported : v >= reported);
  return {source, valid: true, normalized: simplex.normalized, supportsReportedBound, payoffs};
}

function extrema(values: readonly number[], maximize: boolean) {
  let index = 0;
  for (let i = 1; i < values.length; i++) {
    if (maximize ? values[i] > values[index] : values[i] < values[index]) index = i;
  }
  return {index, value: values[index]};
}

function margin(high: number, low: number) {
  return high - low > EPS ? difference(high, low, false) : 0;
}

// Both sides use the same survivor sets throughout a round. Only strict
// separation on every live opponent action permits removal in the next round.
function dominance(L: Matrix, U: Matrix, m: number, n: number) {
  const rows = Array<StrictDominance | null>(m).fill(null);
  const cols = Array<StrictDominance | null>(n).fill(null);
  let liveRows = rows.map((_, i) => i);
  let liveCols = cols.map((_, j) => j);
  for (let round = 1; ; round++) {
    function eliminate(
      actions: number[], opponents: number[], proofs: (StrictDominance | null)[],
      separation: (a: number, k: number, b: number) => number,
    ) {
      for (const a of actions) {
        for (const k of actions) {
          if (a === k) continue;
          let margin = Infinity;
          for (const b of opponents) {
            margin = Math.min(margin, separation(a, k, b));
            if (margin <= EPS) break;
          }
          if (margin > EPS) {
            proofs[a] = {round, dominatorIndex: k, margin};
            break;
          }
        }
      }
    }
    eliminate(liveRows, liveCols, rows, (a, k, b) => margin(L[k][b], U[a][b]));
    eliminate(liveCols, liveRows, cols, (b, k, a) => margin(L[a][b], U[a][k]));
    const before = liveRows.length + liveCols.length;
    liveRows = liveRows.filter(i => !rows[i]);
    liveCols = liveCols.filter(j => !cols[j]);
    if (before === liveRows.length + liveCols.length) return {rows, cols};
  }
}

function classify(
  index: number, label: Label, counterLabel: Label, securityInterval: Interval,
  lower: number, upper: number, epsilon: number, equilibriumProbUpperBound: number,
  strictDominance: StrictDominance | null,
): ActionAnalysis {
  const regretInterval = interval(
    Math.max(0, difference(lower, securityInterval.upperBound, false)),
    Math.max(0, difference(upper, securityInterval.lowerBound, true)),
  );
  const pureSuboptimal = regretInterval.lowerBound > EPS;
  const guaranteedEpsilonOptimal = regretInterval.upperBound <= epsilon;
  const excludedFromEquilibrium = strictDominance !== null || equilibriumProbUpperBound === 0;
  const status = excludedFromEquilibrium ? 'excluded'
    : equilibriumProbUpperBound < 1 ? 'bounded_weight'
    : pureSuboptimal ? 'pure_suboptimal'
    : guaranteedEpsilonOptimal ? 'guaranteed_safe' : 'unresolved';
  return {
    index, label, counterLabel, securityInterval, regretInterval, pureSuboptimal,
    equilibriumProbUpperBound, strictDominance, excludedFromEquilibrium, guaranteedEpsilonOptimal, status,
  };
}

function summarize(actions: ActionAnalysis[], conditionalExclusionPairs: number, cells: number): ActionSummary {
  return {
    totalActions: actions.length,
    excludedCount: actions.filter(a => a.excludedFromEquilibrium).length,
    probCapBelow05Count: actions.filter(a => a.equilibriumProbUpperBound < 0.05).length,
    probCapBelow20Count: actions.filter(a => a.equilibriumProbUpperBound < 0.2).length,
    pureSuboptimalCount: actions.filter(a => a.pureSuboptimal).length,
    guaranteedSafeCount: actions.filter(a => a.guaranteedEpsilonOptimal).length,
    unresolvedCount: actions.filter(a => a.status === 'unresolved').length,
    conditionalExclusionPairs,
    conditionalExclusionRate: cells ? conditionalExclusionPairs / cells : 0,
  };
}

function matrixSummary(pairs: Interval[][]): MatrixSummary {
  const widths = pairs.flatMap(row => row.map(cell => cell.width)).sort((a, b) => a - b);
  const totalCells = widths.length;
  const unknownCells = widths.filter(w => w >= 2 - 1e-9).length;
  function quantile(p: number) {
    const pos = p * (totalCells - 1);
    const lo = widths[Math.floor(pos)];
    return lo + (widths[Math.ceil(pos)] - lo) * (pos - Math.floor(pos));
  }
  return {
    totalCells, unknownCells, fractionUnknown: totalCells ? unknownCells / totalCells : 0,
    widthQuantiles: totalCells ? {
      p10: quantile(0.1), p25: quantile(0.25), p50: quantile(0.5), p75: quantile(0.75), p90: quantile(0.9),
      mean: widths.reduce((a, b) => a + b, 0) / totalCells,
    } : null,
    cellsWithin05: widths.filter(w => w <= 0.5).length,
    cellsWithin02: widths.filter(w => w <= 0.2).length,
    cellsWithin004: widths.filter(w => w <= 0.04).length,
  };
}

/**
 * Accepts a BoundedResult or explicit P1-utility intervals. The reported
 * certificate can include evidence beyond either supplied strategy. If it
 * contradicts independent evidence, discard both reported endpoints.
 * Conditional responses live on the opposing action, with original indices.
 */
export function analyzeBoundedResult(input: DecisionInput, epsilon = input.epsilon ?? 0): DecisionAnalysis {
  if (!Number.isFinite(epsilon) || epsilon < 0) throw new RangeError('Expected a nonnegative finite epsilon');
  const {payoffMatrixLower: L, payoffMatrixUpper: U, lowerBound, upperBound} = input;
  const {m, n} = dimensions(L, U);
  const rows = labels(m, input.p1Strategy, input.p1Labels);
  const cols = labels(n, input.p2Strategy, input.p2Labels);
  const LT = cols.map((_, j) => L.map(row => row[j]));
  const UT = cols.map((_, j) => U.map(row => row[j]));
  const anomalies: string[] = [];
  const p1 = verify('p1', input.p1Strategy, m, LT, lowerBound, anomalies);
  const p2 = verify('p2', input.p2Strategy, n, U, upperBound, anomalies);
  const p1WitnessLower = p1.valid ? Math.min(...p1.payoffs) : null;
  const p2WitnessUpper = p2.valid ? Math.max(...p2.payoffs) : null;
  const floors = L.map(row => extrema(row, false));
  const ceilings = UT.map(col => extrema(col, true));
  const independentLower = Math.max(p1WitnessLower ?? -1, ...floors.map(x => x.value));
  const independentUpper = Math.min(p2WitnessUpper ?? 1, ...ceilings.map(x => x.value));
  const consistent = validUtility(lowerBound) && validUtility(upperBound) &&
    Math.max(lowerBound, independentLower) <= Math.min(upperBound, independentUpper);
  if (!consistent) anomalies.push('Invalid or crossing root bounds. Using independent matrix witnesses.');
  const utilityInterval = consistent ? interval(lowerBound, upperBound) : interval(independentLower, independentUpper);
  const {lowerBound: lo, upperBound: hi} = utilityInterval;
  const l = Math.max(lo, p1WitnessLower ?? -1);
  const u = Math.min(hi, p2WitnessUpper ?? 1);
  const strict = dominance(L, U, m, n);

  const p1Actions = rows.map((label, i): RowAnalysis => {
    const floor = floors[i];
    const counter = extrema(U[i], false);
    const security = interval(floor.value, counter.value);
    const cap = p2WitnessUpper !== null ? probabilityCap(l, p2WitnessUpper, p2.payoffs[i]) : 1;
    return {
      ...classify(i, label, cols[counter.index], security, l, u, epsilon, cap, strict.rows[i]),
      worstFloorCol: floor.index,
      bestCounterCol: counter.index,
      bestP2ResponseCeil: counter.value,
      excludedP2Responses: L[i].flatMap((v, j) => v - counter.value > EPS ? [j] : []),
    };
  });
  const p2Actions = cols.map((label, j): ColumnAnalysis => {
    const ceil = ceilings[j];
    const counter = extrema(LT[j], true);
    // Convert to P2's maximizing problem by negating and swapping endpoints.
    const security = interval(-ceil.value || 0, -counter.value || 0);
    const cap = p1WitnessLower !== null ? probabilityCap(-u, -p1WitnessLower, -p1.payoffs[j]) : 1;
    return {
      ...classify(j, label, rows[counter.index], security, -u, -l, epsilon, cap, strict.cols[j]),
      securityIntervalP1: interval(counter.value, ceil.value),
      worstCeilRow: ceil.index,
      bestCounterRow: counter.index,
      bestP1ResponseFloor: counter.value,
      excludedP1Responses: UT[j].flatMap((v, i) => counter.value - v > EPS ? [i] : []),
    };
  });
  const pairIntervals = L.map((row, i) => row.map((v, j) => interval(v, U[i][j])));
  return {
    utilityInterval,
    expectedScoreInterval: interval(expectedScore(lo, false), expectedScore(hi, true)),
    certifiedLower: l, certifiedUpper: u,
    p1WitnessLower, p2WitnessUpper, witnesses: {p1, p2}, anomalies, epsilon,
    p1Actions, p2Actions, pairIntervals, matrix: matrixSummary(pairIntervals),
    p1Summary: summarize(p1Actions, p2Actions.reduce((s, c) => s + c.excludedP1Responses.length, 0), m * n),
    p2Summary: summarize(p2Actions, p1Actions.reduce((s, r) => s + r.excludedP2Responses.length, 0), m * n),
  };
}
