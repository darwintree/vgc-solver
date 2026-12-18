# 2v2 按重新混合后的收益选格

2026-12-17 · `a5d1d1d` 加工作区变更 · Apple M2 Pro，16 GiB · Node 25.8.1 · Rust 1.90.0

**2699726408_r2 的整局得分区间收至 [29.2321%, 61.6326%]，宽 32.4005 个百分点，仍未达到 10 个百分点的目标。** [上轮分治](2v2-sided-tactical-2026-12-17.md)已经把 T10 从 45.2150 收窄到 37.0514 个百分点。这次在该证据基础上，重算一个后继后得到 **[29.2321%, 62.6475%]**，宽 **33.4154 个百分点**。这一步另用了约 30 秒。再并入新调度独立搜索 30 秒的根证据后，宽度降到 32.4005 个百分点。独立冷启动的 30 秒结果是 [19.9338%, 73.0267%]，宽 53.0929 个百分点，两者预算不同。

## 如何选择下一格

第 99 行是仆刀将军和幽尾玄鱼双守住。第 35 列是轰擂金刚猩青草滑梯打鱼、苍炎刃鬼守住。上一轮留下的根矩阵允许 P1 靠双守住维持较高的潜在收益。若只把 99/35 的 P1 上界压到该格下界，重新混合后整局上界最多直接下降约 3.6360 个百分点。另一个并列候选 99/0 是双守住对击掌奇袭打仆刀将军、悔念剑打仆刀将军。

按原生合法行动顺序从 0 编号。对当时 5 × 5 个候选分别重解两侧矩阵，得到以下排序。表中的预测是将单格移到另一个端点后的单向改善，其他格固定。每次仍按全部 96 列和 100 行复核。

| 行 / 列 | 提高下界的潜力（百分点） | 压低上界的潜力（百分点） | 非终局后继数 |
| --- | ---: | ---: | ---: |
| 99 / 35 | 1.4737 | 3.6360 | 1 |
| 99 / 0 | 0 | 3.6360 | 1 |
| 9 / 35 | 3.3405 | 0.0023 | 25 |
| 99 / 39 | 0 | 2.9584 | 1 |
| 0 / 35 | 2.1871 | 0 | 25 |

**先算 99/35 就足够改变后续排序。** 它的唯一后继为 P1 两只剩 168、129 HP，P2 两只剩 175、29 HP。原生单侧验证给出的区间为 [15.2537%, 58.9625%]，整局上界从 66.2835% 降到 62.6475%。该格自身仍宽 43.7088 个百分点。实际改善已经达到单格试算预期，继续精算它对当时整局上界不再有同等作用。其余并列候选也要重新评估，不能把两次 3.6360 直接相加。

随后复核了 99/39 的唯一后继以及 7/3、9/3 各自概率最高的一个后继。99/39 在回填 99/35 后已退出候选集合。7/3 和 9/3 各有六个后继，只求概率约 59.90% 的一项，其余质量的保守代价仍大。三份结果均没有进一步改变这时的根区间。这些诊断各有独立 30 秒预算，并非获得 33.4154 所必需。

| 原生格 | 单个后继 P1 区间 | prepare / search / total ms | 停止原因 |
| --- | --- | --- | --- |
| 99/35 | 15.2537%–58.9625% | 8.8 / 30000.1 / 30051.8 | 时间 |
| 99/39 | 1.2078%–27.9536% | 7.0 / 30000.5 / 30100.7 | 时间 |
| 7/3 | 28.7041%–70.8225% | 8.4 / 30000.1 / 30049.5 | 时间 |
| 9/3 | 15.1541%–56.3935% | 6.8 / 30000.1 / 30080.6 | 时间 |

新调度的 T10 独立搜索还提供了不同的逐格证据。用 `merge` 对照完整上下文、根状态、双方行动顺序和报告的原始保底分，再对同一格保留各自较强的单侧保证并重新求混合。规则和原生转移沿用同一实现，构建摘要分别保留。新 P2 保底策略使用 32、39、48、24、35、0 六列，在全部 100 行上复核，得到 P1 上界 61.6326%。P1 的 7、0、9 三行在全部 96 列上保住 29.2321%。此时 9/35 的下界潜力最高，仍需考虑其 25 个后继的证明成本。

## 独立冷启动对照

`--sensitivity` 使 [Rust 求解器](../../native/vgc-core/src/solver/sided/general/sensitivity.rs)在单侧根矩阵上评估潜在改善，重复选择并更新真实转移。分治工具的 `--top N` 使用两侧已有的保底分收紧假设。详见[试算方法与边界](../optimization-techniques/bounded-search.md#估计重新混合后的收益)。不改变 TS 求解器或 Rust 通用会话的调度。启发式只影响算力分配，真实区间只使用已证分数。

沿用[24 个固定输入](data/2v2-sided-adaptive-2026-12-17.json)，胜 1、平 0.5、负 0。T10 沿用[上轮的 PP 和场地](2v2-sided-tactical-2026-12-17.md#首回合实际需要关注哪些行动)，T11 用原生转移扣费后的状态。下表 T11 专指 99/39 双守住对青草滑梯打鱼和剑舞的唯一后继，状态摘要以 `0a03a72d` 开头。与 99/35 相比，苍炎刃鬼的能力变化和守住连用记录都不同。

同步原生 `vgc-sided`，每侧一个单线程进程并行，深度上限 10，nice 15，预热 0，独立冷进程各测 1 次。所有时间档都给双方各自完整的秒数。prepare 含读取输入及关键侧准备，search 取关键侧原生搜索，total 还含进程和证书复核开销。RSS 约每 85 ms 加一次进程表读取时间采样 Node 及直接子进程之和，可能漏峰或重复计算共享页。支撑数指两侧保底策略中正权重的联合行动数。以下各项均因时间停止，均未达到 10 个百分点。

| 局面 | 秒/侧 | 排序 | P1 得分区间 | 宽度 pp | 支撑数 | prepare / search / total ms | RSS MiB |
| --- | ---: | --- | --- | ---: | --- | --- | ---: |
| T10 | 1 | 原调度 | 0.0000%–100.0000% | 100.0000 | 1/1 | 14.1 / 1000.5 / 1027.8 | 79 |
| T10 | 1 | 试算 | 0.0000%–100.0000% | 100.0000 | 1/1 | 5.7 / 1000.2 / 1017.0 | 78 |
| T10 | 3 | 原调度 | 0.0000%–100.0000% | 100.0000 | 1/1 | 7.4 / 3000.0 / 3022.4 | 97 |
| T10 | 3 | 试算 | 0.0000%–100.0000% | 100.0000 | 1/1 | 6.6 / 3000.0 / 3020.1 | 90 |
| T10 | 10 | 原调度 | 13.0326%–98.1759% | 85.1433 | 4/3 | 5.8 / 10000.1 / 10027.3 | 187 |
| T10 | 10 | 试算 | 17.2710%–96.4148% | 79.1439 | 3/4 | 5.6 / 10000.1 / 10027.5 | 185 |
| T10 | 30 | 原调度 | 17.4177%–96.5861% | 79.1684 | 5/3 | 5.9 / 30080.0 / 31272.7 | 309 |
| T10 | 30 | 试算 | 19.9338%–73.0267% | 53.0929 | 3/4 | 6.2 / 30000.1 / 30053.1 | 316 |
| T11 | 1 | 原调度 | 0.0000%–73.9868% | 73.9868 | 1/2 | 7.8 / 1000.0 / 1023.3 | 81 |
| T11 | 1 | 试算 | 0.0000%–47.2200% | 47.2200 | 1/3 | 6.1 / 1000.0 / 1018.7 | 79 |
| T11 | 3 | 原调度 | 0.0000%–65.3729% | 65.3729 | 1/3 | 5.4 / 3000.1 / 3021.3 | 90 |
| T11 | 3 | 试算 | 0.0000%–34.1263% | 34.1263 | 1/2 | 5.9 / 3000.0 / 3021.3 | 76 |
| T11 | 10 | 原调度 | 0.2363%–42.4876% | 42.2513 | 4/3 | 6.9 / 10000.6 / 10029.8 | 153 |
| T11 | 10 | 试算 | 0.2363%–32.8716% | 32.6353 | 4/2 | 6.7 / 10000.1 / 10027.2 | 159 |
| T11 | 30 | 原调度 | 0.2376%–41.8726% | 41.6351 | 4/3 | 6.5 / 30000.1 / 30065.4 | — |
| T11 | 30 | 试算 | 1.2078%–27.9536% | 26.7458 | 4/2 | 7.0 / 30000.5 / 30100.7 | 270 |

T10 在 1 秒和 3 秒内还有整列为零，未启动试算。30 秒时，两侧选格 53 和 81 轮，分别耗时 2.07 和 4.87 ms。另做的一次 90 秒早期版本探索只收至 52.7875 个百分点，两侧都停留在第 7 层完成后、下一层未完成。早期版的启动检查和最后一层回退有别于正式版，未并入根证书。T11 原调度的 30 秒复测没有采集 RSS。

## 24 个局面的 10 秒对照

达标数由 8/24 增至 **9/24**，原先达标的 8 局仍全部达标。17 局触发过试算。全组 11 局变窄、3 局变宽、10 局持平（差异按 0.000001 个百分点区分），宽度中位数从 17.8033 降至 15.7148 个百分点。两组平均 prepare / search / total 分别为 6.45 / 7012.68 / 7038.93 ms 和 7.12 / 6931.54 / 6959.94 ms。试算单侧累计选格耗时最高约 6.85 ms。

| 录像与位置 | 原宽度 pp | 试算后 pp | 原宽度减新宽度 pp | 两侧选格轮数 |
| --- | ---: | ---: | ---: | ---: |
| 2699726408_r2 | 85.1433 | 79.1439 | +5.9994 | 53 |
| 2700388082_r2 | 9.9055 | 9.9055 | +0.0000 | 0 |
| 2700388082_r3 | 9.9052 | 9.9052 | +0.0000 | 0 |
| 2704411887_r3 | 97.7500 | 97.7500 | +0.0000 | 0 |
| 2704565612_r3 | 17.4600 | 17.5555 | -0.0955 | 24 |
| 2702195166_r2 | 14.4086 | 13.0336 | +1.3750 | 82 |
| 2700284144_r2 | 8.0128 | 8.0128 | +0.0000 | 0 |
| 2698512543_r2 | 3.9290 | 3.9290 | +0.0000 | 0 |
| 2693670900_r2 | 85.1150 | 84.7742 | +0.3409 | 74 |
| 2699115442_r2 | 17.7473 | 7.8856 | +9.8617 | 8 |
| 2699632570_r2 | 21.4260 | 21.3819 | +0.0441 | 57 |
| 2699683627_r2 | 3.0582 | 3.0582 | +0.0000 | 18 |
| 2699745459_r2 | 17.8593 | 14.0584 | +3.8009 | 16 |
| 2700298549_r3 | 27.1075 | 27.2723 | -0.1648 | 103 |
| 2701510177_r2 | 7.6128 | 7.6128 | +0.0000 | 0 |
| 2701555180_r3 | 77.0151 | 76.6424 | +0.3727 | 32 |
| 2702180254_r2 | 11.1684 | 10.2360 | +0.9324 | 24 |
| 2704536579_r2 | 45.0002 | 45.0002 | +0.0000 | 153 |
| 2704617145_r2 | 0.8505 | 6.4262 | -5.5758 | 19 |
| 2704703117_r2 | 6.9324 | 6.9324 | +0.0000 | 0 |
| 2715931874_r2 | 97.8347 | 82.4135 | +15.4213 | 4 |
| 2716431043_r3 | 34.8937 | 34.8937 | +0.0000 | 22 |
| 2718200431_r3 | 21.6162 | 17.3711 | +4.2451 | 107 |
| 2718438118_r3 | 90.2804 | 90.1763 | +0.1042 | 13 |

`2699115442_r2` 的 P2 用 8 次选格，在约 1.40 秒后提前达到单侧充分条件。另一侧使用完整 10 秒，区间为 [0%, 7.8856%]。`2704617145_r2` 退化最大，P1 在第 5 层即达到 90% 以上，提前停止时保留的保证从 99.15% 变为 93.57%，仍达到目标。其余两处退化分别为 0.0955 和 0.1648 个百分点。限时单次样本会受中断位置影响。新调度保留为选项，后续比较宜同时查看单侧停止原因和保底策略。

## 复现与复核

类型检查、构建、严格规则覆盖审计、34 个 Rust 单侧证明与签名测试、Node 三个分片共 424 个测试通过。异步分片曾因系统 swap 写入暂停，恢复后完成。性能测量与测试分开进行。归档复核还检查了拒绝不同的行动顺序，以及重复合并同一结果时根区间保持一致。

本轮 T10 的 10、30 秒基线与其余 23 个 10 秒基线取自[上轮数据](data/2v2-sided-tactical-2026-12-17.json)的 `tactical` 组。T11 的 30 秒基线使用相同原调度构建单独复测。其余档位对照使用本轮构建切换开关。归档的[本轮数据](data/2v2-sided-sensitivity-2026-12-17.json)包括 41 份原生运行的计时、资源、停止原因、行动顺序摘要、压缩矩阵和支撑权重。编号 `childI-J-K` 中 K 按实验中整理的概率顺序给出，复核按状态摘要匹配。复核矩阵能检查所有纯回应、回填、混合和试算次序，无法替代对每个内部节点的重新搜索。

```sh
export CARGO_BUILD_JOBS=1 CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
npm run build
npm run build:native
tmp=$(mktemp -d)
node scripts/vgc-proof-input.mjs 2699726408_r2 "$tmp/root"
nice -n 15 node scripts/vgc-sided.mjs --prepared "$tmp/root" --depth 10 --workers 2 --seconds 30 --sensitivity --out "$tmp/root.json"
node scripts/vgc-sided-branches.mjs "$tmp/root" "$tmp/root.json" "$tmp/queue" --top 1
node scripts/vgc-sided-branches.mjs "$tmp/root" "$tmp/root.json" "$tmp/t11" 99 39
nice -n 15 node scripts/vgc-sided.mjs --prepared "$tmp/t11/0a03a72d8132e7981f5ae0295ca8c2f988d24853f3de30d4ca3dd37887f900f4" --depth 10 --workers 2 --seconds 30 --sensitivity --out "$tmp/t11.json"
```

去掉 `--sensitivity` 即可复测原调度。其他局面可按[固定输入还原方法](2v2-sided-adaptive-2026-12-17.md#复核与重跑)重建。新跑的根队列随限时位置变化。以下命令按归档顺序还原已有的分治结果，逐项复核本轮矩阵并重算合并证书。

复核旧记录时，下方脚本锁定整份归档的摘要并核对后继身份，仅还原当时的矩阵算术。当前分治入口会核对原生引擎和求解器构建摘要。跨版本实验须用新构建重做证明。

```sh
node --input-type=module - <<'JS'
import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import {gunzipSync} from 'node:zlib'
import {createHash} from 'node:crypto'
import {analyzeMatrices} from './scripts/vgc-sided-branches.mjs'
function archive(name, expected) {
  const bytes = readFileSync('docs/optimization-records/data/' + name)
  assert.equal(createHash('sha256').update(bytes).digest('hex'), expected)
  return JSON.parse(bytes)
}
const data = archive('2v2-sided-sensitivity-2026-12-17.json','ef97a93dab3dd0214579ecd3397967d067bdcaa7640942e4bf130fefd00eb449')
const base = archive(data.baseline,'9d2577ff24f2c1f7c71769d0af3df149cbcf34e1ced7f9e6d087752aca71a5e4')
const {inputs} = archive(data.inputsFrom,'9ffcb9f69ba8ef671d9bd61476189100d7874e8eadae61e24cb453b04983a7af')
const roots = new Set(inputs.map(x => x.stateSha256))
const known = new Set([...roots, ...data.runs.map(r=>r.input.stateSha256), ...base.branches.data.flatMap(b=>b.parts.map(p=>p.hash))])
const divide = (...args) => analyzeMatrices(...args, x => assert(known.has(x.stateSha256)))
const matrix = (d, k) => {
  const bytes = gunzipSync(Buffer.from(d.matrices[k], 'base64'))
  assert.equal(createHash('sha256').update(bytes).digest('hex'), k)
  return JSON.parse(bytes)
}
const old = base.runs.find(x => x.method === 'large')
const p = inputs.find(x => x.key === old.key)
const ctx = Buffer.from(p.context, 'base64')
const api = divide(ctx, Buffer.from(p.state, 'base64'), p, matrix(base, old.matrix))
assert.deepEqual(api.plan().root, old.root)
for (const {id, parts, a, b} of base.branches.data) {
  const [i, j] = id.split('-').map(Number)
  const receipts = parts.flatMap(t => t.logs.map(l => ({
    input: {contextSha256: p.contextSha256, stateSha256: t.hash}, root: l.root
  })))
  assert.deepEqual(api.refine(i, j, receipts), {lower: a, upper: b})
}
assert.equal(api.plan().root.width, base.branches.width)
for (const r of data.runs) {
  const child = r.key.startsWith('child')
  const input = child ? p : inputs.find(x => x.key === r.key)
  const state = child
    ? api.expand(...r.key.slice(5).split('-').map(Number).slice(0, 2)).events
        .find(e => e.key === r.input.stateSha256).stateBuf
    : Buffer.from(input.state, 'base64')
  const check = divide(Buffer.from(input.context, 'base64'), state, r.input, matrix(data, r.matrix))
  const {root, witnesses} = check.plan()
  assert.deepEqual(root, r.root)
  assert.deepEqual(witnesses.map(w => w.support.map(({index,weight}) => ({index,weight}))), r.evidence)
}
for (const {i,j,before,rank,probe,update,after} of data.refinements) {
  const {root,pairs} = api.priorities()
  assert.deepEqual(root, before)
  assert.equal(pairs.findIndex(x => x.i === i && x.j === j) + 1, rank)
  if (rank) assert.deepEqual(pairs[rank-1], probe)
  const r = data.runs.find(x => x.key === 'child'+i+'-'+j+'-0' && x.seconds === 30 && x.method === 'on')
  assert.deepEqual(api.refine(i, j, [r]), update)
  assert.deepEqual(api.plan().root, after)
}
assert.deepEqual(api.plan().root, data.final.root)
assert.deepEqual(api.plan().focus, data.final.focus)
const extra = data.runs.find(x => x.key === p.key && x.seconds === 30 && x.method === 'on')
const report = {input:extra.input, sides:matrix(data, extra.matrix), sidedRoot:extra.root}
const reversed = {...extra.input, actionBytesSha256: extra.input.actionBytesSha256.toReversed()}
assert.throws(() => api.merge({...report, input:reversed}), /Different root/)
assert.deepEqual(api.plan().root, data.final.root)
api.merge(report)
const {root,focus,witnesses} = api.plan()
const evidence = witnesses.map(w => w.support.map(({index,weight}) => ({index,weight})))
assert.deepEqual({root,focus,evidence},data.combined)
api.merge(report)
assert.deepEqual(api.plan().root, root)
console.log(data.runs.length, data.final.root, root, focus)
JS
```
