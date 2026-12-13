# Route 3：并发原生 Rust 战斗与有界博弈树求解器（M2 + M3）

- **日期**：2026-12-11
- **代码基线**：`727b574`（`feat(native): add Rust vgc-core battle engine and zero-copy binary Node-API bridge (M0+M1)`）
- **环境**：macOS Apple Silicon，Node.js `v25.8.1`，`rustc 1.90.0 (1159e78c4 2025-09-14)`，`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`
- **Cargo 依赖**：零新增外部依赖（`native/vgc-core/Cargo.toml` 保持零 crate 依赖）；所有新增求解器模块零 `unsafe`
- **入口**：`new BoundedSolver({ engine: 'native', threads: N })`（opt-in；`engine: 'auto'` 保持现有 `compact` / `showdown` 路径，避免未显式选择时改变默认行为）

## 1. 目标与架构设计

在 M0 + M1（Rust `StaticContext`/`PersistentState` 二进制 ABI 与确定性/随机战斗转移引擎）基础上，从零构建并发原生 Rust 有界博弈树求解器（`native/vgc-core/src/solver/`），解决 Node.js 单线程事件循环与 JS 对象图难以共享内存并发的根本瓶颈：

1. **M2a（矩阵博弈、动作排序与分布转移）**：
   - `solver/matrix.rs`：精确零和矩阵 LP（纯鞍点检测、占优行列剪枝、大矩阵 Double-Oracle、双精度修正单纯形与低维顶点枚举回退），与引理 `L1`、`L2` 对齐。
   - `engine/invariance.rs` 与 `engine/action_order/`：观测驱动动作等价折叠与物理双打动作排序。
   - `solver/signatures/`：读驱动键极简、多精灵 N 维单调 HP 矩形分析（`MonotoneBoxOutcome`）与条件单调性见证（`survive-self` / `no-drain-opp`）。
2. **M2b（并发内存结构、分片支配索引与前沿选择）**：
   - `solver/arena/`：零 `unsafe` 并发 `NodeArena`、ARM64 显式 `Release` 栅栏保护的 `SeqlockBound`、行/列组等价折叠 `NodeMatrix`、64 路分片读写锁 `ShardedTT` 与 `PpTemplateCache`。
   - `solver/dominance/`：64 路分片无死锁 `DominanceIndex`（N 维单调支配、有限视界 PP 支配、联合 `HP × PP` 见证传播与零节点推送 `ExactWatcher`/`LazyWatcher`）。
   - `solver/protect/`、`solver/child/`、`solver/frontier/`：单/双槽有限视界守住精确收缩、帕累托盒角选择与支持 M3 虚拟损失（Virtual Loss）的 `Security`/`Joint`/`Auto` 前沿下降。
3. **M2c + M3（共享内存多线程搜索池与 Node-API 桥接）**：
   - `solver/backup.rs`、`solver/search/`、`solver/worker.rs`：基于 `std::thread::scope` 的共享内存并行搜索池。**Lazy-SMP PV Pilot 设计**：`Worker 0` 关闭虚拟损失（`virtual_loss = false`）并每 4 轮刷新根节点，确保窄胜证明链不被多线程发散拖偏；`Worker 1..N-1` 开启虚拟损失 + `InFlightGuard`（RAII 沿下降路径占位，回溯前释放）分散探索；父链回溯使用非阻塞 `try_lock` 合并更新，搜索结束主线程执行一次阻塞根节点汇总。
   - `abi_solver.rs`、`napi_bridge.rs`、`src/native/{solver-codec,solve-battle}.ts`：二进制 `PAYLOAD_SOLVE_OPTIONS=5` / `PAYLOAD_SOLVE_RESULT=6` 协议，并在 `solveBoundedNative` 入口执行 fail-closed `check_admission` 校验。

## 2. 审计与验证中定位并修复的关键缺陷

在多轮代码审计、Rust 并发压测以及 1v1 / Champions / 2v2 对拍中，共定位并修复了以下关键正确性与性能缺陷：

1. **关键 M0 规范化缺陷（`native/vgc-core/src/state.rs`）**：`canonicalize_in_place` 此前在活体 `PersistentState` 上无条件清零 `ability_active = false`、`active_turns = 0`、`used_moves_mask = 0`、`no_retreat_used = false`、`illusion_active = false`，导致求解树内所有特性（如画皮 `Disguise`、激流 `Torrent`、威吓 `Intimidate`、茂盛 `Overgrow`）全部失效。改为仅在 `gastro_acid` 时关闭 `ability_active`，仅在无 `Fake Out` / `Last Resort` 时掩码对应字段后，`primarina-100-vs-mimikyu-100` 区间从错误值 `[-0.115, -0.095]` 立即恢复为 `[-0.4424, -0.4226]`（与 `TS-compact` `[-0.4434, -0.4236]` 完整重叠）。
2. **ARM64 Seqlock 内存序（`solver/arena/seqlock.rs`）**：补齐奇数版本写入后的 `fence(Ordering::Release)`，防止弱内存序下读者观测到撕裂区间。
3. **双打惰性监视器索引错位（`solver/search/ops.rs`、`dominance/apply.rs`、`arena/cell.rs`）**：修复 `LazyWatch::register` 硬编码 `outcome_idx = 0` 及 `split_outcome` 切片位移导致监视器挂错子节点的 unsound 风险；改为每组单调递增 `BoundedOutcome.uid: u32`，并在 `apply_exact_wakes` 校验精确状态相等。
4. **`Joint` 模式 `prefer_lower` 锁死（`solver/frontier/descend.rs`）**：`Joint` 模式下 `step_lower` 恒为 `false` 曾锁死 `prefer_lower = false`，使 `sp-6` 触发 `2,188` 次多余盒分裂；修正为 `need_lower = node_policy != Security || step_lower` 后，`sp-6` 从 `1612 ms / 17,196 nodes / 2,188 splits` 降至 `77.4 ms / 1,220 nodes / 0 splits`。
5. **macOS Apple Silicon 增量构建 `SIGKILL`（`scripts/build-native.mjs`）**：复制 `.node` 前先 `unlinkSync` 删除旧文件，消除覆写已 mmap 二进制触发的 `Code Signature Invalid`。

## 3. 隔离性能基准结果

全部性能测量与功能测试分开独立运行，均基于同一份最终 release 二进制（`cargo build --release --offline`，`ability_active` 修复后）。所有区间均与 `TS-compact` 逐样本验证重叠（`ov=true`）。

### 3.1 标准 1v1 与 Champions 1v1（原生满 PP，`tol=0.02`，`maxSearchMs=10000`，`warmup=1`，`runs=3`，中位数，backend=`sync`）

| 局面 | 配置 | Prep | Search | Total | 收敛 | Nodes | Cells | 区间 | 重叠 |
| :--- | :--- | ---: | ---: | ---: | :---: | ---: | ---: | :--- | :---: |
| `sucker-punch` | `TS-compact` | 126.78 ms | 35.0 ms | 162.2 ms | 3/3 | 160 | 351 | `[0.5858, 0.6051]` | ref |
| | `Native-1T` | 0.00 ms | 12.7 ms | 13.9 ms | 3/3 | 154 | 335 | `[0.5850, 0.6039]` | `true` |
| | `Native-2T` | 0.00 ms | 7.7 ms | 8.6 ms | 3/3 | 131 | 284 | `[0.5914, 0.6087]` | `true` |
| | `Native-4T` | 0.00 ms | **6.1 ms** | **7.0 ms** | 3/3 | 119 | 251 | `[0.5922, 0.6104]` | `true` |
| | `Native-8T` | 0.00 ms | 6.2 ms | 7.0 ms | 3/3 | 116 | 246 | `[0.5918, 0.6106]` | `true` |
| `sp-3 coverage` | `TS-compact` | 125.61 ms | 49.9 ms | 176.0 ms | 3/3 | 231 | 668 | `[0.6253, 0.6449]` | ref |
| | `Native-1T` | 0.00 ms | 27.0 ms | 28.1 ms | 3/3 | 268 | 714 | `[0.6252, 0.6451]` | `true` |
| | `Native-2T` | 0.00 ms | 17.5 ms | 18.5 ms | 3/3 | 272 | 715 | `[0.6293, 0.6491]` | `true` |
| | `Native-4T` | 0.00 ms | **12.8 ms** | **13.7 ms** | 3/3 | 256 | 669 | `[0.6291, 0.6487]` | `true` |
| | `Native-8T` | 0.00 ms | 14.8 ms | 15.7 ms | 3/3 | 259 | 696 | `[0.6337, 0.6512]` | `true` |
| `sp-6 ohko/2hko` | `TS-compact` | 126.79 ms | 119.0 ms | 247.9 ms | 3/3 | 1,066 | 1,215 | `[0.6261, 0.6461]` | ref |
| | `Native-1T` | 0.00 ms | 77.4 ms | 79.2 ms | 3/3 | 1,220 | 1,498 | `[0.6274, 0.6474]` | `true` |
| | `Native-2T` | 0.00 ms | 62.2 ms | 64.3 ms | 3/3 | 1,236 | 1,520 | `[0.6255, 0.6455]` | `true` |
| | `Native-4T` | 0.00 ms | 54.9 ms | 56.8 ms | 3/3 | 1,273 | 1,672 | `[0.6333, 0.6521]` | `true` |
| | `Native-8T` | 0.00 ms | **41.0 ms** | **42.9 ms** | 3/3 | 1,106 | 1,461 | `[0.6335, 0.6525]` | `true` |
| `primarina-100-vs-mimikyu-100` (`2026-09`, `lazy=false`) | `TS-compact` | 129.77 ms | 436.3 ms | 601.1 ms | 3/3 | 7,457 | 4,966 | `[-0.4434, -0.4236]` | ref |
| | `Native-1T` | 0.00 ms | 344.4 ms | 356.9 ms | 3/3 | 9,674 | 5,586 | `[-0.4424, -0.4226]` | `true` |
| | `Native-2T` | 0.00 ms | **230.8 ms** | **249.1 ms** | 3/3 | 10,048 | 5,356 | `[-0.4420, -0.4229]` | `true` |
| | `Native-4T` | 0.00 ms | 245.6 ms | 260.0 ms | 3/3 | 10,271 | 5,327 | `[-0.4442, -0.4245]` | `true` |
| | `Native-8T` | 0.00 ms | 248.8 ms | 262.2 ms | 3/3 | 10,219 | 5,555 | `[-0.4435, -0.4241]` | `true` |
| `primarina-100-vs-archaludon-100` (`2026-09`, `lazy=false`) | `TS-compact` | 182.99 ms | 761.1 ms | 933.0 ms | 3/3 | 15,315 | 7,045 | `[0.6510, 0.6710]` | ref |
| | `Native-1T` | 0.00 ms | 319.6 ms | 341.3 ms | 3/3 | 15,437 | 7,144 | `[0.6488, 0.6683]` | `true` |
| | `Native-2T` | 0.00 ms | **214.0 ms** | **240.6 ms** | 3/3 | 18,674 | 7,767 | `[0.6495, 0.6691]` | `true` |
| | `Native-4T` | 0.00 ms | 215.3 ms | 246.9 ms | 3/3 | 22,534 | 8,427 | `[0.6493, 0.6692]` | `true` |
| | `Native-8T` | 0.00 ms | 242.3 ms | 275.1 ms | 3/3 | 23,372 | 8,832 | `[0.6492, 0.6685]` | `true` |
| `garchomp-100-vs-archaludon-100` (`2026-09`, `lazy=false`) | `TS-compact` | 136.30 ms | 1.1 ms | 138.0 ms | 3/3 | 17 | 8 | `[0.9920, 1.0000]` | ref |
| | `Native-1T` | 0.00 ms | **0.2 ms** | **0.9 ms** | 3/3 | 17 | 8 | `[0.9920, 1.0000]` | `true` |

### 3.2 高血量合成 2v2 双打（Incineroar + Rillaboom vs Gardevoir + Lucario，原生满 PP，`tol=1e-3`，`maxSearchMs=5000`，`warmup=1`，`runs=3`，中位数）

| 局面 | 配置 | Search | Total | 收敛 | Nodes | Cells | 区间 | 重叠 |
| :--- | :--- | ---: | ---: | :---: | ---: | ---: | :--- | :---: |
| `hp=80` 无道具 | `TS-compact` | 5000.2 ms | 5002.7 ms | 0/3 | 11,686 | 18,808 | `[-0.9990, -0.9976]` | ref |
| | `Native-1T` | 5000.0 ms | 5071.5 ms | 0/3 | 30,852 | 69,854 | `[-0.9992, -0.9959]` | `true` |
| | `Native-2T` | 5000.1 ms | 5146.0 ms | **1/3** | 56,935 | 136,345 | `[-0.9991, -0.9978]` | `true` |
| | `Native-4T` | 5000.1 ms | 5233.5 ms | 0/3 | 66,077 | 206,013 | `[-0.9991, -0.9964]` | `true` |
| | `Native-8T` | 5000.1 ms | 5245.0 ms | **1/3** | 88,143 | **238,321** | `[-0.9995, -0.9967]` | `true` |
| `hp=100` 无道具 | `TS-compact` | 5000.1 ms | 5001.2 ms | 0/3 | 14,393 | 37,002 | `[-1.0000, -0.9667]` | ref |
| | `Native-1T` | 5000.0 ms | 5034.6 ms | 0/3 | 16,579 | 22,953 | `[-1.0000, -0.9455]` | `true` |
| | `Native-2T` | 5000.2 ms | 5083.8 ms | 0/3 | 37,581 | 74,499 | `[-1.0000, -0.9442]` | `true` |
| | `Native-4T` | 5000.5 ms | 5116.0 ms | 0/3 | 46,099 | 109,865 | `[-1.0000, -0.9542]` | `true` |
| | `Native-8T` | 5001.3 ms | 5245.4 ms | 0/3 | 61,563 | **141,849** | `[-1.0000, -0.9628]` | `true` |
| `hp=100` Sitrus Berry | `TS-compact` | 5000.3 ms | 5001.6 ms | 0/3 | 13,220 | 8,328 | `[-1.0000, -0.8982]` | ref |
| | `Native-1T` | 5000.1 ms | 5105.5 ms | 0/3 | 48,594 | 83,735 | `[-1.0000, -0.9170]` | `true` |
| | `Native-2T` | 5000.3 ms | 5132.9 ms | 0/3 | 52,198 | 91,591 | `[-1.0000, -0.9479]` | `true` |
| | `Native-4T` | 5000.7 ms | 5118.4 ms | 0/3 | 46,298 | 100,717 | `[-1.0000, -0.9242]` | `true` |
| | `Native-8T` | 5001.2 ms | 5131.4 ms | 0/3 | 51,827 | **121,214** | `[-1.0000, -0.9250]` | `true` |

### 3.3 真实 VGC `<= 3v3` 录像残局（20 局 `rem=2`，`--max-ms 3000`，`--tol 0.04`，全部 20/20 准入且 20/20 区间重叠）

复现命令：

```bash
node scripts/vgc-endgame-bench.mjs --rem 2 --max-ms 3000 --tol 0.04 --engine compact
node scripts/vgc-endgame-bench.mjs --rem 2 --max-ms 3000 --tol 0.04 --engine native --threads 1
node scripts/vgc-endgame-bench.mjs --rem 2 --max-ms 3000 --tol 0.04 --engine native --threads 4
node scripts/vgc-endgame-bench.mjs --rem 2 --max-ms 3000 --tol 0.04 --engine native --threads 8
```

| 指标 / 重点单局 | `TS-compact` | `Native-1T` | `Native-4T` | `Native-8T` |
| :--- | :--- | :--- | :--- | :--- |
| **3s 收敛数** | `10/20` | `10/20` | **`11/20`** | **`11/20`** |
| **20 局 totalSearchMs** | `31.27 s` | `31.05 s` | `28.37 s` | **`27.59 s`** |
| **区间重叠（vs TS）** | ref | `20/20` | `20/20` | `20/20` |
| `2698512543`（`2v2`, `72×120` 混合纳什） | `3000.6 ms` NO (`w=0.3732`) | `925.0 ms` **YES** | **`422.3 ms` YES** | `433.7 ms` **YES** |
| `2700945124`（`1v2`, `5×56`） | `801.6 ms` YES | `3000.0 ms` NO (`w=0.0528`) | `727.6 ms` **YES** | **`115.6 ms` YES** |
| `2700284144`（`2v2`, `48×60`） | `80.9 ms` YES | **`9.3 ms` YES** | `10.7 ms` **YES** | `15.1 ms` **YES** |
| `2698386833`（`2v3`, `64×80`） | `w=0.3074` (`8,905` cells) | `w=0.3827` (`36,757` cells) | `w=0.3407` (`89,958` cells) | **`w=0.1971`** (`65,609` cells) |
| `2700441321`（`2v1`, `49×6`） | `w=1.9737` (`14,444` cells) | `w=1.5177` (`34,128` cells) | `w=0.9900` (`47,629` cells) | **`w=0.4714`** (`max_nodes=100k`) |
| `2700995275`（`3v2`, `120×120`） | `w=1.8911` (`11,248` cells) | `w=1.3026` (`29,936` cells) | `w=0.9855` (`76,319` cells) | **`w=0.9476`** (`74,863` cells) |
| `2702195166`（`2v2`, `48×60`） | `w=0.6988` (`16,566` cells) | `w=1.3826` (`41,378` cells) | `w=0.6213` (`90,852` cells) | **`w=0.5330`** (`94,984` cells) |
| `2701260993`（`2v3`, `80×116`） | **`w=0.3804`** (`2,701` nodes) | `w=1.9519` (`23,750` nodes) | `w=0.7764` (`32,654` nodes) | `w=0.9200` (`32,838` nodes) |

## 4. 全量验证结果

- `cd native/vgc-core && cargo clippy --offline --all-targets -- -D warnings`：0 warnings
- `cd native/vgc-core && cargo test --offline`：**118/118 passed**（含 8 线程 Seqlock/TT/Dominance 并发压测、100 轮随机多线程正确性压测、条件单调性并发健全性测试）
- `npm run typecheck && npm run build && npm run engine:coverage:strict`：通过（Species 424/424、Megas 80/80、Items 178/178、Abilities 237/237、Moves 525/525、Semantic OK）
- `npm run test:engine`：**118/118 passed**
- `npm run test:native`：**231/231 passed**（1 skip：沙箱内无 Metal 二进制；新增 `test/native-solver.test.ts` 12 项，覆盖 1v1、`sp-6`、Champions `primarina-100-vs-mimikyu-100` 1T/2T、2v2 Sitrus、`threads=2/4/8`、`maxNodes`、fail-closed 与 `engine: 'auto'` 合同）
- `npm run test:async`：**20/20 passed**
- 合计：**487/487 passed，0 failed**

## 5. 客观局限与后续改进方向

1. **大不对称矩阵节点效率差**：在 `2701260993`（`2v3`）、`2700945124`（1T）及 `hp=100 no-item` 上，Rust 求解器虽拥有 `5×–10×` 更高格吞吐，但创建节点数显著多于 `TS-compact`（如 `2701260993` `32,654 vs 2,701`），导致 `2701260993` 宽度仍落后 TS（`0.78 vs 0.38`）。说明 Rust 侧在惰性叶注册/动作排序打破平局或单调盒/联合支配剪枝细节上仍有算法追平空间，修补后有望与并发吞吐产生乘数效应。
2. **小矩阵高线程争用**：在 1v1 小矩阵（`primarina`、`sp-3`、`sucker-punch`）上，2T–4T 已达加速甜点（较 1T 提速 `1.4×–2.4×`），8T 因根节点 `NodeMatrix` 写锁与共享支配索引争用趋于平缓或轻微回落。
3. **大规模 Arena 析构开销**：在 3s 超时且生成 `50k+` 节点的 VGC 局（如 `2701004931`、`2700995275`）中，`total - search` 出现 `0.7–1.7 s` 退出析构耗时（逐节点释放 `Vec`/`HashMap`），后续可通过块分配器/批量释放或后台线程异步析构消除。
4. **默认路由与准入边界**：`engine: 'native'` 目前为 opt-in，未接管 `engine: 'auto'`；M1 未覆盖的特性（如 `Trace`、`Imposter` 等）按预期在 `check_admission` 阶段 fail-closed 拒绝。
