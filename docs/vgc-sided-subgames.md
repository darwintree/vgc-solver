# dev/13-bulk 可重放子博弈

[独立脚本](../scripts/vgc-sided-bench/subgames.mjs)从 [2v2 固定抽样计划](optimization-records/data/2v2-direct-2026-12-17-plan.json) 中的 `dev/13-bulk` 原生满 PP 根局出发。按存活数标记 1v2、2v1、1v1，始终使用 Champions 双打上下文。三个分支覆盖高耐久、集火后减员、守住和有效攻击 PP 消耗。这些是按机制挑选的诊断样本，未根据正式限时结果做难度排名，也不能用来估计原局胜率。

## 导出与复核

在仓库根目录使用 Node.js 24+、已编译的 `dist/src` 和 `dist/native/vgc_core.node`。导出目录须为新目录。以下命令可独立运行，无需外部录像或临时原局。

```bash
work=$(mktemp -d)
setdir="$work/subgames"
node scripts/vgc-sided-bench/subgames.mjs --out "$setdir"
node scripts/vgc-sided-bench/subgames.mjs --out "$setdir" --check
node --test --test-isolation=none scripts/vgc-sided-bench/*.test.mjs
```

如已有 `generate.mjs` 生成的原局，可在导出或复核时同时比对原局两个二进制文件。

```bash
node scripts/vgc-sided-bench/subgames.mjs --out "$setdir" --check \
  --prepared /tmp/pokemon-13bulk-inputs/dev/13-bulk
```

原局抽样种子为 `20261217`，默认对战种子为 `[1,2,3,4]`，初始 HP 依次为大比鸟 154、墓扬犬 157、盔甲鸟 132、波士可多拉 135。脚本校验满 PP 和固定的原局上下文、状态 SHA-256。每一步都从 `legalActionsNative` 找到对应命令，用 `stepBattleNative` 枚举完整分布。相同命令交给 `@pkmn/sim`，以四只成员 HP 唯一定位正概率、非终局的后继，再核对场地、全员倒下标记与 PP，以及每个存活成员的完整解码状态。分支有歧义或核对失败即停止。

导出直接保留原生返回的 `state.bin` 和原局 `ctx.bin`，包括倒下成员、原槽位、招式、PP、守住连续计数及历史。倒下成员的部分历史在模拟器重新提取时有差异，例如最后招式、受击次数和在场回合数。因此这里验证实际路线和存活成员状态，不声称两个实现的全部历史字节相同。

`index.json` 列出各 `dev/<id>/` 路径、哈希及原生行动数。`manifest.json` 中的 `roster` 是人工查阅用的摘要，`steps` 从根开始逐回合记录双方命令、零基行动索引、槽位动作、该行动对下的条件分支概率、后继 HP 与状态哈希。概率没有包含玩家选择行动的概率。`--check` 重放所有路线并逐字节核对目录内容，求解时只读取已导出的二进制输入。

## 从双侧报告选行动对

[gaps.mjs](../scripts/vgc-sided-bench/gaps.mjs) 接受原生 `both` 报告。先按输入字节、合法行动与全部对手回应独立复价，再对当前两份首招混合共有的行动对按[加权未证宽度](optimization-records/13-bulk-proof-budget-2026-12-20.md#四个行动对和首招重混)排序。下面复查[五秒 GPU 试验](optimization-records/13-bulk-cuda-fives-2026-12-20.md)的三份报告。复查本身不需要 GPU。

```bash
work=$(mktemp -d)
node scripts/vgc-sided-bench/generate.mjs --split dev \
  --plan docs/optimization-records/data/2v2-direct-2026-12-17-plan.json \
  --out "$work/inputs"
tar xzf docs/optimization-records/data/13-bulk-cuda-fives-2026-12-20.tar.gz -C "$work"
node scripts/vgc-sided-bench/gaps.mjs "$work/inputs/dev/13-bulk" \
  "$work"/fives/official/B*/report-1.json --top 5
```

每个文件一行 JSON。`deterministicWidth` 表示复价后的确定性宽度。即使报告另附抽样结果，诊断只用确定性保证。`weightedGap` 计入全部正概率行动对。`--top` 只限制展示和原生转移枚举的数量。每个 `cell` 是原生零基 [P1, P2]，可用于下面的 `--cell`。其中 `probability` 是两边独立抽招时的联合概率，`lower` 和 `upper` 是该格的 P1 保证区间，`contribution` 是概率乘以保守向下取整的未证宽度。`outcomes` 与 `nonterminal` 分别统计原生后继和其中尚未终局的数量。

B1 的 (49,68) 和 (51,47) 分别贡献约 0.0364 和 0.0514，但前者只有一个后继，后者有 19,665 个。先看规模再决定导出哪些局面。这个诊断用于选择当前策略下的小局，不能排除新行动组合重混后更优的可能。

## 导出固定行动对的全部随机后继

`--cell` 接受从 0 计的原生行列索引，可重复指定。使用它时仅导出指定的行动对。每一对都从相同的满 PP 根局开始，先按固定种子用模拟器复核实际路线，再保存 `stepBattleNative` 给出的全部原生后继。每个 manifest 的 `steps[0].simulatorReplay` 标明该分支是否匹配模拟器。仅支持所有后继均非终局、无剩余质量的行动对。含终局的行动对会拒绝导出，防止略去已经确定的分数。

以下三格来自原局 30 秒预算下 P2 第 37 行的三个最弱回应。它们形成一个额外的四存活对照集，不改变默认六局的索引。需要已生成的 `VGC_SUBGAMES_ROOT` 时可按[手写策略验证](#手写策略验证)一节准备，或省略 `--prepared` 从固定抽样计划生成。

```bash
for mode in '' '--check'
do
  node scripts/vgc-sided-bench/subgames.mjs --out "$work/remaining" \
    --cell 36,37 --cell 30,37 --cell 31,37 $mode
done
node scripts/vgc-sided-bench/run.mjs --index "$work/remaining/index.json" \
  --out "$work/remaining-direct" --binary native/vgc-core/target/release/vgc-sided \
  --depth 32 --ms 1000 --runs 1 --workers 4 --direct --rollouts 128 --seeds 0 --target-pp 10
```

对四存活局面，`--direct` 申请直接伤害路径，实测是否准入以每个结果的 `direct` 和 `threads` 为准。[直接伤害准入](../native/vgc-core/src/solver/sided/direct/admission.rs)在副本上按原生规范键检查场地上一招，以及每名成员上一招的索引、ID、属性、失败标记、累计受击数和用招记录。仅上述字段使用规范化取值，规则仍会读取的非默认历史继续触发回退。HP、PP、守住历史、在场回合与有效效果均以原始状态判断。战斗和合法行动生成始终使用原生输入，子局独立起算有限视界。

### 墓扬犬和盔甲鸟都成功守住

[P1 按需回读](optimization-records/13-bulk-zones-2026-12-20.md)和 [P2 联合复价](optimization-records/13-bulk-p2-join-2026-12-20.md)的首招混合都会进入下面两组后继。这里四只仍在场，墓扬犬与盔甲鸟上回合均守住成功。波士可多拉的修长之角都打向墓扬犬，大比鸟的勇鸟猛攻分别打向盔甲鸟与波士可多拉。两组的区别来自命中、伤害与反伤，可以一起检查连续守住和交替守住的策略。未损血分支的四只也都已经消耗过一次 PP。

```bash
work=$(mktemp -d)
for mode in '' '--check'
do
  node scripts/vgc-sided-bench/subgames.mjs --out "$work/cycle" \
    --cell 49,68 --cell 59,68 $mode
done
```

对战种子和索引版本同上，索引 SHA-256 为 `e342d72ec5f1f175ee26fbe8a0ce1aeba6e8dbc38140118ed4f936c3118f520c`。9 个原生后继均有 100 × 100 个合法同时行动对。下表按 `13-2v2-cell-行-列-序号` 的序号列出。墓扬犬和盔甲鸟的 HP 均为 157 和 132。两组条件概率分开归一，不能合在一起平均。

| 行、列 | 序号 | 大比鸟 HP | 波士可多拉 HP | 条件概率分子，分母 384 |
| --- | --- | --- | --- | --- |
| 49、68 | 0 | 154 | 135 | 384 |
| 59、68 | 0–2 | 150、150、150 | 122、123、124 | 69、207、92 |
| 59、68 | 3–5 | 148、148、148 | 116、117、118 | 5、6、3 |
| 59、68 | 6–7 | 147、149 | 115、119 | 1、1 |

原生重放覆盖全部 9 个分支。固定种子的模拟器分别落在第一组的序号 0 和第二组的序号 1。保留其余 7 个分支的原生状态和概率。独立测量可用以上 `cycle/index.json` 替换前一节的 `remaining/index.json`。要把分数回传根局，还需按该行动对的条件概率加权，验证各项剩余资源，并将两方分别放回所有对手回应中复价。

## 同阵容的留出查询

本例的原生满 PP 根局保留抽样计划指定的起始 HP [154,157,132,135]。只按阵容编译时，四只的最大 HP 是 [160,169,172,177]。编译器不读取任何查询的起始 HP。

固定一对阵容并限制编译时间时，另保留 21 个在线查询，检查编译产物能否在同一阵容的不同状态复用。它们与原生满 PP 根局共用逐字节相同的上下文。满 PP 根局单独报告。以下五组依次为 6 个轮换守住、9 个给定行动对的原生后继、1 个 2v1、2 个相邻 HP 的 1v2 和 3 个同血量不同 PP 的 1v1。21 个状态的哈希各不相同。编译时不读取这些查询，在线按实际状态验证，不能把查询的达标比例当成原局的胜率。

```bash
h=$(mktemp -d)
for mode in '' '--check'
do
  for group in rotation duo adjacent duel-pp
  do
    node scripts/vgc-sided-bench/subgames.mjs --out "$h/$group" "--$group" $mode
  done
  node scripts/vgc-sided-bench/subgames.mjs --out "$h/cycle" --cell 49,68 --cell 59,68 $mode
done
node --input-type=module - "$h" > "$h/queries.txt" <<'JS'
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
for (const group of ['rotation', 'cycle', 'duo', 'adjacent', 'duel-pp']) {
  const path = join(process.argv[2], group);
  const {entries} = JSON.parse(readFileSync(join(path, 'index.json')));
  for (const entry of entries) console.log(join(path, entry.path));
}
JS
```

`--rotation` 从原生满 PP 开始，连续走 16 回合。奇数回合大比鸟的勇鸟猛攻被盔甲鸟守住，修长之角被墓扬犬守住。偶数回合大比鸟与波士可多拉守住，墓扬犬扫墓打波士可多拉，盔甲鸟勇鸟猛攻打大比鸟。四只 HP 始终为 154、157、132、135。按每回合的实际命令重查合法行动，所有步骤均为唯一后继，并用同一次模拟器对战重放。轮换组索引 SHA-256 为 `f559b8a2e9e7940f7d8ee540cd8139fdc589fdd13043343e014fe0b10142c556`。

| 回合后 | 四只守住剩余 PP，按原槽顺序 | 上轮成功守住 | 两方各自合法联合行动数 |
| ---: | --- | --- | ---: |
| 2 | 7、7、7、7 | 大比鸟、波士可多拉 | 100 |
| 7 | 5、4、4、5 | 墓扬犬、盔甲鸟 | 100 |
| 8 | 4、4、4、4 | 大比鸟、波士可多拉 | 100 |
| 14 | 1、1、1、1 | 大比鸟、波士可多拉 | 100 |
| 15 | 1、0、0、1 | 墓扬犬、盔甲鸟 | 90 |
| 16 | 0、0、0、0 | 大比鸟、波士可多拉 | 81 |

## 百万吨重踢与有效攻击 PP

下列四组是可选导出模式。每次选择一个模式，保留默认六局。各局均从同一份原生满 PP 根局起步，按各自对战种子连续重放。索引中的 `source.battleSeeds` 记录逐局种子，状态包保留所有成员的剩余 PP 和守住连续次数。

```bash
work=$(mktemp -d)
for mode in kick duel-pp crossfire stall; do
  node scripts/vgc-sided-bench/subgames.mjs --out "$work/$mode" "--$mode"
  node scripts/vgc-sided-bench/subgames.mjs --out "$work/$mode" "--$mode" --check
done
```

`--kick` 从[第 7 版反制](optimization-records/13-bulk-probe-2026-12-20.md)提取四个 1v2。盔甲鸟燕返和波士可多拉百万吨重踢集火大比鸟，后者因攻击反伤进入击杀范围。每个首招组合选择一个最常见的命中后继。见[全部命中后继的单侧证书](optimization-records/13-bulk-kick-2026-12-20.md)和[首招 40 的 45 局双侧证明](optimization-records/13-1v2-kick-40-p2-2026-12-20.md)。代表局 `13-1v2-kick-40` 的离线安全区间为 [0.41109721, 0.41843184]。

| ID | 根行动对 | HP，按原槽位 | 墓扬犬刚守住 | 种子 |
| --- | --- | --- | --- | --- |
| `13-1v2-kick-40` | 40,1 | 0/157/68/135 | 否 | 1,2,3,9 |
| `13-1v2-kick-49` | 49,1 | 0/157/102/135 | 是 | 1,2,3,4 |
| `13-1v2-kick-51` | 51,1 | 0/157/132/96 | 否 | 1,2,3,7 |
| `13-1v2-kick-59` | 59,1 | 0/157/132/123 | 是 | 1,2,3,4 |

`--duel-pp` 从[第 16 回合仍未结束的对战](optimization-records/13-bulk-duel-pp-2026-12-20.md)选出三个同血量单挑。墓扬犬 19 HP，波士可多拉 69 HP。波士可多拉只有修长之角能伤到墓扬犬。只看 HP 会将三局错误合并。

| ID | 修长之角 PP | 墓扬犬守住 PP | 刚守住者 | 已核验 P1 分数 |
| --- | ---: | ---: | --- | ---: |
| `13-1v1-spent` | 0 | 0 | 墓扬犬 | 1 |
| `13-1v1-last` | 1 | 0 | 墓扬犬 | 1/24 |
| `13-1v1-mix` | 1 | 1 | 波士可多拉 | 约 0.47589833 |

## 友伤与自动更换目标

`--crossfire` 单独导出两个 1v2，命令见[上述循环](#百万吨重踢与有效攻击-pp)。在[首回合减员双侧配对](optimization-records/13-bulk-paired-2026-12-20.md)的 625,577 条后继中，前者对单格剩余宽度的贡献最大，后者单点宽度最大。原生行动对从零计，D=4×384⁴，仅给定这对行动时才使用表中的条件概率。

| ID | 行动对 | HP，按原槽位 | 种子 | 条件概率 |
| --- | --- | --- | --- | --- |
| `13-1v2-retarget` | 41,37 | 0/127/38/86 | 1,2,5,41474 | 1218816/D |
| `13-1v2-crossfire` | 61,39 | 0/91/62/50 | 1,2,208,54071 | 5888/D |

第一局大比鸟勇鸟猛攻打盔甲鸟，盔甲鸟的勇鸟猛攻暴击击倒大比鸟。墓扬犬用强化后的扫墓打波士可多拉，后者原先瞄准大比鸟的修长之角自动改打墓扬犬。第二局大比鸟用勇鸟猛攻打己方墓扬犬，盔甲鸟击倒大比鸟，墓扬犬用强化后的扫墓打波士可多拉，波士可多拉用修长之角打己方盔甲鸟。两局墓扬犬扫墓、盔甲鸟勇鸟猛攻、波士可多拉修长之角均余 11、15、11 PP，守住均余 8 PP，未连守。

```bash
node scripts/vgc-sided-bench/subgames.mjs --index "$work/crossfire/index.json" \
  --ms 1000 --workers 1 --runs 1 --tolerance .10 > "$work/crossfire.jsonl"
```

600f027 加工作区改动，WSL2 i5-13600K，Rust 1.90.0 release，Node.js 24.20.0、sim/mods 0.11.2，原生 bounded 单线程，预热 0，各测一次。两局均因时间停止。表中求解器宽度为胜负差口径，胜加半平口径除以二。该命令的原始容差 0.10 对应后者 0.05。

| 末尾 ID | prepare ms | search ms | total ms | 求解器宽度 | 胜加半平宽度 |
| --- | ---: | ---: | ---: | ---: | ---: |
| retarget | 0.083 | 1000.008 | 1004.171 | 1.691881 | 0.845941 |
| crossfire | 1.845 | 1000.013 | 1002.879 | 0.134491 | 0.067246 |

## 延迟击倒与守住消耗

`--stall` 按[上述循环](#百万吨重踢与有效攻击-pp)导出 `13-1v2-stall`。种子 [1,2,5,56125]，按零基行动对 (40,67)、(30,47)、(40,68)、(46,47) 连续重放。四步的 HP 依次为 [69,157,132,135]、[69,119,83,135]、[69,87,83,135]、[0,45,9,135]。终点四槽 PP 依次是 20/7/13/20、9/16/19/8、20/14/6/16、8/8/20/8，守住均无连续成功记录。

在[第 8 版固定对手](optimization-records/13-bulk-v8-pressure-2026-12-20.md)会在特定回合双守时，墓扬犬可以延后击倒盔甲鸟，让守住重新生效，P1 的一个反制至少拿到 0.88777533。[第 9 版的局部证明](optimization-records/13-bulk-v9-play-2026-12-20.md)把任意合法 P1 续招限制到 0.000048821 以内。此处比较同一状态下两种固定的 P2 策略。

```bash
for tol in .20 .000001; do
  node scripts/vgc-sided-bench/subgames.mjs --index "$work/stall/index.json" \
    --ms 1000 --workers 1 --runs 1 --tolerance "$tol" > "$work/stall-$tol.jsonl"
done
```

通用原生 bounded 的双方都可以自由选招。环境沿用友伤对照，预热 0，每档单线程独立运行一次。原始记录附在[根矩阵研究包](optimization-records/data/13-bulk-repair-2026-12-20.tar.gz)的 expected/stall.jsonl 和 expected/tight.jsonl。

| 胜负差容差 | prepare ms | search ms | total ms | P1 胜加半平区间，端点向外取整 | 停止 |
| ---: | ---: | ---: | ---: | --- | --- |
| 0.20 | 0.085 | 1.618 | 3.564 | [0, 0.037038] | 达到容差 |
| 0.000001 | 0.119 | 1000.016 | 1003.069 | [0, 0.000048821] | 时间截止 |

## 六个检查点

表中 HP 顺序为墓扬犬 / 盔甲鸟 / 波士可多拉，大比鸟均已倒下。守住列记录上一回合成功使用守住的存活成员，此时 `protectStreak=1`。

| ID | 已走回合 | HP | 守住 | 选择依据 |
| --- | ---: | --- | --- | --- |
| `13-1v2-bulk` | 1 | 157 / 132 / 131 | 墓扬犬 | 燕返和百万吨重踢击倒大比鸟，三名存活者仍有高 HP |
| `13-1v2-focus` | 1 | 157 / 35 / 135 | 无 | 勇鸟猛攻与扫墓集火盔甲鸟，墓扬犬保留 8 PP 守住 |
| `13-1v2-protect` | 1 | 157 / 68 / 135 | 墓扬犬 | 双方勇鸟猛攻产生反伤，墓扬犬保留 12 PP 扫墓 |
| `13-1v1-aggron-protect` | 2 | 118 / 0 / 135 | 波士可多拉 | 从 focus 继续，盔甲鸟使用勇鸟猛攻后被扫墓击倒 |
| `13-1v1-trade` | 2 | 80 / 0 / 135 | 无 | 从 protect 继续，墓扬犬承受勇鸟猛攻和修长之角 |
| `13-1v1-low-pp` | 16 | 80 / 0 / 135 | 波士可多拉 | 从 trade 继续交替守住七轮，保留同一 HP 对照 |

在后两个 1v1 中，墓扬犬的幽灵属性免疫百万吨重踢和踢倒，波士可多拉的有效攻击为修长之角。每轮先由墓扬犬守住挡下修长之角，再由波士可多拉守住挡下扫墓。墓扬犬的扫墓 / 守住从 11 / 7 降至 4 / 0，波士可多拉的修长之角 / 守住从 10 / 8 降至 3 / 1。在场回合与守住历史也随之变化。该路线只用于构造可达的资源对照，未假设双方按最优策略走到这里。

## 额外的先制残局

`--priority` 单独导出 `13-1v2-priority`，与 `--cell`、`--adjacent`、`--duo`、`--threshold`、`--trio` 互斥。默认索引仍为上面的六局。可给两条导出与复核命令都加上 `--prepared DIR`，核对已有的 `dev/13-bulk` 原局。计时只传入新索引，沿用下节的原生 bounded 口径。

```bash
work=$(mktemp -d)
node scripts/vgc-sided-bench/subgames.mjs --priority --out "$work/priority"
node scripts/vgc-sided-bench/subgames.mjs --priority --out "$work/priority" --check

# 单独计时，0 次预热，每次最多 100000 个节点
node scripts/vgc-sided-bench/subgames.mjs --index "$work/priority/index.json" \
  --ms 1000 --workers 1 --runs 3 --tolerance .20 > "$work/priority.jsonl"
```

每回合按下表的四个 HP 精确筛选原生后继。独立复核使用 `source.battleSeed = [57841,6840,15655,64809]`，从同一满 PP 根局连续执行三次 `makeChoices`。全程不重置随机数或改写后继。各步通过模拟器核对后才记录 `simulatorReplay: true`。第一步的原生状态与默认 `13-1v2-focus` 逐字节相同。

| 回合 | 原生行、列（从 0 计） | P1 命令 | P2 命令 | 回合末 HP（大比鸟 / 墓扬犬 / 盔甲鸟 / 波士可多拉） | 条件概率 |
| ---: | --- | --- | --- | --- | ---: |
| 1 | 40, 37 | `move 3 +1, move 1 +1` | `move 2 +1, move 4 +1` | 0 / 157 / 35 / 135 | 0.0979838901 |
| 2 | 1, 48 | `pass, move 1 +2` | `move 2 +2, move 4 +2` | 0 / 87 / 22 / 87 | 0.0077355703 |
| 3 | 1, 18 | `pass, move 1 +2` | `move 1 +2, move 4 +2` | 0 / 37 / 22 / 36 | 0.0154711405 |

模拟器这次重放中，首回合双方勇鸟猛攻分别打出 30、100 点伤害，反伤 10、33。墓扬犬扫墓打盔甲鸟 34，随后波士可多拉用修长之角击倒大比鸟。第二回合盔甲鸟勇鸟猛攻打出 40，反伤 13，第三回合燕返打出 20。后两回合墓扬犬扫墓分别打出 48、51，波士可多拉修长之角各打出 30。表中概率来自给定前态与行动对下的原生后继，已合并落到相同状态的伤害档。沿这三步的条件概率乘积约为 `0.0000117265`，不含选招概率。

| 成员 | 原生招式顺序 | 满 PP | 第三回合末 PP | 上一招 |
| --- | --- | --- | --- | --- |
| 大比鸟 | 电光一闪 / 守住 / 勇鸟猛攻 / 燕返 | 20 / 8 / 16 / 20 | 20 / 8 / 15 / 20 | 勇鸟猛攻 |
| 墓扬犬 | 扫墓 / 舍身冲撞 / 影子偷袭 / 守住 | 12 / 16 / 20 / 8 | 9 / 16 / 20 / 8 | 扫墓 |
| 盔甲鸟 | 燕返 / 勇鸟猛攻 / 守住 / 十字剪 | 20 / 16 / 8 / 16 | 19 / 14 / 8 / 16 | 燕返 |
| 波士可多拉 | 守住 / 百万吨重踢 / 踢倒 / 修长之角 | 8 / 8 / 20 / 12 | 8 / 8 / 20 / 9 | 修长之角 |

按表中顺序，原生 `activeTurns` 为 `[0,3,3,3]`，`timesAttacked` 为 `[2,4,2,2]`，`protectStreak` 全为 0。场地上一招为 `smartstrike`。检查点仍有 10 × 100 个原生行动对。面对第 48 列双攻，墓扬犬的第 0、1 行扫墓都来不及出手。第 6 行 `pass, move 3 +1` 用影子偷袭先击倒盔甲鸟，随后有 23/24 的概率扛住修长之角进入单挑。这个概率只描述该行动对下一回合的存活情况，完整子局的效用区间由求解器独立计算。

### 先制残局的双侧证明

以下命令从满 PP 原局的二进制输入重演表中的三个行动对，按 HP 唯一选出真实后继，核对双方资源，再用原生转移遍历两套条件策略允许的全部对手回应。输入准备方法见[手写策略验证](#手写策略验证)。专用策略只存在于 [Rust 检查点测试](../native/vgc-core/src/solver/sided/direct/checkpoint_tests.rs)。本轮证明与复测见[完整搜索实验](optimization-records/13-bulk-grid-2026-12-20.md#先制残局)。

```bash
VGC_SUBGAMES_ROOT="$work/inputs/dev/13-bulk" cargo test --offline \
  --manifest-path native/vgc-core/Cargo.toml --profile release-iter --lib \
  priority_and_heavy_attack_mix -- --ignored --nocapture
```

## 低 HP 的 2v1 检查点

`--duo` 单独导出 `13-2v1-duo`。它和 `--priority`、`--cell`、`--adjacent`、`--threshold`、`--trio` 互斥。默认索引保持六局。沿[四存活检查点的第一条路径](optimization-records/13-bulk-focus-2026-12-20.md#为什么继续算四存活分支)继续，影子偷袭与勇鸟猛攻合计击倒盔甲鸟。波士可多拉用修长之角将墓扬犬打到 52 HP。其普通伤害为 29–35，连续两击命中即可击倒，墓扬犬仍有 7 PP 守住。这个 100 × 10 局面用于检查混合守住与攻击的收益。[专用双侧证明](optimization-records/13-2v1-duo-2026-12-20.md)得到宽度 0.046613。

固定模拟器种子 `[1,2,3,149]`，在同一场对战中连续执行三回合。原生行列均从 0 计。HP 按大比鸟、墓扬犬、盔甲鸟、波士可多拉的原始槽序记录。各步在真实后继中选取指定 HP，概率以给定前序状态和本步行动为条件。

| 回合 | 行、列 | 回合末 HP | 条件概率 |
| ---: | --- | --- | ---: |
| 1 | 39, 67 | 154 / 157 / 132 / 135 | 1 |
| 2 | 40, 48 | 144 / 85 / 55 / 135 | 0.0136939291 |
| 3 | 46, 48 | 135 / 52 / 0 / 135 | 0.1435004340 |

第三回合末各槽剩余 PP 为 `20/7/14/20`、`11/16/19/7`、`20/15/7/16`、`8/8/20/9`。连续守住计数均为零。测试核对第二回合与原检查点的完整状态哈希，并核对第三回合的资源和历史。

```bash
work=$(mktemp -d)
node scripts/vgc-sided-bench/subgames.mjs --duo --out "$work/duo"
node scripts/vgc-sided-bench/subgames.mjs --duo --out "$work/duo" --check
node scripts/vgc-sided-bench/subgames.mjs --index "$work/duo/index.json" \
  --ms 1000 --workers 1 --max-nodes 100000 --tolerance 0.20 --warmup 0 --runs 3
```

## 波士可多拉单守的三个 2v1

这三局来自[追踪首轮偏离的原生路径](optimization-records/13-bulk-targets-2026-12-20.md)。从同一满 PP 根局重放到第一次减员，盔甲鸟倒下，波士可多拉对大比鸟和墓扬犬。下列行动均为原生零基 (P1,P2)。种子前三项固定为 1、2、3。三局均有 100 × 10 个合法联合行动，所有连守次数为 0。

| 输入 ID | 种子末项 | 行动路径 | 结算后 HP |
| --- | ---: | --- | --- |
| `13-2v1-aggron-12` | 35984 | (49,68) → (40,48) → (59,60) → (49,68) → (40,48) | 134 / 12 / 0 / 135 |
| `13-2v1-aggron-47` | 1367 | (49,68) → (40,48) → (59,68) → (46,18) | 132 / 47 / 0 / 123 |
| `13-2v1-aggron-51` | 734 | (49,68) → (40,48) → (59,60) → (49,68) → (46,48) | 135 / 51 / 0 / 135 |

12 与 51 在第二回合后都是 [144,84,55,135]，第四回合两只连续守住同时成功，条件概率 1/9。47 在第二回合后是 [144,80,52,135]。编号只取墓扬犬的 HP，大比鸟、波士可多拉的血量和剩余资源也有差异。各招 PP 按 `manifest.json` 的槽位顺序列出。

| 墓扬犬 HP | 大比鸟 | 墓扬犬 | 盔甲鸟 | 波士可多拉 |
| ---: | --- | --- | --- | --- |
| 12 | 20/8/11/20 | 10/16/20/5 | 20/14/5/16 | 7/8/20/8 |
| 47 | 20/8/12/20 | 11/16/19/6 | 20/15/6/16 | 8/8/20/8 |
| 51 | 20/8/11/20 | 11/16/19/5 | 20/15/5/16 | 7/8/20/8 |

```bash
work=$(mktemp -d)
node scripts/vgc-sided-bench/subgames.mjs --aggron --out "$work/bench"
node scripts/vgc-sided-bench/subgames.mjs --aggron --out "$work/bench" --check
node scripts/vgc-sided-bench/subgames.mjs --index "$work/bench/index.json" \
  --ms 5000 --workers 1 --max-nodes 100000 --tolerance 0.20 --warmup 0 --runs 1
tar xf docs/optimization-records/data/13-bulk-aggron-2026-12-20.tar.gz -C "$work"
bash "$work/aggron/replay" "$PWD"
```

[三局原始记录与核验脚本](optimization-records/data/13-bulk-aggron-2026-12-20.tar.gz)逐字节对照上述三局与 targets 的 `pha12/47/51.bin` 和原局上下文。复价使用 Node 24.20.0、原生动作和 Q32 整数，覆盖全部合法偏离。递归保证沿用 Rust 构造。此次选取 targets 中全部三个同阵容 2v1，对应[第四轮 60+5](optimization-records/13-bulk-roster06-2026-12-20.md)冻结后的定向开发查询，独立于该轮 21 个后继。

在 i5-13600K、WSL2、提交 `600f027` 加工作区改动上独占测量。三种条件各局预热 0 次、运行 1 次。R06 复用同一份离线编译 50.240 秒的网格和 43 个战术文件，重启服务与校验器另耗 3.879 秒。常驻 `probe-merged` 与新进程 `native-bounded` 各用 20 线程，两侧各 10。前者计在线请求至独立根核验完成，后者再计进程启动和退出。另跑仓库通用 `native` bounded，单 worker，效用容差 0.20，搜索预算 5 秒。表中统一按胜加半平计分，通用结果以 (1 + 效用) / 2 换算。时间单位 ms。

| HP | 后端 | 区间 | 宽度 | 准备 | 搜索 | 内部合计 | 含独立复价墙钟 |
| ---: | --- | --- | ---: | ---: | ---: | ---: | ---: |
| 12 | R06 常驻 | [0, 0.000228] | 0.000228 | 0.088 | 407.185 | 407.358 | 410.824 |
| 12 | R06 冷 | [0, 0.099844] | 0.099844 | 0.026 | 885.942 | 886.047 | 949.527 |
| 12 | 通用 | [0, 0.099990] | 0.099990 | 0.103 | 2588.426 | 2591.172 | 未测 |
| 47 | R06 常驻 | [0.082984, 0.284918] | 0.201934 | 0.112 | 4235.786 | 4235.997 | 4237.469 |
| 47 | R06 冷 | [0, 0.974564] | 0.974564 | 0.046 | 2324.668 | 2324.817 | 2422.445 |
| 47 | 通用 | [0, 0.979197] | 0.979197 | 1.232 | 5000.051 | 5001.930 | 未测 |
| 51 | R06 常驻 | [0.001498, 0.150875] | 0.149377 | 0.109 | 4922.969 | 4923.169 | 4924.674 |
| 51 | R06 冷 | [0, 0.994098] | 0.994098 | 0.031 | 2452.300 | 2452.413 | 2549.338 |
| 51 | 通用 | [0, 0.994705] | 0.994705 | 2.300 | 5000.012 | 5004.239 | 未测 |

仅 12 在三个条件下均达到宽度 0.10。47、51 的通用求解均用尽搜索时间。六份 R06 收据全通过，常驻策略都把 47 和 51 的首招放在 40（勇鸟猛攻与扫墓）。对方用守住或修长之角打墓扬犬。行动对 (40,0) 的加权未证量为 0.172108、0.137502，(40,8) 为 0.029518、0.010650，其余为最差回应与混合平均的差。优先研究一次守住后的续招。重新定价后双方可能改用其他行动，单格贡献不能直接当成可兑现的根收益。

### 两个难例的离线回传

[守住剩余次数实验](optimization-records/13-bulk-reserve-2026-12-20.md#在三个原生-2-对-1-局上核对-r06-的薄弱格)保留上述三个输入和 R06 的上界。重新计算 P1 续招后，12 维持原宽，47 和 51 分别收至 **0.065048、0.086127**。更简单的方案让大比鸟使用勇鸟猛攻，墓扬犬以 35/64 选择扫墓，以 29/64 选择守住。把两个行动对 (40,0) 和 (49,8) 的特定公开后继转到同一张 18 回合表，保守处理其余分支，也能给出 0.098030、0.099340。双方在当回合抽招前决策，结算后才能依据公开信息换表。这组收益包含后续离线工作，不能计入上表 5 秒结果。

## 双方都可能两击击倒的 1v1

`--threshold` 单独导出 `13-1v1-threshold`，与 `--cell`、`--priority`、`--adjacent`、`--duo`、`--trio` 互斥。默认六局保持原样。固定对战种子 `[1,2,3,88]`，从满 PP 的 `dev/13-bulk` 连续重放。下表用零基行动索引和原槽位 HP。概率以当前状态和当回合选招为条件。

| 回合 | 行、列 | P1 命令 | P2 命令 | 大比鸟 / 墓扬犬 / 盔甲鸟 / 波士可多拉 | 条件概率 |
| ---: | --- | --- | --- | --- | ---: |
| 1 | 41, 37 | `move 3 +1, move 1 +2` | `move 2 +1, move 4 +1` | 0 / 157 / 66 / 107 | 0.0408266209 |
| 2 | 0, 48 | `pass, move 1 +1` | `move 2 +2, move 4 +2` | 0 / 62 / 0 / 107 | 0.0042114258 |

首回合墓扬犬在大比鸟倒下前用扫墓打掉波士可多拉 28 HP。次回合盔甲鸟的勇鸟猛攻击中要害，墓扬犬损失 65 HP。墓扬犬用威力提升的扫墓击倒盔甲鸟，随后修长之角再打掉 30 HP。两步联合条件概率约 0.0001719383。四槽剩余 PP 按招式顺序为 `20/8/15/20`、`10/16/20/8`、`20/14/8/16`、`8/8/20/10`，连续守住计数均为零。

抵达墓扬犬 58–64 HP、波士可多拉 101–107 HP 且另外两只倒下至少需要两回合。首回合每只至多一次单体攻击，单靠反伤无法让任一槽达到目标损失，所以四槽必须各受一击。大比鸟和盔甲鸟对波士可多拉单击至多 20，只有墓扬犬能单击打掉至少 28，且只能用无反伤招式。此时墓扬犬单次受击至多损失 67，达不到所需的 93。

```bash
work=$(mktemp -d)
node scripts/vgc-sided-bench/subgames.mjs --threshold --out "$work/threshold"
node scripts/vgc-sided-bench/subgames.mjs --threshold --out "$work/threshold" --check
node scripts/vgc-sided-bench/subgames.mjs --index "$work/threshold/index.json" \
  --ms 1000 --workers 1 --max-nodes 100000 --tolerance 0.20 --warmup 0 --runs 3
```

这个 10 × 10 子局检验两侧的两击伤害分布。墓扬犬先手，扫墓普通伤害 48–57，修长之角 29–35。任一招单次暴击也不能击倒对方。双方连续对攻时，第二轮可能任一方获胜，也可能双方存活。后者的波士可多拉至多剩 11 HP，影子偷袭至少造成 19 点伤害。

这里重复攻击已足够。墓扬犬持续扫墓，波士可多拉持续修长之角。各自有 10 PP，能覆盖对手最多 8 次守住和两次未被挡下的攻击。若扫墓耗尽且双方仍存活，波士可多拉已用尽守住，墓扬犬可改用影子偷袭。波士可多拉的另两招对幽灵无效，墓扬犬的其他攻击即使暴击也弱于扫墓的最低伤害，先制不改变出手顺序。对付固定连攻时，成功守住只会延后交锋，失败则空耗一次出手机会。因此双方各自的连攻均能对任意回应保住直接对攻的分数。该结论仅针对这里的速度、伤害和 PP，不能据此删去父局行动。

[原生整数复算](../native/vgc-core/src/solver/sided/direct/checkpoint_tests.rs)给出 **P1 精确分数 0.40271238531963327**。每击普通与暴击的 16 档权重分别为 23 和 1，分母 384。两轮扫墓伤害和小于 107 的概率为 106858/147456，修长之角伤害和至少 62 的概率为 121535/147456。仅在这两个独立事件同时发生时 P1 落败，第二次扫墓若击倒波士可多拉则直接获胜。用 1 减去上述乘积得 8756284906/21743271936。对照实际转移时第二击若已结束对战，未投出的随机数也可预先独立抽取。

## 同一血线的 1v2 对照

`--trio` 单独导出 `13-1v2-trio`。它与 `--threshold` 组成一对，两局均为墓扬犬 62 HP、波士可多拉 107 HP。这里盔甲鸟还剩 26 HP，且两局的实际 PP 有别。用种子 `[1,2,3,48025]` 重放[已有的第二条四存活路径](optimization-records/13-bulk-focus-2026-12-20.md#为什么继续算四存活分支)，测试核对第二回合的完整原生状态哈希。第三回合波士可多拉用百万吨重踢击中要害，击倒大比鸟。

| 回合 | 行、列 | 大比鸟 / 墓扬犬 / 盔甲鸟 / 波士可多拉 | 条件概率 |
| ---: | --- | --- | ---: |
| 1 | 49, 68 | 154 / 157 / 132 / 135 | 1 |
| 2 | 40, 18 | 144 / 105 / 69 / 135 | 0.0154957619 |
| 3 | 41, 41 | 0 / 62 / 26 / 107 | 0.0001342981 |

四槽剩余 PP 为 `20/8/13/20`、`10/16/20/7`、`19/15/7/16`、`8/7/20/10`。连续守住计数均为零。在这局的 10 × 100 个行动对中，面对第 48 列的勇鸟猛攻与修长之角，墓扬犬用扫墓打任一目标都会当回合落败。影子偷袭打盔甲鸟则有 269/384 的概率抢先击倒它并存活。若盔甲鸟改用守住，影子偷袭被挡，扫墓打波士可多拉能造成伤害。这是选招差异，单回合存活概率不能当作最终胜率。

```bash
work=$(mktemp -d)
node scripts/vgc-sided-bench/subgames.mjs --trio --out "$work/trio"
node scripts/vgc-sided-bench/subgames.mjs --trio --out "$work/trio" --check
node scripts/vgc-sided-bench/subgames.mjs --index "$work/trio/index.json" \
  --ms 1000 --workers 1 --max-nodes 100000 --tolerance 0.20 --warmup 0 --runs 3
```

在这个 1v2 上，[双侧策略与有理数证明](optimization-records/13-1v2-trio-2026-12-20.md)给出分数区间 **[0.0197435974351909, 0.0197436183817221]**。P1 首轮约 21.37% 影子偷袭打盔甲鸟，其余守住。P2 首轮约 58.23% 双攻，其余盔甲鸟守住、波士可多拉用修长之角。该手工归约只作独立检查点。

## 相差一点 HP 的对照

`--adjacent` 导出 `13-1v2-adjacent-30` 和 `13-1v2-adjacent-31`。和 `--priority`、`--duo`、`--threshold`、`--trio`、`--cell` 同属互斥模式。每个种子都从同一满 PP 状态连续重放，索引中的 `source.battleSeeds` 逐局记录，单局 manifest 与性能输出使用各自的 `source.battleSeed`。沿[先制残局](#额外的先制残局)的行动序列 (40,37) → (1,48) → (1,18)，先后到达 0/157/35/135、0/87/22/87，最后只差墓扬犬一点 HP。四槽剩余 PP 为 20/8/15/20、9/16/20/8、19/14/8/16、8/8/20/9，守住历史均为零。

| 种子 | 最终 HP | 扛住一次修长之角 | 专用双侧区间 | 通用混合策略下界 |
| --- | --- | ---: | --- | ---: |
| 1,2,10,23935 | 0/30/22/36 | 23/384 | [0.056631625222, 0.056631625224] | 0.056631623767 |
| 1,2,3,52926 | 0/31/22/36 | 115/384 | [0.238920662324, 0.238920662331] | 0.238920661620 |

```bash
work=$(mktemp -d)
node scripts/vgc-sided-bench/subgames.mjs --adjacent --out "$work/pair"
node scripts/vgc-sided-bench/subgames.mjs --adjacent --out "$work/pair" --check
node scripts/vgc-sided-bench/subgames.mjs --index "$work/pair/index.json" \
  --ms 1000 --workers 1 --max-nodes 100000 --tolerance 0.02 --warmup 0 --runs 3
```

[原生双侧证明](../native/vgc-core/src/solver/sided/direct/checkpoint_tests.rs)中，令 p 为扛住一次修长之角的概率。墓扬犬影子偷袭打盔甲鸟可先制击倒，扫墓打波士可多拉可在它之前击倒。若对手两只都攻击，后者挡不住更快的勇鸟猛攻。若盔甲鸟守住，扫墓却能打掉另一只，再用先制收尾。首次成功守住后的混合还取决于盔甲鸟是否也刚守住。双方固定各自混合，枚举对手每个合法回应，对混合与全部原生后继一并向下取整，未证明的分支不给保证。分数以 3 × 2⁴⁰ 为分母，30 HP 的下、上界分子分别为 186801391295 和 186801391298，31 HP 为 788088139025 和 788088139046。

[通用混合策略](optimization-techniques/bounded-search.md#一对二的混合击杀策略)从伤害和速度发现这两条线路。只攻击时，选影子偷袭的概率 1/(1+p) 可保 p/(1+p)。若盔甲鸟刚守住，下回合至多 1/3 再次成功，混合可保 p/(1+p/3)。利用两者差异，先混合影子偷袭和己方守住，守住后再按对手历史切换。上表通用值还对盔甲鸟 1–22 HP、波士可多拉 1–36 HP 和墓扬犬相应 HP 下限至初始 HP 的整个盒子成立。使用最坏 PP 消耗的三回合前缀。两点的价值差超过 0.182289，单一宽 0.10 的区间无法覆盖两点，但单侧策略可以共享。

## 四个新增检查点的测量

原生 bounded，600f027 加工作区改动，Node 24.20.0、sim/mods 0.11.2，Rust 1.90.0 release 插件 ABI 2。每局单线程，预算 1000 毫秒，节点上限 100000，无预热，3 次独立调用，按列取中位数，单位为毫秒。分数宽度为效用宽度的一半，命令中容差为 0.20 或 0.02。全部 `exact=false`。这里计时的是原生 bounded 路径，专用证明与新规则另行检查。

| 局面 | 目标分数宽度 | 实际宽度 | 准备 | 搜索 | 总计 | 收敛次数 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [threshold](optimization-records/data/13-threshold-2026-12-20.jsonl) | 0.10 | 0.096943 | 0.070 | 49.086 | 49.706 | 3 |
| threshold | 0.01 | 0.009580 | 1.355 | 110.966 | 112.841 | 3 |
| [trio](optimization-records/data/13-trio-2026-12-20.jsonl) | 0.10 | 0.089749 | 0.154 | 38.409 | 39.505 | 3 |
| trio | 0.01 | 0.021808 | 0.252 | 1000.012 | 1001.643 | 0 |
| [adjacent-30](optimization-records/data/13-adjacent-2026-12-20.jsonl) | 0.10 | 0.059896 | 0.061 | 0.833 | 1.187 | 3 |
| adjacent-30 | 0.01 | 0.009749 | 0.074 | 3.924 | 5.130 | 3 |
| adjacent-31 | 0.10 | 0.088465 | 0.055 | 3.752 | 4.088 | 3 |
| adjacent-31 | 0.01 | 0.007050 | 0.150 | 11.840 | 12.303 | 3 |

## 原生 bounded 测量

以下为功能冒烟命令，保持很小的预算。

```bash
node scripts/vgc-sided-bench/subgames.mjs --index "$setdir/index.json" \
  --ids 13-1v2-protect,13-1v1-low-pp --ms 2 --max-nodes 16
```

正式测量时单独运行。省略 `--ids` 会依次求解所给索引中的全部局面。下例对默认六局使用 1 秒搜索预算和 0.20 效用宽度容差，对应 0.10 的期望分数宽度。

```bash
node scripts/vgc-sided-bench/subgames.mjs --index "$setdir/index.json" \
  --ms 1000 --workers 1 --max-nodes 100000 --tolerance 0.20 \
  --warmup 0 --runs 3 > "$work/bounded.jsonl"
```

每次调用 [solveBoundedNative](../src/native/index.ts) 独立建图，不跨样本复用答案。默认每局预热 0 次、测量 1 次、1 个线程、1000 ms、100000 个节点、效用容差 0.02。`--ms` 必须为正整数，原生 ABI 中 0 表示无限时间。预热结果丢弃。每个测量样本输出一行 JSON，含 Node、原生版本与插件哈希、输入标识、PP、配置、`stats` 和以下字段。

- `timing.prepareMs`、`timing.searchMs` 取自原生求解器的准备与搜索计时。`timing.totalMs` 是整个调用的墙钟时间，含选项编码、跨语言调用和结果解码，不含启动、文件读取、哈希校验、路线重放和写报告。
- `lowerBound`、`upperBound` 为 P1 效用区间，范围为 `[-1,1]`。`width` 为端点差。`converged` 仅在宽度不超过容差时成立。`exact` 和 `stopReason` 沿用原生结果。预算耗尽时保留实际区间，包括全宽区间。
- 按[项目口径](benchmarking.md)，胜 / 负 / 平效用为 +1 / −1 / 0，期望分数为 `(V+1)/2`，平局计半分。与百分点评估比较时，分数宽度为 `50 × width` 个百分点。子局收敛不能替代 2v2 根局验收。

## 手写策略验证

这是[难局启发式求解](architecture.md#难局的启发式求解)的独立入口。策略、槽位和分档可以专用于这两个检查点。程序会重新生成双方安全分数，既不读取已有解，也不会把这些数字写入原局求解器。下列命令从固定抽样计划开始，假定已构建 TS 与 native。

```bash
work=$(mktemp -d)
node scripts/vgc-sided-bench/generate.mjs --split dev \
  --plan docs/optimization-records/data/2v2-direct-2026-12-17-plan.json \
  --out "$work/inputs"
export VGC_SUBGAMES_ROOT="$work/inputs/dev/13-bulk"
export VGC_SUBGAMES_DIR="$work/subgames/dev"
export VGC_SUBGAMES_REPORTS="$work/reports"
mkdir "$VGC_SUBGAMES_REPORTS"
node scripts/vgc-sided-bench/subgames.mjs --prepared "$VGC_SUBGAMES_ROOT" --out "$work/subgames"
node scripts/vgc-sided-bench/subgames.mjs --prepared "$VGC_SUBGAMES_ROOT" --out "$work/subgames" --check

# 检查实际资源边界、守住历史和 32 个四存活分支
cargo test --offline --manifest-path native/vgc-core/Cargo.toml \
  --profile release-iter --lib direct::tests::checkpoint_tests -- --ignored

# 独立对照测试，另跑一次以免干扰计时
VGC_SUBGAMES_AUDIT=1 cargo test --offline --manifest-path native/vgc-core/Cargo.toml \
  --profile release-iter --lib direct::tests::manual_trio::certify_subgames \
  -- --ignored --nocapture

# 每次为两个检查点各重新求解一次
cargo test --offline --manifest-path native/vgc-core/Cargo.toml \
  --profile release-iter --lib direct::tests::manual_trio::certify_subgames \
  -- --ignored --nocapture
for id in 13-1v2-focus 13-1v2-protect
do
  node scripts/vgc-sided-verify.mjs "$VGC_SUBGAMES_DIR/$id" "$VGC_SUBGAMES_REPORTS/$id.json"
done

# 独立求解两个首回合行动对的所有后继，额外设置 VGC_SUBGAMES_AUDIT=1 可运行原生对照
VGC_SUBGAMES_PARENT=1 cargo test --offline --manifest-path native/vgc-core/Cargo.toml \
  --profile release-iter --lib direct::tests::manual_trio::certify_subgames \
  -- --ignored --nocapture

# 另测六个检查点的重复攻击保证和原局续搜
VGC_SUBGAMES_SIDE_MS=500 cargo test --offline --manifest-path native/vgc-core/Cargo.toml \
  --profile release-iter --lib direct::tests::subgames::benchmark_subgames \
  -- --ignored --nocapture
```

[手写程序](../native/vgc-core/src/solver/sided/direct/manual_trio.rs)仅在显式运行这项 Rust 测试时启用。两条线程从同一个子局各证明一侧。准备阶段解码、验证满 PP 根状态、重放原生第一回合并核对检查点完整字节、检查规则前提和枚举合法行动。搜索计时包括两侧编译重复攻击表、递归证明和 Rust 双侧验算。计时截至验算完成，不含启动、文件读写、可选的额外审计和 Node 复价。程序运行至完成，独立报告实测时间。宽度超过 0.10 会使测试失败。

`VGC_SUBGAMES_REPORTS` 可省略。设置后每局写出一份含输入字节、完整行动编码、双方候选行、应对分数矩阵和整数混合权重的报告。Node 独立复价到每个合法回应。重建递归证据需要重跑 Rust。开启 `VGC_SUBGAMES_AUDIT=1` 后，[原生对照](../native/vgc-core/src/solver/sided/direct/manual_trio_audit.rs)还会用 `step_battle` 复算所有选中行对全部回应的期望，以及若干反伤、先制、全员守住和连续守住的内部状态。

[六局对照入口](../native/vgc-core/src/solver/sided/direct/subgames.rs)分别报告两种口径。`attack_race` 从检查点的实际剩余 PP 开始，`direct` 沿用父局的绝对回合数、最多 16 回合的视界和保守 PP 下界。后者走到第 16 回合会返回全宽。两侧依次搜索，每侧单独计预算。两个入口均不允许给任何成员回满 PP。

### 专用证明的适用范围

下文用 H、S、A 分别指墓扬犬、盔甲鸟、波士可多拉。两个检查点均由满 PP 根上原生行动对 `(40,37)` 或 `(49,37)` 产生。根输入的哈希、规则、存活槽、伤害、行动先后、PP 和攻击等级在生成或验算时检查。P1 是 H。子局根有 10 × 100 个行动对。

1. **子局根**。P1 可选择扫墓打 S 或 A，在 `focus` 还可选守住或影子偷袭打 S。P2 可选择 S 勇鸟猛攻、燕返或守住，A 用修长之角打 H，在 `focus` 也可守住。每个候选都对完整的对手原生行动表，逐伤害点调用直接转移，包括友伤和空目标。两个方向各自给出下界，再由 `verify_pair` 检查矩阵方向、交叉冲突和整数混合复价。
2. **续局**。三只均在场时先决定守住，守住优先度下顺序为 S、H、A。全员都尝试守住时 A 必败。影子偷袭先于普通攻击，普通攻击按 S、H、A 的顺序执行。勇鸟击倒最后的 H 时先判胜，否则按实际伤害的 33/100 四舍五入扣反伤。S 先倒会把指向 S 的扫墓重定向到 A。每个普通伤害档、暴击档的质量为 23/384、1/384。整数运算以 2⁻²⁸ 为单位向证明方不利方向取整。矩阵求解只提出策略，最终按可行整数权重检查每列。
3. **守住与资源**。H 在证明 P1 时只在从检查点算起的前三回合内且上次未成功守住时尝试守住，还可用影子偷袭打 S。证明 P2 时只允许 S 连续成功两次。A 在 `protect` 固定用修长之角，在 `focus` 的 S 正在攻击且 A 上一回合未成功守住时也可守住。对手在一次或更多次成功后，每个守住命令都分别检查必败和 1/3 成功两种列。真实概率 p 可混合这两列，权重分别为 1−3p 和 3p。联合命令取独立乘积。必败仍占守住命令，因而保留全员守住的规则。混合与证明方当下的随机选招无关。
4. **视界**。P1、P2 从检查点算起分别最多展开 6、8 个三存活回合。选用的直接攻击初始均至少有 8 PP，守住逐次检查入口 PP 大于经过的回合数。转入单挑时，每个己方招式按最坏情况扣去已过回合数，对手守住上限取入口 PP。每名存活者在检查点至少有 24 点普通攻击 PP，8 回合后仍足以再覆盖最多 16 回合，排除挣扎。未终结且未获额外保证的分支给证明方 0。
5. **直接击杀**。H 不超过 29 HP 且 A 超过 85 HP，或 H 不超过 38 HP 且 S 超过 45 HP 时，P2 可持续双攻。前者确保 A 能活到修长之角，后者确保 S 不会被先制击倒且勇鸟先于扫墓。当前三存活分支耗时至多两轮时，攻击储备足以覆盖 H 全部八次守住并再攻一次。否则至少能攻四次，全部被挡的概率至多 1/729。这条保证只给 P2 使用。
6. **单挑和重复攻击**。[重复攻击表](../native/vgc-core/src/solver/sided/direct/race.rs)把成功守住造成的等待单独计时。每个不被挡的回合，按受到第几次攻击分配独立伤害乱数，对手可以取最强伤害档，平速算对手先手。证明方选必中招式，按反伤上限扣血。双人攻击单人时另对所有逐回合目标序列的失败事件取并集上界，允许对方依据已见随机结果更换目标。等待时间分布由独立守住乱数给出，实际选择提前进攻只会减少该段等待。对同一个攻击计划，设第 k 个开放回合的证明为 gₖ，取 Gₖ 为截至 k 的最大保证，G₀ 为零。已有的胜利不会因多打一轮而丢失。将每一项非负增量 Gₖ − Gₖ₋₁ 乘以至少有 k 个开放回合的概率下界后求和。这样只对非负项向下取整，也避免更多目标序列令并集上界变松时丢失先前保证。整个论证需要固定速度与伤害机制、无回复、无强化。

### 续局回应覆盖

只在以上阵容和行动限制中做以下比较。用同一顺序和同一伤害档建立两个局面的对应关系。对双人侧更有利的局面有更多或相同的友方存活者、共同成员的 HP 更高或相同、H 的 HP 更低或相同。两人均无队友倒下增益。H 在比较博弈的攻击不支付反伤，且始终独自在场。共同成员的勇鸟若未击倒 H，则在两个局面支付相同反伤。任意一边提前终局时直接比较输赢。

- 证明 H 时，S 十字剪可换成同顺序、无自损且每档更强的燕返，A 对 H 免疫的攻击可换成修长之角。对自己队友的攻击也可换成这两个无自损攻击。换招避免友伤，行动类别保持攻击。若实际局面少一个敌人，指向空槽的攻击改打存活者。更难局面中额外存活的成员可攻击，若唯一实际对手选择守住，也可让额外成员选择守住以保留最后行动者判定。只剩 S 时 H 可能在双守中被迫失败，此时 H 下回合仍可执行较难局面所要求的攻击。只剩 A 时两局的最后守住者均为 A。对手保护成功率取前述两端点，能覆盖真实连续次数。
- 证明双人侧时，H 舍身冲撞打 S、A 分别由更强且免反伤的扫墓覆盖。打空队友槽也可换成对 A 的扫墓。影子偷袭打 A 至多 36，扫墓至少 48。即使抢先击倒 A，也不能阻止 S 对 H 出手。若 S 先击倒 H，则双人侧已赢。若 H 存活，扫墓仍在 A 行动前命中，S 反伤先倒时重定向规则不变。H 选守住时保留失败端点。在三存活续局中，作为证明方的 S、A 至少有一只攻击，因此不会触发全员守住。子局根允许的双守由直接转移完整处理。转入单挑后，重复攻击保证可由多出来的友方成员再加一个无自损攻击来实现。
- 因此合并 S、A 正 HP 时，证明 P1 可取各档上端，证明 P2 取下端。H 在 `protect` 检查点反向取两点 HP 档，在 `focus` 保留整数。所有档都将零 HP 单列，反伤和重定向在本回合按实际结果处理。这里转移的是更难局面的策略保证，无需假定任意截断搜索得到的数值表天然单调。大比鸟在场时可能改变扫墓的威力，这套次序不能直接推广到四存活局面。

### 从子局到首回合行动对

[按分支回传](../native/vgc-core/src/solver/sided/direct/manual_trio_parent.rs)仅用于 `(40,37)` 和 `(49,37)`。检查点用来核对规则和资源。每个原生后继都使用自己的 HP、PP 和守住历史。三存活的分支重新枚举双方合法行动，逐一求双方策略并验证。仅当三存活的成员、招式、资源和保护历史符合相同前提时，才在同一行动对内共享续局表。其余双存活分支使用实际剩余 PP 的重复攻击表。

这两格首回合无平速，只有必中的单次攻击和首次守住，最多四次伤害。因此每个分支概率是 1/384⁴ 的整倍数。将原生概率乘以 384⁴，检查偏离整数小于 0.001 个单位、总和恰为 384⁴ 且没有残余概率。按恢复的整数质量分别向下累计 P1、P2 的保证。单格可以对不同随机后继采用各自的混合策略，因为选择下一回合指令时双方已经看见该后继。

`VGC_SUBGAMES_PARENT=1` 切换至整格求解，运行时不写单点报告。这个入口的准备时间包含原生分支枚举和三存活合法行动提取，搜索时间包含两侧证明、逐分支验算和最后加权。开启额外原生对照时会计入对照用时，性能实验单独关闭该选项。两格验算无法约束其他首回合指令，完整 2v2 仍需在 100 × 100 根矩阵上覆盖所有偏离。
