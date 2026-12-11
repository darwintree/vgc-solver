import type {Snapshot} from '../types';
import {
  DEFAULT_LOWER,
  DEFAULT_UPPER,
  EPSILON,
  type BoundedCell,
  type BoundedOutcome,
  type BoundedSearchHost,
  type MonotoneGroup,
  type SearchNode,
} from './types';
import {vecDominates} from './dominance';

export function selectCellChild(
  host: BoundedSearchHost,
  parentNode: SearchNode,
  parentCell: BoundedCell,
  outcomes: BoundedOutcome[],
  path: Set<unknown>,
  preferLowerCorner: boolean,
  isLargeMatrix = false,
): {child: SearchNode | null; splitOutcomeIndex?: number; refreshOnly?: boolean; maxSingleScore: number} {
  const skipTerminal = host.isNativeAdapter;

  const refreshSiblingLazyOutcomes = () => {
    for (let k = 0; k < outcomes.length; k++) {
      const o = outcomes[k];
      if (o.utility !== null) continue;
      if (o.split) {
        if (!o.child && o.lazyLowerSnapshot) {
          const q = host._queryLazySnapshot(
            o.lazyLowerSnapshot,
            o.lowerReqNoFaintMask || 0,
            Boolean(o.lowerReqNoDrain),
            0,
            false
          );
          if (q.node) {
            host.stats.memoHits++;
            o.child = q.node;
            o.lazyLowerSnapshot = null;
            host._linkParentCell(q.node, parentNode, parentCell);
          } else if (q.lower > (o.lazyLower ?? DEFAULT_LOWER) + EPSILON) {
            o.lazyLower = q.lower;
            o.lazyLowerDepth = q.lowerDepth;
            o.lazyLowerFaintMask = q.lowerFaintMask;
            o.lazyLowerUsedDrain = q.lowerUsedDrain;
          }
        }
        if (!o.upperChild && o.lazyUpperSnapshot) {
          const q = host._queryLazySnapshot(
            o.lazyUpperSnapshot,
            0,
            false,
            o.upperReqNoFaintMask || 0,
            Boolean(o.upperReqNoDrain)
          );
          if (q.node) {
            host.stats.memoHits++;
            o.upperChild = q.node;
            o.lazyUpperSnapshot = null;
            host._linkParentCell(q.node, parentNode, parentCell);
          } else if (q.upper < (o.lazyUpper ?? DEFAULT_UPPER) - EPSILON) {
            o.lazyUpper = q.upper;
            o.lazyUpperDepth = q.upperDepth;
            o.lazyUpperFaintMask = q.upperFaintMask;
            o.lazyUpperUsedDrain = q.upperUsedDrain;
          }
        }
      } else if (!o.child && o.lazySnapshot) {
        const q = host._queryLazySnapshot(o.lazySnapshot);
        if (q.node) {
          host.stats.memoHits++;
          o.child = q.node;
          o.lazySnapshot = null;
          host._linkParentCell(q.node, parentNode, parentCell);
        } else {
          if (q.lower > (o.lazyLower ?? DEFAULT_LOWER) + EPSILON) {
            o.lazyLower = Math.min(o.lazyUpper ?? DEFAULT_UPPER, q.lower);
            o.lazyLowerDepth = q.lowerDepth;
            o.lazyLowerFaintMask = q.lowerFaintMask;
            o.lazyLowerUsedDrain = q.lowerUsedDrain;
          }
          if (q.upper < (o.lazyUpper ?? DEFAULT_UPPER) - EPSILON) {
            o.lazyUpper = Math.max(o.lazyLower ?? DEFAULT_LOWER, q.upper);
            o.lazyUpperDepth = q.upperDepth;
            o.lazyUpperFaintMask = q.upperFaintMask;
            o.lazyUpperUsedDrain = q.upperUsedDrain;
          }
        }
      }
    }
  };

  const resolveLazyLeaf = (
    o: BoundedOutcome,
    maxScore: number,
    fallbackChild: SearchNode | null
  ): {child: SearchNode | null; refreshOnly?: boolean; maxSingleScore: number} => {
    const snap = o.lazySnapshot!;
    const q = host._queryLazySnapshot(snap);
    if (q.node) {
      host.stats.memoHits++;
      o.child = q.node;
      o.lazySnapshot = null;
      host._linkParentCell(q.node, parentNode, parentCell);
      return {child: null, refreshOnly: true, maxSingleScore: maxScore};
    }
    if (q.lower > (o.lazyLower ?? DEFAULT_LOWER) + EPSILON ||
        q.upper < (o.lazyUpper ?? DEFAULT_UPPER) - EPSILON) {
      if (q.lower > (o.lazyLower ?? DEFAULT_LOWER) + EPSILON) {
        o.lazyLower = Math.min(o.lazyUpper ?? DEFAULT_UPPER, q.lower);
        o.lazyLowerDepth = q.lowerDepth;
        o.lazyLowerFaintMask = q.lowerFaintMask;
        o.lazyLowerUsedDrain = q.lowerUsedDrain;
      }
      if (q.upper < (o.lazyUpper ?? DEFAULT_UPPER) - EPSILON) {
        o.lazyUpper = Math.max(o.lazyLower ?? DEFAULT_LOWER, q.upper);
        o.lazyUpperDepth = q.upperDepth;
        o.lazyUpperFaintMask = q.upperFaintMask;
        o.lazyUpperUsedDrain = q.upperUsedDrain;
      }
      refreshSiblingLazyOutcomes();
      return {child: null, refreshOnly: true, maxSingleScore: maxScore};
    }
    const ch = host._intern(snap, skipTerminal);
    if (!ch) return {child: fallbackChild, maxSingleScore: maxScore};
    o.child = ch;
    o.lazySnapshot = null;
    host._linkParentCell(ch, parentNode, parentCell);
    if (ch.upper - ch.lower <= 1e-9) {
      return {child: null, refreshOnly: true, maxSingleScore: maxScore};
    }
    return {child: ch, maxSingleScore: maxScore};
  };

  const preserveValidLazyBox = (box: BoundedOutcome, side: 'lower' | 'upper') => {
    if (side === 'lower') {
      const val = box.lazyLower ?? DEFAULT_LOWER;
      if (val > (box.validBoxLower ?? DEFAULT_LOWER) + EPSILON) {
        const rf = box.lowerReqNoFaintMask || 0;
        const f = box.lazyLowerFaintMask || 0;
        const d = Boolean(box.lazyLowerUsedDrain);
        if ((rf === 0 || (f & rf) === 0) && (!box.lowerReqNoDrain || !d)) {
          box.validBoxLower = val;
          box.validBoxLowerDepth = box.lazyLowerDepth || 0;
          box.validBoxLowerFaintMask = f;
          box.validBoxLowerUsedDrain = d;
        }
      }
    } else {
      const val = box.lazyUpper ?? DEFAULT_UPPER;
      if (val < (box.validBoxUpper ?? DEFAULT_UPPER) - EPSILON) {
        const rf = box.upperReqNoFaintMask || 0;
        const f = box.lazyUpperFaintMask || 0;
        const d = Boolean(box.lazyUpperUsedDrain);
        if ((rf === 0 || (f & rf) === 0) && (!box.upperReqNoDrain || !d)) {
          box.validBoxUpper = val;
          box.validBoxUpperDepth = box.lazyUpperDepth || 0;
          box.validBoxUpperFaintMask = f;
          box.validBoxUpperUsedDrain = d;
        }
      }
    }
  };

  const resolveBoxCorner = (
    box: BoundedOutcome,
    side: 'lower' | 'upper',
    maxScore: number
  ): {child: SearchNode | null; refreshOnly?: boolean; maxSingleScore: number} => {
    if (side === 'lower') {
      if (box.child) return {child: box.child, maxSingleScore: maxScore};
      const snap = box.lazyLowerSnapshot!;
      const q = host._queryLazySnapshot(
        snap,
        box.lowerReqNoFaintMask || 0,
        Boolean(box.lowerReqNoDrain),
        0,
        false
      );
      if (q.node) {
        preserveValidLazyBox(box, 'lower');
        host.stats.memoHits++;
        box.child = q.node;
        box.lazyLowerSnapshot = null;
        host._linkParentCell(q.node, parentNode, parentCell);
        return {child: null, refreshOnly: true, maxSingleScore: maxScore};
      }
      if (q.lower > (box.lazyLower ?? DEFAULT_LOWER) + EPSILON) {
        box.lazyLower = q.lower;
        box.lazyLowerDepth = q.lowerDepth;
        box.lazyLowerFaintMask = q.lowerFaintMask;
        box.lazyLowerUsedDrain = q.lowerUsedDrain;
        refreshSiblingLazyOutcomes();
        return {child: null, refreshOnly: true, maxSingleScore: maxScore};
      }
      preserveValidLazyBox(box, 'lower');
      const ch = host._intern(snap, skipTerminal);
      if (!ch) return {child: null, maxSingleScore: maxScore};
      box.child = ch;
      box.lazyLowerSnapshot = null;
      host._linkParentCell(ch, parentNode, parentCell);
      if (ch.upper - ch.lower <= 1e-9) {
        return {child: null, refreshOnly: true, maxSingleScore: maxScore};
      }
      return {child: ch, maxSingleScore: maxScore};
    }
    if (box.upperChild) return {child: box.upperChild, maxSingleScore: maxScore};
    const snap = box.lazyUpperSnapshot!;
    const q = host._queryLazySnapshot(
      snap,
      0,
      false,
      box.upperReqNoFaintMask || 0,
      Boolean(box.upperReqNoDrain)
    );
    if (q.node) {
      preserveValidLazyBox(box, 'upper');
      host.stats.memoHits++;
      box.upperChild = q.node;
      box.lazyUpperSnapshot = null;
      host._linkParentCell(q.node, parentNode, parentCell);
      return {child: null, refreshOnly: true, maxSingleScore: maxScore};
    }
    if (q.upper < (box.lazyUpper ?? DEFAULT_UPPER) - EPSILON) {
      box.lazyUpper = q.upper;
      box.lazyUpperDepth = q.upperDepth;
      box.lazyUpperFaintMask = q.upperFaintMask;
      box.lazyUpperUsedDrain = q.upperUsedDrain;
      refreshSiblingLazyOutcomes();
      return {child: null, refreshOnly: true, maxSingleScore: maxScore};
    }
    preserveValidLazyBox(box, 'upper');
    const ch = host._intern(snap, skipTerminal);
    if (!ch) return {child: null, maxSingleScore: maxScore};
    box.upperChild = ch;
    box.lazyUpperSnapshot = null;
    host._linkParentCell(ch, parentNode, parentCell);
    if (ch.upper - ch.lower <= 1e-9) {
      return {child: null, refreshOnly: true, maxSingleScore: maxScore};
    }
    return {child: ch, maxSingleScore: maxScore};
  };

  if (!host.adapter.monotoneSignature && !outcomes.some(o => !!o.split)) {
    let next: SearchNode | null = null;
    let nextScore = -1;
    let bestLazyIdx = -1;
    let bestLazyScore = -1;
    let anyTightened = false;
    for (let idx = 0; idx < outcomes.length; idx++) {
      const outcome = outcomes[idx];
      if (outcome.utility !== null) continue;
      if (!outcome.child && outcome.lazySnapshot) {
        const existing = host.nodes.get(host._key(outcome.lazySnapshot));
        if (existing) {
          host.stats.memoHits++;
          outcome.child = existing;
          outcome.lazySnapshot = null;
          host._linkParentCell(existing, parentNode, parentCell);
          if (existing.lower > (outcome.lazyLower ?? DEFAULT_LOWER) + EPSILON ||
              existing.upper < (outcome.lazyUpper ?? DEFAULT_UPPER) - EPSILON) {
            anyTightened = true;
          }
        } else {
          const gap = (outcome.lazyUpper ?? DEFAULT_UPPER) - (outcome.lazyLower ?? DEFAULT_LOWER);
          if (gap <= 1e-9 || host.limitReached) continue;
          const score = outcome.probability * gap;
          if (score > bestLazyScore) {
            bestLazyIdx = idx;
            bestLazyScore = score;
          }
          continue;
        }
      }
      if (!outcome.child) continue;
      const gap = outcome.child.upper - outcome.child.lower;
      if (gap <= 1e-9 || path.has(outcome.child)) continue;
      const score = outcome.probability * gap;
      if (score > nextScore) {
        next = outcome.child;
        nextScore = score;
      }
    }
    const maxScore = Math.max(nextScore, bestLazyScore);
    if (anyTightened) return {child: null, refreshOnly: true, maxSingleScore: maxScore};
    if (bestLazyIdx >= 0 && bestLazyScore > nextScore + EPSILON) {
      return resolveLazyLeaf(outcomes[bestLazyIdx], maxScore, next);
    }
    return {child: next, maxSingleScore: maxScore};
  }

  let maxSingleScore = -1;
  let bestSingle: SearchNode | null = null;
  let bestSingleScore = -1;
  let bestLazyIdx = -1;
  let bestLazyScore = -1;
  let bestCornerBoxIdx = -1;
  let bestCornerBoxScore = -1;
  let bestOpaqueBoxIdx = -1;
  let bestOpaqueBoxScore = -1;
  let bestOpaqueProb = 0;
  let bestOpaqueIsViolated = false;
  let bestUntouchedConcreteProb = 0;
  let anyTightened = false;
  let groups: Map<MonotoneGroup, {score: number; members: {child: SearchNode; prob: number}[]}> | null = null;
  const parentB = isLargeMatrix
    ? (preferLowerCorner ? (parentNode.actions2?.length || 1) : (parentNode.actions1?.length || 1))
    : 1;
  const targetFaintBits = preferLowerCorner ? 0xfc0 : 0x3f;
  const effScore = (rawScore: number, ch: SearchNode | null | undefined, faintMask: number): number => {
    if (!isLargeMatrix) return rawScore;
    let estB = parentB;
    if (ch && ch.initialized) {
      estB = preferLowerCorner ? (ch.actions2?.length || 1) : (ch.actions1?.length || 1);
    } else if ((faintMask & targetFaintBits) !== 0) {
      estB = Math.max(4, Math.ceil(parentB / 8));
    }
    return rawScore / Math.sqrt(Math.max(1, estB));
  };

  for (let idx = 0; idx < outcomes.length; idx++) {
    const outcome = outcomes[idx];
    if (outcome.utility !== null) continue;
    if (outcome.split) {
      if (!outcome.child && outcome.lazyLowerSnapshot) {
        const existing = host.nodes.get(host._key(outcome.lazyLowerSnapshot));
        if (existing) {
          preserveValidLazyBox(outcome, 'lower');
          host.stats.memoHits++;
          outcome.child = existing;
          outcome.lazyLowerSnapshot = null;
          host._linkParentCell(existing, parentNode, parentCell);
          const loRF0 = outcome.lowerReqNoFaintMask || 0;
          const exViolated = existing.lower > DEFAULT_LOWER + EPSILON &&
            ((loRF0 !== 0 && (existing.lowerFaintMask & loRF0) !== 0) ||
             (outcome.lowerReqNoDrain && existing.lowerUsedDrain));
          if (!exViolated && existing.lower > Math.max(outcome.lazyLower ?? DEFAULT_LOWER, outcome.validBoxLower ?? DEFAULT_LOWER) + EPSILON) {
            anyTightened = true;
          }
        }
      }
      if (!outcome.upperChild && outcome.lazyUpperSnapshot) {
        const existing = host.nodes.get(host._key(outcome.lazyUpperSnapshot));
        if (existing) {
          preserveValidLazyBox(outcome, 'upper');
          host.stats.memoHits++;
          outcome.upperChild = existing;
          outcome.lazyUpperSnapshot = null;
          host._linkParentCell(existing, parentNode, parentCell);
          const hiRF0 = outcome.upperReqNoFaintMask || 0;
          const exViolated = existing.upper < DEFAULT_UPPER - EPSILON &&
            ((hiRF0 !== 0 && (existing.upperFaintMask & hiRF0) !== 0) ||
             (outcome.upperReqNoDrain && existing.upperUsedDrain));
          if (!exViolated && existing.upper < Math.min(outcome.lazyUpper ?? DEFAULT_UPPER, outcome.validBoxUpper ?? DEFAULT_UPPER) - EPSILON) {
            anyTightened = true;
          }
        }
      }
      const loNode = outcome.child;
      const hiNode = outcome.upperChild;
      const hasLo = !!(loNode || outcome.lazyLowerSnapshot);
      const hasHi = !!(hiNode || outcome.lazyUpperSnapshot);
      const loVal = loNode ? loNode.lower : (outcome.lazyLowerSnapshot ? (outcome.lazyLower ?? DEFAULT_LOWER) : DEFAULT_LOWER);
      const loFaint = loNode ? loNode.lowerFaintMask : (outcome.lazyLowerFaintMask || 0);
      const loDrain = loNode ? loNode.lowerUsedDrain : Boolean(outcome.lazyLowerUsedDrain);
      const loReqFaint = outcome.lowerReqNoFaintMask || 0;
      const loViolated = !!(
        hasLo &&
        loVal > DEFAULT_LOWER + EPSILON &&
        ((loReqFaint !== 0 && (loFaint & loReqFaint) !== 0) ||
         (outcome.lowerReqNoDrain && loDrain))
      );
      const hiVal = hiNode ? hiNode.upper : (outcome.lazyUpperSnapshot ? (outcome.lazyUpper ?? DEFAULT_UPPER) : DEFAULT_UPPER);
      const hiFaint = hiNode ? hiNode.upperFaintMask : (outcome.lazyUpperFaintMask || 0);
      const hiDrain = hiNode ? hiNode.upperUsedDrain : Boolean(outcome.lazyUpperUsedDrain);
      const hiReqFaint = outcome.upperReqNoFaintMask || 0;
      const hiViolated = !!(
        hasHi &&
        hiVal < DEFAULT_UPPER - EPSILON &&
        ((hiReqFaint !== 0 && (hiFaint & hiReqFaint) !== 0) ||
         (outcome.upperReqNoDrain && hiDrain))
      );
      const lo = Math.max(hasLo && !loViolated ? loVal : DEFAULT_LOWER, outcome.validBoxLower ?? DEFAULT_LOWER);
      const hi = Math.min(hasHi && !hiViolated ? hiVal : DEFAULT_UPPER, outcome.validBoxUpper ?? DEFAULT_UPPER);
      const boxGap = hi - lo;
      if (boxGap <= 1e-9) continue;
      const rawScore = outcome.probability * boxGap;
      if (rawScore > maxSingleScore) maxSingleScore = rawScore;
      const refCh = preferLowerCorner ? (loNode || hiNode) : (hiNode || loNode);
      const score = effScore(rawScore, refCh, outcome.faintMask || 0);
      const loCanDescend = !loViolated && (
        loNode
          ? (!path.has(loNode) && loNode.upper - loNode.lower > 1e-9)
          : (!!outcome.lazyLowerSnapshot && !host.limitReached)
      );
      const hiCanDescend = !hiViolated && (
        hiNode
          ? (!path.has(hiNode) && hiNode.upper - hiNode.lower > 1e-9)
          : (!!outcome.lazyUpperSnapshot && !host.limitReached)
      );
      if (!loCanDescend && !hiCanDescend && host.limitReached) continue;
      if ((hasLo && !loViolated) || (hasHi && !hiViolated)) {
        if (score > bestCornerBoxScore + EPSILON) {
          bestCornerBoxScore = score;
          bestCornerBoxIdx = idx;
        }
        if ((loCanDescend || hiCanDescend) && boxGap >= 1.99 - EPSILON && outcome.probability > bestUntouchedConcreteProb) {
          bestUntouchedConcreteProb = outcome.probability;
        }
      } else {
        if (score > bestOpaqueBoxScore + EPSILON) {
          bestOpaqueBoxScore = score;
          bestOpaqueBoxIdx = idx;
          bestOpaqueProb = outcome.probability;
          bestOpaqueIsViolated = loViolated || hiViolated;
        }
      }
      continue;
    }
    if (!outcome.child && outcome.lazySnapshot) {
      const existing = host.nodes.get(host._key(outcome.lazySnapshot));
      if (existing) {
        host.stats.memoHits++;
        outcome.child = existing;
        outcome.lazySnapshot = null;
        host._linkParentCell(existing, parentNode, parentCell);
        if (existing.lower > (outcome.lazyLower ?? DEFAULT_LOWER) + EPSILON ||
            existing.upper < (outcome.lazyUpper ?? DEFAULT_UPPER) - EPSILON) {
          anyTightened = true;
        }
      } else {
        const gap = (outcome.lazyUpper ?? DEFAULT_UPPER) - (outcome.lazyLower ?? DEFAULT_LOWER);
        if (gap <= 1e-9) continue;
        const rawScore = outcome.probability * gap;
        if (rawScore > maxSingleScore) maxSingleScore = rawScore;
        if (host.limitReached) continue;
        if (gap >= 1.99 - EPSILON && outcome.probability > bestUntouchedConcreteProb) {
          bestUntouchedConcreteProb = outcome.probability;
        }
        const score = effScore(rawScore, null, outcome.faintMask || 0);
        if (score > bestLazyScore + EPSILON) {
          bestLazyIdx = idx;
          bestLazyScore = score;
        }
        continue;
      }
    }
    const child = outcome.child;
    if (!child) continue;
    const gap = child.upper - child.lower;
    if (gap <= 1e-9) continue;
    const rawScore = outcome.probability * gap;
    if (rawScore > maxSingleScore) maxSingleScore = rawScore;
    if (path.has(child)) continue;
    if (gap >= 1.99 - EPSILON && outcome.probability > bestUntouchedConcreteProb) {
      bestUntouchedConcreteProb = outcome.probability;
    }
    const score = effScore(rawScore, child, outcome.faintMask || 0);

    const mg = child.monoGroup;
    if (!mg) {
      if (score > bestSingleScore) {
        bestSingle = child;
        bestSingleScore = score;
      }
      continue;
    }
    if (!groups) groups = new Map();
    let entry = groups.get(mg);
    if (!entry) {
      entry = {score: 0, members: []};
      groups.set(mg, entry);
    }
    entry.score += score;
    entry.members.push({child, prob: outcome.probability});
  }

  if (anyTightened) {
    return {child: null, refreshOnly: true, maxSingleScore};
  }

  let bestGroup: MonotoneGroup | null = null;
  let bestGroupEntry: {score: number; members: {child: SearchNode; prob: number}[]} | null = null;
  if (groups) {
    for (const [mg, entry] of groups) {
      if (!bestGroupEntry || entry.score > bestGroupEntry.score + EPSILON) {
        bestGroup = mg;
        bestGroupEntry = entry;
      }
    }
  }

  const bestGroupScore = bestGroupEntry ? bestGroupEntry.score : -1;
  const bestConcreteScore = Math.max(bestCornerBoxScore, bestGroupScore, bestSingleScore, bestLazyScore);
  // On large matrices, avoid breadth-first shattering of null-corner non-monotone
  // boxes: if freshly peeled concrete/cornered outcomes are still untouched ([-1, 1])
  // and carry non-negligible mass relative to the remainder box, descend first.
  // Never defer splitting a witness-violated box whose corner cannot tighten further.
  const deferOpaqueSplit = isLargeMatrix && !bestOpaqueIsViolated && bestConcreteScore > 0 &&
    bestUntouchedConcreteProb >= bestOpaqueProb * 0.002;
  if (bestOpaqueBoxIdx >= 0 && !deferOpaqueSplit &&
      bestOpaqueBoxScore >= bestConcreteScore - EPSILON && !host.limitReached) {
    return {child: null, splitOutcomeIndex: bestOpaqueBoxIdx, maxSingleScore};
  }

  if (bestCornerBoxIdx >= 0 &&
      bestCornerBoxScore >= bestGroupScore - EPSILON &&
      bestCornerBoxScore >= bestSingleScore - EPSILON &&
      bestCornerBoxScore >= bestLazyScore - EPSILON) {
    const box = outcomes[bestCornerBoxIdx];
    const loNode = box.child;
    const hiNode = box.upperChild;
    const hasLo = !!(loNode || box.lazyLowerSnapshot);
    const hasHi = !!(hiNode || box.lazyUpperSnapshot);
    const loVal = loNode ? loNode.lower : (box.lazyLowerSnapshot ? (box.lazyLower ?? DEFAULT_LOWER) : DEFAULT_LOWER);
    const loFaint = loNode ? loNode.lowerFaintMask : (box.lazyLowerFaintMask || 0);
    const loDrain = loNode ? loNode.lowerUsedDrain : Boolean(box.lazyLowerUsedDrain);
    const loReqFaint = box.lowerReqNoFaintMask || 0;
    const loViolated = !!(
      hasLo &&
      loVal > DEFAULT_LOWER + EPSILON &&
      ((loReqFaint !== 0 && (loFaint & loReqFaint) !== 0) ||
       (box.lowerReqNoDrain && loDrain))
    );
    const hiVal = hiNode ? hiNode.upper : (box.lazyUpperSnapshot ? (box.lazyUpper ?? DEFAULT_UPPER) : DEFAULT_UPPER);
    const hiFaint = hiNode ? hiNode.upperFaintMask : (box.lazyUpperFaintMask || 0);
    const hiDrain = hiNode ? hiNode.upperUsedDrain : Boolean(box.lazyUpperUsedDrain);
    const hiReqFaint = box.upperReqNoFaintMask || 0;
    const hiViolated = !!(
      hasHi &&
      hiVal < DEFAULT_UPPER - EPSILON &&
      ((hiReqFaint !== 0 && (hiFaint & hiReqFaint) !== 0) ||
       (box.upperReqNoDrain && hiDrain))
    );
    if (!host.limitReached && ((preferLowerCorner && loViolated) || (!preferLowerCorner && hiViolated))) {
      return {child: null, splitOutcomeIndex: bestCornerBoxIdx, maxSingleScore};
    }
    const loGap = !loViolated
      ? (loNode
        ? (!path.has(loNode) ? loNode.upper - loNode.lower : 0)
        : (box.lazyLowerSnapshot && !host.limitReached ? Math.max(0, DEFAULT_UPPER - loVal) : 0))
      : 0;
    const hiGap = !hiViolated
      ? (hiNode
        ? (!path.has(hiNode) ? hiNode.upper - hiNode.lower : 0)
        : (box.lazyUpperSnapshot && !host.limitReached ? Math.max(0, hiVal - DEFAULT_LOWER) : 0))
      : 0;
    const spreadGap = loNode && !loViolated && hiNode && !hiViolated
      ? Math.max(0, hiNode.lower - loNode.upper)
      : 0;
    if (preferLowerCorner && loGap > 1e-9 && loGap >= spreadGap) {
      return resolveBoxCorner(box, 'lower', maxSingleScore);
    }
    if (!preferLowerCorner && hiGap > 1e-9 && hiGap >= spreadGap) {
      return resolveBoxCorner(box, 'upper', maxSingleScore);
    }
    if (loGap > 1e-9 && loGap >= spreadGap) {
      return resolveBoxCorner(box, 'lower', maxSingleScore);
    }
    if (hiGap > 1e-9 && hiGap >= spreadGap) {
      return resolveBoxCorner(box, 'upper', maxSingleScore);
    }
    if (!host.limitReached) {
      return {child: null, splitOutcomeIndex: bestCornerBoxIdx, maxSingleScore};
    }
    if (loGap > 1e-9) return resolveBoxCorner(box, 'lower', maxSingleScore);
    if (hiGap > 1e-9) return resolveBoxCorner(box, 'upper', maxSingleScore);
    return {child: null, maxSingleScore};
  }

  if (bestLazyIdx >= 0 &&
      bestLazyScore >= bestGroupScore - EPSILON &&
      bestLazyScore >= bestSingleScore - EPSILON) {
    return resolveLazyLeaf(outcomes[bestLazyIdx], maxSingleScore, bestSingle);
  }

  if (!bestGroupEntry || bestSingleScore > bestGroupEntry.score + EPSILON) {
    if (bestSingle) return {child: bestSingle, maxSingleScore};
    if (bestLazyIdx >= 0) return resolveLazyLeaf(outcomes[bestLazyIdx], maxSingleScore, null);
    if (bestOpaqueBoxIdx >= 0 && !host.limitReached) {
      return {child: null, splitOutcomeIndex: bestOpaqueBoxIdx, maxSingleScore};
    }
    return {child: null, maxSingleScore};
  }

  const members = bestGroupEntry.members;
  if (members.length === 1) {
    return {child: members[0].child, maxSingleScore};
  }

  if (bestGroup!.kind === 'nd') {
    const candidates: SearchNode[] = [];
    for (let i = 0; i < members.length; i++) {
      const c = members[i].child;
      const cv = c.monoVec!;
      let dominated = false;
      if (preferLowerCorner) {
        const cu = c.upper;
        for (let j = 0; j < candidates.length; j++) {
          const cand = candidates[j];
          if (cand.upper >= cu - EPSILON && vecDominates(cv, cand.monoVec!)) {
            dominated = true;
            break;
          }
        }
      } else {
        const cl = c.lower;
        for (let j = 0; j < candidates.length; j++) {
          const cand = candidates[j];
          if (cand.lower <= cl + EPSILON && vecDominates(cand.monoVec!, cv)) {
            dominated = true;
            break;
          }
        }
      }
      if (!dominated) candidates.push(c);
    }
    if (candidates.length === 1) {
      return {child: candidates[0], maxSingleScore};
    }
    let bestChild = candidates[0];
    let bestGain = -1;
    for (let i = 0; i < candidates.length; i++) {
      const c = candidates[i];
      const cv = c.monoVec!;
      let gain = 0;
      if (preferLowerCorner) {
        const cu = c.upper;
        for (let j = 0; j < members.length; j++) {
          const p = members[j].child;
          if (vecDominates(p.monoVec!, cv)) {
            const d = cu - p.lower;
            if (d > 0) gain += members[j].prob * d;
          }
        }
      } else {
        const cl = c.lower;
        for (let j = 0; j < members.length; j++) {
          const p = members[j].child;
          if (vecDominates(cv, p.monoVec!)) {
            const d = p.upper - cl;
            if (d > 0) gain += members[j].prob * d;
          }
        }
      }
      if (gain > bestGain + EPSILON) {
        bestGain = gain;
        bestChild = c;
      }
    }
    return {child: bestChild, maxSingleScore};
  }

  if (bestGroup!.kind !== '2d') {
    const isH1 = bestGroup!.kind === 'h1';
    members.sort((a, b) => {
      const ca = isH1 ? a.child.monoH1! : -a.child.monoH2!;
      const cb = isH1 ? b.child.monoH1! : -b.child.monoH2!;
      return ca - cb;
    });
    let bestChild = members[0].child;
    let bestGain = -1;
    for (let i = 0; i < members.length; i++) {
      const c = members[i].child;
      let gain = 0;
      if (preferLowerCorner) {
        const cu = c.upper;
        for (let j = i; j < members.length; j++) {
          const d = cu - members[j].child.lower;
          if (d > 0) gain += members[j].prob * d;
        }
      } else {
        const cl = c.lower;
        for (let j = 0; j <= i; j++) {
          const d = members[j].child.upper - cl;
          if (d > 0) gain += members[j].prob * d;
        }
      }
      if (gain > bestGain + EPSILON) {
        bestGain = gain;
        bestChild = c;
      }
    }
    return {child: bestChild, maxSingleScore};
  }

  // 2D monotone group: prune to Pareto-undominated corner candidates first so
  // an unexpanded 16x16 grid collapses to a single corner candidate in O(k).
  const candidates: SearchNode[] = [];
  if (preferLowerCorner) {
    // Lower proof: small h1, large h2, high upper dominates (h1 >=, h2 <=, upper <=).
    members.sort((a, b) =>
      (a.child.monoH1! - b.child.monoH1!) || (b.child.monoH2! - a.child.monoH2!)
    );
    for (const m of members) {
      const c = m.child;
      const h1 = c.monoH1!;
      const h2 = c.monoH2!;
      const u = c.upper;
      let dominated = false;
      for (const cand of candidates) {
        if (cand.monoH1! <= h1 && cand.monoH2! >= h2 && cand.upper >= u - EPSILON) {
          dominated = true;
          break;
        }
      }
      if (!dominated) candidates.push(c);
    }
  } else {
    // Upper proof: large h1, small h2, low lower dominates (h1 <=, h2 >=, lower >=).
    members.sort((a, b) =>
      (b.child.monoH1! - a.child.monoH1!) || (a.child.monoH2! - b.child.monoH2!)
    );
    for (const m of members) {
      const c = m.child;
      const h1 = c.monoH1!;
      const h2 = c.monoH2!;
      const l = c.lower;
      let dominated = false;
      for (const cand of candidates) {
        if (cand.monoH1! >= h1 && cand.monoH2! <= h2 && cand.lower <= l + EPSILON) {
          dominated = true;
          break;
        }
      }
      if (!dominated) candidates.push(c);
    }
  }

  if (candidates.length === 1) {
    return {child: candidates[0], maxSingleScore};
  }

  let bestChild = candidates[0];
  let bestGain = -1;
  for (const c of candidates) {
    const ch1 = c.monoH1!;
    const ch2 = c.monoH2!;
    let gain = 0;
    if (preferLowerCorner) {
      const cu = c.upper;
      for (const m of members) {
        const p = m.child;
        if (p.monoH1! >= ch1 && p.monoH2! <= ch2) {
          const d = cu - p.lower;
          if (d > 0) gain += m.prob * d;
        }
      }
    } else {
      const cl = c.lower;
      for (const m of members) {
        const p = m.child;
        if (p.monoH1! <= ch1 && p.monoH2! >= ch2) {
          const d = p.upper - cl;
          if (d > 0) gain += m.prob * d;
        }
      }
    }
    if (gain > bestGain + EPSILON) {
      bestGain = gain;
      bestChild = c;
    }
  }
  return {child: bestChild, maxSingleScore};
}

/**
 * Recover liveness when a strategy path closes on a cycle or has no
 * expandable support cell. Every interned node is reachable from the root
 * through a generated outcome, so a conservative graph scan can select any
 * remaining uninitialized node or ungenerated cell. This path is only used
 * after both security and joint selectors fail.
 */
