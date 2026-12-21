// Diagnose an already computed pair of deterministic witnesses. This does
// not generate a strategy or change the solver's timing or certificate.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
import {parseArgs} from 'node:util';
import {difference} from '../../dist/src/analysis/certificate-math.js';
import {encodeSideAction, legalActionsNative, stepBattleNative} from '../../dist/src/native/index.js';
import {reprice} from '../vgc-sided-verify.mjs';

const scale = 2 ** 32;

// Inputs are checked by reprice. Each weight is Q32. Round prices up here
// so their *uncovered* part rounds down, including for a pure strategy.
export function rankCells({sides, witnesses}, limit) {
  assert(Number.isSafeInteger(limit) && limit > 0, 'Expected a positive integer --top');
  const support = sides.map(({rows, scores}, k) => rows.flatMap((id, index) => {
    const weight = witnesses[k].weightUnits[index];
    return weight ? [{id, weight: BigInt(weight), row: scores[index]}] : [];
  }));
  const pairs = [];
  let total = 0n;
  for (const a of support[0]) {
    for (const b of support[1]) {
      const lower = a.row[b.id];
      const gap = scale - Math.ceil(lower * scale) - Math.ceil(b.row[a.id] * scale);
      if (gap <= 0) continue;
      const probability = a.weight * b.weight;
      const mass = probability * BigInt(gap);
      pairs.push({cell: [a.id, b.id], probability, lower, upper: difference(1, b.row[a.id], true), mass});
      total += mass;
    }
  }
  pairs.sort((a, b) => a.mass !== b.mass ? (a.mass > b.mass ? -1 : 1)
    : a.cell[0] - b.cell[0] || a.cell[1] - b.cell[1]);
  // The denominator of mass is 2^96. Keep 52 fractional bits when
  // displaying a lower bound. Ranking and summation use all 96 bits.
  const down = n => Number(n >> 44n) / 2 ** 52;
  return {
    weightedGap: down(total),
    cells: pairs.slice(0, limit).map(({probability, mass, ...item}) => ({
      ...item, probability: Number(probability) / scale ** 2, contribution: down(mass),
    })),
  };
}

export function inspectGaps(report, dir, limit) {
  const checked = reprice(report, dir);
  const {width} = checked.exactRoot ?? checked;
  const result = rankCells(report, limit);
  assert(result.weightedGap <= width);
  const ctx = Buffer.from(report.input.context), state = Buffer.from(report.input.state);
  const actions = [0, 1].map(k => legalActionsNative(ctx, state, k));
  for (const item of result.cells) {
    const pair = item.cell.map((id, side) => encodeSideAction(actions[side][id]));
    const {outcomes, remainingMass} = stepBattleNative(ctx, state, ...pair);
    assert.equal(remainingMass, 0);
    item.outcomes = outcomes.length;
    item.nonterminal = outcomes.filter(o => o.terminal === null).length;
  }
  return {deterministicWidth: width, ...result};
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const {positionals: [dir, ...files], values} = parseArgs({
    options: {top: {type: 'string', default: '5'}}, allowPositionals: true,
  });
  if (!files.length) throw new Error('Usage: gaps.mjs DIR REPORT... [--top N]');
  for (const file of files) {
    const report = JSON.parse(readFileSync(file, 'utf8'));
    console.log(JSON.stringify({file, ...inspectGaps(report, dir, Number(values.top))}));
  }
}
