import {difference, TransitionWeights, verifyWeights} from './analysis/certificate-math';
import type {Action, MatrixSolution, Snapshot, StateKey, StrategyEntry} from './types';
import {
  enumerateTurn,
  legalActions,
  restoreBattle,
  snapshotBattle,
  stateKey,
  terminalUtility,
} from './showdown-adapter';
import {createMemoStateKey, privateSnapshotKey} from './native-memo-key';
import {createPPTransitionCache, auditPPBattle} from './pp-transition-cache';
import {createTurnCursor} from './progressive-transition';
import {createEventPlan} from './event-plan';
import {auditNativeRules} from './native-rules';
import {solveBattleNative, trySolveBattleNative} from './native/solve-battle';
import {createTerminalEnvelope} from './terminal-envelope';
import {canRunInEngine, createEngineBoundedAdapter} from './engine';
import {
  DEFAULT_LOWER,
  DEFAULT_UPPER,
  EPSILON,
  PROBABILITY_SUM_TOLERANCE,
  TW_P1_BIT,
  TW_P2_BIT,
  createStats,
  type BoundedAdapter,
  type BoundedCell,
  type BoundedOptions,
  type BoundedOutcome,
  type BoundedResult,
  type BoundedTransitionCursor,
  type JointMonoPpSignature,
  type MonotoneBoxOutcome,
  type MonotoneSignature,
  type NodeOrderingPrior,
  type PpSignature,
  type ProtectContractionInfo,
  type SearchNode,
} from './bounded/types';
import {solveMatrixFast} from './bounded/matrix-fast';
import {DominanceIndex} from './bounded/dominance';
import {tryProtectContraction} from './bounded/protect-contraction';
import {
  ensureAxisStats,
  findAnyFrontier,
  selectFrontier,
  selectionPolicyForRoot,
} from './bounded/frontier-selector';

export type {
  BoundedAdapter,
  BoundedOptions,
  BoundedResult,
  BoundedTransitionCursor,
  JointMonoPpSignature,
  MonotoneBoxOutcome,
  MonotoneSignature,
  NodeOrderingPrior,
  PpSignature,
  ProtectContractionInfo,
  SearchNode,
};

const nativeAdapter = Object.freeze({
  createTurnCursor,
  enumerateTurn,
  legalActions,
  restoreBattle,
  snapshotBattle,
  stateKey,
  terminalUtility,
});

function actionName(action) {
  if (typeof action === 'string') return action;
  return action?.name ?? action?.id ?? action?.command ?? String(action);
}

function finiteUtility(value) {
  if (value === null || value === undefined) return null;
  if (!Number.isFinite(value) || value < DEFAULT_LOWER || value > DEFAULT_UPPER) {
    throw new Error(`Invalid terminal utility: ${value}`);
  }
  return value;
}

/**
 * Anytime interval solver for finite or stochastic zero-sum games.
 *
 * A node is initialized once, then its action-pair cells are generated on
 * demand. Every generated cell interns only its immediate outcomes;
 * continuing outcomes are never recursively expanded as part of that
 * operation. Continuing cycles simply retain their current interval until
 * another path can improve it.
 */
class BoundedSearch {
  declare options: Required<Omit<BoundedOptions, 'adapter' | 'maxStates'>>;
  declare explicitAdapter: BoundedAdapter | null;
  declare adapter: BoundedAdapter;
  declare nodes: Map<string, SearchNode>;
  declare snapshotKeyCache: WeakMap<object, string>;
  declare dominance: DominanceIndex;
  declare deferredDirty: SearchNode[];
  declare monoCornerTurn: number;
  declare stats: ReturnType<typeof createStats>;
  declare limitReached: boolean;
  declare stopReason: string | null;
  declare deadline: number;
  declare _prepareStart: number;
  declare memoStateKey: StateKey;
  declare ppCache: ReturnType<typeof createPPTransitionCache> | null;
  declare ppAudit: symbol | null;
  declare eventPlan: ReturnType<typeof createEventPlan>;
  declare proofTurn: number;
  declare autoJoint: boolean;
  declare rootNode: SearchNode | null;
  declare rootIsLargeMatrix: boolean;
  declare terminalEnvelope: ReturnType<typeof createTerminalEnvelope>;

  constructor(options: BoundedOptions = {}) {
    this.options = {
      tolerance: options.tolerance ?? 0.02,
      maxSearchMs: options.maxSearchMs ?? Infinity,
      maxNodes: options.maxNodes ?? options.maxStates ?? 100000,
      maxSimulatorRunsPerTransition: options.maxSimulatorRunsPerTransition ?? 100000,
      warmStartRoot: options.warmStartRoot ?? true,
      lazyCells: options.lazyCells ?? true,
      enablePrior: options.enablePrior ?? true,
      selectionPolicy: options.selectionPolicy ?? 'auto',
      engine: options.engine ?? 'auto',
      threads: options.threads ?? 1,
    };
    if (!['auto', 'security', 'joint'].includes(this.options.selectionPolicy)) {
      throw new RangeError('selectionPolicy must be auto, security, or joint');
    }
    if (!['auto', 'compact', 'showdown', 'native'].includes(this.options.engine)) {
      throw new RangeError('engine must be auto, compact, showdown, or native');
    }
    if (!Number.isInteger(this.options.threads) || this.options.threads < 1) {
      throw new RangeError('threads must be a positive integer');
    }
    if (!(this.options.tolerance >= 0) || !Number.isFinite(this.options.tolerance)) {
      throw new RangeError('tolerance must be a finite non-negative number');
    }
    if (!(this.options.maxSearchMs >= 0) || Number.isNaN(this.options.maxSearchMs)) {
      throw new RangeError('maxSearchMs must be non-negative or Infinity');
    }
    if (!Number.isInteger(this.options.maxNodes) || this.options.maxNodes < 1) {
      throw new RangeError('maxNodes must be a positive integer');
    }
    this.explicitAdapter = options.adapter || null;
    this.adapter = this.explicitAdapter || nativeAdapter;
    this._reset();
  }

  get isNativeAdapter(): boolean {
    return this.adapter === nativeAdapter;
  }

  _reset() {
    this.nodes = new Map();
    this.snapshotKeyCache = new WeakMap();
    if (!this.dominance) this.dominance = new DominanceIndex();
    else this.dominance.reset();
    this.deferredDirty = [];
    this.monoCornerTurn = 0;
    this.stats = createStats();
    this.limitReached = false;
    this.stopReason = null;
    this.deadline = Infinity;
    this._prepareStart = 0;
    this.adapter = this.explicitAdapter || nativeAdapter;
    this.memoStateKey = this.adapter.stateKey || stateKey;
    this.ppCache = null;
    this.ppAudit = null;
    this.eventPlan = null;
    this.proofTurn = 0;
    this.autoJoint = false;
    this.rootNode = null;
    this.rootIsLargeMatrix = false;
    this.terminalEnvelope = null;
  }

  /** Solve a battle, returning a certified interval around the value. */
  protected solveSync(battle): BoundedResult {
    this._reset();
    this._prepareStart = performance.now();

    let engineLabel: 'compact' | 'showdown' | 'custom' = 'custom';
    let nativeAudit: boolean | undefined;

    if (this.explicitAdapter) {
      this.adapter = this.explicitAdapter;
      engineLabel = 'custom';
    } else if (this.options.engine === 'showdown') {
      this.adapter = nativeAdapter;
      engineLabel = 'showdown';
    } else {
      const isChampionsMod = battle?.dex?.currentMod === 'champions' || battle?.dex?.currentMod === 'championsregmb';
      const support = canRunInEngine(battle);
      let compactAdmitted = false;
      if (support.supported) {
        if (isChampionsMod) {
          compactAdmitted = true;
        } else {
          nativeAudit = auditNativeRules(battle);
          compactAdmitted = nativeAudit;
        }
      }
      if (compactAdmitted) {
        const compactAdapter = createEngineBoundedAdapter(battle);
        if (compactAdapter) {
          this.adapter = compactAdapter;
          engineLabel = 'compact';
        }
      }
      if (engineLabel !== 'compact') {
        if (this.options.engine === 'compact') {
          const reason = support.supported ? 'Battle failed native stock rules audit' : support.reasons.join('; ');
          throw new Error(`Compact engine cannot run this battle: ${reason}`);
        }
        this.adapter = nativeAdapter;
        engineLabel = 'showdown';
      }
    }

    const isNative = this.adapter === nativeAdapter;

    // Auditing and the initial snapshot are fixed preparation. The search
    // clock starts after them so maxSearchMs measures only anytime search.
    if (isNative) {
      if (nativeAudit === undefined) nativeAudit = auditNativeRules(battle);
      this.terminalEnvelope = createTerminalEnvelope(battle, nativeAudit);
      this.memoStateKey = createMemoStateKey(battle, stateKey, nativeAudit);
      this.ppCache = createPPTransitionCache({admitOnSecondUse: true});
      this.ppAudit = auditPPBattle(battle, nativeAudit);
      this.eventPlan = createEventPlan(battle, nativeAudit);
    } else {
      this.memoStateKey = this.adapter.stateKey || stateKey;
    }
    const rootSnapshot = this._snapshot(battle);
    const root = this._intern(rootSnapshot);
    this.rootNode = root;
    const searchStart = performance.now();
    this.stats.prepareMs = searchStart - (this._prepareStart || searchStart);
    this.deadline = Number.isFinite(this.options.maxSearchMs)
      ? searchStart + this.options.maxSearchMs
      : Infinity;
    // Warm start initializes the root action dimensions. Cell generation is
    // still owned by the proof frontier, so the default API does not spend
    // its entire budget on an unrelated root row before descending.
    if (this.options.warmStartRoot && root.terminal === null) this._expand(root);
    this._backupFrom([root]);

    let converged = false;
    while (true) {
      if (root.dirty !== false) this._backupFrom([root]);
      const width = root.upper - root.lower;
      if (width <= this.options.tolerance) {
        converged = true;
        break;
      }
      if (root.terminal !== null) {
        converged = true;
        break;
      }
      if (this._timedOut()) {
        this.stopReason = 'time';
        break;
      }
      if (this.stopReason) break;
      const selectionPolicy = this._selectionPolicyForRoot(root);
      if (selectionPolicy === 'security') this.proofTurn++;
      let frontier = this._selectFrontier(root, selectionPolicy);
      if (!frontier && selectionPolicy === 'security') {
        // A pure-policy proof path can terminate at a nearly exact child
        // while another mixed-equilibrium cell still carries useful width.
        // Retry the mandated joint frontier before reporting a stall.
        frontier = this._selectFrontier(root, 'joint');
      }
      if (!frontier) frontier = this._findAnyFrontier();
      if (!frontier) {
        if (!this.stopReason) this.stopReason = this.limitReached ? 'node-limit' : 'stalled';
        break;
      }
      if (frontier.refreshOnly) {
        if ((frontier as any).cell) {
          this._markCellDirty(frontier.node, (frontier as any).cell);
        } else {
          frontier.node.fullRefreshNeeded = true;
          frontier.node.dirty = true;
        }
      } else if (frontier.initialize) {
        this._expand(frontier.node);
      } else if (frontier.splitOutcomeIndex !== undefined) {
        this._splitOutcome(frontier.node, frontier.i, frontier.j, frontier.splitOutcomeIndex);
      } else {
        this._expandCell(frontier.node, frontier.i, frontier.j);
      }
      this._backupFrom([frontier.node]);
    }
    this._backupFrom([root]);
    const result = this._result(root, converged);
    this.stats.searchMs = performance.now() - searchStart;
    result.stats = {...this.stats, nodes: this.nodes.size};
    result.engine = engineLabel;
    return result;
  }

  _markCellDirty(node: SearchNode, cell: BoundedCell) {
    if (!cell.dirty) {
      cell.dirty = true;
      if (!node.dirtyCells) node.dirtyCells = [cell];
      else node.dirtyCells.push(cell);
    }
    node.dirty = true;
  }

  _linkParentCell(child: SearchNode, parent: SearchNode, cell: BoundedCell) {
    child.parents.add(parent);
    if (!child.parentLinkNodes) {
      child.parentLinkNodes = [parent];
      child.parentLinkCells = [cell];
      return;
    }
    const pNodes = child.parentLinkNodes;
    const pCells = child.parentLinkCells!;
    for (let k = pNodes.length - 1; k >= 0; k--) {
      if (pNodes[k] === parent && pCells[k] === cell) return;
    }
    pNodes.push(parent);
    pCells.push(cell);
  }

  _enqueueParentCells(child: SearchNode, queue: SearchNode[], queued: Set<SearchNode>) {
    const pNodes = child.parentLinkNodes;
    const pCells = child.parentLinkCells;
    if (pNodes && pCells) {
      for (let k = 0; k < pNodes.length; k++) {
        const parent = pNodes[k];
        this._markCellDirty(parent, pCells[k]);
        if (!queued.has(parent)) {
          queued.add(parent);
          queue.push(parent);
        }
      }
      return;
    }
    for (const parent of child.parents) {
      parent.fullRefreshNeeded = true;
      parent.dirty = true;
      if (!queued.has(parent)) {
        queued.add(parent);
        queue.push(parent);
      }
    }
  }

  _snapshot(battle) {
    return this.adapter.snapshotBattle ? this.adapter.snapshotBattle(battle) : battle;
  }

  _restore(snapshot) {
    return this.adapter.restoreBattle ? this.adapter.restoreBattle(snapshot) : snapshot;
  }

  _key(snapshot) {
    if (!snapshot || typeof snapshot !== 'object') return String(snapshot);
    let key = this.snapshotKeyCache.get(snapshot);
    if (key === undefined) {
      key = this.memoStateKey(snapshot);
      this.snapshotKeyCache.set(snapshot, key);
    }
    return key;
  }

  _terminal(snapshot) {
    if (!this.adapter.terminalUtility) return null;
    const restored = this._restore(snapshot);
    return finiteUtility(this.adapter.terminalUtility(restored));
  }

  _intern(snapshot: Snapshot, skipTerminal = false): SearchNode | null {
    const key = this._key(snapshot);
    const existing = this.nodes.get(key);
    if (existing) {
      this.stats.memoHits++;
      return existing;
    }
    if (this.nodes.size >= this.options.maxNodes) {
      this.limitReached = true;
      return null;
    }
    const terminal = skipTerminal ? null : this._terminal(snapshot);
    const node: SearchNode = {
      key,
      snapshot,
      terminal,
      initialized: terminal !== null,
      actions1: null,
      actions2: null,
      cells: null,
      lower: terminal === null ? DEFAULT_LOWER : terminal,
      upper: terminal === null ? DEFAULT_UPPER : terminal,
      lowerDepth: 0,
      upperDepth: 0,
      lowerFaintMask: 0,
      lowerUsedDrain: false,
      upperFaintMask: 0,
      upperUsedDrain: false,
      lowerMatrix: null,
      upperMatrix: null,
      lowerSolution: null,
      upperSolution: null,
      parents: new Set(),
      exactCertified: terminal !== null,
    };
    this.nodes.set(key, node);
    this.stats.discoveredStates++;
    this.stats.solvedStates = this.stats.discoveredStates;
    if (terminal === null && this.rootNode !== null) {
      this.dominance.registerNode(this, node);
    }
    const exactWatchers = this.dominance.takeExactWatchers(key);
    if (exactWatchers) {
      const hasBound = node.lower > DEFAULT_LOWER + EPSILON || node.upper < DEFAULT_UPPER - EPSILON;
      for (let w = 0; w < exactWatchers.length; w++) {
        const ew = exactWatchers[w];
        const o = ew.outcome;
        let attached = false;
        if (ew.kind === 0) {
          if (!o.child && o.lazySnapshot) {
            o.child = node;
            o.lazySnapshot = null;
            this._linkParentCell(node, ew.parent, ew.cell);
            this._markCellDirty(ew.parent, ew.cell);
            attached = true;
          }
        } else if (ew.kind === 1) {
          if (!o.child && o.lazyLowerSnapshot) {
            o.child = node;
            o.lazyLowerSnapshot = null;
            this._linkParentCell(node, ew.parent, ew.cell);
            this._markCellDirty(ew.parent, ew.cell);
            attached = true;
          }
        } else if (!o.upperChild && o.lazyUpperSnapshot) {
          o.upperChild = node;
          o.lazyUpperSnapshot = null;
          this._linkParentCell(node, ew.parent, ew.cell);
          this._markCellDirty(ew.parent, ew.cell);
          attached = true;
        }
        if (attached && hasBound) {
          this.deferredDirty.push(ew.parent);
        }
      }
    }
    return node;
  }


  _transitionOptions(node?: SearchNode) {
    if (this.adapter !== nativeAdapter) {
      return {
        deadline: this.deadline,
        tolerance: this.options.tolerance,
        actions1: node?.actions1 ?? undefined,
        actions2: node?.actions2 ?? undefined,
      };
    }
    return {
      maxSimulatorRunsPerTransition: this.options.maxSimulatorRunsPerTransition,
      deadline: this.deadline,
      eventPlan: this.eventPlan,
      ppCache: this.ppCache,
      ppAudit: this.ppAudit,
      outcomeKey: this.memoStateKey.private ? privateSnapshotKey : undefined,
    };
  }


  _ensureOrderingPrior(node: SearchNode): NodeOrderingPrior | null {
    if (!this.options.enablePrior) return null;
    if (node.orderingPrior !== undefined) return node.orderingPrior;
    if (node.orderingPriorChecked) return null;
    const getPrior = this.adapter.getOrderingPrior;
    if (!getPrior || !node.initialized || !node.actions1 || !node.actions2) {
      return null;
    }
    const m = node.actions1.length;
    const n = node.actions2.length;
    const area = m * n;
    if (m < 2 || n < 2 || area <= 25 || m > 256 || n > 256) {
      node.orderingPriorChecked = true;
      node.orderingPrior = null;
      return null;
    }
    const isRoot = node === this.rootNode;
    if (!isRoot) {
      node.orderingPriorChecked = true;
      node.orderingPrior = null;
      return null;
    }
    if (area < 250 && (node.populatedCellCount || 0) < 12) {
      return null;
    }
    if (Number.isFinite(this.deadline) && this.deadline - performance.now() < 40) {
      return null;
    }
    node.orderingPriorChecked = true;
    const t0 = performance.now();
    const prior = getPrior(node.snapshot, node.actions1, node.actions2);
    this.stats.gpuPriorMs += performance.now() - t0;
    this.stats.gpuPriorCalls++;
    if (prior) {
      node.orderingPrior = prior;
    } else {
      node.orderingPrior = null;
    }
    return node.orderingPrior;
  }

  _initializeNode(node: SearchNode) {
    const battle = this._restore(node.snapshot);
    const getActions = this.adapter.legalActions || legalActions;
    node.actions1 = getActions(battle, 0) || [];
    node.actions2 = getActions(battle, 1) || [];
    if (!node.actions1.length || !node.actions2.length) {
      throw new Error('BoundedSolver requires at least one legal action per player');
    }
    const terminalEnvelope = this.terminalEnvelope?.(node.snapshot, this.deadline);
    const m = node.actions1.length;
    const n = node.actions2.length;
    const cells: BoundedCell[][] = new Array(m);
    const lowerMatrix: number[][] = new Array(m);
    const upperMatrix: number[][] = new Array(m);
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
      const row = new Array<BoundedCell>(n);
      const lRow = new Array<number>(n);
      const uRow = new Array<number>(n);
      let rf = Infinity;
      let rof = Infinity;
      let rls = 0;
      for (let j = 0; j < n; j++) {
        const envelope = terminalEnvelope?.(node.actions1[i] as Action, node.actions2[j] as Action);
        if (envelope) this.stats.terminalEnvelopes++;
        const lo = envelope?.lower ?? DEFAULT_LOWER;
        const hi = envelope?.upper ?? DEFAULT_UPPER;
        row[j] = {outcomes: null, lower: lo, upper: hi, row: i, col: j};
        lRow[j] = lo;
        uRow[j] = hi;
        if (lo < rf) rf = lo;
        if (hi < rof) rof = hi;
        rls += lo;
        if (hi > colCeil[j]) colCeil[j] = hi;
        if (lo > colOptCeil[j]) colOptCeil[j] = lo;
        colUpperSum[j] += hi;
      }
      cells[i] = row;
      lowerMatrix[i] = lRow;
      upperMatrix[i] = uRow;
      rowFloor[i] = rf;
      rowOptFloor[i] = rof;
      rowLowerSum[i] = rls;
      if (rf > bestPureRowFloor) bestPureRowFloor = rf;
    }
    let bestPureColCeil = Infinity;
    for (let j = 0; j < n; j++) {
      if (colCeil[j] < bestPureColCeil) bestPureColCeil = colCeil[j];
    }
    node.cells = cells;
    node.populatedCells = [];
    node.populatedCellCount = 0;
    node.dirtyCells = [];
    node.dirtyRowFlags = new Uint8Array(m);
    node.dirtyRowList = [];
    node.dirtyColFlags = new Uint8Array(n);
    node.dirtyColList = [];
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
    node.lowerMatrix = lowerMatrix;
    node.upperMatrix = upperMatrix;
    node.initialized = true;
    if (node === this.rootNode) {
      this.rootIsLargeMatrix = m * n > 25;
      if (m * n >= 250 && this.adapter.getOrderingPrior) {
        this._ensureOrderingPrior(node);
      }
    }
    this.stats.expandedStates++;
  }

  _acceptTransition(node: SearchNode, i, j, transition) {
    this.stats.transitionCalls++;
    this.stats.simulatorRuns += transition.simulatorRuns || 0;
    this.stats.ppCacheHits += transition.cacheHits || 0;
    const progressive = transition.remainingProbability !== undefined;
    const remaining = progressive ? Number(transition.remainingProbability) : 0;
    if (!Number.isFinite(remaining) || remaining < 0 || remaining > 1 ||
        (progressive && transition.complete && remaining !== 0)) {
      throw new Error(`Invalid remaining transition probability: ${remaining}`);
    }
    if (transition.complete === false && !progressive) {
      this.stopReason = this._timedOut() ? 'time' : 'transition-incomplete';
      return;
    }
    if (!Array.isArray(transition.outcomes) || !transition.outcomes.length && remaining === 0) {
      throw new Error('A transition must have at least one outcome');
    }
    const cell = node.cells[i][j];
    const skipTerminal = this.adapter === nativeAdapter;
    const outcomes: BoundedOutcome[] = [];
    for (const outcome of transition.outcomes) {
      outcomes.push(this._internOutcome(node, cell, outcome, skipTerminal));
    }
    const completed = outcomes.reduce((sum, outcome) => sum + outcome.probability, 0);
    const total = remaining + completed;
    if (!(total > 0) || Math.abs(total - 1) > PROBABILITY_SUM_TOLERANCE) {
      throw new Error(`Transition probabilities sum to ${total}, not 1`);
    }
    // A later cumulative batch may have a different admitted total. For an
    // incomplete batch use the largest possible final total and leave the
    // residual unknown, so monotone bounds contain every final normalization.
    // Complete transitions retain normalization by their actual total.
    const incomplete = progressive && !transition.complete;
    const denominator = incomplete ? 1 + PROBABILITY_SUM_TOLERANCE : total;
    cell.weights = incomplete || outcomes.length !== 1 || outcomes[0].split
      ? new TransitionWeights(outcomes, {remaining, incomplete, tolerance: PROBABILITY_SUM_TOLERANCE})
      : undefined;
    for (const outcome of outcomes) outcome.probability /= denominator;
    if (!cell.outcomes) {
      this.stats.expandedCells++;
      node.populatedCells?.push({i, j, cell});
      node.populatedCellCount = (node.populatedCellCount || 0) + 1;
    }
    cell.outcomes = outcomes;
    cell.remainingProbability = cell.weights?.remaining ?? 0;
    if (transition.complete) cell.cursor = null;

    if (!incomplete && (transition.equivalentRows || transition.equivalentCols)) {
      const eqRows: number[] = transition.equivalentRows ?? [i];
      const eqCols: number[] = transition.equivalentCols ?? [j];
      if (eqRows.length > 1 || eqCols.length > 1) {
        const cells = node.cells;
        for (let r = 0; r < eqRows.length; r++) {
          const ri = eqRows[r];
          const row = cells[ri];
          if (!row) continue;
          for (let c = 0; c < eqCols.length; c++) {
            const cj = eqCols[c];
            if (ri === i && cj === j) continue;
            const sib = row[cj];
            if (!sib || sib === cell || sib.outcomes) continue;
            if (sib.lower > cell.lower) cell.lower = Math.min(cell.upper, sib.lower);
            if (sib.upper < cell.upper) cell.upper = Math.max(cell.lower, sib.upper);
            row[cj] = cell;
            if (!cell.coords) {
              cell.coords = [{i, j, probes: cell.probes || 0}];
            }
            cell.coords.push({i: ri, j: cj, probes: 0});
            cell.needsSync = true;
            this.stats.equivCellsFilled++;
            node.populatedCellCount = (node.populatedCellCount || 0) + 1;
          }
        }
      }
    }
    this._markCellDirty(node, cell);
  }


  _internOutcome(node: SearchNode, cell: BoundedCell, outcome: any, skipTerminal: boolean): BoundedOutcome {
    const probability = Number(outcome.probability);
    if (!(probability >= 0) || !Number.isFinite(probability)) {
      throw new Error(`Invalid transition probability: ${outcome.probability}`);
    }
    const faintMask = outcome.faintMask ? (outcome.faintMask | 0) : 0;
    const useLazy = this.rootIsLargeMatrix;
    if (outcome.lowerSnapshot !== undefined && outcome.upperSnapshot !== undefined && typeof outcome.split === 'function') {
      const lowerReqNoFaintMask = outcome.lowerReqNoFaintMask ? (outcome.lowerReqNoFaintMask | 0) : 0;
      const lowerReqNoDrain = Boolean(outcome.lowerReqNoDrain);
      const upperReqNoFaintMask = outcome.upperReqNoFaintMask ? (outcome.upperReqNoFaintMask | 0) : 0;
      const upperReqNoDrain = Boolean(outcome.upperReqNoDrain);
      const hasCond = lowerReqNoFaintMask !== 0 || lowerReqNoDrain || upperReqNoFaintMask !== 0 || upperReqNoDrain;
      if (useLazy) {
        let lowerChild: SearchNode | null = null;
        let lazyLowerSnapshot: Snapshot | null = null;
        let lazyLower = DEFAULT_LOWER;
        let lazyLowerDepth = 0;
        let lazyLowerFaintMask = 0;
        let lazyLowerUsedDrain = false;
        let loKey = '';
        let loJointSig: JointMonoPpSignature | null = null;
        if (outcome.lowerSnapshot !== null) {
          const q = this._queryLazySnapshot(outcome.lowerSnapshot, lowerReqNoFaintMask, lowerReqNoDrain, 0, false);
          if (q.node) {
            this.stats.memoHits++;
            lowerChild = q.node;
            this._linkParentCell(lowerChild, node, cell);
          } else {
            const t = skipTerminal ? null : this._terminal(outcome.lowerSnapshot);
            if (t !== null) {
              lowerChild = this._intern(outcome.lowerSnapshot, false);
              if (lowerChild) this._linkParentCell(lowerChild, node, cell);
            } else {
              lazyLowerSnapshot = outcome.lowerSnapshot;
              lazyLower = q.lower;
              lazyLowerDepth = q.lowerDepth;
              lazyLowerFaintMask = q.lowerFaintMask;
              lazyLowerUsedDrain = q.lowerUsedDrain;
              loKey = q.key;
              loJointSig = q.jointSig;
            }
          }
        }
        let upperChild: SearchNode | null = null;
        let lazyUpperSnapshot: Snapshot | null = null;
        let lazyUpper = DEFAULT_UPPER;
        let lazyUpperDepth = 0;
        let lazyUpperFaintMask = 0;
        let lazyUpperUsedDrain = false;
        let hiKey = '';
        let hiJointSig: JointMonoPpSignature | null = null;
        if (outcome.upperSnapshot !== null) {
          const q = this._queryLazySnapshot(outcome.upperSnapshot, 0, false, upperReqNoFaintMask, upperReqNoDrain);
          if (q.node) {
            this.stats.memoHits++;
            upperChild = q.node;
            this._linkParentCell(upperChild, node, cell);
          } else {
            const t = skipTerminal ? null : this._terminal(outcome.upperSnapshot);
            if (t !== null) {
              upperChild = this._intern(outcome.upperSnapshot, false);
              if (upperChild) this._linkParentCell(upperChild, node, cell);
            } else {
              lazyUpperSnapshot = outcome.upperSnapshot;
              lazyUpper = q.upper;
              lazyUpperDepth = q.upperDepth;
              lazyUpperFaintMask = q.upperFaintMask;
              lazyUpperUsedDrain = q.upperUsedDrain;
              hiKey = q.key;
              hiJointSig = q.jointSig;
            }
          }
        }
        if (lowerChild && upperChild && lowerChild === upperChild && !hasCond) {
          return {probability, utility: null, child: lowerChild, upperChild: null, split: null, faintMask};
        }
        const bo: BoundedOutcome = {
          probability,
          utility: null,
          child: lowerChild,
          upperChild,
          split: outcome.split,
          faintMask,
          lowerReqNoFaintMask,
          lowerReqNoDrain,
          upperReqNoFaintMask,
          upperReqNoDrain,
          lazyLowerSnapshot,
          lazyUpperSnapshot,
          lazyLower,
          lazyUpper,
          lazyLowerDepth,
          lazyUpperDepth,
          lazyLowerFaintMask,
          lazyLowerUsedDrain,
          lazyUpperFaintMask,
          lazyUpperUsedDrain,
        };
        if (lazyLowerSnapshot && lazyLower < DEFAULT_UPPER - 1e-9) {
          this.dominance.registerLazyWatchers(this, node, cell, bo, 1, loKey, loJointSig);
        }
        if (lazyUpperSnapshot && lazyUpper > DEFAULT_LOWER + 1e-9) {
          this.dominance.registerLazyWatchers(this, node, cell, bo, 2, hiKey, hiJointSig);
        }
        return bo;
      }
      const lowerChild = outcome.lowerSnapshot !== null ? this._intern(outcome.lowerSnapshot, skipTerminal) : null;
      const upperChild = outcome.upperSnapshot !== null ? this._intern(outcome.upperSnapshot, skipTerminal) : null;
      if (lowerChild) this._linkParentCell(lowerChild, node, cell);
      if (upperChild) this._linkParentCell(upperChild, node, cell);
      if (lowerChild && upperChild && lowerChild === upperChild && !hasCond) {
        return {probability, utility: null, child: lowerChild, upperChild: null, split: null, faintMask};
      }
      return {
        probability,
        utility: null,
        child: lowerChild,
        upperChild,
        split: outcome.split,
        faintMask,
        lowerReqNoFaintMask,
        lowerReqNoDrain,
        upperReqNoFaintMask,
        upperReqNoDrain,
      };
    }
    if (outcome.snapshot === undefined) {
      const utility = finiteUtility(outcome.utility);
      if (utility === null) throw new Error('Terminal outcome lacks utility');
      return {probability, utility, child: null, upperChild: null, split: null, faintMask};
    }
    if (useLazy) {
      const key = this._key(outcome.snapshot);
      const existing = this.nodes.get(key);
      if (existing) {
        this.stats.memoHits++;
        this._linkParentCell(existing, node, cell);
        return {probability, child: existing, utility: null, upperChild: null, split: null, faintMask};
      }
      const terminal = skipTerminal ? null : this._terminal(outcome.snapshot);
      if (terminal !== null) {
        return {probability, utility: terminal, child: null, upperChild: null, split: null, faintMask};
      }
      const q = this._queryLazySnapshot(outcome.snapshot);
      const bo: BoundedOutcome = {
        probability,
        child: null,
        utility: null,
        upperChild: null,
        split: null,
        faintMask,
        lazySnapshot: outcome.snapshot,
        lazyLower: q.lower,
        lazyUpper: q.upper,
        lazyLowerDepth: q.lowerDepth,
        lazyUpperDepth: q.upperDepth,
        lazyLowerFaintMask: q.lowerFaintMask,
        lazyLowerUsedDrain: q.lowerUsedDrain,
        lazyUpperFaintMask: q.upperFaintMask,
        lazyUpperUsedDrain: q.upperUsedDrain,
      };
      if (q.upper - q.lower > 1e-9) {
        this.dominance.registerLazyWatchers(this, node, cell, bo, 0, q.key, q.jointSig);
      }
      return bo;
    }
    const child = this._intern(outcome.snapshot, skipTerminal);
    if (child) this._linkParentCell(child, node, cell);
    return {probability, child, utility: null, upperChild: null, split: null, faintMask};
  }

  _splitOutcome(node: SearchNode, i: number, j: number, outcomeIndex: number) {
    if (node.terminal !== null || !node.initialized) return;
    const cell = node.cells[i][j];
    if (!cell.outcomes || outcomeIndex < 0 || outcomeIndex >= cell.outcomes.length) return;
    const outcome = cell.outcomes[outcomeIndex];
    if (!outcome.split) return;
    if (this._timedOut()) {
      this.stopReason = 'time';
      return;
    }
    const loNode = outcome.child;
    const loVal = loNode ? loNode.lower : (outcome.lazyLowerSnapshot ? (outcome.lazyLower ?? DEFAULT_LOWER) : DEFAULT_LOWER);
    const loFaint = loNode ? loNode.lowerFaintMask : (outcome.lazyLowerFaintMask || 0);
    const loDrain = loNode ? loNode.lowerUsedDrain : Boolean(outcome.lazyLowerUsedDrain);
    const loReqFaint = outcome.lowerReqNoFaintMask || 0;
    const loViolated = !!(
      (loNode || outcome.lazyLowerSnapshot) &&
      loVal > DEFAULT_LOWER + EPSILON &&
      ((loReqFaint !== 0 && (loFaint & loReqFaint) !== 0) ||
       (outcome.lowerReqNoDrain && loDrain))
    );
    const hiNode = outcome.upperChild;
    const hiVal = hiNode ? hiNode.upper : (outcome.lazyUpperSnapshot ? (outcome.lazyUpper ?? DEFAULT_UPPER) : DEFAULT_UPPER);
    const hiFaint = hiNode ? hiNode.upperFaintMask : (outcome.lazyUpperFaintMask || 0);
    const hiDrain = hiNode ? hiNode.upperUsedDrain : Boolean(outcome.lazyUpperUsedDrain);
    const hiReqFaint = outcome.upperReqNoFaintMask || 0;
    const hiViolated = !!(
      (hiNode || outcome.lazyUpperSnapshot) &&
      hiVal < DEFAULT_UPPER - EPSILON &&
      ((hiReqFaint !== 0 && (hiFaint & hiReqFaint) !== 0) ||
       (outcome.upperReqNoDrain && hiDrain))
    );
    const violatedSide: 'lower' | 'upper' | 'both' | undefined =
      loViolated && hiViolated ? 'both' : loViolated ? 'lower' : hiViolated ? 'upper' : undefined;
    const rawSubs = outcome.split(violatedSide);
    if (!Array.isArray(rawSubs) || rawSubs.length === 0) {
      throw new Error('MonotoneBoxOutcome.split() must return at least one sub-outcome');
    }
    const skipTerminal = this.adapter === nativeAdapter;
    const subs = rawSubs.map(sub => this._internOutcome(node, cell, sub, skipTerminal));
    const sum = subs.reduce((acc, s) => acc + s.probability, 0);
    if (!(sum > 0) || Math.abs(sum - outcome.probability) > 2 * PROBABILITY_SUM_TOLERANCE) {
      throw new Error(`Split sub-outcome probabilities sum to ${sum}, expected ${outcome.probability}`);
    }
    cell.weights!.split(outcomeIndex, subs);
    if (sum !== outcome.probability) {
      const scale = outcome.probability / sum;
      for (const s of subs) s.probability *= scale;
    }
    cell.outcomes.splice(outcomeIndex, 1, ...subs);
    this._markCellDirty(node, cell);
    this.stats.boxSplits++;
  }

  _expand(node: SearchNode) {
    if (node.terminal !== null || node.initialized) return;
    if (this._timedOut()) {
      this.stopReason = 'time';
      return;
    }
    this._initializeNode(node);
    node.dirty = true;
    // Cell generation is scheduled by `_selectFrontier`, which lets the
    // search descend through a promising generated outcome before paying for
    // unrelated action pairs. Unknown cells remain [-1, 1], so delaying them
    // cannot strengthen a bounded certificate. The interval contract and
    // complete action dimensions remain unchanged.
  }

  _expandCell(node: SearchNode, i, j) {
    if (node.terminal !== null || !node.initialized) return;
    const cell = node.cells[i][j];
    if (cell.outcomes && !cell.cursor) return;
    if (this._timedOut()) {
      this.stopReason = 'time';
      return;
    }
    if (this.adapter.createTurnCursor) {
      cell.cursor ||= this.adapter.createTurnCursor(node.snapshot, node.actions1[i], node.actions2[j], this._transitionOptions(node));
      const progress = cell.cursor.advance({maxRuns: 32, deadline: this.deadline});
      this._acceptTransition(node, i, j, progress);
      return;
    }
    const runTransition: BoundedAdapter['enumerateTurn'] = this.adapter.enumerateTurn || (enumerateTurn as any);
    const transition = runTransition(
      node.snapshot,
      node.actions1[i],
      node.actions2[j],
      this._transitionOptions(node)
    );
    this._acceptTransition(node, i, j, transition);
  }

  _cellBounds(cell: BoundedCell): number {
    if (!cell.outcomes) return 0;
    const oldLower = cell.lower;
    const oldUpper = cell.upper;
    const weighted = cell.weights?.accumulator();
    let lower = DEFAULT_LOWER;
    let upper = DEFAULT_UPPER;
    let cLowerDepth = 0;
    let cUpperDepth = 0;
    let cLowerFaint = 0;
    let cLowerDrain = false;
    let cUpperFaint = 0;
    let cUpperDrain = false;
    const outcomes = cell.outcomes;
    for (let k = 0; k < outcomes.length; k++) {
      const outcome = outcomes[k];
      const oFaint = outcome.faintMask || 0;
      let childLower = outcome.utility;
      let childUpper = outcome.utility;
      if (childLower === null) {
        if (outcome.split) {
          const loNode = outcome.child;
          const hasLo = !!(loNode || outcome.lazyLowerSnapshot);
          const rawLo = loNode ? loNode.lower : (outcome.lazyLowerSnapshot ? (outcome.lazyLower ?? DEFAULT_LOWER) : DEFAULT_LOWER);
          const rawLoDepth = loNode ? loNode.lowerDepth : (outcome.lazyLowerDepth || 0);
          const rawLoFaint = loNode ? loNode.lowerFaintMask : (outcome.lazyLowerFaintMask || 0);
          const rawLoDrain = loNode ? loNode.lowerUsedDrain : Boolean(outcome.lazyLowerUsedDrain);
          const loReqFaint = outcome.lowerReqNoFaintMask || 0;
          const loValid = hasLo &&
            rawLo > DEFAULT_LOWER + EPSILON &&
            (loReqFaint === 0 || (rawLoFaint & loReqFaint) === 0) &&
            (!outcome.lowerReqNoDrain || !rawLoDrain);
          if (loValid && rawLo > (outcome.validBoxLower ?? DEFAULT_LOWER) + EPSILON) {
            outcome.validBoxLower = rawLo;
            outcome.validBoxLowerDepth = rawLoDepth;
            outcome.validBoxLowerFaintMask = rawLoFaint;
            outcome.validBoxLowerUsedDrain = rawLoDrain;
          }
          if (outcome.validBoxLower !== undefined && outcome.validBoxLower > DEFAULT_LOWER + EPSILON) {
            childLower = outcome.validBoxLower;
            const d = (outcome.validBoxLowerDepth || 0) + 1;
            if (d > cLowerDepth) cLowerDepth = d;
            cLowerFaint |= oFaint | (outcome.validBoxLowerFaintMask || 0);
            if (outcome.validBoxLowerUsedDrain) cLowerDrain = true;
          } else {
            childLower = DEFAULT_LOWER;
          }

          const hiNode = outcome.upperChild;
          const hasHi = !!(hiNode || outcome.lazyUpperSnapshot);
          const rawHi = hiNode ? hiNode.upper : (outcome.lazyUpperSnapshot ? (outcome.lazyUpper ?? DEFAULT_UPPER) : DEFAULT_UPPER);
          const rawHiDepth = hiNode ? hiNode.upperDepth : (outcome.lazyUpperDepth || 0);
          const rawHiFaint = hiNode ? hiNode.upperFaintMask : (outcome.lazyUpperFaintMask || 0);
          const rawHiDrain = hiNode ? hiNode.upperUsedDrain : Boolean(outcome.lazyUpperUsedDrain);
          const hiReqFaint = outcome.upperReqNoFaintMask || 0;
          const hiValid = hasHi &&
            rawHi < DEFAULT_UPPER - EPSILON &&
            (hiReqFaint === 0 || (rawHiFaint & hiReqFaint) === 0) &&
            (!outcome.upperReqNoDrain || !rawHiDrain);
          if (hiValid && rawHi < (outcome.validBoxUpper ?? DEFAULT_UPPER) - EPSILON) {
            outcome.validBoxUpper = rawHi;
            outcome.validBoxUpperDepth = rawHiDepth;
            outcome.validBoxUpperFaintMask = rawHiFaint;
            outcome.validBoxUpperUsedDrain = rawHiDrain;
          }
          if (outcome.validBoxUpper !== undefined && outcome.validBoxUpper < DEFAULT_UPPER - EPSILON) {
            childUpper = outcome.validBoxUpper;
            const d = (outcome.validBoxUpperDepth || 0) + 1;
            if (d > cUpperDepth) cUpperDepth = d;
            cUpperFaint |= oFaint | (outcome.validBoxUpperFaintMask || 0);
            if (outcome.validBoxUpperUsedDrain) cUpperDrain = true;
          } else {
            childUpper = DEFAULT_UPPER;
          }
        } else {
          const ch = outcome.child;
          if (ch) {
            childLower = ch.lower;
            childUpper = ch.upper;
            if (childLower > DEFAULT_LOWER + EPSILON) {
              const d = ch.lowerDepth + 1;
              if (d > cLowerDepth) cLowerDepth = d;
              cLowerFaint |= oFaint | ch.lowerFaintMask;
              if (ch.lowerUsedDrain) cLowerDrain = true;
            }
            if (childUpper < DEFAULT_UPPER - EPSILON) {
              const d = ch.upperDepth + 1;
              if (d > cUpperDepth) cUpperDepth = d;
              cUpperFaint |= oFaint | ch.upperFaintMask;
              if (ch.upperUsedDrain) cUpperDrain = true;
            }
          } else if (outcome.lazySnapshot) {
            childLower = outcome.lazyLower ?? DEFAULT_LOWER;
            childUpper = outcome.lazyUpper ?? DEFAULT_UPPER;
            if (childLower > DEFAULT_LOWER + EPSILON) {
              const d = (outcome.lazyLowerDepth || 0) + 1;
              if (d > cLowerDepth) cLowerDepth = d;
              cLowerFaint |= oFaint | (outcome.lazyLowerFaintMask || 0);
              if (outcome.lazyLowerUsedDrain) cLowerDrain = true;
            }
            if (childUpper < DEFAULT_UPPER - EPSILON) {
              const d = (outcome.lazyUpperDepth || 0) + 1;
              if (d > cUpperDepth) cUpperDepth = d;
              cUpperFaint |= oFaint | (outcome.lazyUpperFaintMask || 0);
              if (outcome.lazyUpperUsedDrain) cUpperDrain = true;
            }
          } else {
            childLower = DEFAULT_LOWER;
            childUpper = DEFAULT_UPPER;
          }
        }
      } else {
        if (childLower > DEFAULT_LOWER + EPSILON) {
          if (cLowerDepth < 1) cLowerDepth = 1;
          cLowerFaint |= oFaint;
        }
        if (childUpper < DEFAULT_UPPER - EPSILON) {
          if (cUpperDepth < 1) cUpperDepth = 1;
          cUpperFaint |= oFaint;
        }
      }
      if (weighted) weighted.add(k, childLower, childUpper);
      else {
        lower = childLower;
        upper = childUpper;
      }
    }
    if (weighted) [lower, upper] = weighted.bounds();
    const nextLower = lower < DEFAULT_LOWER ? DEFAULT_LOWER : (lower > DEFAULT_UPPER ? DEFAULT_UPPER : lower);
    const nextUpper = upper < DEFAULT_LOWER ? DEFAULT_LOWER : (upper > DEFAULT_UPPER ? DEFAULT_UPPER : upper);
    // Bellman interval updates are monotone. Retaining the previous endpoint
    // also protects a certificate from a tiny floating-point reversal.
    if (nextLower > cell.lower + EPSILON) {
      cell.lower = Math.min(cell.upper, nextLower);
      cell.lowerDepth = nextLower > cell.upper ? Math.max(cLowerDepth, cell.upperDepth || 0) : cLowerDepth;
      cell.lowerFaintMask = cLowerFaint;
      cell.lowerUsedDrain = cLowerDrain;
    } else if (nextLower > cell.lower) {
      cell.lower = Math.min(cell.upper, nextLower);
    }
    if (nextUpper < cell.upper - EPSILON) {
      cell.upper = Math.max(cell.lower, nextUpper);
      cell.upperDepth = nextUpper < cell.lower ? Math.max(cUpperDepth, cell.lowerDepth || 0) : cUpperDepth;
      cell.upperFaintMask = cUpperFaint;
      cell.upperUsedDrain = cUpperDrain;
    } else if (nextUpper < cell.upper) {
      cell.upper = Math.max(cell.lower, nextUpper);
    }
    let mask = 0;
    if (cell.lower !== oldLower) mask |= 1;
    if (cell.upper !== oldUpper) mask |= 2;
    return mask;
  }

  _refresh(node: SearchNode) {
    if (node.terminal !== null) {
      node.dirty = false;
      return false;
    }
    if (!node.initialized) return false;
    let changeMask = node.lowerSolution === null ? 3 : 0;
    const cells = node.cells;
    const m = cells.length;
    const n = cells[0].length;
    const lowerMatrix = node.lowerMatrix!;
    const upperMatrix = node.upperMatrix!;
    const populated = node.populatedCells;
    const rowFloor = node.rowFloor!;
    const rowOptFloor = node.rowOptFloor!;
    const rowLowerSum = node.rowLowerSum!;
    const colCeil = node.colCeil!;
    const colOptCeil = node.colOptCeil!;
    const colUpperSum = node.colUpperSum!;
    const rowOpaqueProbes = node.rowOpaqueProbes!;
    const colOpaqueProbes = node.colOpaqueProbes!;
    const rowStallProbes = node.rowStallProbes;
    const colStallProbes = node.colStallProbes;
    const prevLoP2 = node.lowerSolution?.p2 || null;
    const prevHiP1 = node.upperSolution?.p1 || null;
    let needLowerSolve = prevLoP2 === null;
    let needUpperSolve = prevHiP1 === null;
    const dirtyRowFlags = node.dirtyRowFlags || (node.dirtyRowFlags = new Uint8Array(m));
    const dirtyRowList = node.dirtyRowList || (node.dirtyRowList = []);
    const dirtyColFlags = node.dirtyColFlags || (node.dirtyColFlags = new Uint8Array(n));
    const dirtyColList = node.dirtyColList || (node.dirtyColList = []);

    const recordChanged = (
      i: number,
      j: number,
      cell: BoundedCell,
      oldLo: number,
      oldHi: number,
      mask: number,
      coordProbes?: number
    ) => {
      changeMask |= mask;
      if ((mask & 1) !== 0) {
        lowerMatrix[i][j] = cell.lower;
        const dLo = cell.lower - oldLo;
        rowLowerSum[i] += dLo;
        if (rowStallProbes && dLo > 1e-4) rowStallProbes[i] = 0;
        if (!needLowerSolve && (dLo < 0 || prevLoP2![j] > 0)) needLowerSolve = true;
      }
      if ((mask & 2) !== 0) {
        upperMatrix[i][j] = cell.upper;
        const dHi = cell.upper - oldHi;
        colUpperSum[j] += dHi;
        if (colStallProbes && dHi < -1e-4) colStallProbes[j] = 0;
        if (!needUpperSolve && (dHi > 0 || prevHiP1![i] > 0)) needUpperSolve = true;
      }
      const pCount = coordProbes !== undefined ? coordProbes : (cell.probes || 0);
      if (pCount > 0 && oldLo <= DEFAULT_LOWER + EPSILON && oldHi >= DEFAULT_UPPER - EPSILON &&
          (cell.lower > DEFAULT_LOWER + EPSILON || cell.upper < DEFAULT_UPPER - EPSILON)) {
        rowOpaqueProbes[i] -= pCount;
        colOpaqueProbes[j] -= pCount;
      }
      if (!dirtyRowFlags[i]) {
        dirtyRowFlags[i] = 1;
        dirtyRowList.push(i);
      }
      if (!dirtyColFlags[j]) {
        dirtyColFlags[j] = 1;
        dirtyColList.push(j);
      }
    };

    const syncCell = (cell: BoundedCell, fallbackI: number, fallbackJ: number) => {
      const oldLo = cell.lower;
      const oldHi = cell.upper;
      const mask = this._cellBounds(cell);
      if (mask !== 0 || cell.needsSync) {
        cell.needsSync = false;
        const coords = cell.coords;
        if (coords) {
          for (let c = 0; c < coords.length; c++) {
            const cr = coords[c];
            const prevL = lowerMatrix[cr.i][cr.j];
            const prevU = upperMatrix[cr.i][cr.j];
            let cMask = 0;
            if (cell.lower !== prevL) cMask |= 1;
            if (cell.upper !== prevU) cMask |= 2;
            if (cMask !== 0) {
              recordChanged(cr.i, cr.j, cell, prevL, prevU, cMask, cr.probes);
              if (cr.probes > 0 && prevL <= DEFAULT_LOWER + EPSILON && prevU >= DEFAULT_UPPER - EPSILON &&
                  (cell.lower > DEFAULT_LOWER + EPSILON || cell.upper < DEFAULT_UPPER - EPSILON)) {
                cr.probes = 0;
              }
            }
          }
        } else if (mask !== 0) {
          recordChanged(fallbackI, fallbackJ, cell, oldLo, oldHi, mask);
        }
      }
    };

    const dirtyCells = node.dirtyCells;
    if (!node.fullRefreshNeeded && dirtyCells) {
      for (let d = 0; d < dirtyCells.length; d++) {
        const cell = dirtyCells[d];
        cell.dirty = false;
        syncCell(cell, cell.row!, cell.col!);
      }
      dirtyCells.length = 0;
    } else {
      node.fullRefreshNeeded = false;
      if (dirtyCells) {
        for (let d = 0; d < dirtyCells.length; d++) dirtyCells[d].dirty = false;
        dirtyCells.length = 0;
      }
      if (populated) {
        for (let p = 0; p < populated.length; p++) {
          const entry = populated[p];
          syncCell(entry.cell, entry.i, entry.j);
        }
      } else {
        for (let i = 0; i < m; i++) {
          const row = cells[i];
          const lRow = lowerMatrix[i];
          const uRow = upperMatrix[i];
          for (let j = 0; j < n; j++) {
            const cell = row[j];
            this._cellBounds(cell);
            if (cell.needsSync) cell.needsSync = false;
            const prevL = lRow[j];
            const prevU = uRow[j];
            let cMask = 0;
            if (cell.lower !== prevL) cMask |= 1;
            if (cell.upper !== prevU) cMask |= 2;
            if (cMask !== 0) recordChanged(i, j, cell, prevL, prevU, cMask);
          }
        }
      }
    }

    if (dirtyRowList.length > 0) {
      const rowStallProbes = node.rowStallProbes;
      for (let dr = 0; dr < dirtyRowList.length; dr++) {
        const i = dirtyRowList[dr];
        dirtyRowFlags[i] = 0;
        const row = cells[i];
        let rf = row[0].lower;
        let rof = row[0].upper;
        for (let j = 1; j < n; j++) {
          const lo = row[j].lower;
          const hi = row[j].upper;
          if (lo < rf) rf = lo;
          if (hi < rof) rof = hi;
        }
        if (rowStallProbes && rf > rowFloor[i] + EPSILON) rowStallProbes[i] = 0;
        rowFloor[i] = rf;
        rowOptFloor[i] = rof;
      }
      dirtyRowList.length = 0;
      let bestRf = rowFloor[0];
      for (let i = 1; i < m; i++) {
        if (rowFloor[i] > bestRf) bestRf = rowFloor[i];
      }
      node.bestPureRowFloor = bestRf;
    }
    if (dirtyColList.length > 0) {
      const colStallProbes = node.colStallProbes;
      for (let dc = 0; dc < dirtyColList.length; dc++) {
        const j = dirtyColList[dc];
        dirtyColFlags[j] = 0;
        let cc = cells[0][j].upper;
        let coc = cells[0][j].lower;
        for (let i = 1; i < m; i++) {
          const c = cells[i][j];
          if (c.upper > cc) cc = c.upper;
          if (c.lower > coc) coc = c.lower;
        }
        if (colStallProbes && cc < colCeil[j] - EPSILON) colStallProbes[j] = 0;
        colCeil[j] = cc;
        colOptCeil[j] = coc;
      }
      dirtyColList.length = 0;
      let bestCc = colCeil[0];
      for (let j = 1; j < n; j++) {
        if (colCeil[j] < bestCc) bestCc = colCeil[j];
      }
      node.bestPureColCeil = bestCc;
    }

    const computeExactCertified = (): boolean => {
      if (node.upper - node.lower > 1e-8) return false;
      if (populated) {
        if ((node.populatedCellCount ?? populated.length) < m * n) return false;
        for (let p = 0; p < populated.length; p++) {
          const cell = populated[p].cell;
          if (!cell.outcomes || cell.cursor || cell.remainingProbability) return false;
          for (let k = 0; k < cell.outcomes.length; k++) {
            const outcome = cell.outcomes[k];
            if (outcome.utility === null && (outcome.split || !outcome.child || !outcome.child.exactCertified)) {
              return false;
            }
          }
        }
        return true;
      }
      for (let i = 0; i < m; i++) {
        const row = cells[i];
        for (let j = 0; j < n; j++) {
          const cell = row[j];
          if (!cell.outcomes || cell.cursor || cell.remainingProbability) return false;
          for (let k = 0; k < cell.outcomes.length; k++) {
            const outcome = cell.outcomes[k];
            if (outcome.utility === null && (outcome.split || !outcome.child || !outcome.child.exactCertified)) {
              return false;
            }
          }
        }
      }
      return true;
    };

    const previousExact = node.exactCertified;
    if (changeMask === 0 || (!needLowerSolve && !needUpperSolve)) {
      const oldL0 = node.lower;
      const oldU0 = node.upper;
      tryProtectContraction(this, node);
      const exactCertified = computeExactCertified();
      node.exactCertified = exactCertified;
      node.dirty = false;
      return previousExact !== exactCertified ||
        Math.abs(oldL0 - node.lower) > EPSILON || Math.abs(oldU0 - node.upper) > EPSILON;
    }
    const oldLower = node.lower;
    const oldUpper = node.upper;
    this.stats.matrixSolves++;
    if (needLowerSolve || !node.lowerSolution) {
      const lowerSolution = solveMatrixFast(
        lowerMatrix,
        node.lowerSolution,
        rowFloor,
        colOptCeil,
      );
      const sup1: number[] = [];
      const sup1W: number[] = [];
      for (let i = 0; i < m; i++) {
        const w = lowerSolution.p1[i];
        if (w > 0) {
          sup1.push(i);
          sup1W.push(w);
        }
      }
      const witness = sup1.length > 1 ? verifyWeights(sup1W, sup1.length) : null;
      let lowerValue = Infinity;
      for (let j = 0; j < n; j++) {
        const value = (r: number) => lowerMatrix[r][j];
        const payoff = sup1.length === 1 ? value(sup1[0])
          : witness?.expectation(sup1.map(value), false) ?? -1;
        lowerValue = Math.min(lowerValue, payoff);
      }
      const boundedLower = Math.max(DEFAULT_LOWER, Math.min(DEFAULT_UPPER, lowerValue));
      if (boundedLower > node.lower + EPSILON) {
        let nextLowerDepth = 0;
        let nextLowerFaint = 0;
        let nextLowerDrain = false;
        const acts1 = node.actions1!;
        for (let k = 0; k < sup1.length; k++) {
          const rIdx = sup1[k];
          if ((acts1[rIdx] as any)?.hasDrain) nextLowerDrain = true;
          if ((acts1[rIdx] as any)?.hasTailwind) nextLowerFaint |= TW_P1_BIT;
          const row = cells[rIdx];
          for (let j = 0; j < n; j++) {
            const c = row[j];
            if (c.lower > DEFAULT_LOWER + EPSILON) {
              const d = c.lowerDepth || 1;
              if (d > nextLowerDepth) nextLowerDepth = d;
              nextLowerFaint |= (c.lowerFaintMask || 0);
              if (c.lowerUsedDrain) nextLowerDrain = true;
            }
          }
        }
        if (boundedLower > node.upper) {
          node.lower = node.upper;
          node.lowerDepth = Math.max(nextLowerDepth, node.upperDepth);
        } else {
          node.lower = boundedLower;
          node.lowerDepth = nextLowerDepth;
        }
        node.lowerFaintMask = nextLowerFaint;
        node.lowerUsedDrain = nextLowerDrain;
      } else if (boundedLower > node.lower) {
        node.lower = Math.min(node.upper, boundedLower);
      }
      node.lowerSolution = lowerSolution;
    }
    if (needUpperSolve || !node.upperSolution) {
      const upperSolution = solveMatrixFast(
        upperMatrix,
        node.upperSolution,
        rowOptFloor,
        colCeil,
      );
      const sup2: number[] = [];
      const sup2W: number[] = [];
      for (let j = 0; j < n; j++) {
        const w = upperSolution.p2[j];
        if (w > 0) {
          sup2.push(j);
          sup2W.push(w);
        }
      }
      const witness = sup2.length > 1 ? verifyWeights(sup2W, sup2.length) : null;
      let upperValue = -Infinity;
      for (let i = 0; i < m; i++) {
        const value = (r: number) => upperMatrix[i][r];
        const payoff = sup2.length === 1 ? value(sup2[0])
          : witness?.expectation(sup2.map(value), true) ?? 1;
        upperValue = Math.max(upperValue, payoff);
      }
      const boundedUpper = Math.max(DEFAULT_LOWER, Math.min(DEFAULT_UPPER, upperValue));
      if (boundedUpper < node.upper - EPSILON) {
        let nextUpperDepth = 0;
        let nextUpperFaint = 0;
        let nextUpperDrain = false;
        const acts2 = node.actions2!;
        for (let k = 0; k < sup2.length; k++) {
          const j = sup2[k];
          if ((acts2[j] as any)?.hasDrain) nextUpperDrain = true;
          if ((acts2[j] as any)?.hasTailwind) nextUpperFaint |= TW_P2_BIT;
          for (let i = 0; i < m; i++) {
            const c = cells[i][j];
            if (c.upper < DEFAULT_UPPER - EPSILON) {
              const d = c.upperDepth || 1;
              if (d > nextUpperDepth) nextUpperDepth = d;
              nextUpperFaint |= (c.upperFaintMask || 0);
              if (c.upperUsedDrain) nextUpperDrain = true;
            }
          }
        }
        if (boundedUpper < node.lower) {
          node.upper = node.lower;
          node.upperDepth = Math.max(nextUpperDepth, node.lowerDepth);
        } else {
          node.upper = boundedUpper;
          node.upperDepth = nextUpperDepth;
        }
        node.upperFaintMask = nextUpperFaint;
        node.upperUsedDrain = nextUpperDrain;
      } else if (boundedUpper < node.upper) {
        node.upper = Math.max(node.lower, boundedUpper);
      }
      node.upperSolution = upperSolution;
    }
    tryProtectContraction(this, node);
    const exactCertified = computeExactCertified();
    node.exactCertified = exactCertified;
    node.dirty = false;
    // Parents only consume this node's interval endpoints and exactness. A
    // changed internal matrix with identical exported bounds cannot affect a
    // parent, so do not enqueue needless ancestor refreshes for it.
    return previousExact !== exactCertified ||
      Math.abs(oldLower - node.lower) > EPSILON || Math.abs(oldUpper - node.upper) > EPSILON;
  }

  _backupFrom(startNodes: SearchNode[]) {
    const queue = [...startNodes];
    const queued = new Set(queue);
    if (this.deferredDirty.length > 0) {
      for (let i = 0; i < this.deferredDirty.length; i++) {
        const dn = this.deferredDirty[i];
        if (!queued.has(dn)) {
          queued.add(dn);
          queue.push(dn);
        }
      }
      this.deferredDirty.length = 0;
    }
    let head = 0;
    let updates = 0;
    while (head < queue.length) {
      if (updates > 0 && (updates & 63) === 0 && this._timedOut()) {
        this.stopReason = 'time';
        break;
      }
      const node = queue[head++];
      queued.delete(node);
      const prevLower = node.lower;
      const prevUpper = node.upper;
      if (this._refresh(node)) {
        updates++;
        this._enqueueParentCells(node, queue, queued);
        const lowerImproved = node.lower > prevLower + EPSILON;
        const upperImproved = node.upper < prevUpper - EPSILON;
        if (lowerImproved || upperImproved) {
          this.dominance.propagateAll(this, node, lowerImproved, upperImproved, queue, queued);
        }
      }
      // A monotone interval backup on a cycle can only have useful changes
      // while an endpoint moves. This guard prevents pathological adapters
      // from monopolizing the synchronous lane.
      if (++this.stats.backupUpdates > this.options.maxNodes * 1000) {
        this.stopReason = this.stopReason || 'stalled';
        break;
      }
    }
    return updates;
  }


  _ensureAxisStats(node: SearchNode) {
    ensureAxisStats(node);
  }

  _selectionPolicyForRoot(root: SearchNode) {
    return selectionPolicyForRoot(this, root);
  }

  _queryLazySnapshot(
    snapshot: Snapshot,
    reqLowerNoFaintMask = 0,
    reqLowerNoDrain = false,
    reqUpperNoFaintMask = 0,
    reqUpperNoDrain = false,
  ) {
    return this.dominance.queryLazySnapshot(
      this,
      snapshot,
      reqLowerNoFaintMask,
      reqLowerNoDrain,
      reqUpperNoFaintMask,
      reqUpperNoDrain,
    );
  }

  _selectFrontier(root: SearchNode, selectionPolicy = this.options.selectionPolicy) {
    return selectFrontier(this, root, selectionPolicy);
  }

  _findAnyFrontier() {
    return findAnyFrontier(this);
  }

  _timedOut() {
    return performance.now() >= this.deadline;
  }

  _strategy(actions: (Action | string | number)[], strategy: number[]): StrategyEntry[] {
    if (!actions || !strategy) return [];
    return actions.map((action, index) => ({
      action: actionName(action),
      probability: strategy[index] || 0,
    }));
  }

  _result(root: SearchNode, converged: boolean): BoundedResult {
    const lower = root.lower;
    const upper = root.upper;
    const midpoint = (lower + upper) / 2;
    const lowerMatrix = root.lowerMatrix || [];
    const upperMatrix = root.upperMatrix || [];
    const midpointMatrix = lowerMatrix.map((row, i) => row.map((value, j) =>
      (value + upperMatrix[i][j]) / 2));
    const intervalMatrix = lowerMatrix.map((row, i) => row.map((value, j) => ({
      lowerBound: value,
      upperBound: upperMatrix[i][j],
    })));
    return {
      value: midpoint,
      lowerBound: lower,
      upperBound: upper,
      valueErrorBound: Math.max(difference(midpoint, lower, true), difference(upper, midpoint, true)),
      converged: !!converged,
      approximate: !root.exactCertified,
      isApproximate: !root.exactCertified,
      exact: !!root.exactCertified,
      stopReason: converged ? null : this.stopReason,
      p1Strategy: this._strategy(root.actions1, root.lowerSolution?.p1),
      p2Strategy: this._strategy(root.actions2, root.upperSolution?.p2),
      // Keep the established numeric payoffMatrix shape for callers that
      // display it, while making approximation explicit and exposing the
      // certified interval under stable, unambiguous names.
      payoffMatrix: midpointMatrix,
      payoffMatrixLower: lowerMatrix,
      payoffMatrixUpper: upperMatrix,
      payoffMatrixIntervals: intervalMatrix,
      stats: {...this.stats, nodes: this.nodes.size},
    };
  }
}

class BoundedSolver extends BoundedSearch {
  solve(battle): BoundedResult {
    if (!this.explicitAdapter && this.options.engine === 'native') {
      return solveBattleNative(battle, this.options);
    }
    if (!this.explicitAdapter && this.options.engine === 'auto') {
      const nativeResult = trySolveBattleNative(battle, this.options);
      if (nativeResult) return nativeResult;
    }
    return this.solveSync(battle);
  }
}

export {BoundedSearch, BoundedSolver};
