---
# This section is managed by the CLI. Do not edit manually.
id: "9076146e-29ca-4909-a20b-84fd484bcc0a"
title: "VGC 4v4 neural action pruning via multi-turn proxy signals and progressive widening"
status: "open"
priority: "high"
labels: ["FEATURE REQUEST", "NEEDS-TRIAGE"]
created_at: "2026-12-09T05:33:00Z"
updated_at: "2026-12-09T05:39:00Z"
---
## 背景与求解可扩展性动机

当前紧凑引擎（`src/engine/*`）与有界求解器（`BoundedSolver`）在 VGC `<= 3v3` 残局上已完成验证（`rem = 2` 20 局在 3s 下收敛 `10/20`、30s 收敛 `11/20`），但向完整 `4v4` 对局扩展时面临组合动作空间与深度双重瓶颈：

- 基于仓库内 30 场真实 Champions VGC Bo3 录像统计：`4v4` 中位对局深度为 `8` 回合，单方原始合法动作数 `100~170`（单回合矩阵 `2,500~25,000` 格），但实战合理动作集仅约 `6~12` 个。
- 理论证明树估算表明：当动作候选排序结合非穷尽渐进扩展，使主线有效分支因子 $B_{\text{main}} \le 5$ 时，完全信息 `4v4` 处于工程可计算区间（典型局 `10^4 ~ 10^6` cells）。

本 issue 规划一套**基于 Direct Future Prediction（DFP）多维未来代理信号预测、零物种 ID 硬编码、可插拔后端与严格安全隔离**的轻量神经动作剪枝与渐进扩展方案，并与现有 `BoundedSolver` 协同工作。

---

## 核心设计原则与硬约束

1. **禁止物种/招式/道具/特性 ID 硬编码（零样本泛化）**
   - 神经网络输入**不得**包含任何 per-species / per-move / per-item / per-ability ID 查表 Embedding 或名称哈希参数。
   - 全部输入特征必须来自**通用规则与物理属性表示**（实值 HP/攻防速、18 属性多热、异常状态、能力阶级、约 25–30 个通用机制族标志、通用道具/特性机制标志、场域计时器，以及紧凑引擎实时计算的伤害%、OHKO/2HKO、免疫/吸收、气腰阻断、Guaranteed-Fail 与速度顺位），确保对未见精灵、新招式与规则变更具备零样本泛化能力。
2. **DFP 范式：预测多维未来代理信号，而非直接模仿高精度 Nash 策略**
   - 不试图让轻量网络直接拟合高方差 8 回合终局胜负 RL 或精确 Nash 混合策略分布，也不依赖海量人类录像作为前置训练集。
   - 利用紧凑引擎针对紧凑高威胁对手反制池（`8~12` 个代表性对手动作）进行短视界推演，为 `(state, action)` 生成 **5 维未来代理信号矩阵**：
     - `deltaAlive`（存活数净演化）
     - `deltaEffectiveHp`（全队含后排有效血量/对位净演化）
     - `deltaFieldControl`（顺风/戏法空间/天气/场地/墙/钉等场控净演化）
     - `deltaResources`（气腰/果子/Mega/PP 等不可逆资源净演化）
     - `underPressureSurvival`（面对高威胁对手反制池最坏/分位压制下的保核生存指标）
3. **合成训练数据 + 物种级严格零样本切分 + 录像严格评测隔离**
   - 训练与验证数据来自**合成多样化 Champions 4v4 队伍池**（覆盖顺风、空间、天气、场地、威吓轮转、掩护重定向、击掌/守住、Mega 等原型）与混合策略引擎推演。
   - 按基础种（Mega 形态绑定基础种）做确定性 `train / holdout` 物种级切分，零样本测试集与训练集物种无任何交集。
   - 仓库内 `data/champions-replays/doubles/` 的 30 场真实录像**严格仅作只读评测集（evaluation-only）**，绝不作为训练或调参抄写来源。
4. **渐进扩展 + 低成本单侧 BR 扫描 + 严格工作界/认证界隔离**
   - 剪枝头仅作为动作排序与非穷尽渐进扩展（Progressive Widening）先验；在搜索节点上结合低成本 $O(m|A|)$ 单侧 Best-Response 扫描（针对小规模对手支撑集 $m$），及时捞回可能遗漏的反制动作。
   - 严格区分**工作界（Working Bounds）**与**认证界（Certified Bounds）**：未展开全动作的节点不得写入或污染 `JointMonoPpGroup` 单调支配缓存，也不得标记为 `exact: true` 或严格安全 `converged: true` 证书。

---

## 技术方案

### 1. 共享零 ID 结构化特征编码（`src/pruning/features.ts`）

- **唯一真源（Zero Train-Serve Skew）**：在 `src/pruning/features.ts` 实现确定性、零 ID 特征抽取器 `extractBattleFeatures(ctx, state, sideIdx, legalActions)`，直接消费 `(StaticBattleContext, DynamicState, sideIdx, legalActions)` 并输出扁平 `Float32Array` 张量。
- **9 个实体 Token（`ENTITY_COUNT = 9`）**：
  - `0..3`：己方 4 只精灵（前排 0/1 优先，后排 2/3，不足补零）；
  - `4..7`：对方 4 只精灵（同布局）；
  - `8`：全局场域 Token（天气/场地/空间/重力/双墙/顺风/钉子/Mega 可用状态/存活计数/规则集）。
  - 所有精灵与场域维度严格采用物理数值与通用机制类标志，零 ID 查表。
- **联合双槽动作特征（`SideAction`）**：
  - 编码双方槽位动作类型（move / switch / pass / mega）、换上精灵的物理对位/速度/抗性/钉子风险；
  - 编码招式物理属性（分类/有效威力/命中/优先级/AOE/接触/声音/穿守住）与约 25–30 个通用机制族标志（Protect、Wide Guard、Quick Guard、破防、击掌/畏缩先制、重定向、顺风、空间、天气、场地、降速、降攻、挑衅/再来一次/干扰、游击换人、强行吹飞、回复、强化、开墙、破墙、去道具、撒钉/清钉、帮手、异常状态、反伤/自降等）；
  - 由引擎实时计算回合预期（对敌 0/1 期望伤害%、OHKO/2HKO、免疫/吸收、气腰/结实阻断、必失败检测如非首回合 Fake Out / 已开顺风或重复天气场地、速度对比）以及双槽协同特征（集火同目标、联合击杀/伤害溢出、AOE+守住配合、误伤队友检测、双换人/双守住）。

### 2. DFP 多维代理信号与训练数据管线

- **紧凑高威胁对手反制池（Counter-Pool）**：在每个决策状态，利用轻量物理评估从对手合法动作中筛选 `8~12` 个高威胁代表性动作（涵盖高伤点杀、AOE、Protect/守住、先制/控速、换人/轮转等）。
- **多回合短视界代理信号矩阵**：使用紧凑引擎向前推演 `1~3` 回合，记录每个候选 `(state, action)` 针对对手反制池的 5 维代理信号向量 `(deltaAlive, deltaEffectiveHp, deltaFieldControl, deltaResources, underPressureSurvival)` 及统计摘要（均值、分位数、最坏响应），形成 `(state, action) -> R^5` 监督信号。
- **混合策略轨迹采样**：基于合成 Champions 4v4 队伍池（物种级 train/holdout 切分），在紧凑引擎内用混合策略（启发式偏置 + Softmax 噪声 + 探索）滚动生成覆盖 `4v4 / 4v3 / 3v3 / 3v2`、深度 `1..10` 的常规回合决策状态（`phase.kind === 'turn'`）。

### 3. 共享编码器与两阶段剪枝决策路径

- **共享编码器**：基于 9 个实体 Token（Entity Attention / Transformer）+ 联合双槽动作向量编码状态-动作交互表示，输出每个合法动作的 5 维预测代理信号 $\hat{y}(s, a) \in \mathbb{R}^5$。
- **剪枝决策路径**：
  1. **多视角并集基线（Phase 1/2 起步验证）**：直接对预测（或离线真值）5 维信号应用多视角聚合（激进进攻 / 保守生存 / 场控轮转 / 均衡综合四视角取 Top-K 并集），无需额外端到端策略标注即可独立验证特征与代理信号骨干的有效性。
  2. **轻量非线性剪枝头（Phase 2 进阶对比）**：在已冻结或联合微调的共享表征之上挂载轻量非线性剪枝头，使用小规模 `rem=2` 精确残局的均衡支撑集与 Oracle BR 真值微调，并与多视角并集基线做严格对照消融。

### 4. 可插拔训练与同步推理后端

- **训练后端（Python PyTorch）**：通过 `uv` 管理 Python 环境，自动探测并适配 `mps` / `cuda` / `cpu` 设备进行训练与消融实验；训练数据通过 TS 特征抽取器离线导出，确保训练与在线推理特征 100% 一致。
- **TS 同步推理接口（`ActionPruningModel`）**：
  - 定义于 `src/pruning/features.ts`，消费 `ExtractedFeatures` 同步返回动作分数与可选多维信号矩阵；
  - 优先提供零外部依赖的纯 `Float32Array` 推理后端（含本地线性/MLP 权重校验与单线程 `< 1 ms` 验证），后续可无缝接入 ONNX Runtime（`onnxruntime-node`）后端而不改动特征与搜索接口；
  - 仅在分支较大的节点（如 `legalActions.length > 12`）触发，小节点零开销跳过。

### 5. 与 `BoundedSolver` 的搜索集成与安全边界

- **无损排序接入**：作为 `createDoublesActionScorer` 的可插拔升级，不删除任何合法动作，仅改善 Double-Oracle 与前沿扩展顺序，完整保留严格 `[L, U]` 认证界。
- **渐进扩展 + $O(m|A|)$ 单侧 BR 扫描**：
  - 对高分支节点按先验排序从窄动作窗口起步渐进拓宽；
  - 在小规模对手支撑集（大小 $m$）上以 $O(m|A|)$ 代价定期扫描己方未展开动作中的潜在最佳应对（Single-Sided BR Scan），防止关键冷门反制动作被长期饥饿；
  - 严格隔离工作界与认证界：仅当节点双方窗口均完全展开、且未依赖未认证剪枝前置缓存时，才允许参与 `JointMonoPpGroup` 缓存并标记严格安全收敛证书。

---

## 分阶段实施计划与 Go/No-Go 门禁

- [ ] **Phase 1 — 零 ID 特征、合成队伍池与离线代理信号 Go/No-Go 验证**
  - 完成 `src/pruning/features.ts`（9 实体 Token + 联合动作特征 + `ActionPruningModel` / `Float32LinearInferenceStub`）。
  - 完成 `src/pruning/team-pool.ts`（合成多样化 Champions 4v4 队伍池、物种级 train/holdout 切分、混合策略引擎状态采样）。
  - 完成 5 维 DFP 代理信号生成器与多视角并集离线评估脚本。
  - **Phase 1 Go/No-Go 门禁**：在进入 Phase 2 PyTorch 训练之前，离线 DFP 代理信号 + 多视角并集剪枝器必须在以下两项基准上**显著超越现有 `createDoublesActionScorer`**：
    1. **30 场只读真实录像**：`Human Action Recall@K`（按 `Protect` / `Switch` / `Speed-control` / 整体分列）；
    2. **精确 `rem=2` 残局真值集**：`Equilibrium Support Recall@K`、`Oracle BR Recall@K` 与 `False-Safe Rate`。
- [ ] **Phase 2 — PyTorch DFP 模型训练与泛化评测**
  - 在通过 Phase 1 门禁后，使用 `uv` + PyTorch（`mps`/`cuda`/`cpu`）训练共享编码器预测 5 维未来代理信号，验证多视角并集基线 vs 轻量非线性残局微调头的增益。
  - 验证物种级 `holdout` 集上的零样本泛化退化幅度，以及导出纯 `Float32Array` 权重在 TS 侧的数值一致性与推理延迟。
- [ ] **Phase 3 — 无损排序接入与回归验证**
  - 将 `ActionPruningModel` 接入 `adapter.ts` 的双打动作排序钩子（`legalActions > 12` 触发），验证 `rem=2/3` 严格 `BoundedSolver` 的无损收敛提速与全量门禁（`typecheck` / `build` / `engine:coverage:strict` / `test:engine` / `test:native` / `test:async`）。
- [ ] **Phase 4 — `BoundedSolver` 渐进扩展、$O(m|A|)$ 单侧 BR 扫描与 `4v4` 实测**
  - 实现动态动作窗口、$O(m|A|)$ 单侧 BR 扫描及工作界/认证界严格隔离；
  - 在 `2v2 / 3v2 / 3v3 / 4v4` 局面上评估 `Exploitability — Wall-clock` 权衡曲线与残局证书闭合行为。

---

## 相关工作与差异化

- **PokaiTrainer（`arXiv:2608.29197`, 2026；仓内调研见 `docs/optimization-records/pokaitrainer-research-2026-09-08.md`）**：
  - 证明“策略先验剪枝 + 均衡搜索”在 Champions VGC 有效，但依赖 `5.4M` 较重网络、`12.2` 万人类录像 BC 与 `250 L40S-hours` 终局 RL，采用固定截断（对手 16 动作、丢尾 `<2%`），且机制知识与策略知识争抢容量。
- **VGC-Bench（`arXiv:2506.10326`, 2025–2026）**：
  - 指出队伍多样性升高或面对未见队伍时纯学习模型可被剥削度上升、跨阵容泛化不足。
- **DFP（Direct Future Prediction, Dosovitskiy & Koltun）与局部博弈搜索先例（SMAB / SearchBot / HuRL）**：
  - 本方案将 DFP 的多维未来指标预测思想与紧凑引擎反制池结合：网络只预测结构化、物理可解释的 5 维代理信号（`deltaAlive / deltaEffectiveHp / deltaFieldControl / deltaResources / underPressureSurvival`），把高精度的混合策略平衡与安全性留给 `BoundedSolver` 的渐进扩展与 $O(m|A|)$ BR 扫描。

---

## 开放问题与风险

- 5 维代理信号各自的定义口径（特别是 `deltaEffectiveHp` 的对位权重与 `underPressureSurvival` 的反制池分位数）需在 Phase 1 Go/No-Go 门禁上通过离线指标验证，防止隐性贪婪偏差。
- 极端均势重度混合局下，若主线有效分支仍偏大，后续可能需叠加浅层 Value 截断或随机分支压缩。
- OTS 赛制下开局未揭露后排（$\binom{4}{2}=6$）的不完全信息问题留作后续扩展，当前先在完全信息下打通闭环并保持接口干净。