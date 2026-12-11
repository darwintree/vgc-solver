import type {Snapshot} from '../types';
import {
  DEFAULT_LOWER,
  DEFAULT_UPPER,
  EPSILON,
  MAX_EXACT_LAZY_WATCHERS_TOTAL,
  MAX_JOINT_ACTIVE_NODES,
  MAX_JOINT_LAZY_WATCHERS,
  MAX_JOINT_WITNESSES,
  MAX_ND_FRONTIER,
  MAX_ND_GROUP_NODES,
  MAX_PP_GROUP_NODES,
  MAX_PP_PROP_DEPTH,
  type BoundedCell,
  type BoundedOutcome,
  type BoundedSearchHost,
  type ExactLazyWatcher,
  type JointMonoPpGroup,
  type JointMonoPpSignature,
  type JointWitness,
  type LazySnapshotBounds,
  type MonotoneGroup,
  type PpGroup,
  type SearchNode,
} from './types';

export function vecDominates(a: number[], b: number[]): boolean {
  if (a.length !== b.length) return false;
  for (let k = 0; k < a.length; k++) {
    if (a[k] < b[k]) return false;
  }
  return true;
}

function ppVectorsCompatible(a: number[], b: number[], threshold: number): boolean {
  if (a.length !== b.length) return false;
  for (let k = 0; k < a.length; k++) {
    if (a[k] !== b[k] && (a[k] <= threshold || b[k] <= threshold)) return false;
  }
  return true;
}

/**
 * Check if a joint witness `w` soundly certifies `target.lower >= w.val`
 * across both conditional/unconditional HP dominance and finite-horizon PP compatibility.
 * Returns the conservatively updated `faintMask` (>= 0) on success, or -1 if inapplicable.
 */
function jointTransferLowerMask(
  w: JointWitness,
  tVec: number[],
  tPp: number[],
  group: JointMonoPpGroup
): number {
  const thr = group.maxPpLossPerTurn * w.depth;
  if (!ppVectorsCompatible(tPp, w.pp, thr)) return -1;
  const sides = group.sides;
  const bits = group.bits;
  const modes = group.modes;
  const wVec = w.vec;
  let outFaint = w.faintMask;
  for (let c = 0; c < wVec.length; c++) {
    const tv = tVec[c];
    const wv = wVec[c];
    if (tv < wv) return -1;
    if (tv > wv) {
      const mode = modes[c];
      if (sides[c] === 0) {
        // P1 HP increased: unconditional (0) always ok; no-drain-opp (1) and survive-self (2) require P1 mon never fainted.
        if (mode !== 0 && (w.faintMask & bits[c]) !== 0) return -1;
      } else {
        // P2 HP decreased: survive-self (2) forbids decreasing opp HP; no-drain-opp (1) requires !usedDrain.
        if (mode === 2) return -1;
        if (mode === 1 && w.usedDrain) return -1;
        // Conservative transitive safety: at strictly lower P2 HP, that P2 mon might now faint.
        outFaint |= bits[c];
      }
    }
  }
  return outFaint;
}

/**
 * Dual of jointTransferLowerMask: check if joint witness `w` soundly certifies
 * `target.upper <= w.val`. Returns updated `faintMask` (>= 0) or -1.
 */
function jointTransferUpperMask(
  w: JointWitness,
  tVec: number[],
  tPp: number[],
  group: JointMonoPpGroup
): number {
  const thr = group.maxPpLossPerTurn * w.depth;
  if (!ppVectorsCompatible(tPp, w.pp, thr)) return -1;
  const sides = group.sides;
  const bits = group.bits;
  const modes = group.modes;
  const wVec = w.vec;
  let outFaint = w.faintMask;
  for (let c = 0; c < wVec.length; c++) {
    const tv = tVec[c];
    const wv = wVec[c];
    if (tv > wv) return -1;
    if (tv < wv) {
      const mode = modes[c];
      if (sides[c] === 1) {
        // P2 HP increased (-hp decreased): unconditional (0) always ok; (1)/(2) require P2 mon never fainted.
        if (mode !== 0 && (w.faintMask & bits[c]) !== 0) return -1;
      } else {
        // P1 HP decreased: survive-self (2) forbids decreasing P1 HP; no-drain-opp (1) requires !usedDrain.
        if (mode === 2) return -1;
        if (mode === 1 && w.usedDrain) return -1;
        outFaint |= bits[c];
      }
    }
  }
  return outFaint;
}

/** True if lower witness `e` covers every target that `c` covers with at least as strong bound & clean witness. */
function jointLowerWitnessDominates(e: JointWitness, c: JointWitness, group: JointMonoPpGroup): boolean {
  if (e.val < c.val - EPSILON || e.depth > c.depth) return false;
  if ((e.faintMask & ~c.faintMask) !== 0) return false;
  if (e.usedDrain && !c.usedDrain) return false;
  const marginE = Math.max(3, group.maxPpLossPerTurn * e.depth + 1);
  if (!ppVectorsCompatible(e.pp, c.pp, marginE - 1)) return false;
  const sides = group.sides;
  const bits = group.bits;
  const modes = group.modes;
  for (let k = 0; k < e.vec.length; k++) {
    const ev = e.vec[k];
    const cv = c.vec[k];
    if (ev > cv) return false;
    if (ev < cv) {
      const mode = modes[k];
      if (sides[k] === 0) {
        if (mode !== 0 && (e.faintMask & bits[k]) !== 0) return false;
      } else {
        if (mode === 2) return false;
        if (mode === 1 && e.usedDrain) return false;
      }
    }
  }
  return true;
}

/** True if upper witness `e` covers every target that `c` covers with at least as strong bound & clean witness. */
function jointUpperWitnessDominates(e: JointWitness, c: JointWitness, group: JointMonoPpGroup): boolean {
  if (e.val > c.val + EPSILON || e.depth > c.depth) return false;
  if ((e.faintMask & ~c.faintMask) !== 0) return false;
  if (e.usedDrain && !c.usedDrain) return false;
  const marginE = Math.max(3, group.maxPpLossPerTurn * e.depth + 1);
  if (!ppVectorsCompatible(e.pp, c.pp, marginE - 1)) return false;
  const sides = group.sides;
  const bits = group.bits;
  const modes = group.modes;
  for (let k = 0; k < e.vec.length; k++) {
    const ev = e.vec[k];
    const cv = c.vec[k];
    if (ev < cv) return false;
    if (ev > cv) {
      const mode = modes[k];
      if (sides[k] === 1) {
        if (mode !== 0 && (e.faintMask & bits[k]) !== 0) return false;
      } else {
        if (mode === 2) return false;
        if (mode === 1 && e.usedDrain) return false;
      }
    }
  }
  return true;
}

/**
 * Exact zero-sum matrix solver with:
 * 1) O(M*N) pure saddle-point fast path, and
 * 2) Exact Double-Oracle (active-submatrix best-response LP) for large matrices
 *    (M > 12 or N > 12), solving only tiny active submatrices while returning a
 *    globally verified exact minimax equilibrium of the full M x N game.
 */

/**
 * Owns all monotone-HP, PP-horizon, joint (HP x PP), and lazy-watcher
 * dominance indices and sound bound propagation across search nodes.
 */
export class DominanceIndex {
  monotoneGroups = new Map<string, MonotoneGroup>();
  ppGroups = new Map<string, PpGroup>();
  jointMonoPpGroups = new Map<string, JointMonoPpGroup>();
  lazyExactWatchers = new Map<string, ExactLazyWatcher[]>();
  lazyExactWatcherCount = 0;

  reset(): void {
    this.monotoneGroups = new Map();
    this.ppGroups = new Map();
    this.jointMonoPpGroups = new Map();
    this.lazyExactWatchers = new Map();
    this.lazyExactWatcherCount = 0;
  }

  takeExactWatchers(key: string): ExactLazyWatcher[] | undefined {
    const list = this.lazyExactWatchers.get(key);
    if (list) {
      this.lazyExactWatchers.delete(key);
      this.lazyExactWatcherCount -= list.length;
    }
    return list;
  }

  registerNode(host: BoundedSearchHost, node: SearchNode): void {
    if (host.adapter.monotoneSignature) this.registerMonotone(host, node);
    if (host.adapter.ppSignature) this.registerPp(host, node);
    if (host.adapter.jointMonoPpSignature) this.registerJointMonoPp(host, node);
  }

  propagateAll(
    host: BoundedSearchHost,
    node: SearchNode,
    lowerImproved: boolean,
    upperImproved: boolean,
    queue: SearchNode[],
    queued: Set<SearchNode>,
  ): void {
    if (!lowerImproved && !upperImproved) return;
    if (node.monoGroup) this.propagateMonotone(host, node, lowerImproved, upperImproved, queue, queued);
    if (node.ppGroup) this.propagatePp(host, node, lowerImproved, upperImproved, queue, queued);
    if (node.jointGroup) this.propagateJointMonoPp(host, node, lowerImproved, upperImproved, queue, queued);
  }

  registerMonotone(host: BoundedSearchHost, node: SearchNode): void {
    const sig = host.adapter.monotoneSignature!(node.snapshot);
    const hasNd = !!(sig && sig.vec && sig.vec.length > 0);
    if (!sig || (!hasNd && sig.h1 === null && sig.h2 === null)) return;
    const kind: 'h1' | 'h2' | '2d' | 'nd' = hasNd
      ? 'nd'
      : sig.h1 !== null && sig.h2 !== null
        ? '2d'
        : sig.h1 !== null ? 'h1' : 'h2';
    let group = this.monotoneGroups.get(sig.groupKey);
    if (!group) {
      group = kind === 'nd'
        ? {kind, nodes: [], lowerFrontier: [], upperFrontier: [], lowerFrontierNd: [], upperFrontierNd: []}
        : {kind, nodes: [], lowerFrontier: [], upperFrontier: []};
      this.monotoneGroups.set(sig.groupKey, group);
    }
    if (group.kind !== kind) return;
    node.monoGroup = group;
    node.monoH1 = sig.h1;
    node.monoH2 = sig.h2;
    node.monoVec = hasNd ? sig.vec! : null;

    if (kind === 'nd') {
      const vec = sig.vec!;
      let bestL = node.lower;
      let bestLDepth = node.lowerDepth;
      let bestLFaint = node.lowerFaintMask;
      let bestLDrain = node.lowerUsedDrain;
      const lf = group.lowerFrontierNd!;
      for (let i = 0; i < lf.length; i++) {
        const f = lf[i];
        if (f.val > bestL && vecDominates(vec, f.vec)) {
          bestL = f.val;
          bestLDepth = f.depth;
          bestLFaint = f.faintMask;
          bestLDrain = f.usedDrain;
        }
      }
      let bestU = node.upper;
      let bestUDepth = node.upperDepth;
      let bestUFaint = node.upperFaintMask;
      let bestUDrain = node.upperUsedDrain;
      const uf = group.upperFrontierNd!;
      for (let i = 0; i < uf.length; i++) {
        const f = uf[i];
        if (f.val < bestU && vecDominates(f.vec, vec)) {
          bestU = f.val;
          bestUDepth = f.depth;
          bestUFaint = f.faintMask;
          bestUDrain = f.usedDrain;
        }
      }
      node.lower = bestL;
      node.lowerDepth = bestLDepth;
      node.lowerFaintMask = bestLFaint;
      node.lowerUsedDrain = bestLDrain;
      if (bestU < bestL) {
        node.upper = bestL;
        node.upperDepth = Math.max(bestLDepth, bestUDepth);
        node.upperFaintMask = bestUFaint;
        node.upperUsedDrain = bestUDrain;
      } else {
        node.upper = bestU;
        node.upperDepth = bestUDepth;
        node.upperFaintMask = bestUFaint;
        node.upperUsedDrain = bestUDrain;
      }
      if (group.nodes.length < MAX_ND_GROUP_NODES) {
        group.nodes.push(node);
      }
      if (bestL > DEFAULT_LOWER + EPSILON || bestU < DEFAULT_UPPER - EPSILON) {
        host.stats.monotoneUpdates++;
      }
      return;
    }

    if (kind !== '2d') {
      const coord = kind === 'h1' ? sig.h1! : -sig.h2!;
      const list = group.nodes;
      let lo = 0;
      let hi = list.length;
      while (lo < hi) {
        const mid = (lo + hi) >>> 1;
        const mc = kind === 'h1' ? list[mid].monoH1! : -list[mid].monoH2!;
        if (mc < coord) lo = mid + 1;
        else hi = mid;
      }
      if (lo > 0 && list[lo - 1].lower > node.lower) {
        node.lower = list[lo - 1].lower;
        node.lowerDepth = list[lo - 1].lowerDepth;
        node.lowerFaintMask = list[lo - 1].lowerFaintMask;
        node.lowerUsedDrain = list[lo - 1].lowerUsedDrain;
      }
      if (lo < list.length && list[lo].upper < node.upper) {
        node.upper = list[lo].upper;
        node.upperDepth = list[lo].upperDepth;
        node.upperFaintMask = list[lo].upperFaintMask;
        node.upperUsedDrain = list[lo].upperUsedDrain;
      }
      if (node.lower > node.upper) {
        node.upper = node.lower;
        node.upperDepth = Math.max(node.lowerDepth, node.upperDepth);
      }
      list.splice(lo, 0, node);
      if (node.lower > DEFAULT_LOWER + EPSILON || node.upper < DEFAULT_UPPER - EPSILON) {
        host.stats.monotoneUpdates++;
      }
      return;
    }

    const h1 = sig.h1!;
    const h2 = sig.h2!;
    let bestL = node.lower;
    let bestLDepth = node.lowerDepth;
    let bestLFaint = node.lowerFaintMask;
    let bestLDrain = node.lowerUsedDrain;
    for (const f of group.lowerFrontier) {
      if (f.h1 <= h1 && f.h2 >= h2 && f.val > bestL) {
        bestL = f.val;
        bestLDepth = f.depth;
        bestLFaint = f.faintMask;
        bestLDrain = f.usedDrain;
      }
    }
    let bestU = node.upper;
    let bestUDepth = node.upperDepth;
    let bestUFaint = node.upperFaintMask;
    let bestUDrain = node.upperUsedDrain;
    for (const f of group.upperFrontier) {
      if (f.h1 >= h1 && f.h2 <= h2 && f.val < bestU) {
        bestU = f.val;
        bestUDepth = f.depth;
        bestUFaint = f.faintMask;
        bestUDrain = f.usedDrain;
      }
    }
    node.lower = bestL;
    node.lowerDepth = bestLDepth;
    node.lowerFaintMask = bestLFaint;
    node.lowerUsedDrain = bestLDrain;
    if (bestU < bestL) {
      node.upper = bestL;
      node.upperDepth = Math.max(bestLDepth, bestUDepth);
      node.upperFaintMask = bestUFaint;
      node.upperUsedDrain = bestUDrain;
    } else {
      node.upper = bestU;
      node.upperDepth = bestUDepth;
      node.upperFaintMask = bestUFaint;
      node.upperUsedDrain = bestUDrain;
    }
    group.nodes.push(node);
    if (bestL > DEFAULT_LOWER + EPSILON || bestU < DEFAULT_UPPER - EPSILON) {
      host.stats.monotoneUpdates++;
    }
  }

  registerPp(host: BoundedSearchHost, node: SearchNode): void {
    const sig = host.adapter.ppSignature!(node.snapshot);
    if (!sig) return;
    let group = this.ppGroups.get(sig.groupKey);
    if (!group) {
      group = {nodes: []};
      this.ppGroups.set(sig.groupKey, group);
    }
    node.ppGroup = group;
    node.ppVec = sig.pp;
    node.ppLossPerTurn = sig.maxPpLossPerTurn;

    const oldLower = node.lower;
    const oldUpper = node.upper;
    for (let i = 0; i < group.nodes.length; i++) {
      const peer = group.nodes[i];
      if (peer.lower > node.lower + EPSILON && peer.lowerDepth > 0 && peer.lowerDepth <= MAX_PP_PROP_DEPTH) {
        if (ppVectorsCompatible(sig.pp, peer.ppVec!, sig.maxPpLossPerTurn * peer.lowerDepth)) {
          node.lower = Math.min(node.upper, peer.lower);
          node.lowerDepth = peer.lowerDepth;
          node.lowerFaintMask = peer.lowerFaintMask;
          node.lowerUsedDrain = peer.lowerUsedDrain;
        }
      }
      if (peer.upper < node.upper - EPSILON && peer.upperDepth > 0 && peer.upperDepth <= MAX_PP_PROP_DEPTH) {
        if (ppVectorsCompatible(sig.pp, peer.ppVec!, sig.maxPpLossPerTurn * peer.upperDepth)) {
          node.upper = Math.max(node.lower, peer.upper);
          node.upperDepth = peer.upperDepth;
          node.upperFaintMask = peer.upperFaintMask;
          node.upperUsedDrain = peer.upperUsedDrain;
        }
      }
    }
    if (group.nodes.length < MAX_PP_GROUP_NODES) {
      group.nodes.push(node);
    }
    if (node.lower > oldLower + EPSILON || node.upper < oldUpper - EPSILON) {
      host.stats.ppBoundUpdates++;
    }
  }

  registerJointMonoPp(host: BoundedSearchHost, node: SearchNode): void {
    const sig = host.adapter.jointMonoPpSignature!(node.snapshot);
    if (!sig || sig.vec.length === 0 || sig.pp.length === 0) return;
    let group = this.jointMonoPpGroups.get(sig.groupKey);
    if (!group) {
      group = {
        sides: sig.sides,
        bits: sig.bits,
        modes: sig.modes,
        maxPpLossPerTurn: sig.maxPpLossPerTurn,
        lowerWitnesses: [],
        upperWitnesses: [],
        activeNodes: [],
        lazyWatchers: [],
      };
      this.jointMonoPpGroups.set(sig.groupKey, group);
    }
    if (group.sides.length !== sig.vec.length) return;
    node.jointGroup = group;
    node.jointVec = sig.vec;
    node.jointPp = sig.pp;

    const oldLower = node.lower;
    const oldUpper = node.upper;
    const lw = group.lowerWitnesses;
    for (let i = 0; i < lw.length; i++) {
      const w = lw[i];
      if (w.val <= node.lower + EPSILON) continue;
      const outFaint = jointTransferLowerMask(w, sig.vec, sig.pp, group);
      if (outFaint >= 0) {
        if (w.val > node.upper) {
          node.lower = node.upper;
          node.lowerDepth = Math.max(w.depth, node.upperDepth);
        } else {
          node.lower = w.val;
          node.lowerDepth = w.depth;
        }
        node.lowerFaintMask = outFaint;
        node.lowerUsedDrain = w.usedDrain;
      }
    }
    const uw = group.upperWitnesses;
    for (let i = 0; i < uw.length; i++) {
      const w = uw[i];
      if (w.val >= node.upper - EPSILON) continue;
      const outFaint = jointTransferUpperMask(w, sig.vec, sig.pp, group);
      if (outFaint >= 0) {
        if (w.val < node.lower) {
          node.upper = node.lower;
          node.upperDepth = Math.max(w.depth, node.lowerDepth);
        } else {
          node.upper = w.val;
          node.upperDepth = w.depth;
        }
        node.upperFaintMask = outFaint;
        node.upperUsedDrain = w.usedDrain;
      }
    }
    if (node.upper - node.lower > 1e-9) {
      if (group.activeNodes.length >= MAX_JOINT_ACTIVE_NODES) {
        // Evict already-resolved activeNodes before capping so fresh nodes always fit.
        let write = 0;
        for (let i = 0; i < group.activeNodes.length; i++) {
          const an = group.activeNodes[i];
          if (an.upper - an.lower > 1e-9) group.activeNodes[write++] = an;
        }
        group.activeNodes.length = write;
      }
      if (group.activeNodes.length < MAX_JOINT_ACTIVE_NODES) {
        group.activeNodes.push(node);
      }
    }
    if (node.lower > oldLower + EPSILON || node.upper < oldUpper - EPSILON) {
      host.stats.ppBoundUpdates++;
    }
  }

  registerLazyWatchers(
    host: BoundedSearchHost,
    parent: SearchNode,
    cell: BoundedCell,
    outcome: BoundedOutcome,
    kind: 0 | 1 | 2,
    key: string,
    jointSig: JointMonoPpSignature | null
  ) {
    if (this.lazyExactWatcherCount < MAX_EXACT_LAZY_WATCHERS_TOTAL) {
      let list = this.lazyExactWatchers.get(key);
      if (!list) {
        list = [];
        this.lazyExactWatchers.set(key, list);
      }
      if (list.length < 128) {
        list.push({parent, cell, outcome, kind});
        this.lazyExactWatcherCount++;
      }
    }
    if (!jointSig || jointSig.vec.length === 0 || jointSig.pp.length === 0) return;
    let group = this.jointMonoPpGroups.get(jointSig.groupKey);
    if (!group) {
      group = {
        sides: jointSig.sides,
        bits: jointSig.bits,
        modes: jointSig.modes,
        maxPpLossPerTurn: jointSig.maxPpLossPerTurn,
        lowerWitnesses: [],
        upperWitnesses: [],
        activeNodes: [],
        lazyWatchers: [],
      };
      this.jointMonoPpGroups.set(jointSig.groupKey, group);
    }
    if (group.sides.length !== jointSig.vec.length) return;
    if (group.lazyWatchers.length >= MAX_JOINT_LAZY_WATCHERS) {
      // Compact materialized or resolved lazy watchers so new rows stay subscribed.
      let write = 0;
      for (let i = 0; i < group.lazyWatchers.length; i++) {
        const w = group.lazyWatchers[i];
        const o = w.outcome;
        const alive = w.kind === 0
          ? (!o.child && !!o.lazySnapshot && (o.lazyUpper ?? DEFAULT_UPPER) - (o.lazyLower ?? DEFAULT_LOWER) > 1e-9)
          : w.kind === 1
            ? (!o.child && !!o.lazyLowerSnapshot && (o.lazyLower ?? DEFAULT_LOWER) < DEFAULT_UPPER - 1e-9)
            : (!o.upperChild && !!o.lazyUpperSnapshot && (o.lazyUpper ?? DEFAULT_UPPER) > DEFAULT_LOWER + 1e-9);
        if (alive) group.lazyWatchers[write++] = w;
      }
      group.lazyWatchers.length = write;
    }
    if (group.lazyWatchers.length < MAX_JOINT_LAZY_WATCHERS) {
      group.lazyWatchers.push({parent, cell, outcome, kind, vec: jointSig.vec, pp: jointSig.pp});
    }
  }


  /**
   * Read-only lookup of existing SearchNode / monotone frontier / PP peer
   * bounds for an unmaterialized snapshot without allocating a SearchNode or
   * polluting monotoneGroups/ppGroups caps.
   */
  queryLazySnapshot(
    host: BoundedSearchHost,
    snapshot: Snapshot,
    loReqNoFaint = 0,
    loReqNoDrain = false,
    hiReqNoFaint = 0,
    hiReqNoDrain = false
  ): {
    node: SearchNode | null;
    key: string;
    jointSig: JointMonoPpSignature | null;
    lower: number;
    upper: number;
    lowerDepth: number;
    upperDepth: number;
    lowerFaintMask: number;
    lowerUsedDrain: boolean;
    upperFaintMask: number;
    upperUsedDrain: boolean;
  } {
    const key = host._key(snapshot);
    const existing = host.nodes.get(key);
    if (existing) {
      return {
        node: existing,
        key,
        jointSig: null,
        lower: existing.lower,
        upper: existing.upper,
        lowerDepth: existing.lowerDepth,
        upperDepth: existing.upperDepth,
        lowerFaintMask: existing.lowerFaintMask,
        lowerUsedDrain: existing.lowerUsedDrain,
        upperFaintMask: existing.upperFaintMask,
        upperUsedDrain: existing.upperUsedDrain,
      };
    }
    let lower = DEFAULT_LOWER;
    let upper = DEFAULT_UPPER;
    let lowerDepth = 0;
    let upperDepth = 0;
    let lowerFaintMask = 0;
    let lowerUsedDrain = false;
    let upperFaintMask = 0;
    let upperUsedDrain = false;
    let jointSig: JointMonoPpSignature | null = null;
    const loClean = (faint: number, drain: boolean) =>
      (loReqNoFaint === 0 || (faint & loReqNoFaint) === 0) && (!loReqNoDrain || !drain);
    const hiClean = (faint: number, drain: boolean) =>
      (hiReqNoFaint === 0 || (faint & hiReqNoFaint) === 0) && (!hiReqNoDrain || !drain);

    if (host.adapter.jointMonoPpSignature) {
      jointSig = host.adapter.jointMonoPpSignature(snapshot);
      if (jointSig && jointSig.vec.length > 0 && jointSig.pp.length > 0) {
        const group = this.jointMonoPpGroups.get(jointSig.groupKey);
        if (group && group.sides.length === jointSig.vec.length) {
          const lw = group.lowerWitnesses;
          for (let i = 0; i < lw.length; i++) {
            const w = lw[i];
            if (w.val <= lower + EPSILON) continue;
            const outFaint = jointTransferLowerMask(w, jointSig.vec, jointSig.pp, group);
            if (outFaint >= 0 && loClean(outFaint, w.usedDrain)) {
              lower = Math.min(upper, w.val);
              lowerDepth = w.depth;
              lowerFaintMask = outFaint;
              lowerUsedDrain = w.usedDrain;
            }
          }
          const uw = group.upperWitnesses;
          for (let i = 0; i < uw.length; i++) {
            const w = uw[i];
            if (w.val >= upper - EPSILON) continue;
            const outFaint = jointTransferUpperMask(w, jointSig.vec, jointSig.pp, group);
            if (outFaint >= 0 && hiClean(outFaint, w.usedDrain)) {
              upper = Math.max(lower, w.val);
              upperDepth = w.depth;
              upperFaintMask = outFaint;
              upperUsedDrain = w.usedDrain;
            }
          }
          if (upper < lower) {
            upper = lower;
            upperDepth = Math.max(lowerDepth, upperDepth);
          }
        }
      }
    }

    if (host.adapter.monotoneSignature && upper - lower > 1e-9) {
      const sig = host.adapter.monotoneSignature(snapshot);
      const hasNd = !!(sig && sig.vec && sig.vec.length > 0);
      if (sig && (hasNd || sig.h1 !== null || sig.h2 !== null)) {
        const group = this.monotoneGroups.get(sig.groupKey);
        if (group) {
          if (group.kind === 'nd' && hasNd) {
            const vec = sig.vec!;
            const lf = group.lowerFrontierNd!;
            for (let i = 0; i < lf.length; i++) {
              const f = lf[i];
              if (f.val > lower && vecDominates(vec, f.vec) && loClean(f.faintMask, f.usedDrain)) {
                lower = f.val;
                lowerDepth = f.depth;
                lowerFaintMask = f.faintMask;
                lowerUsedDrain = f.usedDrain;
              }
            }
            const uf = group.upperFrontierNd!;
            for (let i = 0; i < uf.length; i++) {
              const f = uf[i];
              if (f.val < upper && vecDominates(f.vec, vec) && hiClean(f.faintMask, f.usedDrain)) {
                upper = f.val;
                upperDepth = f.depth;
                upperFaintMask = f.faintMask;
                upperUsedDrain = f.usedDrain;
              }
            }
          } else if (group.kind === '2d' && sig.h1 !== null && sig.h2 !== null) {
            const h1 = sig.h1;
            const h2 = sig.h2;
            for (const f of group.lowerFrontier) {
              if (f.h1 <= h1 && f.h2 >= h2 && f.val > lower && loClean(f.faintMask, f.usedDrain)) {
                lower = f.val;
                lowerDepth = f.depth;
                lowerFaintMask = f.faintMask;
                lowerUsedDrain = f.usedDrain;
              }
            }
            for (const f of group.upperFrontier) {
              if (f.h1 >= h1 && f.h2 <= h2 && f.val < upper && hiClean(f.faintMask, f.usedDrain)) {
                upper = f.val;
                upperDepth = f.depth;
                upperFaintMask = f.faintMask;
                upperUsedDrain = f.usedDrain;
              }
            }
          } else if ((group.kind === 'h1' && sig.h1 !== null) || (group.kind === 'h2' && sig.h2 !== null)) {
            const coord = group.kind === 'h1' ? sig.h1! : -sig.h2!;
            const list = group.nodes;
            let lo = 0;
            let hi = list.length;
            while (lo < hi) {
              const mid = (lo + hi) >>> 1;
              const mc = group.kind === 'h1' ? list[mid].monoH1! : -list[mid].monoH2!;
              if (mc < coord) lo = mid + 1;
              else hi = mid;
            }
            if (lo > 0 && list[lo - 1].lower > lower && loClean(list[lo - 1].lowerFaintMask, list[lo - 1].lowerUsedDrain)) {
              lower = list[lo - 1].lower;
              lowerDepth = list[lo - 1].lowerDepth;
              lowerFaintMask = list[lo - 1].lowerFaintMask;
              lowerUsedDrain = list[lo - 1].lowerUsedDrain;
            }
            if (lo < list.length) {
              const mc = group.kind === 'h1' ? list[lo].monoH1! : -list[lo].monoH2!;
              if (mc === coord && list[lo].lower > lower && loClean(list[lo].lowerFaintMask, list[lo].lowerUsedDrain)) {
                lower = list[lo].lower;
                lowerDepth = list[lo].lowerDepth;
                lowerFaintMask = list[lo].lowerFaintMask;
                lowerUsedDrain = list[lo].lowerUsedDrain;
              }
              if (list[lo].upper < upper && hiClean(list[lo].upperFaintMask, list[lo].upperUsedDrain)) {
                upper = list[lo].upper;
                upperDepth = list[lo].upperDepth;
                upperFaintMask = list[lo].upperFaintMask;
                upperUsedDrain = list[lo].upperUsedDrain;
              }
            }
          }
          if (upper < lower) {
            upper = lower;
            upperDepth = Math.max(lowerDepth, upperDepth);
          }
        }
      }
    }

    if (host.adapter.ppSignature && upper - lower > 1e-9) {
      const sig = host.adapter.ppSignature(snapshot);
      if (sig) {
        const group = this.ppGroups.get(sig.groupKey);
        if (group) {
          const list = group.nodes;
          for (let i = 0; i < list.length; i++) {
            const peer = list[i];
            if (peer.lower > lower + EPSILON && peer.lowerDepth > 0 && peer.lowerDepth <= MAX_PP_PROP_DEPTH &&
                loClean(peer.lowerFaintMask, peer.lowerUsedDrain)) {
              if (ppVectorsCompatible(sig.pp, peer.ppVec!, sig.maxPpLossPerTurn * peer.lowerDepth)) {
                lower = Math.min(upper, peer.lower);
                lowerDepth = peer.lowerDepth;
                lowerFaintMask = peer.lowerFaintMask;
                lowerUsedDrain = peer.lowerUsedDrain;
              }
            }
            if (peer.upper < upper - EPSILON && peer.upperDepth > 0 && peer.upperDepth <= MAX_PP_PROP_DEPTH &&
                hiClean(peer.upperFaintMask, peer.upperUsedDrain)) {
              if (ppVectorsCompatible(sig.pp, peer.ppVec!, sig.maxPpLossPerTurn * peer.upperDepth)) {
                upper = Math.max(lower, peer.upper);
                upperDepth = peer.upperDepth;
                upperFaintMask = peer.upperFaintMask;
                upperUsedDrain = peer.upperUsedDrain;
              }
            }
          }
        }
      }
    }

    return {
      node: null,
      key,
      jointSig,
      lower,
      upper,
      lowerDepth,
      upperDepth,
      lowerFaintMask,
      lowerUsedDrain,
      upperFaintMask,
      upperUsedDrain,
    };
  }


  propagatePp(
    host: BoundedSearchHost,
    source: SearchNode,
    lowerImproved: boolean,
    upperImproved: boolean,
    queue: SearchNode[],
    queued: Set<SearchNode>,
    allowMonoHop = true
  ) {
    const group = source.ppGroup;
    if (!group || !source.ppVec || !source.ppLossPerTurn) return;
    const canLower = lowerImproved && source.lower > DEFAULT_LOWER + EPSILON &&
      source.lowerDepth > 0 && source.lowerDepth <= MAX_PP_PROP_DEPTH;
    const canUpper = upperImproved && source.upper < DEFAULT_UPPER - EPSILON &&
      source.upperDepth > 0 && source.upperDepth <= MAX_PP_PROP_DEPTH;
    if (!canLower && !canUpper) return;

    const lThr = canLower ? source.ppLossPerTurn * source.lowerDepth : 0;
    const uThr = canUpper ? source.ppLossPerTurn * source.upperDepth : 0;
    const srcPp = source.ppVec;
    const list = group.nodes;

    for (let i = 0; i < list.length; i++) {
      const peer = list[i];
      if (peer === source || peer === host.rootNode) continue;
      let pLower = false;
      let pUpper = false;
      if (canLower && peer.lower < source.lower - EPSILON && ppVectorsCompatible(srcPp, peer.ppVec!, lThr)) {
        peer.lower = Math.min(peer.upper, source.lower);
        peer.lowerDepth = source.lowerDepth;
        peer.lowerFaintMask = source.lowerFaintMask;
        peer.lowerUsedDrain = source.lowerUsedDrain;
        host.stats.ppBoundUpdates++;
        pLower = true;
      }
      if (canUpper && peer.upper > source.upper + EPSILON && ppVectorsCompatible(srcPp, peer.ppVec!, uThr)) {
        peer.upper = Math.max(peer.lower, source.upper);
        peer.upperDepth = source.upperDepth;
        peer.upperFaintMask = source.upperFaintMask;
        peer.upperUsedDrain = source.upperUsedDrain;
        host.stats.ppBoundUpdates++;
        pUpper = true;
      }
      if (pLower || pUpper) {
        host._enqueueParentCells(peer, queue, queued);
        if (allowMonoHop && peer.monoGroup) {
          this.propagateMonotone(host, peer, pLower, pUpper, queue, queued, false);
        }
      }
    }
  }

  propagateJointMonoPp(
    host: BoundedSearchHost,
    source: SearchNode,
    lowerImproved: boolean,
    upperImproved: boolean,
    queue: SearchNode[],
    queued: Set<SearchNode>
  ) {
    const group = source.jointGroup;
    if (!group || !source.jointVec || !source.jointPp) return;
    const canLower = lowerImproved && source.lower > DEFAULT_LOWER + EPSILON &&
      source.lowerDepth > 0 && source.lowerDepth <= MAX_PP_PROP_DEPTH;
    const canUpper = upperImproved && source.upper < DEFAULT_UPPER - EPSILON &&
      source.upperDepth > 0 && source.upperDepth <= MAX_PP_PROP_DEPTH;
    if (!canLower && !canUpper) return;

    const enqueueCellParent = (target: SearchNode, cell: BoundedCell) => {
      host._markCellDirty(target, cell);
      if (!queued.has(target)) {
        queued.add(target);
        queue.push(target);
      }
    };
    const enqueueParents = (target: SearchNode) => {
      host._enqueueParentCells(target, queue, queued);
    };

    if (canLower) {
      const cand: JointWitness = {
        vec: source.jointVec,
        pp: source.jointPp,
        val: source.lower,
        depth: source.lowerDepth,
        faintMask: source.lowerFaintMask,
        usedDrain: source.lowerUsedDrain,
      };
      const lw = group.lowerWitnesses;
      let dominated = false;
      for (let i = 0; i < lw.length; i++) {
        if (jointLowerWitnessDominates(lw[i], cand, group)) {
          dominated = true;
          break;
        }
      }
      if (!dominated) {
        let write = 0;
        for (let i = 0; i < lw.length; i++) {
          if (!jointLowerWitnessDominates(cand, lw[i], group)) {
            lw[write++] = lw[i];
          }
        }
        lw.length = write;
        if (lw.length < MAX_JOINT_WITNESSES) {
          lw.push(cand);
        } else {
          let weakIdx = 0;
          for (let i = 1; i < lw.length; i++) {
            if (lw[i].val < lw[weakIdx].val - EPSILON ||
                (Math.abs(lw[i].val - lw[weakIdx].val) <= EPSILON && lw[i].depth > lw[weakIdx].depth)) {
              weakIdx = i;
            }
          }
          if (cand.val > lw[weakIdx].val + EPSILON ||
              (Math.abs(cand.val - lw[weakIdx].val) <= EPSILON && cand.depth < lw[weakIdx].depth)) {
            lw[weakIdx] = cand;
          }
        }

        const active = group.activeNodes;
        let aWrite = 0;
        for (let i = 0; i < active.length; i++) {
          const peer = active[i];
          if (peer !== source && peer !== host.rootNode && peer.lower < cand.val - EPSILON) {
            const outFaint = jointTransferLowerMask(cand, peer.jointVec!, peer.jointPp!, group);
            if (outFaint >= 0) {
              if (cand.val > peer.upper) {
                peer.lower = peer.upper;
                peer.lowerDepth = Math.max(cand.depth, peer.upperDepth);
              } else {
                peer.lower = cand.val;
                peer.lowerDepth = cand.depth;
              }
              peer.lowerFaintMask = outFaint;
              peer.lowerUsedDrain = cand.usedDrain;
              host.stats.ppBoundUpdates++;
              enqueueParents(peer);
            }
          }
          if (peer.upper - peer.lower > 1e-9) {
            active[aWrite++] = peer;
          }
        }
        active.length = aWrite;

        const watchers = group.lazyWatchers;
        let wWrite = 0;
        for (let i = 0; i < watchers.length; i++) {
          const w = watchers[i];
          const o = w.outcome;
          if (w.kind === 0) {
            if (o.child || !o.lazySnapshot) continue;
            if ((o.lazyLower ?? DEFAULT_LOWER) < cand.val - EPSILON) {
              const outFaint = jointTransferLowerMask(cand, w.vec, w.pp, group);
              if (outFaint >= 0) {
                const curU = o.lazyUpper ?? DEFAULT_UPPER;
                if (cand.val > curU) {
                  o.lazyLower = curU;
                  o.lazyLowerDepth = Math.max(cand.depth, o.lazyUpperDepth || 0);
                } else {
                  o.lazyLower = cand.val;
                  o.lazyLowerDepth = cand.depth;
                }
                o.lazyLowerFaintMask = outFaint;
                o.lazyLowerUsedDrain = cand.usedDrain;
                host.stats.ppBoundUpdates++;
                enqueueCellParent(w.parent, w.cell);
              }
            }
            if ((o.lazyUpper ?? DEFAULT_UPPER) - (o.lazyLower ?? DEFAULT_LOWER) > 1e-9) {
              watchers[wWrite++] = w;
            }
          } else if (w.kind === 1) {
            if (o.child || !o.lazyLowerSnapshot) continue;
            const reqFaint = o.lowerReqNoFaintMask || 0;
            const curValid = (o.lazyLower ?? DEFAULT_LOWER) > DEFAULT_LOWER + EPSILON &&
              (reqFaint === 0 || ((o.lazyLowerFaintMask || 0) & reqFaint) === 0) &&
              (!o.lowerReqNoDrain || !o.lazyLowerUsedDrain);
            let effCurL = curValid ? (o.lazyLower ?? DEFAULT_LOWER) : DEFAULT_LOWER;
            if (effCurL < cand.val - EPSILON) {
              const outFaint = jointTransferLowerMask(cand, w.vec, w.pp, group);
              if (outFaint >= 0 &&
                  (reqFaint === 0 || (outFaint & reqFaint) === 0) &&
                  (!o.lowerReqNoDrain || !cand.usedDrain)) {
                o.lazyLower = cand.val;
                o.lazyLowerDepth = cand.depth;
                o.lazyLowerFaintMask = outFaint;
                o.lazyLowerUsedDrain = cand.usedDrain;
                effCurL = cand.val;
                host.stats.ppBoundUpdates++;
                enqueueCellParent(w.parent, w.cell);
              }
            }
            if (effCurL < DEFAULT_UPPER - 1e-9) {
              watchers[wWrite++] = w;
            }
          } else {
            if (!o.upperChild && o.lazyUpperSnapshot) {
              const reqFaint = o.upperReqNoFaintMask || 0;
              const curValid = (o.lazyUpper ?? DEFAULT_UPPER) < DEFAULT_UPPER - EPSILON &&
                (reqFaint === 0 || ((o.lazyUpperFaintMask || 0) & reqFaint) === 0) &&
                (!o.upperReqNoDrain || !o.lazyUpperUsedDrain);
              const effCurU = curValid ? (o.lazyUpper ?? DEFAULT_UPPER) : DEFAULT_UPPER;
              if (effCurU > DEFAULT_LOWER + 1e-9) watchers[wWrite++] = w;
            }
          }
        }
        watchers.length = wWrite;
      }
    }

    if (canUpper) {
      const cand: JointWitness = {
        vec: source.jointVec,
        pp: source.jointPp,
        val: source.upper,
        depth: source.upperDepth,
        faintMask: source.upperFaintMask,
        usedDrain: source.upperUsedDrain,
      };
      const uw = group.upperWitnesses;
      let dominated = false;
      for (let i = 0; i < uw.length; i++) {
        if (jointUpperWitnessDominates(uw[i], cand, group)) {
          dominated = true;
          break;
        }
      }
      if (!dominated) {
        let write = 0;
        for (let i = 0; i < uw.length; i++) {
          if (!jointUpperWitnessDominates(cand, uw[i], group)) {
            uw[write++] = uw[i];
          }
        }
        uw.length = write;
        if (uw.length < MAX_JOINT_WITNESSES) {
          uw.push(cand);
        } else {
          let weakIdx = 0;
          for (let i = 1; i < uw.length; i++) {
            if (uw[i].val > uw[weakIdx].val + EPSILON ||
                (Math.abs(uw[i].val - uw[weakIdx].val) <= EPSILON && uw[i].depth > uw[weakIdx].depth)) {
              weakIdx = i;
            }
          }
          if (cand.val < uw[weakIdx].val - EPSILON ||
              (Math.abs(cand.val - uw[weakIdx].val) <= EPSILON && cand.depth < uw[weakIdx].depth)) {
            uw[weakIdx] = cand;
          }
        }

        const active = group.activeNodes;
        let aWrite = 0;
        for (let i = 0; i < active.length; i++) {
          const peer = active[i];
          if (peer !== source && peer !== host.rootNode && peer.upper > cand.val + EPSILON) {
            const outFaint = jointTransferUpperMask(cand, peer.jointVec!, peer.jointPp!, group);
            if (outFaint >= 0) {
              if (cand.val < peer.lower) {
                peer.upper = peer.lower;
                peer.upperDepth = Math.max(cand.depth, peer.lowerDepth);
              } else {
                peer.upper = cand.val;
                peer.upperDepth = cand.depth;
              }
              peer.upperFaintMask = outFaint;
              peer.upperUsedDrain = cand.usedDrain;
              host.stats.ppBoundUpdates++;
              enqueueParents(peer);
            }
          }
          if (peer.upper - peer.lower > 1e-9) {
            active[aWrite++] = peer;
          }
        }
        active.length = aWrite;

        const watchers = group.lazyWatchers;
        let wWrite = 0;
        for (let i = 0; i < watchers.length; i++) {
          const w = watchers[i];
          const o = w.outcome;
          if (w.kind === 0) {
            if (o.child || !o.lazySnapshot) continue;
            if ((o.lazyUpper ?? DEFAULT_UPPER) > cand.val + EPSILON) {
              const outFaint = jointTransferUpperMask(cand, w.vec, w.pp, group);
              if (outFaint >= 0) {
                const curL = o.lazyLower ?? DEFAULT_LOWER;
                if (cand.val < curL) {
                  o.lazyUpper = curL;
                  o.lazyUpperDepth = Math.max(cand.depth, o.lazyLowerDepth || 0);
                } else {
                  o.lazyUpper = cand.val;
                  o.lazyUpperDepth = cand.depth;
                }
                o.lazyUpperFaintMask = outFaint;
                o.lazyUpperUsedDrain = cand.usedDrain;
                host.stats.ppBoundUpdates++;
                enqueueCellParent(w.parent, w.cell);
              }
            }
            if ((o.lazyUpper ?? DEFAULT_UPPER) - (o.lazyLower ?? DEFAULT_LOWER) > 1e-9) {
              watchers[wWrite++] = w;
            }
          } else if (w.kind === 2) {
            if (o.upperChild || !o.lazyUpperSnapshot) continue;
            const reqFaint = o.upperReqNoFaintMask || 0;
            const curValid = (o.lazyUpper ?? DEFAULT_UPPER) < DEFAULT_UPPER - EPSILON &&
              (reqFaint === 0 || ((o.lazyUpperFaintMask || 0) & reqFaint) === 0) &&
              (!o.upperReqNoDrain || !o.lazyUpperUsedDrain);
            let effCurU = curValid ? (o.lazyUpper ?? DEFAULT_UPPER) : DEFAULT_UPPER;
            if (effCurU > cand.val + EPSILON) {
              const outFaint = jointTransferUpperMask(cand, w.vec, w.pp, group);
              if (outFaint >= 0 &&
                  (reqFaint === 0 || (outFaint & reqFaint) === 0) &&
                  (!o.upperReqNoDrain || !cand.usedDrain)) {
                o.lazyUpper = cand.val;
                o.lazyUpperDepth = cand.depth;
                o.lazyUpperFaintMask = outFaint;
                o.lazyUpperUsedDrain = cand.usedDrain;
                effCurU = cand.val;
                host.stats.ppBoundUpdates++;
                enqueueCellParent(w.parent, w.cell);
              }
            }
            if (effCurU > DEFAULT_LOWER + 1e-9) {
              watchers[wWrite++] = w;
            }
          } else {
            if (!o.child && o.lazyLowerSnapshot) {
              const reqFaint = o.lowerReqNoFaintMask || 0;
              const curValid = (o.lazyLower ?? DEFAULT_LOWER) > DEFAULT_LOWER + EPSILON &&
                (reqFaint === 0 || ((o.lazyLowerFaintMask || 0) & reqFaint) === 0) &&
                (!o.lowerReqNoDrain || !o.lazyLowerUsedDrain);
              const effCurL = curValid ? (o.lazyLower ?? DEFAULT_LOWER) : DEFAULT_LOWER;
              if (effCurL < DEFAULT_UPPER - 1e-9) watchers[wWrite++] = w;
            }
          }
        }
        watchers.length = wWrite;
      }
    }
  }

  propagateMonotone(
    host: BoundedSearchHost,
    source: SearchNode,
    lowerImproved: boolean,
    upperImproved: boolean,
    queue: SearchNode[],
    queued: Set<SearchNode>,
    allowPpHop = true
  ) {
    const group = source.monoGroup;
    if (!group) return;
    const enqueueParents = (peer: SearchNode, pLower: boolean, pUpper: boolean) => {
      host._enqueueParentCells(peer, queue, queued);
      if (allowPpHop && peer.ppGroup) {
        this.propagatePp(host, peer, pLower, pUpper, queue, queued, false);
      }
    };

    if (group.kind === 'nd') {
      const vec = source.monoVec!;
      if (lowerImproved) {
        const lf = group.lowerFrontierNd!;
        let dominated = false;
        for (let i = 0; i < lf.length; i++) {
          const f = lf[i];
          if (f.val >= source.lower - EPSILON && f.depth <= source.lowerDepth &&
              (f.faintMask & ~source.lowerFaintMask) === 0 && (!f.usedDrain || source.lowerUsedDrain) &&
              vecDominates(vec, f.vec)) {
            dominated = true;
            break;
          }
        }
        if (!dominated) {
          let write = 0;
          for (let i = 0; i < lf.length; i++) {
            const f = lf[i];
            if (!(f.val <= source.lower + EPSILON && f.depth >= source.lowerDepth &&
                  (source.lowerFaintMask & ~f.faintMask) === 0 && (!source.lowerUsedDrain || f.usedDrain) &&
                  vecDominates(f.vec, vec))) {
              lf[write++] = f;
            }
          }
          lf.length = write;
          if (lf.length < MAX_ND_FRONTIER) {
            lf.push({
              vec,
              val: source.lower,
              depth: source.lowerDepth,
              faintMask: source.lowerFaintMask,
              usedDrain: source.lowerUsedDrain,
            });
          }
          const list = group.nodes;
          for (let i = 0; i < list.length; i++) {
            const peer = list[i];
            if (peer === source || peer === host.rootNode) continue;
            if (peer.lower < source.lower - EPSILON && vecDominates(peer.monoVec!, vec)) {
              peer.lower = Math.min(peer.upper, source.lower);
              peer.lowerDepth = source.lowerDepth;
              peer.lowerFaintMask = source.lowerFaintMask;
              peer.lowerUsedDrain = source.lowerUsedDrain;
              host.stats.monotoneUpdates++;
              enqueueParents(peer, true, false);
            }
          }
        }
      }
      if (upperImproved) {
        const uf = group.upperFrontierNd!;
        let dominated = false;
        for (let i = 0; i < uf.length; i++) {
          const f = uf[i];
          if (f.val <= source.upper + EPSILON && f.depth <= source.upperDepth &&
              (f.faintMask & ~source.upperFaintMask) === 0 && (!f.usedDrain || source.upperUsedDrain) &&
              vecDominates(f.vec, vec)) {
            dominated = true;
            break;
          }
        }
        if (!dominated) {
          let write = 0;
          for (let i = 0; i < uf.length; i++) {
            const f = uf[i];
            if (!(f.val >= source.upper - EPSILON && f.depth >= source.upperDepth &&
                  (source.upperFaintMask & ~f.faintMask) === 0 && (!source.upperUsedDrain || f.usedDrain) &&
                  vecDominates(vec, f.vec))) {
              uf[write++] = f;
            }
          }
          uf.length = write;
          if (uf.length < MAX_ND_FRONTIER) {
            uf.push({
              vec,
              val: source.upper,
              depth: source.upperDepth,
              faintMask: source.upperFaintMask,
              usedDrain: source.upperUsedDrain,
            });
          }
          const list = group.nodes;
          for (let i = 0; i < list.length; i++) {
            const peer = list[i];
            if (peer === source || peer === host.rootNode) continue;
            if (peer.upper > source.upper + EPSILON && vecDominates(vec, peer.monoVec!)) {
              peer.upper = Math.max(peer.lower, source.upper);
              peer.upperDepth = source.upperDepth;
              peer.upperFaintMask = source.upperFaintMask;
              peer.upperUsedDrain = source.upperUsedDrain;
              host.stats.monotoneUpdates++;
              enqueueParents(peer, false, true);
            }
          }
        }
      }
      return;
    }

    if (group.kind !== '2d') {
      const list = group.nodes;
      const coord = group.kind === 'h1' ? source.monoH1! : -source.monoH2!;
      let lo = 0;
      let hi = list.length;
      while (lo < hi) {
        const mid = (lo + hi) >>> 1;
        const mc = group.kind === 'h1' ? list[mid].monoH1! : -list[mid].monoH2!;
        if (mc < coord) lo = mid + 1;
        else hi = mid;
      }
      if (lowerImproved) {
        for (let k = lo + 1; k < list.length; k++) {
          const peer = list[k];
          if (peer.lower >= source.lower - EPSILON) break;
          if (peer === host.rootNode) continue;
          peer.lower = Math.min(peer.upper, source.lower);
          peer.lowerDepth = source.lowerDepth;
          peer.lowerFaintMask = source.lowerFaintMask;
          peer.lowerUsedDrain = source.lowerUsedDrain;
          host.stats.monotoneUpdates++;
          enqueueParents(peer, true, false);
        }
      }
      if (upperImproved) {
        for (let k = lo - 1; k >= 0; k--) {
          const peer = list[k];
          if (peer.upper <= source.upper + EPSILON) break;
          if (peer === host.rootNode) continue;
          peer.upper = Math.max(peer.lower, source.upper);
          peer.upperDepth = source.upperDepth;
          peer.upperFaintMask = source.upperFaintMask;
          peer.upperUsedDrain = source.upperUsedDrain;
          host.stats.monotoneUpdates++;
          enqueueParents(peer, false, true);
        }
      }
      return;
    }

    const h1 = source.monoH1!;
    const h2 = source.monoH2!;
    if (lowerImproved) {
      let dominated = false;
      for (const f of group.lowerFrontier) {
        if (f.h1 <= h1 && f.h2 >= h2 && f.val >= source.lower - EPSILON && f.depth <= source.lowerDepth &&
            (f.faintMask & ~source.lowerFaintMask) === 0 && (!f.usedDrain || source.lowerUsedDrain)) {
          dominated = true;
          break;
        }
      }
      if (!dominated) {
        group.lowerFrontier = group.lowerFrontier.filter(
          f => !(f.h1 >= h1 && f.h2 <= h2 && f.val <= source.lower + EPSILON && f.depth >= source.lowerDepth &&
                 (source.lowerFaintMask & ~f.faintMask) === 0 && (!source.lowerUsedDrain || f.usedDrain))
        );
        group.lowerFrontier.push({
          h1,
          h2,
          val: source.lower,
          depth: source.lowerDepth,
          faintMask: source.lowerFaintMask,
          usedDrain: source.lowerUsedDrain,
        });
        for (const peer of group.nodes) {
          if (peer === source || peer === host.rootNode) continue;
          if (peer.monoH1! >= h1 && peer.monoH2! <= h2 && peer.lower < source.lower - EPSILON) {
            peer.lower = Math.min(peer.upper, source.lower);
            peer.lowerDepth = source.lowerDepth;
            peer.lowerFaintMask = source.lowerFaintMask;
            peer.lowerUsedDrain = source.lowerUsedDrain;
            host.stats.monotoneUpdates++;
            enqueueParents(peer, true, false);
          }
        }
      }
    }
    if (upperImproved) {
      let dominated = false;
      for (const f of group.upperFrontier) {
        if (f.h1 >= h1 && f.h2 <= h2 && f.val <= source.upper + EPSILON && f.depth <= source.upperDepth &&
            (f.faintMask & ~source.upperFaintMask) === 0 && (!f.usedDrain || source.upperUsedDrain)) {
          dominated = true;
          break;
        }
      }
      if (!dominated) {
        group.upperFrontier = group.upperFrontier.filter(
          f => !(f.h1 <= h1 && f.h2 >= h2 && f.val >= source.upper - EPSILON && f.depth >= source.upperDepth &&
                 (source.upperFaintMask & ~f.faintMask) === 0 && (!source.upperUsedDrain || f.usedDrain))
        );
        group.upperFrontier.push({
          h1,
          h2,
          val: source.upper,
          depth: source.upperDepth,
          faintMask: source.upperFaintMask,
          usedDrain: source.upperUsedDrain,
        });
        for (const peer of group.nodes) {
          if (peer === source || peer === host.rootNode) continue;
          if (peer.monoH1! <= h1 && peer.monoH2! >= h2 && peer.upper > source.upper + EPSILON) {
            peer.upper = Math.max(peer.lower, source.upper);
            peer.upperDepth = source.upperDepth;
            peer.upperFaintMask = source.upperFaintMask;
            peer.upperUsedDrain = source.upperUsedDrain;
            host.stats.monotoneUpdates++;
            enqueueParents(peer, false, true);
          }
        }
      }
    }
  }

}
