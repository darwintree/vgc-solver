# 13-bulk 三人续表和四存活矩阵的逐层求解

**原生满 PP，单次 1 秒预算冷启动，进程墙钟 983.28 ms，根区间 [0, 0.4553100648]。** 两侧均因时间停止。未达到根宽 ≤0.10。宽预算对拍时根宽 0.370983637。全部为确定性安全界，没有使用统计近似。

[小型复现包](data/13-bulk-cuda-loop-2026-12-20.tar.gz)接续[逐层交付](13-bulk-cuda-stream-2026-12-20.md)和[四存活矩阵实验](13-bulk-cuda-quad-2026-12-20.md)。保留原生 vgc-sided 接口、输入绑定与两侧独立根复价。构建在单独副本进行，主树无 CUDA 改动。归档只含源码、脚本和小型原始报告。

## 整局工作流

1. 原生模型和直接攻击网格先分别准入，再按角色、实际命中、反伤、顺序、伤害和 PP 检查三人子局。详细资源条件和候选见[首版 CLI](13-bulk-cuda-cli-2026-12-20.md)。伤害由本次输入生成，求解不读取案例名、历史文件、答案或原始输入散列。
2. 三人续表由独立线程提交，每个安全层单独交付。H 的正 HP 前缀、S 和 A 的正 HP 后缀取全体最小值，0 独立。网格中 S 上次守住且次数不明时用禁 S 守住的状态。资源不足、表未到达时只可取已发布短层或 CPU 原保证。
3. 适用侧在 CPU 先建立非四存活图，并将四存活的紧凑行动后缀和真实掷点表打包。对同一状态和回应，所有可能的守住记录都保留。只共享不影响本次回应的历史位。GPU 按后缀依赖深度计算，每个可能存活组合先取下界，随机结果再用 64 位整数向下复价。终局、改目标、反伤双倒顺序沿用原 Program 的编译结果。
4. 每层只传入前一层实际计算的 Q30 价格，取回四存活矩阵后交给原 CPU Graph::quote 搜索混合并覆盖全部合法回应。直到本层计算完成才作为下一层输入。最后一层只需根定价，本版仍回传全矩阵。设备无权根据本回合抽到的招式替对手选响应。
5. VGC_QUAD=1 只尝试加速一级网格中通过三人准入的一侧。最多一个槽保留回合内精细 HP，且按槽数、掷点表、内存和输出大小再检查。初始化失败、设备不可用、尚无可查询层或矩阵失败会回到 CPU。时间用尽时保留已完成的安全证明。后台线程退出仍受驱动影响。此原型不能保证任意系统负载下的硬截止。

## 复核范围

- 宽预算使用完整一级候选，独立 CPU 图和 GPU 在相同的前层输入上逐层比较。共 9,945 个四存活网格位置、9 个己方行、100 个对手回应、4 种对手守住历史、12 层。全部 429,624,000 个展开报价和 1,909,440 个 16 历史混合结果相等。三人部分沿用逐层版已核对的 565,864,992 个点值与区间值。
- 验证运行和限时运行单独进行。1 秒时使用通用快速提议与 H 轴上限 64，本例保留一级切点，四人正 HP 格点数仍为 9,945。P2 只选 4 行，对手仍有 100 个回应。每点需要 484 个不同历史价格。首次时间层的 CPU 程序无须先建四存活单格指令图。
- 四份原始 JSON 已通过仓库 JS 的 ABI、权重与所有根回应独立复价。该复价以给定根矩阵为条件。完整递归需运行程序复核。独立源副本 28 个网格测试通过，含需要实际原生输入的两个测试。未执行全项目 npm 分片。

## 冷启动与限制

2026-12-20，WSL RTX 4090、CUDA 12.1.105、Rust 1.90、Node 24.20。基于 600f027 和主线的低 PP 前缀改动，网格指纹见 logs/source.txt。绑定六核 0,2,4,6,8,10。workers 4 加 VGC_DIRECT_POOL=2，快速配置为 P1 两个和 P2 四个搜索线程，另有同亲和集的提交线程。宽预算配置每侧三个搜索线程。原生深度 32、direct horizon 16、网格 12 层。种子 0，rollouts 参数 128。各配置无预热、单样本，其他主机任务并行，仅供诊断。

| 配置 | prepare ms | search ms | 根复价 ms | total ms | 墙钟 ms | P1 | P2 | 根宽 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 无设备，自动回退，1 s | 0.045 | 937.61 | 0.026 | 937.80 | 941.56 | 0 | 0.0000000922 | 0.999999908 |
| 从空目录重新构建，显式禁用 GPU，H 上限 12，1 s | 0.042 | 936.77 | 0.075 | 937.09 | 942.09 | 0 | 0.482235145 | 0.517764855 |
| GPU，1 s | 0.073 | 941.36 | 0.089 | 941.75 | 983.28 | 0 | 0.544689935 | 0.455310065 |
| GPU 和 CPU 同时逐层核对，17 s | 0.066 | 16942.17 | 0.218 | 16942.91 | 17033.39 | 0.001345158 | 0.627671205 | 0.370983637 |

1 秒档 P2 在 79.06 ms 完成非四存活图和转移打包，287.83 ms 得到第一层三人表，296.40 ms 开始第一张四存活矩阵。最后一层三人表于 501.71 ms 交付。P2 四存活 12 次定价共 54.65 ms，含每层前值传入及矩阵回读。网格于 652.25 ms 完成，开局复价至 880.87 ms，留给 focus 约 44 ms。P1 至 830.03 ms 才建完图，只完成四层，未给正下界。宽预算下 P1 触容量，P2 因时间停止。

无设备回退时较大分档挤占了求价时间。本次用归档脚本从空目录重新构建，静态链接 CUDA 运行时，显式禁用两条 GPU 路径并将 H 轴上限降到 12，CPU 单样本根宽 0.517765。应按预计机器能力选配置，不能用一组短时样本推断稳定提速。下一步可分离 GPU 四存活和三人准入，优先缩短 P1 构图，或将四存活矩阵留在设备上批量验证候选混合。

## 复现

先准备 release-iter Rust 依赖、dist 和[原生满 PP 输入](../benchmarking.md#按-hp-分档求完整双打根局)。不需要离线表。构建与运行保持分开。

```bash
repo=$PWD
input="$work/inputs/dev/13-bulk"
dir=$(mktemp -d)
job=$(mktemp -d)
tar xzf "$repo/docs/optimization-records/data/13-bulk-cuda-loop-2026-12-20.tar.gz" -C "$dir"
cd "$dir/loop"
sha256sum -c SHA256SUMS
python3 -B check.py
bash reproduce "$repo" "$job"
VGC_SUBGAMES_ROOT="$input" VGC_BRIDGE=off taskset -c 0,2,4,6,8,10 "$job/unit" solver::sided::direct::grid:: --test-threads 6 --include-ignored
cd "$repo"
node scripts/vgc-sided-verify.mjs "$input" "$dir/loop/logs/gpu/report-1.json" "$dir/loop/logs/verified/report-1.json" "$dir/loop/logs/cpu/report-1.json" "$dir/loop/logs/small/report-1.json"
```

单次冷启动命令如下。benchmark 中的散列只检查输入和产物绑定。

```bash
VGC_DIRECT_POOL=2 VGC_DIRECT_GRID=1 VGC_BRIDGE_TRACE=1 VGC_BRIDGE_QUICK=1 VGC_BRIDGE_CUTS=64 VGC_QUAD=1 VGC_BRIDGE_WAIT_MS=535 VGC_BRIDGE_MARGIN_MS=75 taskset -c 0,2,4,6,8,10 node scripts/vgc-sided-bench/run.mjs --prepared "$input" --binary "$job/vgc-sided-bridge" --direct --depth 32 --workers 4 --rollouts 128 --seeds 0 --target-pp 10 --ms 1000 --runs 1 --out "$job/out"
```

单独做宽预算对拍时，将 VGC_BRIDGE_QUICK 设为 0，加入 VGC_QUAD_VERIFY=1，VGC_BRIDGE_WAIT_MS 设为 1500（内部上限 1000），ms 改为 17000，选择新输出目录。检查 stderr 的 verified_prices 和 verified_histories 均达到上文数量。VGC_BRIDGE=off 禁用两条 GPU 路径，去掉 VGC_QUAD 仅使用三人续表。
