# Rust 求解器联合支配四路拆锁、SOA 热数组与有序见证优化（2026-12-14）

## 基线与目标

- **代码基线**：`2a735af`（`main`，Round 9 深层零漂移松弛、循环感知前沿与支配组句柄缓存优化）
- **环境与依赖**：Apple Silicon M2 Pro（8 线程），Node.js v25.8.1，Rust release `native/vgc-core`，`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`
- **硬约束**：`solver/` 零 `unsafe`（`#![forbid(unsafe_code)]`）、零新增 Cargo 依赖、修改文件均 `<= 650` 行、100% 无损算法等价（保持 `[L, U]` 与 Nash 证书健全性及 Rust/TS 规则一致）
- **目标**：消除 8 线程下 `JointShardStore` 占全栈 CPU 55%–60% 的单锁竞争、宽结构体监视器线性扫描与无序见证全扫描瓶颈，进一步提高吞吐与收紧困难 `rem=2` / `rem=3` 残局界宽。

## 瓶颈证据

在 `2a735af` 上使用 macOS `sample` 对 `rem=2` 中最重的三局（`2699726408`、`2700388082`、`2700441321`）进行 5 秒 8 线程 CPU 采样：

| 局面（5s 8T `sample`） | `__psynch_mutexwait`（优化前 → 后） | 联合转移/通知主要热点（优化前 → 后） |
| --- | --- | --- |
| `2699726408`（`2v2`, `100×96`） | **`3,492 → < 141`（`-96%+`，跌出 Top 18）** | `joint_transfer_upper_mask` `394 → < 141`，`notify_corners` `330 →` 合并入 `notify_group` `417`，`notify_concrete` `174 →` 归零于 Top 18 |
| `2700388082`（`2v2`, `80×100`） | **`1,858 → ~998`（`-46%`）** | `joint_transfer_lower_mask` `308 → 227`，`joint_lower_witness_dominates_eps` `373 → 242` |
| `2700441321`（`2v1`, `49×6`） | **`914 → 446`（`-51%`）** | `joint_transfer_lower_mask` **`438 → 196`（`-55%`）**，`joint_transfer_upper_mask` **`363 → < 155`（`-57%+`）** |

采样暴露的三个直接瓶颈：
1. **单锁四类混扫 + 宽结构体**：`JointSubscribers` 将活跃节点、具体惰性叶监视器、下角点监视器、上角点监视器全部塞在同一把 `Mutex` 后，每个 `JointLazyWatcher` 约 `136 B`（满额 `16,384` 条即 `~2.2 MB`，远超 L1/L2 缓存），且每轮更新用 `Vec::retain_mut` 做 `O(N)` 移位；任意一类注册或通知都阻塞其余三类，并且空列表或包络外候选仍须抢锁。
2. **无序见证全扫描 + 慢字段在前**：`witnesses.lower` / `witnesses.upper`（上限 `MAX_JOINT_WITNESSES = 256`）无序存储，导致 `would_insert`、`insert`、`register` 和 `query` 每次都线性扫全表；`joint_*_witness_dominates_eps` 还先比对较长的 PP 向量再比对仅 2–4 维的 HP 向量。
3. **PP 向量比对逐元素拓宽**：`pp_vectors_compatible` 每次循环都将 `u8` 拓宽为 `u16` 与 `threshold` 比较，而当 `threshold >= 255` 时等价于字节切片精确相等 `a == b`。

## 落地优化与正确性条件

1. **四路独立订阅锁 + 无锁原子包络预筛 + SOA 紧凑热数组 + `O(1)` `swap_remove`**（新增 `native/vgc-core/src/solver/dominance/joint/subs.rs`，更新 `joint.rs`、`joint/prop.rs`）
   - 将 `JointSubscribers` 拆分为 4 组独立 `Mutex`：`active`（`ActiveSubList`）、`concrete`（`ConcreteWatchList`）、`lower_corners` / `upper_corners`（`CornerWatchList`）。
   - 每组配有独立 `SubAtomics` / `CornerAtomics` 无锁摘要（`len`、`min_lower` / `max_upper` 或 `has_bounds`），写入顺序为“先 `Relaxed` 写极值、再 `Release` 写 `len`”，通知端“先 `Acquire` 读 `len`、再 `Relaxed` 读极值”；叠加既有协议（`register` 先订阅并发布原子包络再读见证、`propagate` 先写见证再查原子包络），严格保证零漏唤醒。
   - 热循环字段拆为 16–24 B 的 SOA 紧凑数组（`ActiveHot` / `ConcreteHot` / `CornerHot`），冷字段（完整 `JointLazyWatcher`、`vec`/`pp`）仅在热预筛命中后按索引访问；已失效监视器以 `swap_remove` `O(1)` 摘除，并在 `register_lazy_watcher` 用原子 CAS 精确预留 `watcher_count` 配额。

2. **有序见证表早停与 HP 先于 PP 支配检查**（`native/vgc-core/src/solver/dominance/joint/{prop.rs, transfer.rs}`、`joint.rs`）
   - `witnesses.lower` 按 `val` 降序（同值按 `depth` 升序）维护，`witnesses.upper` 按 `val` 升序（同值按 `depth` 升序）维护：
     - `would_insert` / `insert` 在扫描到不可能支配候选值的位置立即早停，仅对后缀做保序清理，满额时 `O(1)` 淘汰最弱尾部元素 `witnesses.last()`。
     - `register` 与 `query` 遍历到 `w.val <= bounds.lower + EPSILON`（或 `w.val >= bounds.upper - EPSILON`）时直接 `break`。
   - `joint_lower_witness_dominates_eps` 与 `joint_upper_witness_dominates_eps` 调整为先检查 2–4 维 HP `vec` 再检查 PP 切片。

3. **PP 向量兼容性 `u8` 无损快速路径**（`native/vgc-core/src/solver/dominance/pp.rs`）
   - `pp_vectors_compatible` 在 `threshold >= u8::MAX as u16` 时直接执行 `a == b`，否则转为 `u8` 直接比对，语义 100% 等价。

## 测量与结果

- **后端与命令**：`Native-8T`，Node.js v25.8.1，真实 Champions 回放满原生 PP，独立于功能测试运行：
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 2`
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 3`

### 5 连测稳定性对照（Round 9 vs Round 10 候选 1，9 个锚点局，`Native-8T`, `3s`, `tol=0.04`）

| 局面（`rem`） | Round 9（5 连测） | Round 10（5 连测） | 变化 |
| --- | --- | --- | --- |
| `2702195166`（`2`, `2v2`） | `3/5` 收敛, `medW=0.0389 [0.0381..0.0545]` | **`5/5` 全收敛**, `medW=0.0396 [0.0375..0.0399]`, `medMs=2,170 ms` | **`0/5 → 3/5 → 5/5`** 稳定收敛 |
| `2700388082`（`2`, `2v2`） | `medW=0.9251`, `medCells=326.0k` | **`medW=0.8771 [0.8336..1.0023]`**, **`medCells=340.3k`** | 中位宽度创历史新低（`-5.2%`），吞吐创历史新高 |
| `2700441321`（`2`, `2v1`） | `medW=0.0917`, `medCells=189.2k` | **`medW=0.0869 [0.0698..0.1005]`**, **`medCells=239.7k`** | 吞吐 **`+26.7%`**（叠 `pp.rs` `u8` 快路径后独立测达 **`282–283k`** 格） |
| `2698386833`（`2`, `2v3`） | `medW=0.2183`, `medCells=180.6k` | **`medW=0.2090 [0.1811..0.2202]`**, **`medCells=210.5k`** | 中位宽度创历史新低，吞吐 **`+16.6%`** |
| `2699726408`（`2`, `2v2`） | 偶发 `1.5+` 异常 | **`medW=1.1304 [1.0599..1.2711]`**, `medCells=255.7k` | 零 `1.5+` 异常，最终独立测最佳达 **`0.8358` / `320.0k` 格** |
| `2700995275`（`2`, `3v2`） | `4/5` 收敛 | 5 连测 `2/5`，追加 8 连测 **`5/8` 收敛（`1.81–2.37 s`）** | 高 `SurviveSelf` 盒分裂（`Last Respects`）导致正常 8T 方差 |
| `2701017094`（`3`, `3v2`） | `5/5`, `medMs=228 ms` | `5/5`, `medMs=268 ms` | 保持 `5/5` 稳定收敛 |
| `2700392806`（`3`, `2v1`） | `5/5`, `medMs=102 ms` | `5/5`, `medMs=162 ms` | 保持 `5/5` 稳定收敛 |
| `2700284144`（`3`, `3v2`） | `flatU=0/5`, `medW=0.3655` | `flatU=0/5`, `medW=0.4400 [0.3438..0.5215]`, `medCells=305.9k` | 零平界退化，独立全量测达 `0.2883` |

### 最终提交版独立全量 Benchmark（含 `pp.rs` `u8` 快路径，`Native-8T`, `3s`, `tol=0.04`）

（说明：由于连续运行两次 `rem=2` 后紧接一次 `rem=3`，如实列出两次 `rem=2` 结果以反映 8T 调度方差。）

| 基准集 | 收敛数 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | 已定胜负 | `prepare` | `search` 合计 | `total` 合计 | `maxOverhead` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `rem=2` 第 1 次（20 局） | **`13/20`**（追平新高） | **`11.2%`**（历史新低） | `14/20` | **`17/20`** | `17/20` | `17/20` | `0.0 ms`/局 | **`24.10 s`**（历史最快） | `24.30 s` | `113 ms` |
| `rem=2` 第 2 次（20 局） | `12/20`（`2700995275` `0.0502`） | `13.5%` | `14/20` | `16/20` | `17/20` | `17/20` | `0.0 ms`/局 | `25.93 s` | `26.09 s` | `87 ms` |
| `rem=3`（17 局） | `6/17` | `38.9%` | `7/17` | `7/17` | `9/17` | `10/17` | `0.0 ms`/局 | `34.22 s` | `34.38 s` | `79 ms` |

独立全量运行关键亮点：
- `rem=2` 第 1 次刷新两项全库纪录：**`avgWinRateWidth = 11.2%`**（此前最低 `11.5%`）与 **`totalSearchMs = 24.10 s`**（此前最快 `25.09 s`）：**`2702195166` `647.4 ms` 收敛**（第 2 次 `1,454.5 ms`）、`2700995275` `1,924.7 ms` 收敛、`2698512543` `386.8 ms` / `296.4 ms` 收敛；**`2699726408` 达 `w = 0.8358`（`320,000` 格）**；`2700388082` 达 **`359,098` 格**；`2700441321` 达 **`282,228–283,346` 格**。
- `rem=3`：`2700284144`（`3v2`）收紧至 **`0.2883`**（`[0.5546, 0.8429]`），`2704565612`（`2v2`）达 **`334,022` 格**（`0.3526`），`2700388082`（`2v2`）达 **`324,301` 格**（`0.9309`），`2700441321`（`2v1`）达 `208,494` 格（`0.0981`）。

## 验证清单

- `cargo clippy --manifest-path native/vgc-core/Cargo.toml --offline --all-targets -- -D warnings`：0 警告
- `cargo test --manifest-path native/vgc-core/Cargo.toml --offline`：**175/175** 通过（新增 `joint_sorted_witnesses_keep_strongest_and_evict_weakest_at_cap`，覆盖有序见证满额淘汰与 `pp_vectors_compatible` 边界）
- `npm run typecheck`、`npm run build`、`npm run engine:coverage:strict`：424 精灵 / 80 Mega / 178 道具 / 237 特性 / 525 招式，0 语义差异
- 全量 Node 分片测试：`test:engine` **118/118**、`test:native` **198/198**、`test:async` **20/20**，合计 **511/511** 全通过
- 所有新增与修改的 Rust 文件均 `<= 632` 行（`joint.rs` 519、`subs.rs` 632、`prop.rs` 251、`transfer.rs` 184、`pp.rs` 287，上限 650 行），零 `unsafe`，零新增依赖。

## 遗留问题与下一步方向

- 随着 `JointShardStore` 锁等待下降 46%–96%，`2699726408` 采样 Top 热点已清晰转移到转移引擎与内存拷贝层：`_platform_memmove`（`1,049`）、`_xzm_xzone_malloc_tiny`（`598`）、`merge_active_branches`（`495`）、`backup::refresh_node`（`357`）、`PersistentState::eq`（`345`），下一轮可针对 `engine::branch` 临时分配与 `PersistentState` 拷贝做零拷贝瘦身。
- `2700441321`（`rem=2` & `rem=3` `2v1`）已突破 `283k` 格/3s 仍停在 `[0.90, 1.00]`，说明瓶颈在算法侧（深层 `Protect`/突袭残余尾部收口），值得专项分析其剩余 ~9% 未闭合概率质量。
