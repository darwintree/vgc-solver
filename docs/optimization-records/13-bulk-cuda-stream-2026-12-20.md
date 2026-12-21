# 13-bulk 异步逐层交付与整局复价

**原生满 PP 一次冷启动，进程墙钟 961.72 ms，安全区间 [0.0000004012, 0.4563131484]，宽 0.4563127472。** 双侧均按时间截止，未达到 ≤0.10。未使用统计近似。[小型复现包](data/13-bulk-cuda-stream-2026-12-20.tar.gz)包含源码、独立构建和原始报告。

延续[独立 CLI](13-bulk-cuda-cli-2026-12-20.md)的准入、整数证明、候选和四存活搜索。每局一份 16,640 字节的伤害直方图，设备保留相邻两层。对每个 d 先求条件混合并对全部回应复价，再做正 HP 上 H 前缀、S 和 A 后缀最小值。0 始终独立。每层使用独立的压缩索引，每层同步回读成功后才一次性发布给 CPU。若预期层未就绪，查询不超过当前资源上限的最近短层。其守住和攻击 PP 上限均不增大。没有任何可用层时用原 CPU 保证。初始化失败、设备占用及未完成分支也可安全回退。

## 实测

| 路径 | prepare ms | search ms | 根复价 ms | total ms | 墙钟 ms | P1 | P2 | 根宽 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 无设备自动回退 | 0.044 | 934.20 | 0.097 | 934.54 | 939.21 | 0.0000004012 | 0.487229 | 0.512771 |
| RTX 4090 逐层 | 0.048 | 929.88 | 0.084 | 930.20 | 961.72 | 0.0000004012 | 0.543687 | 0.456313 |

- 2026-12-20，WSL，CUDA 12.1.105，Rust 1.90，Node 24.20，工作区基于 600f027 和低 PP 前缀修改。脚本 workers 4、VGC_DIRECT_POOL=2，实际 P1 两个、P2 四个搜索线程，另有同一亲和集的设备提交线程。深度 32，direct horizon 16，网格 12。种子 0，rollouts 参数 128。无预热，各 1 个样本。还有其他 CPU 任务，耗时仅作诊断。
- P2 构图至 247.48 ms。CUDA 初始化 243.28 ms、分配和上传 18.35 ms。第 1 层 267.90 ms 就绪，首轮 CPU 等待约 20.71 ms。第 11 层 342.25 ms 就绪。P2 定价第 1 至 11 层时已就绪的层数分别为 1、3、5、7、10、11、11、11、11、11、11。P2 网格至 460.87 ms，开局复价至 547.62 ms，余时 focus。P1 构图至 676.62 ms，只完成 10 层。
- 设备显式表空间由 1,925,762,872 降至 851,527,192 字节，不含驱动上下文。回读总量仍为 202,897,292 字节。先前整表一次回传只赶上最后五层。两次 CUDA 初始化本身相差约 152 ms，整局差异还包含主机竞争、可用搜索时间和退出预留变化。
- 独立设备校验先于整局计量。对照 CPU 的 282,932,496 个位置共 565,864,992 个点值与区间值相等。1,799 个点值高于区间最小值的例外均保留。临时源副本中 26 个网格测试及 2 个原生输入测试通过。JS 独立核对 ABI 和每个根回应，不能替代递归证明。未合入主树，未运行全项目 npm 测试。

## 复现

按[独立 CLI](13-bulk-cuda-cli-2026-12-20.md)准备 release-iter 依赖、dist 和原生输入。VGC_BRIDGE_MARGIN_MS=75 在原 1000 ms 预算内预留 75 ms 用于收尾，减少含进程退出的超时。这个预留无法约束异常驱动阻塞。VGC_BRIDGE_WAIT_MS=430 只限制开始定价前的首次等待，计算与构图并行。

```bash
repo=$PWD
input="$work/inputs/dev/13-bulk"
dir=$(mktemp -d)
job=$(mktemp -d)
tar xzf "$repo/docs/optimization-records/data/13-bulk-cuda-stream-2026-12-20.tar.gz" -C "$dir"
cd "$dir/stream"
sha256sum -c SHA256SUMS
python3 -B check.py
bash reproduce "$repo" "$job"
VGC_SUBGAMES_ROOT="$input" VGC_BRIDGE=off taskset -c 0,2,4,6,8,10 "$job/unit" solver::sided::direct::grid:: --test-threads 2 --ignored
cd "$repo"
node scripts/vgc-sided-verify.mjs "$input" "$dir/stream/logs/gpu/report-1.json" "$dir/stream/logs/cpu/report-1.json"
VGC_DIRECT_POOL=2 VGC_DIRECT_GRID=1 VGC_BRIDGE_TRACE=1 VGC_BRIDGE_QUICK=1 VGC_BRIDGE_CUTS=12 VGC_BRIDGE_WAIT_MS=430 VGC_BRIDGE_MARGIN_MS=75 taskset -c 0,2,4,6,8,10 node scripts/vgc-sided-bench/run.mjs --prepared "$input" --binary "$job/vgc-sided-bridge" --direct --depth 32 --workers 4 --rollouts 128 --seeds 0 --target-pp 10 --ms 1000 --runs 1 --out "$job/out"
```

单独校验的命令为 `"$job/binding" "$dir/stream/validate/rolls" "$table"`。其中 table 是连守实验生成的完整 CPU 表。正式 CLI 不读该表。输入 ID、散列和测量日志均不参与求解。
