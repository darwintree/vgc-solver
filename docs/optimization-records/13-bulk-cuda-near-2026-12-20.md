# 13-bulk 可复用构建和近根复价

**原生满 PP，1 秒预算单次墙钟 961.62 ms，根宽 0.451613058。** 在两侧均留出两个批次的近根加深。宽预算下 P1 的 232 个四存活第一回合后继有 181 个可提前结束候选复价，P2 的 270 个只有 4 个。完整矩阵复验覆盖所有 185 个。限时宽度未优于[双侧设备版](13-bulk-cuda-dual-2026-12-20.md)的 0.449779108，目标仍为 ≤0.10。

[复现包](data/13-bulk-cuda-near-2026-12-20.tar.gz)在独立目录内构建，保留原生 vgc-sided 参数、根报告和认证流程。没有改变主树。缓存包含独立 Rust 源副本、只读来源的两个 rlib 副本、CUDA 静态库及按版本存放的编译结果。包内没有二进制、缓存和大表。

## 构建入口

在仓库根准备 release-iter 的两个依赖、dist 和[原生满 PP 输入](../benchmarking.md#按-hp-分档求完整双打根局)。解压后直接运行。构建不使用 GPU，不改仓库。命令行路径只输出到标准输出，缓存信息输出到标准错误。GPU 的运行时数据由本次输入生成，构建用的散列和报告输入绑定均不作为求解条件。

```bash
repo=$PWD
input="$work/inputs/dev/13-bulk"
dir=$(mktemp -d)
tar xzf "$repo/docs/optimization-records/data/13-bulk-cuda-near-2026-12-20.tar.gz" -C "$dir"
cd "$dir/near"
sha256sum -c SHA256SUMS
python3 -B check.py
bin=$(./build-version --variant near --repo "$repo")
native=$(./build-version --variant native --repo "$repo")
unit=$(./build-version --variant near --repo "$repo" --test)
VGC_SUBGAMES_ROOT="$input" VGC_BRIDGE=off taskset -c 0,2,4,6,8,10 "$unit" solver::sided::direct::grid:: --test-threads 6 --include-ignored
cd "$repo"
node scripts/vgc-sided-verify.mjs "$input" "$dir"/near/logs/{cpu,gpu,verified}/report-1.json
```

本机统一入口为 /tmp/ov17-gpu/build-version。另支持 --variant dual（需相邻的 dual 源包）、--source 直接指定 crate 副本、--deps 指向依赖目录、--cache 指向仓库外的缓存目录、--cpus 设置编译亲和集。native 用普通 rustc 直接构建未加补丁的 CLI。near、dual 共用同一 CUDA 编译缓存。再次构建对三个版本均确认复用。存储键覆盖源码、补丁、依赖、目标特性和编译器版本。工具链或主机大幅变化时建议另选缓存目录。仅在可信本机使用。编译脚本遇到不匹配的源码锚点停止。

## 近根策略与复核

- VGC_NEAR=1 启用。四存活根 P2 保留通用快速模式的 4 行，具体后续回合恢复 9 个可持续候选。P1 保持 15 行。VGC_NEAR_WIDE=0 可关闭扩行。所有候选仍经按已过回合和实际守住状态的准入。两边独立保留所有合法偏离。
- 对第二回合待验证的每个四存活后继，先试近期起限制作用的列，再按攻击威力排序。只要某一共同合法回应下，每行已算的候选分都不高于该状态原有安全下界，就沿用原下界。此结论只覆盖本次候选矩阵。未解部分不给正收益，没有按当前抽招结果更换对手回应。未触发时仍全列求解。VGC_NEAR_VERIFY=1 时对提前结束项重做原完整矩阵求解，检查没有漏掉可提高旧保证的价格。
- 精确开局完成后，VGC_NEAR_SHARE 为当前剩余搜索预算可分给第二回合复价的百分比，默认 35，本次冷启用 70。完整后继保证按 Board 只传给同一第一回合深度，继续和原有安全界取最大。不借用同 HP 但 PP 或守住历史不同的状态。
- 宽预算使用 VGC_QUAD_VERIFY=1 复验了 495,072,000 个展开行动价格和 2,720,448 个 16 历史输出。包内脚本对三份根报告复算整数 Q32 权重和每个回应，均通过仓库 JS 独立根复价。根复价依赖给定矩阵，重验递归需运行审计。独立副本网格 28 项测试通过，包含两个原生输入测试。未运行全仓库 npm 分片。

## 计时和限制

2026-12-20，600f027 加低 PP 前缀改动，指纹见 logs/source.txt。WSL RTX 4090，CUDA 12.1.105，Rust 1.90，Node 24.20。原生满 PP，direct 深度 32，horizon 16，网格 12 层，workers 4 加 VGC_DIRECT_POOL=2，P1 两线程、P2 四线程及设备提交线程都在六核亲和集 0,2,4,6,8,10。种子 0，rollouts 参数 128。每档单样本无预热，主机其他任务并行，仅作诊断。全程确定性界。

| 配置 | prepare ms | search ms | 复价 ms | total ms | 墙钟 ms | P1 | P2 | 宽 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 秒设备 | 0.039 | 927.33 | 0.087 | 927.66 | 961.62 | 0.000240581 | 0.548146361 | 0.451613058 |
| 20 秒预算设备与 CPU 对拍 | 0.046 | 10411.12 | 0.180 | 10411.71 | 10510.44 | 0.001424754 | 0.592784897 | 0.405790348 |
| 禁用 GPU，H 轴上限 12，2.6 秒 CPU 核验 | 0.053 | 2537.51 | 0.093 | 2537.85 | 2547.41 | 0.000480163 | 0.509973718 | 0.489546119 |

1 秒和 CPU 核验因时间停止，宽预算因容量停止。1 秒初始 CUDA 占 237.16 ms，分配上传占 135.68 ms。网格 P1 在 671.39 ms、P2 在 650.16 ms 完成。完整开局定价分别占 141.40、42.82 ms。第二回合在 891.61、855.73 ms 交回。P1 跳过 26,700 个候选报价，P2 跳过 1,782 个。该次任务的前两层进一步展开数分别为 63、14 和 152、192。宽预算审计另做了所有被跳过的计算，跳过数是如果不做审计能节省的报价。当前主要损失仍来自完整开局定价和有价值的 P2 后继。没有硬实时保证。

```bash
VGC_NEAR=1 VGC_NEAR_SHARE=70 VGC_DIRECT_POOL=2 VGC_DIRECT_GRID=1 VGC_BRIDGE_TRACE=1 VGC_BRIDGE_QUICK=1 VGC_BRIDGE_CUTS=64 VGC_QUAD=1 VGC_BRIDGE_WAIT_MS=535 VGC_BRIDGE_MARGIN_MS=75 taskset -c 0,2,4,6,8,10 node scripts/vgc-sided-bench/run.mjs --prepared "$input" --binary "$bin" --direct --depth 32 --workers 4 --rollouts 128 --seeds 0 --target-pp 10 --ms 1000 --runs 1 --out "$dir/out"
```

单独核验用 VGC_NEAR_SHARE=100、VGC_NEAR_VERIFY=1、VGC_QUAD_VERIFY=1 和 VGC_BRIDGE_WAIT_MS=1500（内部上限 1000），预算改为 20000，另选空输出目录。显式 CPU 对照在核验参数上设置 VGC_BRIDGE=off、VGC_BRIDGE_CUTS=12，预算 2600。构建、测试、性能运行分开进行。
