import {
  DEFAULT_LOWER,
  DEFAULT_UPPER,
  EPSILON,
  FRONTIER_TIE_EPSILON,
  type BoundedCell,
  type BoundedSearchHost,
  type FrontierSelection,
  type SearchNode,
} from './types';
import {selectCellChild} from './child-selector';

export function ensureAxisStats(node: SearchNode): void {
  if (node.rowFloor) return;
  const cells = node.cells!;
  const m = cells.length;
  const n = cells[0].length;
  const rowFloor = new Float64Array(m);
  const rowOptFloor = new Float64Array(m);
  const rowLowerSum = new Float64Array(m);
  const colCeil = new Float64Array(n);
  const colOptCeil = new Float64Array(n);
  const colUpperSum = new Float64Array(n);
  for (let j = 0; j < n; j++) {
    colCeil[j] = -Infinity;
    colOptCeil[j] = -Infinity;
  }
  let bestPureRowFloor = -Infinity;
  for (let i = 0; i < m; i++) {
    const row = cells[i];
    let rf = Infinity;
    let rof = Infinity;
    let rls = 0;
    for (let j = 0; j < n; j++) {
      const lo = row[j].lower;
      const hi = row[j].upper;
      if (lo < rf) rf = lo;
      if (hi < rof) rof = hi;
      rls += lo;
      if (hi > colCeil[j]) colCeil[j] = hi;
      if (lo > colOptCeil[j]) colOptCeil[j] = lo;
      colUpperSum[j] += hi;
    }
    rowFloor[i] = rf;
    rowOptFloor[i] = rof;
    rowLowerSum[i] = rls;
    if (rf > bestPureRowFloor) bestPureRowFloor = rf;
  }
  let bestPureColCeil = Infinity;
  for (let j = 0; j < n; j++) {
    if (colCeil[j] < bestPureColCeil) bestPureColCeil = colCeil[j];
  }
  node.rowFloor = rowFloor;
  node.rowOptFloor = rowOptFloor;
  node.rowLowerSum = rowLowerSum;
  node.colCeil = colCeil;
  node.colOptCeil = colOptCeil;
  node.colUpperSum = colUpperSum;
  node.rowOpaqueProbes = new Int32Array(m);
  node.colOpaqueProbes = new Int32Array(n);
  node.rowStallProbes = new Int32Array(m);
  node.colStallProbes = new Int32Array(n);
  node.bestPureRowFloor = bestPureRowFloor;
  node.bestPureColCeil = bestPureColCeil;
}


export function selectionPolicyForRoot(host: BoundedSearchHost, root: SearchNode): 'auto' | 'security' | 'joint' {
  if (host.options.selectionPolicy !== 'auto') {
    return host.options.selectionPolicy;
  }
  if (!root.initialized || !root.lowerSolution || !root.upperSolution) {
    host.autoJoint = false;
    return 'security';
  }
  if (!root.rowFloor) ensureAxisStats(root);
  const bestPureRowFloor = root.bestPureRowFloor ?? DEFAULT_LOWER;
  const bestPureColumnCeiling = root.bestPureColCeil ?? DEFAULT_UPPER;
  const isLarge = (root.actions1?.length ?? 0) * (root.actions2?.length ?? 0) > 25;
  const flatUpper = root.upperSolution.value >= DEFAULT_UPPER - EPSILON;
  const flatLower = root.lowerSolution.value <= DEFAULT_LOWER + EPSILON;
  const lowerMixedEps = isLarge ? (flatUpper ? Math.max(1e-3, host.options.tolerance * 0.5) : 1e-3) : 1e-9;
  const upperMixedEps = isLarge ? (flatLower ? Math.max(1e-3, host.options.tolerance * 0.5) : 1e-3) : 1e-9;
  const isMixed =
    root.lowerSolution.value > bestPureRowFloor + lowerMixedEps ||
    root.upperSolution.value < bestPureColumnCeiling - upperMixedEps;
  host.autoJoint = isMixed;
  return isMixed ? 'joint' : 'security';
}


export function selectFrontier(
host: BoundedSearchHost,
root: SearchNode,
selectionPolicy = host.options.selectionPolicy,
): FrontierSelection | null {
  const path = new Set();
  let node = root;
  // A root security proof propagates through positive-probability child
  // outcomes: refining a lower root certificate requires lower certificates
  // from every unresolved descendant on that path. Keep this scheduling
  // direction for the whole traversal; mixed local matrices still use joint
  // selection.
  let lowerProof = false;
  let directionChosen = selectionPolicy !== 'security';
  while (node && node.terminal === null) {
    if (!node.initialized) return {node, initialize: true};
    if (path.has(node)) return null;
    path.add(node);
    if (node.dirty !== false) host._refresh(node);
    if (!node.rowFloor) ensureAxisStats(node);
    const cells = node.cells;
    const m = cells.length;
    const n = cells[0].length;
    const isLargeMatrix = m * n > 25;
    const prior = isLargeMatrix ? host._ensureOrderingPrior(node) : null;

    if (!directionChosen) {
      const atUpperCeiling = root.upper >= DEFAULT_UPPER - EPSILON;
      const atLowerFloor = root.lower <= DEFAULT_LOWER + EPSILON;
      const rFloor = node.rowFloor!;
      const rOptFloor = node.rowOptFloor!;
      const rLowerSum = node.rowLowerSum!;
      const cCeil = node.colCeil!;
      const cOptCeil = node.colOptCeil!;
      const cUpperSum = node.colUpperSum!;
      if (atUpperCeiling && !atLowerFloor) {
        let incI = 0;
        for (let i = 1; i < m; i++) {
          if (rFloor[i] > rFloor[incI] + FRONTIER_TIE_EPSILON ||
              (Math.abs(rFloor[i] - rFloor[incI]) <= FRONTIER_TIE_EPSILON &&
               rLowerSum[i] > rLowerSum[incI] + n * FRONTIER_TIE_EPSILON)) {
            incI = i;
          }
        }
        const optimisticFloor = rOptFloor[incI];
        if (optimisticFloor < root.upper - EPSILON) {
          if (isLargeMatrix && optimisticFloor - root.lower > Math.max(host.options.tolerance * 0.5, FRONTIER_TIE_EPSILON)) {
            lowerProof = true;
          } else if (isLargeMatrix) {
            let anotherCanClose = false;
            const target = root.upper - Math.max(host.options.tolerance, FRONTIER_TIE_EPSILON);
            for (let i = 0; i < m; i++) {
              if (i !== incI && rOptFloor[i] >= target) {
                anotherCanClose = true;
                break;
              }
            }
            lowerProof = anotherCanClose ? (host.proofTurn & 1) === 1 : false;
          } else {
            lowerProof = false;
          }
        } else if (host.proofTurn > 16) {
          let allExpanded = isLargeMatrix;
          if (!allExpanded) {
            allExpanded = true;
            const incRow = cells[incI];
            for (let j = 0; j < n; j++) {
              if (!incRow[j].outcomes) { allExpanded = false; break; }
            }
          }
          lowerProof = allExpanded ? (host.proofTurn & 3) !== 0 : true;
        } else {
          lowerProof = true;
        }
      } else if (atLowerFloor && !atUpperCeiling) {
        let incJ = 0;
        for (let j = 1; j < n; j++) {
          if (cCeil[j] < cCeil[incJ] - FRONTIER_TIE_EPSILON ||
              (Math.abs(cCeil[j] - cCeil[incJ]) <= FRONTIER_TIE_EPSILON &&
               cUpperSum[j] < cUpperSum[incJ] - m * FRONTIER_TIE_EPSILON)) {
            incJ = j;
          }
        }
        const optimisticCeiling = cOptCeil[incJ];
        if (optimisticCeiling > root.lower + EPSILON) {
          if (isLargeMatrix && root.upper - optimisticCeiling > Math.max(host.options.tolerance * 0.5, FRONTIER_TIE_EPSILON)) {
            lowerProof = false;
          } else if (isLargeMatrix) {
            let anotherCanClose = false;
            const target = root.lower + Math.max(host.options.tolerance, FRONTIER_TIE_EPSILON);
            for (let j = 0; j < n; j++) {
              if (j !== incJ && cOptCeil[j] <= target) {
                anotherCanClose = true;
                break;
              }
            }
            lowerProof = anotherCanClose ? (host.proofTurn & 1) === 1 : true;
          } else {
            lowerProof = true;
          }
        } else if (host.proofTurn > 16) {
          let allExpanded = isLargeMatrix;
          if (!allExpanded) {
            allExpanded = true;
            for (let i = 0; i < m; i++) {
              if (!cells[i][incJ].outcomes) { allExpanded = false; break; }
            }
          }
          lowerProof = allExpanded ? (host.proofTurn & 3) === 0 : false;
        } else {
          lowerProof = false;
        }
      } else if (atUpperCeiling && atLowerFloor) {
        if (isLargeMatrix) {
          if (prior) {
            if (prior.value >= 0.2) lowerProof = (host.proofTurn & 3) !== 0;
            else if (prior.value <= -0.2) lowerProof = (host.proofTurn & 3) === 0;
            else lowerProof = prior.value >= 0 ? (host.proofTurn & 1) === 0 : (host.proofTurn & 1) === 1;
          } else if (m >= 2 * n) lowerProof = (host.proofTurn & 3) !== 0;
          else if (n >= 2 * m) lowerProof = (host.proofTurn & 3) === 0;
          else lowerProof = m >= n ? (host.proofTurn & 1) === 0 : (host.proofTurn & 1) === 1;
        } else {
          let incI = 0;
          for (let i = 1; i < m; i++) {
            if (rFloor[i] > rFloor[incI] + FRONTIER_TIE_EPSILON ||
                (Math.abs(rFloor[i] - rFloor[incI]) <= FRONTIER_TIE_EPSILON &&
                 rLowerSum[i] > rLowerSum[incI] + n * FRONTIER_TIE_EPSILON)) {
              incI = i;
            }
          }
          const optimisticFloor = rOptFloor[incI];
          if (optimisticFloor < root.upper - EPSILON) {
            lowerProof = false;
          } else if (host.proofTurn > 16) {
            let allExpanded = true;
            const incRow = cells[incI];
            for (let j = 0; j < n; j++) {
              if (!incRow[j].outcomes) { allExpanded = false; break; }
            }
            lowerProof = allExpanded ? (host.proofTurn & 1) === 1 : true;
          } else {
            lowerProof = true;
          }
        }
      } else {
        lowerProof = (host.proofTurn & 1) === 1;
      }
      directionChosen = true;
    }

    // Exact/tolerance-aware dual-optimality witness check for flat bounds
    const flatUpper = (node.upperSolution?.value ?? DEFAULT_UPPER) >= DEFAULT_UPPER - EPSILON;
    const flatLower = (node.lowerSolution?.value ?? DEFAULT_LOWER) <= DEFAULT_LOWER + EPSILON;
    let useLowerP1 = false;
    if (flatUpper && !flatLower && node.lowerSolution?.p1) {
      const lp1 = node.lowerSolution.p1;
      const supI: number[] = [];
      const supW: number[] = [];
      for (let i = 0; i < m; i++) {
        if (lp1[i] > 1e-15) {
          supI.push(i);
          supW.push(lp1[i]);
        }
      }
      let minOptEv = Infinity;
      for (let j = 0; j < n; j++) {
        let ev = 0;
        for (let k = 0; k < supI.length; k++) ev += supW[k] * cells[supI[k]][j].upper;
        if (ev < minOptEv) minOptEv = ev;
      }
      const upperVal = node.upperSolution?.value ?? DEFAULT_UPPER;
      const lowerVal = node.lowerSolution.value;
      const closeTarget = upperVal - Math.max(host.options.tolerance, EPSILON);
      const tightenFloor = lowerVal + Math.max(host.options.tolerance * 0.5, FRONTIER_TIE_EPSILON);
      useLowerP1 = minOptEv >= upperVal - EPSILON ||
        (isLargeMatrix && (minOptEv >= closeTarget || minOptEv > tightenFloor));
    }
    let useUpperP2 = false;
    if (flatLower && !flatUpper && node.upperSolution?.p2) {
      const up2 = node.upperSolution.p2;
      const supJ: number[] = [];
      const supW: number[] = [];
      for (let j = 0; j < n; j++) {
        if (up2[j] > 1e-15) {
          supJ.push(j);
          supW.push(up2[j]);
        }
      }
      let maxOptEv = -Infinity;
      for (let i = 0; i < m; i++) {
        const row = cells[i];
        let ev = 0;
        for (let k = 0; k < supJ.length; k++) ev += row[supJ[k]].lower * supW[k];
        if (ev > maxOptEv) maxOptEv = ev;
      }
      const lowerVal = node.lowerSolution?.value ?? DEFAULT_LOWER;
      const upperVal = node.upperSolution.value;
      const closeTarget = lowerVal + Math.max(host.options.tolerance, EPSILON);
      const tightenCeil = upperVal - Math.max(host.options.tolerance * 0.5, FRONTIER_TIE_EPSILON);
      useUpperP2 = maxOptEv <= lowerVal + EPSILON ||
        (isLargeMatrix && (maxOptEv <= closeTarget || maxOptEv < tightenCeil));
    }
    const rowStrategy = (useLowerP1 ? node.lowerSolution?.p1 : node.upperSolution?.p1) || [];
    const colStrategy = (useUpperP2 ? node.upperSolution?.p2 : node.lowerSolution?.p2) || [];

    const canExpandCell = (cell: BoundedCell) => {
      if (cell.upper - cell.lower <= 1e-9) return false;
      if (!cell.outcomes || cell.cursor) return true;
      const outs = cell.outcomes;
      for (let k = 0; k < outs.length; k++) {
        const outcome = outs[k];
        if (outcome.utility !== null) continue;
        if (outcome.split) {
          const loN = outcome.child;
          const hasLo = !!(loN || outcome.lazyLowerSnapshot);
          const loVal = loN ? loN.lower : (outcome.lazyLowerSnapshot ? (outcome.lazyLower ?? DEFAULT_LOWER) : DEFAULT_LOWER);
          const loFaint = loN ? loN.lowerFaintMask : (outcome.lazyLowerFaintMask || 0);
          const loDrain = loN ? loN.lowerUsedDrain : Boolean(outcome.lazyLowerUsedDrain);
          const loRF = outcome.lowerReqNoFaintMask || 0;
          const loV = !!(hasLo && loVal > DEFAULT_LOWER + EPSILON &&
            ((loRF !== 0 && (loFaint & loRF) !== 0) || (outcome.lowerReqNoDrain && loDrain)));

          const hiN = outcome.upperChild;
          const hasHi = !!(hiN || outcome.lazyUpperSnapshot);
          const hiVal = hiN ? hiN.upper : (outcome.lazyUpperSnapshot ? (outcome.lazyUpper ?? DEFAULT_UPPER) : DEFAULT_UPPER);
          const hiFaint = hiN ? hiN.upperFaintMask : (outcome.lazyUpperFaintMask || 0);
          const hiDrain = hiN ? hiN.upperUsedDrain : Boolean(outcome.lazyUpperUsedDrain);
          const hiRF = outcome.upperReqNoFaintMask || 0;
          const hiV = !!(hasHi && hiVal < DEFAULT_UPPER - EPSILON &&
            ((hiRF !== 0 && (hiFaint & hiRF) !== 0) || (outcome.upperReqNoDrain && hiDrain)));

          const lo = Math.max(hasLo && !loV ? loVal : DEFAULT_LOWER, outcome.validBoxLower ?? DEFAULT_LOWER);
          const hi = Math.min(hasHi && !hiV ? hiVal : DEFAULT_UPPER, outcome.validBoxUpper ?? DEFAULT_UPPER);
          if (hi - lo <= 1e-9) continue;
          if (!host.limitReached) return true;
          if (loN && !loV && loN.upper - loN.lower > 1e-9) return true;
          if (hiN && !hiV && hiN.upper - hiN.lower > 1e-9) return true;
          if (!loN && outcome.lazyLowerSnapshot && host.nodes.has(host._key(outcome.lazyLowerSnapshot))) return true;
          if (!hiN && outcome.lazyUpperSnapshot && host.nodes.has(host._key(outcome.lazyUpperSnapshot))) return true;
        } else if (outcome.child) {
          if (outcome.child.upper - outcome.child.lower > 1e-9) return true;
        } else if (outcome.lazySnapshot) {
          const gap = (outcome.lazyUpper ?? DEFAULT_UPPER) - (outcome.lazyLower ?? DEFAULT_LOWER);
          if (gap <= 1e-9) continue;
          if (!host.limitReached || host.nodes.has(host._key(outcome.lazySnapshot))) return true;
        }
      }
      return false;
    };

    const priorCellScore = (i: number, j: number): number =>
      prior ? (prior.p1Strategy[i] + 1e-3) * (prior.p2Strategy[j] + 1e-3) : 0;

    const chooseJoint = () => {
      let selected: {i: number; j: number; cell: BoundedCell; score: number; gap: number; pScore: number} | null = null;
      // Fast path: scan only positive-support pairs O(|supp1| * |supp2|)
      const supR: number[] = [];
      const supC: number[] = [];
      for (let i = 0; i < m; i++) if ((rowStrategy[i] || 0) > 1e-15) supR.push(i);
      for (let j = 0; j < n; j++) if ((colStrategy[j] || 0) > 1e-15) supC.push(j);
      for (let ri = 0; ri < supR.length; ri++) {
        const i = supR[ri];
        const row = cells[i];
        const rw = rowStrategy[i];
        for (let cj = 0; cj < supC.length; cj++) {
          const j = supC[cj];
          const cell = row[j];
          if (!canExpandCell(cell)) continue;
          const gap = cell.upper - cell.lower;
          const score = rw * colStrategy[j] * gap;
          const pScore = priorCellScore(i, j);
          if (!selected || score > selected.score + EPSILON ||
              (Math.abs(score - selected.score) <= EPSILON &&
               (gap > selected.gap + EPSILON ||
                (Math.abs(gap - selected.gap) <= EPSILON && pScore > selected.pScore + EPSILON)))) {
            selected = {i, j, cell, score, gap, pScore};
          }
        }
      }
      if (selected && selected.score > EPSILON) return selected;
      for (let i = 0; i < m; i++) {
        const row = cells[i];
        for (let j = 0; j < n; j++) {
          const cell = row[j];
          if (!canExpandCell(cell)) continue;
          const gap = cell.upper - cell.lower;
          const pScore = priorCellScore(i, j);
          if (!selected || gap > selected.gap + EPSILON ||
              (Math.abs(gap - selected.gap) <= EPSILON && pScore > selected.pScore + EPSILON)) {
            selected = {i, j, cell, score: 0, gap, pScore};
          }
        }
      }
      return selected;
    };

    const chooseJointUnexpanded = (requirePositiveSupport = false) => {
      let selected: {i: number; j: number; cell: BoundedCell; score: number; gap: number; pScore: number} | null = null;
      const supR: number[] = [];
      const supC: number[] = [];
      for (let i = 0; i < m; i++) if ((rowStrategy[i] || 0) > 1e-15) supR.push(i);
      for (let j = 0; j < n; j++) if ((colStrategy[j] || 0) > 1e-15) supC.push(j);
      for (let ri = 0; ri < supR.length; ri++) {
        const i = supR[ri];
        const row = cells[i];
        const rw = rowStrategy[i];
        for (let cj = 0; cj < supC.length; cj++) {
          const j = supC[cj];
          const cell = row[j];
          if (cell.outcomes || cell.upper - cell.lower <= 1e-9) continue;
          const gap = cell.upper - cell.lower;
          const score = rw * colStrategy[j] * gap;
          const pScore = priorCellScore(i, j);
          if (!selected || score > selected.score + EPSILON ||
              (Math.abs(score - selected.score) <= EPSILON &&
               (gap > selected.gap + EPSILON ||
                (Math.abs(gap - selected.gap) <= EPSILON && pScore > selected.pScore + EPSILON)))) {
            selected = {i, j, cell, score, gap, pScore};
          }
        }
      }
      if (requirePositiveSupport || (selected && selected.score > EPSILON)) return selected;
      for (let i = 0; i < m; i++) {
        const row = cells[i];
        for (let j = 0; j < n; j++) {
          const cell = row[j];
          if (!cell.outcomes && cell.upper - cell.lower > 1e-9) {
            const gap = cell.upper - cell.lower;
            const pScore = priorCellScore(i, j);
            if (!selected || gap > selected.gap + EPSILON ||
                (Math.abs(gap - selected.gap) <= EPSILON && pScore > selected.pScore + EPSILON)) {
              selected = {i, j, cell, score: 0, gap, pScore};
            }
          }
        }
      }
      return selected;
    };

    let chosen: {i: number; j: number; cell: BoundedCell; score: number; gap: number} | null = null;
    let preferUnexpanded = false;
    let stepLowerProof = lowerProof;
    const mixedEps = isLargeMatrix ? 1e-3 : 1e-9;
    let nodePolicy = selectionPolicy;
    if (node !== root && isLargeMatrix && host.options.selectionPolicy === 'auto') {
      const bestPureR = node.bestPureRowFloor ?? DEFAULT_LOWER;
      const bestPureC = node.bestPureColCeil ?? DEFAULT_UPPER;
      const nodeMixed =
        node.lowerSolution.value > bestPureR + mixedEps ||
        node.upperSolution.value < bestPureC - mixedEps;
      nodePolicy = nodeMixed ? 'joint' : 'security';
    }
    if (nodePolicy === 'security') {
      const rowFloor = node.rowFloor!;
      const rowOptFloor = node.rowOptFloor!;
      const rowLowerSum = node.rowLowerSum!;
      const rowOpaqueProbes = node.rowOpaqueProbes!;
      const rowStallProbes = node.rowStallProbes;
      const colCeil = node.colCeil!;
      const colOptCeil = node.colOptCeil!;
      const colUpperSum = node.colUpperSum!;
      const colOpaqueProbes = node.colOpaqueProbes!;
      const colStallProbes = node.colStallProbes;
      // On large-matrix child nodes, adapt proof direction locally so the solver
      // can refute lost/won subgames instead of wasting budget proving an
      // impossible direction inherited from the root.
      if (node !== root && isLargeMatrix) {
        const vt = (node.localVisitTurn = (node.localVisitTurn || 0) + 1);
        const childFlatL = node.lower <= DEFAULT_LOWER + EPSILON;
        const childFlatU = node.upper >= DEFAULT_UPPER - EPSILON;
        if (childFlatL && childFlatU) {
          if (prior) {
            if (prior.value >= 0.2) stepLowerProof = (vt & 3) !== 0;
            else if (prior.value <= -0.2) stepLowerProof = (vt & 3) === 0;
            else stepLowerProof = (vt & 1) === 0 ? lowerProof : !lowerProof;
          } else if (m >= 2 * n) stepLowerProof = (vt & 3) !== 0;
          else if (n >= 2 * m) stepLowerProof = (vt & 3) === 0;
          else stepLowerProof = (vt & 1) === 0 ? lowerProof : !lowerProof;
        } else if (childFlatL && !childFlatU) {
          stepLowerProof = (vt & 3) !== 0 ? false : lowerProof;
        } else if (!childFlatL && childFlatU) {
          stepLowerProof = (vt & 3) !== 0 ? true : lowerProof;
        }
      }
      const bestPureRowFloor = node.bestPureRowFloor ?? DEFAULT_LOWER;
      const bestPureColumnCeiling = node.bestPureColCeil ?? DEFAULT_UPPER;
      const localLowerMixedEps = isLargeMatrix && flatUpper ? Math.max(1e-3, host.options.tolerance * 0.5) : mixedEps;
      const localUpperMixedEps = isLargeMatrix && flatLower ? Math.max(1e-3, host.options.tolerance * 0.5) : mixedEps;
      const lowerMatrixIsMixed = node.lowerSolution.value > bestPureRowFloor + localLowerMixedEps;
      const upperMatrixIsMixed = node.upperSolution.value < bestPureColumnCeiling - localUpperMixedEps;
      const mixedImprovement = (stepLowerProof && lowerMatrixIsMixed) ||
        (!stepLowerProof && upperMatrixIsMixed);
      preferUnexpanded = mixedImprovement;

      if (!mixedImprovement && stepLowerProof) {
        let row = -1;
        let bestCanClose = -1;
        let bestRound = Infinity;
        const closeTarget = node.upper - Math.max(host.options.tolerance, FRONTIER_TIE_EPSILON);
        const tightenFloor = node.lower + Math.max(host.options.tolerance * 0.5, FRONTIER_TIE_EPSILON);
        const baseRowStallStep = Math.max(64, 2 * n);
        const provenRowStallStep = Math.max(64, 8 * n);
        for (let i = 0; i < m; i++) {
          if (rowOptFloor[i] <= node.lower + FRONTIER_TIE_EPSILON) continue;
          const canClose = isLargeMatrix
            ? (rowOptFloor[i] >= closeTarget || (rowFloor[i] > DEFAULT_LOWER + EPSILON && rowOptFloor[i] > tightenFloor) ? 1 : 0)
            : 0;
          const opaqueRound = isLargeMatrix && rowFloor[i] <= DEFAULT_LOWER + EPSILON && rowLowerSum[i] <= -n + EPSILON
            ? (rowOpaqueProbes![i] >>> 5)
            : 0;
          const rowStallStep = rowFloor[i] > DEFAULT_LOWER + EPSILON ? provenRowStallStep : baseRowStallStep;
          const stallRound = isLargeMatrix && rowStallProbes ? Math.floor(rowStallProbes[i] / rowStallStep) : 0;
          const round = opaqueRound + stallRound;
          if (row < 0 ||
              canClose > bestCanClose ||
              (canClose === bestCanClose && round < bestRound) ||
              (canClose === bestCanClose && round === bestRound &&
               (rowFloor[i] > rowFloor[row] + FRONTIER_TIE_EPSILON ||
                (Math.abs(rowFloor[i] - rowFloor[row]) <= FRONTIER_TIE_EPSILON &&
                 (rowLowerSum[i] > rowLowerSum[row] + n * FRONTIER_TIE_EPSILON ||
                  (isLargeMatrix &&
                   Math.abs(rowLowerSum[i] - rowLowerSum[row]) <= n * FRONTIER_TIE_EPSILON &&
                   (rowOptFloor[i] > rowOptFloor[row] + FRONTIER_TIE_EPSILON ||
                    (prior &&
                     Math.abs(rowOptFloor[i] - rowOptFloor[row]) <= FRONTIER_TIE_EPSILON &&
                     prior.rowPrior[i] > prior.rowPrior[row] + 0.03)))))))) {
            row = i;
            bestCanClose = canClose;
            bestRound = round;
          }
        }
        if (row < 0) {
          row = 0;
          for (let i = 1; i < m; i++) {
            if (rowFloor[i] > rowFloor[row] + FRONTIER_TIE_EPSILON ||
                (Math.abs(rowFloor[i] - rowFloor[row]) <= FRONTIER_TIE_EPSILON &&
                 rowLowerSum[i] > rowLowerSum[row] + n * FRONTIER_TIE_EPSILON)) {
              row = i;
            }
          }
        }
        if (node === root && host.proofTurn > 16 && (host.proofTurn & 3) === 3) {
          const minBeating = Math.ceil(n / 2);
          let alt = -1;
          for (let i = 0; i < m; i++) {
            if (i === row) continue;
            if (rowOptFloor[i] <= node.lower + host.options.tolerance) continue;
            if (rowOptFloor[i] < rowOptFloor[row] - EPSILON) continue;
            if (rowOptFloor[i] - rowFloor[i] <= FRONTIER_TIE_EPSILON) continue;
            let beating = 0;
            const rCells = cells[i];
            for (let j = 0; j < n; j++) {
              if (rCells[j].lower > node.lower + FRONTIER_TIE_EPSILON) beating++;
            }
            if (beating < minBeating) continue;
            if (alt < 0 || rowLowerSum[i] > rowLowerSum[alt] + n * FRONTIER_TIE_EPSILON) alt = i;
          }
          if (alt >= 0) row = alt;
        }
        if (!isLargeMatrix && rowOptFloor[row] < DEFAULT_UPPER - EPSILON) {
          preferUnexpanded = true;
        }
        if (rowOptFloor[row] - rowFloor[row] > FRONTIER_TIE_EPSILON) {
          const rCells = cells[row];
          const boundTieEps = isLargeMatrix ? 1e-7 : FRONTIER_TIE_EPSILON;
          let bestJ = -1;
          let bestBound = Infinity;
          let bestCellRound = Infinity;
          let bestGap = -1;
          let bestDanger = -Infinity;
          for (let j = 0; j < n; j++) {
            const cell = rCells[j];
            if (!canExpandCell(cell)) continue;
            const gap = cell.upper - cell.lower;
            const bound = cell.lower;
            const cellRound = isLargeMatrix && cell.outcomes &&
              bound <= DEFAULT_LOWER + EPSILON && cell.upper >= DEFAULT_UPPER - EPSILON
              ? ((cell.probes || 0) >>> 4)
              : 0;
            let danger = -colUpperSum[j] / m;
            if (prior) {
              const pv = prior.payoff[row * n + j];
              const threatCeil = Math.min(0.8, Math.max(prior.value, node.lower) + 0.15);
              // True refutation threat (P2 fights back near/below Nash value): check sharpest counter first.
              // Otherwise (decisive P1 win): prove fastest-terminating non-stall cells first
              // so rowLowerSum and dominance witnesses populate before deep Protect stalls.
              danger = pv < threatCeil
                ? (2.0 - pv - 0.05 * prior.colPrior[j])
                : (danger + 0.05 * pv);
            }
            // On large matrices, when cell.lower ties, prefer smaller gap
            // (smaller upper bound) first to refute bad rows in 1-2 probes
            // instead of scanning all unrelated [-1, 1] columns first.
            const betterGap = isLargeMatrix ? (gap < bestGap - EPSILON) : (gap > bestGap + EPSILON);
            if (bestJ < 0 ||
                bound < bestBound - boundTieEps ||
                (Math.abs(bound - bestBound) <= boundTieEps &&
                 (cellRound < bestCellRound ||
                  (cellRound === bestCellRound &&
                   (betterGap ||
                    (Math.abs(gap - bestGap) <= EPSILON && danger > bestDanger + FRONTIER_TIE_EPSILON)))))) {
              bestJ = j;
              bestBound = bound;
              bestCellRound = cellRound;
              bestGap = gap;
              bestDanger = danger;
            }
          }
          if (bestJ >= 0) {
            chosen = {i: row, j: bestJ, cell: rCells[bestJ], gap: bestGap, score: bestGap};
          }
        }
      } else if (!mixedImprovement) {
        let column = -1;
        let bestCanClose = -1;
        let bestRound = Infinity;
        const closeTarget = node.lower + Math.max(host.options.tolerance, FRONTIER_TIE_EPSILON);
        const tightenCeil = node.upper - Math.max(host.options.tolerance * 0.5, FRONTIER_TIE_EPSILON);
        const baseColStallStep = Math.max(64, 2 * m);
        const provenColStallStep = Math.max(64, 8 * m);
        for (let j = 0; j < n; j++) {
          if (colOptCeil[j] >= node.upper - FRONTIER_TIE_EPSILON) continue;
          const canClose = isLargeMatrix
            ? (colOptCeil[j] <= closeTarget || (colCeil[j] < DEFAULT_UPPER - EPSILON && colOptCeil[j] < tightenCeil) ? 1 : 0)
            : 0;
          const opaqueRound = isLargeMatrix && colCeil[j] >= DEFAULT_UPPER - EPSILON && colUpperSum[j] >= m - EPSILON
            ? (colOpaqueProbes![j] >>> 5)
            : 0;
          const colStallStep = colCeil[j] < DEFAULT_UPPER - EPSILON ? provenColStallStep : baseColStallStep;
          const stallRound = isLargeMatrix && colStallProbes ? Math.floor(colStallProbes[j] / colStallStep) : 0;
          const round = opaqueRound + stallRound;
          if (column < 0 ||
              canClose > bestCanClose ||
              (canClose === bestCanClose && round < bestRound) ||
              (canClose === bestCanClose && round === bestRound &&
               (colCeil[j] < colCeil[column] - FRONTIER_TIE_EPSILON ||
                (Math.abs(colCeil[j] - colCeil[column]) <= FRONTIER_TIE_EPSILON &&
                 (colUpperSum[j] < colUpperSum[column] - m * FRONTIER_TIE_EPSILON ||
                  (isLargeMatrix &&
                   Math.abs(colUpperSum[j] - colUpperSum[column]) <= m * FRONTIER_TIE_EPSILON &&
                   (colOptCeil[j] < colOptCeil[column] - FRONTIER_TIE_EPSILON ||
                    (prior &&
                     Math.abs(colOptCeil[j] - colOptCeil[column]) <= FRONTIER_TIE_EPSILON &&
                     prior.colPrior[j] < prior.colPrior[column] - 0.03)))))))) {
            column = j;
            bestCanClose = canClose;
            bestRound = round;
          }
        }
        if (column < 0) {
          column = 0;
          for (let j = 1; j < n; j++) {
            if (colCeil[j] < colCeil[column] - FRONTIER_TIE_EPSILON ||
                (Math.abs(colCeil[j] - colCeil[column]) <= FRONTIER_TIE_EPSILON &&
                 colUpperSum[j] < colUpperSum[column] - m * FRONTIER_TIE_EPSILON)) {
              column = j;
            }
          }
        }
        if (node === root && host.proofTurn > 16 && (host.proofTurn & 3) === 2) {
          const minBeating = Math.ceil(m / 2);
          let alt = -1;
          for (let j = 0; j < n; j++) {
            if (j === column) continue;
            if (colOptCeil[j] >= node.upper - host.options.tolerance) continue;
            if (colOptCeil[j] > colOptCeil[column] + EPSILON) continue;
            if (colCeil[j] - colOptCeil[j] <= FRONTIER_TIE_EPSILON) continue;
            let beating = 0;
            for (let i = 0; i < m; i++) {
              if (cells[i][j].upper < node.upper - FRONTIER_TIE_EPSILON) beating++;
            }
            if (beating < minBeating) continue;
            if (alt < 0 || colUpperSum[j] < colUpperSum[alt] - m * FRONTIER_TIE_EPSILON) alt = j;
          }
          if (alt >= 0) column = alt;
        }
        if (!isLargeMatrix && colOptCeil[column] > DEFAULT_LOWER + EPSILON) {
          preferUnexpanded = true;
        }
        if (colCeil[column] - colOptCeil[column] > FRONTIER_TIE_EPSILON) {
          const boundTieEps = isLargeMatrix ? 1e-7 : FRONTIER_TIE_EPSILON;
          let bestI = -1;
          let bestBound = -Infinity;
          let bestCellRound = Infinity;
          let bestGap = -1;
          let bestDanger = -Infinity;
          for (let i = 0; i < m; i++) {
            const cell = cells[i][column];
            if (!canExpandCell(cell)) continue;
            const gap = cell.upper - cell.lower;
            const bound = cell.upper;
            const cellRound = isLargeMatrix && cell.outcomes &&
              cell.lower <= DEFAULT_LOWER + EPSILON && bound >= DEFAULT_UPPER - EPSILON
              ? ((cell.probes || 0) >>> 4)
              : 0;
            let danger = rowLowerSum[i] / n;
            if (prior) {
              const pv = prior.payoff[i * n + column];
              const threatFloor = Math.max(-0.8, Math.min(prior.value, node.upper) - 0.15);
              // True refutation threat (P1 fights back near/above Nash value): check sharpest counter first.
              // Otherwise (decisive P2 win): prove fastest-terminating non-stall cells first
              // so colUpperSum and dominance witnesses populate before deep Protect stalls.
              danger = pv > threatFloor
                ? (2.0 + pv + 0.05 * prior.rowPrior[i])
                : (danger - 0.05 * pv);
            }
            const betterGap = isLargeMatrix ? (gap < bestGap - EPSILON) : (gap > bestGap + EPSILON);
            if (bestI < 0 ||
                bound > bestBound + boundTieEps ||
                (Math.abs(bound - bestBound) <= boundTieEps &&
                 (cellRound < bestCellRound ||
                  (cellRound === bestCellRound &&
                   (betterGap ||
                    (Math.abs(gap - bestGap) <= EPSILON && danger > bestDanger + FRONTIER_TIE_EPSILON)))))) {
              bestI = i;
              bestBound = bound;
              bestCellRound = cellRound;
              bestGap = gap;
              bestDanger = danger;
            }
          }
          if (bestI >= 0) {
            chosen = {i: bestI, j: column, cell: cells[bestI][column], gap: bestGap, score: bestGap};
          }
        }
      }
      // If the selected security row/column is already resolved (or on small
      // matrices, when preferUnexpanded requests filling the matrix), fall
      // back to joint unexpanded/expanded frontier. On large matrices, only
      // override an expanded security choice with an unexpanded cell that has
      // strictly positive equilibrium support, avoiding full-matrix depth-1 scans.
      if (preferUnexpanded && (!chosen || chosen.cell.outcomes)) {
        const unexpanded = chooseJointUnexpanded(isLargeMatrix && !!chosen);
        if (unexpanded) chosen = unexpanded;
      }
      if (!chosen || chosen.gap <= 1e-9) chosen = chooseJoint();
    } else {
      chosen = chooseJointUnexpanded(isLargeMatrix) || chooseJoint();
      if (!chosen) chosen = chooseJointUnexpanded(false);
    }
    if (!chosen || chosen.gap <= 1e-9) return null;
    // If equilibrium support gives a zero score, the largest gap remains a
    // valid best-first fallback and preserves progress for degenerate games.
    if (chosen.score <= EPSILON) {
      let bestPScore = priorCellScore(chosen.i, chosen.j);
      for (let i = 0; i < m; i++) {
        const row = cells[i];
        for (let j = 0; j < n; j++) {
          const cell = row[j];
          if (!canExpandCell(cell)) continue;
          const gap = cell.upper - cell.lower;
          const pScore = priorCellScore(i, j);
          if (gap > chosen.gap + EPSILON ||
              (Math.abs(gap - chosen.gap) <= EPSILON && pScore > bestPScore + EPSILON)) {
            chosen = {i, j, cell, gap, score: 0};
            bestPScore = pScore;
          }
        }
      }
    }
    if (!chosen.cell.outcomes) return {node, i: chosen.i, j: chosen.j};
    if (isLargeMatrix && nodePolicy === 'security') {
      if (stepLowerProof && node.rowStallProbes) node.rowStallProbes[chosen.i]++;
      else if (!stepLowerProof && node.colStallProbes) node.colStallProbes[chosen.j]++;
    }
    // An outcome that still leaves the complete [-1, 1] interval carries
    // no directional information. On small matrices (<= 25 cells), spend one
    // transition on a sibling before descending; on large matrices (> 25 cells),
    // descend immediately so multi-turn KOs back up and refute bad rows/cols
    // without expanding thousands of Turn-1 siblings, tracking opaque probes
    // so progressive widening rotates away from stalled deep subtrees.
    const fullyUnknown = chosen.cell.outcomes &&
      chosen.cell.lower <= DEFAULT_LOWER + EPSILON &&
      chosen.cell.upper >= DEFAULT_UPPER - EPSILON;
    if (fullyUnknown) {
      if (!isLargeMatrix) {
        let sibling: {i: number; j: number; priority: number; score: number; gap: number} | null = null;
        const preferredAxis = nodePolicy === 'security' && stepLowerProof ? 'row' : 'column';
        for (let i = 0; i < m; i++) {
          const row = cells[i];
          const rw = rowStrategy[i] || 0;
          for (let j = 0; j < n; j++) {
            const cell = row[j];
            if (cell.outcomes || cell.upper - cell.lower <= 1e-9) continue;
            const priority = preferredAxis === 'row'
              ? (i === chosen.i ? 0 : j === chosen.j ? 1 : 2)
              : (j === chosen.j ? 0 : i === chosen.i ? 1 : 2);
            const score = rw * (colStrategy[j] || 0);
            const gap = cell.upper - cell.lower;
            if (!sibling || priority < sibling.priority ||
                (priority === sibling.priority &&
                 (score > sibling.score + EPSILON ||
                  (Math.abs(score - sibling.score) <= EPSILON && gap > sibling.gap + EPSILON)))) {
              sibling = {i, j, priority, score, gap};
            }
          }
        }
        if (sibling) return {node, i: sibling.i, j: sibling.j};
      } else {
        chosen.cell.probes = (chosen.cell.probes || 0) + 1;
        if (chosen.cell.coords) {
          const coords = chosen.cell.coords;
          for (let c = 0; c < coords.length; c++) {
            if (coords[c].i === chosen.i && coords[c].j === chosen.j) {
              coords[c].probes++;
              break;
            }
          }
        }
        node.rowOpaqueProbes![chosen.i]++;
        node.colOpaqueProbes![chosen.j]++;
        if (path.size >= 6) {
          if (nodePolicy === 'security' && stepLowerProof) {
            const row = cells[chosen.i];
            for (let j = 0; j < n; j++) {
              if (!row[j].outcomes && row[j].upper - row[j].lower > 1e-9) {
                return {node, i: chosen.i, j};
              }
            }
          } else {
            for (let i = 0; i < m; i++) {
              const c = cells[i][chosen.j];
              if (!c.outcomes && c.upper - c.lower > 1e-9) {
                return {node, i, j: chosen.j};
              }
            }
          }
        }
      }
    }
    const preferLowerCorner = nodePolicy === 'security'
      ? stepLowerProof
      : ((host.monoCornerTurn++ & 1) === 0);
    const {child: next, splitOutcomeIndex, refreshOnly, maxSingleScore} = selectCellChild(host, 
      node,
      chosen.cell,
      chosen.cell.outcomes,
      path,
      preferLowerCorner,
      isLargeMatrix
    );
    if (refreshOnly) {
      return {node, cell: chosen.cell, refreshOnly: true};
    }
    if (chosen.cell.cursor && 2 * chosen.cell.remainingProbability >= maxSingleScore) {
      return {node, i: chosen.i, j: chosen.j};
    }
    if (splitOutcomeIndex !== undefined) {
      return {node, i: chosen.i, j: chosen.j, splitOutcomeIndex};
    }
    if (!next) return null;
    node = next;
  }
  return null;
}


export function findAnyFrontier(host: BoundedSearchHost): FrontierSelection | null {
  const skipTerminal = host.isNativeAdapter;
  for (const node of host.nodes.values()) {
    if (host._timedOut()) {
      host.stopReason = 'time';
      return null;
    }
    if (node.terminal !== null) continue;
    if (node.upper - node.lower <= 1e-9) continue;
    if (!node.initialized) {
      return {node, initialize: true};
    }
    for (let i = 0; i < node.cells.length; i++) {
      for (let j = 0; j < node.cells[i].length; j++) {
        const cell = node.cells[i][j];
        if ((!cell.outcomes || cell.cursor) && cell.upper - cell.lower > 1e-9) return {node, i, j};
        if (cell.outcomes && cell.upper - cell.lower > 1e-9) {
          for (let k = 0; k < cell.outcomes.length; k++) {
            const o = cell.outcomes[k];
            if (o.utility !== null) continue;
            if (o.split) {
              const loN = o.child;
              const hasLo = !!(loN || o.lazyLowerSnapshot);
              const loVal = loN ? loN.lower : (o.lazyLowerSnapshot ? (o.lazyLower ?? DEFAULT_LOWER) : DEFAULT_LOWER);
              const loFaint = loN ? loN.lowerFaintMask : (o.lazyLowerFaintMask || 0);
              const loDrain = loN ? loN.lowerUsedDrain : Boolean(o.lazyLowerUsedDrain);
              const loRF = o.lowerReqNoFaintMask || 0;
              const loV = !!(hasLo && loVal > DEFAULT_LOWER + EPSILON &&
                ((loRF !== 0 && (loFaint & loRF) !== 0) || (o.lowerReqNoDrain && loDrain)));
              const hiN = o.upperChild;
              const hasHi = !!(hiN || o.lazyUpperSnapshot);
              const hiVal = hiN ? hiN.upper : (o.lazyUpperSnapshot ? (o.lazyUpper ?? DEFAULT_UPPER) : DEFAULT_UPPER);
              const hiFaint = hiN ? hiN.upperFaintMask : (o.lazyUpperFaintMask || 0);
              const hiDrain = hiN ? hiN.upperUsedDrain : Boolean(o.lazyUpperUsedDrain);
              const hiRF = o.upperReqNoFaintMask || 0;
              const hiV = !!(hasHi && hiVal < DEFAULT_UPPER - EPSILON &&
                ((hiRF !== 0 && (hiFaint & hiRF) !== 0) || (o.upperReqNoDrain && hiDrain)));
              const lo = hasLo && !loV ? loVal : DEFAULT_LOWER;
              const hi = hasHi && !hiV ? hiVal : DEFAULT_UPPER;
              if (hi - lo <= 1e-9) continue;
              if (!loN && o.lazyLowerSnapshot && !loV) {
                const existing = host.nodes.get(host._key(o.lazyLowerSnapshot));
                if (existing) {
                  host.stats.memoHits++;
                  o.child = existing;
                  o.lazyLowerSnapshot = null;
                  host._linkParentCell(existing, node, cell);
                  return {node, cell, refreshOnly: true};
                }
                if (!host.limitReached) {
                  const ch = host._intern(o.lazyLowerSnapshot, skipTerminal);
                  if (ch) {
                    o.child = ch;
                    o.lazyLowerSnapshot = null;
                    host._linkParentCell(ch, node, cell);
                    return ch.initialized ? {node, cell, refreshOnly: true} : {node: ch, initialize: true};
                  }
                }
              }
              if (!hiN && o.lazyUpperSnapshot && !hiV) {
                const existing = host.nodes.get(host._key(o.lazyUpperSnapshot));
                if (existing) {
                  host.stats.memoHits++;
                  o.upperChild = existing;
                  o.lazyUpperSnapshot = null;
                  host._linkParentCell(existing, node, cell);
                  return {node, cell, refreshOnly: true};
                }
                if (!host.limitReached) {
                  const ch = host._intern(o.lazyUpperSnapshot, skipTerminal);
                  if (ch) {
                    o.upperChild = ch;
                    o.lazyUpperSnapshot = null;
                    host._linkParentCell(ch, node, cell);
                    return ch.initialized ? {node, cell, refreshOnly: true} : {node: ch, initialize: true};
                  }
                }
              }
              if (!host.limitReached) return {node, i, j, splitOutcomeIndex: k};
            } else if (!o.child && o.lazySnapshot) {
              const gap = (o.lazyUpper ?? DEFAULT_UPPER) - (o.lazyLower ?? DEFAULT_LOWER);
              if (gap <= 1e-9) continue;
              const existing = host.nodes.get(host._key(o.lazySnapshot));
              if (existing) {
                host.stats.memoHits++;
                o.child = existing;
                o.lazySnapshot = null;
                host._linkParentCell(existing, node, cell);
                return {node, cell, refreshOnly: true};
              }
              if (!host.limitReached) {
                const ch = host._intern(o.lazySnapshot, skipTerminal);
                if (ch) {
                  o.child = ch;
                  o.lazySnapshot = null;
                  host._linkParentCell(ch, node, cell);
                  return ch.initialized ? {node, cell, refreshOnly: true} : {node: ch, initialize: true};
                }
              }
            }
          }
        }
      }
    }
  }
  return null;
}

