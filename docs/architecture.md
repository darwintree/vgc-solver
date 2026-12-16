# 求解器原理与代码导航

## 项目方向与优化原则

项目定位于**严格可证明的 Pokémon（含 VGC 双打）残局分析与 anytime 求解器**：给定任意局面，随着计算预算推进，持续收窄严格成立的胜率区间 `[L, U]` 与可行决策范围；对于复杂度超出当前算力的局面，诚实保持宽区间而不伪造精确度。输出不仅限于根节点单值区间，还包括单动作承诺区间/后悔度、纳什均衡权重上界与严格排除、条件应对反制，以及具体决策组合 `(a, b)` 的后继胜率区间。

优化以[求解可扩展性（Solver Scalability）](../CONTEXT.md)为导向，通过算法工程（Algorithm Engineering）的设计、分析、实现与实验评估循环推进。每个方案需说明它为何有助于更长对战或更大决策空间的求解，并用正确性分析与性能实验验证收益及适用边界；算法工程的方法论参见 [Dagstuhl](https://www.dagstuhl.de/13391)。

- **证书底线与调度 hint 分离**：所有 `[L, U]` 区间、动作排除与均衡权重上界必须 100% 由严格博弈与规则证明给出，绝不允许启发式估值或无证书剪枝污染结果；启发式动作排序与轻量采样 rollout 可作为纯调度 hint 保留，用于决定展开顺序，但必须可配置开关并如实上报耗时/调用统计。
- 优先选择有助于求解可扩展性的通用改进。例如，基于状态、行动、概率和价值界减少计算量，或改进计算模块实现以提高执行效率；保持对战规则、局面输入及求解结果保证，不为特定局面定制答案。
- 评估优化时说明其适用条件与 anytime 曲线表现（跨 1s / 3s / 10s / 30s 预算的胜率宽度、决策范围收窄与内存占用），并区分资源上限、吞吐瓶颈与证明本质障碍。
- 允许有收益且可证明正确的受限优化，但应由实际状态或规则条件决定是否启用，条件不满足时保留正确路径。将局部假设限制在适用范围内，避免成为整个求解器的前提。

## 可扩展性优化工作流程

“可扩展性优化”默认包含以下完整流程。优化对象、预算和精度沿用本轮已确定的要求；缺失时先查对应 benchmark 约定，仍不明确的验收条件需在测量前明确。

1. **复现与诊断**：按 [benchmark 指南](benchmarking.md)记录基线，沿实际调用路径定位瓶颈，以测量证据区分已确认原因和待验证假设。
2. **改进**：依据上述原则选择并实施方案，明确预期改善、正确性依据及适用边界。具体方法由诊断与实验证据决定。
3. **验证与迭代**：完成 [项目验证要求](../AGENTS.md#验证与交付)，在相同输入和测量口径下比较目标项及相关回归项；根据证据继续改进，直到达到本轮目标或确认存在无法继续的阻碍。未达标时保留原验收口径。
4. **记录与交付**：在 [优化记录](optimization-records/README.md)中保存复现条件、前后结果、正确性证据、收益与退化、可推广性和未解决项。交付时明确区分目标达成、部分改善与阻塞。

## 当前求解模型

使用 `@pkmn/sim@0.11.2`（及 `@pkmn/mods@0.11.2` 中的官方 `champions` 规则模组）作为战斗规则真值引擎，并在每个回合求解零和矩阵博弈：

\[
Q_s(a,b)=\sum_{s'}P(s'\mid s,a,b)V(s'),\qquad V(s)=\operatorname{val}(Q_s).
\]

## 随机分支

求解器不会枚举 PRNG 种子。对每个行动组合，它会：

1. 用 `battle.toJSON()` 保存当前状态；
2. 用 `Battle.fromJSON()` 从同一状态重放；
3. 拦截本回合实际发生的 `random(n)` / `randomChance(p, q)`；
4. 当前随机分支就地继续，其它分支排队重放；在已审计的模拟器方法中合并等价随机结果，省略无回调的空事件排序；
5. 未结束的分支按相同后继状态合并并递归求值；终局按胜／负／平效用合并概率，直接计入期望收益。

exact 求解中，子状态在必胜行或纯鞍点证书成立时停止展开，其余状态补齐矩阵求解；根节点返回完整收益矩阵和双方策略。

bounded 求解按[证明前沿](optimization-techniques/bounded-search.md)逐格展开，极值纯策略候选可优先跨回合验证，一般证明先补充当前矩阵信息。同步 native 路径用可续跑游标保留已完成后继及剩余概率质量：未完成质量按 `[-1,1]` 计入安全界，不必等整格枚举结束才回传。受审计的一回合终局包络还可在生成后继前收窄格子；节点独立准入，同一节点内共享各招式的原生概率数值摘要。每个未缓存招式用新恢复的 Battle 计算，不跨 HP 状态共享可变模拟器。包络包含受限反伤存活条件，只提供区间，不提供完整分布或 exact 证书。根达到容差即可停止，完整行动维度与所有未知部分保留。随机树与状态空间仍可能随局面复杂度迅速增长。

exact、worker 和未提供游标的自定义 adapter 继续使用完整 `enumerateTurn` 路径。同步 native 游标从回合起点重放随机前缀，不保存中途 Battle，也不使用 PP 转移模板；这项绕过不影响完整枚举路径已有的 PP 复用。原生规则审计失败时，依赖该审计的包络、缓存与事件计划不启用；模拟器等价捷径另按方法身份和回调守卫逐项回退。

## 文件结构

```text
src/engine/              紧凑单遍分叉对战计算引擎（Pokémon Champions 基线、单双打/换人/Mega 进化、compute/certified/pruned 模式与覆盖率审计，见 docs/adr/0001-compact-branching-battle-engine.md）
src/showdown-adapter.ts  Showdown 状态复制、合法行动、随机分支枚举
src/branching-prng.ts    可回放且可分叉的 PRNG facade
src/progressive-transition.ts  同步 bounded 的渐进转移与剩余概率质量
src/terminal-envelope.ts  节点准入、共享原生概率摘要与受限反伤终局区间
src/empty-events.ts      空事件消除与原生方法检查
src/simulator-optimizations.ts  副作用与伤害随机结果的等价合并
src/matrix-game.ts       零和矩阵 simplex、数值证书与小矩阵回退
src/solver.ts            同步状态递归、缓存与价值证书剪枝
src/async-solver.ts      异步转移调度与状态依赖管理
src/bounded-solver.ts    有界区间搜索与证明前沿选择
src/async-bounded-solver.ts  worker 支持的一层区间展开
src/transition-pool.ts   常驻工作线程池与批量派发
src/pp-transition-cache.ts  受审计的 PP 转移模板复用
src/event-plan.ts        事件处理函数索引
src/stock-rule-profile.ts  跨线程规则一致性检查
src/cases.ts             基础局面与六个突袭扩展局面
src/demo.ts              命令行输出
src/benchmark.ts         局面及 PP 可选的性能基准
native/vgc-core/src/     原生 Rust 战斗引擎、多线程内存有界求解器（solver/search/、solver/dominance/）与磁盘持久证明引擎（solver/persistent/）
native/vgc-core/src/bin/vgc-proof.rs  独立可续跑持久证明 CLI（start / resume / inspect / verify）
```

## 当前边界

这是小状态空间的残局 Demo，提供精确和有界搜索，不是完整生产求解器：

- 支持测试局面会触发的有限离散随机调用；无参数的连续 `random()` 暂不支持；
- 当前自动行动生成只处理双方各一只 active 的招式选择，尚未实现完整换人、6 选 3、双打行动空间；显式双打和换人命令的测试验证的是转移层；
- 假设残局由 PP 保证有限；若存在真正可再生的循环，需要改为随机博弈不动点求解；
- 矩阵求解使用双精度浮点数及收益证书校验，不是有理数符号求解；
- 状态序列化和随机等价优化依赖固定的模拟器实现。升级依赖需重新审计；不匹配的原生方法会保留原模拟路径。

已采用方法的原理、例子与适用边界见[优化技术](optimization-techniques/README.md)，历次实验见[优化记录](optimization-records/README.md)；测量方式见[benchmark 指南](benchmarking.md)。
