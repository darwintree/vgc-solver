# VGC 残局确定性求解器优化与路线证伪记录（Goal A）

- **日期**：2026-12-13
- **代码基线**：`539135c`（`main`）
- **环境**：macOS（Apple M2 Pro），Node.js 24+，Rust `vgc_core` release 构建（零 `unsafe` 求解器、零新增依赖），`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`
- **产品方向（已锁定）**：专注 **VGC 残局精确/可证区间求解器**（`1v1`、`<= 2v2` 与中后期 `3v2`/`2v3`/`3v3`），保持零人类先见偏见、严格数学可靠 `[L, U]` 证书与原生多线程 Rust 性能。

## 1. 被证伪的替代路线（保留结论，避免重复探索）

在推进本轮 Rust 求解器优化前，完成了四项独立证伪实验，均给出明确 `NO-GO`：

1. **纯在线近似纳什 / GPU Rollout / SM-MCTS**：
   - Apple Metal GPU rollout（Arm A，8 局 × 30 种子）`0/8` 达标（`trueGap 35.2–97.3pp`）；精确 Rust 模拟 + 贪心至终局（Arm B）仍有 `trueGap 6.1–34.1pp`；无训练 SM-MCTS（Arm D，至 `3.44M` 次模拟）在混合 `2v2`（`2698512543_r2`）上 `p95Gap = 16.01pp`。
   - 仅当存在准确后续局面估值 oracle（误差 `sigma <= 3pp`）时，自适应偏离采样（Arm C2）才在 `50k` 样本内稳定达标；且在边界胜率局面（如 `99.92%`）即使 `1pp` 噪声也会触发 Winner's Curse。
2. **小规模有监督神经网络价值头（Route B Phase 0）**：
   - 使用 Rust 精确标签采集 `1,637` 局面（严格按对局与物种隔离训练/验证集）；模型虽可区分 `0%/100%` 明显局，但在未见物种的中性 `2v2` 上 `RMSE 33–39pp`（不如 Ridge 基线 `27.1pp`），且将中性 `2v2` 数据扩充 `10×` 无改善；接入精确 `Q*` 混合验证失败（`trueGap 7.7–29.0pp`）。
3. **现有神经动作剪枝器（`tier1-wm-v3`）偏见审计**：
   - 虽未硬编码精灵/招式 ID，但训练流程在 4 处引入人类与启发式先见（Stage 2 使用 216 场人类回放并占主导权重、手工动作类别加权、50% 人类召回率选点、Stage 1 启发式反制池）；在 4 局精确 `Q*` 上将明显失误排入 Top-8 并将纳什招式压至 `#17–#24`。
4. **根动作先验加速上限（Q4 Oracle 天花板实验）**：
   - 即使免费给出精确均衡根动作顺序与支撑（Arm C1/C2），在 8 线程冷启动下 `2698512543_r2` 仅提速 `1.32×`（`218.6 → 165.8 ms`），`2701017094_r3` 提速 `2.27×`（`1125 → 495.5 ms`），`2702195166_r2` 仍需 `7.75 s`（`288k` 格、`3,395` 次盒分裂）。结论：**~95% 成本在后续状态验证、`step_battle_dist` 吞吐与 HP 盒分裂，而非根节点动作排序**。

## 2. 本轮落地改动（Goal A Steps 1–4）

### Step 1：修复回放 HP 颜色后缀解析缺陷并重锚基线
- **问题**：Showdown 回放日志在残血时会带 `[gyr]` 颜色后缀（如 `20/100y`、`50/100g`、`19/100r`），原正则 `/^(\d+)\/(\d+)$/` 匹配失败并将残血精灵误重置为 `100%` 满血（影响 13 场 Champions 回放）。
- **修复**：在 `scripts/vgc-endgame-bench.mjs` 与 `src/pruning/evaluator.ts` 中放宽为 `/^(\d+)\/(\d+)[gyr]?$/` 并校验分母 `> 0`。

### Step 2：定向 HP 盒分裂、请求方向角点归类与父盒有效界继承
- **瓶颈**：双方均有存活后排时，双边场上精灵均处于 `AxisMonoMode::SurviveSelf`（P1 阻断上界、P2 阻断下界）。原分裂逻辑合并双边阻断轴并同时剥离，浪费对面轴的 16 档伤害折叠；且盒分裂后已证父盒有效界未向下传递。
- **实现与关键消融**：
  - `native/vgc-core/src/solver/signatures/box_outcome.rs`：新增 `SplitTarget::{Any, Lower, Upper}` 与 `split_for`，仅剥离阻断目标端点的轴，保持另一侧轴完整。
  - **消融发现**：在混合策略（`Joint`）节点中，`prefer_lower` 每次访问交替翻转；若在 `Joint` 节点启用单边 `SplitTarget`，叠加原 `child/selector.rs` 将缺少请求方向的单侧盒归入 `best_corner`，会导致单侧盒在 `2699726408`（`2v2`）上反复互剥（1T 盒分裂从 `387` 暴涨至 `13,321`）。
  - **修正**：仅在 `SelectionPolicy::Security` 节点传入定向 `SplitTarget::{Lower, Upper}`（`Joint` 保持 `SplitTarget::Any`），并在 `child/selector.rs` 仅将具备当前请求方向（`has_wanted`）的盒归入 `best_corner`；`blocking.len() >= 2` 保持紧凑中位剥离。
  - `native/vgc-core/src/solver/search/ops/inherit.rs` + `backup/cell.rs`：非尾桶子盒与惰性单点继承父盒已验证的 `(value, depth, faint_mask, used_drain)`，严格检查 `req_no_faint_mask` / `req_no_drain` 合法性。

### Step 3：`PokemonState` 布局紧凑化与 `step_battle_dist` 热路径零分配优化
- **瓶颈**：每次 4 招双打回合展开即使无任何残余/接触/道具触发，也会在 `step_battle_impl`、`run_end_of_turn`、`apply_contact_effects`、`move_exec` 与 `finalize_outcomes_dist` 中执行 40+ 次无条件堆 `Vec` / `FxHashMap` 分配。
- **实现与未采纳消融**：
  - **已采纳**：按对齐重排 `PokemonState` 字段减少填充；为 `finalize_outcomes_dist` 增加 `len == 0/1/2` 零 `FxHashMap` 快路径；在 `engine/turn.rs`、`engine/residual.rs`、`engine/effects.rs`、`engine/hit.rs`、`engine/move_exec.rs` 中复用分支缓冲区并前置无副作用守卫，跳过空步骤分配。
  - **未采纳（明确回退）**：将 `SideState.pokemon` 由 `Vec<PokemonState>` 改为内联 `SmallVec<[PokemonState; 4]>` 使 `PersistentState` 体积膨胀 ~6×，导致按值传递 `WorkingBranch` 与缓存局部性受损，1T `2698386833`（`3v3`）吞吐下降 17.4%（`4,605 → 3,804` 节点），故保留 `Vec<PokemonState>`。

### Step 4：默认 `engine: 'auto'` 接入 Rust 原生求解器与无损回退
- `src/native/solve-battle.ts`：新增 `trySolveBattleNative`，依次校验原生 addon 可用性、`canRunInEngine`、非 Champions 对局的 `auditNativeRules` 与 Rust `checkAdmission`，任一不满足返回 `null`。
- `src/bounded-solver.ts`：`BoundedSolver.solve` 在 `engine: 'auto'` 且未启用 `gpuOrderingPrior` 时优先走 Rust 原生求解器，失败或未准入时无缝回退至 `compact` / `showdown`；显式 `engine: 'native'` 保持 fail-closed。
- `src/benchmark.ts`：允许 `--engine native`。

## 3. 性能测量与对照结果

所有性能测量与测试分开运行，采用修复 HP 后缀后的真实全量 Champions VGC 回放集（原生满 PP，单轮冷测，无预热）：

```bash
node scripts/vgc-endgame-bench.mjs --rem 2 --max-ms 3000 --tol 0.04 --engine native --threads 8
node scripts/vgc-endgame-bench.mjs --rem 3 --max-ms 3000 --tol 0.04 --engine native --threads 8
```

### 3.1 确定性单线程（1T，`3000 ms`，`tol=0.04`）吞吐对照

| 局面（形态） | 阶段 | 节点数 | 展开格数 | `equivFill` | `boxSplits` | 区间宽度 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `2699726408`（`rem=2`, `2v2`） | 修复基线（1T） | 4,439 | 47,150 | 53,973 | 387 | 1.9528 |
| `2699726408`（`rem=2`, `2v2`） | Step 2+3（1T） | 3,582 | 39,659 | **120,604** | 1,289 | **1.5728** |
| `2698386833`（`rem=3`, `3v3`） | 修复基线（1T） | 4,217 | 17,779 | 76,264 | 7,249 | 2.0000 |
| `2698386833`（`rem=3`, `3v3`） | Step 2+3（1T） | **4,517** | **19,487** | **82,890** | **6,164** | 2.0000 |
| `2699182484`（`rem=3`, `3v2`） | 修复基线（1T） | 4,983 | 27,568 | 24,550 | 736 | 1.8424 |
| `2699182484`（`rem=3`, `3v2`） | Step 2+3（1T） | **7,421** | **35,463** | **59,962** | 1,082 | **1.5730** |

### 3.2 全量 8 线程（`Native-8T`，`maxSearchMs=3000`，`tol=0.04`，`backend=sync/native`）

| 数据集 | 版本 | 收敛 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | `signCert` | `prepare` | `search` | `total` | `maxOverhead` |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `rem=2`（20 局） | Step 1 修复基线 | 11/20 | 14.7% | 11 | 15 | 17 | 17/20 | 0.0 ms | 27.62 s | 27.70 s | 43 ms |
| `rem=2`（20 局） | Step 2+3 最终 | 11/20 | 15.6% | **12** | 15 | 17 | 17/20 | 0.0 ms | 27.71 s | 27.85 s | 55 ms |
| `rem=3`（17 局） | Step 1 修复基线 | 6/17 | 39.2% | 7 | 7 | 7 | 11/17 | 0.0 ms | 35.20 s | 35.27 s | 60 ms |
| `rem=3`（17 局） | Step 2+3 最终 | 6/17 | **37.9%** | 7 | 7 | **8** | 10/17 | 0.0 ms | 35.69 s | 35.76 s | **12 ms** |

代表性单局变化（`Native-8T`, `3000 ms`）：
- `rem=2`：`2698386833`（`2v3`）宽度 `0.2636 → 0.1739`、`2702195166`（`2v2`）宽度 `0.3001 → 0.1586`、`2701260993`（`2v3`）宽度 `0.4296 → 0.3373`、`2698512543`（`2v2`）收敛耗时 `397.2 → 351.4 ms`、`2699182484`（`3v2`）展开格数 `+20.2%`（`152,736 → 183,576`）。
- `rem=3`：`3v2` 平均宽度 `0.6372 → 0.4773`、`2704565612`（`2v2`）宽度 `0.8074 → 0.3303`、`2704624028`（`3v1`）收敛耗时 `173.6 → 55.0 ms`（`3.16×`）、`2698512543`（`3v3`）展开格数 `+35.9%`（`71,928 → 97,732`）。注：8 线程并发调度在未收敛大矩阵（如 `2699726408`、`2699182484`）上存在单次运行方差，故以 1T 确定性对照 + 全集汇总共同评估。

## 4. 验证记录

- `cd native/vgc-core && cargo clippy --offline --all-targets -- -D warnings && cargo test --offline`：0 警告，**157/157** 通过（含定向 `SurviveSelf` 分裂与父盒有效界继承单测）。
- `npm run typecheck && npm run build && npm run engine:coverage:strict`：通过（`424/424` 精灵、`80/80` Mega、`178/178` 道具、`237/237` 特性、`525/525` 招式，`0` 语义不一致）。
- `npm run test:engine`：**118/118** 通过。
- `npm run test:native`：**231/231** 通过（含 `engine: 'auto'` 路由原生与未准入回退验证）。
- `npm run test:async`：**20/20** 通过。
- 全量合计：**526/526** 通过，0 失败。

## 5. 尚未解决的问题

- `3v3` 同侧双场上精灵同时带有 `SurviveSelf`（例如 `2698386833` 双方群攻命中两只场上精灵）时，单侧仍有 2 条阻断轴（`16 × 16 = 256` 组合），定向分裂仍需逐轴剥离，3s 内难以收敛。
- `rem=2` 中 3 局混合均衡 `2v2`（`2699726408`、`2700388082`、`2702195166`）与 `rem=3` 中 3 局 `3v3` 在 3s 内尚未收敛；后续可重点研究更低分配开销的 `WorkingBranch` 引用传递与同侧双 `SurviveSelf` 盒的更紧无损界。
