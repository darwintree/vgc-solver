import type {
  Action,
  MatrixSolution,
  Outcome,
  Snapshot,
  SolverOptions,
  StrategyEntry,
} from '../types';

export const PROBABILITY_SUM_TOLERANCE = 1e-9;
export const DEFAULT_LOWER = -1;
export const DEFAULT_UPPER = 1;
export const EPSILON = 1e-12;
export const FRONTIER_TIE_EPSILON = 1e-9;
export const MAX_PP_PROP_DEPTH = 32;
export const MAX_PP_GROUP_NODES = 128;
export const MAX_ND_GROUP_NODES = 256;
export const MAX_ND_FRONTIER = 64;
export const MAX_JOINT_WITNESSES = 256;
export const MAX_JOINT_ACTIVE_NODES = 4096;
export const MAX_JOINT_LAZY_WATCHERS = 16384;
export const MAX_EXACT_LAZY_WATCHERS_TOTAL = 262144;
export const TW_P1_BIT = 1 << 12;
export const TW_P2_BIT = 1 << 13;

export interface MonotoneSignature {
  groupKey: string;
  h1: number | null;
  h2: number | null;
  /** Signed HP vector (+hp for P1, -hp for P2) for multi-Pokemon N-D monotone dominance. */
  vec?: number[];
}

export interface MonotoneBoxOutcome {
  probability: number;
  lowerSnapshot: Snapshot | null;
  upperSnapshot: Snapshot | null;
  split: (violatedSide?: 'lower' | 'upper' | 'both') => (Outcome | MonotoneBoxOutcome)[];
  /** Bitmask of Pokemon (bits 0..5 P1, 6..11 P2) that fainted during this turn transition. */
  faintMask?: number;
  /** Lower corner is sound only when its witness never faints any Pokemon in this bitmask. */
  lowerReqNoFaintMask?: number;
  /** Lower corner is sound only when its witness never executes a P1 draining move. */
  lowerReqNoDrain?: boolean;
  /** Upper corner is sound only when its witness never faints any Pokemon in this bitmask. */
  upperReqNoFaintMask?: number;
  /** Upper corner is sound only when its witness never executes a P2 draining move. */
  upperReqNoDrain?: boolean;
}

export interface BoundedTransitionCursor {
  advance: (options?: {maxRuns?: number; deadline?: number}) => {
    outcomes: (Outcome | MonotoneBoxOutcome)[];
    remainingProbability: number;
    simulatorRuns: number;
    cacheHits?: number;
    complete: boolean;
    equivalentRows?: number[];
    equivalentCols?: number[];
  };
}

export interface PpSignature {
  /** Key identifying identical non-PP state (with low PP <= 2 kept exact). */
  groupKey: string;
  /** Flat move PP vector for all non-fainted Pokemon in deterministic order. */
  pp: number[];
  /** Maximum PP a single move can lose per turn (1 normally, 2+ with Pressure). */
  maxPpLossPerTurn: number;
}

export interface JointMonoPpSignature {
  /** Base state key with BOTH PP masked and eligible monotone/conditional HP axes masked, plus mode tag. */
  groupKey: string;
  /** Signed HP vector (+hp for P1 mons, -hp for P2 mons). */
  vec: number[];
  /** Per-axis side (0 = P1, 1 = P2). */
  sides: number[];
  /** Per-axis Pokemon bitmask: 1 << (side * 6 + pokeIdx). */
  bits: number[];
  /** Per-axis mode: 0 = unconditional, 1 = no-drain-opp, 2 = survive-self. */
  modes: number[];
  /** Flat move PP vector for all non-fainted Pokemon in deterministic order. */
  pp: number[];
  /** Maximum PP a single move can lose per turn (1 normally, 2+ with Pressure). */
  maxPpLossPerTurn: number;
}

export interface ProtectContractionInfo {
  /** Which side (0 or 1) has stalling active Pokemon (protectStreak >= 1). */
  stallingSide: 0 | 1;
  /** Number of stalling active Pokemon with protectStreak >= 1 (1 or 2). */
  stallSlotsCount: 1 | 2;
  /** Minimum protectStreak (1 <= streak <= 5) across stalling Pokemon(s); equals slot 0 streak when stallSlotsCount === 1. */
  streak: number;
  /** Exact per-stalling-slot streaks [s0] or [s0, s1] (1 <= s0, s1 <= 6, min < 6). */
  streaks?: [number] | [number, number];
  /** Base state key masking PP and stalling Pokemon protectStreak(s), for exact self-shift detection. */
  baseKey: string;
  /** True when contracting across equal positive Tailwind turns on both sides (requires opp witness not to use Tailwind). */
  equalTailwind?: boolean;
  /** Number of stalling slots (0, 1, or 2) using Protect/Endure in this action on `stallingSide`. */
  stallActionCount: (action: any) => 0 | 1 | 2;
  /** Bitmask (0..3) of stalling slots using Protect/Endure in this action on `stallingSide`. */
  stallActionMask?: (action: any) => 0 | 1 | 2 | 3;
  /** True if the action on the opposing (proving) side is eligible for contraction. */
  isOpponentActionEligible: (action: any) => boolean;
  /**
   * Maximum safe target streak K (<= 6) relative to `streak = min(streaks)` given
   * the proving action, all pure self-shift stall actions, and max proof horizon of
   * all non-stall and stall-fail branches. Returns <= streak when PP is insufficient.
   */
  maxSafeStreak: (opponentAction: any, selfShiftActions: any[], maxProofDepth: number) => number;
  /**
   * Inspect a concrete outcome snapshot: returns validity, count (and optional bitmask)
   * of stalling Pokemon that incremented streak, and baseKey when all succeeded.
   */
  inspectOutcome: (snapshot: any) => {valid: boolean; succCount: 0 | 1 | 2; succMask?: 0 | 1 | 2 | 3; baseKey: string} | null;
}

export interface NodeOrderingPrior {
  /** Flattened m × n approximate payoff matrix in [-1, 1] (row-major: i * n + j). */
  payoff: Float32Array;
  /** Per-row ordering score (higher = stronger for P1). */
  rowPrior: Float32Array;
  /** Per-column ordering score (lower = stronger for P2). */
  colPrior: Float32Array;
  /** Approximate Nash mixed strategy for P1. */
  p1Strategy: Float32Array;
  /** Approximate Nash mixed strategy for P2. */
  p2Strategy: Float32Array;
  /** Approximate minimax value in [-1, 1]. */
  value: number;
}

export interface BoundedAdapter {
  // Custom adapters may use primitive state IDs and action IDs.
  snapshotBattle?: (battle: any) => any;
  restoreBattle?: (snapshot: any) => any;
  stateKey?: (snapshot: any) => string;
  monotoneSignature?: (snapshot: any) => MonotoneSignature | null;
  ppSignature?: (snapshot: any) => PpSignature | null;
  jointMonoPpSignature?: (snapshot: any) => JointMonoPpSignature | null;
  protectContractionInfo?: (snapshot: any) => ProtectContractionInfo | null;
  getOrderingPrior?: (
    snapshot: any,
    actions1: readonly (Action | string | number)[],
    actions2: readonly (Action | string | number)[],
  ) => NodeOrderingPrior | null;
  terminalUtility?: (battle: any) => number | null;
  legalActions?: (battle: any, side: number) => (Action | string | number)[];
  createTurnCursor?: (snapshot: any, p1: any, p2: any, options?: any) => BoundedTransitionCursor;
  enumerateTurn: (snapshot: any, p1: any, p2: any, options?: any) => {
    outcomes: (Outcome | MonotoneBoxOutcome)[];
    simulatorRuns?: number;
    cacheHits?: number;
    complete?: boolean;
    equivalentRows?: number[];
    equivalentCols?: number[];
  };
}

export interface BoundedOptions extends SolverOptions {
  tolerance?: number;
  maxSearchMs?: number;
  maxNodes?: number;
  warmStartRoot?: boolean;
  lazyCells?: boolean;
  /** Allow root scheduling hints on eligible positions (default true). */
  enablePrior?: boolean;
  selectionPolicy?: 'auto' | 'security' | 'joint';
  engine?: 'auto' | 'compact' | 'showdown' | 'native';
  /** Worker threads passed to the native solver (positive integer, default 1). */
  threads?: number;
  adapter?: BoundedAdapter;
}

export function createStats() {
  return {
    expandedStates: 0,
    solvedStates: 0,
    discoveredStates: 0,
    transitionCalls: 0,
    simulatorRuns: 0,
    memoHits: 0,
    ppCacheHits: 0,
    backupUpdates: 0,
    expandedCells: 0,
    matrixSolves: 0,
    searchMs: 0,
    prepareMs: 0,
    terminalEnvelopes: 0,
    monotoneUpdates: 0,
    ppBoundUpdates: 0,
    boxSplits: 0,
    equivCellsFilled: 0,
    protectContractions: 0,
    gpuPriorCalls: 0,
    gpuPriorMs: 0,
  };
}

export type BoundedStats = ReturnType<typeof createStats>;

export interface BoundedResult {
  value: number;
  lowerBound: number;
  upperBound: number;
  valueErrorBound: number;
  converged: boolean;
  approximate: boolean;
  isApproximate: boolean;
  exact: boolean;
  stopReason: string | null;
  p1Strategy: StrategyEntry[];
  p2Strategy: StrategyEntry[];
  payoffMatrix: number[][];
  payoffMatrixLower: number[][];
  payoffMatrixUpper: number[][];
  payoffMatrixIntervals: {lowerBound: number; upperBound: number}[][];
  stats: BoundedStats & {nodes: number};
  backend?: 'sync' | 'fallback' | 'worker';
  engine?: 'compact' | 'showdown' | 'custom' | 'native';
}

export interface BoundedOutcome {
  probability: number;
  utility: number | null;
  child: SearchNode | null;
  upperChild?: SearchNode | null;
  split?: ((violatedSide?: 'lower' | 'upper' | 'both') => (Outcome | MonotoneBoxOutcome)[]) | null;
  faintMask?: number;
  lowerReqNoFaintMask?: number;
  lowerReqNoDrain?: boolean;
  upperReqNoFaintMask?: number;
  upperReqNoDrain?: boolean;
  /** Uninterned snapshot for large-matrix lazy leaf interning (concrete outcomes). */
  lazySnapshot?: Snapshot | null;
  /** Uninterned lower/upper corner snapshots for large-matrix lazy box corners. */
  lazyLowerSnapshot?: Snapshot | null;
  lazyUpperSnapshot?: Snapshot | null;
  /** Read-only monotone/PP cached bounds for lazy outcomes/corners (zero SearchNode allocation). */
  lazyLower?: number;
  lazyUpper?: number;
  lazyLowerDepth?: number;
  lazyUpperDepth?: number;
  lazyLowerFaintMask?: number;
  lazyLowerUsedDrain?: boolean;
  lazyUpperFaintMask?: number;
  lazyUpperUsedDrain?: boolean;
  /** Monotone cache of best valid (non-violated) box corner bounds so later dirty corner refinements never regress box bounds. */
  validBoxLower?: number;
  validBoxLowerDepth?: number;
  validBoxLowerFaintMask?: number;
  validBoxLowerUsedDrain?: boolean;
  validBoxUpper?: number;
  validBoxUpperDepth?: number;
  validBoxUpperFaintMask?: number;
  validBoxUpperUsedDrain?: boolean;
}

export interface CellCoord {
  i: number;
  j: number;
  probes: number;
}

export interface BoundedCell {
  weights?: import('../analysis/certificate-math').TransitionWeights;
  cursor?: BoundedTransitionCursor | null;
  remainingProbability?: number;
  outcomes: BoundedOutcome[] | null;
  lower: number;
  upper: number;
  lowerDepth?: number;
  upperDepth?: number;
  lowerFaintMask?: number;
  lowerUsedDrain?: boolean;
  upperFaintMask?: number;
  upperUsedDrain?: boolean;
  probes?: number;
  /** Primary matrix coordinates for this BoundedCell. */
  row?: number;
  col?: number;
  /** True while queued in parent SearchNode.dirtyCells. */
  dirty?: boolean;
  /** Shared matrix positions referencing this exact BoundedCell equivalence class. */
  coords?: CellCoord[];
  /** True when newly attached sibling coordinates need matrix/sum synchronization in _refresh. */
  needsSync?: boolean;
}

export interface MonotoneFrontier2D {
  h1: number;
  h2: number;
  val: number;
  depth: number;
  faintMask: number;
  usedDrain: boolean;
}

export interface MonotoneFrontierND {
  vec: number[];
  val: number;
  depth: number;
  faintMask: number;
  usedDrain: boolean;
}

export interface MonotoneGroup {
  kind: 'h1' | 'h2' | '2d' | 'nd';
  nodes: SearchNode[];
  lowerFrontier: MonotoneFrontier2D[];
  upperFrontier: MonotoneFrontier2D[];
  lowerFrontierNd?: MonotoneFrontierND[];
  upperFrontierNd?: MonotoneFrontierND[];
}

export interface PpGroup {
  nodes: SearchNode[];
}

export interface JointWitness {
  vec: number[];
  pp: number[];
  val: number;
  depth: number;
  faintMask: number;
  usedDrain: boolean;
}

export interface JointLazyWatcher {
  parent: SearchNode;
  cell: BoundedCell;
  outcome: BoundedOutcome;
  /** 0 = concrete lazySnapshot, 1 = lazyLowerSnapshot, 2 = lazyUpperSnapshot */
  kind: 0 | 1 | 2;
  vec: number[];
  pp: number[];
}

export interface JointMonoPpGroup {
  sides: number[];
  bits: number[];
  modes: number[];
  maxPpLossPerTurn: number;
  lowerWitnesses: JointWitness[];
  upperWitnesses: JointWitness[];
  activeNodes: SearchNode[];
  lazyWatchers: JointLazyWatcher[];
}

export interface ExactLazyWatcher {
  parent: SearchNode;
  cell: BoundedCell;
  outcome: BoundedOutcome;
  /** 0 = concrete lazySnapshot, 1 = lazyLowerSnapshot, 2 = lazyUpperSnapshot */
  kind: 0 | 1 | 2;
}

export interface SearchNode {
  key: string;
  snapshot: Snapshot;
  terminal: number | null;
  initialized: boolean;
  actions1: (Action | string | number)[] | null;
  actions2: (Action | string | number)[] | null;
  cells: BoundedCell[][] | null;
  populatedCells?: {i: number; j: number; cell: BoundedCell}[];
  populatedCellCount?: number;
  dirtyCells?: BoundedCell[];
  fullRefreshNeeded?: boolean;
  dirtyRowFlags?: Uint8Array;
  dirtyRowList?: number[];
  dirtyColFlags?: Uint8Array;
  dirtyColList?: number[];
  rowFloor?: Float64Array;
  rowOptFloor?: Float64Array;
  rowLowerSum?: Float64Array;
  colCeil?: Float64Array;
  colOptCeil?: Float64Array;
  colUpperSum?: Float64Array;
  rowOpaqueProbes?: Int32Array;
  colOpaqueProbes?: Int32Array;
  rowStallProbes?: Int32Array;
  colStallProbes?: Int32Array;
  localVisitTurn?: number;
  bestPureRowFloor?: number;
  bestPureColCeil?: number;
  lower: number;
  upper: number;
  lowerDepth: number;
  upperDepth: number;
  lowerFaintMask: number;
  lowerUsedDrain: boolean;
  upperFaintMask: number;
  upperUsedDrain: boolean;
  lowerMatrix: number[][] | null;
  upperMatrix: number[][] | null;
  lowerSolution: MatrixSolution | null;
  upperSolution: MatrixSolution | null;
  parents: Set<SearchNode>;
  parentLinkNodes?: SearchNode[];
  parentLinkCells?: BoundedCell[];
  exactCertified: boolean;
  dirty?: boolean;
  monoGroup?: MonotoneGroup | null;
  monoH1?: number | null;
  monoH2?: number | null;
  monoVec?: number[] | null;
  ppGroup?: PpGroup | null;
  ppVec?: number[] | null;
  ppLossPerTurn?: number;
  jointGroup?: JointMonoPpGroup | null;
  jointVec?: number[] | null;
  jointPp?: number[] | null;
  protectInfo?: ProtectContractionInfo | null;
  orderingPrior?: NodeOrderingPrior | null;
  orderingPriorChecked?: boolean;
}

export interface LazySnapshotBounds {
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
}

export interface CellChildSelection {
  child: SearchNode | null;
  splitOutcomeIndex?: number;
  refreshOnly?: boolean;
  maxSingleScore: number;
}

export interface FrontierSelection {
  node: SearchNode;
  initialize?: boolean;
  i?: number;
  j?: number;
  cell?: BoundedCell;
  splitOutcomeIndex?: number;
  refreshOnly?: boolean;
}

export interface BoundedSearchHost {
  readonly options: Required<Omit<BoundedOptions, 'adapter' | 'maxStates'>>;
  readonly adapter: BoundedAdapter;
  readonly isNativeAdapter: boolean;
  readonly nodes: Map<string, SearchNode>;
  readonly stats: BoundedStats;
  readonly rootNode: SearchNode | null;
  limitReached: boolean;
  stopReason: string | null;
  proofTurn: number;
  monoCornerTurn: number;
  autoJoint: boolean;
  _key(snapshot: Snapshot): string;
  _intern(snapshot: Snapshot, skipTerminal?: boolean): SearchNode | null;
  _refresh(node: SearchNode): boolean;
  _timedOut(): boolean;
  _markCellDirty(node: SearchNode, cell: BoundedCell): void;
  _linkParentCell(child: SearchNode, parent: SearchNode, cell: BoundedCell): void;
  _enqueueParentCells(child: SearchNode, queue: SearchNode[], queued: Set<SearchNode>): void;
  _ensureOrderingPrior(node: SearchNode): NodeOrderingPrior | null;
  _queryLazySnapshot(
    snapshot: Snapshot,
    reqLowerNoFaintMask?: number,
    reqLowerNoDrain?: boolean,
    reqUpperNoFaintMask?: number,
    reqUpperNoDrain?: boolean,
  ): LazySnapshotBounds;
}
