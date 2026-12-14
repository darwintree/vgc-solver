import {solveZeroSumMatrix} from '../../dist/src/matrix-game.js';
import {difference, verifyWeights} from '../../dist/src/analysis/certificate-math.js';
import {analyzeBoundedResult} from '../../dist/src/analysis/decision-analysis.js';

// Read each caller-owned index once, independent of array iterators and species.
function snapshot(values, size, error, copy = value => value) {
  if (!Array.isArray(values) || values.length !== size) throw new Error(error);
  return Array.from({length: size}, (_, i) => copy(values[i]));
}

function snapshotMatrix(matrix, rows, cols) {
  return snapshot(matrix, rows, 'Row count mismatch',
    row => snapshot(row, cols, 'Column count mismatch'));
}

function snapshotWitness(weights, size) {
  return weights === undefined ? undefined : snapshot(weights, size, 'Invalid strategy weights');
}

function simplex(weights, size) {
  const verified = Array.isArray(weights) && verifyWeights(weights, size);
  if (!verified) throw new Error('Invalid strategy weights');
  return verified;
}

function columnFloor(L, x, columns) {
  const mix = simplex(x, L.length);
  return Math.min(...columns.map(j => mix.expectation(L.map(row => row[j]), false)));
}

function rowCeiling(U, y) {
  const mix = simplex(y, U[0].length);
  return Math.max(...U.map(row => mix.expectation(row, true)));
}

function validateSupport(indices, size) {
  if (!indices.length || new Set(indices).size !== indices.length ||
      indices.some(j => !Number.isInteger(j) || j < 0 || j >= size)) {
    throw new Error('Invalid support');
  }
}

function lift(weights, indices, size) {
  const full = Array(size).fill(0);
  indices.forEach((j, k) => { full[j] = weights[k]; });
  return full;
}

// Simplex pivots can perturb an equal-weight saddle by one ulp. Only use
// the equal-weight candidate if the independent reply scan improves.
function bestCandidate(weights, evaluate, minimize) {
  const bound = evaluate(weights);
  const count = weights.filter(p => p > 0).length;
  if (count > 1 && weights.some(p => p && p !== 1 / count)) {
    const uniform = weights.map(p => p ? 1 / count : 0);
    const other = evaluate(uniform);
    if (minimize ? other < bound : other > bound) return {weights: uniform, bound: other};
  }
  return {weights, bound};
}

function intersectOwned(game, L, U) {
  // Validate the whole snapshot before committing even incidental improvements.
  const changes = [];
  for (const i of game.rows) {
    for (const j of game.cols) {
      const l = L[i][j], u = U[i][j];
      if (!Number.isFinite(l) || !Number.isFinite(u) || Math.abs(l) > 1 || Math.abs(u) > 1) {
        throw new Error(`Invalid bounds [${l}, ${u}] at (${i}, ${j})`);
      }
      const lower = Math.max(game.L[i][j], l);
      const upper = Math.min(game.U[i][j], u);
      if (lower > upper) throw new Error(`Empty intersection [${lower}, ${upper}] at (${i}, ${j})`);
      if (lower > game.L[i][j] || upper < game.U[i][j]) changes.push({i, j, lower, upper});
    }
  }
  const reductions = game.cols.map(() => 0);
  for (const {i, j, lower, upper} of changes) {
    reductions[j] += game.U[i][j] - upper;
    game.L[i][j] = lower;
    game.U[i][j] = upper;
    game.improved.add(i * game.cols.length + j);
  }
  return {changed: changes.length, reductions};
}

// Only a full reply scan can publish endpoints. Restored witnesses win ties.
function verifyOwned(game, x, y, seed = false) {
  const lower = x === undefined ? null : columnFloor(game.L, x, game.cols);
  const upper = y === undefined ? null : rowCeiling(game.U, y);
  if (x && (lower > game.certifiedLower || (seed && lower === game.certifiedLower))) {
    game.certifiedLower = lower;
    game.x = x;
  }
  if (y && (upper < game.certifiedUpper || (seed && upper === game.certifiedUpper))) {
    game.certifiedUpper = upper;
    game.y = y;
  }
  if (game.certifiedLower > game.certifiedUpper) throw new Error('Crossing strategy certificates');
}

// The session owns the action order. A fingerprint covers both native input buffers.
export class RootLedger {
  constructor({fingerprint, p1Strategy, p2Strategy}) {
    if (!fingerprint) throw new Error('Missing state fingerprint');
    this.fingerprint = fingerprint;
    this.p1Labels = p1Strategy.map(s => s.action);
    this.p2Labels = p2Strategy.map(s => s.action);
    for (const labels of [this.p1Labels, this.p2Labels]) {
      if (!labels.length || labels.some(label => typeof label !== 'string')) throw new Error('Invalid actions');
    }
    this.rows = this.p1Labels.map((_, i) => i);
    this.cols = this.p2Labels.map((_, j) => j);
    this.L = this.rows.map(() => this.cols.map(() => -1));
    this.U = this.rows.map(() => this.cols.map(() => 1));
    this.lpMs = 0;
    this.improved = new Set();
    this.certifiedLower = -1;
    this.certifiedUpper = 1;
    this.x = this.rows.map(i => Number(i === 0));
    this.y = this.cols.map(j => Number(j === 0));
  }

  merge(snapshot) {
    const {fingerprint, p1Strategy, p2Strategy, payoffMatrixLower: L, payoffMatrixUpper: U} = snapshot;
    if (fingerprint !== this.fingerprint) throw new Error('State/context fingerprint mismatch');
    for (const [labels, strategy] of [[this.p1Labels, p1Strategy], [this.p2Labels, p2Strategy]]) {
      if (strategy?.length !== labels.length || labels.some((label, i) => label !== strategy[i]?.action)) {
        throw new Error('Ordered action mismatch');
      }
    }
    return this.intersect(L, U);
  }

  intersect(lower, upper) {
    const L = snapshotMatrix(lower, this.rows.length, this.cols.length);
    const U = snapshotMatrix(upper, this.rows.length, this.cols.length);
    return intersectOwned(this, L, U);
  }

  verify({x, y}, seed = false) {
    verifyOwned(this, snapshotWitness(x, this.rows.length), snapshotWitness(y, this.cols.length), seed);
  }

  solve(matrix) {
    const start = performance.now();
    const solution = solveZeroSumMatrix(matrix);
    this.lpMs += performance.now() - start;
    return solution;
  }

  solveFull() {
    this.verify({x: this.x, y: this.y});
    const {x, y} = this.restricted(this.cols, 0);
    this.verify({x, y});
  }

  // a is a down-rounded guarantee against S2 ONLY. b is an up-rounded
  // guarantee against all rows, with a single shared distribution over S2.
  restricted(columns, target) {
    validateSupport(columns, this.cols.length);
    const project = matrix => columns === this.cols ? matrix : matrix.map(row => columns.map(j => row[j]));
    const lower = this.solve(project(this.L));
    const {weights: x, bound: a} = bestCandidate(lower.p1, w => columnFloor(this.L, w, columns), false);
    const probeY = lift(lower.p2, columns, this.cols.length);
    const candidate = lift(this.solve(project(this.U)).p2, columns, this.cols.length);
    const {weights: y, bound: b} = bestCandidate(candidate, w => rowCeiling(this.U, w), true);
    const status = b <= target ? 'achieved' : a > target ? 'infeasible' : 'insufficient';
    return {a, b, x, y, probeY, status};
  }

  optimisticWitness(side) {
    if (side === 'upper') {
      return bestCandidate(this.solve(this.L).p2, w => rowCeiling(this.L, w), true).weights;
    }
    return bestCandidate(this.solve(this.U).p1, w => columnFloor(this.U, w, this.cols), false).weights;
  }

  lowerSupport(rows) {
    validateSupport(rows, this.rows.length);
    const x = lift(this.solve(rows.map(i => this.L[i])).p1, rows, this.rows.length);
    const mix = simplex(x, this.rows.length);
    const floors = this.cols.map(j => mix.expectation(this.L.map(row => row[j]), false));
    return {x, floors};
  }

  weightedRows(y, target) {
    const mix = simplex(y, this.cols.length);
    // verifyWeights normalizes by the exact mass, which can differ from 1.
    const weights = y.map((p, j) => {
      if (!p || !mix.normalized) return [p, p];
      const unit = this.cols.map(k => Number(k === j));
      return [mix.expectation(unit, false), mix.expectation(unit, true)];
    });
    return this.rows.map(i => {
      const qU = mix.expectation(this.U[i], true);
      const qL = mix.expectation(this.L[i], false);
      const gap = difference(qU, target, true);
      const deficit = Math.max(0, gap);
      // Thresholds guide polling. Only a fresh outward qU can certify a row.
      const thresholds = weights.map(([lo, hi], j) => {
        const p = gap >= 0 ? lo : hi;
        if (!p) return null;
        let threshold = this.U[i][j] - gap / p;
        if (threshold < this.L[i][j] || threshold > 1) return threshold;
        // A nearest-rounded division/subtraction can leave the threshold a
        // fraction too high. Test the proposed endpoint before using it.
        const trial = this.U[i].with(j, threshold);
        while (threshold >= this.L[i][j] && mix.expectation(trial, true) > target) {
          threshold = difference(threshold, Number.EPSILON, false);
          trial[j] = threshold;
        }
        return threshold;
      });
      return {i, qU, qL, deficit, thresholds};
    });
  }

  audit() {
    const result = analyzeBoundedResult({
      payoffMatrixLower: this.L, payoffMatrixUpper: this.U,
      lowerBound: this.certifiedLower, upperBound: this.certifiedUpper,
      p1Strategy: this.x, p2Strategy: this.y, p1Labels: this.p1Labels, p2Labels: this.p2Labels,
    });
    const anomalies = [...result.anomalies];
    for (const [side, witness] of Object.entries(result.witnesses)) {
      if (!witness.supportsReportedBound) anomalies.push(`${side} witness does not support endpoint`);
    }
    return {anomalies, pureUpper: Math.min(...result.p2Actions.map(a => a.securityIntervalP1.upperBound))};
  }
}

export function stateKey(ctxFingerprint, canonicalHex) {
  if (![ctxFingerprint, canonicalHex].every(s => typeof s === 'string' && /^(?:[a-f\d]{2})+$/.test(s))) {
    throw new Error('Invalid canonical state identity');
  }
  return ctxFingerprint + ':' + canonicalHex;
}

// Action identity is the ordered ABI encoding, even when display labels collide.
export class StateLedger extends RootLedger {
  constructor({ctxFingerprint, canonicalHex, canonicalHash, stateBuf, actions1, actions2, fingerprint,
    p1Labels = actions1, p2Labels = actions2}) {
    const key = stateKey(ctxFingerprint, canonicalHex);
    super({fingerprint: fingerprint ?? key, p1Strategy: p1Labels.map(action => ({action})),
      p2Strategy: p2Labels.map(action => ({action}))});
    this.key = key;
    this.ctxFingerprint = ctxFingerprint;
    this.canonicalHex = canonicalHex;
    this.canonicalHash = canonicalHash;
    this.stateBuf = Buffer.from(stateBuf);
    for (const [name, actions, size] of [['actions1', actions1, this.rows.length], ['actions2', actions2, this.cols.length]]) {
      if (actions.length !== size || actions.some(a => typeof a !== 'string' || !/^(?:[a-f\d]{2})+$/.test(a))) {
        throw new Error('Invalid ordered binary actions');
      }
      this[name] = Object.freeze([...actions]);
    }
    // Persist only direct evidence. Derived intersections are replayed from children.
    this.directL = this.L.map(row => [...row]);
    this.directU = this.U.map(row => [...row]);
  }

  merge({key, actions1, actions2, L, U, x, y}, seed = false) {
    if (key !== this.key) throw new Error('Canonical state mismatch');
    for (const [a, b] of [[this.actions1, actions1], [this.actions2, actions2]]) {
      if (a.length !== b?.length || a.some((v, i) => v !== b[i])) throw new Error('Ordered binary action mismatch');
    }
    L = snapshotMatrix(L, this.rows.length, this.cols.length);
    U = snapshotMatrix(U, this.rows.length, this.cols.length);
    x = snapshotWitness(x, this.rows.length);
    y = snapshotWitness(y, this.cols.length);
    if (x !== undefined) simplex(x, this.rows.length);
    if (y !== undefined) simplex(y, this.cols.length);
    const result = intersectOwned(this, L, U);
    for (const i of this.rows) for (const j of this.cols) {
      this.directL[i][j] = Math.max(this.directL[i][j], L[i][j]);
      this.directU[i][j] = Math.min(this.directU[i][j], U[i][j]);
    }
    verifyOwned(this, this.x, this.y);
    verifyOwned(this, x, y, seed);
    return result;
  }

  derive({parentStateKey, row, col}, [lower, upper]) {
    if (parentStateKey !== this.key || !this.rows.includes(row) || !this.cols.includes(col) ||
        !Number.isFinite(lower) || !Number.isFinite(upper)) throw new Error('Invalid parent cell');
    const l = Math.max(this.L[row][col], lower);
    const u = Math.min(this.U[row][col], upper);
    if (l > u) throw new Error('Empty intersection with chance certificate');
    const changed = l > this.L[row][col] || u < this.U[row][col];
    this.L[row][col] = l;
    this.U[row][col] = u;
    return changed;
  }
}
