# Rust 求解器大矩阵证伪优先加法虚拟损失与联合支配订阅缓存优化（2026-12-13）

## 基线与目标

- **代码基线**：`33e9248`（`main`，Round 6 联合支配拆锁与自适应子矩阵根先验）
- **环境与依赖**：Apple Silicon M2 Pro（8 线程），Node.js v25.8.1，Rust release `native/vgc-core`，`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`
- **硬约束**：`solver/` 零 `unsafe`（`#![forbid(unsafe_code)]`）、零新增 Cargo 依赖、修改文件均 `<= 650` 行、不改动规则真值与严格 `[L, U]` / Nash 证书语义
- **目标**：定位并消除大矩阵 `8T` 搜索中的无效整行展开与高频混合节点上的联合支配锁争用，进一步压缩 `rem=2` / `rem=3` 在 `3s`（`tol=0.04`）内的认证胜率宽度与收敛耗时。

## 瓶颈证据

### 1. 大矩阵 `virtual_loss` 排序反转导致整行垃圾展开

在 `33e9248` 基线上检查 `rem=2` 根矩阵展开分布：
- `2698386833`（`64×80`）：触达 `1,720/5,120` 格，其中 **`23` 条未证整行**（`fullRows=23, proven=0`）
- `2701260993`（`80×116`）：触达 `1,622/9,280` 格，其中 **`13` 条未证整行**（`fullRows=13, proven=0`）
- `2699182484`（`142×64`）：`fullRows=10`、`fullCols=10`

根因位于 `native/vgc-core/src/solver/frontier/security.rs` 的 `Axis::response`：
- 大矩阵（`m * n > 25`）上，0 号试点线程（`virtual_loss = false`）遵循**证伪优先**（`gap < prev.gap`，优先探测窄间隔反驳格以尽快否决劣行）。
- 但 1..7 号并发线程（`virtual_loss = true`）此前按 `score = gap / (1 + in_flight)` **最大化**排序，完全反转了大矩阵的窄间隔优先原则，优先展开 `gap = 2.0` 的未触达垃圾列，而非 `gap = 0.16` 的空闲反驳列。（Round 3 曾尝试直接最小化 `gap / (1 + in_flight)`，导致 `in_flight` 越大分值越低、7 线程全部撞向同一格而证伪回退。）

### 2. 联合支配 `subscribers.lock()` 与微幅边界抖动风暴

对 `Native-8T` 3s 搜索进行临时纳秒级分段计时（验证后已完全移除），发现高频混合 / 少组局面的首要热点已转移至 `JointShardStore::propagate`：
- `2700441321`（`2v1`, `49×6`）：`joint.propagate` 占 8 核总时间 **`17.49 s / 24 s`（73%）**，其中 `subscribers.lock()` 等待 **`11.82 s`**、扫描 **`4.90 s`**；`9,189` 个节点触发 **`218,576` 次见证插入**（占调用 `97.8%`），每次都在锁内遍历 `active_nodes`（随机追 `ChunkedArena` 指针）与 `<= 1,024` 监视器并无条件重建全部 HP 包络。
- `2700388082`（`2v2`, `80×100`）：`joint.propagate` 占 **`12.62 s / 24 s`（53%）**（`subLock = 5.71 s`、`subScan = 5.21 s`）。
- `2699726408`（`2v2`, `100×96`）：`joint.propagate` 占 **`7.34 s / 24 s`（31%）**（`subLock = 3.95 s`、`subScan = 2.94 s`）。
- 此外，`pp.rs::propagate` 与 `monotone.rs` 1D `propagate_1d` 只读组节点列表却持有分片写锁。

## 落地优化与正确性条件

1. **大矩阵证伪优先加法虚拟损失**（`native/vgc-core/src/solver/frontier/security.rs`）
   - 在 `self.large && config.virtual_loss` 时计算 `eff_gap = gap + 2.0 * in_flight + (if expanding { 4.0 } else { 0.0 })` 并最小化 `eff_gap`。
   - 空闲窄反驳格（`eff_gap < 2.0`）严格优于未展开格（`2.0`），同时任何 `in_flight >= 1` 或 `CELL_EXPANDING` 的格（`>= 2.0`）自动退居空闲回应之后，兼顾证伪优先与兄弟线程分流。
   - **正确性**：纯前沿调度排序，不修改收益矩阵或证书逻辑（L1 / L5）。

2. **联合支配活跃节点缓存、条件包络重建、非紧节点微幅合并与只读锁传播**（`native/vgc-core/src/solver/dominance/{joint.rs, joint/prop.rs, joint/transfer.rs, monotone.rs, pp.rs, mod.rs}`、`search/mod.rs`）
   - `JointSubscribers::active_nodes` 改为 `ActiveNodeEntry { id, vec, pp, cached_lower, cached_upper }`，配对维护 `min_active_lower`/`max_active_upper` 与 `active_max_vec`/`active_min_vec`；非命中节点完全在连续缓存内过滤，零 `ChunkedArena` 随机解引用。由于节点界严格单调，缓存界始终保守（`cached_lower <= true_lower`、`cached_upper >= true_upper`），永不漏报真实改进。
   - 仅在实际移除节点或监视器时重建 `max_vec`/`min_vec` 包络，避免每次通知重扫全部监视器。
   - 新增容差缩放见证合并阈值 `prop_delta = (tolerance * 0.05).clamp(0.0, 0.002)`：
     - 仅在源节点仍未收紧（`width > tolerance + EPSILON`）时，允许已覆盖同一/更广目标集合的既有见证在 `prop_delta` 内抑制微幅重播（并在满容 `MAX_JOINT_WITNESSES` 时于读锁阶段同步完成驱逐判定，减少无效写锁）；
     - 一旦源节点达到紧界（`width <= tolerance + EPSILON`）或 `tolerance == 0`（精确求解），自动回落到精确 `EPSILON`，且 Pareto 剪枝本身始终使用精确 `EPSILON`。
     - **正确性**：支配传播为可选加速（L5 / L6），延迟 `< 0.002` 非紧微幅广播仅使同行保持稍宽松的有效界，绝不破坏任何 `[L, U]` 健全性，且 `tolerance == 0` 行为完全不变。
   - `pp.rs::propagate` 与 `monotone.rs` 1D `propagate_1d` 改为 `read_hash` 只读分片锁，并将 `can_lower || can_upper` 前置至加锁前。

## 证伪与未采纳候选

1. **已证行固定提高轮换步长（`probes_per_reply: if focus || proven { 32 } else { 2 }`）——证伪并回退**
   - 虽单次在 `rem=2` 上让 `2702195166` 收敛一次，但在 `rem=3` 上严重拖累混合/次优 incumbent 切换：`avgWinRateWidth` 从 `36.9%` 恶化至 `41.8%`（`2701260993` `1.24 → 1.97`、`2704411887` `0.77 → 1.33`、`2700284144` `0.32 → 0.56`），且 `2700388082` 5 连测退化。已完全回退至 `if focus { 32 } else if proven { 8 } else { 2 }`。
2. **粗粒度 `prop_delta = 0.01`（`tol * 0.25`）——消融后收紧至 `0.002`**
   - 对比 `0.0` / `0.002` / `0.01` 三档消融：`0.0` 无法压制 `1e-4` 微幅抖动风暴（`2700441321` 仅 `60.5k` 格，`rem=2` `avgWinRateWidth = 14.4%`）；`0.01` 在 `rem=2` 达 `12.1%`（`13/20`），但在 `rem=3` `2v3`/`3v2` 延迟了深度 3 的小幅信号（`rem=3` `39.5%`）；最终选定 `0.002`（`tol * 0.05`），兼顾消除微幅风暴与保留 `rem=3` 灵敏度。

## 测量与结果

- **后端与命令**：`Native-8T`，真实 Champions 回放满原生 PP，1 次短预热（`2700945124`），独立于功能测试运行：
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --rem 2 --max-ms 3000 --tol 0.04`
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --rem 3 --max-ms 3000 --tol 0.04`

### 单独消融（仅加法虚拟损失）诊断

- `2698386833`（`rem=2`）：触达格数 `1,720 → 744`（`-57%`），**未证整行 `23 → 0`**。
- `2701260993`（`rem=2`）：触达格数 `1,622 → 391`（`-76%`），**未证整行 `13 → 0`**（`fullCols = 3, proven = 3`）。
- 5 连测：`2700392806`（`rem=3`）5/5 收敛且中位 `229 ms → 113.9 ms`（**2.0×**）；`2701017094`（`rem=3`）5/5 收敛且中位 `267 ms → 227.0 ms`。

### 最终组合版本独立全量 Benchmark（`Native-8T`, `3s`, `tol=0.04`）

| 基准集 | 收敛数 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | 已定胜负 | `prepare` | `search` 合计 | `total` 合计 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `rem=2`（20 局） | `12/20` | **`11.5%`**（历史最低，基线 `14.2–14.6%`） | `14/20` | `16/20` | `17/20` | `17/20` | `0.0 ms`/局 | `27.25 s` | `27.44 s` |
| `rem=3`（17 局） | `6/17` | `38.1%` | `7/17` | `7/17` | `9/17` | `10/17` | `0.0 ms`/局 | **`34.07 s`**（历史最快） | `34.26 s` |

关键单局与 5 连测稳定性亮点（均为 `Native-8T`, `3s`, `tol=0.04`）：
- `2700995275`（`rem=2`, `3v2`, `120×120`）：5 连测 **`4/5` 收敛**，中位 **`2,184 ms`**（`medW = 0.0400 [0.0399..0.0968]`，基线 `3/5` / `2,934 ms`）。
- `2700441321`（`rem=2`, `2v1`, `49×6`）：5 连测 `medW = 0.0814 [0.0769..0.0989]`、`medCells = 200,040`（独立运行最高达 `271.5k` 格、`w = 0.0806`；`joint.propagate` 锁等待降 `-91.5%`）。
- `2700388082`（`rem=2` `2v2`）：独立运行 **`[-0.2461, 0.6081]`（`w = 0.8543`、`317.2k` 格，历史最佳）**；`rem=3` 5 连测中位 `1.1201`（独立运行 `0.9424`、`285.0k` 格）。
- `2702195166`（`rem=2`, `2v2`）：5 连测 `medW = 0.0505`（较仅加法虚拟损失 `0.0663` 进一步收窄）。
- `2698386833`（`rem=3`, `3v3`）：独立运行 **`[-1.0000, 0.6570]`（`w = 1.6570`，历史最佳）**；`rem=2` `2701004931`（`3v3`）**`w = 1.7433`（历史最佳）**。
- `2700392806`（`rem=3`, `2v1`）`137.1 ms YES`、`2704624028`（`rem=3`, `3v1`）`33.1 ms YES`、`2701017094`（`rem=3`, `3v2`）`873.6 ms YES`、`rem=2` `3v2` 平均宽度 **`0.0703`**、`rem=3` `2v2` 平均宽度 **`0.7097`**（均创历史最佳）。

## 验证清单

- `cargo clippy --manifest-path native/vgc-core/Cargo.toml --offline --all-targets -- -D warnings`：0 警告
- `cargo test --manifest-path native/vgc-core/Cargo.toml --offline`：**169/169** 通过（新增大矩阵虚拟损失证伪分流单测与联合支配微幅合并/紧界刷新单测）
- `npm run typecheck`、`npm run build`、`npm run engine:coverage:strict`：424 精灵 / 80 Mega / 178 道具 / 237 特性 / 525 招式，0 语义差异
- 全量 Node 分片测试：`test:engine` **118/118**、`test:native` **231/231**、`test:async` **20/20**，合计 **538/538** 全通过

## 遗留问题与下一步方向

- `2698386833`（`rem=2` `2v3`）的 `col[0]` 仅剩 `8/64` 条 `*, Protect` 行被 `9.59%` 的冰冻（`frz`）状态支路钉在 `-0.74..-0.92`（因 `frz` 与 `ok` 属不同状态键而无法共享单调支配组）；`2701260993`（`rem=2` `2v3`）则被 `10.90%+1.44%` 残血存活支路钉在 `-0.82`。
- `2698386833` / `2701260993` 上 `select_frontier` 占比升至 `21%–29%`（含 `noWork` 展开竞争），下一轮可针对 `select_frontier` 扫描与 `RefreshOnly` 冗余唤醒开展画像优化。
