# 2v2 残局分段搜索与 10 个百分点目标

2026-12-16 · `0ea05c3` 加工作区变更 · Apple M2 Pro，16 GiB · Rust 1.90.0，Node 25.8.1

[上一轮的 8 个固定输入](2v2-budget-2026-12-16.md)中，按 **P1 胜加半平的区间宽度严格小于 10 个百分点** 验收。原生效用为 −1 到 1，故宽度为 `50 × (U − L)`。用略低于 0.2 的效用容差触发停止。按未舍入端点判断。表中达标仅代表有界解。

## T9 的独立区间证据

**固定投影 `2700388082_r2` 的 P1 分数为 51.584656% 至 61.457223%，宽 9.872567 个百分点。** 下界已经高于 50%。这个结果来自额外的单侧策略验证。通用分段接口的实验单独列在下方。相邻的 T8 和补入连续守住历史的局面均不继承这个区间。

### 首回合怎样打

[根证据](data/2700388082-r2-10pp.json)用原生合法行动的零基序号。P1 在以下 4 个联合行动间随机选择，每列都用相同权重。每格包含之后按实际后继局面继续选招的保证。

| 行 | 幽尾玄鱼 | 具甲武者 | 权重 |
| ---: | --- | --- | ---: |
| 17 | 冰冻光束打铝钢桥龙 | 突袭烈咬陆鲨 | 2.12% |
| 18 | 冰冻光束打铝钢桥龙 | 突袭铝钢桥龙 | 34.44% |
| 44 | 守住 | 吸血打铝钢桥龙 | 13.90% |
| 47 | 守住 | 突袭烈咬陆鲨 | 49.54% |

这里铝钢桥龙剩 25 HP，防御已升 3 级。即使突袭不能直接击倒它，先削血也会改变幽尾玄鱼倒下后具甲武者的选择。把幽尾玄鱼守住配吸血纳入提议范围，并在烈咬陆鲨刚用过守住的后继中考虑吸血打它，为下界找到了更强的混合。上述混合面对全部 100 列时，取整后的最小保证出现在列 93。

| 列 | 烈咬陆鲨 | 铝钢桥龙 | 权重 |
| ---: | --- | --- | ---: |
| 73 | 喷射火焰打具甲武者 | 龙之波动打幽尾玄鱼 | 12.40% |
| 93 | 守住 | 龙之波动打幽尾玄鱼 | 30.33% |
| 99 | 守住 | 守住 | 57.27% |

对手用这 3 列的混合限制 P1，取整后 80 行中的最高分出现在行 7。打队友也是合法行动。行 27 的幽尾玄鱼用冰冻光束打具甲武者，之前把冰冻之后的整段都留作未知，足以影响上界。把这部分也按最坏回应计算后才过线。上述两组权重分别给出单侧保证，不能当作精确均衡频率。

### 证据怎样得到

沿用同一原生引擎和剩余 PP。下界方向只在 P1 一侧提议行动，上界方向只在 P2 一侧提议行动。每个子局都要覆盖另一方的全部合法回应，已证明等价的列可以共用结果。没有计算的分支、剩余概率、提前截断或深度耗尽后未决的部分，给保证方记 0 分。由终局向上归纳，再按[引理 L5](../game-theory-lemmas.md)逐格取交集。矩阵算法只提出权重，保证值用全部纯回应复算。原生概率仍是浮点数，累加朝保守方向舍入并留数值余量。

相同战斗状态的转移模板与 PP 计数分开。保留守住次数、状态、能力等级、蓄力、实际扣除的 PP 等信息。固定队表无 PP 恢复或依赖剩余 PP 改变威力的招式，每只每回合最多消耗一点，十回合内不会全招式耗尽。因此只需在价值缓存键上把 PP 截到剩余深度。下界实验还允许对方攻击招式持续可用，这只能增加其回应，守住仍按实际 PP 扣除。某只 HP 需要归桶时，先在整个经过区间逐点检查原生分析器的 `Unconditional` 条件，只往对手有利的方向移动。

- 下界提议了 8 行，复核时关闭原生等价行动折叠。检查每种访问到的局面和可用招式集合，重新生成原生合法行动。两次的 800 个根格子全部相同。原生回合调用从 1,511,976 增至 4,526,629。最终只需要 4 行。
- 上界运行三个独立的候选搜索，分别保留更多能力下降分支、处理友方误伤后的 HP、展开冰冻后的回应。每次根上检查 80 行对 4 列，逐状态重取合法行动检查模板适用性。额外用全新原生会话聚焦列 93，仅使用行 41、44、48 在该列的上界，三格均与之前的 1536 MiB 搜索逐值相同。不需要之前的其他内存图或持久化库。
- 各实验单线程、无预热、各一次。根深度上限 10，部分下界子局截至 6 或 8 回合。下界复核递归耗时 156.55 秒。三次上界递归分别用时 63.16、35.82、24.86 秒。独立原型只计递归，未计输入准备和编译，未测端到端总耗时。原生列复核 prepare 1.02 ms、search 19859 ms、total 20196 ms，在 1536 MiB 上限停止。这些耗时只描述生成证据的代价。
- 最终权重取万分位。每格下界向下、上界向上取到万分位，再用整数加权。下列复算仅依赖 400 个下界、240 个上界和权重。它验证根矩阵证据，格子本身依赖原生规则、模板假设和上述分支检查。未对每个后继独立重放模拟器。策略提议使用这支队伍的招式槽，未接入通用求解接口。

[复现包](data/2700388082-r2-10pp-repro.zip)保留输入、单侧实验源码、日志、原始矩阵和重建脚本。解压后在包内运行 `node check.mjs` 检查整数端点，运行 `sh replay.sh --mix` 从原始格子重新生成区间。完整搜索的构建环境和命令见包内 README。

```sh
node --input-type=module - <<'JS'
import fs from 'node:fs'
import assert from 'node:assert/strict'
const r = JSON.parse(fs.readFileSync('docs/optimization-records/data/2700388082-r2-10pp.json'))
assert.deepEqual(r.dimensions, [80, 100])
assert.equal(r.scale, 10000)
function check(side, n, m) {
  assert.equal(new Set(side.map(a => a.index)).size, side.length)
  assert.equal(side.reduce((x, a) => x + a.weight, 0), r.scale)
  for (const a of side) {
    assert.ok(Number.isInteger(a.index) && a.index >= 0 && a.index < m)
    assert.equal(a.score.length, n)
    for (const v of [a.weight, ...a.score]) {
      assert.ok(Number.isInteger(v) && v >= 0 && v <= r.scale)
    }
  }
  return Array.from({length: n}, (_, j) =>
    side.reduce((v, a) => v + a.weight * a.score[j], 0))
}
const lo = Math.min(...check(r.lower, 100, 80))
const hi = Math.max(...check(r.upper, 80, 100))
const d = r.scale ** 2
assert.deepEqual([lo, hi, hi - lo, d], [r.lo, r.hi, r.gap, r.denominator])
assert.ok(lo <= hi && (hi - lo) * 10 < d)
console.log(lo / d, hi / d, (hi - lo) * 100 / d)
JS
```

## 同一张图装不下时怎样继续

`2700388082` 的 80 × 100 根矩阵中，对手烈咬陆鲨守住、铝钢桥龙龙之波动打幽尾玄鱼（列 93）会同时限制多组进攻。具甲武者突袭烈咬陆鲨时，幽尾玄鱼打铝钢桥龙（行 17）会先被击倒。如果幽尾玄鱼守住（行 47），T9 的四只都不掉血，但突袭剩 3 次，幽尾玄鱼和烈咬陆鲨都要承担连续守住的代价。换成突袭铝钢桥龙又会改变下一回合的击杀条件。把这几组局面都算进上下界，需要同时覆盖一整列中的不同应对。

[可选的分段求解](../optimization-techniques/bounded-search.md#在单张搜索图达到上限后继续求界)先搜完整根，到节点或内存上限后同步释放图，保留根矩阵。由上下界两组博弈的混合策略和单格宽度选择列、行、行动对，再开新图。实际行动指令必须一致。每格只接受更强的端点，重新求解并向外舍入复算全部对手回应。未解的质量保留其最坏可能值。排序不对宝可梦、招式或具体局面做假设。外部使用者可继续用原生单会话，或用 `maxPasses: 1` 只跑首段。

## 同一图预算下的变化

每张图 192 MiB，每例最多 10 秒。首段取同次运行的第一份根区间。它通常提前耗尽单图预算。后几段花费了额外时间，比较衡量的是继续搜索的收益。首段已达标两局，分段后达标三局。新增的是 `2702195166_r2`。另外五局均变窄，仍未达标。

| 固定局面 | 首段宽度 | 末段宽度 | 段数 | prepare ms | search ms | total ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 2700388082_r2 · T9 | 73.80 | 55.62 | 22 | 3.47 | 9587 | 10014 |
| 2700388082_r3 · T8 | 76.59 | 54.76 | 16 | 2.35 | 9670 | 10018 |
| 2699726408_r2 | 97.07 | 84.97 | 22 | 4.03 | 9546 | 10028 |
| 2704411887_r3 | 100.00 | 41.04 | 24 | 4.83 | 8420 | 8900 |
| 2704565612_r3 | 32.90 | 18.37 | 31 | 3.37 | 9654 | 10022 |
| 2702195166_r2 | 20.64 | **9.53** | 22 | 4.43 | 9373 | 9868 |
| 2700284144_r2 | 7.72 | **7.72** | 1 | 0.13 | 3 | 4 |
| 2698512543_r2 | 9.96 | **9.96** | 1 | 0.07 | 41 | 43 |

另起两次 30 秒实验，从同次记录里取不晚于各墙钟时点的最新完整分段。两局分别在 25.89 秒和 27.13 秒停止。当前两对策略有正分的焦点均已尝试，停滞时仍有未解决的分支。并列或接近最优但未获权重的回应可能被漏选。

| 局面 | 1 s | 3 s | 10 s | 30 s | 段数 | prepare ms | search ms | total ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| T9 | 73.80 | 72.15 | 55.62 | 47.24 | 61 | 7.01 | 24864 | 25886 |
| T8 | 76.59 | 68.42 | 56.44 | 48.43 | 60 | 5.38 | 26181 | 27128 |

## 加大单图预算

同一输入改用 1536 MiB、90 秒，首次完整根分别用时 15.95 秒和 13.18 秒。分段接口只记录每次结束时的值，10 秒之前没有可供比较的完整分段。

| 局面 | 首段宽度 | 末段宽度 | 段数 | prepare ms | search ms | total ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| T9 | 52.12 | 37.05 | 7 | 5.41 | 88498 | 90087 |
| T8 | 61.66 | 44.66 | 6 | 5.93 | 88537 | 90145 |

两次都到时间上限。192 MiB 的两局 30 秒任务共用一个 Node 进程，采样峰值 RSS 为 618 MiB。1536 MiB 的两局 90 秒任务另用一个进程，采样峰值 RSS 为 1995 MiB。每约 0.34 秒采样，不保证捕获瞬时峰值。单图记账含分配粒度带来的小量超出，192 MiB 各次最高 192.046 MiB 以内。RSS 还包括 JS、原生临时分配和分配器保留内存。

## 计入此前同输入的内存矩阵

把本轮三次最终矩阵与[上一轮多预算重算](2v2-budget-2026-12-16.md#让多次内存预算一起发挥作用)的矩阵按原生行动顺序对齐，逐格取交集，复核所有 100 列和 80 行。下表含此前的算力投入，不能按单次 90 秒解读。它们都是内存版的矩阵证据，无法回放所有转移。

| 局面 | 旧宽度 | 新 P1 分数区间 | 新宽度 | 距严格小于 10 还需收窄 |
| --- | ---: | ---: | ---: | ---: |
| T9 | 25.18 | 44.14%–67.83% | 23.69 | 约 13.69 |
| T8 | 35.47 | 40.84%–72.00% | 31.16 | 约 21.16 |

T9 的下界策略由行 18、46、47、48 组成。对手双守住（列 99）是其最差回应之一。上界策略的三列为喷射火焰打具甲武者配龙之波动打幽尾玄鱼（73）、烈咬陆鲨守住配龙之波动打幽尾玄鱼（93）、双守住（99）。双方的保证策略来自两张不同的矩阵，权重只说明当前证书如何成立，不能解释成真实纳什频率。单独解决行 17 对列 93 的 1v2 也无法消除这批不确定性。

## 复现与核验

[逐段数据与支撑行列](data/2v2-refinement-2026-12-16.json)中，`trials` 给出每次的效用端点、搜索成本、停止原因和单图记账。`combined` 保留混合权重、对应的支撑行列及每格来源，足以复算两端。原生行动序号从 0 开始。输入沿用[基线文件](data/2v2-budget-2026-12-16.json)的能力、整数 HP 与剩余 PP。逐例比较编码后的上下文与局面，未加入基线中缺失的连续守住历史。结果只对这些投影有效。

单线程同步 native，低优先级，自动选择，首次允许先验，后续关闭。每档每例一次，无额外搜索预热，不与测试或编译同时测量。prepare、search 分别为各段原生计时之和。total 为整个 `refineNativeBattle` 墙钟，包含准备、释放、复算和返回值格式化，排除事先加载录像、核对输入和事后独立验算。时间预算从编码后开始，允许末段协作式超时。12 个返回值经独立分析均未发现异常，两侧策略都支持所报端点。确定性节点限制的小型守住与突袭混合博弈也验证了每段包含已知值，端点单调，释放后会话数复原。

仓库根目录先运行 `npm run build` 和 `npm run build:native`。每档独立启动进程。墙钟差异会改变末段进度。

```sh
for config in '192 10' '192 30' '1536 90'; do
  nice -n 15 node --input-type=module - "$config" <<'JS'
import fs from 'node:fs'
import assert from 'node:assert/strict'
import {loadReplayCase} from './scripts/vgc-endgame-bench.mjs'
import {refineNativeBattle} from './dist/src/native/index.js'
import {analyzeBoundedResult} from './dist/src/analysis/decision-analysis.js'
const [mb, sec] = process.argv[2].split(' ').map(Number)
const {trials} = JSON.parse(fs.readFileSync('docs/optimization-records/data/2v2-refinement-2026-12-16.json'))
for (const {key} of trials.filter(t => +t.mb === mb && +t.sec === sec)) {
  const {battle} = loadReplayCase(key)
  const start = performance.now()
  const r = refineNativeBattle(battle, {
    threads: 1, maxNodes: 500000, tolerance: 0.19999999,
    maxBytes: mb * 1024 ** 2, maxSearchMs: sec * 1000,
  })
  const totalMs = performance.now() - start
  const a = analyzeBoundedResult(r)
  assert.deepEqual(a.anomalies, [])
  console.log(key, totalMs, r.stats, r.passes, r.converged)
}
JS
done
```

只复算已保留的混合策略证据可用以下命令。需要先运行 `npm run build`。

```sh
node --input-type=module - <<'JS'
import fs from 'node:fs'
import assert from 'node:assert/strict'
import {expectedScore, verifyWeights} from './dist/src/analysis/certificate-math.js'
const {combined} = JSON.parse(fs.readFileSync('docs/optimization-records/data/2v2-refinement-2026-12-16.json'))
for (const [key, r] of Object.entries(combined)) {
  const check = (mix, evidence, n, up) => {
    const w = verifyWeights(mix.map(([i, weight]) => weight), evidence.length)
    const scores = Array.from({length: n}, (_, index) =>
      expectedScore(w.expectation(evidence.map(v => v.values[index]), up), up))
    return up ? Math.max(...scores) : Math.min(...scores)
  }
  const [m, n] = r.dimensions
  assert.equal(check(r.x, r.lowerRows, n, false), r.lo)
  assert.equal(check(r.y, r.upperCols, m, true), r.hi)
  console.log(key, r.lo, r.hi)
}
JS
```
