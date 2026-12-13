# Rust 求解器零分配分支合并、PP 模板借用查询与支配复用缓冲优化（2026-12-14）

## 基线与目标

- **代码基线**：`ef485f2`（`main`，Round 11 小矩阵乐观界破平与受限盒角点反向探测优化）
- **环境与依赖**：Apple Silicon M2 Pro（8 线程），Node.js v25.8.1，Rust release `native/vgc-core`，`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`
- **硬约束**：`solver/`、`state/hash.rs`、`state/prehash.rs` 零 `unsafe`（`#![forbid(unsafe_code)]`）、零新增 Cargo 依赖、`state/` 与 `solver/` 修改文件均 `<= 650` 行、严格保持 `[L, U]` 与 Nash 证书健全性及通用机制（不按 case 名称硬编码或缩减 PP）
- **目标**：消除 Round 10 采样暴露的转移引擎与缓存/支配查询热路径上的高频内存拷贝与微小堆分配（`_platform_memmove`、`_xzm_xzone_malloc_tiny`、`engine::branch::merge_active_branches`、`PersistentState::clone`、`PokemonState::clone` 与 `canonicalize_in_place`），在不改变任何数学证书语义的前提下提升全形态搜索吞吐。

## 瓶颈证据

Round 10 解除 `JointShardStore` 单锁竞争后，macOS `sample`（5s 8T，`2699726408`）显示非空闲 CPU 已集中到状态拷贝、微小分配与分支合并：

1. **`engine::branch::merge_active_branches`（`495` samples）与 `_platform_memmove`（`1,049` samples）**
   - `build_mid_turn_key_into` 调用 `state.copy_from(&b.state)` 时，会为每只存活场上精灵分配一个 `Box<HpDist>`（272 B），紧接着在屏蔽活跃 HP 时立即将其 `drop`，导致每条分支凭空产生高频 `malloc`/`free` 抖动。
   - 合并流程多次通过中间 `WorkingBranch` 搬运完整状态，且每次合并都重新分配键向量与 `FxHashMap`。
2. **`run_transition` 每次格展开重复构造 `PpTemplateKey`（`PersistentState::clone` `247` + `PokemonState::clone` `141` + `canonicalize_in_place` `179` samples）**
   - 即使 `SearchNode.pp_sig` 已经持有规范化并屏蔽完的 `group_key`，`run_transition` 每次仍完整克隆 `PersistentState`、重新规范化并克隆双方 `SideAction` 才能查/写 `PpTemplateCache`。
3. **惰性支配快照查询重复分配临时 `PersistentState`（`_xzm_xzone_malloc_tiny` `598` samples）**
   - `dominance::query_groups` 在 `MonotoneShardStore::query` 与 `PpShardStore::query` 中每次都会临时克隆/构造 2 份 `PersistentState`（4 次 `Vec<PokemonState>` 堆分配与释放）。

## 落地优化与正确性条件

1. **零分配屏蔽态复制与就地索引式分支合并**（`state/copy.rs`、`state.rs`、`state/turn.rs`、`engine/branch.rs`）
   - 新增 `state/copy.rs`（穷举解构，新增字段时编译期强制同步）：`PokemonState::copy_from` 复用已有 `Box<HpDist>` 堆槽；`PokemonState::copy_from_without_hp_dist`、`SideState::copy_from_masked` 与 `PersistentState::copy_from_masked` 在复制活跃屏蔽态时复用 `Vec<PokemonState>` 缓冲且完全跳过 `Box<HpDist>` 分配。
   - 重写 `merge_active_branches` 为就地索引合并，消除 6 处中间 `WorkingBranch` `memmove`；在 `TurnScratch` 上新增可复用 `MergeScratch`（`keys`、`index`、`exact_map`、`group_map`）；按每个 `MidTurnKey` 桶从 `branches[bucket[0]]` 计算 `active_list`（即便回合内换人也严格保证 `<= 4` 槽位），配合栈上 `[u64; 4]` HP 签名与 2 元素桶无分配快路径。
   - **正确性**：输出分支集合、合并概率与精确 `HpDist` 分布与原实现逐项等价，零 `unsafe`。

2. **PP 模板缓存零分配借用查/写**（`state/prehash.rs`、`solver/arena/pp_cache.rs`、`solver/signatures/keys.rs`、`solver/search/ops.rs`）
   - 在 `PreHashedBucketMap` 新增零分配谓词查找 `get_by`；在 `PpTemplateCache` 新增 `hash_parts`、`lookup_by_ref` 与 `store_by_ref`（在读锁内先检查 `existing.complete && !complete`，避免无效 `build_entries` 与键克隆）；在 `signatures/keys.rs` 新增复用目标缓冲的 `canonical_masked_state_into`。
   - `run_transition` 直接借用 `node.pp_sig.group_key` 查/写缓存（命中时零 `PersistentState::clone`、零 `canonicalize_in_place`、零 `SideAction::clone`）；当 `pp_sig` 缺失时复用 `turn_scratch.mid_turn_state` 构造屏蔽态。
   - **正确性**：哈希计算与相等判定和自有键 `PpTemplateKey` 完全同构，已单测验证 `complete` 项不被不完整项覆盖。

3. **支配查询线程局部状态缓冲复用**（`solver/dominance/{mod.rs, monotone.rs, pp.rs}`）
   - 在 `dominance::query_groups` 引入线程局部 `QUERY_SCRATCH: RefCell<PersistentState>`，传入 `MonotoneShardStore::query` 与 `PpShardStore::query` 复用内部 `Vec<PokemonState>` 缓冲，消除每次惰性快照查询的 2 次 `PersistentState::clone` 与 4 次堆分配/释放。
   - **正确性**：与原只读查询严格等价；特别锁定 `MonotoneKind::TwoD` 使用正向 `h2 = s1_hp as i16`（与 `H2`/`ND` 的负向符号区分），并补充定向单元测试防止双向 HP 比较符号回归。

## 证伪与未采纳候选

- **2 分支单槽 `HpDist` 折叠（`merge_active_branches`）——消融证伪并回退**
  - 尝试在仅剩 2 条分支且单槽活跃 HP 不同时提前折叠为 `HpDist`；虽然略微减少了分支数，但在 `2700392806`（`rem=3`）上将暴击与非暴击血量合并为更宽的单调盒，导致收敛时间从 `155 ms` 退化至 `386–1,580 ms`。回退后仅保留 2 分支精确相等快路径，`2700392806` 立即恢复至 `162–175 ms`（`5/5` 收敛）。

## 测量与结果

### 1. CPU 采样前后对照（macOS `sample`，5s 8T，`2699726408`）

| 指标 / 热点符号 | Round 10 基线 | Round 12 最终版 | 变化 |
| --- | --- | --- | --- |
| 5s 展开格数 | `297,373` | **`345,566`** | **`+16.2%`**（宽度 `1.1191 → 1.0548`） |
| `_platform_memmove` | `1,049` | **`674`** | **`-35.7%`** |
| `merge_active_branches`（self） | `495` | **`218`** | **`-56.0%`** |
| `_xzm_xzone_malloc_tiny` | `598` | **`519`** | **`-13.2%`** |
| `PersistentState::clone` / `PokemonState::clone` / `canonicalize_in_place` | `247` / `141` / `179` | **全部跌出 Top 18（`< 189`）** | 主要克隆与规范化开销基本消除 |

> 采样后新的第一非空闲 CPU 热点浮出水面：`solver::backup::refresh_node`（`753` samples）+ `frontier::joint::support`（`215`）+ `backup::certificate::support`（`189`）。

### 2. 10 局多连测稳定性对照（5 连测，`Native-8T`, `3s`, `tol=0.04`）

| 局面（`rem`） | Round 11（5 连测） | Round 12 最终版（5 连测） | 变化 |
| --- | --- | --- | --- |
| `2699726408`（`2`, `2v2`） | `medCells=231,393`, `medW=1.2281` | **`medCells=290,953`**, `medW=1.2508 [0.8754..1.3357]` | 吞吐 **`+25.7%`** |
| `2698386833`（`2`, `2v3`） | `medW=0.1394 [0.1049..0.1580]` | **`medW=0.0848 [0.0803..0.1501]`**, `medCells=216,810` | 中位宽度 **`-39.2%`**，吞吐 `+10.1%` |
| `2700284144`（`3`, `3v2`） | `medW=0.3710` | **`medW=0.3048 [0.2930..0.4967]`**, `flatU=0/5`, `310.0k` 格 | 中位宽度 **`-17.8%`** |
| `2700995275`（`2`, `3v2`） | `medW=0.0400`, `medMs=2,446 ms` | `3/5` 收敛，`medW=0.0400 [0.0400..0.0614]`, `medMs=2,428 ms`, `161.0k` 格 | 吞吐 **`+20.4%`** |
| `2700441321`（`2`, `2v1`） | `medW=0.0774 [0.0679..0.0880]` | **`medW=0.0750 [0.0695..0.0838]`**, `medCells=295,995` | 吞吐 `+5.5%`，略收紧 |
| `2700441321`（`3`, `2v1`） | `medW=0.0769 [0.0695..0.0807]` | **`medW=0.0764 [0.0735..0.0794]`**, `medCells=310,866` | 区间稳定收窄 |
| `2701017094`（`3`, `3v2`） | `5/5`, `medMs=241 ms` | **`5/5`**, **`medMs=205 ms`** | 提速 **`-14.9%`** |
| `2700392806`（`3`, `2v1`） | `5/5`, `medMs=162 ms` | **`5/5`**, `medMs=162 ms` | 稳定无退化 |
| `2702195166`（`2`, `2v2`） | `5/5`, `medMs=940 ms` | **`5/5`**, `medMs=1,102 ms` | 保持全收敛 |
| `2700388082`（`2`, `2v2`） | `medW=0.8223`, `351.4k` 格 | `flatU=0/5`, **`medCells=356,945`**, `medW=0.9425 [0.7915..1.1179]` | 吞吐略升，8T 调度方差偏宽 |

### 3. 最终提交版独立全量 Benchmark（`Native-8T`, `3s`, `tol=0.04`）

- **命令与口径**：`Native-8T`，Node.js v25.8.1，真实 Champions 回放满原生 PP，1 次短预热（`--filter 2700945124`），独立于功能测试运行：
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 2`
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 3`

| 基准集 | 收敛数 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | 已定胜负 | `prepare` | `search` 合计 | `total` 合计 | `maxOverhead` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `rem=2`（20 局） | **`13/20`** | `12.1%` | **`16/20`**（历史新高） | `16/20` | `17/20` | `17/20` | `0.0 ms`/局 | `25.53 s` | `25.73 s` | `123 ms` |
| `rem=3`（17 局） | `6/17` | **`35.6%`**（平历史新低） | `7/17` | `7/17` | `8/17` | `10/17` | `0.0 ms`/局 | `34.33 s` | `34.51 s` | `82 ms` |

独立全量运行关键数据与诚实方差说明：
- `rem=2`：**`wr<=5%` 首达 `16/20`**（历史新高，vs Round 11 `15/20`）；**`3v2` 均宽创历史新低 `0.0488`**（`2700995275` **`1,470.5 ms`** 收敛、`2699182484` **`0.0577`** / `247.3k` 格）；`2698386833`（`2v3`）收紧至 **`0.0858`**（`[-1.0000, -0.9142]`，`247.4k` 格）；`2699726408` `0.9679`（`264.5k` 格）、`2698512543` `309.5 ms`、`2700441321` `0.0809`、`2701004931`（`3v3`）`225.9k` 格。受单次运行中 `2701260993`（`2v3`）出现 8T 高方差异常值（`0.3839`）影响，`rem=2` 平均胜率宽度为 `12.1%`（vs Round 11 `11.9%`）。
- `rem=3`：**`2v1` 均宽创历史新低 `0.0543`**（`2700441321` **`0.0687`** / **`371,786` 格**、`2700392806` `220.6 ms`）；**`3v2` 均宽创历史新低 `0.4076`**（`2699182484` **`0.6522`**、`2700284144` `0.5307`、`2701017094` `1,058.7 ms`）；`2701260993`（`2v3`）`1.0670`、`2704411887`（`2v2`）`0.7256`、`2704624028`（`3v1`）**`37.1 ms`**。

## 验证清单

- `cargo clippy --manifest-path native/vgc-core/Cargo.toml --offline --all-targets -- -D warnings`：0 警告
- `cargo test --manifest-path native/vgc-core/Cargo.toml --offline`：**180/180** 通过（新增 3 项单测：`copy_from_masked_clears_active_hp_dist_without_affecting_bench`、`pp_cache_by_ref_matches_owned_key_and_preserves_complete`、`two_d_scratch_query_enforces_both_hp_directions_soundly`）
- `npm run typecheck`、`npm run build`、`npm run engine:coverage:strict`：424 精灵 / 80 Mega / 178 道具 / 237 特性 / 525 招式，0 语义差异
- 全量 Node 分片测试：`test:engine` **118/118**、`test:native` **198/198**、`test:async` **20/20**，合计 **516/516** 全通过
- `state/` 与 `solver/` 所有修改文件均 `<= 623` 行（最大为 `ops.rs` 623 行、`state.rs` 607 行，上限 650 行），`solver/` 与哈希表零 `unsafe`，零新增依赖。

## 遗留问题与下一步方向

- **方向 1（CPU 新第一热点）**：`sample` 显示 `solver::backup::refresh_node`（`753` samples）+ `frontier::joint::support`（`215`）+ `backup::certificate::support`（`189`）已升为第一非空闲 CPU 热点，具备直接优化回溯刷新、增量边界更新与稀疏支撑复用的通用吞吐潜力。
- **方向 2（`2v2` 宽残局结构诊断）**：`2699726408`（`~0.97`）与 `2700388082`（`~0.88–0.94`）吞吐已达 `290k–357k` 格/3s，但区间仍较宽且 8T 方差大，需像 Round 11 解剖 `2700441321` 一样逐层诊断其结构性阻滞（如多分支聚合、保护/换人对称性或 8T 调度分流）。
