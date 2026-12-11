import type {MatrixSolution} from '../types';
import {solveZeroSumMatrix} from '../matrix-game';

/**
 * Exact zero-sum matrix solver with saddle-point short-circuit and
 * warm-started Double-Oracle active-set decomposition for large matrices.
 */
export function solveMatrixFast(
  matrix: number[][],
  prevSolution?: MatrixSolution | null,
  rowMins?: Float64Array,
  colMaxs?: Float64Array,
  rowPrior?: Float32Array | null,
  colPrior?: Float32Array | null,
): MatrixSolution {
  const m = matrix.length;
  const n = matrix[0].length;
  let bestRow = 0;
  let bestRowMin = -Infinity;
  let bestRowP = -Infinity;
  if (rowMins) {
    for (let i = 0; i < m; i++) {
      const rowMin = rowMins[i];
      if (rowMin > bestRowMin + 1e-12) {
        bestRowMin = rowMin;
        bestRow = i;
        bestRowP = rowPrior ? rowPrior[i] : 0;
      } else if (rowPrior && Math.abs(rowMin - bestRowMin) <= 1e-12 && rowPrior[i] > bestRowP + 0.03) {
        bestRow = i;
        bestRowP = rowPrior[i];
      }
    }
  } else {
    for (let i = 0; i < m; i++) {
      const row = matrix[i];
      let rowMin = row[0];
      for (let j = 1; j < n; j++) {
        if (row[j] < rowMin) rowMin = row[j];
      }
      if (rowMin > bestRowMin + 1e-12) {
        bestRowMin = rowMin;
        bestRow = i;
        bestRowP = rowPrior ? rowPrior[i] : 0;
      } else if (rowPrior && Math.abs(rowMin - bestRowMin) <= 1e-12 && rowPrior[i] > bestRowP + 0.03) {
        bestRow = i;
        bestRowP = rowPrior[i];
      }
    }
  }
  let bestCol = 0;
  let bestColMax = Infinity;
  let bestColP = Infinity;
  if (colMaxs) {
    for (let j = 0; j < n; j++) {
      const colMax = colMaxs[j];
      if (colMax < bestColMax - 1e-12) {
        bestColMax = colMax;
        bestCol = j;
        bestColP = colPrior ? colPrior[j] : 0;
      } else if (colPrior && Math.abs(colMax - bestColMax) <= 1e-12 && colPrior[j] < bestColP - 0.03) {
        bestCol = j;
        bestColP = colPrior[j];
      }
    }
  } else {
    for (let j = 0; j < n; j++) {
      let colMax = matrix[0][j];
      for (let i = 1; i < m; i++) {
        if (matrix[i][j] > colMax) colMax = matrix[i][j];
      }
      if (colMax < bestColMax - 1e-12) {
        bestColMax = colMax;
        bestCol = j;
        bestColP = colPrior ? colPrior[j] : 0;
      } else if (colPrior && Math.abs(colMax - bestColMax) <= 1e-12 && colPrior[j] < bestColP - 0.03) {
        bestCol = j;
        bestColP = colPrior[j];
      }
    }
  }
  if (bestRowMin >= bestColMax - 1e-12) {
    const p1 = new Array<number>(m).fill(0);
    const p2 = new Array<number>(n).fill(0);
    p1[bestRow] = 1;
    p2[bestCol] = 1;
    return {value: bestRowMin, p1, p2};
  }
  if (m <= 12 && n <= 12) {
    return solveZeroSumMatrix(matrix);
  }

  // Exact Double-Oracle on large matrices
  const activeRows: number[] = [bestRow];
  const activeCols: number[] = [bestCol];
  const inRows = new Uint8Array(m);
  const inCols = new Uint8Array(n);
  inRows[bestRow] = 1;
  inCols[bestCol] = 1;

  if (prevSolution && prevSolution.p1.length === m && prevSolution.p2.length === n) {
    let rAdded = 0;
    for (let i = 0; i < m && rAdded < 8; i++) {
      if (prevSolution.p1[i] > 1e-12 && !inRows[i]) {
        inRows[i] = 1;
        activeRows.push(i);
        rAdded++;
      }
    }
    let cAdded = 0;
    for (let j = 0; j < n && cAdded < 8; j++) {
      if (prevSolution.p2[j] > 1e-12 && !inCols[j]) {
        inCols[j] = 1;
        activeCols.push(j);
        cAdded++;
      }
    }
  }

  const maxIter = Math.min(m + n, 64);
  for (let iter = 0; iter < maxIter; iter++) {
    const rm = activeRows.length;
    const cn = activeCols.length;
    const sub: number[][] = new Array(rm);
    for (let r = 0; r < rm; r++) {
      const srcRow = matrix[activeRows[r]];
      const dstRow = new Array<number>(cn);
      for (let c = 0; c < cn; c++) dstRow[c] = srcRow[activeCols[c]];
      sub[r] = dstRow;
    }
    const sol = solveZeroSumMatrix(sub);

    // Collect non-zero support indices for fast O(|supp| * M) best-response checks
    const supR: number[] = [];
    const supRw: number[] = [];
    for (let r = 0; r < rm; r++) {
      if (sol.p1[r] > 1e-15) {
        supR.push(activeRows[r]);
        supRw.push(sol.p1[r]);
      }
    }
    const supC: number[] = [];
    const supCw: number[] = [];
    for (let c = 0; c < cn; c++) {
      if (sol.p2[c] > 1e-15) {
        supC.push(activeCols[c]);
        supCw.push(sol.p2[c]);
      }
    }

    // P1 best response over all m rows against sol.p2
    let brRow = -1;
    let brRowVal = -Infinity;
    let brRowP = -Infinity;
    for (let i = 0; i < m; i++) {
      const row = matrix[i];
      let ev = 0;
      for (let k = 0; k < supC.length; k++) ev += row[supC[k]] * supCw[k];
      if (ev > brRowVal + 1e-12) {
        brRowVal = ev;
        brRow = i;
        brRowP = rowPrior ? rowPrior[i] : 0;
      } else if (rowPrior && Math.abs(ev - brRowVal) <= 1e-12 && rowPrior[i] > brRowP + 0.03) {
        brRow = i;
        brRowP = rowPrior[i];
      }
    }

    // P2 best response over all n columns against sol.p1
    let brCol = -1;
    let brColVal = Infinity;
    let brColP = Infinity;
    for (let j = 0; j < n; j++) {
      let ev = 0;
      for (let k = 0; k < supR.length; k++) ev += supRw[k] * matrix[supR[k]][j];
      if (ev < brColVal - 1e-12) {
        brColVal = ev;
        brCol = j;
        brColP = colPrior ? colPrior[j] : 0;
      } else if (colPrior && Math.abs(ev - brColVal) <= 1e-12 && colPrior[j] < brColP - 0.03) {
        brCol = j;
        brColP = colPrior[j];
      }
    }

    if (brRowVal <= sol.value + 1e-11 && brColVal >= sol.value - 1e-11) {
      const p1 = new Array<number>(m).fill(0);
      const p2 = new Array<number>(n).fill(0);
      for (let r = 0; r < rm; r++) p1[activeRows[r]] = sol.p1[r];
      for (let c = 0; c < cn; c++) p2[activeCols[c]] = sol.p2[c];
      return {value: sol.value, p1, p2};
    }

    let added = false;
    if (brRow >= 0 && !inRows[brRow]) {
      inRows[brRow] = 1;
      activeRows.push(brRow);
      added = true;
    }
    if (brCol >= 0 && !inCols[brCol]) {
      inCols[brCol] = 1;
      activeCols.push(brCol);
      added = true;
    }
    if (!added) break;
  }

  return solveZeroSumMatrix(matrix);
}
