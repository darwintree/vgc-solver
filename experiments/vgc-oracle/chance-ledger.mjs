import {rawTransitionBounds, TransitionWeights} from '../../dist/src/analysis/certificate-math.js';

const tolerance = 1e-9;
const minNormal = 2 ** -1022;
const unknown = [-1, 1];
const partitions = new WeakMap();

function freezePartition({remainingMass, outcomes}) {
  if (!Number.isFinite(remainingMass) || remainingMass < 0 || remainingMass > 1 + tolerance ||
      !Array.isArray(outcomes)) throw new Error('Invalid remaining mass or outcomes');
  const entries = Array.from(outcomes, o => {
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

function evaluate(part, states) {
  const {normalized, incomplete, raw} = partitions.get(part);
  const acc = normalized.accumulator(), partial = incomplete?.accumulator();
  const intervals = part.outcomes.map(o => {
    let bounds = unknown;
    if (o.probability >= minNormal) {
      if (Object.hasOwn(o, 'forced')) bounds = evaluate(o.forced, states);
      else if (Object.hasOwn(o, 'terminal')) bounds = [o.terminal, o.terminal];
      else if (Object.hasOwn(o, 'childKey')) {
        const child = states.get(o.childKey);
        if (child) {
          const {certifiedLower: l, certifiedUpper: u} = child;
          if (!Number.isFinite(l) || !Number.isFinite(u) || l < -1 || u > 1 || l > u) throw new Error('Invalid child bounds');
          bounds = [l, u];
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

export class ChanceLedger {
  #weights = new Map();

  constructor({parentStateKey, row, col, outcomes, remainingMass}) {
    if (typeof parentStateKey !== 'string' || !parentStateKey ||
        ![row, col].every(i => Number.isSafeInteger(i) && i >= 0)) throw new Error('Invalid parent cell');
    this.parentStateKey = parentStateKey;
    this.row = row;
    this.col = col;
    this.partition = freezePartition({remainingMass, outcomes});
    // Path products are scheduling hints only. Proofs keep nested factors.
    const collect = (part, mass) => {
      for (const o of part.outcomes) {
        if (o.probability < minNormal) continue;
        const p = mass * o.probability;
        if (Object.hasOwn(o, 'forced')) collect(o.forced, p);
        if (Object.hasOwn(o, 'childKey')) this.#weights.set(o.childKey, (this.#weights.get(o.childKey) ?? 0) + p);
      }
    };
    collect(this.partition, 1);
    this.childKeys = Object.freeze([...this.#weights.keys()]);
    Object.freeze(this);
  }

  get outcomes() { return this.partition.outcomes; }
  get remainingMass() { return this.partition.remainingMass; }

  bounds(states) { return evaluate(this.partition, states); }

  children(states) {
    return {bounds: this.bounds(states), weights: new Map(this.#weights)};
  }

  toJSON() {
    const {parentStateKey, row, col, outcomes, remainingMass} = this;
    return {parentStateKey, row, col, outcomes, remainingMass};
  }
}
