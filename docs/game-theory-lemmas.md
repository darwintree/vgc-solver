# 博弈论与有界证明引理库

本文沉淀求解器设计、剪枝与证明推演中反复使用的**零和博弈论与区间搜索引理**（编号 `L1`–`L8`）。每条引理明确前提、给出可直接核验的证明，并标注常见误区及与本仓库合同的对应关系，避免在算法推演中重复踩坑或混淆单回合正规式与多回合扩展式语义。

---

## 记号与模型

- **单回合有限双人零和正规式博弈** $G = (A, B, M)$：P1（极大化方）行动集 $A$，P2（极小化方）行动集 $B$，收益矩阵 $M \in [-1, 1]^{A \times B}$（P1 得 $M_{ij}$，P2 得 $-M_{ij}$）。混合策略空间记为 $\Delta(A), \Delta(B)$。
- **博弈值与均衡集**：
  $$v^* = \operatorname{val}(M) = \max_{x \in \Delta(A)} \min_{j \in B} x^\top M_{\cdot j} = \min_{y \in \Delta(B)} \max_{i \in A} M_{i \cdot} y.$$
  P1 最优（maximin）策略集记为 $X^*(G)$，P2 最优（minimax）策略集记为 $Y^*(G)$。给定均衡 $(x^*, y^*) \in X^*(G) \times Y^*(G)$，记支撑集 $S_1 = \operatorname{supp}(x^*)$、$S_2 = \operatorname{supp}(y^*)$。
- **区间矩阵**：$L, U \in [-1, 1]^{A \times B}$ 逐元满足 $L_{ij} \le M_{ij} \le U_{ij}$（对应 [有界搜索](optimization-techniques/bounded-search.md) 中每个行动格的安全区间，未展开格默认 $[-1, 1]$）。
- **有限多回合随机零和博弈**（有限 PP / 无可再生循环）：每个非终局状态 $s$ 满足 Bellman 方程
  $$Q_s(a, b) = \sum_{s'} P(s' \mid s, a, b)\, V^*(s'), \qquad V^*(s) = \operatorname{val}(Q_s).$$

---

## 一、单回合精确零和矩阵博弈（Normal-Form）

### L1：零和均衡的矩形性、值唯一性与无差异原理

**陈述**：有限双人零和博弈 $G=(A, B, M)$ 有唯一博弈值 $v^*$；全部纳什均衡构成凸乘积集 $X^*(G) \times Y^*(G)$（可互换性）。对任意均衡 $(x^*, y^*)$，满足：
$$\forall i \in S_1:\; (M y^*)_i = v^*, \qquad \forall j \in S_2:\; ((x^*)^\top M)_j = v^*.$$

**证明**：由 von Neumann 极小极大定理存在唯一 $v^*$ 及非空凸紧集 $X^*, Y^*$。对任意 $(x^*, y^*) \in X^* \times Y^*$，因 $M_{i\cdot} y^* \le v^*$ 对所有 $i \in A$ 成立且 $\sum_{i \in S_1} x^*_i (M y^*)_i = (x^*)^\top M y^* = v^*$、$x^*_i > 0$，必有每一项 $(M y^*)_i = v^*$；列侧对称。

**推论 L1.1（混合均衡的非严格性）**：任何支撑集大小 $\ge 2$ 的混合纳什均衡**永远不是**严格纳什均衡（strict Nash equilibrium）。严格纳什均衡要求均衡策略是对手策略的**唯一**最优回应，而混合均衡中支撑集内各纯行动与任意混合收益均为 $v^*$。

---

### L2：行动子集的价值单调性与保支撑不变性

**陈述**：
1. **单调性**：对任意非空子集 $A' \subseteq A$、$B' \subseteq B$，有
   $$\operatorname{val}(A', B) \le \operatorname{val}(A, B) \le \operatorname{val}(A, B').$$
   （缩减己方行动不提值；缩减对手行动不降值。）
2. **保支撑不变性**：若子集包含某个原均衡 $(x^*, y^*)$ 的支撑，即 $S_1 \subseteq A' \subseteq A$ 且 $S_2 \subseteq B' \subseteq B$（无论对称还是非对称删减），记 $G' = (A', B', M|_{A' \times B'})$，则：
   - $\operatorname{val}(G') = v^*$（博弈值严格不变）；
   - $(x^*|_{A'}, y^*|_{B'})$ 仍是 $G'$ 的纳什均衡。

**证明**：
- 单调性直接由 $\Delta(A') \subseteq \Delta(A)$ 及 $\min_{j \in B} \le \min_{j \in B'}$ 得。
- 保支撑不变性：$x^* \in \Delta(A')$ 且 $\forall j \in B' \subseteq B$ 有 $(x^*)^\top M_{\cdot j} \ge v^*$；$y^* \in \Delta(B')$ 且 $\forall i \in A' \subseteq A$ 有 $M_{i \cdot} y^* \le v^*$；又 $(x^*)^\top M y^* = v^*$，故 $(x^*|_{A'}, y^*|_{B'})$ 是 $G'$ 的均衡且 $\operatorname{val}(G') = v^*$。

**推论 L2.1（单回合零和博弈不存在“0% 权重行动的核威慑改值”）**：
若行动 $D \in A$ 满足 $x^*(D) = 0$（即 $D \notin S_1$），即使 $D$ 似乎在“威慑”对手的 0% 权重行动 $C \in B$，删除 $D$ 并保留 $C$ 后：
- $\operatorname{val}(A \setminus \{D\}, B) = v^*$ **绝不改变**；
- 对手切到 $C$ 对阵 $x^*$ 的收益为 $-(x^*)^\top M_{\cdot C} = -\sum_{i \in S_1} x^*_i M_{i, C} \le -v^*$，根本不含 $D$ 项，**对手不可能借 $C$ 剥削 $x^*$**。

**极小反例（说明删除 $D$ 的真实效果）**：
$$M = \begin{pmatrix} & T & C \\ S & 0 & 0 \\ D & -1 & +10 \end{pmatrix}$$
原博弈 $v^* = 0$，$X^*(G) = \{(1, 0)\}$（$D$ 在所有均衡中权重均为 0%），$Y^*(G) = \{(1-q, q) : 0 \le q \le \tfrac{1}{11}\}$。删除 $D$ 保留 $C$ 得 $M' = \begin{pmatrix} 0 & 0 \end{pmatrix}$：价值仍为 $0$，P2 切到 $C$ 不能伤害 P1；真正的变化是纯 $C$ 成了 **P2 的伪最优策略**（属于 L3）——若 P2 在原博弈真的打 $C$，被 $D$ 惩罚的是 **P2**（$+10$），而非 P1。

> 多回合扩展式博弈中真正存在的“非均衡路径威慑”见 **L7**，与单回合 0% 权重行有本质区别。

---

### L3：删除非支撑行动下的均衡集变化、伪均衡与弱支配消元

**陈述**：在 $S_1 \subseteq A' \subseteq A$、$S_2 \subseteq B' \subseteq B$ 下，记 $G' = (A', B', M|_{A' \times B'})$：
1. **仅删 P1 非支撑行动**（$B' = B$）：$X^*(G') = X^*(G) \cap \Delta(A') \subseteq X^*(G)$（P1 不产生伪策略），但 $Y^*(G') \supseteq Y^*(G)$（P2 可能产生伪策略）。
2. **仅删 P2 非支撑行动**（$A' = A$）：$X^*(G') \supseteq X^*(G)$（P1 可能产生伪策略），$Y^*(G') = Y^*(G) \cap \Delta(B') \subseteq Y^*(G)$（P2 不产生伪策略）。
3. **双边删减**（如缩至 $S_1 \times S_2$）：双方都可能出现只在 $G'$ 成立、在原博弈 $G$ 中会被外部行动剥削的**伪均衡策略**（当且仅当 $G'$ 存在多个均衡／退化时发生）；但 $\operatorname{val}(G') = v^*$ 始终不变。
4. **对比——零和弱支配消元不产生伪均衡**：若行 $i$ 被另一保留行 $k$ 弱支配（$\forall j \in B:\, M_{ij} \le M_{kj}$），则删除行 $i$ 不仅保持 $\operatorname{val}(G') = v^*$，而且 **$G'$ 的每一个均衡 $(x', y')$ 补零抬升后仍是 $G$ 的精确均衡**（对任意列支配同理，且可迭代进行）。

**证明**：
- 1–3：因 $\operatorname{val}(G') = v^*$，$Y^*(G') = \{y \in \Delta(B') : M_{i\cdot} y \le v^*\;\forall i \in A'\}$。缩减 $A'$ 会减少对 $y$ 的约束不等式，故放宽 $Y^*$；缩减 $B'$ 对 $X^*$ 对称。
- 4（弱支配）：设 $(x', y')$ 是 $G' = (A \setminus \{i\}, B)$ 的均衡。对已删行 $i$，因 $M_{ij} \le M_{kj}$ 且 $y'_j \ge 0$，有 $(M y')_i \le (M y')_k \le v^*$（$k$ 仍在 $A'$ 中）；列约束未删，故 $(x', y')$ 仍是 $G$ 的精确均衡。

**伪均衡极小反例**：
$$M = \begin{pmatrix} & b_1 & b_2 & b_3 \\ a_1 & 0 & 0 & -1 \\ a_2 & 0 & 0 & +1 \end{pmatrix}$$
原博弈 $v^* = 0$，$(x^*, y^*) = \bigl((\tfrac12, \tfrac12), (\tfrac12, \tfrac12, 0)\bigr)$，支撑 $S_1 = \{a_1, a_2\}, S_2 = \{b_1, b_2\}$。缩至 $S_1 \times S_2$ 得全零 $2 \times 2$ 矩阵，值仍为 $0$，但 $(a_1, b_1)$ 成为伪均衡：在原博弈中 $a_1$ 会被 $b_3$ 剥削至 $-1$。

**仓库对应**：[src/matrix-game.ts](../src/matrix-game.ts) 的 `reduceDominated` 依据 L3(4) 执行迭代弱支配消元，因此无需担心伪均衡。

---

### L4：单侧 Best-Response 充要证书（Double-Oracle 验证定理）

**陈述**：设 $(x, y) \in \Delta(A) \times \Delta(B)$，支撑 $S_1 = \operatorname{supp}(x)$、$S_2 = \operatorname{supp}(y)$，记 $v = x^\top M y$。则 $(x, y)$ 是全博弈 $G=(A, B, M)$ 的精确纳什均衡且 $v = v^*$，**当且仅当**十字区域 $(S_1 \times B) \cup (A \times S_2)$ 满足：
$$\forall j \in B:\; \sum_{i \in S_1} x_i M_{ij} \ge v, \qquad \forall i \in A:\; \sum_{j \in S_2} M_{ij} y_j \le v.$$

**证明**：必要性直接由均衡定义得。充分性：
$$v \le \min_{j \in B} x^\top M_{\cdot j} \le \max_{x' \in \Delta(A)} \min_{j \in B} (x')^\top M_{\cdot j} = v^* = \min_{y' \in \Delta(B)} \max_{i \in A} M_{i \cdot} y' \le \max_{i \in A} M_{i \cdot} y \le v.$$
不等式链两端夹逼为等号，故 $v = v^*$ 且 $x \in X^*(G),\, y \in Y^*(G)$。

**推论**：
- **L4.1（外×外块无关性）**：一旦上述条件满足，$(A \setminus S_1) \times (B \setminus S_2)$ 中所有单元无论取何值（$+1$、$-1$ 或任意实数），都**不影响** $v^*$ 或 $(x, y)$ 的均衡性（最多影响是否存在其他均衡），且自动排除 L3 中的伪均衡。
- **L4.2（纯鞍点与必胜行特例）**：$|S_1| = |S_2| = 1$ 即 [exact-certificates.md](optimization-techniques/exact-certificates.md) 中的纯鞍点证书；$|S_1| = 1$ 且该行全为 $+1$ 即必胜行证书。
- **复杂度与合同边界**：$O(|S_1||B| + |A||S_2|)$ 是**已拿到候选解后的验证成本**，不是 Double Oracle 最坏情况的发现成本（最坏仍可达 $O(|A||B|)$）。此外，本仓库的 `Exact Solver` 根节点合同与 `BoundedSolver` 的 `exact: true` 标志要求计算**完整 $A \times B$ 收益矩阵**；跳过外×外块在合同上对应 `BoundedSolver` 的 `converged: true, exact: false`。

---

## 二、区间矩阵与有界搜索（`BoundedSolver`）

### L5：区间矩阵单调性与单侧区间证书定理

**陈述**：设逐元满足 $L_{ij} \le M_{ij} \le U_{ij}$（例如未展开格保留 $[-1, 1]$）。则：
1. $\operatorname{val}(L) \le \operatorname{val}(M) \le \operatorname{val}(U)$。
2. 对任意策略对 $(x, y) \in \Delta(A) \times \Delta(B)$（支撑 $S_1, S_2$），定义
   $$v_L(x) := \min_{j \in B} \sum_{i \in S_1} x_i L_{ij}, \qquad v_U(y) := \max_{i \in A} \sum_{j \in S_2} U_{ij} y_j.$$
   则恒有双边价值证书与可剥削度（NashConv）上界：
   $$v_L(x) \le \operatorname{val}(L) \le v^* \le \operatorname{val}(U) \le v_U(y),$$
   $$\operatorname{NashConv}(x, y) := \Bigl(\max_{i \in A}(My)_i - x^\top M y\Bigr) + \Bigl(x^\top M y - \min_{j \in B}(x^\top M)_j\Bigr) \le v_U(y) - v_L(x).$$
   从而 $(x, y)$ 是全博弈 $G$ 的 $\bigl(v_U(y) - v_L(x)\bigr)$-纳什均衡。

**证明**：对任意 $x \ge 0, y \ge 0$，$x^\top L y \le x^\top M y \le x^\top U y$，取 $\max_x \min_y$ 即得 (1)。又因 $\operatorname{val}(L) \ge \min_j (x^\top L)_j = v_L(x)$、$\operatorname{val}(U) \le \max_i (Uy)_i = v_U(y)$，得价值夹逼；且 $\operatorname{NashConv}(x, y) = \max_i (My)_i - \min_j (x^\top M)_j \le \max_i (Uy)_i - \min_j (x^\top L)_j = v_U(y) - v_L(x)$。

**推论**：
- **L5.1（外×外格保留 `[-1, 1]` 零污染）**：由于 $x$ 在 $A \setminus S_1$ 上为零、$y$ 在 $B \setminus S_2$ 上为零，未展开的外×外格即使全部保持 $[-1, 1]$，也**完全不影响** $v_L(x)$ 与 $v_U(y)$。一旦 $v_U(y) - v_L(x) \le \tau$，必有 $\operatorname{val}(U) - \operatorname{val}(L) \le \tau$，`BoundedSolver` 无需展开任何外×外格即可安全收敛。
- **L5.2（外部区域的单边收紧不对称性）**：
  - $S_1 \times (B \setminus S_2)$ 只需收紧**下界 $L_{ij}$**（不需要证明 $U_{ij}$）；
  - $(A \setminus S_1) \times S_2$ 只需收紧**上界 $U_{ij}$**（不需要证明 $L_{ij}$）；
  - 仅核心 $S_1 \times S_2$ 需要双边收紧。
- **L5.3（缺一格锁死定理）**：若存在某列 $j \in B$ 在所有 $i \in S_1$ 上均未展开（$L_{ij} = -1$），则 $v_L(x) = -1$。将未展开行动保留在 $[-1, 1]$ 永远 sound，但要获得非平凡下界，必须对**每个**对手合法行动 $j \in B$ 至少在支撑行上给出非平凡 $L_{ij}$（经展开或受审计包络）。
- **L5.4（区间支配条件）**：若存在 $k \in A$ 使 $\forall j \in B:\, U_{ij} \le L_{kj}$，则对任意满足 $L \le M \le U$ 的真实矩阵 $M$，行 $i$ 均被行 $k$ 弱支配（列侧为 $L_{ij} \ge U_{ik}$）。
- **常见错误**：用区间中点 $\tfrac{L_{ij}+U_{ij}}{2}$ 或启发式估分来判定 Double-Oracle“无更优偏离”，**不构成任何安全界**；且未收敛时 $L$ 与 $U$ 的最优支撑 $S_1(L)$、$S_2(U)$ 未必重合。

---

### L6：部分随机转移质量的安全界

**陈述**：对行动格 $(i, j)$，若已枚举后继集合 $\Omega_{\text{done}}$（各后继 $s'$ 概率为 $p_{s'}$ 且满足 $L(s') \le V^*(s') \le U(s')$），未枚举概率质量 $r = 1 - \sum_{s' \in \Omega_{\text{done}}} p_{s'} \ge 0$，则因 $V^*(\cdot) \in [-1, 1]$：
$$L_{ij} = \sum_{s' \in \Omega_{\text{done}}} p_{s'} L(s') - r \le Q_s(i, j) \le \sum_{s' \in \Omega_{\text{done}}} p_{s'} U(s') + r = U_{ij}.$$

**证明**：将未枚举质量 $r$ 对应的未知后继价值分别取最坏下界 $-1$ 与最坏上界 $+1$ 即得。带浮点总和容差 $\tau$ 的未完成批次保守分母处理见 [bounded-search.md](optimization-techniques/bounded-search.md#同步渐进式转移)。

---

## 三、多回合随机博弈与剪枝的 Soundness 边界

### L7：Bellman 单调性与深层硬剪枝的不安全性

**陈述**：
1. **正向（安全传播）**：若对所有可达后继 $s'$ 均有 $L(s') \le V^*(s') \le U(s')$，则按真实转移概率加权后逐格满足 $L_{ij} \le Q_s(i, j) \le U_{ij}$，由 L5 得 $\operatorname{val}(L_s) \le V^*(s) \le \operatorname{val}(U_s)$，安全区间沿有限无环状态图归纳保持。
2. **反面（深层硬剪枝破坏根证书 / 真正的多回合“非均衡路径威慑”）**：在多回合博弈中，即使深度 $d \ge 1$ 的某个子状态 $s'$ 在原均衡下的**到达概率为 0%**（off-equilibrium-path），若在 $s'$ 硬删除对手的合法行动：
   - 删除 P2 行动可致子节点 $\tilde{L}(s') > V^*(s')$，回传至根层会虚抬 $L_{ij}$，使根层单侧扫描**误判对手的某外部行动无威胁**；
   - 删除 P1 行动可致子节点 $\tilde{U}(s') < V^*(s')$，回传至根层会虚压 $U_{ij}$，使根层误排 P1 的更优偏离。

**直观解释**：在扩展式博弈中，对手在 Turn 1 不走某个 0% 权重的贪婪行动 $C$，往往依赖你在 Turn 2（$C$ 之后的子博弈）保留反制招式 $D$。$D$ 并非 Turn 1 矩阵的 0% 权重行，而是决定了 Turn 1 矩阵格子 $Q_{s_0}(i, C)$ 的真实数值。在 Turn 2 剪掉 $D$ 会直接改写 Turn 1 的收益矩阵，与 L2.1 的单回合情形完全不同。

---

### L8：多回合单侧行动限制的安全递归定理（Certified Proof Tree）

**陈述**：在有限多回合零和随机博弈的任意深度节点 $s$：
1. **下界证明树（Lower-Bound Proof Tree）**：允许在每一层将 **P1** 的行动任意限制为非空子集 $A'_s \subseteq A_s$（可由启发式或神经网络挑选小支撑），但必须保留 **P2 的全部合法行动 $B_s$**（未展开格为 $[-1, 1]$）。按此递归求得的区间下界恒满足 $L(s) \le V^*(s)$。
2. **上界证明树（Upper-Bound Proof Tree）**：对称地，允许在每一层将 **P2** 的行动任意限制为非空子集 $B'_s \subseteq B_s$，但必须保留 **P1 的全部合法行动 $A_s$**。按此递归求得的区间上界恒满足 $U(s) \ge V^*(s)$。

**证明**：对残局深度归纳。终局显然成立。归纳步：假设各后继 $s'$ 已得 $L(s') \le V^*(s')$，则在节点 $s$ 对 $(A'_s, B_s)$ 构造的下界矩阵 $L_s$ 满足 $L_s \le Q_s|_{A'_s \times B_s}$，结合 L5(1) 与 L2(1) 得：
$$\operatorname{val}(L_s) \le \operatorname{val}(Q_s|_{A'_s \times B_s}) \le \operatorname{val}(Q_s|_{A_s \times B_s}) = V^*(s).$$
上界侧由 $\operatorname{val}(U_s) \ge \operatorname{val}(Q_s|_{A_s \times B'_s}) \ge V^*(s)$ 对称得证。

**工程推论 L8.1（调度排序 vs 硬删除红线）**：
- **保持 `BoundedSolver` 100% 安全证书的用法**：神经网络排序、Progressive Widening 与 Double-Oracle 仅用于**决定防守方优先尝试的小支撑 $A'_s$（或 $B'_s$）**，以及将**进攻方的全部合法行动按反制危险度降序排列（refutation-first）**；所有未展开格一律保留 $[-1, 1]$。此做法在每一层合法跳过外×外区域（将单层工作量从 $|A_s||B_s|$ 降至 $O(m(|A_s| + |B_s|))$），且在证明树每层对弱的对手行动只需浅层单边界反驳即可。
- **不可越过的底线**：一旦在根层或任何深度 $d \ge 1$ 节点对**进攻方（被验证对手）**行动做了截断删除（而非保持 $[-1, 1]$），即脱离 L8 的安全范围；所得结果只能作为**working / 受限子博弈启发式值**，不得写入 certified `[lowerBound, upperBound]` 或标记 `converged: true`（见 [AGENTS.md](../AGENTS.md#求解正确性) 与 [CONTEXT.md](../CONTEXT.md)）。

---

## 四、常见推演误区速查

| 误区表述 | 违反引理 | 正确结论 |
| --- | --- | --- |
| 混合均衡（支撑 $\ge 2$）是 strict NE | L1.1 | 混合均衡必为非严格 NE；支撑内各纯行动对对手均衡收益相等 |
| 单回合零和矩阵里 0% 权重行 $D$ 威慑 $C$，删 $D$ 留 $C$ 会改值或被打爆 | L2.1 | 单回合删 0% 权重行绝不改值、也不让 $C$ 剥削 $x^*$；真实影响是给对手造伪策略（L3） |
| 猜中 $3\times 3$ 支撑后，子矩阵任意均衡都能直接当全博弈策略 | L3 | 若子矩阵退化有多个均衡，可能选出被外部行动剥削的伪策略；需经 L4 单侧扫描验证 |
| 用区间中点或未收紧估分做 Double-Oracle 扫描即证明无偏离 | L5 | 必须用下界 $L_{ij}$ 证外部列、上界 $U_{ij}$ 证外部行；中点不构成安全证书 |
| 根层做全量单侧扫描、深层节点用神经网络硬剪枝即可保证根证书 | L7 | 深层剪掉对手反制会虚抬 $L$ 或虚压 $U$，直接破坏根层证书（真正的多回合核威慑） |
| 单侧扫描只扫神经网络 Top-$K$ 对手行动，其余忽略不算 `[-1, 1]` | L5.3, L8.1 | 保留 `[-1, 1]` 会锁死下界；硬删除则失去证书，只能作近似 working 模式 |
