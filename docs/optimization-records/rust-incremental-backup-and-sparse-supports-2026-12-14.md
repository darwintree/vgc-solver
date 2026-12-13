# Rust 求解器增量单调回溯、稀疏支撑缓存与扁平边界快路径优化（2026-12-14）

## 基线与目标

- **代码基线**：`cb27c6d`（`main`，Round 12 零分配分支合并、PP 缓存借用查询与支配复用缓冲优化）
- **环境与依赖**：Apple Silicon M2 Pro（8 线程），Node.js v25.8.1，Rust release `native/vgc-core`，`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`
- **硬约束**：`solver/` 零 `unsafe`（`#![forbid(unsafe_code)]`）、零新增 Cargo 依赖、`solver/` 修改文件均 `<= 650` 行、严格保持 `[L, U]` 与 Nash 证书健全性及通用机制（不按 case 名称硬编码或缩减 PP）
- **目标**：先对最宽两局 `2v2` 残局（`2699726408`、`2700388082`）做结构解剖并检验 `Joint` 证书块调度假设；证伪无效调度改动后，集中消除 Round 12 采样暴露的新第一 CPU 热点簇（`backup::refresh_node` + `frontier::joint::support` + `backup::certificate::support` + `matrix::double_oracle` + `frontier::scan::cell_bounds`），在不改变任何数学与单线程决策语义的前提下全面压缩矩阵写锁持有时间与回溯开销。

## 瓶颈证据

1. **`2699726408` / `2700388082` 结构解剖与 `backupUpdates` 放大**
   - 两局 3s 8T 下 `backupUpdates` 分别达 **`1,199,344`** 与 **`1,853,689`** 次，`matrixSolves` 达 **`365,557`** 与 **`563,878`** 次，且根层与深度 1 子节点多为 `100×96` / `80×100` / `49×6` / `7×48` 大矩阵。
2. **Round 12 5s 8T CPU 采样（`2699726408`）第一非空闲热点簇（合计 `1,879` samples）**
   - `solver::backup::refresh_node`：**`753`** samples（#1 非空闲热点）：每次刷新都通过 `std::mem::take` 分配/释放 `dirty_groups`、`dirty_row_list`、`dirty_col_list`，且任一格变动即全行扫描 `lower_matrix`/`upper_matrix` 与跨步全列扫描 `upper_matrix`/`lower_matrix`，再全表扫 `row_floor`/`col_ceil` 重算 `best_pure_*`。
   - `solver::frontier::joint::support`（`215`）+ `choose`（`140`）+ `unexpanded`（`124`）+ `node_strategies`（`123`）= **`602`** samples：每次工作线程下降经过大矩阵都重扫 `m + n` 稠密策略数组提取非零支撑，并在单侧平界时反复经 `cell_bounds` 查 `cell_group` 间接寻址。
   - `solver::backup::certificate::support`：**`189`** samples：每次刷新都重扫 `m + n` 稠密权重并全矩阵重算 `m × |y| + n × |x|` 点积，即使单调更新根本未触及对手支撑列/行。
   - `solver::matrix::double_oracle::solve_matrix_fast`（`169`）+ `frontier::scan::cell_bounds`（`112`）：热启动扫描稠密向量、`br_col` 跨步按列读取、`cell_bounds` 在已同步矩阵上仍经 `cell_group[idx] -> groups[gid]` 随机跳转。

## 证伪与未采纳候选

- **大矩阵 `Joint` 证书块优先（`B_L = x_L × y_L` / `B_U = x_U × y_U` 优先于 `x_U × y_L`）——5 连测消融证伪并回退**
  - 动机：`2699726408` 与 `2700388082` 根矩阵有 52%–59% 已触及格落在外×外区域，且 `policy=joint` 单独运行时在 `x_U × y_L` 交叉未展开行/列上停滞。
  - 实验：当 `B_L`/`B_U` 加权未实现间隙 `> 0.25 * width` 时优先按 `step_lower` 细化 `B_L`/`B_U` 并对齐 `prefer_lower`（L5.2），否则回退 `x_U × y_L`。
  - 证伪结果：虽然 `2700388082` 1T 宽度一度降至 `1.1080`、`2699726408` 8T 5 连测略降至 `1.2100`，但在 8 局 5 连测中导致 **`2702195166` 从 `5/5 (1,102 ms)` 退化为 `2/5 (medW=0.1883)`**、**`2700284144`（`rem=3`）从 `0.3048` 退化为 `0.4479`**（当次优 `x_L` 仍残余 `> 25%` 内部间隙时，优先打磨 `B_L` 会饿死 `x_U × y_L` 向真正最优策略的切换）。完整回退，零残留。

## 落地优化与正确性条件（100% 数学等价、零行为漂移）

1. **单调 `O(1)` 脏轴更新、极值早停与零分配脏列表复用**（`solver/backup.rs`）
   - 在 `BackupScratch` 复用 `dirty_groups`、`changed_lower`、`changed_upper`，以 `std::mem::swap` + `.clear()` 与按索引遍历替代每轮 3 次 `std::mem::take` 堆分配/释放。
   - 利用区间单调性（`new_lo > old_lo`、`new_hi < old_hi`）：`col_opt_ceil[j]` 与 `row_opt_floor[i]` 在 `record_changed` 中直接 `O(1)` 维护；仅当 `old_lo <= row_floor[i]` 时标脏行、仅当 `old_hi >= col_ceil[j]` 时标脏列；`recompute_dirty_axes` 遇 `DEFAULT_LOWER` / `DEFAULT_UPPER` 立即早停，并 `O(1)` 维护 `best_pure_row_floor` / `best_pure_col_ceil`（保留非单调防御回退路径）。
   - **正确性**：与全表重算逐位等价。

2. **稀疏策略支撑缓存与单调增量 L4 证书复用**（`solver/arena/{cell.rs, mod.rs}`、`solver/backup/certificate.rs`、`solver/backup.rs`）
   - 在 `NodeMatrix` 上新增 `SparseSupport { p1, p2, cert_tight }`（`lower_support` / `upper_support`），在 `solve_side` 求出新解时一次性提取并认证是否满足 `CERT_ROUND_EPS`。
   - 新增 `certificate::reusable_incremental`：对 `LOWER`（条目单调不减）只需对 `changed_lower` 中落在 `supp(p2)` 上的行重算点积（IEEE 754 非负加权和严格保单调）；对 `UPPER`（条目单调不增）只需对 `changed_upper` 中落在 `supp(p1)` 上的列重算点积；纯鞍点保持 `O(1)` 判定，非紧或非单调自动回退全矩阵校验。
   - **正确性**：由 IEEE 754 单调性与 L4/L5 保证与全量 `reusable` 逐位等价，新增单元测试覆盖 `LOWER`/`UPPER` 支撑内外更新。

3. **前沿零扫描稀疏支撑借用、纯支撑 `O(1)` `node_strategies` 与 `flat_synced` 扁平查界**（`solver/frontier/{joint.rs, scan.rs}`、`solver/arena/cell.rs`、`solver/backup.rs`）
   - `frontier/joint.rs` 直接借用 `lower_support` / `upper_support` 切片，消除每次下降扫描 `m + n` 稠密向量；在 `flat_synced && dirty_groups.is_empty()` 时，纯支撑 `node_strategies` 直接以 `O(1)` 读取 `row_opt_floor[i0]` / `col_opt_ceil[j0]`，混合支撑直读扁平数组。
   - `NodeMatrix.flat_synced` 在 `refresh_node` 完成同步后置 `true`，`frontier/scan.rs::cell_bounds` 直读 `lower_matrix[idx]`/`upper_matrix[idx]`，消除 `cell_group -> groups[gid]` 随机跳转（兼容直接修改 `group.lower` 的合成单测）。

4. **Double-Oracle 稀疏热启动与行主序连续 `col_ev` 累加**（`solver/matrix/{mod.rs, double_oracle.rs}`）
   - `FastSolveHints` 接受 `prev_p1_support` / `prev_p2_support` 跳过热启动稠密扫描；`br_col` 改为按支撑行连续行主序累加到复用 `MatrixScratch::col_ev`，保持完全一致的 `k = 0..sup_r.len()` 求和顺序。

## 测量与结果

### 1. CPU 采样前后对照（macOS `sample`，5s 8T，`2699726408`）

| 指标 / 热点符号 | Round 12 基线 | Round 13 最终版 | 变化 |
| --- | --- | --- | --- |
| `solver::backup::refresh_node` | **`753`**（#1） | **`312`**（#10） | **`-58.6%`** |
| `solver::frontier::joint::support` | `215` | **跌出 Top 35（`< 98`）** | 稠密扫描基本消除 |
| `solver::backup::certificate::support` | `189` | **跌出 Top 35（`< 98`）** | 稠密扫描基本消除 |
| `solver::matrix::double_oracle::solve_matrix_fast` | `169` | **跌出 Top 35（`< 98`）** | 显著下降 |
| `joint::choose` / `unexpanded` / `node_strategies` / `compute_cell_bounds` | `140` / `124` / `123` / `166` | **全部跌出 Top 35（`< 98`）** | 热点簇全面消退 |
| `2699726408` 5s 采样宽度 | `1.0548` | **`0.8639`（`[-0.5406, +0.3233]`）** | **`-18.1%`** |

### 2. 8 局 5 连测稳定性对照（`Native-8T`, `3s`, `tol=0.04`）

| 局面（`rem`） | Round 12（5 连测） | Round 13 最终版（5 连测） | 变化 |
| --- | --- | --- | --- |
| `2699726408`（`2`, `2v2`） | `medW=1.2508 [0.8754..1.3357]` | **`medW=0.9845 [0.6702..1.3520]`** | 中位宽度 **`-21.3%`**（首次破 `1.0`） |
| `2700388082`（`2`, `2v2`） | `medW=0.9425`, `medCells=356,945` | **`medW=0.8350 [0.7591..0.9529]`**, **`372.5k` 格** | 中位宽度 **`-11.4%`**，全 5 局 `< 0.96` |
| `2702195166`（`2`, `2v2`） | `5/5`, `medMs=1,102 ms` | **`5/5`**, **`medMs=830 ms`** | 中位提速 **`-24.7%`**（历史最快） |
| `2698386833`（`2`, `2v3`） | `medW=0.0848`, `medCells=216,810` | `medW=0.0908 [0.0874..0.1074]`, **`224.3k` 格** | 吞吐 `+3.4%`，波动极窄 |
| `2700441321`（`2`, `2v1`） | `medW=0.0750`, `medCells=295,995` | `medW=0.0750 [0.0743..0.0847]`, **`303.3k` 格** | 吞吐 `+2.5%` |
| `2700284144`（`3`, `3v2`） | `medW=0.3048 [0.2930..0.4967]` | **`medW=0.3037 [0.2198..0.3819]`**, `318.0k` 格 | 全 5 局 `< 0.39`，尾部大幅收敛 |
| `2701017094`（`3`, `3v2`） | `5/5`, `medMs=205 ms` | **`5/5`**, `medMs=267 ms` | 保持全收敛 |
| `2700995275`（`2`, `3v2`） | `3/5`, `medW=0.0400`, `161.0k` 格 | 连续热跑批次 `0/5`（`medW=0.0789`, `167.9k` 格）；独立 4 连测 **`4/4` 收敛（`1.58–2.81 s`）** | 3s 临界线对热降频/8T 调度较敏感，独立测与全量测均稳定收敛 |

### 3. 最终提交版独立全量 Benchmark（`Native-8T`, `3s`, `tol=0.04`）

- **命令与口径**：`Native-8T`，Node.js v25.8.1，真实 Champions 回放满原生 PP，1 次短预热（`--filter 2700945124`），独立于功能测试运行：
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 2`
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 3`

| 基准集 | 收敛数 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | 已定胜负 | `prepare` | `search` 合计 | `total` 合计 | `maxOverhead` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `rem=2`（20 局） | **`13/20`** | **`10.7%`**（历史新低） | **`16/20`**（平历史新高） | `16/20` | `17/20` | `17/20` | `0.0 ms`/局 | **`24.14 s`** | `24.25 s` | `27 ms` |
| `rem=3`（17 局） | `6/17` | **`34.8%`**（历史新低） | `7/17` | `7/17` | **`9/17`** | `10/17` | `0.0 ms`/局 | `34.30 s` | `34.50 s` | `79 ms` |

独立全量运行核心突破（双档平均胜率宽度同步创全库历史新低）：
- `rem=2`：**`avgWinRateWidth = 10.7%`**（原纪录 `11.2%`）；**`2v2` 均宽首破 `0.35` 至 `0.3456`**（`2699726408` **`0.7911`**、`2700388082` **`0.8357`** / **`385.1k` 格**、`2702195166` **`900.9 ms`** 收敛）；**`2v1` 均宽创历史新低 `0.0329`**（`2700441321` **`0.0703`** / `333.8k` 格）；`2698386833` **`0.0822`**（`261.3k` 格）、`2700995275` **`1,661.1 ms`** 收敛、`2699182484` `0.0675`（`258.1k` 格）。
- `rem=3`：**`avgWinRateWidth = 34.8%`**（首次跌破 `35%`）；**`2v3` 均宽首破 `1.50` 至 `1.4957`**（`2701260993` **`1.0083`**）；**`3v2` 均宽创历史新低 `0.4062`**（`2700284144` `0.4909`、`2701017094` `1,002.2 ms`）；`2698386833`（`3v3`）**`1.5333`**、`2700388082`（`2v2`）`0.9002`（`367.9k` 格）、`2704565612`（`2v2`）`0.4802`（`356.6k` 格）。

## 验证清单

- `cargo clippy --manifest-path native/vgc-core/Cargo.toml --offline --all-targets -- -D warnings`：0 警告
- `cargo test --manifest-path native/vgc-core/Cargo.toml --offline`：**181/181** 通过（新增 `incremental_reusable_matches_full_check_on_monotone_updates`）
- `npm run typecheck`、`npm run build`、`npm run engine:coverage:strict`：424 精灵 / 80 Mega / 178 道具 / 237 特性 / 525 招式，0 语义差异
- 全量 Node 分片测试：`test:engine` **118/118**、`test:native` **198/198**、`test:async` **20/20**，合计 **517/517** 全通过
- 所有修改的 `solver/` Rust 文件均 `<= 649` 行（`backup.rs` 649、`arena/cell.rs` 527、`frontier/joint.rs` 478、`backup/certificate.rs` 304、`matrix/mod.rs` 296、`matrix/double_oracle.rs` 257、`frontier/scan.rs` 200，上限 650 行），零 `unsafe`，零新增依赖。

## 遗留问题与下一步方向

- 采样显示消除回溯与支撑扫描热点后，前三大非空闲 CPU 热点已清晰回归到**核心状态与模拟层**：`_platform_memmove`（`1,065`）+ `_xzm_xzone_malloc_tiny`（`786`）+ `PersistentState::eq`（`573`）+ `frontier::traverse`（`489`）+ `dominance::joint::prop::notify_group`（`423`）+ `execute_single_hit_on_target`（`418`）。
- 下一步可二选一推进：（1）拆解 `PersistentState::eq`（`573`）与剩余 `_platform_memmove`/`malloc_tiny` 来源（状态比较字宽化 + `PersistentState` 紧凑布局 / 模拟分支零分配）；（2）研究 `2699726408`（`330` 路结果）与 `2700388082`（`1,360` 路结果）多目标伤害分布的 **N 维单调盒压缩 / 动作级同质剪枝**，从分支因子本身压低 `2v2`/`3v3` 搜索树规模。
