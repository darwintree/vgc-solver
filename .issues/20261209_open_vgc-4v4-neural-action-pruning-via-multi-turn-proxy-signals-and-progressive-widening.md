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
- 理论证明树估算表明：当高优先级排序结合非穷尽动态扩展，使主线有效分支因子 $B_{\text{main}} \le 5$ 时，完全信息 `4v4` 处于工程可计算区间（典型局 `10^4 ~ 10^6` cells）。

本 issue 规划一套**不依赖物种硬编码、不依赖终局胜负 RL 或海量人类录像**的轻量神经动作剪枝与动态扩展方案，并与现有 `BoundedSolver` 自然联合。

---

## 核心设计原则与硬约束

1. **禁止硬编码精灵（零样本跨规则/跨精灵泛化）**
   - 神经网络输入**不得**使用物种 ID Embedding、招式/道具/特性 ID 查表或针对特定精灵的手写特化规则。
   - 全部输入特征必须来自**通用规则与物理属性表示**（实值 HP/攻防速、属性组合、异常状态、能力阶级、招式类别/威力/命中/优先级/目标/效果族标志、道具与特性机制类特征、场域计时器，以及紧凑引擎实时计算的静态伤害%、免疫标志与全队对位信号），确保对未见精灵、新招式与新 VGC 赛制具备直接泛化能力。
2. **训练信号不依赖终局胜负效用与人类录像**
   - 不走高方差的 8 回合终局胜负自博弈 RL，也不以爬取海量人类录像为前置前提。
   - 借助高速紧凑引擎，通过**跨回合、非贪婪的短视界代理信号量（Multi-turn Proxy Signals）**自动批量生成高质量训练标签，专门服务于神经网络训练。
3. **非穷尽动态渐进扩展 + 严格语义隔离**
   - 神经网络输出动作优先级而非永久硬剪枝；搜索按优先级从窄主线起步，动态渐进拓宽动作集与随机尾分支。
   - 严格区分**工作界（Working Bounds）**与**认证界（Certified Bounds）**：未解锁全动作的节点不得污染现有 `JointMonoPpGroup` 单调支配缓存，也不得伪装成 `exact` 或严格安全 `converged` 证书。

---

## 技术方案

### 1. 面向神经网络训练的跨回合无胜负信号量

训练数据生成阶段利用紧凑引擎往后推演短视界（`1~3` 回合），构造三类不依赖终局胜负、但避免 1-ply 贪婪盲区的训练信号：

- **信号量 A：短视界多回合全队状态势能演化 $\Delta \Phi(s_t \to s_{t+h})$（$h = 2\sim 3$）**
  - 度量双方存活数与有效血量、**全队（含后排）对位压制与 Win-Con 权重**、不可逆资源消耗（气腰/果子/Mega/关键道具）、以及顺风/戏法空间/天气/场地计时器净优势。
  - 自然识别并奖励长线合理动作（保核撤退、晾着残血辅助防止免费放出高威胁后排、拖完对手顺风/空间计时器、压血线配合后排斩杀）。
- **信号量 B：短视界局部对抗悔值（Short-Horizon Minimax Regret）**
  - 以短视界势能 $\Phi$ 为叶节点得分，在 `1~2` 回合浅层零和矩阵上快速求解局部均衡，输出每个合法动作的对抗悔值 $\text{Regret}(a)$。
  - 避免网络只学到“欺负蠢对手的贪婪招”，而是学到经得起对手 Protect / 换人 / 集火反制的合理动作优先级。
- **信号量 C：纯动力学冗余与辅助预测信号**
  - 标出无正向机制打队友、免疫/空放、同目标全方位被严格支配动作作为强负样本；
  - 可选挂载辅助头预测下 1–2 回合状态演化，强化网络对跨回合机制的理解。

### 2. 通用无硬编码轻量神经网络

- **共享特征抽取**：在 `src/engine/` 下实现统一特征抽取函数，直接消费 `(StaticBattleContext, DynamicState, legalSideActions)`，训练数据生成与在线推理 100% 同源，彻底杜绝 train-serve skew。
- **输入表示**：`9` 个核心实体 token（双方 8 只精灵 + 1 全局场域）+ 合法动作物理/机制特征向量，**零物种/招式 ID 查表**。
- **网络结构与容量目标**：
  - **Tier 1（冷启动原型）**：`~0.2M` 参数（`d=64` 轻量 Entity Attention/MLP，FP32 `~0.7 MB`，单核 CPU 推理 `0.1~0.3 ms`）。
  - **Tier 2a（主力推荐）**：`~0.8M~1.0M` 参数（`3` 层 `d=128` Entity Transformer + 自回归双槽动作头 $p(a_1, a_2 \mid s) = p(a_1 \mid s) \cdot p(a_2 \mid s, a_1)$，FP32 `~3.3 MB`，单核 CPU INT8 `~0.7 ms`）。
- **推理集成**：导出 ONNX（`onnxruntime-node`）或纯 `Float32Array`/WASM 在同进程内同步运行；仅对高分支节点（如 `legalActions > 12`）触发调用，残局小节点零开销跳过。

### 3. 与 `BoundedSolver` 的联合方式

1. **无损排序模式**：接入 `src/engine/adapter.ts` 的 `legalActions` 动作排序钩子（升级 `createDoublesActionScorer`），保留全动作维度与严格 `[L, U]` 证书，直接加速 Double-Oracle 与证明前沿命中。
2. **非穷尽动态扩展模式**：在 `BoundedSolver` 节点上引入按优先级递增的活跃动作窗口（Action Progressive Widening），与现有 `bucketSmallTail` 随机尾分支渐进展开协同：
   - 节点未全解锁时仅维护工作界，解锁新动作时触发回溯刷新；
   - 通过完整合法动作空间单侧 Best-Response 扫描监控 `Full-Action BR Gap`（近似 Exploitability）；
   - 当进入 `<= 2v2` 残局或窗口扩满时，自动无缝退化回现有严格安全证书求解。

---

## 分阶段实施计划

- [ ] **Phase 1 — 通用特征与跨回合训练信号管线**
  - 设计零物种硬编码的状态与动作物理/机制特征 schema（共享于 `src/engine/`）。
  - 实现短视界（$h=1\sim 3$）跨回合势能 $\Phi$ 与局部对抗悔值标签生成器。
  - 在 30 场真实 VGC 录像（仅作评测验证，不硬编码）上核验训练信号本身对保核换人、Protect 拖计时器、留残血等长线动作的区分度。
- [ ] **Phase 2 — 轻量剪枝网络训练与泛化评测**
  - 先训 `Tier 1 (~0.2M)` 打通链路，再迭代至 `Tier 2a (~0.8M)`（含自回归双槽动作头）。
  - 核心评测指标：
    - `Oracle BR Recall@K` 与 `Equilibrium Support Recall@K`（基于 `rem=2` 精确残局真值）；
    - 留出真实录像上的 `Human Action Recall@K`（特别分列换人/守住/控场类长线动作）；
    - **跨精灵零样本泛化测试**（留出部分精灵物种完全不参与训练数据生成，验证 Recall 退化幅度）。
- [ ] **Phase 3 — 无损排序接入与回归验证**
  - 将网络推理接入 `adapter.ts` 的双打排序钩子，验证同进程 CPU 延迟（目标 `< 1 ms`）及对现有 `rem=2/3` 严格 `BoundedSolver` 的无损收敛提速。
  - 确保全量门禁（`typecheck` / `build` / `engine:coverage:strict` / `test:engine` / `test:native` / `test:async`）无回归。
- [ ] **Phase 4 — `BoundedSolver` 动态渐进扩展与 `4v4` 实测**
  - 实现动态动作窗口、工作界/认证界隔离与离线 `Full-Action BR Gap` 评估器。
  - 在真实 `2v2 / 3v2 / 3v3 / 4v4` 局面上输出 `Exploitability — Wall-clock` 权衡曲线，决定后续是否叠加 Conditional BR 或 Value Net 深度截断。

---

## 相关工作与差异化

- **PokaiTrainer（`arXiv:2608.29197`, 2026；仓内调研见 `docs/optimization-records/pokaitrainer-research-2026-09-08.md`）**：
  - 同为 Pokémon Champions VGC 双打 OTS，使用单遍分叉引擎（HP 分布压缩）+ 策略先验对双方动作做 Top-16 shortlist（并为换人与特殊机制保留配额）+ CFR 矩阵均衡搜索；实证表明“纯策略网络弱于浅层启发式，但配合均衡搜索可在 Showdown 天梯达到 1350–1400 Elo（峰值 1492）”，直接验证了“先验剪枝 + 均衡搜索”大路线的有效性。
  - **差异点**：PokaiTrainer 采用 `5.4M` 较重网络，依赖 `12.2` 万场人类录像 BC + `250 L40S-hours` 终局自博弈 RL，且采用固定截断（对手 16 动作、丢弃 `<2%` 尾概率），论文亦指出机制交互知识与策略知识争抢模型容量。
- **VGC-Bench（`arXiv:2506.10326`, 2025–2026）**：
  - 收集 33–70 万场 Gen 9 OTS VGC 录像评估 BC / Self-Play / Fictitious Play / Double Oracle；核心发现是纯学习模型在单队伍镜像局可击败职业选手，但队伍多样性增加或面对未见队伍时性能明显退化、可被剥削度上升。
- **通用博弈与短视界学习先例**：
  - **SMAB**（Saffidine et al., *Alpha-Beta Pruning for Games with Simultaneous Moves*）与 **No-Press Diplomacy（SearchBot / DORA / Cicero）** 分别对应同时行动上下界 LP 剪枝与 Policy Top-K 局部均衡搜索；**HuRL**（`arXiv:2106.02757`）从理论上研究了短视界启发势能重塑与悔值缩减。

**本方案的核心差异化（待实证验证的新假设）**：
1. **零物种 ID 硬编码 + 物理特征解耦**：由紧凑引擎直出实值属性、伤害%、免疫与全队对位特征，避免机制查表与策略能力争抢容量，正面应对 VGC-Bench 与 PokaiTrainer 暴露的跨阵容泛化瓶颈。
2. **零人类录像、无终局胜负的代理训练信号**：以引擎生成的短视界（`2~3` 回合）跨回合势能与局部 Minimax Regret 替代十万级录像 BC 与百 GPU 小时终局 RL。
3. **动态渐进拓宽 + 工作界/认证界隔离**：取代静态 Top-16 / 丢尾截断，保留可监控的 `Full-Action BR Gap` 并在 `<= 2v2` 残局无缝闭合严格 `[L, U]` 证书。

---

## 开放问题与风险

- 跨回合势能 $\Phi$ 的具体项构成与权重敏感性需通过消融实验验证，避免引入新的隐性贪婪偏差。
- 极端均势重度混合局（$B_{\text{main}} > 8$）下，仅靠动作剪枝可能仍需后续叠加浅层 Value 截断或随机分支压缩。
- OTS 赛制下开局未揭露后排（$\binom{4}{2}=6$）的不完全信息问题留作后续扩展，本阶段先在完全信息下打通闭环并预留状态接口。