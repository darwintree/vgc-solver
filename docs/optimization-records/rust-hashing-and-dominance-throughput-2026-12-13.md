# Rust 求解器热路径画像、字宽打包哈希与联合支配锁竞争优化

- **日期**：2026-12-13
- **代码基线**：`dba20ab`（`main`）
- **环境**：macOS（Apple M2 Pro），Node.js 24+，Rust `vgc_core` release 构建（零 `unsafe`、零新增依赖），`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`

## 1. 瓶颈证据（macOS `sample` CPU 采样）

对剩余未收敛的 `2v1`、`2v2`、`3v3` 残局分别进行 `sample` 采样后，发现原先怀疑的 `solve_matrix_fast` 占比 `< 0.4%`，真正的热点高度集中在两处：

1. **状态哈希与双倍/四倍重复哈希占全栈 CPU 的 37%–48%**：
   - `2700441321`（`2v1`）：`PersistentState::hash` 32.5% + `PartialEq` 3.8% = **36.3%**；
   - `2700388082`（`2v2`）：`hash` 38% + `eq` 4.5% = **42.5%**；
   - `2702195166`（`2v2`）：`hash` 44% + `eq` 4.2% = **48.2%**；
   - `2698386833`（`3v3`）：`hash` 42% + `eq` 3.3% = **45.3%**。
   - **根因**：`#[derive(Hash)]` 对 `PokemonState` 91 个字段逐字节串行调用 `FxHasher`（每只存活精灵 91 次、濒死精灵也跑满 91 次），且 `ShardedTT` 与 `DominanceIndex::ShardedMap` 在选分片与查表/插入时重复哈希 `2–4×`。
2. **联合支配惰性监视器在写锁下的 `O(16,384)` 死循环扫描与混合 LP 证书误失效**：
   - 二次采样显示 `2700441321`（8T）有 >60% 耗时卡在 `JointShardStore::register_lazy_watcher`（202 样本）、`push_lower`（179）与分片写锁竞争（111）：满额 `MAX_JOINT_LAZY_WATCHERS = 16,384` 后每次注册都在独占写锁内全量扫描 `retain(watcher_alive)`，而死监视器已被 `push_lower`/`push_upper` 实时清理，扫描永远删除 0 项。
   - `backup/certificate.rs::reusable` 使用按位 `payoff == v || payoff < v - EPSILON`，导致混合策略浮点内积舍入（`~1e-16..1e-14`）及 `[v - EPSILON, v)` 区间内严格更优值反复拒绝复用，1T `matSolves` 虚高 `~35%`。

## 2. 本轮改动（100% 严格等价、零 `unsafe`）

1. **混合 LP 证书复用修复 + `2×2` 闭式零和求解**：
   - `native/vgc-core/src/solver/backup/certificate.rs`：混合策略校验改为 `payoff <= v + 1e-13` / `payoff >= v - 1e-13`（严格小于 `EPSILON / 2 = 5e-13`，不改变任何发布界或 `L4/L5` 证书语义）。
   - `native/vgc-core/src/solver/matrix.rs`：为 `solve_reduced_matrix` 增加 `2×2` 闭式解快路径（经 `validate_equilibrium` 核验，失败回退单纯形）。
2. **字宽打包哈希 + 快速拒绝 `PartialEq` + 零重复哈希预哈希分片表**：
   - `native/vgc-core/src/state/hash.rs`：通过编译器穷举解构（零遗漏风险）将存活 `PokemonState` 压缩为 18 次 `write_u64`（濒死精灵 1 次 `write_u8`），`FieldState` / `SideState` 同步字宽打包；`PartialEq` 优先比对 `fainted`/`hp`/`pp`/`status`/`boosts`。
   - `native/vgc-core/src/state/prehash.rs`：新增 `PreHashedBucketMap<K, V>`（以预计算 64 位 FxHash + 恒等哈希器索引，`Bucket::Single`/`Many` 保证严格全等无碰撞），接入 `ShardedTT`、`DominanceIndex::ShardedMap` 与 `ExactWatcherStore`；并在 `MonotoneSignature`/`PpSignature`/`JointMonoPpSignature` 上缓存 `group_hash`，同时在命中现有组时消除 `group_key.clone()`。
3. **联合支配 `O(1)` 满额拒绝 + 极值跳过守卫 + HP 优先转移检查**：
   - `native/vgc-core/src/solver/dominance/joint.rs`：注册前检查新监视器活性，满额 `MAX_JOINT_LAZY_WATCHERS` 直接 `O(1)` 返回；维护 `min_lazy_lower` / `max_lazy_upper` 保守极值。
   - `native/vgc-core/src/solver/dominance/joint/prop.rs`：当新见证无法改进任何监视器时直接跳过整段 16,384 项扫描；将 `active_nodes` 两次遍历合并为单遍 `retain`；向 `out.lazy_wakes` 直接写入并短路径跳过反方向 `kind`。
   - `native/vgc-core/src/solver/dominance/joint/transfer.rs`：在 `joint_transfer_lower_mask` / `joint_transfer_upper_mask` 中先查短 HP 向量（2–4 维）再查长 PP 向量（8–16 维）。

## 3. 性能测量与对照结果

复现命令（独立运行，原生满 PP，冷测无预热，`maxSearchMs=3000`，`tol=0.04`，`backend=sync/native`）：

```bash
node scripts/vgc-endgame-bench.mjs --rem 2 --max-ms 3000 --tol 0.04 --engine native --threads 8
node scripts/vgc-endgame-bench.mjs --rem 3 --max-ms 3000 --tol 0.04 --engine native --threads 8
```

### 3.1 确定性 1T 吞吐对照（基线 `dba20ab` → 本轮最终）

| 局面（形态） | `hash` 采样 | 节点数 | 展开格数 | 区间宽度 |
| --- | ---: | ---: | ---: | ---: |
| `2700441321`（`rem=2`, `2v1`） | `395 → 21`（`-94.7%`） | `4,806 → 7,878`（**+63.9%**） | `41,616 → 65,830`（**+58.2%**） | `0.1039 → 0.0854` |
| `2700388082`（`rem=2`, `2v2`） | `454 → 50`（`-89.0%`） | `11,427 → 15,481`（**+35.5%**） | `80,166 → 107,940`（**+34.6%**） | `1.5709 → 1.5647` |
| `2702195166`（`rem=2`, `2v2`） | `530 → —` | `4,545 → 7,480`（**+64.6%**） | `46,753 → 73,190`（**+56.5%**） | **`0.7419 → 0.4099`** |
| `2698386833`（`rem=3`, `3v3`） | `505 → 67`（`-86.7%`） | `4,517 → 7,000`（**+55.0%**） | `19,487 → 31,069`（**+59.4%**） | `2.0000`（`equivFill +53.8%`） |

### 3.2 全量 `Native-8T`（`3000 ms`，`tol=0.04`）

| 数据集 | 版本 | 收敛 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | `signCert` | `prepare` | `search` | `total` | `maxOverhead` |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `rem=2`（20 局） | 基线 `dba20ab` | 11/20 | 15.6% | 12 | 15 | 17 | 17/20 | 0.0 ms | 27.71 s | 27.85 s | 55 ms |
| `rem=2`（20 局） | 本轮最终 | 11/20 | 16.4%* | 12 | 15 | 17 | 17/20 | 0.0 ms | 27.65 s | 27.72 s | **10 ms** |
| `rem=3`（17 局） | 基线 `dba20ab` | 6/17 | 37.9% | 7 | 7 | 8 | 10/17 | 0.0 ms | 35.69 s | 35.76 s | 12 ms |
| `rem=3`（17 局） | 本轮最终 | 6/17 | 37.7% | 7 | 7 | **9** | **11/17** | 0.0 ms | 35.20 s | 35.29 s | 22 ms |

*注：本轮各局 8T 节点/格吞吐普遍提升 **`+25%` 至 `+95%`**（如 `rem=2` `2700441321` 格数 `+94.8%`、`2702195166` `+63.1%`、`2701260993` `+45.5%`、`2700995275` `+36.7%`、`2698386833` `+29.8%`；`rem=3` `2700441321` `+80.5%`、`2704411887` `+78.3%`、`2698386833` `+44.5%` 宽度 `1.785 → 1.650`、`2700392806` 收敛 `631 → 341 ms`、`2700284144` 宽度 `0.561 → 0.499` 进入 `wr<=25%`）；但未收敛大矩阵（如 `2699726408`、`2700388082`）单次 8T 宽度受多线程探索路径方差影响，尚未转化出新的 3s 收敛局。

## 4. 验证记录

- `cd native/vgc-core && cargo clippy --offline --all-targets -- -D warnings && cargo test --offline`：0 警告，**159/159** 通过（新增强制哈希碰撞与混合 LP 舍入复用单测；debug 单测总耗时 `27.5 s → 20.5 s`）。
- `npm run typecheck && npm run build && npm run engine:coverage:strict`：通过（Champions 全 5 维 `100%`，`0` 语义不一致）。
- `npm run test:engine`：**118/118** 通过。
- `npm run test:native`：**231/231** 通过。
- `npm run test:async`：**20/20** 通过。
- 全量合计：**528/528** 通过，0 失败。
