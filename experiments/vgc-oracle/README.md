# Concrete VGC oracle

Run from the repository root with Node 24+ and the native release build. The
[replay loader](../../scripts/vgc-endgame-bench.mjs) uses `id_rN` for the
position with N recorded turns remaining, including the current turn.
`2700441321_r4` starts at Turn 5.

```sh
npm run build
npm run build:native
cargo build --offline --release --manifest-path native/vgc-core/Cargo.toml --example inspect_partition
node --test experiments/vgc-oracle/*.test.mjs
```

## Run and resume

A directory without a manifest starts a fresh campaign. This example creates
one version-1 checkpoint, records its SHA-256 manifest digest and gives each
direction an independent copy. Run the block from the repository root.
The checks fail if a copy is missing or either run starts fresh.

```sh
(
  set -eu
  work=$(mktemp -d)
  echo "Checkpoint and reports in $work"
  oracle() {
    node experiments/vgc-oracle/run.mjs --mode recursive --cases 2698386833_r3 \
      --threads 1 --batch-mib 256 --max-widen-outcomes 16 "$@"
  }
  oracle --side upper --budget-ms 1000 --checkpoint "$work/seed" --json "$work/seed.json"
  test -s "$work/seed/manifest.json"
  (cd "$work/seed" && shasum -a 256 manifest.json) > "$work/seed.sha256"
  for side in upper lower; do
    cp -R "$work/seed" "$work/$side"
    test -s "$work/$side/manifest.json"
    (cd "$work/$side" && shasum -a 256 -c ../seed.sha256)
    if [ "$side" = upper ]; then
      set -- --max-depth 3 --dwell-ms 8000 --bootstrap-ms 2500 --slice-ms 400 \
        --explore-share 0.1 --challenger-cols 35,31,36 --focus-pairs '36,0;39,0;19,35;15,53;22,35;0,53'
    else
      set -- --max-depth 2 --dwell-ms 4000 --bootstrap-ms 2000 --slice-ms 300 \
        --support-rows 36,38,19,15,0,34,39 --focus-pairs 2
    fi
    oracle --side "$side" --checkpoint "$work/$side" --budget-ms 10000 --json "$work/$side.json" "$@"
    node -e 'const fs = require("node:fs")
      const {results} = JSON.parse(fs.readFileSync(process.argv[1], "utf8"))
      require("node:assert/strict").equal(results[0].resumed, true)' "$work/$side.json"
  done
)
```

## CLI options

- `--checkpoint directory` creates or resumes a version-1 checkpoint.
  `--import-w10 ./w10.json` seeds or intersects matching w10 evidence.
  In lower mode, omit `--support-rows` to use all legal P1 rows.
- The importer accepts `{fingerprint,p1Labels,p2Labels,L,U,y,certifiedLower,certifiedUpper}`.
  The fingerprint is SHA-256 over the original context bytes followed by the
  original state bytes. Both label arrays must be unique within their side and
  exactly match the regenerated native order. The file supplies trusted cell
  evidence. The importer checks shape, range, intersections and weights, then
  recomputes both guarantees independently. Published aggregate values are
  metadata. Importing again intersects the evidence with the saved root.
- The checkpoint is a single-writer directory. Immutable SHA-256 records
  contain original state buffers, ordered action bytes, direct cell evidence,
  witnesses and chance partitions. A versioned manifest is atomically renamed
  after the records are flushed. An interrupted save can leave unused files.
  Recursive campaigns save every 10 seconds between advances and once at exit.
  Resume verifies the digests, context, canonical bytes and action order,
  rechecks witnesses and rebuilds parent cells bottom-up. Native search graphs
  are process-local. Keep the same engine build and replay inputs.
- `--max-depth 2` allows two explicit decision edges beyond the root.
  This is the default. Use `--max-depth 3` for a third decision on deterministic
  or low-fanout edges (at most 1% unresolved mass when descending at depth 2).
  `0` uses direct native search only. A forced 1×1 replacement consumes no
  decision depth. Other replacements and mid-turn choices get their own
  matrices. A decision edge need not advance the turn number. Below the root,
  a trivial requested endpoint (upper ≥ 0.999 or lower ≤ −0.999) starts with
  a root bootstrap. A nontrivial endpoint or saved attempts in this direction
  can seed that step. Decomposition then requires a focused native probe of
  the specific cell in this direction. A capped advance completes its step
  even if the endpoint stays trivial. Running out of time before a call
  completes neither step. Resume keeps direct attempts separate from visits.
  Optional `bootstrapped.upper` and `bootstrapped.lower` flags in each
  state's attempt history remember completed bootstraps. Older v1 manifests
  use the endpoint and prior attempts in that direction.
- `--focus-pairs 2` allows two new partitions per state per invocation.
  Reusing or widening saved partitions leaves that allowance available.
  Use `--focus-pairs '0,0;1,2'` to set the allowance to the number of pins
  and prioritize those distinct zero-based root coordinates. New pins count toward
  the allowance and can open even if it is exhausted. Uncovered replies
  take priority over pins during a lower sweep.
- `--max-raw-leaves 1024` limits automatic initial and widening previews.
  After native stepping and forced replacements, a larger list of playable
  leaves goes directly to native search. The campaign remembers the skip
  for that cell. This saves canonicalization and grouping costs. Native
  stepping still generates the raw distribution. Explicit pins and direct
  calls to `stepPair` default to an unlimited raw count.
- `--max-outcomes` (default 8) sets the initial number of distinct canonical
  nonterminal children. `--max-widen-outcomes` (default 32) limits subsequent
  widening. Start at 4 to allow 4 → 8 → 16 → 32. A cap at or below the
  existing size leaves it intact. A campaign can widen saved partitions.
- The upper root ranks residuals using a multiplier of
  `1 + min(1, 4 * x[i] * y[j])` from the upper LP. Zero-weight replies keep
  their base priority. An extra bonus for unbootstrapped probability mass
  decays with local visits, so a blocked widening cannot hold the queue.
  Use `--upper-hints false` to disable both root hints. `upperHintCalls`
  and `upperHintMs` measure this ranking step.
- `--explore-share` (default 0.2, range 0 to 1) reserves upper root turns
  for direct probes of P2 columns outside the current witness. At 0.2,
  every fifth turn tries a challenger. `--challenger-cols` optionally limits
  this pool to a comma-separated list of zero-based indices. Scores consider
  the current binding P1 rows, known reductions, open width and previous
  attempts. Unused turns return to the incumbent schedule.
- Lower mode considers a column uncovered when every active row has
  `L[i][j] <= -1 + 1e-12`. While any remain, only these root columns get
  work. A focused `lowerAtLeast` probe uses at most 25 ms, targeting −0.98
  or a smaller requested target. A refuting upper endpoint sends the probe
  to another eligible row. If all rows refute that threshold, the best
  remaining upper endpoint can still be tried for coverage. A column with
  no possible improvement stays on the uncovered list. After coverage,
  an LP over the active rows and **all** legal columns identifies the binding
  minimum. With `--lower-diversification true` (default), every fourth
  covered decision tries an alternative. A single
  incumbent cell with at least four attempts also invites an alternative
  after an incumbent turn. Trial mixtures shift 25% to another active row.
  Ranking considers attainable headroom, effort, known fanout, and coverage
  gaps over all columns. It favors the binding minimum, considers replies
  within 0.02 utility and follows new bottlenecks of the trial mixture.
  When the incumbent has no open binding terms, regular turns seek a
  viable witness, including mixtures. Only executed decisions spend turns.
  `--lower-diversification false` disables trial mixtures. The sweep and
  witness search remain active. `lowerDiversificationCalls` and
  `lowerDiversificationMs` measure actual alternative rankings, including
  calls that yield no probe. Every published witness receives a full reply scan.
- Recursive `--dwell-ms` defaults to 5000 ms per child visit, including the
  bootstrap. The initial root-focused advance can use up to
  `--bootstrap-ms 2500`. Pair advances
  then share that session, each taking up to `--slice-ms 350`. Both limits
  are clipped to the remaining dwell and campaign budget. A visit ends early
  when the incoming target is settled or there is no useful work. A memory
  or node cap retires the session. A requested endpoint gain permits one
  restart within the visit. The report counts `bootstraps`, `childAdvances`
  (including bootstraps) and `childSessions`.
- Upper milestones are −0.02, −0.04, −0.10, −0.20, −0.30, −0.34 and −0.40
  in P1 utility.
  Lower probes start at −0.98. Override with decreasing upper or increasing
  lower targets, for example `--targets=-0.9,-0.7,-0.5` for lower.
  `--tolerance` controls root convergence (default 0.04). Meeting all
  milestones, refuting a milestone and exhausting the budget are distinct
  from convergence. `--json path` writes an invocation report.
- `widenings` counts successful replacements at all depths. `challengerProbes`
  counts actual root challenger advances. `uncoveredCols` lists remaining
  P2 indices in lower mode. `rootGainPerSec` is the improvement in the
  requested certified endpoint since preparation, divided by total wall
  seconds. Each entry in `rootEdges` gives the `row,col` id, child count,
  materialized and unresolved mass, and the intersected cell lower and upper
  endpoints.
- Other modes are `baseline`, `fresh-cell`, `col-batch` and `adaptive`.
  In these modes `--support-rows` is a count. Adaptive `--support-cols`
  controls initial exploration speed. Support can grow beyond that count.

## Certificate and scheduling rules

Each playable ledger is identified by context fingerprint and full native
canonical bytes. The canonical hash is diagnostic. Stepping uses the original
state and the two encoded session actions. A terminal contributes its entire
probability at utility −1, 0 or +1. Nested forced switches retain conditional
weights. Explicit remaining mass, deferred subnormals and unselected successors
stay unknown. Each partition checks total mass within 1e-9 and encloses the
outward raw sum, normalized expectation and incomplete-batch reserve where
applicable. See [certificate arithmetic](../../src/analysis/certificate-math.ts).

Selection sums binary64 path products exactly by full canonical identity
before ranking. Ties use the canonical bytes. The lexicographically smallest
original buffer represents a newly selected key. The proof retains each
conditional factor. On resume, every previous child keeps its ledger and
original stepping buffer. A replacement must conserve each conditional
total, terminal weights, native remaining mass and subnormal reserve.
Only deferred mass can fund new children. Outcomes pointing to the parent
or any ancestor remain unresolved. The graph checks the resulting ancestor
intersections before publishing the replacement. A save commits the new
set of records together by replacing the manifest.

`terminalMass`, `materializedMass` (playable children) and `unresolvedMass`
are disjoint raw path totals rounded up independently for reporting.
`weightedContribution(states, side)` is the outward chance endpoint,
including the adverse reserve. `attainableImprovement(states, side)`
measures the maximum endpoint movement from closing existing children
to their opposite bounds while keeping that reserve adverse.

If those children cannot reach the requested cell threshold, the scheduler
checks how much more mass the cap would expose. It doubles the child count
when it can recover at least 10% of the unresolved tail or enough mass
to span the remaining shortfall at full utility width. Otherwise it probes the parent
directly. These estimates only schedule work.

Custom session factories passed to `runRecursive` must be trusted sources of
evidence. Their snapshots must include the matching canonical `key`. Any
supplied `fingerprint` must match the original context and state buffers.
Each snapshot intersects every cell, including incidental improvements.
Crossing evidence is rejected. The LP proposes witnesses. BigInt-directed
expectations verify P2 against every row of U and P1 against every column of L.
The scheduler uses all positive incumbent weights and explores new actions.
For an upper target T, a row requests `(T - U_others) / w_j` from its cell,
then the partition requests `(T_cell - U_others) / p_k` from a child. Deficits
beyond one term's capacity are distributed by weighted open width. Lower
requests use L and the opposite direction. Thresholds belong to the incoming
request. Shared children propagate their verified interval to all parents.
Only a fresh full-reply scan can certify a milestone. Pair goals compare
published endpoints exactly. A refuted goal can reuse its native session.

### Child service and telemetry

Each parent state, cell and direction has its own selection clock. A first
pass prefers the heaviest eligible child still needing a bootstrap. Otherwise
the score is `min(capacity, deficit) / (sqrt(1 + epochs) * (1 + ineffective))`,
where capacity is probability times certified width. Every fourth child turn
serves the least recently selected eligible sibling. Widening preserves each
retained child's history. An ineffective round yields a direct parent probe.
Every third visit can also probe the parent when unresolved mass exceeds 1%.

`runRecursive` returns an in-memory `campaign` map keyed by state, with
`cells` keyed by `row,col` and `records` keyed by child. The invocation
fixes the direction. Each completed epoch includes the native time spent
below that edge. Only a decrease in certified U or increase in certified L
in the requested direction resets the ineffective streak. Shared states
reuse bootstrap work across parents. Thresholds and service counters stay
local to the request and edge respectively. The checkpoint format stays at v1.

The JSON report groups native advances by `funnel[depth].root` (bootstrap)
and `funnel[depth].pair`. Each bucket counts `attempts`, `nativeSearchMs`,
`satisfied`, `refuted`, `timedOut`, `memoryLimited`, `nodeLimited` (native `max_nodes`)
and `stalled`.
`matrixChanged` counts advances with any cell change. The directional
counters `requestedEndpointImproved`, `parentEndpointImproved` and
`rootEndpointImproved` compare the selected state, its immediate parent
when present, and the campaign root before and after propagation.
`refutationSamples` describes the first 20 refutations, including the pair,
threshold, pre/post interval, incoming target, pre-advance weight (zero for
challengers), incoming probability, capacity and elapsed native time.
Timeouts and refutations remain retryable. A refutation triggers fresh
residuals. An unchanged hard cap or genuine stall blocks that direct probe
until evidence changes or a partition opens or widens. Once the round
exhausts eligible probes and expansions, the campaign reports
`reason: "stalled"`. `openings`, `fanoutSkips` and `alternativeProbes` count
new partitions, deferred previews and direct alternative probes respectively.

The wall budget is cooperative. `prepareMs` includes checkpoint loading and
session creation. `nativeSearchMs` counts native advances. `totalMs` also
includes orchestration, concrete transitions and checkpoint writes.
`--batch-mib` limits native retained allocations per batch. In-flight
allocations can overshoot before retirement. Process RSS also includes JS
ledgers, transition buffers and runtime overhead.
