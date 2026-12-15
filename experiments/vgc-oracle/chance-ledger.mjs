import {minNormal, units, visitMasses} from './mass.mjs';
import {difference, rawTransitionBounds, TransitionWeights} from '../../dist/src/analysis/certificate-math.js';

const tolerance = 1e-9;
const unknown = [-1, 1];
const partitions = new WeakMap();

function freezePartition({remainingMass, outcomes}) {
  if (!Number.isFinite(remainingMass) || remainingMass < 0 || remainingMass > 1 + tolerance ||
      !Array.isArray(outcomes)) throw new Error('Invalid remaining mass or outcomes');
  const entries = Array.from({length: outcomes.length}, (_, i) => {
    const o = outcomes[i];
    const {probability} = o;
    const variants = ['terminal', 'childKey', 'forced', 'unresolved'].filter(k => Object.hasOwn(o, k));
    if (!Number.isFinite(probability) || probability <= 0 || probability > 1 + tolerance || variants.length !== 1) {
      throw new Error('Invalid chance outcome or probability');
    }
    const [kind] = variants;
    const value = o[kind];
    if (kind === 'forced' && value) return Object.freeze({probability, forced: freezePartition(value)});
    if (kind === 'terminal' && [-1, 0, 1].includes(value)) return Object.freeze({probability, terminal: value});
    if (kind === 'childKey' && typeof value === 'string' && value) return Object.freeze({probability, childKey: value});
    if (kind === 'unresolved' && value === true) return Object.freeze({probability, unresolved: true});
    throw new Error('Invalid chance outcome payload');
  });
  // Unknown mass participates in the denominator just like an explicit leaf.
  const all = [...entries, {probability: remainingMass}];
  const normalized = new TransitionWeights(all, {remaining: 0, incomplete: false, tolerance});
  const incomplete = remainingMass ? new TransitionWeights(entries,
    {remaining: remainingMass, incomplete: true, tolerance}) : null;
  const raw = all.map(({probability: p}) => ({probability: p && p < minNormal ? minNormal : p}));
  const part = Object.freeze({remainingMass, outcomes: Object.freeze(entries)});
  partitions.set(part, {normalized, incomplete, raw});
  return part;
}

function evaluate(part, states, bestFor) {
  const {normalized, incomplete, raw} = partitions.get(part);
  const acc = normalized.accumulator(), partial = incomplete?.accumulator();
  const intervals = part.outcomes.map(o => {
    let bounds = unknown;
    if (o.probability >= minNormal) {
      if (Object.hasOwn(o, 'forced')) bounds = evaluate(o.forced, states, bestFor);
      else if (Object.hasOwn(o, 'terminal')) bounds = [o.terminal, o.terminal];
      else if (Object.hasOwn(o, 'childKey')) {
        const child = states?.get(o.childKey);
        if (child) {
          const {certifiedLower: l, certifiedUpper: u} = child;
          if (!Number.isFinite(l) || !Number.isFinite(u) || l < -1 || u > 1 || l > u) throw new Error('Invalid child bounds');
          bounds = bestFor === 'upper' ? [l, l] : bestFor === 'lower' ? [u, u] : [l, u];
        }
      }
    }
    return bounds;
  });
  intervals.forEach(([l, u], i) => {
    acc.add(i, l, u);
    partial?.add(i, l, u);
  });
  acc.add(intervals.length, -1, 1);
  const [l, u] = rawTransitionBounds(raw, [...intervals, unknown]);
  const [a, b] = acc.bounds();
  const [c, d] = partial?.bounds() ?? [a, b];
  return [Math.min(l, a, c), Math.max(u, b, d)];
}

// Compare each conditional distribution separately. A replacement can
// spend only deferred leaf mass, never a terminal or a native reserve.
function verifyPartition(before, after) {
  const summarize = part => {
    const children = new Map(), terminals = new Map(), forced = [];
    let total = 0n, deferred = 0n, subnormal = 0n, subnormalCount = 0;
    for (const o of part.outcomes) {
      const p = units(o.probability);
      total += p;
      if (o.probability < minNormal) {
        // Raw bounds charge minNormal once per leaf, even when mass is conserved.
        subnormal += p;
        subnormalCount++;
      } else if (Object.hasOwn(o, 'forced')) forced.push(o);
      else if (Object.hasOwn(o, 'terminal')) terminals.set(o.terminal, (terminals.get(o.terminal) ?? 0n) + p);
      else if (Object.hasOwn(o, 'childKey')) children.set(o.childKey, (children.get(o.childKey) ?? 0n) + p);
      else deferred += p;
    }
    return {children, terminals, forced, total, deferred, subnormal, subnormalCount};
  };
  const a = summarize(before), b = summarize(after);
  // Re-stepping exposes the same binary64 factors. Require exact conservation
  // inside the 1e-9 validity envelope, even for a sub-ulp unknown tail.
  if (before.remainingMass !== after.remainingMass || a.total !== b.total ||
      a.subnormal !== b.subnormal || a.subnormalCount !== b.subnormalCount || b.deferred > a.deferred ||
      a.terminals.size !== b.terminals.size || a.forced.length !== b.forced.length) {
    throw new Error('Inconsistent refinement mass');
  }
  for (const [value, p] of a.terminals) {
    if (b.terminals.get(value) !== p) throw new Error('Changed terminal mass');
  }
  for (const [key, p] of a.children) {
    if ((b.children.get(key) ?? 0n) < p) throw new Error('Lost materialized child mass');
  }
  a.forced.forEach((o, i) => {
    if (o.probability !== b.forced[i].probability) throw new Error('Changed conditional mass');
    verifyPartition(o.forced, b.forced[i].forced);
  });
}

export class ChanceLedger {
  #weights = new Map();
  #inputs;
  #results;

  // The constructor owns and freezes the entire partition. Reject facades
  // and overrides before reading any fields or calling any edge methods.
  static assertOwned(edge) {
    if (!edge || typeof edge !== 'object' || !(#weights in edge) ||
        Object.getPrototypeOf(edge) !== ChanceLedger.prototype) throw new Error('Invalid chance ledger');
  }

  constructor({parentStateKey, row, col, outcomes, remainingMass}) {
    if (typeof parentStateKey !== 'string' || !parentStateKey ||
        ![row, col].every(i => Number.isSafeInteger(i) && i >= 0)) throw new Error('Invalid parent cell');
    this.parentStateKey = parentStateKey;
    this.row = row;
    this.col = col;
    this.partition = freezePartition({remainingMass, outcomes});
    let unresolved = 0n, materialized = 0n, terminal = 0n;
    const round = visitMasses(this.partition, (o, p) => {
      if (!o || o.probability < minNormal || Object.hasOwn(o, 'unresolved')) unresolved += p;
      else if (Object.hasOwn(o, 'terminal')) terminal += p;
      else {
        materialized += p;
        this.#weights.set(o.childKey, (this.#weights.get(o.childKey) ?? 0n) + p);
      }
    });
    this.unresolvedMass = round(unresolved);
    this.materializedMass = round(materialized);
    this.terminalMass = round(terminal);
    for (const [key, p] of this.#weights) this.#weights.set(key, round(p));
    this.childKeys = Object.freeze([...this.#weights.keys()]);
    Object.freeze(this);
  }

  get outcomes() { return this.partition.outcomes; }
  get remainingMass() { return this.partition.remainingMass; }

  // A large projection may have thousands of deferred paths and only
  // a few children. Reuse exact arithmetic only for identical endpoints.
  #evaluate(states, side) {
    const unchanged = this.#inputs && this.childKeys.every(key => {
      const child = states?.get(key), saved = this.#inputs.get(key);
      return child ? saved && saved.certifiedLower === child.certifiedLower &&
        saved.certifiedUpper === child.certifiedUpper : !saved;
    });
    if (!unchanged) {
      this.#inputs = new Map();
      this.#results = new Map();
      for (const key of this.childKeys) {
        const child = states?.get(key);
        if (child) this.#inputs.set(key, {certifiedLower: child.certifiedLower, certifiedUpper: child.certifiedUpper});
      }
    }
    if (!this.#results.has(side)) this.#results.set(side, evaluate(this.partition, this.#inputs, side));
    return this.#results.get(side);
  }

  bounds(states) { return [...this.#evaluate(states)]; }

  weightedContribution(states, side) {
    if (side !== 'upper' && side !== 'lower') throw new Error('Invalid side');
    return this.bounds(states)[side === 'upper' ? 1 : 0];
  }

  // Upper bound on how far the existing children could move this endpoint.
  // Even the optimistic evaluation keeps all unknown paths adverse.
  attainableImprovement(states, side) {
    const current = this.weightedContribution(states, side);
    const [lower, upper] = this.#evaluate(states, side);
    return side === 'upper' ? difference(current, upper, true) : difference(lower, current, true);
  }

  verifyRefinement(next) {
    ChanceLedger.assertOwned(this);
    ChanceLedger.assertOwned(next);
    if (this.parentStateKey !== next.parentStateKey ||
        this.row !== next.row || this.col !== next.col) throw new Error('Refinement cell mismatch');
    verifyPartition(this.partition, next.partition);
    return true;
  }

  refine(next) {
    this.verifyRefinement(next);
    return next;
  }

  weights() { return this.#weights.entries(); }

  children(states) {
    return {bounds: this.bounds(states), weights: new Map(this.#weights)};
  }

  toJSON() {
    const {parentStateKey, row, col, outcomes, remainingMass} = this;
    return {parentStateKey, row, col, outcomes, remainingMass};
  }
}
