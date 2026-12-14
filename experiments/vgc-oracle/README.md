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

Continue an upper campaign from a version-1 checkpoint, including one from
`ea22784`. A new directory starts from the replay. Add `--import-w10 ./w10.json`
to seed or intersect matching w10 evidence.

```sh
node experiments/vgc-oracle/run.mjs --mode recursive --cases 2700441321_r4 \
  --side upper --checkpoint ./oracle-t5 --budget-ms 30000 --threads 1 \
  --max-depth 3 --max-outcomes 4 --max-widen-outcomes 32 --focus-pairs 2 \
  --dwell-ms 140 --bootstrap-ms 75 --slice-ms 10 \
  --explore-share 0.2 --challenger-cols 1,2,3 --json ./upper.json
```

Use the same directory for a lower coverage sweep over P1 rows 0 and 1.
Omit `--support-rows` to use all legal P1 rows.

```sh
node experiments/vgc-oracle/run.mjs --mode recursive --cases 2700441321_r4 \
  --side lower --support-rows 0,1 --checkpoint ./oracle-t5 --budget-ms 30000 \
  --threads 1 --slice-ms 25 --max-depth 2 --max-outcomes 4 \
  --max-widen-outcomes 32 --json ./lower.json
```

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
  opening another partition requires a certified upper bound below 0.999
  (lower above −0.999 in lower mode) and a direct pair advance on that cell
  in the current direction. A capped pair attempt counts. A bootstrap alone
  does not qualify. Resume preserves direct attempts separately from visits.
- `--focus-pairs 2` selects up to two bottlenecks per matrix for decomposition
  in the current direction. Use `--focus-pairs '0,0;1,2'` to prioritize specific
  zero-based root coordinates. Every open pin is eligible even if earlier
  partitions used up the automatic limit. Uncovered replies take priority
  over pins during a lower sweep.
- `--max-outcomes` (default 8) sets the initial number of distinct canonical
  nonterminal children. `--max-widen-outcomes` (default 32) limits subsequent
  widening. Start at 4 to allow 4 → 8 → 16 → 32. A cap at or below the
  existing size leaves it intact. A campaign can widen saved partitions.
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
  minimum. Every proposed witness receives a full reply scan.
- Recursive `--dwell-ms` defaults to 5000 ms per child visit, including the
  bootstrap. A child with a trivial bound in the requested direction starts
  with a root-focused advance of up to `--bootstrap-ms 2500`. Pair advances
  then share that session, each taking up to `--slice-ms 350`. Both limits
  are clipped to the remaining dwell and campaign budget. A visit ends early
  when the incoming target is settled or there is no useful work. A memory
  or node cap retires the session. A productive capped advance permits one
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

Children are ranked by probability times certified interval width, with
higher probability breaking ties. A visit with no cell or certificate gain
yields to the next child on that edge. When all candidates stall, a direct
parent probe allows another pass. Every third visit can also probe the
parent when unresolved probability exceeds 1%, including unselected paths
and unknown mass inside forced switches. These choices affect scheduling
only. All snapshots go through the same intersection and parent verification.

## Measurement conditions

Measure separately from tests. Record revision, Node and Rust versions, replay,
remaining PP, source generation, prior, thread count, retained-memory limit,
warmups, samples and convergence. The CLI reports preparation (including
resume and native session creation), native advance search and total wall time
in milliseconds. Total includes orchestration, concrete transitions and
checkpoint I/O. The wall budget is cooperative. One native session advances
at a time. `--batch-mib` limits native retained allocations per batch.
In-flight allocations can overshoot before retirement. Process RSS also
includes JS ledgers, transition buffers and runtime overhead.

A historical smoke check before child bootstrapping used 1000 ms, 32 MiB, depth 2 and two outcomes on working tree
`635817b` plus these edits, Node 25.8.1, Rust 1.90.0, native release, one
thread, no prior, zero warmups and one sample per direction. The w10-format
input was generated from a 25 ms native snapshot with a five-column candidate.
Replay PP was unchanged, P1 `[7,12,11,20] [8,11,16,8]` and P2
`[7,16,12,6] [11,8,8,20]`. The second process resumed the first checkpoint.

| Direction | Prepare ms | Native search ms | Total ms | States | Certified interval | Converged |
| --- | ---: | ---: | ---: | ---: | --- | --- |
| Upper | 45.59 | 776.38 | 1056.92 | 13 | [−1, 1] | No |
| Lower | 61.20 | 661.39 | 1060.45 | 22 | [−0.996217367517143, 1] | No |

Both reached decision depth 2 and stopped on budget. Peak native retained
bytes were 33,556,170 and 33,569,704 respectively against 33,554,432 configured.
These samples verify continuation only. They do not establish a speedup.

### Batch 2A continuation check

With the same unchanged Turn 5 PP above, Node 25.8.1 and Rust 1.90.0,
a native release run used one thread, the default prior, 256 MiB, zero
warmups and one sample per direction. The initial checkpoint came from
`ea22784` with `--mode recursive --cases 2700441321_r4 --side upper
--max-outcomes 4 --focus-pairs 2 --budget-ms 250 --threads 1` and a fresh
checkpoint directory. The Batch 2A working tree then ran the upper and
lower commands in [Run and resume](#run-and-resume) with `--budget-ms 3000`
against that directory.

| Run | Prepare ms | Native search ms | Total ms | Certified interval | Converged |
| --- | ---: | ---: | ---: | --- | --- |
| Initial checkpoint | 32.81 | 202.02 | 280.60 | [−1, 1] | No |
| Upper continuation | 48.74 | 2010.94 | 3043.95 | [−1, 1] | No |
| Lower sweep | 69.15 | 2747.28 | 3023.64 | [−0.911549, 1] | No |

The upper run widened two edges and issued 42 challenger probes. The lower
run finished with all 80 columns covered. Both continuations reached depth
1 in this sample. The deterministic battle tests exercise depth 3.
