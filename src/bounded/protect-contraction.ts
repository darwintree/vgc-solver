import type {Snapshot} from '../types';
import {
  DEFAULT_LOWER,
  DEFAULT_UPPER,
  EPSILON,
  TW_P1_BIT,
  TW_P2_BIT,
  type BoundedOutcome,
  type BoundedSearchHost,
  type SearchNode,
} from './types';

/**
 * Exact finite-horizon Protect/Endure chain contraction for non-root nodes
 * where 1 or 2 active Pokemon on the same side have positive protectStreak(s)
 * (1 <= s0, s1 <= 6, min < 6) and an opposing action proves strictly tighter
 * bounds on all non-stall and stall-fail outcomes while pure self-shift stall
 * rows map s_k -> s_{k+1} (or s_{s0,s1} -> s_{min(6,s0+1),min(6,s1+1)}).
 */
export function tryProtectContraction(host: BoundedSearchHost, node: SearchNode): void {
  if (node === host.rootNode || !node.initialized || !host.adapter.protectContractionInfo) return;
  if (node.protectInfo === undefined) {
    node.protectInfo = host.adapter.protectContractionInfo(node.snapshot);
  }
  const info = node.protectInfo;
  if (!info) return;
  const stallSlots = info.stallSlotsCount;
  const s0 = info.streaks ? info.streaks[0] : info.streak;
  const s1 = stallSlots === 2 ? (info.streaks ? info.streaks[1]! : info.streak) : s0;
  const k = Math.min(s0, s1);
  if (k < 1 || k >= 6 || s0 > 6 || s1 > 6) return;
  const p0 = 1 / Math.min(729, 3 ** s0);
  const q0 = 1 - p0;
  const p1 = 1 / Math.min(729, 3 ** s1);
  const q1 = 1 - p1;
  const pBoth0 = p0 * p1;
  const pOne0 = p0 * q1 + q0 * p1;
  const pNone0 = q0 * q1;
  const getStallMask = (act: any): 0 | 1 | 2 | 3 => {
    if (info.stallActionMask) return info.stallActionMask(act);
    const cnt = info.stallActionCount(act);
    return cnt === 2 ? 3 : cnt === 1 ? 1 : 0;
  };
  const fullMask = stallSlots === 2 ? 3 : 1;
  const cells = node.cells!;
  const actions1 = node.actions1!;
  const actions2 = node.actions2!;
  const m = actions1.length;
  const n = actions2.length;

  const getUpperSnap = (o: BoundedOutcome): Snapshot | null =>
    o.split
      ? (o.upperChild ? o.upperChild.snapshot : (o.lazyUpperSnapshot ?? null))
      : (o.child ? o.child.snapshot : (o.lazySnapshot ?? null));

  const getUpperStats = (o: BoundedOutcome): {u: number; depth: number; faint: number; drain: boolean} => {
    const ref = o.split ? o.upperChild : o.child;
    const rawU = ref ? ref.upper : (o.lazyUpper ?? DEFAULT_UPPER);
    const depth = ref ? ref.upperDepth : (o.lazyUpperDepth || 0);
    const faint = ref ? ref.upperFaintMask : (o.lazyUpperFaintMask || 0);
    const drain = ref ? ref.upperUsedDrain : Boolean(o.lazyUpperUsedDrain);
    if (o.split) {
      const hiReqFaint = o.upperReqNoFaintMask || 0;
      const hiValid = rawU < DEFAULT_UPPER - EPSILON &&
        (hiReqFaint === 0 || (faint & hiReqFaint) === 0) &&
        (!o.upperReqNoDrain || !drain);
      if (hiValid && rawU < (o.validBoxUpper ?? DEFAULT_UPPER) - EPSILON) {
        o.validBoxUpper = rawU;
        o.validBoxUpperDepth = depth;
        o.validBoxUpperFaintMask = faint;
        o.validBoxUpperUsedDrain = drain;
      }
      if (o.validBoxUpper !== undefined && o.validBoxUpper < DEFAULT_UPPER - EPSILON) {
        return {
          u: o.validBoxUpper,
          depth: o.validBoxUpperDepth || 0,
          faint: o.validBoxUpperFaintMask || 0,
          drain: Boolean(o.validBoxUpperUsedDrain),
        };
      }
      return {u: DEFAULT_UPPER, depth: 0, faint: 0, drain: false};
    }
    return {u: rawU, depth, faint, drain};
  };

  const getLowerSnap = (o: BoundedOutcome): Snapshot | null =>
    o.split
      ? (o.child ? o.child.snapshot : (o.lazyLowerSnapshot ?? null))
      : (o.child ? o.child.snapshot : (o.lazySnapshot ?? null));

  const getLowerStats = (o: BoundedOutcome): {l: number; depth: number; faint: number; drain: boolean} => {
    const ref = o.child;
    const rawL = ref ? ref.lower : (o.lazyLower ?? DEFAULT_LOWER);
    const depth = ref ? ref.lowerDepth : (o.lazyLowerDepth || 0);
    const faint = ref ? ref.lowerFaintMask : (o.lazyLowerFaintMask || 0);
    const drain = ref ? ref.lowerUsedDrain : Boolean(o.lazyLowerUsedDrain);
    if (o.split) {
      const loReqFaint = o.lowerReqNoFaintMask || 0;
      const loValid = rawL > DEFAULT_LOWER + EPSILON &&
        (loReqFaint === 0 || (faint & loReqFaint) === 0) &&
        (!o.lowerReqNoDrain || !drain);
      if (loValid && rawL > (o.validBoxLower ?? DEFAULT_LOWER) + EPSILON) {
        o.validBoxLower = rawL;
        o.validBoxLowerDepth = depth;
        o.validBoxLowerFaintMask = faint;
        o.validBoxLowerUsedDrain = drain;
      }
      if (o.validBoxLower !== undefined && o.validBoxLower > DEFAULT_LOWER + EPSILON) {
        return {
          l: o.validBoxLower,
          depth: o.validBoxLowerDepth || 0,
          faint: o.validBoxLowerFaintMask || 0,
          drain: Boolean(o.validBoxLowerUsedDrain),
        };
      }
      return {l: DEFAULT_LOWER, depth: 0, faint: 0, drain: false};
    }
    return {l: rawL, depth, faint, drain};
  };

  if (info.stallingSide === 0) {
    const rowStallMask = new Uint8Array(m);
    let anyFullStall = false;
    for (let i = 0; i < m; i++) {
      const sm = getStallMask(actions1[i]);
      rowStallMask[i] = sm;
      if (sm === fullMask) anyFullStall = true;
    }
    if (!anyFullStall) return;

    let bestUpper = node.upper;
    let bestDepth = node.upperDepth;
    let bestFaint = node.upperFaintMask;
    let bestDrain = node.upperUsedDrain;

    for (let j = 0; j < n; j++) {
      if (!info.isOpponentActionEligible(actions2[j])) continue;
      let nonStallMax = DEFAULT_LOWER;
      let maxProofDepth = 1;
      let colFaint = (actions2[j] as any)?.hasTailwind ? TW_P2_BIT : 0;
      let colDrain = Boolean((actions2[j] as any)?.hasDrain);
      let feasible = true;
      for (let i = 0; i < m; i++) {
        if (rowStallMask[i] > 0) continue;
        const c = cells[i][j];
        if (c.upper >= bestUpper - EPSILON) {
          feasible = false;
          break;
        }
        if (c.upper > nonStallMax) nonStallMax = c.upper;
        if (c.upper < DEFAULT_UPPER - EPSILON) {
          const d = c.upperDepth || 1;
          if (d > maxProofDepth) maxProofDepth = d;
          colFaint |= (c.upperFaintMask || 0);
          if (c.upperUsedDrain) colDrain = true;
        }
      }
      if (!feasible) continue;

      let hasSelfStall = false;
      let selfFailMax = DEFAULT_LOWER;
      let selfAtKBaseMax = DEFAULT_LOWER;
      const selfShiftActions: any[] = [];
      let hasSingle0 = false;
      let single0FailMax = DEFAULT_LOWER;
      let single0AtKMax = DEFAULT_LOWER;
      let hasSingle1 = false;
      let single1FailMax = DEFAULT_LOWER;
      let single1AtKMax = DEFAULT_LOWER;
      let hasMixStall = false;
      let mixFailMax = DEFAULT_LOWER;
      let mixAtKMax = DEFAULT_LOWER;

      for (let i = 0; i < m; i++) {
        const sm = rowStallMask[i];
        if (sm === 0) continue;
        const c = cells[i][j];
        if (!c.outcomes || c.cursor || (c.remainingProbability && c.remainingProbability > EPSILON)) {
          feasible = false;
          break;
        }
        if (sm === 1 || sm === 2) {
          const pSlot = sm === 1 ? p0 : p1;
          const qSlot = sm === 1 ? q0 : q1;
          let succProb = 0;
          let succCount = 0;
          let succIsExactSelf = false;
          let failUpperSum = 0;
          let failProb = 0;
          let tailProb = 0;
          let rowFailDepth = 1;
          for (let oi = 0; oi < c.outcomes.length; oi++) {
            const o = c.outcomes[oi];
            const oFaint = o.faintMask || 0;
            if (o.utility !== null) {
              failProb += o.probability;
              failUpperSum += o.probability * o.utility;
              if (o.utility < DEFAULT_UPPER - EPSILON) colFaint |= oFaint;
              continue;
            }
            const refSnap = getUpperSnap(o);
            if (!refSnap) {
              if (o.split) {
                tailProb += o.probability;
                continue;
              }
              feasible = false;
              break;
            }
            const insp = info.inspectOutcome(refSnap);
            if (!insp || !insp.valid) {
              feasible = false;
              break;
            }
            if (insp.succCount === 1 && (insp.succMask === undefined || insp.succMask === sm)) {
              succProb += o.probability;
              succCount++;
              if (stallSlots === 1 && !o.split && succCount === 1 && insp.baseKey === info.baseKey) {
                succIsExactSelf = true;
              } else {
                succIsExactSelf = false;
              }
            } else if (insp.succCount === 0) {
              failProb += o.probability;
              const st = getUpperStats(o);
              failUpperSum += o.probability * st.u;
              if (st.u < DEFAULT_UPPER - EPSILON) {
                const d = st.depth + 1;
                if (d > rowFailDepth) rowFailDepth = d;
                colFaint |= oFaint | st.faint;
                if (st.drain) colDrain = true;
              }
            } else {
              feasible = false;
              break;
            }
          }
          if (!feasible ||
              succProb > pSlot + 1e-7 ||
              failProb > qSlot + 1e-7 ||
              Math.abs(succProb + failProb + tailProb - 1) > 1e-6 ||
              failProb <= 1e-9) {
            feasible = false;
            break;
          }
          const missingFail = Math.max(0, qSlot - failProb);
          const uFail = Math.max(DEFAULT_LOWER, Math.min(DEFAULT_UPPER, (failUpperSum + missingFail * DEFAULT_UPPER) / qSlot));
          if (rowFailDepth > maxProofDepth) maxProofDepth = rowFailDepth;
          if (stallSlots === 1 && Math.abs(succProb - pSlot) <= 1e-7 && succCount === 1 && succIsExactSelf) {
            hasSelfStall = true;
            if (uFail > selfFailMax) selfFailMax = uFail;
            selfShiftActions.push(actions1[i]);
          } else if (stallSlots === 2) {
            if (sm === 1) {
              hasSingle0 = true;
              if (uFail > single0FailMax) single0FailMax = uFail;
              if (c.upper > single0AtKMax) single0AtKMax = c.upper;
            } else {
              hasSingle1 = true;
              if (uFail > single1FailMax) single1FailMax = uFail;
              if (c.upper > single1AtKMax) single1AtKMax = c.upper;
            }
            if (c.upper < DEFAULT_UPPER - EPSILON) {
              const cd = c.upperDepth || 1;
              if (cd > maxProofDepth) maxProofDepth = cd;
              colFaint |= (c.upperFaintMask || 0);
              if (c.upperUsedDrain) colDrain = true;
            }
          } else {
            hasMixStall = true;
            if (uFail > mixFailMax) mixFailMax = uFail;
            if (c.upper > mixAtKMax) mixAtKMax = c.upper;
            if (c.upper < DEFAULT_UPPER - EPSILON) {
              const cd = c.upperDepth || 1;
              if (cd > maxProofDepth) maxProofDepth = cd;
              colFaint |= (c.upperFaintMask || 0);
              if (c.upperUsedDrain) colDrain = true;
            }
          }
        } else {
          // sm === 3 (double-Protect on stallSlots === 2)
          let bothSuccProb = 0;
          let bothSuccCount = 0;
          let bothSuccExactSelf = false;
          let oneSuccProb = 0;
          let oneSuccUpperSum = 0;
          let bothFailProb = 0;
          let bothFailUpperSum = 0;
          let tailProb = 0;
          let rowDepth = 1;
          for (let oi = 0; oi < c.outcomes.length; oi++) {
            const o = c.outcomes[oi];
            const oFaint = o.faintMask || 0;
            if (o.utility !== null) {
              bothFailProb += o.probability;
              bothFailUpperSum += o.probability * o.utility;
              if (o.utility < DEFAULT_UPPER - EPSILON) colFaint |= oFaint;
              continue;
            }
            const refSnap = getUpperSnap(o);
            if (!refSnap) {
              if (o.split) {
                tailProb += o.probability;
                continue;
              }
              feasible = false;
              break;
            }
            const insp = info.inspectOutcome(refSnap);
            if (!insp || !insp.valid) {
              feasible = false;
              break;
            }
            if (insp.succCount === 2) {
              bothSuccProb += o.probability;
              bothSuccCount++;
              if (!o.split && bothSuccCount === 1 && insp.baseKey === info.baseKey) {
                bothSuccExactSelf = true;
              } else {
                bothSuccExactSelf = false;
              }
            } else if (insp.succCount === 1) {
              oneSuccProb += o.probability;
              const st = getUpperStats(o);
              oneSuccUpperSum += o.probability * st.u;
              if (st.u < DEFAULT_UPPER - EPSILON) {
                const d = st.depth + 1;
                if (d > rowDepth) rowDepth = d;
                colFaint |= oFaint | st.faint;
                if (st.drain) colDrain = true;
              }
            } else {
              bothFailProb += o.probability;
              const st = getUpperStats(o);
              bothFailUpperSum += o.probability * st.u;
              if (st.u < DEFAULT_UPPER - EPSILON) {
                const d = st.depth + 1;
                if (d > rowDepth) rowDepth = d;
                colFaint |= oFaint | st.faint;
                if (st.drain) colDrain = true;
              }
            }
          }
          if (!feasible ||
              bothSuccProb > pBoth0 + 1e-7 ||
              oneSuccProb > pOne0 + 1e-7 ||
              bothFailProb > pNone0 + 1e-7 ||
              Math.abs(bothSuccProb + oneSuccProb + bothFailProb + tailProb - 1) > 1e-6 ||
              bothFailProb <= 1e-9) {
            feasible = false;
            break;
          }
          const missingBothFail = Math.max(0, pNone0 - bothFailProb);
          const uBothFail = Math.max(DEFAULT_LOWER, Math.min(DEFAULT_UPPER, (bothFailUpperSum + missingBothFail * DEFAULT_UPPER) / pNone0));
          if (rowDepth > maxProofDepth) maxProofDepth = rowDepth;
          if (Math.abs(bothSuccProb - pBoth0) <= 1e-7 && bothSuccCount === 1 && bothSuccExactSelf) {
            hasSelfStall = true;
            if (uBothFail > selfFailMax) selfFailMax = uBothFail;
            const atKBase = bothFailUpperSum + oneSuccUpperSum + tailProb * DEFAULT_UPPER;
            if (atKBase > selfAtKBaseMax) selfAtKBaseMax = atKBase;
            selfShiftActions.push(actions1[i]);
          } else {
            hasMixStall = true;
            if (uBothFail > mixFailMax) mixFailMax = uBothFail;
            if (c.upper > mixAtKMax) mixAtKMax = c.upper;
            if (c.upper < DEFAULT_UPPER - EPSILON) {
              const cd = c.upperDepth || 1;
              if (cd > maxProofDepth) maxProofDepth = cd;
              colFaint |= (c.upperFaintMask || 0);
              if (c.upperUsedDrain) colDrain = true;
            }
          }
        }
      }
      if (!feasible || !hasSelfStall) continue;
      if (info.equalTailwind && (colFaint & TW_P2_BIT) !== 0) continue;
      if (hasSingle0 && single0AtKMax >= bestUpper - EPSILON) continue;
      if (hasSingle1 && single1AtKMax >= bestUpper - EPSILON) continue;
      if (hasMixStall && mixAtKMax >= bestUpper - EPSILON) continue;

      const targetK = info.maxSafeStreak(actions2[j], selfShiftActions, maxProofDepth);
      const steps = targetK - k;
      if (steps <= 0) continue;

      let uNext = DEFAULT_UPPER;
      for (let step = steps - 1; step >= 0; step--) {
        const pk0 = 1 / Math.min(729, 3 ** Math.min(6, s0 + step));
        const qk0 = 1 - pk0;
        let vSelf: number;
        let vSingle0 = DEFAULT_LOWER;
        let vSingle1 = DEFAULT_LOWER;
        let vMix = DEFAULT_LOWER;
        if (stallSlots === 1) {
          vSelf = qk0 * selfFailMax + pk0 * uNext;
          if (hasMixStall) {
            const vMixCons = qk0 * mixFailMax + pk0 * DEFAULT_UPPER;
            vMix = step === 0 ? Math.min(mixAtKMax, vMixCons) : vMixCons;
          }
        } else {
          const pk1 = 1 / Math.min(729, 3 ** Math.min(6, s1 + step));
          const qk1 = 1 - pk1;
          const vSelfCons = (qk0 * qk1) * selfFailMax + (pk0 * qk1 + qk0 * pk1) * DEFAULT_UPPER + (pk0 * pk1) * uNext;
          vSelf = step === 0 ? Math.min(selfAtKBaseMax + (pk0 * pk1) * uNext, vSelfCons) : vSelfCons;
          if (hasSingle0) {
            const vS0Cons = qk0 * single0FailMax + pk0 * DEFAULT_UPPER;
            vSingle0 = step === 0 ? Math.min(single0AtKMax, vS0Cons) : vS0Cons;
          }
          if (hasSingle1) {
            const vS1Cons = qk1 * single1FailMax + pk1 * DEFAULT_UPPER;
            vSingle1 = step === 0 ? Math.min(single1AtKMax, vS1Cons) : vS1Cons;
          }
          if (hasMixStall) {
            const vMixCons = (qk0 * qk1) * mixFailMax + (1 - qk0 * qk1) * DEFAULT_UPPER;
            vMix = step === 0 ? Math.min(mixAtKMax, vMixCons) : vMixCons;
          }
        }
        uNext = Math.max(nonStallMax, vSelf, vSingle0, vSingle1, vMix);
      }
      const candUpper = Math.min(DEFAULT_UPPER, Math.max(node.lower, uNext + 1e-10));
      if (candUpper < bestUpper - EPSILON) {
        bestUpper = candUpper;
        bestDepth = steps + maxProofDepth;
        bestFaint = colFaint;
        bestDrain = colDrain;
      }
    }

    if (bestUpper < node.upper - EPSILON) {
      if (bestUpper <= node.lower) {
        node.upper = node.lower;
        node.upperDepth = Math.max(bestDepth, node.lowerDepth);
      } else {
        node.upper = bestUpper;
        node.upperDepth = bestDepth;
      }
      node.upperFaintMask = bestFaint;
      node.upperUsedDrain = bestDrain;
      host.stats.protectContractions++;
    }
    return;
  }

  // Symmetric case: stallingSide === 1 (P2 stalling; try eligible P1 row i to tighten node.lower).
  const colStallMask = new Uint8Array(n);
  let anyFullStall = false;
  for (let j = 0; j < n; j++) {
    const sm = getStallMask(actions2[j]);
    colStallMask[j] = sm;
    if (sm === fullMask) anyFullStall = true;
  }
  if (!anyFullStall) return;

  let bestLower = node.lower;
  let bestDepth = node.lowerDepth;
  let bestFaint = node.lowerFaintMask;
  let bestDrain = node.lowerUsedDrain;

  for (let i = 0; i < m; i++) {
    if (!info.isOpponentActionEligible(actions1[i])) continue;
    const row = cells[i];
    let nonStallMin = DEFAULT_UPPER;
    let maxProofDepth = 1;
    let rowFaint = (actions1[i] as any)?.hasTailwind ? TW_P1_BIT : 0;
    let rowDrain = Boolean((actions1[i] as any)?.hasDrain);
    let feasible = true;
    for (let j = 0; j < n; j++) {
      if (colStallMask[j] > 0) continue;
      const c = row[j];
      if (c.lower <= bestLower + EPSILON) {
        feasible = false;
        break;
      }
      if (c.lower < nonStallMin) nonStallMin = c.lower;
      if (c.lower > DEFAULT_LOWER + EPSILON) {
        const d = c.lowerDepth || 1;
        if (d > maxProofDepth) maxProofDepth = d;
        rowFaint |= (c.lowerFaintMask || 0);
        if (c.lowerUsedDrain) rowDrain = true;
      }
    }
    if (!feasible) continue;

    let hasSelfStall = false;
    let selfFailMin = DEFAULT_UPPER;
    let selfAtKBaseMin = DEFAULT_UPPER;
    const selfShiftActions: any[] = [];
    let hasSingle0 = false;
    let single0FailMin = DEFAULT_UPPER;
    let single0AtKMin = DEFAULT_UPPER;
    let hasSingle1 = false;
    let single1FailMin = DEFAULT_UPPER;
    let single1AtKMin = DEFAULT_UPPER;
    let hasMixStall = false;
    let mixFailMin = DEFAULT_UPPER;
    let mixAtKMin = DEFAULT_UPPER;

    for (let j = 0; j < n; j++) {
      const sm = colStallMask[j];
      if (sm === 0) continue;
      const c = row[j];
      if (!c.outcomes || c.cursor || (c.remainingProbability && c.remainingProbability > EPSILON)) {
        feasible = false;
        break;
      }
      if (sm === 1 || sm === 2) {
        const pSlot = sm === 1 ? p0 : p1;
        const qSlot = sm === 1 ? q0 : q1;
        let succProb = 0;
        let succCount = 0;
        let succIsExactSelf = false;
        let failLowerSum = 0;
        let failProb = 0;
        let tailProb = 0;
        let colFailDepth = 1;
        for (let oi = 0; oi < c.outcomes.length; oi++) {
          const o = c.outcomes[oi];
          const oFaint = o.faintMask || 0;
          if (o.utility !== null) {
            failProb += o.probability;
            failLowerSum += o.probability * o.utility;
            if (o.utility > DEFAULT_LOWER + EPSILON) rowFaint |= oFaint;
            continue;
          }
          const refSnap = getLowerSnap(o);
          if (!refSnap) {
            if (o.split) {
              tailProb += o.probability;
              continue;
            }
            feasible = false;
            break;
          }
          const insp = info.inspectOutcome(refSnap);
          if (!insp || !insp.valid) {
            feasible = false;
            break;
          }
          if (insp.succCount === 1 && (insp.succMask === undefined || insp.succMask === sm)) {
            succProb += o.probability;
            succCount++;
            if (stallSlots === 1 && !o.split && succCount === 1 && insp.baseKey === info.baseKey) {
              succIsExactSelf = true;
            } else {
              succIsExactSelf = false;
            }
          } else if (insp.succCount === 0) {
            failProb += o.probability;
            const st = getLowerStats(o);
            failLowerSum += o.probability * st.l;
            if (st.l > DEFAULT_LOWER + EPSILON) {
              const d = st.depth + 1;
              if (d > colFailDepth) colFailDepth = d;
              rowFaint |= oFaint | st.faint;
              if (st.drain) rowDrain = true;
            }
          } else {
            feasible = false;
            break;
          }
        }
        if (!feasible ||
            succProb > pSlot + 1e-7 ||
            failProb > qSlot + 1e-7 ||
            Math.abs(succProb + failProb + tailProb - 1) > 1e-6 ||
            failProb <= 1e-9) {
          feasible = false;
          break;
        }
        const missingFail = Math.max(0, qSlot - failProb);
        const lFail = Math.max(DEFAULT_LOWER, Math.min(DEFAULT_UPPER, (failLowerSum + missingFail * DEFAULT_LOWER) / qSlot));
        if (colFailDepth > maxProofDepth) maxProofDepth = colFailDepth;
        if (stallSlots === 1 && Math.abs(succProb - pSlot) <= 1e-7 && succCount === 1 && succIsExactSelf) {
          hasSelfStall = true;
          if (lFail < selfFailMin) selfFailMin = lFail;
          selfShiftActions.push(actions2[j]);
        } else if (stallSlots === 2) {
          if (sm === 1) {
            hasSingle0 = true;
            if (lFail < single0FailMin) single0FailMin = lFail;
            if (c.lower < single0AtKMin) single0AtKMin = c.lower;
          } else {
            hasSingle1 = true;
            if (lFail < single1FailMin) single1FailMin = lFail;
            if (c.lower < single1AtKMin) single1AtKMin = c.lower;
          }
          if (c.lower > DEFAULT_LOWER + EPSILON) {
            const cd = c.lowerDepth || 1;
            if (cd > maxProofDepth) maxProofDepth = cd;
            rowFaint |= (c.lowerFaintMask || 0);
            if (c.lowerUsedDrain) rowDrain = true;
          }
        } else {
          hasMixStall = true;
          if (lFail < mixFailMin) mixFailMin = lFail;
          if (c.lower < mixAtKMin) mixAtKMin = c.lower;
          if (c.lower > DEFAULT_LOWER + EPSILON) {
            const cd = c.lowerDepth || 1;
            if (cd > maxProofDepth) maxProofDepth = cd;
            rowFaint |= (c.lowerFaintMask || 0);
            if (c.lowerUsedDrain) rowDrain = true;
          }
        }
      } else {
        // sm === 3 (double-Protect on stallSlots === 2)
        let bothSuccProb = 0;
        let bothSuccCount = 0;
        let bothSuccExactSelf = false;
        let oneSuccProb = 0;
        let oneSuccLowerSum = 0;
        let bothFailProb = 0;
        let bothFailLowerSum = 0;
        let tailProb = 0;
        let colDepth = 1;
        for (let oi = 0; oi < c.outcomes.length; oi++) {
          const o = c.outcomes[oi];
          const oFaint = o.faintMask || 0;
          if (o.utility !== null) {
            bothFailProb += o.probability;
            bothFailLowerSum += o.probability * o.utility;
            if (o.utility > DEFAULT_LOWER + EPSILON) rowFaint |= oFaint;
            continue;
          }
          const refSnap = getLowerSnap(o);
          if (!refSnap) {
            if (o.split) {
              tailProb += o.probability;
              continue;
            }
            feasible = false;
            break;
          }
          const insp = info.inspectOutcome(refSnap);
          if (!insp || !insp.valid) {
            feasible = false;
            break;
          }
          if (insp.succCount === 2) {
            bothSuccProb += o.probability;
            bothSuccCount++;
            if (!o.split && bothSuccCount === 1 && insp.baseKey === info.baseKey) {
              bothSuccExactSelf = true;
            } else {
              bothSuccExactSelf = false;
            }
          } else if (insp.succCount === 1) {
            oneSuccProb += o.probability;
            const st = getLowerStats(o);
            oneSuccLowerSum += o.probability * st.l;
            if (st.l > DEFAULT_LOWER + EPSILON) {
              const d = st.depth + 1;
              if (d > colDepth) colDepth = d;
              rowFaint |= oFaint | st.faint;
              if (st.drain) rowDrain = true;
            }
          } else {
            bothFailProb += o.probability;
            const st = getLowerStats(o);
            bothFailLowerSum += o.probability * st.l;
            if (st.l > DEFAULT_LOWER + EPSILON) {
              const d = st.depth + 1;
              if (d > colDepth) colDepth = d;
              rowFaint |= oFaint | st.faint;
              if (st.drain) rowDrain = true;
            }
          }
        }
        if (!feasible ||
            bothSuccProb > pBoth0 + 1e-7 ||
            oneSuccProb > pOne0 + 1e-7 ||
            bothFailProb > pNone0 + 1e-7 ||
            Math.abs(bothSuccProb + oneSuccProb + bothFailProb + tailProb - 1) > 1e-6 ||
            bothFailProb <= 1e-9) {
          feasible = false;
          break;
        }
        const missingBothFail = Math.max(0, pNone0 - bothFailProb);
        const lBothFail = Math.max(DEFAULT_LOWER, Math.min(DEFAULT_UPPER, (bothFailLowerSum + missingBothFail * DEFAULT_LOWER) / pNone0));
        if (colDepth > maxProofDepth) maxProofDepth = colDepth;
        if (Math.abs(bothSuccProb - pBoth0) <= 1e-7 && bothSuccCount === 1 && bothSuccExactSelf) {
          hasSelfStall = true;
          if (lBothFail < selfFailMin) selfFailMin = lBothFail;
          const atKBase = bothFailLowerSum + oneSuccLowerSum + tailProb * DEFAULT_LOWER;
          if (atKBase < selfAtKBaseMin) selfAtKBaseMin = atKBase;
          selfShiftActions.push(actions2[j]);
        } else {
          hasMixStall = true;
          if (lBothFail < mixFailMin) mixFailMin = lBothFail;
          if (c.lower < mixAtKMin) mixAtKMin = c.lower;
          if (c.lower > DEFAULT_LOWER + EPSILON) {
            const cd = c.lowerDepth || 1;
            if (cd > maxProofDepth) maxProofDepth = cd;
            rowFaint |= (c.lowerFaintMask || 0);
            if (c.lowerUsedDrain) rowDrain = true;
          }
        }
      }
    }
    if (!feasible || !hasSelfStall) continue;
    if (info.equalTailwind && (rowFaint & TW_P1_BIT) !== 0) continue;
    if (hasSingle0 && single0AtKMin <= bestLower + EPSILON) continue;
    if (hasSingle1 && single1AtKMin <= bestLower + EPSILON) continue;
    if (hasMixStall && mixAtKMin <= bestLower + EPSILON) continue;

    const targetK = info.maxSafeStreak(actions1[i], selfShiftActions, maxProofDepth);
    const steps = targetK - k;
    if (steps <= 0) continue;

    let lNext = DEFAULT_LOWER;
    for (let step = steps - 1; step >= 0; step--) {
      const pk0 = 1 / Math.min(729, 3 ** Math.min(6, s0 + step));
      const qk0 = 1 - pk0;
      let vSelf: number;
      let vSingle0 = DEFAULT_UPPER;
      let vSingle1 = DEFAULT_UPPER;
      let vMix = DEFAULT_UPPER;
      if (stallSlots === 1) {
        vSelf = qk0 * selfFailMin + pk0 * lNext;
        if (hasMixStall) {
          const vMixCons = qk0 * mixFailMin + pk0 * DEFAULT_LOWER;
          vMix = step === 0 ? Math.max(mixAtKMin, vMixCons) : vMixCons;
        }
      } else {
        const pk1 = 1 / Math.min(729, 3 ** Math.min(6, s1 + step));
        const qk1 = 1 - pk1;
        const vSelfCons = (qk0 * qk1) * selfFailMin + (pk0 * qk1 + qk0 * pk1) * DEFAULT_LOWER + (pk0 * pk1) * lNext;
        vSelf = step === 0 ? Math.max(selfAtKBaseMin + (pk0 * pk1) * lNext, vSelfCons) : vSelfCons;
        if (hasSingle0) {
          const vS0Cons = qk0 * single0FailMin + pk0 * DEFAULT_LOWER;
          vSingle0 = step === 0 ? Math.max(single0AtKMin, vS0Cons) : vS0Cons;
        }
        if (hasSingle1) {
          const vS1Cons = qk1 * single1FailMin + pk1 * DEFAULT_LOWER;
          vSingle1 = step === 0 ? Math.max(single1AtKMin, vS1Cons) : vS1Cons;
        }
        if (hasMixStall) {
          const vMixCons = (qk0 * qk1) * mixFailMin + (1 - qk0 * qk1) * DEFAULT_LOWER;
          vMix = step === 0 ? Math.max(mixAtKMin, vMixCons) : vMixCons;
        }
      }
      lNext = Math.min(nonStallMin, vSelf, vSingle0, vSingle1, vMix);
    }
    const candLower = Math.max(DEFAULT_LOWER, Math.min(node.upper, lNext - 1e-10));
    if (candLower > bestLower + EPSILON) {
      bestLower = candLower;
      bestDepth = steps + maxProofDepth;
      bestFaint = rowFaint;
      bestDrain = rowDrain;
    }
  }

  if (bestLower > node.lower + EPSILON) {
    if (bestLower >= node.upper) {
      node.lower = node.upper;
      node.lowerDepth = Math.max(bestDepth, node.upperDepth);
    } else {
      node.lower = bestLower;
      node.lowerDepth = bestDepth;
    }
    node.lowerFaintMask = bestFaint;
    node.lowerUsedDrain = bestDrain;
    host.stats.protectContractions++;
  }
}

