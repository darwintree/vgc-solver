# Route 1：Apple Metal GPU Rollout 热力图与近似纳什无损排序先验

- **日期**：2026-12-10
- **环境**：Apple M2 Pro（16-core Metal 4 GPU，Unified Memory），Node.js v25.8.1，`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`
- **验收口径**：VGC `<= 3v3` 残局 20 局（`rem=2`，`--max-ms 3000`，`--tol 0.04`，`engine=compact`，`workers=0`，原生满 PP / 录像重建 PP）

## 1. 目标与无损正确性依据

将已编译的 Apple Metal GPU 双打 rollout 评估器（`GpuDoublesRolloutOracle`）与 GPU PCFR+ 近似零和求解器（`GpuMatrixGameSolver`）接入 `BoundedSolver`，作为 **100% 无损的排序先验**（opt-in `gpuOrderingPrior: true`，默认 `false`）：

- **绝不修改安全区间与矩阵真值**：所有未展开格继续保持 `[-1, 1]`，`lowerMatrix`/`upperMatrix` 与 FP64 安全验证逻辑不变（符合引理 `L1`、`L4`、`L5`、`L8.1`）。
- **接入点**：
  1. `BoundedAdapter.getOrderingPrior?`（`src/bounded/types.ts`）与 `createEngineBoundedAdapter(..., {gpuOrderingPrior})`（`src/engine/adapter.ts`，模块级单例复用 Metal PSO，无 Metal 环境优雅回退 `null`）。
  2. `solveMatrixFast`（`src/bounded/matrix-fast.ts`）：在精确平局（`<= 1e-12`）的 `bestRow`/`bestCol`/`brRow`/`brCol` 中使用 `rowPrior`/`colPrior`（`0.03` 噪声容差）打破平局，按引理 `L1` 不改变精确矩阵博弈值。
  3. `selectFrontier`（`src/bounded/frontier-selector.ts`）：
     - 平坦 `[-1, 1]` 根节点方向选择依据 `prior.value` 偏向优势方（保留 1/4 反向轮换防误导）；
     - `lowerProof`/`upperProof` 行列平局以 `rowPrior`/`colPrior`（`0.03` 容差）打破；
     - 选中行/列内部的格选择区分**真反制威胁**（相对 `prior.value` 与当前界）与**优势必胜证明**（先打快终结非拖延格，避免先钻深层 `Protect, Protect` 子树触发 `colOpaqueProbes` 放弃）；
     - `joint` 支持度及零分回退平局按 `(p1Strategy + 1e-3) * (p2Strategy + 1e-3)` 打破。

## 2. 诊断与迭代过程（算法工程证据）

在实测 20 局 VGC `rem=2` 局面过程中，逐轮定位并修复了四类关键问题：

1. **原 GPU rollout 内核机制缺陷**（`src/gpu/doubles-rollout-gpu.ts`）：
   - 修复攻击队友动作（`-1`/`-2`）被错误重定向到对手 0 号槽的 bug，并补齐 `allAdjacent` 群体招式对队友的溅射伤害；
   - 补齐 Mega 进化面板/属性/特性叠加、`Weather Ball`、`Expanding Force`（超场群攻 + 1.5×）、`Grassy Glide`（草场 +1 优先度）、`-ate`/`Liquid Voice`、`No Guard`、暴风雪/打雷/暴风天气必中、属性强化道具与常见增伤特性（零 GPU 运行开销，在打包阶段折叠入 `effBp`）、超场防先制、准确属性强化掩码（修复 `Coil` 误加特攻）以及 `Electro Shot`/`Solar Beam` 两回合蓄力折算。
2. **方差消除 — 公共随机数（CRN）与分层采样**：
   - 原内核每格使用独立随机种子（`seed ^ gid * ...`），导致同一 `Protect, Protect` 后继在不同列估分相差 `0.68`（如 `2698386833` 把 `Col[0] Ice Beam +1, Brave Bird +2` 排到 `Hypnosis` 之后）；
   - 改为每轮 rollout 共享同一随机种子（CRN）+ 首回合分层伤害/命中分位数（含状态招式）+ 回合数轻折扣（`1.0 - 0.04 * turnsUsed`，让 1 回合快杀严格优于多回合拖延）后，`2698386833` 将 `Col[0]` 准确排至第 1 名，3 秒残差宽度从 `0.3074` 压缩至 `0.1330`（**-56.7%**）。
3. **节点触发策略 A/B（仅根 vs 预算化子节点）**：
   - 全量子节点（`419 calls / 2221.4 ms`）：同步派发开销过高，导致 `2698512543` 退化为超时（`10/20`）；
   - 严格 2% 预算子节点（`90 calls / 684.9 ms`）：`totalSearchMs = 30.66s`，`2v2 avgWidth = 0.8682`；
   - **仅根节点触发**（`area >= 250` 或满 12 格触发，共 `19 calls / 227.1 ms`，占比 `< 0.75%`）：`totalSearchMs = 30.58s`，`2v2 avgWidth = 0.8115`，全面优于子节点方案，最终采纳。

## 3. A/B 基准结果

复现命令（先 `npm run build && npm run build:metal`）：

```bash
node scripts/vgc-endgame-bench.mjs --rem 2 --max-ms 3000
node scripts/vgc-endgame-bench.mjs --rem 2 --max-ms 3000 --gpu-prior
```

### 按局面形态汇总（20 局，`rem=2`，`3000 ms`，`tol=0.04`）

| 形态 | 收敛数（基线 → GPU） | 基线 avgWidth / avgSearchMs | GPU 先验 avgWidth / avgSearchMs | 变化 |
| :--- | :---: | :--- | :--- | :--- |
| `1v2` | `3/3 → 3/3` | `0.0133` / `255.9 ms` | `0.0133` / **`201.1 ms`** | 搜索耗时 **-21.4%** |
| `1v3` | `1/1 → 1/1` | `0.0000` / `1.3 ms` | `0.0000` / `6.8 ms` | 单次 5ms GPU 派发 |
| `2v1` | `2/3 → 2/3` | `0.6671` / `1023.2 ms` | **`0.4933`** / `1025.7 ms` | 宽度 **-26.1%** |
| `2v2` | `2/5 → 2/5` | `0.9436` / `2357.9 ms` | **`0.8115`** / **`2350.3 ms`** | 宽度 **-14.0%** |
| `2v3` | `0/2 → 0/2` | `0.3603` / `3000.8 ms` | **`0.2964`** / `3000.5 ms` | 宽度 **-17.7%** |
| `3v1` | `3/3 → 3/3` | `0.0368` / `33.3 ms` | `0.0368` / `45.1 ms` | 均 `< 65 ms` |
| `3v2` | `0/2 → 0/2` | `1.9402` / `3002.4 ms` | **`1.8850`** / `3000.8 ms` | 宽度 **-2.8%** |
| `3v3` | `0/1 → 0/1` | `2.0000` / `3000.6 ms` | `2.0000` / `3000.8 ms` | 持平 |
| **总计** | **`11/20 → 11/20`** | `totalSearchMs = 30.73 s` | **`totalSearchMs = 30.58 s`**（`19 calls / 227.1 ms`） | 全形态宽度改善或持平 |

### 重点单局变化

- `2698386833`（`2v3`, `64×80`）：宽度 `0.3074 → 0.1330`（**-56.7%**，`[-1.0000, -0.8670]`）
- `2700945124`（`1v2`, `5×56`）：收敛耗时 `764.8 ms → 589.4 ms`（**-22.9%**，展开格 `5864 → 4532`）
- `2700441321`（`2v1`, `49×6`）：宽度 `1.9737 → 1.4517`（**-26.4%**）
- `2700388082`（`2v2`, `80×100`）：宽度 `1.9645 → 1.5138`（**-22.9%**，展开格 `14269 → 26380`）
- `2699726408`（`2v2`, `100×96`）：宽度 `1.9968 → 1.7870`（**-10.5%**，上界从 `1.0000` 降至 `0.7879`）
- `2698512543`（`2v2`, `72×120`）：收敛耗时 `2721.5 ms → 2562.2 ms`（**-5.9%**，展开格 `18773 → 17248`）
- 轻度退化：`2700284144`（`65.6 ms → 186.2 ms`，仍收敛）、`2701260993`（宽度 `0.4132 → 0.4598`）。

## 4. 适用边界与未解决项

- **适用边界**：仅作用于 `m * n > 25`（且 `m, n <= 256`、每方 `<= 4` 精灵）的 turn 阶段节点；1v1（`4×4 = 16`）自动跳过，零额外开销；无 Metal 环境自动降级为 `null`。
- **尚未解决**：3 秒内收敛数保持 `11/20`（未新增收敛局）。剩余 9 局未收敛的根本瓶颈已不再是根节点单次排序，而是深层多回合状态转移与 CPU 单线程 V8 求解吞吐（详见路线 2 / 路线 3）。
