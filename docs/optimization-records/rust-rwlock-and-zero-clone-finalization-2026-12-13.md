# Rust 求解器矩阵读写锁并发化与零克隆终结/分支合并优化

- **日期**：2026-12-13
- **代码基线**：`9eff641`（`main`）
- **环境**：macOS（Apple M2 Pro），Node.js 24+，Rust `vgc_core` release 构建（零 `unsafe`、零新增依赖），`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`

## 1. 瓶颈证据（8 线程 `sample` 画像与消融证伪）

1. **证伪的前沿调度猜测（已回退）**：
   - 在 `frontier/security.rs::response` 中反转大矩阵（`m×n > 25`）`virtual_loss` 的 `gap` 优先级以与 Worker 0 对齐后，7 个并行工作线程同时挤向同一窄 gap 格，导致 `2700441321` 8T 格数腰斩（`98k → 49k`）、`2698512543` 在 `117.9 ms` 提前触发 `stalled`；单边 `>= 0.50` 改用 15/16 聚焦亦未提升任一局收敛界。两项改动均已完全回退。
2. **8 线程真实 CPU 热点（Round 2 去掉哈希瓶颈后）**：
   - **根节点/共享节点互斥锁串行化**：`SearchNode.matrix` 使用独占 `Mutex<NodeMatrix>`，8 个线程每次前沿遍历（`frontier::traverse`）都排队抢锁；`__psynch_mutexwait` 在 `2700995275`（`3v2`）占 **689 采样**（合计 >50% 8 核耗时）、在 `2699182484`（`3v2`）占 **974 采样**（~45%）、在 `2702195166`（`2v2`）占 **355 采样**。
   - **终态汇总与回合内分支合并的重复克隆/规范化**：消除锁竞争后，`2702195166` 与 `2699182484` 超过 60% 的 8 核活跃 CPU 落在 `_platform_memmove`（`657`）、`malloc/free`（`869`）、`PersistentState::clone`（`331`）与 `canonicalize_in_place`（`178`），集中来自：
     - `finalize_outcomes_dist` 为每个分支克隆 `b.state` 构造独立 `canon_keys` 后再丢弃；
     - `format_step_outcomes` 借用 `&[StepOutcome]` 再次克隆 `o.state` 并二次调用 `canonicalize_in_place`；
     - `merge_active_branches` 对 `len == 2` 与 `len >= 3` 无条件堆分配 `PersistentState` 构造 `MidTurnKey`。
3. **并发停滞误判与 macOS 休眠定时器合并**：
   - 切换 `RwLock` 后，空转线程在 `try_claim_expand` 失败时以约 `2 µs`/次空转，可能在单次慢 `2v2` 单元格（`~5–10 ms`）内跑满 `repeats > 4096` 误报 `stalled`（`2698512543`）。
   - 实测在 macOS 上用 `std::thread::sleep(50 µs)` 退避会因系统定时器合并实际休眠数毫秒，使 `2701260993`、`2698386833`、`2702195166` 的 8T 吞吐下降 `1.6×–2.6×`；改为零休眠 `yield_now()` + `250 ms` 无全局进展时间窗后，彻底消除误报且不损失吞吐（`2698512543` 连续 8 次 8T **8/8 收敛**，`123.5–172.3 ms`）。

## 2. 本轮落地改动（100% 严格等价、零 `unsafe`）

1. **`SearchNode.matrix` 读写锁并发化与原子遍历计数**：
   - `native/vgc-core/src/solver/arena/{node.rs, cell.rs}`：`SearchNode.matrix` 由 `Mutex<NodeMatrix>` 改为 `RwLock<NodeMatrix>`；将前沿遍历期间写入的 `local_visit_turn`、`row/col_stall_probes`、`row/col_opaque_probes` 与 `group/coord.probes` 改为宽松原子量（`AtomicU32` / `AtomicI32`）。
   - `native/vgc-core/src/solver/frontier/{descend.rs, security.rs, policy.rs}`、`worker.rs`、`search/{mod.rs, ops.rs, ops/lazy.rs}`、`backup.rs`、`dominance/apply.rs`：`plan_node`、`find_any_frontier`、`root_cell_count` 及 `split_outcome`/`materialize_lazy` 读取阶段全部走并发 `read()`，仅写回路径取 `write()`。
2. **零克隆终结、零重复规范化与回合内复用缓冲**：
   - `native/vgc-core/src/state.rs` & `state/turn.rs`：为 `SideState` / `PersistentState` 新增编译器穷举解构的 `copy_from`（经 `Vec::clone_from` 复用堆缓冲），在 `TurnScratch` 中预置 `mid_turn_state` / `mid_turn_state2`。
   - `native/vgc-core/src/engine/branch.rs`：
     - `finalize_outcomes_dist` 对非 `Ended` 分支就地规范化并直接以 `outcomes[pos].state` 判等（消除 `b.state.clone()` 与 `canon_keys` 分配），对 `Ended` 分支按胜者 3 槽 `O(1)` 聚合且保留 `sides` 供 `compute_faint_mask` 使用；
     - `merge_active_branches` 在 `len == 2` 增加零拷贝快速拒绝检查（`mid_turn_pair_plausibly_equal`），并在 `len == 2` / `len >= 3` 经 `build_mid_turn_key_into` 复用 `TurnScratch` 状态缓冲，重复分支零堆克隆。
   - `native/vgc-core/src/solver/signatures/{box_outcome.rs, box_format.rs, mod.rs}` & `search/ops.rs`：新增 `format_step_outcomes_owned` 与 `terminal_or_concrete_canonical`，从 `step.outcomes` 直接移动已规范化状态进入 `Arc<PersistentState>`，跳过重复克隆与二次 `canonicalize_in_place`，并复用 `engine::branch::expand_state_hp_dists`。
   - `native/vgc-core/src/solver/arena/pp_cache.rs` & `state/prehash.rs`：`PpTemplateCache` 接入 `PreHashedBucketMap`（新增 `clear()`），消除每次查表的二次哈希，并在 `instantiate_state` 仅遍历 `0..pp_len.min(4)`。
3. **无休眠并发停滞时间窗守卫**：
   - `native/vgc-core/src/solver/worker.rs`：保留 `yield_now()` 零休眠退避，对 `!did_work` 的重复前沿仅在 `repeats > 4096` 且距首次重复已满 `250 ms`（仍无全局进展或根界变化）时才标记 `stalled`。

## 3. 性能测量与对照结果

复现命令（独立运行，原生满 PP，冷测无预热，`maxSearchMs=3000`，`tol=0.04`，`backend=sync/native`）：

```bash
node scripts/vgc-endgame-bench.mjs --rem 2 --max-ms 3000 --tol 0.04 --engine native --threads 8
node scripts/vgc-endgame-bench.mjs --rem 3 --max-ms 3000 --tol 0.04 --engine native --threads 8
```

### 3.1 确定性 1T 吞吐对照（Round 2 基线 `9eff641` → 本轮最终）

| 局面（形态） | 节点数 | 展开格数 | 区间宽度 |
| --- | ---: | ---: | ---: |
| `2700441321`（`rem=2`, `2v1`） | `7,878 → 9,224`（**+17.1%**） | `65,830 → 81,399`（**+23.7%**） | `0.0854 → 0.0827` |
| `2702195166`（`rem=2`, `2v2`） | `7,480 → 7,984`（+6.7%） | `73,190 → 88,450`（**+20.9%**） | **`0.4099 → 0.3426`** |
| `2699182484`（`rem=2`, `3v2`） | `5,343 → 8,183`（**+53.2%**） | `47,115 → 61,354`（**+30.2%**） | `0.6761 → 0.8138`* |
| `2700388082`（`rem=2`, `2v2`） | `15,481 → 16,192`（+4.6%） | `107,940 → 113,722`（+5.4%） | `1.5647 → 1.5645` |
| `2698386833`（`rem=3`, `3v3`） | `7,000 → 7,368`（+5.3%） | `31,069 → 32,117`（+3.4%） | `2.0000` |

*注：`2699182484` 的内置 CRN 先验受 24 ms 墙钟预算截断，1T 提速后先验完成了更多轮次，路径略有差异。

### 3.2 全量 `Native-8T`（`3000 ms`，`tol=0.04`）

| 数据集 | 版本 | 收敛 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | `signCert` | `prepare` | `search` | `total` | `maxOverhead` |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `rem=2`（20 局） | Round 2 (`9eff641`) | 11/20 | 16.4% | 12 | 15 | 17 | 17/20 | 0.0 ms | 27.65 s | 27.72 s | 10 ms |
| `rem=2`（20 局） | 本轮最终 | 11/20 | **15.7%** | **13** | 14 | 16 | 17/20 | 0.0 ms | 27.55 s | 27.63 s | 14 ms |
| `rem=3`（17 局） | Round 2 (`9eff641`) | 6/17 | 37.7% | 7 | 7 | 9 | 11/17 | 0.0 ms | 35.20 s | 35.29 s | 22 ms |
| `rem=3`（17 局） | 本轮最终 | 6/17 | **37.2%** | 7 | 7 | 8 | 10/17 | 0.0 ms | 35.63 s | 35.74 s | 35 ms |

代表性 8T 单局改善（`__psynch_mutexwait` 在 `2700995275` / `2699182484` 采样中从 `1,201` / `1,180` 降至跌出 Top 14）：
- `rem=2`：`2699182484`（`3v2`）`31,394` 节点 / `255,577` 格、宽度 **`0.0833`**（进入 `wr<=5%`）；`2700441321`（`2v1`）首次突破 `104,756` 格；`2700945124`（`1v2`）收敛 `157.4 ms`；`3v1` 平均收敛 **`10.0 ms`**；`2698512543`（`2v2`）8 连测全部收敛（`123.5–172.3 ms`，中位 `149.1 ms`）；`2702195166`（`2v2`）单测可在 `2.81 s` 内收敛（存在多线程调度方差）。
- `rem=3`：`3v2` 平均宽度降至 **`0.4318`**，`2700392806`（`2v1`）收敛 `341 → 278.8 ms`，`2700284144`（`3v2`）3 秒展开 **`300,295` 格**，`2704565612`（`2v2`）`176,890` 格、宽度 `0.3187`。

## 4. 验证记录

- `cd native/vgc-core && cargo clippy --offline --all-targets -- -D warnings && cargo test --offline`：0 警告，**160/160** 通过（新增 `PreHashedBucketMap::clear` 与 `PersistentState::copy_from` 缓冲复用单测；debug 单测耗时降至 `~18.7 s`）。
- `npm run typecheck && npm run build && npm run engine:coverage:strict`：通过。
- `npm run test:engine`（118/118）+ `npm run test:native`（231/231）+ `npm run test:async`（20/20）= **529/529** 通过，0 失败。

## 5. 尚未解决的问题

- 经过 Round 2–3 两轮系统画像优化，底层哈希、锁竞争与终结/合并内存分配已趋平坦（`3v2` 吞吐达 `85k–100k` 格/秒），剩余未收敛局面的核心障碍已转为**纯算法证明复杂度**：
  1. `2700441321`（`2v1`）：`Kingambit` 低伤残血分支（`~51–70 HP`）存在 3 回合击杀 + `Swords Dance` / `Protect` 循环，且低 PP（`8 PP`）下保护收缩深度受 `max_safe_streak` 约束，即使 12 s 单线程也仅移动 `0.0013`；
  2. `2700995275`（`3v2`）与 `2698386833`（`2v3`）：分别触发 `30k` / `11k` 次条件单调盒分裂（吸血招式 `Leech Life` 触发 `NoDrainOpp` 违规与 `Sitrus Berry` / `Fairy Aura` 阻断）；
  3. 混合均衡 `2v2`（`2702195166`、`2700388082`、`2699726408`）存在多线程探索方差与深层子博弈验证开销。
