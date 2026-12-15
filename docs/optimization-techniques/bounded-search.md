# 有界搜索：把搜索指向尚缺的证明

有界搜索把每个状态的价值表示为安全区间 `[L, U]`。终局的效用是已知值；未展开的状态和行动格默认从 `[-1, 1]` 开始。受审计的一回合终局包络可以在生成转移前收窄行动格，仍不把它标记为 exact。展开一个行动组合只生成它的直接随机后继，后继状态再由共享节点表示。搜索随后把后继区间沿依赖边回传到父节点。

对状态中的每个行动组合，按随机后继概率分别加权下界和上界，得到下界矩阵与上界矩阵。零和矩阵价值对每个收益单元单调，因此有：

```text
value(lowerMatrix) <= trueValue <= value(upperMatrix)
```

上述区间单调性、单侧区间证书及多回合剪枝安全边界的完整证明见[博弈论与有界证明引理库](../game-theory-lemmas.md)（`L5`–`L8`）。

实现还用矩阵解返回的策略重新计算最低和最高安全收益，并加入浮点保护余量，然后单调收窄节点区间。返回的 `value` 是浮点中点，`valueErrorBound` 向上包住该中点到两个端点的最大距离。只有根区间宽度达到 `tolerance` 才返回 `converged: true`；预算耗尽、节点上限、转移不完整、停滞或访问循环都不会自动成为完成证明。`exact` 只有在完整行动矩阵及其后继都通过 exact 证书时才为真。

若效用是胜 `+1`、负 `-1`、平 `0`，`(V + 1) / 2` 表示“胜利加半个平局”的分数。它只有在没有平局的额外前提下才等于胜率。

## 根策略与决策分析

```ts
import {BoundedSolver} from '../../src/bounded-solver';
import {analyzeBoundedResult} from '../../src/analysis/decision-analysis';

const result = new BoundedSolver({engine: 'native', enablePrior: false}).solve(battle);
const analysis = analyzeBoundedResult(result, 0.04);
```

`enablePrior` 默认开启。Rust 求解器只在符合规模和时间条件的根节点尝试 rollout，用于安排展开顺序。统计字段沿用 `gpuPriorCalls` 和 `gpuPriorMs`，记录实际尝试次数和计入 `searchMs` 的耗时，包括耗尽预算的尝试。字段名不代表使用了 GPU。关闭后两项均为零。这两个统计字段使用二进制协议第 2 版。更新后需用 `npm run build:native` 同步构建插件。

Rust 返回 P1 的下界矩阵策略和 P2 的上界矩阵策略。缺少解时对相应矩阵重新求解，求解失败时返回均匀分布。[决策分析](../../src/analysis/decision-analysis.ts)独立检查策略长度、非负性和总质量，在 `1e-11` 以内的总质量偏差按实际总质量归一化。对每个纯回应计算加权收益并向安全方向舍入。`witnesses` 中的 `supportsReportedBound` 表示该策略本身能否证明对应端点。有效策略即使无法证明求解器的整个端点，仍可提供独立的单侧界。报告区间与独立证据冲突时，分析在 `anomalies` 中给出提示并退回矩阵证据。

`utilityInterval` 与 `expectedScoreInterval` 展示根区间及其分数换算。分数下界向下舍入，上界向上舍入，宽度取换算后的端点之差。即使效用已精确，分数也可能落在两个相邻的浮点数之间。决策判断使用结合有效策略证据的 `certifiedLower` 和 `certifiedUpper`。第二个参数是纯行动可接受的最大后悔度，单位为效用，默认零。例中 `0.04` 对应期望分数差 `0.02`。

- `p1Actions[i]` 和 `p2Actions[j]` 按原矩阵索引给出承诺区间、后悔度和反制行动。P2 的 `securityInterval` 使用 P2 效用，`securityIntervalP1` 保留 P1 视角。
- `pureSuboptimal` 表示只选该行动会损失价值。该行动仍可能是混合均衡的必要组成部分。`excludedFromEquilibrium` 需要逐轮严格区间支配或经验证的零概率上界。
- 对 P1，设对方策略为 `y`，`q = U y`，`B = max(q)`，下界为 `l`。均衡权重 `w` 满足 `l ≤ w q[i] + (1 − w) B`，因此在 `q[i] < B` 时有 `w ≤ (B − l) / (B − q[i])`。P2 在负转置博弈中使用同一推导。无有效对方策略时，权重上界保留为 1，严格支配单独报告。
- `p1Actions[i].excludedP2Responses` 只在 P1 选择行 `i` 时排除对应的 P2 回应，列侧对称。`pairIntervals[i][j]` 保留每个行动对的 P1 效用区间。根区间仍为 `[-1, 1]` 时也可读取这两类信息。

## Rust 持久会话与根行动聚焦

[createNativeSession](../../src/native/session.ts) 在创建时固定局面、行动标签与下标。多次 `advance()` 复用搜索图和累计统计。下标从零开始，按快照中的策略数组顺序指定。

```ts
import {createNativeSession} from '../../src/native';

const session = createNativeSession(battle, {threads: 8, tolerance: 0.02});
try {
  const root = session.advance({maxSearchMs: 100});
  const pair = session.advance({
    focus: {kind: 'pair', row: 0, col: 0}, focusTolerance: 0.005,
    maxSearchMs: 100, maxBytes: 256 * 1024 * 1024,
  });
  const analysis = session.analyze(0.04);
} finally {
  session.close();
}
```

`focus` 默认为 `{kind: 'root'}`。也可用 `{kind: 'row', row: i}` 收窄 P1 纯行安全区间、`{kind: 'col', col: j}` 收窄 P2 纯列安全区间，或用 `pair` 收窄单格。根收敛后仍可继续聚焦。每次调用的 `focusTolerance` 默认取会话容差，可单独调小。`rootConverged` 与 `converged` 表示根达到会话容差，`focusSatisfied` 表示本次目标达标，`exact` 仍要求完整证书。根收敛时仍可能因时间或内存限制停止。

省略 `focus`、指定 `root` 或指定 `pair` 时，可用 `focusGoal: {kind: 'upperAtMost', target: 0.2}` 或 `{kind: 'lowerAtLeast', target: 0.2}` 指定单侧目标。`target` 必须是 `[-1, 1]` 内的有限数，不能同时传 `focusTolerance`。行或列聚焦只支持宽度目标。ABI v2 的 `AdvanceOptions` 仍占 42 字节。偏移 28 的标签 4、5 分别表示单格上界、下界目标，6、7 分别表示根上界、下界目标。根目标的行列均为零，所有单侧目标的容差标志均为假，阈值写在偏移 34 的同一浮点字段。使用新标签前请用 `npm run build:native` 重新构建插件。

设根或该格已发布的 P1 效用区间为 `[l, u]`，阈值为 `t`。

| 目标 | 达标即停，`focusSatisfied: true` | 反证即停，`focusSatisfied: false` 且 `stopReason: 'stalled'` |
| --- | --- | --- |
| `upperAtMost` | `u <= t` | `l > t` |
| `lowerAtLeast` | `l >= t` | `u < t` |

每次 `advance()` 在先验计算和预算准入之前检查目标，终局和续跑也一样。根矩阵发布新区间时再次检查，目标判定优先于同时触发的预算停止。达标时 `stopReason: null`。比较直接使用已发布的浮点端点，不加容差。若 `l < u`，则 `upperAtMost(l)` 和 `lowerAtLeast(u)` 仍未决。即使根已收敛或该格宽度小于会话容差，也要等到有单侧证书或搜索停止。

调用者先读 `focusSatisfied`。若为假，根目标检查 `lowerBound` 和 `upperBound`，单格目标检查 `payoffMatrixIntervals[i][j]`。只有满足反证条件才能判定目标不成立。ABI v2 沿用 `stalled`，搜索本身停滞也会返回这个原因。没有反证时仍属未决，保留 `time`、`max_nodes`、`memory_limit` 等实际停止原因，之后可增加预算续跑。

同一会话可以依次切换阈值、方向或行动格。每次请求独立指定目标，省略 `focusGoal` 时按宽度判断。`snapshot()` 保留最近一次有效 `advance()` 的达标状态和停止原因，参数校验失败不覆盖它们。单侧目标不改变根容差或 `exact` 的判定。

每个工作线程对指定行动格交替选择下界和上界，起始方向按线程编号错开。大矩阵后继的 `security` 策略根据局部区间和访问次数选择方向，`joint` 根据局部区间轮换 HP 角点。指定 `focusGoal` 时仍按上述方式交替调度，同时内部调度容差设为 0，影响前沿候选和惰性初始化的准入条件。

Rust 在 `root` 或 `pair` 指定单侧目标时启用[跨层残差调度](../../native/vgc-core/src/solver/residual.rs)。各线程按编号错开，每四次选点中，两次沿当前路径传递目标，两次使用常规调度。根目标先在根矩阵分配残差，再按请求方向将选中格的局部目标传给随机层。单格目标直接从指定格开始。随机层按概率汇总最新端点，未解析质量保留完整区间。矩阵层用上界解的 P2 策略检查所有行，或用下界解的 P1 策略检查所有列。两层都按目标缺口与加权区间宽度的较小值排序。选中项能单独补足缺口时承担全部缺口，否则按加权宽度比例分摊。

局部目标只影响展开顺序。见证缺失、失效、矩阵区间完全相同或没有可用候选时，在当前节点恢复常规选点。路径走不通时，恢复常规调度状态并在同轮从根重试，仅成功路径计入访问统计。HP 盒仍可探测另一角点或拆分。共享节点不保存目标，达标和反证仍只看本次请求对应的根或单格已发布区间。

`maxSearchMs` 限制本次搜索时间，`maxNodes` 和 `maxBytes` 分别限制累计节点数和保留存储的分配。时间和字节上限设为零时不限。`stats.retainedBytes` 是搜索图等保留分配的记账值，不等于进程 RSS。遇到 `memory_limit` 可提高预算续跑。`snapshot()` 与 `analyze()` 不推进搜索。快照的 `stats.advanceSearchMs` 为零，`stats.searchMs` 为累计值。

### 只读检查 HP 盒与规范状态

从仓库根目录构建并运行 [inspect_partition](../../native/vgc-core/examples/inspect_partition.rs)。输入使用原生 ABI 的 `encodeStaticContext` 和 `encodePersistentState` 生成的二进制文件。每个行动对或状态按参数顺序输出一行 JSON。

```sh
cargo build --offline --release --example inspect_partition --manifest-path native/vgc-core/Cargo.toml
native/vgc-core/target/release/examples/inspect_partition inspect ctx.bin state.bin 0,0 1,0
native/vgc-core/target/release/examples/inspect_partition canonicalize ctx.bin state.bin other.bin
```

`inspect` 接受一个或多个从零开始的 `行,列`，对应会话的 `rootActions1`、`rootActions2`。它直接计算该格的分布，合并强制 1×1 换人，再按原生搜索规则格式化。前两项计数是原始结果数和换人处理后的结果数。`formattedBeforeTail` 和 `formattedAfterTail` 分别为尾部归桶前后的项数。

归桶后各类的 `count` 和 `mass` 互斥。终局和具体状态单列。有上角点的盒按是否需要不倒下或无吸血条件分组；缺少上角点时，含可变 opaque 轴的盒归入 `noUpperOpaque`，其余归入 `noUpperOther`。`distinctUpperStates` 统计两类可用上角点按完整规范状态去重后的数量，条件角点仍需验证条件。`deferredTail` 只计桶及其质量，`deferredItems` 为桶内项数。未解析的 `remainingMass` 单列。诊断不推进搜索，也不把尾部质量当作已知收益。

`canonicalize` 接受同一上下文的一个或多个状态文件。`index` 从零开始，`canonicalHex` 是规范化后用原生编码器写出的完整字节，`canonicalHash` 是 16 位十六进制哈希。判断身份时比较同一上下文下的完整字节，哈希仅用于索引。

终局只按胜负方或平局区分。规范化会清空双方队伍和出战槽位，当前 ABI 解码器要求每方有一个或两个出战槽位。因此终局的 `canonicalHex` 仅用作身份键，需要重新解码时请保留原始输入。

## 一个区间传播例子

假设一个 1×1 行动有概率 `0.75` 直接胜利，概率 `0.25` 进入未知状态 `X`。开始时：

```text
X = [-1, 1]
root = [0.75 + 0.25×(-1), 0.75 + 0.25×1] = [0.5, 1]
```

如果后来证明 `X = [0.2, 0.6]`，根变成 `[0.8, 0.9]`；如果再证明 `X = [0.4, 0.46]`，根变成 `[0.85, 0.865]`。最后一个宽度已经小于 `0.02`，所以中点 `0.8575` 的误差至多为 `0.0075`，无需把 `X` 求成 exact。

多行动时不能把格子平均。P2 会选择回应，所以必须分别求上下界矩阵的博弈值；未知格仍然影响矩阵的安全界。

## 同步渐进式转移

同步原生 bounded 搜索以可续跑游标逐批生成随机转移；每批最多尝试 32 次整回合重放，并使用不晚于全局 deadline 的 25 ms 合作式截止。游标按待处理随机前缀的概率选择下一次重放，仍从原始回合 snapshot 重放，不保存回合中间的模拟器状态。每次返回累计完成的 outcomes 与尚未完成的概率质量 `remainingProbability`，已完成的质量不会单独归一化：

```text
cell.lower = Σ completedProbability × child.lower − remainingProbability
cell.upper = Σ completedProbability × child.upper + remainingProbability
```

这些 partial 格可以参与上下界矩阵证明。单格只有 remainingProbability 为零、游标完成且所有后继 exact 时才可参与 exact 证书；节点 exact 还要求完整行动矩阵全部满足该条件。搜索可以在证书足够时结束，保留未枚举的概率质量；这不等同于省略概率分支。调度比较 `2 × remainingProbability` 与最大的 `child.probability × child.width`，选择继续枚举该格或沿已生成后继下降；其他行动格仍由现有矩阵证明调度选择。

游标在随机调用的合作式截止处中断时，会保存当前已选择的前缀及其当前质量；此前放入队列的兄弟前缀保持独立，恢复时不会重复其概率质量。每次 advance 的 simulatorRuns 计入累计 stats；expandedCells 只在第一次接受该格时增加。单次模拟器调用仍不能被任意抢占。重放次数上限按整格游标累计，不会随 advance 重置。

自定义 adapter 可以提供可选 createTurnCursor，未提供时保留完整 enumerateTurn 合同；普通 complete:false 返回仍表示转移不完整、不能被当作 partial 分布。exact 和 worker 路径继续使用完整 enumerateTurn。原生游标不使用 PP 转移模板，完整枚举路径的 PP 缓存不受影响。重复 PP 局面可能退化；大量近等概率叶仍需要大量重放，收益须由独立性能测量确定。

接受渐进转移时，概率验证的总质量包含已完成 outcomes 与 remainingProbability，允许总和误差 τ = 1e-9。未完成批次将已完成的原始概率除以固定分母 1+τ，其余质量保留为未知；上式中的内部 remainingProbability 因此同时包含未探索质量和最终归一化的舍入余量。完整批次才按实际总质量归一化。不能将每个未完成批次独立归一化后求单调交集：后续批次允许不同的总和误差，旧端点可能排除完整价值。

TypeScript 在[证书算术模块](../../src/analysis/certificate-math.ts)中用 `2^-1074` 为单位精确表示输入的二进制浮点数。随机格按原始权重累加，拆分后继时按子权重的比例精确分配父质量，最后一次除法对下界向下、上界向上舍入。同步与异步搜索共用这套回传逻辑。

Rust 保留条件 HP 分布中的正权重，并按浮点位模式比较权重。依赖具体 HP 的招式会先展开相关宝可梦的分布，只依赖阈值的效果可按阈值分支。绝对分支质量被截断或正概率乘积下溢时，未解析质量计入 `remaining_mass`，按未知效用处理。

设已知原始质量为 m、加权下界为 K，未来完整总质量为 T ≤ 1+τ，则最坏下界为 (K+m)/T−1。因为 K+m ≥ 0，取最大分母最保守；上界 1+(K−m)/T 同理。这依赖游标的累计合同：已发布的原始分支概率继续存在，后续批次增加证据。保留的舍入余量不改变完整转移或 exact 合同。

## Rust 后继矩阵与并发计数

根节点和不超过 128 格的后继节点直接保存稠密数组。更大的后继节点使用[稀疏坐标页](../../native/vgc-core/src/solver/arena/storage.rs)，每页 32 格。未填坐标保留完整区间 `[-1, 1]`。已填坐标分别保存上次同步的端点，即使等价组相同，各坐标也可能在不同时间加入。填充率达到 40% 后，在矩阵写锁内将各坐标的已发布端点与组索引一次性复制到稠密数组。未同步的变化仍由下一次回传处理。

[并发页](../../native/vgc-core/src/solver/arena/concurrency.rs)仅在写入时初始化，生命周期独立于矩阵布局。读取缺页得到未展开状态和零在途计数。矩阵转为稠密存储时，其他线程持有的在途计数引用保持有效。

缺格足以确定该行的最小下界为 −1、该列的最大上界为 +1。已填格也可能仍处于端点，调度时按实际端点统计阻碍证明的格数。完整重建只遍历行、列与已填坐标。[矩阵回传](../../native/vgc-core/src/solver/backup/solve.rs)先检查 L4 复用和纯鞍点，只有需要求解 LP 的稀疏矩阵才借用工作线程的稠密缓冲区。L5 仍按原顺序对每个合法回应计算加权收益。布局核验和边界见 [Rust M2 记录](../optimization-records/rust-m2-memory-2026-12-14.md)。

## Rust 惰性 HP 盒与唤醒

HP 盒的每个角点独立记录已连接的子节点或惰性数值端点。仅允许查询某侧时，该侧仍可能因节点上限而缺失。前沿排序和回传只读数值与证明来源。需要具体状态时，按双方相反方向选择 HP 极值，再规范化。仅在所有轴的单调条件成立时才能使用相应角点证明。

按概率稳定排序的尾部保存具体状态或盒的基态与轴，按原顺序每次揭示至多四项。发布前复核原盒身份、组内 UID 与总质量，失败时保留原盒。若尾部轴数或偏移无法表示，保留原始结果。联合支配订阅达到预算时，按目标组退避清理失效订阅并仅在回收出名额后重试；未订阅的惰性项仍可按需查询，前沿筛选阈值随求解容差缩小，精确订阅独立工作。实现和验证见 [Rust M1 记录](../optimization-records/rust-m1-memory-2026-12-14.md)。

## 一回合终局包络

同步 native bounded 路径先做 solve 范围的原生函数审计，再在每个节点独立检查状态准入。根节点不满足局部证明条件，不会阻止后继获得证书。例如完整画皮的根不准入，后继形态已使原生画皮判断失效时仍可准入。

每个节点准备一份独立 snapshot，同一节点内按行动方与招式共享伤害、命中和 HP 界的数值摘要。未缓存的招式各用新恢复的原生 Battle 枚举完整暴击与伤害随机质量；不跨行动格共享可变 Battle，也不跨不同 HP 节点复用摘要。先手和回复方的准入条件分别保留，角色仅改变后续区间公式。概率尾部需要完整质量，不能用伤害端点代替。

原生伤害随机树给出首招 KO 质量 `[aL,aU]`（含首招命中）；对未 KO 的保留前缀，副作用条件概率上界为 `c`，回复命中下界为 `h`，回复命中后的 KO 质量下界为 `k`，于是回复终局质量至少 `(1-aU)(1-c)hk`。这些条件界逐层相乘，不假设独立；其余概率仍未知。多段首招仅在最大伤害乘最大命中数仍无法 KO 时使用回复证书。Torrent 的高低 HP 区域及一次 Sitrus 回复分别用原生伤害 profile 与 HP 上界覆盖。

Life Orb 的伤害倍率仍由原生回调执行。首手携带反伤效果时，只在初始 HP 大于 `ceil(baseMaxhp/10)` 时保留自身 KO 下界；回复方携带反伤效果时，还要求其 HP 下界减去首招最大总伤害后仍高于该反伤上界。否则对应终局质量保持未知，不将伤害与存活两个相关事件视为独立。一个自定义 item 同时组合原生反伤与回血 updater 会跨过初始回血阈值，因此不准入。

当前准入仅覆盖 Gen9 双方各最后一只、无异常或场地状态、固定威力的单目标招式。事件槽与原生 callback identity 同时受审计；contact 仅在被击方无 Rough Skin 反伤处理器时允许。完整画皮、变身、受抑制 item、动态威力、未分类事件、保护、替身、吸血、招式自伤、速度平局及包含 Life Orb 倍率后的伤害截断溢出区域均回退。满 HP 气势披带将对应原始 KO 下界归零。

这只是一份区间证书，不是完整转移分布。`outcomes` 仍为空，`exactCertified` 仍为 false；若继续生成实际转移，区间仅与已有包络求交集。矩阵维度与所有合法行动保留不变。完整准入见 [terminal-envelope.ts](../../src/terminal-envelope.ts)；包络不外推至双打、换人或未审计规则。

## 前沿选择与证明方向

`security` 和 `joint` 都只决定下一项工作，不改变区间计算。

`security` 先决定本轮要改善的证明方向：

- 下界证明先按每个 P1 行的 lower floor（该行格子下界的最小值）选择行，近等时按该行 lower mean 选择；再在选中行中选择下界最需要改善的格子，端点近等时比较格子宽度。
- 上界证明先按每个 P2 列的 upper ceiling（该列格子上界的最大值）选择列，近等时按该列 upper mean 选择；再在选中列中选择最需要限制的格子，端点近等时比较格子宽度。

根节点使用自适应方向。当根仍在全局上界 `1` 时，先找下界最强的 incumbent 行；如果该行所有格子的 optimistic floor（格子上界的最小值）仍能达到根上界，就继续做 lower proof；否则切到 upper proof，检查可能压低根上界的回应列。根上界已经低于 `1` 后，`proofTurn` 在 lower 和 upper 方向之间交替。

一旦方向在一次 `_selectFrontier` 下降中确定，它会沿当前选择的正概率后继继续携带。这样，正在改善根下界的路径不会在后继节点突然改做上界搜索；上界路径同理。当当前证明方向对应的矩阵价值严格超出最佳纯行安全界或严格低于最佳纯列安全界时，局部选择优先填充当前矩阵中尚未生成的格子，再使用 joint 支持；单一纯行或纯列不能表示该矩阵的安全策略。

纯方向候选按当前区间的 lower floor/mean 或 upper ceiling/mean 排序；比较使用 `FRONTIER_TIE_EPSILON = 1e-9`，只影响调度，不放宽证书。如果选中的纯行或纯列已没有可收窄的端点潜力，就回退到 joint。行最低收益的可能范围是 `[min L, min U]`，列最高收益的可能范围是 `[max L, max U]`；例如列中已有 exact +1，计算其他格也不能降低该列的最高收益，但该列仍保留在混合矩阵中。

若 lower proof 选中的行的 `min U` 不能达到全局上界 `+1`，或 upper proof 选中的列的 `max L` 已高于全局下界 `-1`，会先在当前矩阵填充未生成格，再沿已生成后继继续下降。这些极值候选在每轮根据增量更新后的区间重新选择，不会把早期的行列判断冻结。

`joint` 使用：

```text
upper-solution 的 P1 概率
× lower-solution 的 P2 概率
× 当前格宽度
```

来选择行动组合，再用“后继概率 × 后继宽度”选择下一层后继。上下界解来自不同矩阵，不能当作已证明的真实联合均衡分布。分数为零或选择路径没有可展开后继时，会使用宽度回退。

`auto` 默认从 `security` 开始。若根下界矩阵的价值高于所有纯行安全界，或根上界矩阵的价值低于所有纯列安全界，就认定根需要混合证明并切换到 `joint`。一旦 `auto` 切换，`autoJoint` 在本次 solve 中保持为真，不会因下一次局部矩阵暂时看起来纯而切回 security。显式选择 `security` 时仍可在当前调用失败后尝试一次 joint。

## 已生成未知格、循环与图回退

行动格开始生成后，保存累计完成的随机后继和概率；渐进格另保留游标及未完成质量。若选中的已生成格传播后仍为完整 `[-1, 1]`，它没有提供方向信息；在下降到这个后继前，会先扫描当前节点的未生成兄弟格。security 下界证明优先同一行，再同一列，再其余格；上界证明优先同一列，再同一行，再其余格，同级按支持度与宽度排序。joint 本身已优先处理未生成格。这避免忽略同一矩阵中仍能提供证据的行动组合；兄弟格规则只改变调度顺序，保留未知格的 `[-1,1]` 语义。

异步版继承相同的 `_selectFrontier` sibling 选择。它的差异在于 `_cellBatch` 可以把多个未生成格一次交给 worker：选中的 frontier 格优先，其余格按当前支持度和间隔组成批次。worker 的完成顺序不改变主线程持有的区间和证书规则。

如果 security 和 joint 都因循环、不可用后继或没有可展开支持而返回空，`_findAnyFrontier` 会扫描已经 intern 的图：跳过终局和区间已足够窄的节点，选择尚未初始化的节点、尚未生成的行动格或仍有游标的未完成格。它只恢复可达图上的工作机会，不把循环当作已解，也不删除任何行动。若图中确实没有可展开工作，结果保持当前安全区间并报告停滞或节点限制。

循环节点的上下界只会在端点有用地收窄时传播；当前实现不是随机博弈不动点求解器。访问过自身或其他已在路径中的节点，不能推出 exact 或收敛。

## 增量传播与证书停止

共享后继只 intern 成一个节点，并记录所有父节点。后继端点或 `exactCertified` 标志变化时，沿父节点依赖队列传播。因此即使数值端点不动，仅 `exactCertified` 从 false 变为 true 也会使父节点刷新；只有节点对外端点和 exact 状态都没有变化时，才不重复求解上游矩阵。

根达到容差后可以停止，即使某些行动格尚未生成。停止表示根的区间证书已经足够窄，不表示这些行动被硬删除、被判定为不合法或被按 fixture 名称排除。完整行动行列仍然保留在矩阵形状中，没有包络证书的未生成格仍以 `[-1,1]` 参与安全界；因此结果可以是 `converged: true` 且 `exact: false`。这也是为什么“达到容差”与“求完所有策略后精确求解”必须分开报告。

## 同步、异步和当前边界

同步版的 `warmStartRoot` 只初始化根的行动维度；之后由证明前沿逐格生成转移。`lazyCells` 仍作为兼容输入保留，但同步和异步都不再用它切换前沿调度或节点填充方式；完整行动矩阵始终保留，未生成格以包络证书或默认 `[-1,1]` 参与安全界。

异步版把选中的前沿工作交给常驻 worker 批次。主线程拥有节点、矩阵、区间 backup 和前沿选择；worker 只生成直接转移。`_cellBatch` 按当前策略支持度和格宽度排序，把选中的 frontier 格放到批次前面，并最多提交 `min(workerCount, batchSize, 未生成格数)` 个格子。批次内可能同时生成多个行动格，所以计时边界和完成顺序与同步版不同；区间传播仍在主线程按返回结果完成。worker 不兼容固定原生规则、使用自定义 adapter 或规则审计失败时回退同步 backend。

同步与异步都在转移和 backup 边界检查 deadline；原生模拟器调用本身不能被抢占，正在运行的调用可能使实际 elapsed 超过预算。完整枚举返回 `complete: false` 时，不接受该次不完整结果；带 `remainingProbability` 的游标结果则按前述部分质量公式参与证明，剩余部分始终未知。

该算法针对当前一只 active 对一只 active、有限 PP 和有限离散随机分支的 1v1 状态图。它不是完整单打换人、队伍选择、双打或完整 Simultaneous Move Alpha-Beta（SMAB）求解器；真正可再生的循环需要独立的不动点随机博弈算法。规则审计、双精度矩阵、状态序列化和随机等价优化依赖固定的 `@pkmn/sim` 版本，升级后必须重新验证。

历史策略调度实测见[策略证书搜索记录](../optimization-records/strategy-certificates-2026-09-07.md)，不把单个 case 的成绩外推到其他局面。运行口径见[benchmark 指南](../benchmarking.md)；实现索引见 [bounded-solver.ts](../../src/bounded-solver.ts) 的 `_cellBounds`、`_refresh`、`_backupFrom`、`_selectFrontier`、`_findAnyFrontier`，以及 [async-bounded-solver.ts](../../src/async-bounded-solver.ts) 的批次展开、[progressive-transition.ts](../../src/progressive-transition.ts) 的游标和 [terminal-envelope.ts](../../src/terminal-envelope.ts) 的受限包络。验证包括 [bounded-solver.test.ts](../../test/bounded-solver.test.ts)、[bounded-stochastic.test.ts](../../test/bounded-stochastic.test.ts)、[bounded-strategy-proof.test.ts](../../test/bounded-strategy-proof.test.ts)、[bounded-native-certificate.test.ts](../../test/bounded-native-certificate.test.ts)、[progressive-transition.test.ts](../../test/progressive-transition.test.ts) 和 [terminal-envelope.test.ts](../../test/terminal-envelope.test.ts)。
