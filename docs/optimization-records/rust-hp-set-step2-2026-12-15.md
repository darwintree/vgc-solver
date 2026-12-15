# Step 2 · Multi-turn HP sets · 2026-12-15

[Prototype](../../native/vgc-core/src/solver/hp_set/mod.rs) compiled only under `cfg(test)`.
Base `17c9bcc` with the existing local engine and solver edits, Rust 1.90.0, arm64, Node 25.8.1.
The experiment measures two fixed action pairs in `2698386833_r3`. Scores count a draw as half a win.

## Original Step 2 certificate

- [Admission](../../native/vgc-core/src/solver/hp_set/admission.rs) checks native support, living bench and active Pokémon, potential Mega abilities, items, moves and dynamic effects. Native admission rejects alternate forms.
- [Transfer](../../native/vgc-core/src/solver/hp_set/transfer.rs) couples primitive draws at minimum HP. A first divergent KO or berry consumption leaves a witness. Replay disjoint source subsets on any such witness, terminal merge or discarded mass.
- Otherwise actual damage and joint recoil coincide for those draws. Each variable HP translates by its input offset with a final cap. The guard excludes damage after Grassy healing. This argument uses no ordering of game values.
- [Backup](../../native/vgc-core/src/solver/hp_set/backup.rs) retains disjoint proof cuts. For each native branch, integrate the conditional HP factors over those cuts for each distinct source mapping, then minimize. Native joint groups stay separate.
- [Search](../../native/vgc-core/src/solver/hp_set/search.rs) memoizes by full box and depth. It checks up to two P1 actions against every legal reply and recertifies LP weights. Unknown utility is −1. Native probabilities and bounded leaf certificates are trusted inputs. Gain arithmetic rounds outward.

## Original single release run

From `native/vgc-core`, set `HP_SET_FIXTURES` to the supplied directory containing `ctx.bin`, both states and `meta.json`.

```sh
cargo test --release --offline solver::hp_set::validation::validate_cells -- --ignored --nocapture
```

Rust native, seven outer workers, one thread per bounded session, prior off, depth two after the fixed pair.
One sample per cell, zero warmups, 56 s cooperative cutoff within 60 s including checks, no parallel tests.
Exported remaining PP in team order, without overrides

| State | P1 | P2 |
| --- | --- | --- |
| Root | 7/20/20/8 · 16/12/12/8 · 16/11/8/8 | 20/20/12/12 · 16/5/7/16 · 12/18/12/16 |
| T6 | 7/20/20/7 · 15/12/12/8 · 16/11/8/8 | 20/20/11/12 · 16/5/6/16 · 12/18/12/16 |

| Cell | Supplied baseline | Certified utility L | Score (L+1)/2 | Incoming clouds | Boxes | Splits |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| T6 (36,39) → (18,9) | 0.15% | −0.97815660298127294 | 1.092169850936353% | 18 | 2,375 | 1,048 |
| Root (0,42) | 1.68% | −0.98486826208144884 | 0.756586895927558% | 27 | 1,540 | 638 |

| Cell | Prepare (s) | Search incl. checks (s) | Total (s) | Native leaves above −1 / attempted | Tuple checks |
| --- | ---: | ---: | ---: | ---: | ---: |
| T6 | 0.001812792 | 32.185950333 | 32.187763125 | 323 / 752 | 38,850 |
| Root | 0.000900291 | 43.033539250 | 43.034439541 | 335 / 578 | 9,454 |

Box counts include scheduling partitions and per-job memo misses. Splits include sharding and concrete leaf refinement.
Both results are one-sided certificates. Neither establishes convergence or exact game value. Baselines were supplied, with no A/B reruns.

## Original verification and decision

- [Validation](../../native/vgc-core/src/solver/hp_set/validation.rs) matched both native action pairs and discrete successor laws. Three next-turn concrete tuples per cell matched. Explicit tuple sums agreed with each incoming cloud integral within `1e-10`.
- [Synthetic tests](../../native/vgc-core/src/solver/hp_set/tests.rs) checked containment, joint probabilities, conservation and pointwise lower bounds against full discrete Bellman recursion. Full-support gaps were below `1e-10` through terminal play.
- Offline Cargo tests passed 329 with one ignored, then the release test passed separately. All-target Clippy with warnings denied passed. Typecheck, build, strict coverage and Node shards (123 engine, 259 native, 20 async) passed.
- **Hold Step 3 integration.** T6 gained 0.94217 percentage points and Root fell short by 0.92341 points. Incoming 3v2 branches supplied 96.47% and 88.68% of the respective scores. Neither run recorded a memo hit. Test reuse across incoming clouds and reduce refinement to singletons before considering production use.

## Step 2b · Outcome-level lower bounds

Same base, machine, native backend, command, PP, depth, workers and cutoff as above. One cold sample per cell, zero warmups. Each single-thread leaf session enables the prior for scheduling. No production or ABI changes.

- [Transfer](../../native/vgc-core/src/solver/hp_set/transfer.rs) translates surviving, unconsumed minima. For other outcomes, replay the Cartesian product of affected inputs, including every varying axis for merged terminals. Keep the minimum matching mass, consuming each matching key once per replay. Nonterminal keys include all conditional weights. Distinct witness sets have disjoint faint or item flags. Fainted HP stays zero.
- With one possible hit and no earlier threshold, self damage or heal, a maximum-HP KO occurs at the same hit throughout the set. Otherwise products above 64 tuples remain unresolved. Potential recoil-target KOs get zero gain, including ally hits and equal rounded recoil. Admission excludes drain and exact damage readers.
- [Search](../../native/vgc-core/src/solver/hp_set/search.rs) charges unresolved mass utility −1 without renormalizing. It divides lost probability among witness axes and splits the largest mean loss above 12% across cells, up to four times per matrix path. These limits affect scheduling only. Up to six P1 choices include spread attacks and switches. Every P2 reply remains in the security calculation ([L5–L8](../game-theory-lemmas.md)).
- A native leaf uses minimum allied and maximum opposing HP only when every varying axis is unconditional. Otherwise it refines a blocking axis. A forced-switch probe guides sharding only. One per-cell lock-protected table shares full box/depth proofs and concrete corners across jobs. Each incoming law retains its own weights.
- [Bellman checks](../../native/vgc-core/src/solver/hp_set/bellman.rs) enumerate concrete states through terminal play, including simultaneous KOs, retargeting, Brave Bird, Light of Ruin, ally recoil, partial Sitrus and unconditional corners. An interior berry save defeats endpoint-only checks. Dropping the divergent 1/24 crit yields utility 22/24 before rounding guards, even though all inputs win.

| Cell | Utility L | Certified score | 3v3 (pp) | 3v2 (pp) | 3v1 (pp) | Change vs Step 2 (pp) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| T6 (36,39) → (18,9) | −0.98031288279524131 | 0.984355860237934% | 0 | 0.984355860237940 | 0 | −0.107814 |
| Root (0,42) | −0.98379603393612303 | 0.810198303193849% | 0 | 0.724945138341571 | ≈0.085253164852278 | +0.053611 |

Contributions use the team sizes entering the proof, in percentage points of the whole cell. T6 earned 100% from 3v2 and Root earned 89.48%. All other printed groups earned zero. The original Step 2b report omitted 3v1, the only unprinted Root group (two double KOs). Its contribution is the residual. Outward rounding accounts for the last-digit difference on T6. The reporter now lists every observed group. No measurement was repeated.

| Cell | Prepare (s) | Search incl. checks (s) | Total (s) | Boxes | Splits (loss-driven) | Memo hits (other jobs) | Corner handoffs | Positive / attempted leaves |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| T6 | 0.001770167 | 42.230844250 | 42.232614417 | 52,215 | 22,224 (157) | 4,672 (626) | 3,489 | 12,416 / 14,589 |
| Root | 0.001416084 | 41.460961333 | 41.462377417 | 38,702 | 14,915 (66) | 7,098 (1,968) | 3,878 | 3,092 / 9,086 |

The release check matched both native action pairs and three next-turn tuples per cell. Summing 38,850 T6 tuples and 9,454 Root tuples matched all 18 and 27 cloud integrals within `1e-10`. The harness counted 123,965 and 93,857 explored cells. Final `cargo test --offline` passed 340 with one ignored after the reporting test was added. `cargo clippy --offline --all-targets -- -D warnings`, typecheck, build, strict coverage and all three Node shards passed (123 / 259 / 20).

**Step 3 remains a no-go.** Both results are one-sided, unconverged lower bounds. T6 beat the supplied baseline by 0.834356 pp and Root missed by 0.869802 pp. Reuse is measurable, but both 3v3 contributions fell to zero. Total splits increased, mostly outside the matrix loss rule. Before integration, trace which replies stay at −1 and separate conditional leaf refinement from scheduling cuts. One sample cannot isolate the effect of individual changes.
