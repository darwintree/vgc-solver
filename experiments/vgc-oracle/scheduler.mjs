import {difference, verifyWeights} from '../../dist/src/analysis/certificate-math.js';

export const defaultTargets = [0, -0.2, -0.4, -0.6, -0.8, -0.96];

function ranked(indices, score) {
  return indices.map(index => ({index, score: score(index)}))
    .sort((a, b) => b.score - a.score).map(entry => entry.index);
}

export class Scheduler {
  constructor(ledger, options) {
    this.game = ledger;
    this.options = options;
    this.targets = options.targets ?? defaultTargets;
    this.targetIndex = 0;
    this.support = ledger.cols.filter(j => ledger.y[j] > 0);
    this.attempts = ledger.L.map(row => row.map(() => 0));
    this.cost = ledger.cols.map(() => 0);
    this.gain = ledger.cols.map(() => 0);
    this.visits = ledger.cols.map(() => 0);
    this.searchMs = this.lowerMs = this.cursor = this.turn = 0;
    this.discovery = this.probes();
  }

  get target() { return this.targets[this.targetIndex]; }

  observe(task, {reductions}, elapsedMs) {
    this.searchMs += elapsedMs;
    if (task.stage === 'lower') this.lowerMs += elapsedMs;
    const {row, col, kind} = task.focus;
    if (kind === 'pair') this.attempts[row][col]++;
    // Charge incidental gains their fraction of a shared probe's cost.
    const total = reductions.reduce((a, b) => a + b, 0);
    for (const j of this.game.cols) {
      this.gain[j] += reductions[j];
      const share = total ? reductions[j] / total : 0;
      this.cost[j] += elapsedMs * (col === undefined ? share : (share + Number(j === col)) / 2);
    }
  }

  pair(row, col, stage, threshold = null) {
    const multiplier = [1, 2, 5, 10, 20][Math.min(4, this.attempts[row][col])];
    return {focus: {kind: 'pair', row, col}, ms: this.options.sliceMs * multiplier, stage, threshold};
  }

  // Both controls traverse the same column-major queue. Only retention differs.
  nextControl() {
    const {rows, cols, L, U} = this.game;
    const count = rows.length * cols.length;
    for (let k = 0; k < count; k++) {
      const index = this.cursor++ % count;
      const i = index % rows.length, j = Math.floor(index / rows.length);
      if (L[i][j] < U[i][j]) return this.pair(i, j, 'column');
    }
    return null;
  }

  topRows() {
    const {rows, L, U, x} = this.game;
    return ranked(rows, i => x[i] + Math.min(...L[i]) + Math.min(...U[i]) +
      L[i].reduce((a, b) => a + b, 0) / L[i].length);
  }

  // Rank marginal coverage against the *same* incumbent mixture. A counter
  // must also be able to challenge x, the restricted lower game's escape.
  rankColumns(columns, rows, x) {
    const {L, U, cols} = this.game;
    const candidates = cols.filter(j => !columns.includes(j));
    const rates = this.gain.map((gain, j) => gain / (1 + this.cost[j]));
    const fastest = Math.max(...rates, 1e-12);
    return ranked(candidates, j => {
      let coverage = 0, complement = 0, againstX = 0, floor = 0;
      for (const {i, qU, deficit} of rows) {
        coverage += Math.min(deficit, Math.max(0, qU - U[i][j]));
        const best = columns.reduce((v, k) => Math.min(v, U[i][k]), 1);
        complement += Math.max(0, best - U[i][j]);
        if (x) {
          againstX += x[i] * U[i][j];
          floor += x[i] * L[i][j];
        }
      }
      const counter = x ? -againstX - (floor > this.target ? 5 : 0) : 0;
      return rates[j] / fastest + (coverage + complement) / rows.length +
        counter - 0.25 * this.visits[j] - this.cost[j] / (this.searchMs + 1);
    });
  }

  *probes() {
    const {supportRows, supportCols} = this.options;
    const {game} = this;
    yield {kind: 'root'};
    let remaining = Math.min(3, supportRows);
    let rows = game.weightedRows(game.y, this.target);
    for (const row of this.topRows()) {
      if (!game.U[row].some((v, j) => v > game.L[row][j])) continue;
      if (!rows[row].deficit) continue;
      yield {kind: 'row', row};
      rows = game.weightedRows(game.y, this.target);
      if (--remaining === 0) break;
    }
    remaining = 2 * supportCols;
    for (const col of this.rankColumns([], rows)) {
      if (!game.L.some((r, i) => r[col] < game.U[i][col])) continue;
      yield {kind: 'col', col};
      if (--remaining === 0) break;
    }
  }

  probe() {
    const {sliceMs} = this.options;
    const {value: focus} = this.discovery.next();
    if (!focus) return null;
    return {focus, stage: 'discovery', ms: focus.kind === 'root' ? sliceMs : Math.ceil(sliceMs / 4)};
  }

  diagnose(columns) {
    const {game} = this;
    if (!columns) {
      this.includeIncumbent();
      columns = this.support;
    }
    if (!columns.length) columns = game.cols.filter(j => game.y[j] > 0);
    const result = game.restricted(columns, this.target);
    game.verify({y: result.y});
    return {...result, columns: [...columns], rows: game.weightedRows(result.y, this.target)};
  }

  includeIncumbent() {
    for (const j of this.game.cols) {
      if (this.game.y[j] > 0 && !this.support.includes(j)) this.support.push(j);
    }
  }

  // supportCols controls the initial growth rate. Keep every discovered counter.
  expand(diagnostic) {
    const x = diagnostic?.status === 'infeasible' ? diagnostic.x : null;
    const rows = diagnostic?.rows ?? this.game.rows.map(i => ({i, qU: 1, deficit: 1 - this.target}));
    const [col] = this.rankColumns(this.support, rows, x);
    if (col === undefined) return false;
    this.support.push(col);
    this.visits[col]++;
    return true;
  }

  nextLower() {
    const {game} = this;
    const rows = this.topRows().slice(0, this.options.supportRows);
    const {x, floors} = game.lowerSupport(rows);
    game.verify({x});
    let best = null;
    for (const j of game.cols) {
      for (const i of rows) {
        const width = game.U[i][j] - game.L[i][j];
        if (!width) continue;
        const score = (1 + x[i]) * (2 - floors[j]) * width / (1 + this.attempts[i][j]);
        if (!best || score > best.score) best = {i, j, score};
      }
    }
    return best && this.pair(best.i, best.j, 'lower');
  }

  // Even when the support is viable, the U-optimal mixture can be
  // refuted by one row of L. Try the lower game's mixture before probing.
  viableCandidate(diagnostic) {
    const viable = rows => rows.every(row => row.qL <= this.target);
    if (diagnostic.status === 'infeasible') return null;
    if (viable(diagnostic.rows)) return diagnostic;
    const y = diagnostic.probeY;
    const rows = this.game.weightedRows(y, this.target);
    if (!viable(rows)) return null;
    this.game.verify({y});
    return {y, rows};
  }

  nextUpper(diagnostic) {
    const {L, U} = this.game;
    const candidate = this.viableCandidate(diagnostic);
    if (!candidate) return null;
    const {rows, y} = candidate;
    let best = null;
    for (const {i, deficit, thresholds} of rows) {
      if (!deficit) continue;
      for (const j of this.support) {
        const impact = y[j] * (U[i][j] - L[i][j]);
        if (!impact) continue;
        const attainable = thresholds[j] !== null && thresholds[j] >= L[i][j];
        const score = (attainable ? 2 : 1) * Math.min(impact, deficit) / (1 + this.attempts[i][j]) ** 2;
        if (!best || score > best.score) best = {i, j, score, threshold: attainable ? thresholds[j] : null};
      }
    }
    return best && {...this.pair(best.i, best.j, 'upper', best.threshold), y, target: this.target};
  }

  next() {
    const {game, options} = this;
    if (options.mode === 'baseline') return {focus: {kind: 'root'}, stage: 'baseline', ms: options.sliceMs};
    if (options.mode !== 'adaptive') return this.nextControl();
    const probe = this.probe();
    if (probe) return probe;
    if (options.side === 'both' && this.lowerMs < this.searchMs * options.lowerShare) {
      const lower = this.nextLower();
      if (lower) return lower;
    }
    // Re-solve after each support change.
    for (let scan = 0; scan <= game.cols.length; scan++) {
      const d = this.diagnose();
      if (game.certifiedUpper <= this.target) {
        if (this.targetIndex + 1 === this.targets.length) {
          return options.side === 'both' ? this.nextLower() : null;
        }
        this.targetIndex++;
        scan--;
        continue;
      }

      const escape = d.status === 'infeasible';
      const grow = this.support.length < options.supportCols;
      const task = this.nextUpper(d);
      const explore = escape || !task || ++this.turn % (grow ? 2 : 8) === 0;
      if (explore && this.expand(d)) {
        const col = this.support.at(-1);
        const expanded = this.diagnose();
        if (expanded.status === 'achieved') continue;
        const after = this.viableCandidate(expanded);
        if (!after) continue;
        // Ties in U can give an untested column zero LP weight. Explicitly
        // probe it on the old escape mixture or the largest remaining deficits.
        const open = after.rows.filter(({i, deficit}) => deficit && game.L[i][col] < game.U[i][col]);
        const [row] = ranked(open.map(r => r.i), i =>
          ((escape ? d.x[i] : 0) + after.rows[i].deficit) / (1 + this.attempts[i][col]) ** 2);
        if (row !== undefined) {
          const threshold = after.rows[row].thresholds[col];
          const goal = threshold !== null && threshold >= game.L[row][col] ? threshold : null;
          return {...this.pair(row, col, 'counter', goal),
            y: after.y, target: this.target};
        }
        continue;
      }
      if (task) return task;
      break;
    }
    return options.side === 'both' ? this.nextLower() : null;
  }
}

// The same residual calculation applies to a row, a column or a chance
// partition. These are scheduling hints. Only the full scan certifies a goal.
export function residualTargets(side, target, endpoint, terms) {
  const sign = side === 'upper' ? 1 : -1;
  const deficit = sign * (endpoint - target);
  if (deficit <= 0) return [];
  const open = terms.filter(t => t.weight > 0 && t.lower < t.upper).map(t => ({
    ...t, capacity: t.weight * (t.upper - t.lower),
  })).sort((a, b) => b.capacity - a.capacity);
  const total = open.reduce((sum, t) => sum + t.capacity, 0);
  return open.map(t => {
    const start = sign === 1 ? t.upper : t.lower;
    // start - (endpoint - target)/weight = (target - others)/weight.
    // If this child cannot cover the deficit, share it by available capacity.
    const change = deficit <= t.capacity ? deficit / t.weight :
      (t.upper - t.lower) * Math.min(1, deficit / total);
    let threshold = Math.max(t.lower, Math.min(t.upper, start - sign * change));
    // Cancellation in the mixture can make the deficit smaller than one
    // ulp of this cell. Round one binary64 unit toward the open endpoint.
    if (threshold === start) threshold = difference(start, sign * Number.MIN_VALUE, sign < 0);
    return {...t, threshold, deficit};
  });
}

// A restricted candidate may direct work, but every opponent reply is scanned.
// The full-matrix solve after each update can also introduce new support.
export function campaignTasks(game, side, target, attempts, seeds = [], eligible = () => true) {
  const upper = side === 'upper';
  const own = upper ? game.cols : game.rows, replies = upper ? game.rows : game.cols;
  const witness = upper ? game.y : game.x;
  const seen = (i, j) => attempts[i + ',' + j] ?? 0;
  const visits = Object.values(attempts).reduce((a, b) => a + b, 0);
  const pair = (k, r) => upper ? [r, k] : [k, r];
  function tasks(weights) {
    const mix = verifyWeights(weights, own.length);
    const mass = weights.reduce((a, b) => a + b, 0);
    const candidates = [];
    for (const reply of replies) {
      const terms = own.map(k => {
        const [row, col] = pair(k, reply);
        return {row, col, weight: weights[k] / mass, lower: game.L[row][col], upper: game.U[row][col]};
      });
      const optimistic = mix.expectation(terms.map(t => upper ? t.lower : t.upper), !upper);
      // One blocking reply can refute this candidate, never the entire game.
      if (upper ? optimistic > target : optimistic < target) return [];
      const endpoint = mix.expectation(terms.map(t => upper ? t.upper : t.lower), upper);
      for (const t of residualTargets(side, target, endpoint, terms)) {
        if (!eligible(t)) continue;
        const score = Math.min(t.capacity, t.deficit) / (1 + seen(t.row, t.col));
        candidates.push({...t, score});
      }
    }
    return candidates.sort((a, b) => b.score - a.score);
  }
  const active = tasks(witness);
  const useIncumbent = upper || (game.certifiedLower > -1 && (visits > 0 || !seeds.length));
  if (active.length && (upper || visits % 4 !== 3) && useIncumbent) return active;

  const binding = upper ? ranked(own, j => -Math.max(...game.U.map(row => row[j]))) :
    ranked(own, i => game.U[i].reduce((sum, u, j) => sum + u * game.y[j], 0));
  const order = [...new Set([...seeds, ...binding])];
  const support = new Set(own.filter(k => witness[k] > 0));
  for (const k of order.slice(0, Math.max(1, seeds.length) + Math.floor(visits / 4))) support.add(k);
  // Probe new actions even if degeneracy gives them zero LP weight.
  const probes = [...support].sort((a, b) => order.indexOf(a) - order.indexOf(b));
  const first = Math.floor(visits / 4) % probes.length;
  for (const k of [...probes.slice(first), ...probes.slice(0, first), ...order.filter(i => !support.has(i))]) {
    const result = tasks(own.map(i => Number(i === k)));
    if (result.length) return result;
  }
  // Every pure candidate can be refuted while a mixed witness remains viable.
  if (active.length) return active;
  return tasks(game.optimisticWitness(side));
}

// Each partition has its own clock. A parent probe does not spend a turn.
export function chooseChild(candidates, records, turn, priority) {
  let oldest, fresh, best, bestScore = -1;
  const mass = candidate => priority?.get(candidate.key) ?? candidate.weight;
  for (const child of candidates) {
    const record = records.get(child.key);
    if (!oldest || record.lastSelectedEpoch < records.get(oldest.key).lastSelectedEpoch) oldest = child;
    if (!record.bootstrapped && (!fresh || mass(child) > mass(fresh))) fresh = child;
    const score = (priority?.has(child.key) ? mass(child) * (child.upper - child.lower) :
      Math.min(child.capacity, child.deficit)) /
      (Math.sqrt(1 + record.completedEpochs) * (1 + record.consecutiveIneffective));
    if (score > bestScore) {
      best = child;
      bestScore = score;
    }
  }
  if (turn % 4 === 0) return oldest;
  // Alternate discovery with service of the highest-impact lower child.
  if (priority?.size && turn % 2 === 0) return best;
  return fresh ?? best;
}

// Both factors come from the upper LP. A degenerate solution can assign
// zero weight to an equally useful reply, so keep the full base priority.
export function rankUpperRoot(game, tasks, unexploredMass) {
  const {p1, p2} = game.solve(game.U);
  return tasks.map(task => {
    const sensitivity = Math.min(1, 4 * p1[task.row] * p2[task.col]);
    // Previously serviced siblings may account for all historical visits.
    const fresh = Math.min(task.capacity, task.deficit) * Math.min(1, unexploredMass(task));
    return {...task, score: (task.score + fresh) * (1 + sensitivity)};
  }).sort((a, b) => b.score - a.score);
}

// A zero-weight column can improve the incumbent only if it can help
// against the rows currently attaining the upper ceiling.
export function challengerTask(game, target, attempts, columns = game.cols, eligible = () => true) {
  const mix = verifyWeights(game.y, game.cols.length);
  const ceilings = game.U.map(row => mix.expectation(row, true));
  const ceiling = Math.max(...ceilings);
  const binding = game.rows.filter(i => ceilings[i] >= ceiling - 1e-12);
  let best;
  for (const col of columns) {
    if (game.y[col] > 0) continue;
    let potential = 0, candidate;
    for (const row of binding) {
      const l = game.L[row][col], u = game.U[row][col];
      // Reward demonstrated reductions as well as remaining headroom.
      potential += ceiling - l + ceiling - u;
      if (l >= ceiling || l === u || !eligible({row, col})) continue;
      const score = (Math.min(ceiling, u) - l) / (1 + (attempts[row + ',' + col] ?? 0));
      const threshold = Math.max(l, Math.min(target, (l + u) / 2));
      if (!candidate || score > candidate.score) candidate = {row, col, threshold, score, weight: game.y[col]};
    }
    if (!candidate) continue;
    candidate.score *= 1 + potential / (4 * binding.length);
    if (!best || candidate.score > best.score) best = candidate;
  }
  return best;
}

export function uncoveredColumns(game, rows) {
  return game.cols.filter(j => rows.every(i => game.L[i][j] <= -1 + 1e-12));
}

// While any column still pins every supported mixture to -1, a better
// bound in another column cannot lift the floor. Return only sweep tasks.
export function lowerTasks(game, target, attempts, rows = game.rows, policy = {}) {
  const {eligible = () => true, lowerDiversification = true} = policy;
  const uncovered = uncoveredColumns(game, rows);
  const tasks = [];
  const seen = (i, j) => attempts[i + ',' + j] ?? 0;
  if (uncovered.length) {
    // Coverage counts even tiny certified gains over -1. Give a nearly
    // complete row room for repeated probes before exploring fresh rows.
    const goal = Math.min(-0.98, target);
    const strength = new Map();
    for (const row of rows) {
      const L = game.L[row];
      const covered = L.filter(l => l > -1 + 1e-12).length;
      const meanGain = L.reduce((sum, l) => sum + (l + 1), 0) / L.length;
      const floorGain = Math.min(...L) + 1;
      const headroom = Math.max(0, Math.min(...game.U[row]) - goal);
      strength.set(row, (1 + covered) ** 2 * (1 + meanGain + floorGain + headroom / 2));
    }
    for (const col of uncovered) {
      const bestUpper = Math.max(...rows.map(i => game.U[i][col]));
      if (bestUpper <= -1 + 1e-12) continue;
      const threshold = Math.min(goal, bestUpper);
      for (const row of rows) {
        const u = game.U[row][col];
        if (u < threshold || u <= game.L[row][col]) continue;
        const score = strength.get(row) * (1 + u - threshold) / (1 + seen(row, col));
        tasks.push({row, col, threshold, score, sweep: true});
      }
    }
    return tasks.filter(eligible).sort((a, b) => b.score - a.score);
  }

  const {x, floors} = game.lowerSupport(rows);
  const floor = Math.min(...floors);
  for (const col of game.cols) {
    if (floors[col] > floor + 1e-12) continue;
    const terms = rows.map(row => ({row, col, weight: x[row], lower: game.L[row][col], upper: game.U[row][col]}));
    for (const t of residualTargets('lower', target, floors[col], terms)) {
      tasks.push({...t, score: Math.min(t.capacity, t.deficit) / (1 + seen(t.row, col))});
    }
  }
  const turn = policy.turn ?? Object.values(attempts).reduce((a, b) => a + b, 1);
  const available = tasks.filter(eligible).sort((a, b) => b.score - a.score);
  const jammed = available.length === 1 && seen(available[0].row, available[0].col) >= 4;
  // A closed binding support can still have a viable mixed witness. Give
  // it the regular turns even when trial mixtures always find a new pair.
  const fallback = () => campaignTasks(game, 'lower', target, attempts, rows, eligible);
  let mixed;
  if (!available.length && turn % 4 !== 0) {
    mixed = fallback();
    if (mixed.length) return mixed;
  }
  if (lowerDiversification && (!available.length || turn % 4 === 0 || (jammed && !policy.lastAlternative))) {
    const start = performance.now();
    const alternatives = lowerAlternatives(game, rows, x, floors, floor, target, seen, policy.complexity);
    policy.onRanking?.(performance.now() - start);
    const incumbent = new Set(tasks.map(t => t.row + ',' + t.col));
    const newPairs = alternatives.filter(t => !incumbent.has(t.row + ',' + t.col) && eligible(t));
    if (newPairs.length) return newPairs;
  }
  return available.length ? available : mixed ?? fallback();
}

// Try shifting a quarter of the incumbent distribution to another row.
// The trial mixture is only a work estimate. A strong binding reply can
// expose a different weak column, which also needs lower evidence.
function lowerAlternatives(game, rows, x, floors, floor, target, seen, complexity = () => 1) {
  const tasks = [];
  const binding = game.cols.filter(j => floors[j] <= floor + 0.02);
  for (const row of rows) {
    if (x[row] >= 1) continue;
    const L = game.L[row], U = game.U[row];
    const potential = Math.max(...binding.map(j => U[j] - floors[j]));
    if (potential <= 0) continue;
    const blend = game.cols.map(j => 0.75 * floors[j] + 0.25 * L[j]);
    const minimum = Math.min(...blend);
    const missing = blend.reduce((sum, value) => sum + Math.max(0, floor - value), 0);
    const attainable = Math.min(...game.cols.map(j => 0.75 * floors[j] + 0.25 * U[j]));
    const viability = (1 + Math.max(0, attainable - floor)) /
      (1 + missing + 4 * Math.max(0, floor - attainable));
    const weight = 0.75 * x[row] + 0.25;
    for (const col of game.cols) {
      if (floors[col] > floor + 0.02 && blend[col] > minimum + 0.02) continue;
      const headroom = U[col] - Math.max(L[col], (floor - 0.75 * floors[col]) / 0.25);
      if (headroom <= 0) continue;
      const [term] = residualTargets('lower', target, blend[col],
        [{row, col, lower: L[col], upper: U[col], weight}]);
      if (!term) continue;
      // Many near-ties can otherwise consume the opening allowance
      // before any alternative addresses the actual minimum.
      const urgency = floors[col] <= floor + 1e-12 ? 4 : 1;
      const score = urgency * potential * headroom * viability * (1 - x[row]) /
        ((1 + seen(row, col)) * Math.sqrt(complexity(row, col)));
      tasks.push({...term, score, alternative: true});
    }
  }
  return tasks.sort((a, b) => b.score - a.score);
}

// Estimate reuse only across replies holding down the lower witness. Count
// at most the strongest route per column, even if several rows transpose.
// This score never replaces a path's probability in a residual or backup.
export function lowerPriorities(game, rows, cells, states) {
  const mix = verifyWeights(game.x, game.rows.length);
  const floors = game.cols.map(j => mix.expectation(game.L.map(row => row[j]), false));
  const floor = Math.min(...floors);
  const binding = new Set(game.cols.filter(j => floors[j] <= floor + 1e-12));
  const candidates = new Set(game.rows.filter(i => game.x[i] > 0));
  const high = i => game.L[i].reduce((a, b) => a + b, 0);
  const optimistic = i => Math.min(...game.U[i]);
  // Include both robust pure rows and complementary coverage of weak replies.
  for (const score of [optimistic, high, i => Math.max(...Array.from(binding, j => game.U[i][j]))]) {
    for (const row of ranked(rows, score).slice(0, 3)) candidates.add(row);
  }
  const routes = new Map();
  for (const edge of cells?.values() ?? []) {
    const {row, col} = edge;
    if (!binding.has(col) || !candidates.has(row) || game.L[row][col] >= game.U[row][col]) continue;
    for (const [key, weight] of edge.weights()) {
      const child = states.get(key);
      if (child.certifiedLower >= child.certifiedUpper) continue;
      if (!routes.has(key)) routes.set(key, new Map());
      const columns = routes.get(key);
      columns.set(col, Math.max(columns.get(col) ?? 0, weight));
    }
  }
  const priority = new Map();
  for (const [key, columns] of routes) {
    const [a, b] = states.get(key).alive ?? [];
    const easy = b <= 2 && a >= b ? 1.5 : 1;
    const mass = [...columns.values()].reduce((sum, p) => sum + p, 0);
    priority.set(key, mass * easy * ([...columns.values()].includes(1) ? 1.25 : 1));
  }
  return {binding, candidates, priority};
}

export function rankLowerTasks(tasks, cells, attempts, hints) {
  const {candidates, binding, priority} = hints;
  const visits = new Map();
  for (const [id, count] of Object.entries(attempts)) {
    const col = Number(id.split(',')[1]);
    visits.set(col, (visits.get(col) ?? 0) + count);
  }
  return tasks.map(task => {
    const id = task.row + ',' + task.col;
    const edge = cells?.get(id);
    let reuse = 0;
    for (const key of edge?.childKeys ?? []) reuse = Math.max(reuse, priority.get(key) ?? 0);
    // First sweep once across the columns, then let probed candidate cells
    // open before a large tied matrix consumes a full Cartesian sweep.
    const coverage = task.sweep ? 1 / (1 + (visits.get(task.col) ?? 0)) : 1;
    const ready = task.sweep && attempts[id] && !edge ? 2 : 1;
    const potential = candidates.has(task.row) && binding.has(task.col) ? 2 : 1;
    return {...task, score: task.score * potential * ready * coverage * (1 + reuse)};
  }).sort((a, b) => b.score - a.score);
}
