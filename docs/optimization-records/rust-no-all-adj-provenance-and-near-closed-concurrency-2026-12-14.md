# Rust 求解器精确 `AllAdjacent` 溯源与近收敛并发防拥挤优化（2026-12-14）

## 基线与目标

- **代码基线**：`6a2f29c`（`main`，Round 15 8T 方差根因修复、常驻工作窃取先验池与单侧纯界防冻结）
- **环境与依赖**：Apple Silicon M2 Pro（8 线程），Node.js v25.8.1，Rust release `native/vgc-core`，`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`
- **硬约束**：`solver/` 零 `unsafe`（`#![forbid(unsafe_code)]`）、零新增 Cargo 依赖、`solver/` 修改文件均 `<= 650` 行、不按 case 名称硬编码或缩减 PP、100% 保持严格 `[L, U]` 与 Nash 证书健全性（L1–L8）
- **目标**：针对五局最接近 3s 收敛线的 `rem=2` 残局（`2699182484`、`2700995275`、`2700441321`、`2698386833`、`2701260993`），从树规模（条件单调盒分裂与守住收缩）及并发调度效率（近收敛单边聚焦与近绑定回应防拥挤）两个维度剖析根因，在 10 局 5 连测严格消融下只保留可复现净收益。

## 瓶颈证据

对五局近收敛 `rem=2` 残局开展节点结构与根矩阵绑定回应 X-Ray 解剖，发现三类真实瓶颈：

1. **双打无后备队友持有 `AllAdjacent`（如 `Earthquake`）导致过度降级为 `SurviveSelf`**
   - 在 `2701260993`（`2v3`，P2 `Garchomp + Sylveon`）与 `2699182484`（`3v2`，P2 `Delphox-Mega + Garchomp`）中，当己方 `alive_bench == 0` 且无吸血/妖精气场/KO 加成时，仅因队友持有 `Earthquake`（`AllAdjacent` 在队友倒下后由 `0.75×` 变为 `1.0×`），搭档便被降级为 `SurviveSelf`（要求搭档整棵证明树不得倒下），在 `2701260993` 引发 `16,919` 次盒分裂。实际上只要己方证明策略未使用 `AllAdjacent` 伤害招式，或搭档未倒下，己方方向单调界即严格成立。
2. **近收敛单边平界仍将 25% 探测浪费在平界败侧**
   - 根矩阵解剖显示 `2700995275`（`L >= 0.90, U = 1.00`）、`2700441321`（`L = 0.929, U = 1.00`）、`2698386833`（`L = -1.00, U = -0.916`）在 3s 尾段均为单边平界近收敛形态。原 `policy::choose_direction` 仅在带 `guide_axes` 强先验时才触发 15/16 `focus_side`，其余情况即使纯 incumbent 已证到距平界 `<= 0.25` 且 `opt` 足以独自收盘，仍在第 16 轮后固定分走 25% 探测到平界败侧；`descend.rs` 的 `Joint` 角点方向选择同样维持 3/4 而非 15/16。
3. **8 线程在近绑定的多个最差回应上发生锁拥挤**
   - 在 `2700995275`、`2699182484`、`2698386833`、`2701260993` 的 `Security::response` 中，多条待收紧的绑定回应端点常相差 `0.001–0.005`（如 `-0.940 / -0.942 / -0.943 / -0.945`）。因排序在 `endpoint` 差 `> 1e-7` 时直接截断，虚拟损失 `in_flight` 仅在严格并列（`< 1e-7`）时生效，导致全部 8 线程挤入同一条最差回应争抢其矩阵锁，相邻仅差 `0.002` 的其余绑定回应完全闲置。

## 证伪与未采纳候选

- **Batch A1：按侧精确化 `has_active_mid_turn_switch` 放宽守住收缩准入——10 局 5 连测消融证伪并回退**
  - 动机：在 `2700995275` 上因 P2 `Basculegion` 有 `Flip Turn`（`alive_bench(1) == 0`）而 P1 有后备（`alive_bench(0) == 1`），原全局判定拒掉了 95% 的 `protect_streak > 0` 节点。
  - 证伪结果：放开准入后约 7k 个宽 `3v2` 节点在每次 `refresh_node` 时反复扫描矩阵并克隆规范化 `PersistentState`，反而使 `2700995275` 吞吐下降约 25%，5 连测由 `5/5 (1,783 ms)` 退化为 `3/5 (2,463–2,610 ms)`，且 `2699182484` 展开格数降约 20%。完整回退。
- **Batch A2 + A3：惰性 `Snow` 准入与容差缩放最短步长守住收缩（`depth_slack = 0.003 / 0.001`）——10 局 5 连测消融证伪并回退**
  - 动机：避免嵌套守住收缩每次固定 `+5` 深度拉爆 `max_safe_streak` 的 PP 门槛，同时放开无冰系存活时的惰性 `Snow`。
  - 证伪结果：`depth_slack = 0.003` 在多层嵌套 `1v1 Kingambit` 链上累积残差；即使收紧到 `0.001`，其防爬升死区仍在 `2700995275` 上抑制了关键二次收缩（`medProt 164 → 68`，`5/5 1,783 ms → 4/5 2,585 ms`）；在 `backup.rs` 加 `width > tol` 守卫则会跳过把 `0.039` 子节点压到 `0.0001`，进一步恶化至 `2/5`。全部干净回退。
- **无上限虚拟损失端点偏移（`0.015 * in_flight`）——10 局 5 连测消融证伪并收窄**
  - 动机：在 `Security::response` 用 `in_flight` 打散 8 线程对绑定回应的拥挤。
  - 证伪结果：`0.015 * in_flight` 虽将 `2700995275` 压至 `1,064 ms (5/5)` 并让 `2699182484` 首次 3s 收敛（`1/5, medW=0.0512`），但 4 线程并发偏移高达 `0.06`，在仅 `0.08` 宽的 `2698386833` 上将线程分流至非绑定回应，导致 `2698386833` 由 `0.0797` 退化至 `0.0995`、并在 `2700388082` 引入 `1.30` 离群。收窄为 `0.002 * in_flight` 且硬封顶 `0.01` 并钳制于 `close_line` 之内后，退化与离群全部消除。

## 落地优化与正确性条件

1. **`AxisMonoMode::NoAllAdjSelf` 精确 `AllAdjacent` 溯源与零开销位打包**（`solver/arena/{mod.rs, node.rs}`、`solver/signatures/{analyzer.rs, analyzer_hp.rs, box_outcome.rs, box_split.rs, keys.rs}`、`solver/backup.rs`、`solver/backup/cell.rs`、`solver/protect/`、`solver/child/selector.rs`、`solver/frontier/scan.rs`、`solver/search/ops{,.rs,/inherit.rs}`、`solver/dominance/`）
   - 复用既有 `u16` `faint_mask` 闲置高位 `ALL_ADJ_P1_BIT = 1 << 14`、`ALL_ADJ_P2_BIT = 1 << 15`；将 `MonotoneAnalyzer::action_flags` 扩展为 `(bool, u16)`，统一记录己方行动的 `Tailwind` 与 `AllAdjacent` 伤害招式（及 `SleepTalk/Copycat/Instruct/Transform` 动态复制招式）位并随 `backup` / `protect` 自动回传。
   - 当己方无后备（`alive_bench == 0`）、无其他非吸血阻断且无对手吸血阻断、仅因存活队友持有 `AllAdjacent` 伤害招式受限时，归类为 `AxisMonoMode::NoAllAdjSelf`：
     - **己方方向界**（P1 `LOWER` / P2 `UPPER`）仅当该精灵倒下 **且** 己方证明树使用了 `AllAdjacent` 伤害招式时才违规（`!((faint & poke_bit) != 0 && (faint & ALL_ADJ_BIT) != 0)`），严格弱于 `SurviveSelf`（永不拒收原 `SurviveSelf` 合法证明）；
     - **对侧方向界**与 `SurviveSelf` 一致保持禁止（因对手在队友倒下后可切换至 `1.0×` `AllAdjacent`）；
     - 将 `NoAllAdjSelf` 所需精灵位打包至既有 `lower_req_no_faint_mask` 高 6 位 / `upper_req_no_faint_mask` 低 6 位，零新增结构体字段，并同步接入 `JointDominance`（`mode == 3`，基数 5 `mode_tag`）及逐轴 `ViolationInfo` 精准盒分裂。
2. **近收敛单边平界 15/16 定向聚焦**（`solver/frontier/{policy.rs, descend.rs}`，纯调度优化）
   - 在大矩阵单边平界且已证宽度 `<= 0.25`、且当前纯 incumbent 的乐观界足以独自闭合根容差时，`policy::choose_direction` 按 `15/16`（无需 rollout 先验）聚焦已证一侧，同时保留 `1/16` 反向心跳；`descend.rs` 的 `Joint` 角点方向在单边平界且 `width <= 0.25` 时同步采用 `15/16`。
3. **封顶式虚拟损失近绑定回应分流**（`solver/frontier/security.rs`，纯 8T 调度优化，1T 逐位不变）
   - 仅当 `large && virtual_loss` 且回应已脱离 `-1.0` 阻塞并低于 `close_line = target - width` 时，将排序端点调整为 `eff_endpoint = (endpoint + (0.002 * in_flight).min(0.01)).min(close_line - eps)`（其中 `in_flight` 含 `CELL_EXPANDING * 2`）。既保留 `O(1)` 提前剪枝与 `1T` 零变化，又将多线程均匀分散至相差 `<= 0.01` 的近绑定未收盘回应且永不溢出到已收盘回应。

## 测量与结果

### 1. 10 局 5 连测稳定性对照（`Native-8T`, `3000 ms`, `tol=0.04`）

| 局面（`rem`, 形态） | Round 15 基线（`6a2f29c`，5 连测） | Round 16 最终版（5 连测） | 变化 |
| --- | --- | --- | --- |
| **`2699182484`**（`2`, `3v2`） | `0/5`, `medW=0.0688 [0.0452..0.0814]` | `0/5`, **`medW=0.0561 [0.0533..0.0626]`** | **`-18.5%` 中位宽度，最差样本优于基线中位** |
| **`2700995275`**（`2`, `3v2`） | `5/5`, `medMs=1,783 ms`（`130.2k` 格） | **`5/5`, `medMs=1,309 ms`（`96.6k` 格）** | **`-26.6%` 耗时，`-25.8%` 格数** |
| `2700441321`（`2`, `2v1`） | `0/5`, `medW=0.0822 [0.0723..0.0900]` | `0/5`, `medW=0.0889 [0.0728..0.0939]` | 持平波动区间 |
| `2698386833`（`2`, `2v3`） | `0/5`, `medW=0.0797 [0.0581..0.0893]` | `0/5`, `medW=0.0852 [0.0609..0.0965]` | 持平（单全量达 `0.0733`） |
| `2701260993`（`2`, `2v3`） | `0/5`, `medW=0.2882`, `111.7k` 格（`16.9k` 分裂） | `0/5`, `medW=0.3158`, **`147.1k` 格（分裂腰斩 `-49%`）** | 吞吐 `+31.7%` |
| **`2699726408`**（`2`, `2v2`） | `0/5`, `medW=0.9864 [0.6827..1.0197]` | `0/5`, **`medW=0.9171 [0.7953..1.1702]`** | **`-7.0%` 中位宽度，零 `>1.30` 离群** |
| `2700388082`（`2`, `2v2`） | `0/5`, `medW=0.7796 [0.6124..0.8057]` | `0/5`, `medW=0.8372 [0.7741..0.9180]` | 零 `>1.0` 离群 |
| `2702195166`（`2`, `2v2`） | `5/5`, `medMs=580 ms` | **`5/5`**, `medMs=666 ms` | 稳定全收敛 |
| **`2700284144`**（`3`, `3v2`） | `0/5`, `medW=0.3350 [0.2028..0.3931]` | `0/5`, **`medW=0.2169 [0.1387..0.2556]`** | **`-35.3%` 中位宽度，最差优于基线中位** |
| **`2701017094`**（`3`, `3v2`） | `5/5`, `medMs=193 ms`（`13.2k` 格） | **`5/5`, `medMs=141 ms`（`10.0k` 格）** | **`-26.9%` 耗时，`-24.2%` 格数** |

### 2. 最终提交版独立全量 Benchmark（`Native-8T`, `3000 ms`, `tol=0.04`）

- **命令与口径**：`Native-8T`，Node.js v25.8.1，真实 Champions 回放满原生 PP，1 次短预热（`--filter 2700945124`），独立于功能测试运行：
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 2`
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 3`

| 基准集 | 收敛数 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | 已定胜负 | `prepare` | `search` 合计 | `total` 合计 | `maxOverhead` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `rem=2`（20 局） | **`13/20`** | `11.1%` | **`16/20`** | `16/20` | **`17/20`** | `17/20` | `0.0 ms`/局 | **`23.59 s`**（历史最快） | **`23.82 s`** | `124 ms` |
| `rem=3`（17 局） | `6/17` | **`33.6%`**（历史新低） | `7/17` | `7/17` | **`9/17`** | `10/17` | `0.0 ms`/局 | **`33.71 s`**（历史最快） | **`33.96 s`** | `153 ms` |

独立全量运行关键数据：
- `rem=2`：**`13/20` 收敛**且 **`totalSearchMs` 刷新历史最快 `23.59 s`**（`2700995275` **`1,226.4 ms` / `92.3k` 格** 收敛、`2698386833` **`0.0733`**、`2699726408` **`0.8142`**、`2699182484` `0.0535` / `285.0k` 格、`2700441321` `0.0743`、`2700388082` 首破 **`408,848` 格**、`3v1` 平均 **`7.5 ms`**）。
- `rem=3`：**平均胜率宽度刷新历史新低 `33.6%`** 且 **`totalSearchMs` 刷新历史最快 `33.71 s`**、`wr<=25%` 升至 `9/17`（`2699182484` **`0.6990`** 较上轮 `-34.0%`、`2704411887` 创新低 **`0.5838`**、`2704565612` **`0.3691`** 较上轮 `-38.7%`、`2700388082` **`0.8116`**）。

## 验证清单

- `cargo clippy --manifest-path native/vgc-core/Cargo.toml --offline --all-targets -- -D warnings`：0 警告
- `cargo test --manifest-path native/vgc-core/Cargo.toml --offline`：**188/188** 通过（新增 3 项单元测试：`no_all_adj_self_classification_and_exact_provenance_gating`、`near_closed_one_sided_root_focuses_15_of_16_turns_on_proven_side`、`capped_virtual_loss_spreads_near_tied_binding_replies_without_spilling_past_close_line`）
- `npm run typecheck`、`npm run build`、`npm run engine:coverage:strict`：424 精灵 / 80 Mega / 178 道具 / 237 特性 / 525 招式，0 语义差异
- 全量 Node 分片测试：`test:engine` **118/118**、`test:native` **198/198**、`test:async` **20/20**，合计 **524/524** 全通过
- 所有 `solver/` Rust 文件均 `<= 645` 行（`backup.rs` 645 行、`subs.rs` 636 行、`ops.rs` 631 行、`security.rs` 520 行），零 `unsafe`，零新增 Cargo 依赖。

## 遗留问题与下一步方向

- `2699182484`（`3v2`, `0.0535`）、`2698386833`（`2v3`, `0.0733`）、`2700441321`（`2v1`, `0.0743`）已紧贴 `0.04` 3s 收敛线：
  - `2700441321` 在 3s 内触发 `1.88M` 次 `backupUpdates` 与 `707k` 次 `matrixSolves`（87% 为 `1v1 Kingambit` 混合纳什 `Sucker Punch`/`Protect` PP 消耗链），下一步可剖析其微小界更新引发的级联 LP 重解与单侧 PP 支配复用上限；
  - `2701260993` 仍存在 `c3`（`Rock Slide` 90% 命中率 `-0.68`）与 `Earthquake` 列之间的双峰选列方差，可进一步分析 `2v3` 根列切换条件。
