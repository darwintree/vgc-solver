# 高耐久与资源耗尽（PP / Struggle）残局可求解性优化方案

本文档面向执行代理与开发者，定义针对**高耐久、强抗性/属性免疫、胜负由长视界磨血与关键招式 PP 耗尽（直至 `Struggle`）决定**的对战残局（代表样本：`2v2` 合成基准中的 `dev/13-bulk`、`dev/16-full-hp`、`frozen/16-full-hp`、`frozen/11-grass`、`frozen/12-stages`，以及双幽灵免疫耗 PP 原型）的通用可求解性优化方案。

执行本方案前，请先阅读 [项目协作约定](../AGENTS.md)、[领域词汇表](../CONTEXT.md)、[求解器原理与可扩展性优化工作流程](architecture.md#项目方向与优化原则) 以及 [博弈论与有界证明引理库](game-theory-lemmas.md)（引理 `L1`–`L8`）。

## 一、设计红线与执行隔离约定

1. **严格证书底线（零启发式污染）**：
   - 所有输出的 `[lowerBound, upperBound]`、动作排除与均衡权重界必须 100% 由博弈论引理（`L1`–`L8`）和固定版本 `@pkmn/sim@0.11.2`（及 `@pkmn/mods@0.11.2` Champions 规则集）严格保证。
   - 任何近似、采样 rollout 或受限子博弈估值仅允许作为展开排序/候选提议调度 hint；未展开质量与超视界截断分支必须按安全极值保守计入。
2. **零特判与 Fail-Closed 准入**：
   - 严禁按局面 ID、物种名、招式名字符串或预存答案做局部特判，也不得通过人为缩减输入满 PP 冒充性能提升。
   - 所有压缩、池化、宏步收缩与 PP 精化必须由 `StaticContext`、`FeatureBit`、`*OptimizationTraits` 及编译期伤害/效果表自动判定；任一守卫不满足时立即无损回退标准路径。
3. **并发工作区隔离**：
   - 若主工作区存在其他代理或基准进程正在运行，**编码、编译与性能测量必须在独立的 `git worktree` 中进行**，避免争抢 `dist/`、`native/vgc-core/target/` 构建产物或污染 CPU 计时。
4. **必须执行独立泛化性预审**：
   - 按 [可扩展性优化工作流程](architecture.md#可扩展性优化工作流程) 第 1 步，在动手改求解器前，先由独立子代理审查拟推进子方案的适用范围、未见局面迁移能力、证明健全性及指标过拟合风险，并将结论与未决边界写入实验计划。

## 二、现状诊断：为什么消耗型残局会同时击穿现有两条主路线？

在 [2v2 直接伤害与混合策略实验](optimization-records/2v2-direct-2026-12-17.md) 及后续诊断中，`dev/13-bulk`（P1 大比鸟 + `Fluffy` 墓扬犬 vs P2 盔甲鸟 + `Heavy Metal` 波士可多拉，`100 × 100` 合法联合行动，原生满 PP）即使放开状态容量并延长至单侧 120 秒，根区间仍停在 `[0.0000%, 99.8440%]`（宽度 `99.8440` 百分点）。同时，最小化的 1v1 幽灵免疫耗 PP 实验（如 `Gengar vs Banette` 仅携带 `Protect / Tackle / Low Kick`）在 `pp=4` 下 `34.5 ms` 收敛，但在 `pp=16`、4 线程 10 秒预算下展开 `64,562` 个节点仍超时未闭合。

这类场景暴露了当前两条求解路径的对偶结构瓶颈：

### 1. 单侧直接路径（`sided/direct`）的模型层不可证天花板

- **对手无限 PP 松弛抹除了资源耗尽胜负手**：[`sided/direct/mod.rs`](../native/vgc-core/src/solver/sided/direct/mod.rs) 采用 `relaxed_reply_pp: true`，允许对手在每个回合无限使用初始合法招式且永不进入 `Struggle`；同时 `horizon()` 仅检查每名成员是否存在高 PP 物理非突袭招式，**未剔除对敌方存活目标恒为 0 伤害的免疫招式**。例如在 `dev/13-bulk` 中，波士可多拉的 `20 PP Low Kick` 与 `8 PP Mega Kick` 对幽灵系墓扬犬完全免疫，唯一能造成伤害的 `Smart Strike` 仅有 **12 PP**（且接触伤害被 `Fluffy` 减半），但 `Low Kick` 的 20 PP 让 `horizon()` 误判普通攻击可覆盖全视界，而 `relaxed_reply_pp` 则赋予了波士可多拉无限发 `Smart Strike` 与无限次 `Protect`。当真实赢棋路线依赖耗尽对手稀缺有效打点时，松弛后的抽象博弈真值本身就坍缩到了 `[0, 1]`。
- **固定多人截断深度与早停假完成**：在 `dev/13-bulk` 与 `16-full-hp` 中，高物防抗性（钢/飞、钢/岩双抗普通与飞行）叠加毛茸茸减伤，使首次减员往往发生在第 6 回合之后。但 [`direct/mod.rs`](../native/vgc-core/src/solver/sided/direct/mod.rs) 与 [`direct/root.rs`](../native/vgc-core/src/solver/sided/direct/root.rs) 将 4 人存活深度封顶在 `full_limit = 6`、3 人存活封顶在 `reduced_limit = 8`、根格细化等级封顶在 `e.level = 6`，截断处未击倒分支一律返回 `0.0`。结果 P1 的 100 列回应中有 95 列全为 `0.0`，`refine()` 将单列升至 `level = 6` 仍得 `0.0` 后无新候选可选，在 4–6 秒内便提前标记 `stopReason: "completed"` 退出，无法利用后续算力预算。

### 2. 完整状态路径（`native` 有界树 / `vgc-proof` 持久图）的微步状态积爆炸

- 通用原生路径虽然完整保留了 24 槽 PP 与 `Struggle` 规则，但现有的 [PP 模板缓存与单侧 `PpDomain`](optimization-techniques/state-reuse.md#rust-有界求解器的单侧-pp-证明)（见 [`pp_domain/mod.rs`](../native/vgc-core/src/solver/pp_domain/mod.rs)）只能在**剩余 PP 大于子树消耗需求、不触及耗尽边界**时合并状态。
- 一旦对局确实需要耗光某招 PP 或拼到 `Struggle`，子节点通过 `exact_mask` 锁定各槽精确剩余 PP，导致即便场面上连续十余回合没有任何 HP 或能力变化（纯免疫空挥或极小刮痧），搜索树也必须逐回合枚举 $O(\prod (\text{PP}_m + 1))$ 个离散 PP 组合节点。

## 三、四层通用技术方案与严格正确性条件

总体架构思想是**将“回合步长”与“PP 资源维度”按耦合度分层处理**：底层用精确代数归并消除零效回合空转，中层在单侧证明中按需精化稀缺瓶颈 PP，上层根据理论减员视界动态解封多人搜索深度，并在减员边界将通用有界图与紧凑残局核耦合。

### 第一层：零效招式 PP 池化与 `Struggle` 前置宏步收缩

针对 `native` 通用有界求解器、持久证明引擎及 1v1 `Duel` 核，推广 [`solver/protect`](../native/vgc-core/src/solver/protect/mod.rs) 的有限视界收缩思想，在零启发式前提下消除免疫/空转组合爆炸。

#### 1. 纯惰性招式（Inert Move）的静态+动态准入定义

给定当前存活掩码 `alive_mask`（无后备可换入，或对敌我全体存活精灵均成立）及 `StaticContext`，某存活精灵 $u$ 的招式槽 $m$ 判定为**纯惰性攻击/空挥招式**，当且仅当同时满足：

1. **零直接与间接战斗效果**：对所有可能选中的目标伤害上界恒为 `0`（属性免疫且场上无 `Gravity` / `Ring Target` / `Scrappy` 等破免疫条件，非固定伤害/状态技），且 `boosts == 0`、`secondaries.is_empty()`、无 `recoil` / `drain` / `heal`、无场地/天气/墙/钉更改、非蓄力/锁招/换人、非 `Protect`/`Endure`；
2. **携带道具无副作用触发**：使用者未携带 `Choice` 锁招道具、节拍器（`Metronome`）或选招即消耗的一次性道具（注：在 `@pkmn/sim` 中攻击免疫目标不触发 `Life Orb` 扣血，也因 `hit_any == false` 不触发目标 `Cursed Body`，见 [`engine/move_exec.rs`](../native/vgc-core/src/engine/move_exec.rs)，但准入守卫须通过差分单测显式锁定）；
3. **无招式槽身份读取器**：`ctx.feature_mask` 不含 `ENCORE`、`DISABLE`、`TORMENT`、`LAST_MOVE`、`INSTRUCT`、`COPYCAT`、`SPITE`、`GRUDGE`、`IMPRISON` 等区分具体槽位历史的标志位。

#### 2. 必须遵守的 `@pkmn/sim` 规则边界：`Struggle` 与 `Protect` 的交互

在 `@pkmn/sim`（及本仓库 [`engine/move_exec.rs`](../native/vgc-core/src/engine/move_exec.rs) 第 1562 行 `has_struggle = hit_any && mv.id_hash == id_hash::STRUGGLE`）中，**`Struggle` 带有受守住阻挡属性**：当 `Struggle` 被对手 `Protect` 挡住时，不仅不造成伤害，**攻击方也不会承受 `round(maxhp / 4)` 的挣扎反伤**。

这意味着：**当某一方进入 `Struggle` 时，另一方手中是否还留有 `Protect` 的剩余 PP（以及当时的 `protect_streak`）具有真实战术价值**——有时需要用 `Protect` 挡下致命的 `Struggle`，有时则需要主动出惰性招式不守住，让对手打中自己以承受 `1/4 maxHP` 反伤自毙。因此，**绝不能无条件把 `Protect` 的 PP 与惰性攻击的 PP 混入同一个标量池**。

#### 3. 三级 Fail-Closed 精确压缩梯度

基于上述边界，按条件由弱到强实施三级严格无损压缩：

- **梯度 1A（同精灵惰性招式池化，Exact Inert-PP Pooling）**：
  - 若同一精灵拥有 $\ge 2$ 个处于同一有效优先度桶且对敌方 `Sucker Punch` 触发语义相同的纯惰性招式 $\mathcal{I}_u$（例如波士可多拉面对墓扬犬时的 `Mega Kick` 与 `Low Kick`，均为优先度 0 的物理攻击），则在任意合法局面下，选择 $\mathcal{I}_u$ 中任意一个正 PP 槽位的当回合及后续博弈树完全同构。
  - 在规范状态键（`canonicalize` / `Duel` 状态页）中，将 $\{\text{pp}_m\}_{m \in \mathcal{I}_u}$ 归并为总和 $P_{\text{inert}}(u) = \sum_{m \in \mathcal{I}_u} \text{pp}_m$（规范化为按固定槽序灌满或集中至首代表槽，其余置 0），并在合法行动生成时对 $\mathcal{I}_u$ 仅保留一个代表行动。由引理 `L3(4)`（双向弱支配等价消元），博弈值与均衡策略严格不变。
- **梯度 1B（无守住纯惰性直达 `Struggle` 宏转移，Exact `1 × 1` Burn Jump）**：
  - 在无倒计时场域（天气/场地/顺风/空间均为 0）、无回合末持续伤害或回复（灼伤/中毒/残饭/青草场地等均不存在）的 1v1 节点，若双方所有正 PP 招式均属于各自的纯惰性池（双方 `protect_pp == 0`），则每侧仅剩唯一等价代表行动。
  - 直接一步执行 $\Delta t = \min(P_{\text{inert}}(0), P_{\text{inert}}(1))$ 回合的确定性快进：双方 `inert_pp` 同减 $\Delta t$，`protect_streak` 归零，一步直达至少一方 `pp == 0`（强制 `Struggle`）的边界状态。
- **梯度 1C（含 `Protect` 双边全零效阶段的惰性优先收缩，Pre-Struggle Burn Contraction）**：
  - 当上述无场域/无回合末扣血的 1v1 节点中，双方所有正 PP 招式仅由“各自纯惰性池 + `Protect`”组成（如 `Gengar vs Banette` 满 PP 起步）时：
    - 在单侧证明（引理 `L8`）中，证明方可在对手总剩余 PP $S_{\text{opp}} = P_{\text{inert}}(\text{opp}) + P_{\text{prot}}(\text{opp}) > 0$ 且己方 $P_{\text{inert}}(\text{self}) > 0$ 期间承诺优先消耗惰性招式（保持己方 `Protect` PP 不减且 `protect_streak = 0`）；
    - 更进一步，在精确/双向证明中：只要某侧满足 $P_{\text{inert}} \ge 1$ 且本回合无人处于 `Struggle`，出惰性招式与出 `Protect` 对双方总剩余非挣扎回合数 $(S_0, S_1)$ 的扣减完全相同（各减 1），但出惰性招式在下一回合留下 `(inert - 1, protect, streak = 0)`，在可选行动集与守住成功率上**状态支配**出 `Protect` 留下的 `(inert, protect - 1, streak >= 1)`。经 `@pkmn/sim` 小 PP 全状态穷举对拍确认支配条件后，可将双方 $\Delta t = \min(P_{\text{inert}}(0), P_{\text{inert}}(1))$ 回合的惰性消耗一次性折叠（注意保留至少 1 点惰性余量或精确对齐 `streak = 0` 边界），将 `pp=16` 的数万节点直接压至百节点以内。

### 第二层：单侧证明的有效打点审计与反例引导瓶颈 PP 精化（CEGAR）

针对 [`native/vgc-core/src/solver/sided/direct/`](../native/vgc-core/src/solver/sided/direct/mod.rs)，在保留其紧凑缓存优势的同时，打破 `relaxed_reply_pp` 对消耗局的模型封顶。

1. **按存活掩码的有效打点编译审计**：
   - 在 `Game::compile` 与 `horizon()` 中，不再将“对所有敌方槽位基础伤害恒为 0（属性免疫）”的物理招式计入“无需 `Struggle` 的可重复有效普通攻击 PP”。
   - 对每个非终局存活掩码 `mask`（共 $2^4 - 1$ 种），静态标记每名存活精灵的**有效伤害招式集** $E(u, \text{mask})$。当 $|E(u, \text{mask})| = 1$（或所有有效伤害招式初始总 PP 不超过视界阈值，如 $\le 16$）时，将该招式标记为该掩码下的**瓶颈打点（Bottleneck Move）**（例如 `dev/13-bulk` 在墓扬犬存活、大比鸟倒下的掩码下，波士可多拉唯一有效打点为 `12 PP Smart Strike`）。
2. **反例引导的按需对手 PP 收紧（Counterexample-Guided PP Tightening）**：
   - 依据引理 `L2(1)` 与 `L8`：在单侧下界证明中，将对手从“全招式无限 PP”收紧为“追踪对手 1–2 个选定招式的真实剩余 PP 上界（其余招式仍保持无限 PP 松弛）”，由于对手的每一个真实合法策略在收紧模型中依然完全可用，所得下界证书 **100% 严格 sound**。
   - **两阶段触发机制（保证快局零退化）**：
     - **Pass 1**：沿用现有零对手 PP 状态的快速搜索；同时在验证对手最优反制（或 `Duel` / 多人主干反制路径）时，统计对手各低 PP 招式（初始 $\text{PP} \le 16$ 的瓶颈打点或 `Protect`）沿反制树的最大使用深度。
     - **Pass 2**：仅当根区间未达标、剩余时间充裕，且反制路径上确实出现了“某瓶颈招式被对手超额使用（累计调用超过其真实初始 PP）”或“双方进入低有效打点消耗子局”时，才将该 1–2 个瓶颈招式的剩余 PP（如 `0..=12`）编码进 `Duel` 页键或 `Board` 扩展槽位（耗尽后该招式禁用，若对手全部招式耗尽则允许在 `Duel` 中结算确定性的 `Struggle` 伤害与 `1/4 maxHP` 自损）。

### 第三层：最小减员视界驱动的多人深度解封与静态不败叶证书

消除 `sided/direct` 在高血量/高抗性局面上的浅层归零与“假完成（`completed`）”早停。

1. **理论最快减员回合数 $t_{\min}$ 驱动的动态深度**：
   - 编译期利用已编译的伤害表 `g.damage`，计算双方在不守住情况下集火任一敌方槽位的单回合最大可能净伤害 $\Delta_{\max}(i)$，由此得出产生首次减员的理论最少回合下界：
     $$t_{\min} = \min_{i \in \{0,1,2,3\}} \left\lceil \frac{\text{HP}_0(i)}{\max(1, \Delta_{\max}(i))} \right\rceil.$$
   - 当 $t_{\min} \ge 3$（高耐久局面特征，如 `dev/13-bulk` 与 `16-full-hp`）时，解除 `full_limit = 6`、`reduced_limit = 8` 与 `root.rs::refine()` 中 `e.level >= 6` 的固定硬封顶：
     - 将 `full_limit` 与 `reduced_limit` 设为随细化等级 `k` 渐进增长至 `depth`（同时将 `horizon` 的硬上限 `16` 放宽为由实际 PP 视界与预算决定，如 `24` 或 `32`）；
     - 当根 LP 值仍为 `0.0`（存在全零反制列）且墙钟与 `MAX_STATES` 尚未耗尽时，`refine()` 不得因 `e.level == 6` 直接宣告 `completed`，而应针对阻塞根界的零值/低值反制列继续提升 `full_limit` 并按深度衰减率放宽 `MIN_MASS` 截断阈值。
2. **深度截断处的静态支配/生存下界证书（替代一律归零）**：
   - 在到达搜索截断层 `ply == limit` 但尚未终局的节点 `Board` 上，增设 `O(1)` 静态安全下界检查：若对手对己方某一存活精灵的所有非免疫招式总剩余最大可能伤害（结合第二层已追踪的瓶颈招式剩余 PP 上界）严格小于该精灵的当前 `hp.lo`，且己方剩余有效打点足以在 `Struggle` 前击倒对手（或迫使对手先耗尽总 PP 自损倒下），则直接返回经严格算术证明的正下界，无需把 4 人/3 人树暴力展开到底。

### 第四层：跨引擎分层耦合——中盘有界图聚焦 + 减员紧凑残局核

当某些复杂高耐久局面超出 `sided/direct` 的规则准入（例如含换人、异常状态或复杂场地），或 4 人前几回合高度混合时，采用**双层分治拼接**：

1. **根与 4 人前段使用分段聚焦或持久证明图**：
   - 利用 [`refineNativeBattle`](../src/native/refinement.ts) 的跨会话根矩阵精化、[`scripts/vgc-sided-branches.mjs`](../scripts/vgc-sided-branches.mjs) 的首回合后继分治，或 `vgc-proof` 的定向计划（`--upper-plan` / `--lower-plan` / `--upper-mix`），把内存与算力集中投向卡住根混合策略的少数关键联合行动格（如双守住格与核心集火格）。
2. **减员子局（`count <= 2` 或可准入的 `2v1`）下沉至闭式/紧凑残局核**：
   - 一旦搜索分支跨过首次减员进入 `1v1`（或满足直接伤害准入的子局），不再在通用 `ChunkedArena` 中逐回合分配高开销的 `SearchNode`，而是直接调用集成了**第一层惰性 PP 池化 + 第二层瓶颈 PP/Struggle 结算**的紧凑 `Duel` 网格求解器作为叶预言机（Leaf Oracle），在毫秒级返回严格上下界区间并沿父边回传（由引理 `L7(1)` Bellman 区间单调性保证全局证书严格成立）。

## 四、分阶段实施路线与 Go/No-Go 门禁

建议按以下四个可独立验证的里程碑递进实施，每一步都必须通过正确性对拍后再进入下一步：

### Step 0：泛化性预审与隔离基线建立
- 建立独立 `git worktree`，运行独立子代理完成上述四层方案的泛化性与健全性预审，记录预审指出的边界案例（如 `Struggle` 被 `Protect` 阻挡、`Choice` 锁招、`Encore`/`Disable`、`Life Orb` 免疫不扣血、反冲同归于尽判定方等）。
- 固化三组测量基线：
  1. 1v1 免疫耗 PP 伸缩基准（`pp = 4, 8, 16, 32`）；
  2. 2v2 高耐久未达标开发集（`dev/13-bulk`、`dev/16-full-hp`）；
  3. 快节奏回归护栏（`2699726408_r2` 半秒档及 `dev/09`、`dev/10`、`dev/15`）。

### Step 1：落地第一层（惰性 PP 池化 + `Struggle` 宏收缩）并对拍
- 在 `native` 状态规范化 / 有界搜索（及 1v1 残局核）实现纯惰性招式识别、同槽池化（1A）与零效 `Struggle` 宏步收缩（1B/1C）。
- **正确性门禁**：构造覆盖奇偶 PP 差、`Protect` 连用计数非零、`Fluffy`/属性免疫、反冲招式与 `FeatureBit` 阻断（如 `Encore`/`Torment`/`Choice`）的单元测试，与 `@pkmn/sim` 精确求解器（小 PP）及未压缩原生引擎逐状态核对价值与区间（`TVD < 1e-8`，区间 100% 包含真值）。
- **性能门禁**：1v1 双幽灵免疫基准在 `pp=16` 与 `pp=32` 下均应在百毫秒量级内收敛（消除 `pp=16` 10 秒超时）。

### Step 2：落地第二、三层（`sided/direct` 有效打点审计、按需瓶颈 PP 与动态深度）
- 修正 `direct/mod.rs::horizon()` 免疫招式虚高问题；在 `direct/duel.rs` 与多人后继中加入按需激活的单瓶颈招式 PP 追踪及 `Struggle` 结算；在 `direct/root.rs` 与 `direct/mod.rs` 中接入基于 $t_{\min}$ 的动态 `full_limit` / `reduced_limit` 解封，消除 `level = 6` 假完成早停。
- **正确性门禁**：通过 `Rust` 内置 `witness.rs` 与外部 `scripts/vgc-sided-verify.mjs` 双重复核；新增多回合免疫+有限有效打点小局面，与完整原生有界求解器交叉核对上下界相容性（下界绝不超过完整原生上界，上界绝不低于完整原生下界）。
- **性能门禁**：在不硬编码任何局面参数的前提下，测量 `dev/13-bulk` 与 `dev/16-full-hp` 在 1s / 3s / 10s / 30s 下的 anytime 区间收窄曲线，验证根区间实质性破开全宽并持续单调收窄（目标在 10s 验收档内进入 `< 10` 百分点或明确量化剩余本质证明宽度）。

### Step 3：按需衔接第四层、跨集泛化复验与交付记录
- 若 `dev/13-bulk` 或复杂录像投影在 `direct` 根部仍受限于 4 人深中盘分支，接入首回合分治 / 原生有界图 + 紧凑 `Duel` 叶预言机回填。
- **泛化与防退化门禁**：
  1. 在预先冻结的合成留出集（重点观察 `frozen/16-full-hp`、`frozen/11-grass`、`frozen/12-stages` 及原先已达标的 11 局）复验达标数与中位宽度变化，严禁为迎合留出集反向调参；
  2. 复测 `2699726408_r2`、`dev/09`、`dev/10`、`dev/15` 及 `rem=2` / `rem=3` 常规基准，确认快局零退化；
  3. 按 [`AGENTS.md#验证与交付`](../AGENTS.md#验证与交付) 完成全量测试分片，并在 [`docs/optimization-records/`](optimization-records/README.md) 新增完整实验记录（含复现命令、前后对比、被证伪分支及若更新了核心适用边界则同步修订 `docs/optimization-techniques/`）。

## 五、关键代码落点与验证命令参考

### 核心代码入口
- `sided/direct` 准入、视界与主循环：[`native/vgc-core/src/solver/sided/direct/admission.rs`](../native/vgc-core/src/solver/sided/direct/admission.rs)、[`mod.rs`](../native/vgc-core/src/solver/sided/direct/mod.rs)、[`root.rs`](../native/vgc-core/src/solver/sided/direct/root.rs)、[`continuation.rs`](../native/vgc-core/src/solver/sided/direct/continuation.rs)
- `sided/direct` 1v1 与 2v1 残局核：[`native/vgc-core/src/solver/sided/direct/duel.rs`](../native/vgc-core/src/solver/sided/direct/duel.rs)、[`finish.rs`](../native/vgc-core/src/solver/sided/direct/finish.rs)
- 原生引擎 `Struggle` 与回合结算真值：[`native/vgc-core/src/engine/move_exec.rs`](../native/vgc-core/src/engine/move_exec.rs)
- 原生通用求解器 `PpDomain` 与 `Protect` 有限视界收缩：[`native/vgc-core/src/solver/pp_domain/mod.rs`](../native/vgc-core/src/solver/pp_domain/mod.rs)、[`native/vgc-core/src/solver/protect/mod.rs`](../native/vgc-core/src/solver/protect/mod.rs)
- 跨会话精化与首回合后继分治：[`src/native/refinement.ts`](../src/native/refinement.ts)、[`scripts/vgc-sided-branches.mjs`](../scripts/vgc-sided-branches.mjs)、[`scripts/vgc-sided-verify.mjs`](../scripts/vgc-sided-verify.mjs)

### 标准验证命令（测试与计时严格分开运行）

```sh
npm run typecheck
npm run build
npm run engine:coverage:strict
CARGO_BUILD_JOBS=4 npm run build:native

export VGC_TEST_CONCURRENCY=1 VGC_TEST_MAX_THREADS=2
npm run test:engine
npm run test:native
npm run test:async

(
  export CARGO_BUILD_JOBS=4 RUST_TEST_THREADS=2
  export CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
  cargo test --manifest-path native/vgc-core/Cargo.toml --lib --release --offline
  cargo test --manifest-path native/vgc-core/Cargo.toml --lib --release --offline solver::sided -- --include-ignored
)
```
