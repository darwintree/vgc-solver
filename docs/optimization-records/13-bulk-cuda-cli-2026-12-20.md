# 13-bulk 独立 CUDA 续表 CLI

**原生满 PP 冷启，1 秒预算，实测区间 [0, 0.4721262653]。** 原生配对复价与独立 JS 复价通过。进程内 970.97 ms，含启动和退出 1001.94 ms。根宽及外部墙钟未过目标。仅为单次并发环境诊断。

[小型复现包](data/13-bulk-cuda-cli-2026-12-20.tar.gz)延续[三轴最小值和查表设计](13-bulk-cuda-bridge-2026-12-20.md)。只改临时副本，支持原 vgc-sided 接口。包内含算法源码、独立构建脚本、两份原始报告与测试日志，不含编译产物或大表。

## 整局数据

工作区基于 600f027 加低 PP 前缀改动，源文件版本见 logs/source.txt。RTX 4090、WSL、CUDA 12.1.105、Rust 1.90、Node 24.20。绑定六核 0,2,4,6,8,10。原生深度 32，direct 实际 horizon 16，网格 12 层。workers 4 及 VGC_DIRECT_POOL=2，配对总计 6 个搜索线程。快速配置向满足准入的一侧调一个线程，为 P1 两个、P2 四个，另有一个同亲和集的后台 CUDA 提交线程。无预热，两种配置各一次，rollouts 参数 128、种子 0。全程整数安全界，未动用统计近似。

| 同一 CLI 的运行路径 | prepare ms | search ms | 根复核 ms | total ms | 进程墙钟 ms | P1 | P2 | 根宽 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 无设备，自动回退 | 0.079 | 972.16 | 0.060 | 972.46 | 977.04 | 0 | 0.464618 | 0.535382 |
| 宿主 CUDA | 0.043 | 970.71 | 0.067 | 970.97 | 1001.94 | 0 | 0.527874 | 0.472126 |

两次均由时间截止。P2 完成 12 层。P1 仅完成 3 和 6 层，未给正保证。两次根宽相差 0.063256，构图和精确前缀的实际预算也不同，不能将全部差值归因于 GPU。运行时由认可的原生上下文和状态决定准入，未读取局面 ID、原始输入散列或离线值表。benchmark 在搜索外校验输入绑定。JS 复价检查给定根矩阵、合法行动和每个对手回应，递归证明依靠算法重放。

P2 构图至 303.36 ms，允许等到搜索开始后 430 ms，随后即使没有表也继续。GPU 初始化 395.34 ms，设备分配与一次 16,640 字节上传 38.48 ms，计算与主机预触页重叠 85.30 ms，回读 202,897,292 字节 37.55 ms。CPU 在第 557.38 ms 可以查询，只有第 7 至 11 个续值层使用，707.42 ms 完成网格，808.76 ms 完成开局复价，余时做 focus。这里的阶段时间互有重叠。诊断日志见 logs/gpu/summary.json。

## 适用范围

沿用 direct 与 grid 准入，并从两侧槽位、速度次序、命中、PP、守住与伤害选择 H、S、A。动作编号在运行时从合法行中重新取得。确认两人和一人存活时所需的每个己方组合均可用。支持每招最多 32 个不同伤害，HP 容量和 12 回合资源条件见前文。S 守住正历史未知按 q=3。H 正历史按 [0, 1/3]。点值例外不和区间最小值混淆，零 HP 单独处理。

每次搜索单独持有结果，设备常量更新受进程内互斥锁保护。显存不足、驱动不可用、资源不符、占用冲突或构造失败时只用 CPU 已证价格。未完成的表不会发布。后台结束时等待线程退出，驱动长时间阻塞仍可能影响墙钟。求解器保持 forbid(unsafe_code)，CUDA FFI 隔离在独立后端库里。

- VGC_DIRECT_GRID=1 选择一级网格。VGC_BRIDGE=off 禁用设备。未设 VGC_BRIDGE_QUICK 时保留主树候选和分档。
- VGC_BRIDGE_QUICK=1 是可选启发式，适用时只保留快手 S 攻击 H 或守住、慢手 A 对各存活敌人选有效攻击。按原有候选中的普通伤害下限和命中选择。应用于四存活及 H 对 S+A。要求仍有不守住行，保留全部对手行动。该档不扩展低 PP 前缀。VGC_BRIDGE_CUTS 控制 H 轴含零上限，默认 12。启用快速档后设备失败也沿用同一 CPU 提议。
- VGC_BRIDGE_WAIT_MS 是可等待至搜索开始后多少毫秒，默认 0。VGC_BRIDGE_TRACE=1 输出分段诊断。500 ms 以下的剩余预算不申请设备。

## 构造与验证

按张量路线 DARWIN.md 的整数必要条件筛掉不可能改善的交点，S 再守只检查受影响的行，前七列最小值跨 H 守住次数复用。保留对每个新提议的全列 Q30 下取整复价。四版共享一次设备上传，对照 CPU 每版全部 445,833,024 个位置的价格相等。交错预热 1 次测 9 次，表内是 11 个实际需要的续值层的设备中位数，含三轴压缩，未含主机传输。

| 版本 | 求混合 ms | 全部设备工作 ms |
| --- | ---: | ---: |
| 0 原版 | 47.73 | 72.31 |
| 2 两列与交点筛选 | 35.90 | 60.79 |
| 3 复用禁 S 守住结果 | 30.67 | 56.43 |
| 4 复用普通列最小值 | 26.30 | 51.56 |

筛选时伤害数组容量 24。合成换位测试发现合法输入可有更多不同伤害，正式静态库和包内重建版扩至 32。正式版对照全部 565,864,992 个点值和区间值零差异，并另验历史及零边界路由。临时副本 25 个网格测试及 2 个需要真实输入的测试全部通过。仅原生临时副本实验，未改主树，未执行项目 npm 分片。

## 复现

准备好 release-iter 依赖、dist 与[原生输入](../benchmarking.md#按-hp-分档求完整双打根局)。在仓库根启动。构建阶段不访问 GPU。

```bash
repo=$PWD
input="$work/inputs/dev/13-bulk"
dir=$(mktemp -d)
job=$(mktemp -d)
tar xzf "$repo/docs/optimization-records/data/13-bulk-cuda-cli-2026-12-20.tar.gz" -C "$dir"
cd "$dir/cli"
sha256sum -c SHA256SUMS
python3 -B check.py
bash reproduce "$repo" "$job"
VGC_SUBGAMES_ROOT="$input" VGC_BRIDGE=off taskset -c 0,2,4,6,8,10 "$job/unit" solver::sided::direct::grid:: --test-threads 2 --ignored
cd "$repo"
node scripts/vgc-sided-verify.mjs "$input" "$dir/cli/logs/gpu/report-1.json" "$dir/cli/logs/cpu/report-1.json"
```

单次冷启动。诊断日志和原始证书在新目录下。宽预算可去掉快速档参数并调整 ms。

```bash
VGC_DIRECT_POOL=2 VGC_DIRECT_GRID=1 VGC_BRIDGE_TRACE=1 VGC_BRIDGE_QUICK=1 VGC_BRIDGE_CUTS=12 VGC_BRIDGE_WAIT_MS=430 taskset -c 0,2,4,6,8,10 node scripts/vgc-sided-bench/run.mjs --prepared "$input" --binary "$job/vgc-sided-bridge" --direct --depth 32 --workers 4 --rollouts 128 --seeds 0 --target-pp 10 --ms 1000 --runs 1 --out "$job/out"
```

独立校验程序 binding 可用上一阶段生成的 CPU 完整表，命令为 `"$job/binding" "$dir/cli/validate/rolls" "$table"`。四版设备比较程序为 `"$job/speed" "$table" <"$dir/cli/validate/rolls"`。两者为独立研究工具，正式 CLI 不依赖这些数据。
