# 策略与证书搜索的相关工作

2026-12-20。以 [13-bulk](13-bulk-goal-2026-12-19.md) 为例，同一个根保证可以有多份策略和多种证明。应分别问**需要保留多少信息、找到证明要做多少工作、独立核验要做多少工作**。可以从已知的低成本证明反推策略选择。仅改变展开次序就能改变寻找成本，但若策略、目标和允许的证明格式都固定，理论最短证明的大小不会随展开次序变化。

## 已经用到了哪一步

| 采用情况 | 工作区依据 | 还缺什么 |
| --- | --- | --- |
| 已用于搜索 | [通用有界搜索](../optimization-techniques/bounded-search.md)维护双侧界。[直伤根搜索](../../native/vgc-core/src/solver/sided/direct/root.rs)的 `blocking_cell` 优先检查最低分回应。[网格加深](../../native/vgc-core/src/solver/sided/direct/grid/focus.rs)的 `requests` 用混合支撑、请求权重和剩余可提升分数分配工作 | 这些量描述一处结果可能有多重要。尚未系统估计达到指定分数还需多少工作，或哪条证明能同时解决更多偏离 |
| 离线联合选择过策略和证明 | [首招重定权](13-bulk-sparse-2026-12-20.md)中，固定 P2 保证 0.50，两种方案都允许重选次回合改招。再允许重混首招后，最少改招组从 149 降到 65，构造只移动约 1.325% 的首招概率 | 最小性只覆盖该续招库与计费方式。各组验证成本可能不同，未测得相应的端到端加速 |
| 离线压缩过验证工作 | [跨历史复用](13-bulk-shared-2026-12-20.md)固定三人残局控制表和保证，把回应复价次数减少 78.40%。[来源选择](13-bulk-dispatch-2026-12-20.md)分别最小化切换格数和后继条数 | 没有省去所有上游构造，也不代表四存活整局能节省同样比例 |
| 有采样和风险控制组件 | [随机后继实验](2v2-direct-chance-2026-12-17.md)检验了单格抽样能否提高保证。[近似入口](../../native/vgc-core/src/solver/sided/direct/mod.rs)的 `run_approximate` 将固定对局估计与偏离检查分开，保留 `approximate_contract: false` 与 `approx_model_residual: None` | 尚不能由该入口给出覆盖全部后续合法偏离的 ε=0.02、δ=0.001 整局证书 |

## 均衡证书与后续工作

1. **什么样的截断树已足够。** Zhang 与 Sandholm，[Small Nash Equilibrium Certificates in Very Large Games](https://arxiv.org/pdf/2006.16387#page=3)（NeurIPS 2020）。定义 3.3–3.4 让截断叶包住所有后代收益，证书由截断树和策略组成。已给有效叶界时，可线性于树大小检查偏离。[§6.1–6.3](https://arxiv.org/pdf/2006.16387#page=6)对双人零和博弈分别解上下界，用保守组合交付、乐观组合探索。在固定已探索树上缩小差距，与在所有树中寻找最小证书是两个问题。定理 6.5–6.6 给出一般博弈树上的近似困难性和黑箱搜索的最坏情况限制。不能据此断言带规则的 13-bulk 也有这种下界。
2. **怎样边抽样边形成证书。** 同作者的直接续作 [Finding and Certifying (Near-)Optimal Strategies in Black-Box Extensive-Form Games](https://arxiv.org/pdf/2009.07384#page=4)（AAAI 2021）。定理 5.3 的覆盖对象是给定轮次的全部策略组合。算法 6.1 解两端博弈并采样扩树，算法 7.2 用可随树扩展的遗憾最小化器。已知的随机转移可以直接积分。采样固定两策的胜率无法提供同等覆盖。仓库已有[两篇论文的逐项核对](2698386833-r3-nash-literature.md)，包括自适应抽样和停时的风险问题。
3. **引用 2021 年论文的学习工作。** Fiegel 等，[Adapting to game trees in zero-sum imperfect information games](https://proceedings.mlr.press/v202/fiegel23a.html)（ICML 2023）在[附录的相关工作](https://arxiv.org/pdf/2212.12567#page=14)对比乐观建模与无模型学习。Balanced FTRL 预知信息集结构，Adaptive FTRL 逐步适应观察。结果度量获得近似均衡所需的对局样本量，不直接最小化一份给定对局证书。
4. **两篇后续预印本的不同目标。** Guo 与 Ye，[CFR without Unbiasedness](https://arxiv.org/abs/2608.14761)（2026）对公共随机分支分批处理的单侧低估、遗憾和交替更新修正分别记账。Li 与 Huang，[When Are We Near Nash?](https://arxiv.org/abs/2610.29300)（2026）用求解器已有累积量估计 NashGap，比较候选后核验选中的迭代。后者的检查仍与终局历史数线性相关。两者依据作者预印本摘要列作线索，项目未实现相应的遗憾与误差记账。

2021 年论文中的均衡间隙、我们的根区间宽度 0.10、抽样误差 ε 和总失败概率 δ 各有定义，不能直接互换。项目中基于规则的续局保证还可以只对指定策略成立，需要额外证明该策略在所有允许的历史上可兑现。

## 搜索路径如何影响证明成本

- **优先找便宜的证明。** [Proof-number search](https://www.sciencedirect.com/science/article/pii/0004370294900043)（1994）用与或树上的证明数和反证数安排工作。Wu 等的 [Proof Cost Network](https://openreview.net/pdf?id=nKWjE4QF1hB)（ICLR 2022）学习预测证明成本。[Game Solving with Online Fine-Tuning](https://proceedings.neurips.cc/paper_files/paper/2023/file/b663eb1512ce6c268e3e56f34c6d2959-Paper-Conference.pdf)（NeurIPS 2023）在搜索中适配罕见的对手走法。Randall 等的 [Expected Work Search](https://www.ijcai.org/proceedings/2024/0774.pdf#page=2)（IJCAI 2024）联合估计胜率与证明规模来排序。这里的胜率用于预测一条确定性赢法是否存在，与随机博弈中行动的期望收益含义不同。未在本项目实现这些成本估计器。
- **主动寻找适用范围更广的策略。** Shih 等的 [A Local-Pattern Related Look-Up Table](https://arxiv.org/abs/2212.13922)按局部棋型复用证明。Lin 等的 [Relevance-Zone Reduction in Game Solving](https://arxiv.org/abs/2510.00689)（ACG 2025）反复收紧允许依赖的棋盘区域，重新求解同一局面，找到能在更多局面复用的赢法。在本项目可类比为主动寻找较少依赖 HP、守住史和 PP 条件的续策。若想删除条件，须重新验证放宽后所有状态的合法性和单侧保证。现有手工规则和 HP 区间具有部分相似性，尚未实行该反复约束与重解的算法。
- **同时行动的边界。** [SMAB](https://skatgame.net/mburo/ps/aaai12-sbs.pdf)（AAAI 2012）在确定性、无环的同时行动博弈中用矩阵界与线性规划剪枝。[项目已有调度依据](strategy-search-research-2026-09-07.md)也借鉴了 BRTDP。随机对战必须先对己方抽招与自然结果求期望，再对对手行动取最差值。直接套用轮流行动的与或树会给对手额外信息。

## 固定一方后，怎样证明最坏情形下的保证

若固定一方的完整策略后，剩余决策可表示为有限、完全可观测的马尔可夫决策过程（MDP），且收益已编码为到达目标的概率，则要证明的是对手任选合法行动时，**最小可达概率**仍不低于给定的 $g>0$。

- **最小见证。** Funke、Jantsch、Baier（TACAS 2020）的 [Farkas Certificates and Minimal Witnesses](https://arxiv.org/pdf/1910.10636#page=10) 假设从每个状态出发，任意策略都以概率 1 到达成功或失败吸收态。保留状态的全部合法行动，删去的转移概率归入失败。对最小可达概率下界，最少保留多少个非吸收状态，等价于非负 Farkas 证书最少有多少个正分量，可用混合整数线性规划求解。即使无环马尔可夫链，判定给定状态预算是否够用也已是 NP 完全问题。见设定 2.2、定义 4.1、定理 4.5、5.4 和推论 5.5。
- **可核验的上下界。** Chatterjee 等（TACAS 2025）的 [Fixed Point Certificates](https://arxiv.org/pdf/2501.11467#page=3) 适用于任意有限 MDP。记 $B_{\min}$ 为目标态取 1、其余状态取各行动后继期望最小值的算子。对取值在 $[0,1]$ 的向量，命题 3 用 $B_{\min}U\le U$ 证明上界。有环时仅凭 $L\le B_{\min}L$ 可能误证正值。命题 4 另要求下界为正的非目标态有有限等级，且每个有限等级的非目标态对每个行动都有正概率转到更低等级。作者用 Storm 生成证书，以 Isabelle/HOL 验证独立检查器，并[单独测量核验开销](https://arxiv.org/pdf/2501.11467#page=17)。
- **策略与证书一起找。** Akshay 等（IJCAI 2024）的 [Certified Policy Verification and Synthesis](https://www.ijcai.org/proceedings/2024/0001.pdf#page=5) 可固定策略求证书，也可同时求无记忆策略、分布不变式与下降函数。目标是状态分布在进入目标集合前始终处于安全集合，与单条轨迹的到达概率阈值有别。第 5 节定理 3 的相对完备性限于无记忆策略和仿射证书，模板大小由外部指定。

第一篇直接优化见证子系统的状态数。三者都没有证明能把达到同一 $g$ 所需的转移核验次数或核验时间降到最小。

**后续与相邻路线。** Baier 等先将可核验见证扩展到[多目标可达性、不变性及平均收益](https://arxiv.org/abs/2406.08175)，又在 [SEFM 2025](https://arxiv.org/abs/2508.17859) 研究多目标 ω 正则查询的最小见证子系统。[PrIC3](https://arxiv.org/pdf/2004.14835#page=16) 提供另一种思路。它从最大可达概率的阈值出发，尝试把单个状态的证明推广到一组状态，再检查这些条件能否保持。若固定我方策略，把被对手击败看作坏事件，后者较接近按规则批量证明的目标。

## 对 13-bulk 的判断

有限视界中，固定我方完整策略 $π$，把对手可知的历史、策略所需的公开记忆和剩余回合纳入状态。若该状态足以决定己方行动分布和后继分布，则对手选 $b$ 后，转移核为

$$
P_π(s'|s,b)=\sum_a π(a|s)P(s'|s,a,b).
$$

对手能看到分布，不能看到当前抽到的 $a$。若控制器依赖私有记忆，应先证明存在等价的公开表示，或显式处理信息约束。胜、平、负可以分别以概率 1、1/2、0 进入成功态，截断未知给 0。这样做得到下界，有限层数也提供了严格下降的等级。

工作区的单侧递推已能逐层验证类似的不等式。尚未在通用求解器里实现上述 Farkas 最小见证、PrIC3 自动推广或策略与证明模板的联合合成。在已查文献中，也没找到同时优化这类随机同时行动博弈的策略、证书和端到端耗时的现成算法。

**最有区分力的比较**是固定一组原生局面和目标 $g$。先固定策略，比较不同证明的构造和验证代价。再允许换策略，比较保持同一 $g$ 时的最低代价。见证状态数、原生转移次数、构造时间与独立核验时间分别报告。能否到达目标和达到目标需花多少代价也要分别报告。
