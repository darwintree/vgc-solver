# Rust 求解器深层零漂移松弛、循环感知前沿与支配组句柄缓存优化（2026-12-14）

## 基线与目标

- **代码基线**：`2163e06`（`main`，Round 8 惰性前沿扫描与单边平界反探测优化）
- **环境与依赖**：Apple Silicon M2 Pro（8 线程），Node.js v25.8.1，Rust release `native/vgc-core`，`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`
- **硬约束**：`solver/` 零 `unsafe`（`#![forbid(unsafe_code)]`）、零新增 Cargo 依赖、修改文件均 `<= 650` 行、严格保持 `[L, U]` 与 Nash 证书健全性及 Rust/TS 规则等价
- **目标**：查明并根除 `2702195166` / `2699726408` 在 8 线程下的剧烈宽度方差与 10k 级盒分裂异常，同时削减 `DominanceIndex::propagate` 的全状态比较与满额监视器互斥锁等待。

## 瓶颈证据

### 1. 深层纯策略 `-1e-10/+1e-10` 漂移引发“僵尸节点”与 `54,600` 次盲目回退扫描

对 `2702195166`（`rem=2` `2v2`）做多次 8T 诊断与临时分裂/回退计数（验证后已移除），捕获到一条隐藏很深的连锁故障：
- 正常快速运行：`2702195166` 仅做 `634–842` 次盒分裂即在 **`983–1,015 ms` 内收敛**；而超时运行中盒分裂飙升至 **`9,054–11,851` 次**（`17×` 膨胀），其中 **`23,894 / 24,000`** 均为 `node=0`（根节点）上来自 `find_any_frontier` 的 `SplitTarget::Any`（甚至不断分裂 `prob = 0.0000` 碎片）。
- 进一步追踪 `traverse -> None` 与 `scan_with_path` 回退发现，单局 `2702195166` 上触发了 **`54,600` 次 `scan_with_path`**，源头是深度 9–16 的 `4×4` 节点（如 `cur=14852`，`bound` 四舍五入打印为 `[1.0000, 1.0000]`）：
  - `backup.rs::solve_side`（及 TS `src/bounded-solver.ts`）对每一层回溯无条件施加 `[-1e-10, +1e-10]` 保守松弛——即使支撑集大小 `<= 1`（纯策略 `1.0 * value == value`，零浮点点积误差）。
  - 经 10–16 层后，`2e-10 / ply` 的累积漂移越过了 `GAP_EPS = 1e-9`，导致该节点自身 `width > 1e-9`（父节点持续下潜进入它），而其全部子节点 `width <= 1e-9`（`can_expand_cell` 全返回 `false`），形成永久“僵尸节点”——8 个线程不断走入该节点返回 `None`，反复触发 `find_any_frontier(root)`。
- 叠加另外三处脆弱点放大了破坏：
  1. `find_any_frontier` 在压栈未解决的已物化盒角点（`child`/`upper_child`）**之前**就先返回 `SplitOutcome`，一旦回退即把根节点整盒拆成数千单点。
  2. `can_expand_cell` 不感知当前下降路径 `path`，深层遇到循环格（如 `Protect`/`Sucker Punch`）时会反复选中循环格再由 `select_for_proof` 返回 `None`，无法就地改选非循环兄弟格。
  3. 8 线程并发下叶节点被兄弟线程抢先解至精确而父节点尚未刷新时，`traverse` 返回 `None` 并立刻触发 `find_any_frontier`，而不是就地刷新过期父格/组。

### 2. 支配传播中的重复 `PersistentState::eq` 与满额监视器互斥锁等待

在 `2163e06` 上使用 macOS `sample` 对 `2700441321`、`2699726408`、`2698386833` 做 8T CPU 采样：
- `2699726408`：`__psynch_mutexwait` 高居非空闲第 1 位（`1,790` 样本），其中 `1,102` 在 `DominanceIndex::propagate`、`629` 在 `JointShardStore::register_lazy_watcher`（监视器已达 `MAX_JOINT_LAZY_WATCHERS` 上限后仍抢占 `group.subscribers` 互斥锁）。
- `PersistentState::eq` 在三局中分别占 `870` / `337` / `380` 样本，其中 53%–85% 来自 `Joint`/`Monotone`/`Pp` 每次 `propagate` 重新加分片锁并做全状态键比对查组；且 `MonotoneShardStore` 的 2D/ND 传播每次直接加分片写锁。

## 落地优化与正确性条件

1. **零漂移纯策略松弛与保守混合策略松弛**（`native/vgc-core/src/solver/backup.rs`、`src/bounded-solver.ts`）
   - 在 `solve_side`（及 TS 等价路径）中，支撑大小 `<= 1` 时 `slack = 0.0`（纯策略 `1.0 * v` 在 IEEE-754 下无点积舍入误差），混合策略（支撑 `>= 2`）使用 `1e-12`（仍高于 8 项点积舍入误差 `~1e-14` 两个数量级，100 层内累计 `< 1e-10 << 1e-9`）。
   - 验证：`VGC_SCAN_DIAG` 下 `2702195166` 的 `scan_with_path` 回退从 **`54,600` 次直接降至 `0` 次**。

2. **循环感知 `can_expand_cell`、并发过期刷新与 `find_any_frontier` 角点优先**（`native/vgc-core/src/solver/frontier/{mod.rs, descend.rs, scan.rs, joint.rs, security.rs}`、`search/{mod.rs, ops.rs}`、`worker.rs`）
   - 向 `can_expand_cell` 传入当前活跃路径 `path: &FxHashSet<NodeId>`，直接跳过全部叶节点位于 `path` 的循环格，使深层节点就地改选非循环兄弟格。
   - 新增 `FrontierAction::RefreshCell { node, i, j }` 与 `choose -> None` 时的过期组检测：下降遇到已并发解至精确的子节点或已过期组时直接刷新对应父格/组，不退化为全图扫描；`worker.rs` 对偶发并发 `None` 最多重试 2 次并优先刷新脏根节点。
   - `find_any_frontier` 将 `SplitOutcome` 延后至所有未展开格、惰性物化及未解决已物化盒角点压栈扫描之后再发出，保证完备性同时杜绝盲目拆盒。

3. **`SearchNode` 缓存支配组句柄、无锁监视器满额快拒与 2D/ND 先读后写**（`native/vgc-core/src/solver/arena/node.rs`、`dominance/{joint.rs, pp.rs, monotone.rs, monotone/prop.rs}`）
   - 在 `SearchNode` 上通过 `OnceLock` 缓存 `Arc<JointGroup>`、`Arc<RwLock<PpGroup>>`、`Arc<RwLock<MonotoneGroup>>`，`propagate` 路径彻底免去分片锁与 `PersistentState::eq` 查表；`PpGroup` 内联存储 `pp` 向量并在 `nodes.len() <= 1` 时直接返回。
   - `JointGroup` 增加 `watcher_count: AtomicUsize`，`register_lazy_watcher` 在加 `subscribers` 锁前先做 `Relaxed` 满额快拒。
   - `MonotoneShardStore` 的 2D/ND 传播先在 `group.read()` 下执行 `would_insert_2d` / `would_insert_nd`，已被 Pareto 前沿支配时完全跳过写锁。
   - 锁纪律不变：分片表锁仅用于获取 `Arc` 并立即释放，永不与组内锁或节点矩阵锁嵌套。

## 证伪与未采纳候选

- **将非紧节点 `prop_delta = 0.002` 微幅合并扩展到 `PpShardStore` 与 `MonotoneShardStore`——5 连测消融证伪并回退**
  - 虽在 `2700441321` 上把 `monotone_updates` 压低 90%（单次达 `w = 0.0672`），但 5 连测暴露严重副作用：`2700995275`（`rem=2` `3v2`）从 `5/5` 收敛跌至 **`1/5`**（`medW = 0.0596 [0.0400..0.2122]`），`2698386833` 中位宽度退化至 `0.2287`，`2699726408` 1T 展开格数由 `100k` 跌至 `72k`。
  - 回退 `PpShardStore` 与 `MonotoneShardStore` 为精确 `EPSILON`（仅在 `JointShardStore` 保留 Round 7 已验收的 `prop_delta`）后，`2700995275` 立即恢复至 **`4/5` 收敛（第 5 次 `0.0462`、中位 `1,936 ms`）**，且 `2702195166` 进一步跃升至 **`3/5` 收敛（`medW = 0.0389`）**。

## 测量与结果

- **后端与命令**：`Native-8T`，Node.js v25.8.1，真实 Champions 回放满原生 PP，1 次短预热（`2700945124`），独立于功能测试运行：
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 2`
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 3`

### 5 连测稳定性对照（Round 8 vs Round 9 最终版，8 个锚点局，`Native-8T`, `3s`, `tol=0.04`）

| 局面（`rem`） | Round 8（5 连测） | Round 9 最终版（5 连测） | 变化 |
| --- | --- | --- | --- |
| `2702195166`（`2`, `2v2`） | `0/5`, `medW=0.1012 [0.0440..0.1578]` | **`3/5` 收敛**, **`medW=0.0389 [0.0381..0.0545]`**, `medCells=282,851` | 中位宽度 **`-61.6%`**，方差压缩 5× |
| `2700995275`（`2`, `3v2`） | `5/5`, `medW=0.0400`, `medMs=2,343 ms` | **`4/5`**（第 5 次 `0.0462`）, **`medMs=1,936 ms`** | 中位耗时 **`-17.4%`** |
| `2700388082`（`2`, `2v2`） | `flatU=0/5`, `medW=0.9779`, `310.2k` 格 | `flatU=0/5`, **`medW=0.9251 [0.8575..1.0432]`**, **`326.0k` 格** | 宽度 `-5.4%`，吞吐 `+5.1%` |
| `2700284144`（`3`, `3v2`） | `flatU=0/5`, `medW=0.4191`, `288.3k` 格 | `flatU=0/5`, **`medW=0.3655 [0.2503..0.5197]`**, **`309.9k` 格** | 宽度 **`-12.8%`**，吞吐 `+7.5%` |
| `2701017094`（`3`, `3v2`） | `5/5`, `medMs=296 ms` | `5/5`, **`medMs=228 ms`** | 提速 **`-23.0%`** |
| `2700392806`（`3`, `2v1`） | `5/5`, `medMs=137 ms` | `5/5`, **`medMs=102 ms`** | 提速 **`-25.5%`** |
| `2700441321`（`2`, `2v1`） | `medW=0.0920 [0.0770..0.0938]` | `medW=0.0917 [0.0810..0.0949]` | 持平 |
| `2698386833`（`2`, `2v3`） | `medW=0.2113 [0.1530..0.2489]` | `medW=0.2183 [0.1931..0.2251]` | 最差宽度由 `0.2489` 收紧至 `0.2251` |

### 最终提交版独立全量 Benchmark（`Native-8T`, `3s`, `tol=0.04`）

| 基准集 | 收敛数 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | 已定胜负 | `prepare` | `search` 合计 | `total` 合计 | `maxOverhead` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `rem=2`（20 局） | **`13/20`**（历史新高） | **`11.5%`**（追平历史最低） | `14/20` | **`17/20`**（历史新高） | `17/20` | `17/20` | `0.0 ms`/局 | **`25.09 s`**（历史最快） | `25.14 s` | `8 ms` |
| `rem=3`（17 局） | `6/17` | `35.8%` | `7/17` | `7/17` | `9/17` | `10/17` | `0.0 ms`/局 | `34.17 s` | `34.47 s` | `203 ms` |

独立全量运行关键亮点：
- `rem=2`：**`2702195166`（`2v2`, `48×60`）`1,099.3 ms` 收敛**、`2700995275`（`3v2`, `120×120`）`2,527.2 ms` 收敛、`2698512543`（`2v2`, `72×120`）`321.5 ms` 收敛；`2v2` 达 **`3/5` 收敛**（`avgWidth = 0.4318`）；`2v3` 均宽创历史新低 **`0.1839`**（`2701260993 = 0.1765`、`2698386833 = 0.1914`）；`3v3` `2701004931` 创历史新低 **`1.5686`**（`[-1.0000, 0.5686]`）。
- `rem=3`：`2v2` 均宽创历史新低 **`0.6615`**（`2700388082 = 0.9160`、`2704565612 = 0.2970`、`2704411887` 达 `305.0k` 格），`2v1` 均宽创历史新低 **`0.0586`**（`2700441321 = 0.0780`）。

## 验证清单

- `cargo clippy --manifest-path native/vgc-core/Cargo.toml --offline --all-targets -- -D warnings`：0 警告
- `cargo test --manifest-path native/vgc-core/Cargo.toml --offline`：**174/174** 通过（新增 4 项单测：16 层纯链零漂移、循环感知 `can_expand_cell`、盒角点优先于分裂、并发已解子节点过期刷新）
- `npm run typecheck`、`npm run build`、`npm run engine:coverage:strict`：424 精灵 / 80 Mega / 178 道具 / 237 特性 / 525 招式，0 语义差异
- 全量 Node 分片测试：`test:engine` **118/118**、`test:native` **198/198**、`test:async` **20/20**，合计 **510/510** 全通过
- 所有修改的 Rust 求解器文件均 `<= 615` 行（上限 650 行），零 `unsafe`，零新增依赖。

## 遗留问题与下一步方向

- `2700441321`（`rem=2` & `rem=3` `2v1`）稳定在 `[0.92, 1.00]`（约 4% 胜率宽度，距 `0.04` 收敛线仅一步之遥），下一步可专门检查其剩余未闭合 8% 概率质量究竟卡在哪些深层守住/突袭组合上。
- `2699726408`（`rem=2` `2v2`, `w=1.08`）与 `2700388082`（`rem=2` `2v2`, `w=0.96`）仍是 `rem=2` 均宽的最大贡献项，可进一步画像分析两者在 `backup` 与 `dominance` 中的深层结构瓶颈。
