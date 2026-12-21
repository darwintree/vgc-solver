# Benchmark 指南

所有命令在仓库根目录运行。完整参数以 `npm run benchmark -- --help` 为准，`npm run benchmark` 先编译到 `dist/`，编译耗时不计入程序输出的 prepare/search/total；fixture 定义见[测试局面](cases.md)。

## 精确求解

默认使用同步 exact 求解器，**没有 bounded 模式的 5 秒预算**，复杂局面可能运行很久。

```bash
npm run benchmark -- --case leftovers
npm run benchmark -- --case sucker-punch --pp 8
```

`npm run benchmark` 默认运行满 PP 突袭局面，输出完整求解耗时、均衡结果和搜索统计，
当前 total 包含 fixture 创建；prepare 和 search 分项另行输出。每次运行均创建新的求解器、memo 和 PP cache，
没有沿用上次的求解缓存。
`--case` 可选 `sucker-punch`、`sucker-punch-1` 至 `sucker-punch-6`、`leftovers`、`trivial`；`--pp N` 仅覆盖本次运行的剩余 PP，允许 0。
历史统一 PP 测量中，5 PP 中位数从本轮基线的 3.54 秒降至 0.82 秒，约快 4.31 倍；
8 PP 中位数约 1.96 秒。剩饭／守住中位数约 0.65 秒。这些是历史测量，不是当前环境的性能保证。
方法、正确性证据及限制见 [通用优化记录](optimization-records/general-performance.md)；此前两轮数据见 [历史性能记录](optimization-records/performance.md)。

## 有界 benchmark

benchmark 默认使用 exact 求解器。需要明确传入 `--solver bounded` 才会启用有界区间搜索，例如：

```bash
npm run benchmark -- --solver bounded --case sucker-punch-3 --workers 9 --warmup 3 --runs 5 --tolerance .02
```

`--tolerance W` 指返回区间 `[lowerBound, upperBound]` 的最大宽度，默认是 `0.02`；`--search-ms N` 可为每次 bounded search 设置非负的毫秒预算，benchmark 默认预算为 `5000` 毫秒。`--selection-policy` 可选 `auto`（默认）、`security` 或 `joint`。`auto` 只根据当前根矩阵的纯策略安全界与混合矩阵值选择证明前沿：纯策略足以证明时使用 security，检测到混合均衡后使用 joint；它不读取局面名称或招式。`--tolerance`、`--search-ms` 和 `--selection-policy` 只接受 bounded 模式，exact 模式传入这些选项会报错。满 PP 局面和 fixture 的默认输入保持不变，除非显式使用已有的 `--pp N` 覆盖。

有界结果的 `value` 是区间中点，`valueErrorBound` 是区间宽度的一半。`converged` 表示在给定误差目标内完成了区间收窄；预算耗尽的 run 仍返回实际 elapsed 时间和当前安全区间，但不会计入 `completedRuns`。输出中的 `timing.elapsed` 汇总所有 run，`timing.convergedElapsed` 只汇总已收敛 run；`elapsedSearch`、`convergedSearch` 和 `prepare` 分别报告搜索和准备阶段的实际时间。区间可能表示期望效用而不是纯胜率；在胜／负／平效用为 `+1/-1/0` 时，`(V + 1) / 2` 才是“胜利加半个平局”的分数，不能直接称为胜率。

算法及 API／CLI 配置差异见[有界搜索技术](optimization-techniques/bounded-search.md)，case 3–5 的历史验收见[优化记录](optimization-records/bounded-fullpp.md)。预算检查发生在转移和 backup 之间，并在原生转移的随机分支边界协作截止；当前模拟器调用不能被抢占，实际搜索耗时可能略超预算。

## 2v2 子局面

从 `dev/13-bulk` 的满 PP 根局重放三组 1v2 和三组 1v1，见[子局面导出、基线和证书复核](vgc-sided-subgames.md)。默认原生 bounded、直接攻击保证和手写候选策略分开计时。已经走过的回合按实际消耗保留 PP。每份结果都标明是单个检查点、给定首回合行动对的期望，还是完整根局。测量结果见[分治实验](optimization-records/13-bulk-subgames-2026-12-20.md)。

另有 `--crossfire` 导出的[友伤与换目标对照](vgc-sided-subgames.md#友伤与自动更换目标)和 `--stall` 导出的[守住消耗对照](vgc-sided-subgames.md#延迟击倒与守住消耗)。第七局用 `--priority` 单独导出，命令与实际剩余 PP 见[额外的先制残局](vgc-sided-subgames.md#额外的先制残局)。第八局用 `--duo` 单独导出，见[低 HP 的 2v1 检查点](vgc-sided-subgames.md#低-hp-的-2v1-检查点)。用 `--threshold` 和 `--trio` 分别导出[双方都可能两击击倒的 1v1](vgc-sided-subgames.md#双方都可能两击击倒的-1v1) 和[同一血线的 1v2 对照](vgc-sided-subgames.md#同一血线的-1v2-对照)。用 `--adjacent` 一次导出[30 与 31 HP 的 1v2 对照](vgc-sided-subgames.md#相差一点-hp-的对照)。另有四条[两回合后的四存活路径](optimization-records/13-bulk-focus-2026-12-20.md#复现与核验)，均从同一满 PP 原局重放。

用 `--aggron` 导出[波士可多拉单守的三个 2v1](vgc-sided-subgames.md#波士可多拉单守的三个-2v1)。其中两局即使复用已编译的阵容表，仍未在 5 秒内达到宽度 0.10。

### 按 HP 分档求完整双打根局

当前 [13-bulk 目标](optimization-records/13-bulk-goal-2026-12-19.md)为 5 秒冷启动、根宽不超过 0.10。默认用一级网格，二级网格单独对照，保留每次的实际准备、搜索、验证、总计和进程墙钟。历史一秒实验仍使用原记录的命令。另有[同阵容的留出查询](vgc-sided-subgames.md#同阵容的留出查询)用于评估每对阵容编译 60 秒、每个局面查询 5 秒的独立方案。

在已执行 `npm run build`、`npm run build:native` 的仓库根目录运行。生成的根局使用原生满 PP。输入导出、编译和独立复价的时间单列。Rust 计时包括每局从零构建网格、搜索、策略混合和内部验证。

```bash
work=$(mktemp -d)
node scripts/vgc-sided-bench/generate.mjs --split dev \
  --plan docs/optimization-records/data/2v2-direct-2026-12-17-plan.json \
  --out "$work/inputs"
VGC_DIRECT_GRID=1 VGC_DIRECT_POOL=9 node scripts/vgc-sided-bench/run.mjs \
  --prepared "$work/inputs/dev/13-bulk" --out "$work/grid" \
  --binary native/vgc-core/target/release/vgc-sided --depth 32 --ms 5000 \
  --runs 3 --workers 4 --direct --rollouts 128 --seeds 0 --target-pp 10
node scripts/vgc-sided-verify.mjs "$work/inputs/dev/13-bulk" "$work/grid"/report-*.json
```

`--workers 4` 打开双侧并行和辅助线程，`VGC_DIRECT_POOL=9` 指每侧增加 9 名辅助线程。两侧均走 direct 时，实际线程上限为 20。用报告的 `threads` 和两侧 `stats.grid` 核对准入。网格不使用 rollout。若网格在总预算的 1/8 内完成，剩余时间还会用于普通 direct，后者可用命令行设置的 rollout。此时同侧的 `stats.grid` 和 `stats.adaptive` 同时为真。对照组将 `VGC_DIRECT_GRID` 设为 0，另设新输出目录。宽预算可设为 3 并增加 `--ms`。没有启用近似统计合同。见[网格的保证条件](optimization-techniques/bounded-search.md#固定槽位直伤双打的-hp-网格)和[根局测量记录](optimization-records/13-bulk-grid-2026-12-20.md)。

最后一档算完且仍有时间时，网格可[沿策略支撑继续展开](optimization-techniques/bounded-search.md#沿策略支撑继续展开)。较宽预算的复测分别使用 1 档 3000 毫秒、2 档 10000 毫秒和 3 档 30000 毫秒。每次换用空输出目录。完整的逐次数据、两回合检查点和留出对照见[按支撑展开](optimization-records/13-bulk-focus-2026-12-20.md)、[重叠区间与连守](optimization-records/13-bulk-cover-2026-12-20.md)、[全员守住与共享运算图](optimization-records/13-bulk-group-2026-12-20.md)、[回合内延迟投影](optimization-records/13-bulk-delay-2026-12-20.md)、[一对二混合击杀](optimization-records/13-bulk-pressure-2026-12-20.md)及[短 PP 前缀](optimization-records/13-bulk-prefix-2026-12-20.md)。[冻结策略和 GPU 验证](optimization-records/13-bulk-frozen-2026-12-20.md)及[多层 CUDA 验证](optimization-records/13-bulk-cuda-multi-2026-12-20.md)的离线计时单列。区分显存常驻、首次构图与传输、完整策略发现。[反制样本差](optimization-records/13-bulk-discovery-2026-12-20.md)和[固定策略的离线复价](optimization-records/13-bulk-two-2026-12-20.md)都不记入一秒成绩。

## 并行 benchmark 口径

`--workers` 命令使用常驻工作线程池，每次独立求解。

`--warmup` 使用所选 fixture 做目标路径预热，但每次都创建新的 battle、solver、memo 和 PP cache；预热结果全部丢弃，不会复用目标答案。这样可以让 JIT 覆盖真实搜索路径。输出分别报告 worker pool 初始化、prepare（规则审计与 init-solve）、search，以及 total 的 min／median／max。线程启动和 prepare 属于固定准备成本；按常驻 pool 口径衡量搜索目标时使用 search。单次端到端耗时仍应单独报告，不能把准备成本从用户可感知的首次调用中隐去。

同步模式也执行 `--warmup`，但只把正式 runs 纳入统计。若规则审计失败，exact benchmark 会标记 `sync-fallback`，不适用的 prepare/search 分项为 `null`；bounded 结果通过 `backend: fallback` 标记回退。验收时应检查 backend，避免把同步成绩当作 worker 成绩。

worker 并行只在精确 stock Gen 9/base Dex 审计通过时启用。自定义 callback、数值规则表或 worker stock profile 不匹配时，完整求解回退到同步 backend；这条回退覆盖 memo、事件和 PP transition，不只是关闭 PP cache。

## 已知问题：case 6 未在默认预算内收敛

case 6 已复现默认 5 秒预算内不收敛；后续键优化的 3 秒目标也未达成。首次超时区间、完整收敛对照与未采纳候选统一保存在 [case 6 优化记录](optimization-records/case6-performance.md)。

## 其他历史记录

- [满 PP 优化](optimization-records/full-pp-optimization.md)与[独立验收](optimization-records/full-pp-review.md)：优化准入条件与正确性证据。
- [实现决策追踪](traces/implementations)：历史取舍，不作为当前任务指令。

历史验收只描述记录对应的版本、输入和环境，当前性能结论需重新运行 benchmark。

## Champions 单打前十批量筛查

[Champions 筛查](champions-benchmark.md)提供固定使用率快照、独立三档 HP 的两两配对、每 case 10 秒 bounded 搜索、跳过原因和逐例结果。运行 `npm run build` 后执行 `node dist/src/champions-benchmark.js`；性能扫描与功能测试分开运行。

后续两条优化方向和建议的日常六项集合见[benchmark 选例](champions-benchmark-selection.md)。

[策略证书搜索验收](optimization-records/strategy-certificates-2026-09-07.md)记录满血陆鲨／铝钢桥龙的三次冷进程收敛、三个对照及全量回归：29/54 达标，上一轮 24 项全部保持达标。原生输入与 0.02 容差不变；具体版本、prepare/search/total 和未达标项以该记录为准。


本轮[游戏见解与可扩展搜索记录](optimization-records/game-insight-search-2026-09-08.md)在原生满PP、workers=0、每例独立冷进程、无预热、10秒search／0.02口径下，复现基线29/54；最终测量提交 `bb78629`（代码 `a5a116c`）为 **50/54达标，4项未达标，351跳过，0 error／watchdog**，基线29项与首次组合49项均无分类回归。完整258/258功能测试通过。用户已要求停止继续探索，54/54目标未达成；四个剩余项的安全区间与prepare/search/total见记录首节。此次全量为每例单样本；4项未达标局面和2项重点收敛局面各共3次冷测，分类一致。其余48项未作本轮三次重复；标准 `sucker-punch` 与 `leftovers` 基线/最终各3次也均收敛，时间略增；后者沿用fixture的4/1PP，不能混作Champions满PP成绩。全部分项数据见实验记录，不能将功能通过或一次筛查当作跨环境性能保证。

2026-11-20 的[满血西狮海壬与单调 HP 矩形记录](optimization-records/primarina-monotone-bounds-2026-11-20.md)在紧凑引擎（`engine=compact`，`auto` 准入）基础上引入精确读驱动状态键极简、无观测 `SpA`/`SpD` 能力阶级消除、1v1 HP 单调性支配传播与基于 `hpDist` 的自适应单调 HP 矩形二分细化。在同一原生满 PP、`workers=0`、独立冷进程、10 秒 `search`／`0.02` 容差口径下，历史 54 项实现 **54/54 达标**（0 error／watchdog），两个满血西狮海壬局面各 3× 冷进程均稳定收敛（`primarina-100-vs-archaludon-100` `search` `3.99–4.16 s`，`primarina-100-vs-mimikyu-100` `search` `5.39–5.54 s`），标准 9 项与 284/284 功能及健全性测试全部通过。新解锁的 4 只 Mega 精灵扩展集（共 252 项）仍存在部分超时与 8 动作矩阵退化问题，记录于该文末节。

### 受限机器上的紧迭代回路

在 2 vCPU 等计算受限环境迭代优化时，保持单次诊断与对照在 30 秒内完成，避免每改一处就跑 405 局全量扫测：

```bash
# 单局根矩阵 / CPU 热点 / Showdown parity 诊断
node scripts/inspect-case.mjs <case-id> --snapshot=2026-11 --search-ms=1500 --matrix --profile
node scripts/inspect-case.mjs <case-id> --snapshot=2026-11 --parity --p1="move 1" --p2="move 1"

# 仅复测上次基线中的未收敛子集（支持短预算、分片与断点续跑）
node scripts/champions-ci-sweep.mjs --snapshot=2026-11 --failed-from=/tmp/baseline-202611.jsonl --search-ms=3000 --shard=1/4 --output=/tmp/iter.jsonl
```

完整 405 局（10 秒预算）全量扫测留给交付前一次验收或 GitHub Actions `Champions Benchmark Sweep` 手动触发执行。

