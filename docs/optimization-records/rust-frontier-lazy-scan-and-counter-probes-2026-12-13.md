# Rust 求解器惰性前沿扫描、零分配子组选择与反探测防饥饿优化（2026-12-13）

## 基线与目标

- **代码基线**：`854f4d8`（`main`，继 `3fd8795` 归档剪枝/GPU 路线至 `archive/pruning-and-gpu` 及 `854f4d8` 完成 `matrix.rs` 拆分与 `dominance/joint/prop.rs` 对称化重构之后）
- **环境与依赖**：Apple Silicon M2 Pro（8 线程），Node.js v25.8.1，Rust release `native/vgc-core`，`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`
- **硬约束**：`solver/` 零 `unsafe`（`#![forbid(unsafe_code)]`）、零新增 Cargo 依赖、修改文件均 `<= 650` 行、不改动规则真值与严格 `[L, U]` / Nash 证书语义
- **目标**：消除 `select_frontier` 中因提前执行 `can_expand_cell` 与堆分配 `FxHashMap` 带来的扫描开销，同时修复大矩阵单边平界（`U = +1.0` 或 `L = -1.0`）下 `choose_direction` 100% 锁死单侧导致的对侧饥饿问题。

## 瓶颈证据

### 1. `select_frontier` 扫描阶段 `can_expand_cell` 与 `child::selector` 堆分配热点

在 `854f4d8` 基线上对 `Native-8T` 3s 搜索进行临时纳秒级分段画像（验证后已完全移除），发现随着 Round 7 消除联合支配写锁竞争后，`select_frontier` 已跃升为 8 核总时间占比 `25%–34%` 的首要热点：
- `2701260993`（`rem=2`, `2v3`, `80×116`）：`select_frontier` 占 `8,196 ms / 24 s`（34%），其中 `readLock` 内遍历占大头。
- `2702195166`（`rem=2`, `2v2`, `48×60`）：`select_frontier` 占 `6,301 ms / 24 s`（26%）。
- 根因定位：
  1. `frontier/security.rs::Axis::response` 与 `frontier/joint.rs::{choose_support, widest_gap}` 在每轮内层循环中**先调用 `can_expand_cell`**（需读取对应 `group` 的所有结果盒、分支指针与 `SeqlockBound` 原子读），再比较 O(1) 标量排名键（`gap`, `endpoint`, `round`, `eff_gap`, `prior`, `danger`, `tie_break`），导致约 90% 根本排不上最优的候选格白白付出昂贵的盒扫描与内存随机访问。
  2. `child/selector.rs::select` 在每次调用时都在堆上分配一个新的 `FxHashMap<(u32, u64), usize>` 用于单调组聚合，而单个结果组通常仅含极少数同族条目。

### 2. 单边平界下被封顶 incumbent 的 100% 单侧饥饿反转

在 `2700388082`（`rem=2` `2v2`）与 `2700284144`（`rem=3` `3v2`）的多次 `8T` 运行中，部分样本会出现 `U = +1.0000` 长时间停滞（`flatU`）。追溯 `frontier/policy.rs::choose_direction` 发现一处反直觉分支反转：
- 当 `U = +1.0`（`at_upper && !at_lower`）且最优纯行 `inc` 仍可能直达 `+1.0`（`r_opt[inc] == +1.0`）时，代码在第 16 轮之后会保留 **25% 上界反探测**（`proof_turn & 3 != 0`）。
- 但当最优纯行 `inc` **已被封顶在 `+1.0` 以下**（`r_opt[inc] < +1.0`，说明 P2 已经证明存在反驳，但 `r_opt[inc] - root_bound.lower > width * 0.5` 仍有收紧空间）时，旧逻辑却返回了 **100% `true`（仅打下界）**，反而比未封顶情形更极端地饿死了本可迅速压低 `U = +1.0` 的上界探测（对称下界同理）。

## 落地优化与正确性条件

1. **Candidate A：惰性 `can_expand_cell` 前沿扫描与零分配 `child::selector` 组聚合**（`native/vgc-core/src/solver/frontier/{security.rs, joint.rs}`、`native/vgc-core/src/solver/child/{scratch.rs, selector.rs}`）
   - 在 `Axis::response`、`joint::choose_support` 与 `joint::widest_gap` 中，先计算全部 O(1) 排名键并判断 `better`；仅当候选格严格优于当前 `best` 时才调用 `can_expand_cell(arena, matrix, i, j)` 验证可展开性。
   - 为 `GroupEntry` 增加预计算 `hash: u64` 字段，将 `child::selector::select` 中的每次堆分配 `FxHashMap` 替换为对复用的 `scratch.groups` 切片进行零分配线性扫描（先比 `hash` 与 `base_id`，命中再复用既有 `GroupEntry`）。
   - **正确性**：完全保持数学等价（L1 / L5）——由于排名关系为全序且 `can_expand_cell` 仅作过滤谓词，跳过排名劣于已通过过滤的 `best` 的候选格绝对不会改变最终选出的 `best`；零分配组聚合产生完全相同的组划分与成员顺序。

2. **Candidate B：单边平界封顶 incumbent 保留 25% 对侧反探测**（`native/vgc-core/src/solver/frontier/policy.rs`）
   - 在 `choose_direction` 的大矩阵 `at_upper && !at_lower`（及对称 `at_lower && !at_upper`）分支中，当 `optimistic` 已被对侧封顶且仍有提升余量（`optimistic - root_bound.lower > (scheduler_width * 0.5).max(FRONTIER_TIE_EPSILON)`）时，前 16 轮聚焦当前侧，第 16 轮之后改为保留 25% 反探测（`proof_turn & 3 != 0` / `== 0`），与未封顶分支保持一致。
   - **正确性**：纯根层探测方向调度策略，不影响矩阵求解、支配传播或 `[L, U]` 证书健全性（L1）。

## 证伪与未采纳候选

1. **无条件 `frz` vs `ok` 异常状态单调支配——健全性分析否决（未实现）**
   - 检查 `2698386833` 残余冰冻支路时发现：P2 持有 `Hypnosis`（睡眠 2–3 回合），而在 Champions 规则中 `frz` 每回合有 25% 解冻率（最多 3 回合）且冰冻期间免疫 `Hypnosis` / `Thunder Wave` / `Will-O-Wisp`；加之己方可能携带 `Guts` / `Marvel Scale` / `Quick Feet` 等异常收益特性，因此 `frz` 并非在所有对局中严格劣于 `ok`。为严守 100% 健全性未落地此项。
2. **`worker.rs` `RefreshOnly` 在 `backup_active` 时的主动让步与 `coalesce = true`——证伪并回退**
   - 实测在 `2700441321` 上导致 `RefreshOnly` 弹跳翻倍（`36.8k → 78.6k`）、`matSolves` 翻倍（`511k → 1.12M`），因为跳过祖先刷新留下了成串半刷新脏节点，反而放大了后续重算。已完整回退。
3. **`arena/cell.rs` + `ops.rs` 对 `(group.row, group.col)` 引入 `CELL_SPLITTING` / `SplitClaimGuard`——证伪并回退**
   - 实测在 `2702195166` 上触发 `30k–34k` 次活锁空转（`noWork 1.17 s → 3.14 s`，展开格数 `203k → 102k`）：折叠等价格 `(i, j) != (group.row, group.col)` 与 0 号线程（`virtual_loss = false`）持续重选正在分裂的组并反复撞回声明锁。已完整回退。

## 测量与结果

- **后端与命令**：`Native-8T`，Node.js v25.8.1，真实 Champions 回放满原生 PP，1 次短预热（`2700945124`），独立于功能测试运行：
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 2`
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 3`

### Candidate A 单独画像消融（临时计时探针，已移除）

- `2702195166`（`rem=2`）：`select_frontier` 耗时 **`6,301 → 3,049 ms`（`-51.6%`）**，`readLock` 等待降 **`-73.7%`**。
- `2701260993`（`rem=2`）：`select_frontier` 耗时 **`8,196 → 4,943 ms`（`-39.7%`）**，`readLock` 降 **`-44.8%`**。
- `2700441321`（`rem=2`）：`select_frontier` 降 **`-29.0%`**。
- `2698386833`（`rem=2`）：`select_frontier` 降 **`-19.5%`**。

### 5 连测稳定性（Candidate A + B，8 个锚点局，`Native-8T`, `3s`, `tol=0.04`）

| 局面 | `rem` | 收敛 / 特性 | 中位宽度 `[min..max]` | 中位耗时 / 展开格数 |
| --- | --- | --- | --- | --- |
| `2700388082`（`2v2`） | `2` | **`flatU = 0/5`**（彻底消除 `U=1.0` 饥饿） | `0.9779 [0.9346..1.0153]` | `310,243` 格 |
| `2700284144`（`3v2`） | `3` | **`flatU = 0/5`**（彻底消除 `U=1.0` 饥饿） | `0.4191 [0.3930..0.5710]` | `288,312` 格 |
| `2700995275`（`3v2`） | `2` | **`5/5` 收敛**（Round 6 `3/5` → Round 7 `4/5` → 本轮 `5/5`） | `0.0400 [0.0399..0.0400]` | 中位 **`2,343 ms`** |
| `2701017094`（`3v2`） | `3` | **`5/5` 收敛** | `<= 0.0400` | 中位 **`296 ms`** |
| `2700392806`（`2v1`） | `3` | **`5/5` 收敛** | `<= 0.0400` | 中位 **`137 ms`** |
| `2698386833`（`2v3`） | `2` | 未收敛 | `0.2113 [0.1530..0.2489]` | `230,514` 格 |
| `2700441321`（`2v1`） | `2` | 未收敛 | `0.0920 [0.0770..0.0938]` | `222,774` 格 |
| `2702195166`（`2v2`） | `2` | 未收敛（方差偏大） | `0.1012 [0.0440..0.1578]` | `270,270` 格（吞吐提升） |

### 最终提交版独立全量 Benchmark（`Native-8T`, `3s`, `tol=0.04`）

| 基准集 | 收敛数 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | 已定胜负 | `prepare` | `search` 合计 | `total` 合计 | `maxOverhead` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `rem=2`（20 局） | `12/20` | `13.5%`（同版前一次全量运行 `11.5%`） | `14/20` | `16/20` | `17/20` | `17/20` | `0.0 ms`/局 | **`26.48 s`**（历史最快） | `26.55 s` | `9 ms` |
| `rem=3`（17 局） | `6/17` | **`35.0%`**（历史最低，Round 7 `38.1%`） | `7/17` | `7/17` | `9/17` | `10/17` | `0.0 ms`/局 | `34.44 s`（前一次 `34.04 s`） | `34.64 s` | `106 ms` |

独立全量运行关键单局亮点：
- `rem=2`：`2700995275`（`3v2`, `120×120`）**`1,896.1 ms` 收敛**、`2698386833`（`2v3`）**`w = 0.1730`**（`230.0k` 格）、`2699182484`（`3v2`）**`w = 0.2359`**（`281.5k` 格）、`2702195166`（`2v2`）**`w = 0.0469`**、`2700388082`（`2v2`）**`[-0.3221, 0.7415]`（`w = 1.0636`）**。注：高方差局 `2699726408` 在此次独立运行中为 `1.3935`（同版前一次全量运行为 `0.9754`），拉高了单次 `rem=2` 平均宽度。
- `rem=3`：**`2700284144`（`3v2`）`[0.4924, 0.8513]`（`w = 0.3589`, `315.2k` 格）**、**`2700388082`（`2v2`）`[-0.3487, 0.6502]`（`w = 0.9989`）**、**`2704411887`（`2v2`, `200×64`）`[-0.9910, -0.2540]`（`w = 0.7371`）**、`2704565612`（`2v2`）`0.2807`、`2700441321`（`2v1`）`0.0858`、`2698386833`（`3v3`）`1.6188`、`2701260993`（`2v3`）`1.1013`；`rem=3` `3v2` 平均宽度降至 **`0.3801`**、`2v2` 降至 **`0.6722`**，推动 `rem=3` 平均胜率宽度创历史新低 **`35.0%`**。

## 验证清单

- `cargo clippy --manifest-path native/vgc-core/Cargo.toml --offline --all-targets -- -D warnings`：0 警告
- `cargo test --manifest-path native/vgc-core/Cargo.toml --offline`：**170/170** 通过（新增 `capped_incumbent_on_flat_opposite_bound_reserves_counter_probes` 双向单测）
- `npm run typecheck`、`npm run build`、`npm run engine:coverage:strict`：424 精灵 / 80 Mega / 178 道具 / 237 特性 / 525 招式，0 语义差异
- 全量 Node 分片测试：`test:engine` **118/118**、`test:native` **198/198**、`test:async` **20/20**（剪枝/GPU 测试已随 `3fd8795` 归档至 `archive/pruning-and-gpu`），合计 **506/506** 全通过
- 修改文件行数核验：`security.rs` 589 行、`joint.rs` 349 行、`policy.rs` 329 行、`scratch.rs` 41 行、`selector.rs` 457 行（均 `<= 650` 行）

## 遗留问题与下一步方向

- `2702195166`（`rem=2` `2v2`）在 `8T` 下吞吐已达 `270k` 格但单次宽度方差较大（`0.0440..0.1578`），`2699726408`（`rem=2` `2v2`）同样受多线程调度波动影响（`0.97..1.39`），下一轮可重点诊断这两局的 8T 路径分叉与根策略收敛稳定性。
- `2700441321`（`2v1`）稳定停留在 `[0.91, 1.00]`（约 4.5% 胜率宽度），瓶颈已从锁竞争转向剩余深层守住/概率尾展开效率。
