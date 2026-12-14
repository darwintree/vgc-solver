# Rust 有界求解器的逐招 PP 适用域与见证索引

## 目标与取舍

2026-12-14，基线 `52b8e73`，比较对象为正确性审计修复前的 release 构建。目标是让一条多回合证明只依赖实际参与的招式，增加长对局和双打中的证书复用机会。用户提供的在线影子实验显示，单纯增加每桶节点上限只增加 0–20 次命中。逐招跟踪在相同实验中给出了更多可用端点。这些数据用于选择方案，下表单独测量生产实现。

具体证明条件见[状态与转移复用](../optimization-techniques/state-reuse.md#rust-有界求解器的单侧-pp-证明)。每个求解器有独立的域表。哈希桶以原子 ID 指向不可变链，16 把分片锁只用于插入路径。相同哈希仍比较完整规范域。分段表使用 OnceLock，已发布 ID 的读取不加锁也不分配。节点缓存固定坐标，矩阵格存两个域 ID，懒加载与已验证盒端点各存两个 ID。下表计时版本未限制 PP 见证数。审计后每组的上下界各保留至多 64 条见证。

原生规则允许双打范围招式命中两个 Pressure 目标。扣费取各方可达上界，含可能换入的特性和 Trace。引擎暂停后保留的行动按原队伍位置计入。守住保留既有自环和深度准入，再限制为每个出口证明都能覆盖的步数。新分组键只在没有 1 或 2 PP 时才可直接复用作模板键。证明转移不传递 exact 标记。

## 复现

macOS arm64，Node.js v25.8.1，npm 11.11.0，rustc 1.90.0。以下命令分别在基线和本轮工作区执行。使用仓库的回放重建 PP，脚本按已记录使用次数从原生上限扣减并保留至少 1 PP。无额外 PP 覆写。每版本同一进程依文件名顺序运行 20 局，每局新建求解器，0 次显式预热，每局 1 个计时样本。使用 native 后端，1 个原生线程，无 JS worker 池。基准与功能测试分开运行。

```sh
npm run build:native
npm run build
node scripts/vgc-endgame-bench.mjs --engine native --threads 1 --rem 2 --tol 0.04 --max-ms 1500
```

准备、搜索和总耗时以毫秒记，保留脚本显示精度。总耗时为 solve 调用墙钟时间，包含额外开销。准备显示 0.0 表示低于显示精度。收敛条件为根区间宽度不超过 0.04，预算耗尽的区间保留原样。

## 结果

| 版本 | 准备合计 ms | 搜索合计 ms | 总耗时合计 ms | 收敛 | 平均区间宽度 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 基线 | 0.0 | 14015.0 | 14060.3 | 11/20 | 0.4347 |
| 逐招适用域 | 0.1 | 14014.1 | 14067.3 | 11/20 | 0.3856 |

按脚本保留的四位小数，6 局区间变窄，2 局变宽，12 局相同。其中 `2700388082` 从 1.6589 缩至 1.2805，`2700995275` 从 0.6946 缩至 0.3394。变宽的两局为 `2698386833` 和 `2701260993`。每局收敛状态均保持不变，20/20 局两次区间有交集。区间重叠只能作为一致性检查。单次短预算测量受机器负载、搜索路径和时间检查位置影响，无法证明稳定的速度提升，也未复测影子实验的全部 8+17 项或统计节点出生时的闭合倍数。

| 回放 | 基线准备 | 搜索 | 总计 | 基线区间 | 本轮准备 | 搜索 | 总计 | 本轮区间 | 本轮收敛 |
| --- | ---: | ---: | ---: | --- | ---: | ---: | ---: | --- | --- |
| 2698386833 | 0.0 | 1500.0 | 1505.4 | [-1.0000, -0.8781] | 0.1 | 1500.0 | 1504.4 | [-1.0000, -0.8650] | 否 |
| 2698512543 | 0.0 | 312.0 | 313.7 | [-0.5303, -0.4906] | 0.0 | 333.7 | 335.2 | [-0.5303, -0.4906] | 是 |
| 2699182484 | 0.0 | 1500.0 | 1502.3 | [-0.9590, -0.4162] | 0.0 | 1500.0 | 1501.4 | [-0.9617, -0.4451] | 否 |
| 2699713547 | 0.0 | 0.5 | 1.9 | [-1.0000, -1.0000] | 0.0 | 0.4 | 1.3 | [-1.0000, -1.0000] | 是 |
| 2699726408 | 0.0 | 1500.0 | 1502.1 | [-0.9519, 0.9443] | 0.0 | 1500.0 | 1502.1 | [-0.9181, 0.8806] | 否 |
| 2700284144 | 0.0 | 6.9 | 9.0 | [0.9696, 1.0000] | 0.0 | 7.7 | 9.3 | [0.9696, 1.0000] | 是 |
| 2700388082 | 0.0 | 1500.5 | 1503.7 | [-0.6589, 1.0000] | 0.0 | 1500.1 | 1502.1 | [-0.4867, 0.7939] | 否 |
| 2700392806 | 0.0 | 5.1 | 6.6 | [0.9717, 1.0000] | 0.0 | 5.0 | 6.5 | [0.9717, 1.0000] | 是 |
| 2700441321 | 0.0 | 1500.1 | 1501.3 | [0.8792, 1.0000] | 0.0 | 1500.9 | 1501.7 | [0.9064, 1.0000] | 否 |
| 2700880268 | 0.0 | 6.0 | 7.7 | [0.9634, 1.0000] | 0.0 | 5.0 | 6.8 | [0.9634, 1.0000] | 是 |
| 2700945124 | 0.0 | 167.0 | 168.1 | [-0.9803, -0.9420] | 0.0 | 146.6 | 147.6 | [-0.9803, -0.9420] | 是 |
| 2700990654 | 0.0 | 0.2 | 0.8 | [-1.0000, -1.0000] | 0.0 | 0.2 | 0.8 | [-1.0000, -1.0000] | 是 |
| 2700995275 | 0.0 | 1500.0 | 1505.2 | [0.3054, 1.0000] | 0.0 | 1500.0 | 1502.4 | [0.6606, 1.0000] | 否 |
| 2701004931 | 0.0 | 1500.2 | 1505.3 | [-1.0000, 1.0000] | 0.0 | 1500.1 | 1517.9 | [-1.0000, 1.0000] | 否 |
| 2701017094 | 0.0 | 8.8 | 10.8 | [0.9628, 1.0000] | 0.0 | 6.7 | 8.1 | [0.9628, 1.0000] | 是 |
| 2701260993 | 0.0 | 1500.1 | 1503.6 | [-1.0000, -0.0532] | 0.0 | 1500.1 | 1502.0 | [-1.0000, -0.0204] | 否 |
| 2702195166 | 0.0 | 1500.0 | 1502.6 | [-0.9756, -0.5136] | 0.0 | 1500.0 | 1506.2 | [-0.9307, -0.6125] | 否 |
| 2704411887 | 0.0 | 1.1 | 2.0 | [-1.0000, -0.9973] | 0.0 | 0.4 | 1.7 | [-1.0000, -0.9973] | 是 |
| 2704565612 | 0.0 | 0.2 | 0.7 | [1.0000, 1.0000] | 0.0 | 0.2 | 1.4 | [1.0000, 1.0000] | 是 |
| 2704624028 | 0.0 | 6.3 | 7.5 | [0.9629, 1.0000] | 0.0 | 7.0 | 8.4 | [0.9629, 1.0000] | 是 |

## 正确性审计修复

以下变更已纳入功能验证，未重测上表的性能数据。

- 交换场地会让同一只精灵在一回合内执行两个槽位的行动。含该招式的对局禁用 PP 模板、跨 PP 证明转移及守住收缩。HP 证明按双方行动和换人队列合并吸血、全体相邻攻击与顺风标记，覆盖蓄力、锁招、再来一次及其可能指定的上次招式。交换场地等无法静态确定执行者或招式的行动保守标记全部三类效果。
- 守住成功次数使用饱和加法，保留零次、一次和多次的区分。两只卡比兽使用挺住，两只铁掌力士分别向对应槽位使用双刃头锤，原生分布共 1,296 项，其中 324 项为非终局双成功。
- 随机结果的加权和用融合乘加向外舍入，单位概率的确定性转移原样传递端点。搜索停止和结果报告均直接比较区间宽度与容差。即使后继全部精确闭合，正宽区间也不满足零容差。
- 矩阵回传与守住收缩分别保存成功发布的快照，释放矩阵锁后再写入索引。PP 组先按覆盖关系过滤，再按端点强度保留完整见证。淘汰只减少复用机会。订阅和读取现有见证在同一临界区完成，发布者复制订阅列表后在锁外更新节点。seqlock 读者遇到并发写入会重试，64 位序号在写入前检查溢出。

## 验证

对[双打回归局面](../../test/native-solver.test.ts)逐格调用 `stepBattleNative` 枚举完整后继，再用零和矩阵求解器独立复核。原生有界求解使用 `tolerance=1e-9`、`maxNodes=10000`、根预热、懒加载和自动选择。交换场地的参考值为 0.75，再来一次改用吸取拳对凸凸头盔的参考值为 −0.34375。两局分别请求 1 和 8 个线程，各重复 100 次，400 次均严格包围参考值并满足容差。交换场地的根矩阵仅有一格，默认调度器在两种配置下均走单线程。另用临时 release 构建仅将工作线程池的根格数回退条件由 `<= 1` 改为 `== 0`，同一局面启动 8 个线程也通过 100/100 次。将奇诺栗鼠改为 125 HP、容差改为 0 后，返回正宽区间和 `converged=false`。

- `cargo clippy --manifest-path native/vgc-core/Cargo.toml --offline --all-targets -- -D warnings` 通过。
- `cargo test --manifest-path native/vgc-core/Cargo.toml --offline` 通过 204 项。覆盖域代数、并发读取、跨页复用、转移扣费、失去行动能力、换人队列、倒下、双打守住、HP 条件、两跳继承、懒加载与带未知概率质量的矩阵回传。双 Pressure 测试同时对照原生引擎实际扣费。
- `npm run build:native`、`npm run typecheck`、`npm run build` 和 `npm run engine:coverage:strict` 通过。严格审计覆盖 424 个物种、80 个 Mega、178 个道具、237 个特性及 525 个招式，语义差异为零。
- `npm run test:engine` 118/118，`npm run test:native` 204/204，`npm run test:async` 20/20，均无跳过。
- 求解器目录 101 个 Rust 文件，最长 635 行。保留 `#![forbid(unsafe_code)]`，Cargo 依赖不变。

## 变更文件

下表列出相对 `native/vgc-core/src/solver/` 的全部 51 个 Rust 文件及交付时行数。另列出原生回归测试和三份相关文档。

| 文件 | 行数 |
| --- | ---: |
| [arena/cell.rs](../../native/vgc-core/src/solver/arena/cell.rs) | 542 |
| [arena/mod.rs](../../native/vgc-core/src/solver/arena/mod.rs) | 102 |
| [arena/node.rs](../../native/vgc-core/src/solver/arena/node.rs) | 356 |
| [arena/seqlock.rs](../../native/vgc-core/src/solver/arena/seqlock.rs) | 381 |
| [backup/axes.rs](../../native/vgc-core/src/solver/backup/axes.rs) | 172 |
| [backup/cell.rs](../../native/vgc-core/src/solver/backup/cell.rs) | 274 |
| [backup.rs](../../native/vgc-core/src/solver/backup.rs) | 495 |
| [dominance/apply.rs](../../native/vgc-core/src/solver/dominance/apply.rs) | 376 |
| [dominance/joint/filters.rs](../../native/vgc-core/src/solver/dominance/joint/filters.rs) | 81 |
| [dominance/joint/prop.rs](../../native/vgc-core/src/solver/dominance/joint/prop.rs) | 258 |
| [dominance/joint/subs.rs](../../native/vgc-core/src/solver/dominance/joint/subs.rs) | 599 |
| [dominance/joint/transfer.rs](../../native/vgc-core/src/solver/dominance/joint/transfer.rs) | 212 |
| [dominance/joint.rs](../../native/vgc-core/src/solver/dominance/joint.rs) | 544 |
| [dominance/mod.rs](../../native/vgc-core/src/solver/dominance/mod.rs) | 491 |
| [dominance/monotone/prop.rs](../../native/vgc-core/src/solver/dominance/monotone/prop.rs) | 336 |
| [dominance/monotone/query.rs](../../native/vgc-core/src/solver/dominance/monotone/query.rs) | 134 |
| [dominance/monotone.rs](../../native/vgc-core/src/solver/dominance/monotone.rs) | 462 |
| [dominance/pp.rs](../../native/vgc-core/src/solver/dominance/pp.rs) | 341 |
| [dominance/tests/exact.rs](../../native/vgc-core/src/solver/dominance/tests/exact.rs) | 240 |
| [dominance/tests/joint.rs](../../native/vgc-core/src/solver/dominance/tests/joint.rs) | 534 |
| [dominance/tests/monotone.rs](../../native/vgc-core/src/solver/dominance/tests/monotone.rs) | 272 |
| [dominance/tests/pp.rs](../../native/vgc-core/src/solver/dominance/tests/pp.rs) | 170 |
| [dominance/tests/query.rs](../../native/vgc-core/src/solver/dominance/tests/query.rs) | 44 |
| [dominance/tests/support.rs](../../native/vgc-core/src/solver/dominance/tests/support.rs) | 256 |
| [mod.rs](../../native/vgc-core/src/solver/mod.rs) | 21 |
| [pp_domain/intern.rs](../../native/vgc-core/src/solver/pp_domain/intern.rs) | 117 |
| [pp_domain/mod.rs](../../native/vgc-core/src/solver/pp_domain/mod.rs) | 106 |
| [pp_domain/proof.rs](../../native/vgc-core/src/solver/pp_domain/proof.rs) | 150 |
| [pp_domain/tests.rs](../../native/vgc-core/src/solver/pp_domain/tests.rs) | 433 |
| [protect/lower.rs](../../native/vgc-core/src/solver/protect/lower.rs) | 305 |
| [protect/lower_cols.rs](../../native/vgc-core/src/solver/protect/lower_cols.rs) | 271 |
| [protect/mod.rs](../../native/vgc-core/src/solver/protect/mod.rs) | 326 |
| [protect/proof.rs](../../native/vgc-core/src/solver/protect/proof.rs) | 108 |
| [protect/tests/chains.rs](../../native/vgc-core/src/solver/protect/tests/chains.rs) | 452 |
| [protect/tests_support.rs](../../native/vgc-core/src/solver/protect/tests_support.rs) | 283 |
| [protect/upper.rs](../../native/vgc-core/src/solver/protect/upper.rs) | 306 |
| [protect/upper_rows.rs](../../native/vgc-core/src/solver/protect/upper_rows.rs) | 271 |
| [search/mod.rs](../../native/vgc-core/src/solver/search/mod.rs) | 593 |
| [search/ops/inherit.rs](../../native/vgc-core/src/solver/search/ops/inherit.rs) | 285 |
| [search/ops/lazy.rs](../../native/vgc-core/src/solver/search/ops/lazy.rs) | 163 |
| [search/ops.rs](../../native/vgc-core/src/solver/search/ops.rs) | 633 |
| [search/tests/certificates.rs](../../native/vgc-core/src/solver/search/tests/certificates.rs) | 517 |
| [search/tests/lazy.rs](../../native/vgc-core/src/solver/search/tests/lazy.rs) | 203 |
| [search/tests.rs](../../native/vgc-core/src/solver/search/tests.rs) | 463 |
| [signatures/analyzer.rs](../../native/vgc-core/src/solver/signatures/analyzer.rs) | 616 |
| [signatures/keys.rs](../../native/vgc-core/src/solver/signatures/keys.rs) | 348 |
| [signatures/mod.rs](../../native/vgc-core/src/solver/signatures/mod.rs) | 34 |
| [signatures/pp.rs](../../native/vgc-core/src/solver/signatures/pp.rs) | 32 |
| [signatures/protect_info.rs](../../native/vgc-core/src/solver/signatures/protect_info.rs) | 280 |
| [signatures/protect_methods.rs](../../native/vgc-core/src/solver/signatures/protect_methods.rs) | 308 |
| [signatures/tests.rs](../../native/vgc-core/src/solver/signatures/tests.rs) | 563 |
| [test/native-solver.test.ts](../../test/native-solver.test.ts) | 360 |
| [docs/optimization-records/README.md](../../docs/optimization-records/README.md) | 57 |
| [docs/optimization-techniques/state-reuse.md](../../docs/optimization-techniques/state-reuse.md) | 80 |
| docs/optimization-records/rust-pp-domains-2026-12-14.md | 134 |
