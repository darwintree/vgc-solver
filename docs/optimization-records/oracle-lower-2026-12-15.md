# VGC oracle 下界调度与规范化开销

2026-12-15，基线为 `17c9bcc` 上已有的 v8 工作区。Darwin arm64，Node v25.8.1，native，`2698386833_r3` 回放原生剩余 PP。各配置均为单次冷启动，无预热。原 8 线程日志 prepare/search/total 为 209.7/159284.0/305084.3 ms，未收敛。56 份预览共 437,881 个可玩叶。原日志没有细分 145.8 s 的非搜索时间。

## 单格归因

在仓库根目录用 `node --input-type=module` 运行以下代码。各阶段用 `performance.now()` 计时，文件写入和子进程统计分别包裹同步 fs 写入与 `spawnSync`。无搜索 worker，未推进求解。

```js
import {mkdtempSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {loadReplayCase} from './scripts/vgc-endgame-bench.mjs';
import {prepare, createState} from './experiments/vgc-oracle/native-state.mjs';
import {CheckpointStore, LedgerGraph} from './experiments/vgc-oracle/checkpoint.mjs';
import {decompose} from './experiments/vgc-oracle/recursive.mjs';
const start = performance.now();
const p = prepare(loadReplayCase('2698386833_r3')), graph = new LedgerGraph(createState(p));
graph.store = new CheckpointStore(mkdtempSync(join(tmpdir(), 'oracle-profile-')));
const ready = performance.now();
decompose(graph, p, graph.root, 7, 25, 8);
const opened = performance.now();
graph.store.save(graph);
console.log({prepare: ready - start, edge: opened - ready, search: 0, total: performance.now() - start});
```

| ms | prepare | search | total | 展开 | 写入 | inspector | 预览压缩与保存 | solveFull | 最终保存 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 原版 | 38 | 0 | 7831 | 7741 | 2749 | 3099 | 538 | 14 | 52 |
| 复用 512 个文件 | 37 | 0 | 3716 | 3638 | 153 | 1644 | 528 | 14 | 40 |

子项有重叠。复用打开的文件，定点覆盖并截短，启动次数从 322 降至 81。尝试 1024 个文件耗时 3810 ms，故保留 512。两者均未达到诊断时试设的单格 3500 ms。逐项核对全部 41,097 个有序键、规范身份、原始状态字节、条件概率树和投影摘要一致。原 v8 的 491 个状态可恢复，内存中扩宽该格后通过细化校验和根审计。

## 下界调度

按[调度规则](../../experiments/vgc-oracle/README.md)优先补强行缺列，直接探测后再开格。已知规范键免费接入，初期偏向对手减员，随后增加按质量选取的比例。调度不改变条件权重、未知质量的最坏界或祖先保护。

```sh
node experiments/vgc-oracle/run.mjs --mode recursive --cases 2698386833_r3 --continuous --side lower --threads 8 --batch-mib 3584 --max-depth 4 --max-raw-leaves 65536 --budget-ms 30000 --save-every-s 30 --checkpoint "$(mktemp -d)"
```

prepare/search/total 为 52.5/26748.2/30223.9 ms，分数区间 [0.270%, 100%]，未收敛，审计零异常。7 条根边有 6 条在首行，首行覆盖 80/80 列。六格唯一的 3v2 后继共享同一键。另有 31 个 3v3 和 24 个 2v3。预算与原日志不同，不能据此推算五分钟收益。
