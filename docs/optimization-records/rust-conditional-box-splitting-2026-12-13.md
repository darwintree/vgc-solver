# Rust 求解器条件单调盒降拆与 Fairy Aura 精确判定优化

- **日期**：2026-12-13
- **代码基线**：`2d1e7fb`（`main`，Round 3 之后）
- **环境**：macOS（Apple M2 Pro），Node.js 24+，Rust `vgc_core` release 构建（零 `unsafe`、零新增依赖），`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`

## 1. 瓶颈诊断（逐精灵与逐原因 `boxSplits` 归因）

在 Round 3 压平哈希、锁竞争与终结/分支合并内存分配后，对高 `boxSplits` 残局（1T 2 s）做逐轴、逐原因归因，定位到三类非必要分裂浪费：

1. **违规盒永久降级（`downgrade_axis`）吞噬高 HP 单调区间**：
   - `2700995275`（`3v2`）2 s 1T 的 `4,916` 次分裂中，`survive_viol`（`2,076`）+ `nocond_down`（`2,157`）合计占 **86.1%**（`4,233 / 4,916`）；`2698386833`（`2v3`）中占 **63.5%**（`1,460 / 2,300`）。
   - 对 `SurviveSelf`（己方侧下界、对手侧上界），角点始终取最低 HP `entries[0]`（最易被击倒的档位）。一旦 `entries[0]` 在证明中倒下，原实现将剩余 12 档全部永久标为 `no_lower_cond = true` / `no_upper_cond = true`，即使更高 HP 的 `[h_mid..h_15]` 可以存活并折叠为单次证明，也被迫逐档拆成 16 个具体状态。
   - 对 `NoDrainOpp` 的吸血违规（角点取最高 HP `entries[len - 1]`）同理：更低 HP 子区间可能无需吸血招式即可击倒，却被永久降级。
2. **粗粒度 `ViolatedSide` 误伤无辜兄弟轴**：
   - 原 `violated_side` 将违规压扁成 `{None, Lower, Upper, Both}`，丢失具体触发违规的 `faint_mask` 位与 `drain` 标记。当盒内同时存在两条条件轴（如 `Archaludon` + `Golisopod-Mega`，或 `SurviveSelf` + `NoDrainOpp`）且仅其中一条违规时，另一条未违规轴也被拉入多轴 `blk2` 分裂并被降级。
3. **`Fairy Aura` 无条件阻断**：
   - `analyzer_hp.rs` 对存活队友数 `> 1` 的 `Fairy Aura` 精灵无条件标为 `SurviveSelf`（阻断上界 / 下界一侧）。在 `2698386833`（`2v3`，P1 `Floette-Mega`）与 `2704565612`（`rem=3`，P2 `Floette-Mega`）中，场上其他所有存活精灵均无妖精系或动态属性招式，且 `Floette-Mega` 存活与否不会影响其他任何精灵的伤害，却因此触发数百次 `survive_wrong_side` 分裂。

## 2. 本轮落地改动（100% 严格等价 / Sound、零 `unsafe`）

1. **`Fairy Aura` 精确存活招式判定**（`native/vgc-core/src/solver/signatures/{analyzer.rs, analyzer_hp.rs}`）：
   - 静态预计算每只精灵的 `can_deal_fairy_damage`：仅当其拥有妖精系非变化招式、动态属性招式（`opt_flags & (1 << 5)`）、`Pixilate` + 一般系攻击招式、或招式复制/变身机制（`Copycat` / `SleepTalk` / `Instruct` / `Transform` / `Imposter`）时置真。
   - `classify_general` 仅在存在**其他**存活精灵满足 `can_deal_fairy_damage` 时才因 `Fairy Aura` 置 `SurviveSelf`；该条件随对战进程中相关精灵倒下动态解除。
2. **逐轴精确违规追踪 `ViolationInfo`**（`native/vgc-core/src/solver/signatures/{box_outcome.rs, box_split.rs, mod.rs}`、`search/ops.rs`）：
   - 将粗粒度 `ViolatedSide` 升级为 `ViolationInfo { lo_faint, lo_drain, hi_faint, hi_drain }`，在 `split_with_violation` 中按每条轴自身的位掩码/吸血条件精确判定违规，完全保留未违规兄弟轴的 16 档 HP 折叠。
3. **违规角点剥离与不降级连续二分**（`native/vgc-core/src/solver/signatures/box_split.rs`，同步从 `box_outcome.rs` 拆出独立模块控制文件长度）：
   - 对仅因角点违规而阻断的条件轴，直接剥离已在 TT 求解过的违规端点（`no_faint` 剥 `entries[0]`、`no_drain` 剥 `entries[len - 1]`），并将剩余连续区间二分且**不设置** `no_lower_cond` / `no_upper_cond`；每个子盒长度严格递减且角点严格更新，保证有限步终止与 100% 区间健全性（由 `box_side` 对新角点动态核验）。
   - 为避免全部 HP 均违规（Case B）时分裂次数膨胀，对 `len <= 4` 直接单次展开全部单点，并在近违规半区 `<= 3` 时直接展开单点（最坏 16 档分裂数从 11 次压至 5 次，同时保留 Case A 的对数级高 HP 折叠）。

## 3. 性能测量与对照结果

复现命令（独立运行，原生满 PP，冷测无预热，`maxSearchMs=3000`，`tol=0.04`，`backend=sync/native`）：

```bash
node scripts/vgc-endgame-bench.mjs --rem 2 --max-ms 3000 --tol 0.04 --engine native --threads 8
node scripts/vgc-endgame-bench.mjs --rem 3 --max-ms 3000 --tol 0.04 --engine native --threads 8
```

### 3.1 确定性 1T（`3000 ms`，`tol=0.04`）锚点对照（Round 3 基线 `2d1e7fb` → 本轮）

| 局面（形态） | 节点数 | 展开格数 | 盒分裂数 | 区间宽度 |
| --- | ---: | ---: | ---: | ---: |
| `2700995275`（`rem=2`, `3v2`） | `7,394` | `28,113` | `11,455` | **`0.1603`**（`[0.8397, 1.0000]`） |
| `2698386833`（`rem=2`, `2v3`） | `9,953` | `59,239` | **`1,912`** | **`0.2349`**（`[-1.0000, -0.7651]`） |
| `2699726408`（`rem=2`, `2v2`） | `9,250` | `102,159` | **`763`** | `1.7178`（`[-0.7442, 0.9737]`） |
| `2700388082`（`rem=2`, `2v2`） | `16,192 → 16,050` | `113,722 → 114,966` | `310` | **`1.5645 → 1.3526`**（**-13.5%**） |
| `2702195166`（`rem=2`, `2v2`） | `7,984 → 8,309`（+4.1%） | `88,450 → 91,664`（+3.6%） | `244` | `0.3426 → 0.3424` |

### 3.2 全量 `Native-8T`（`3000 ms`，`tol=0.04`）

| 数据集 | 版本 | 收敛 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | `signCert` | `prepare` | `search` | `total` | `maxOverhead` |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `rem=2`（20 局） | Round 3 (`2d1e7fb`) | 11/20 | 15.7% | 13 | 14 | 16 | 17/20 | 0.0 ms | 27.55 s | 27.63 s | 14 ms |
| `rem=2`（20 局） | 本轮 | **12/20** | **14.0%** | **14** | **15** | **17** | 17/20 | 0.0 ms | **26.33 s** | **26.43 s** | 17 ms |
| `rem=3`（17 局） | Round 3 (`2d1e7fb`) | 6/17 | 37.2% | 7 | 7 | 8 | 10/17 | 0.0 ms | 35.63 s | 35.74 s | 35 ms |
| `rem=3`（17 局） | 本轮 | 6/17 | **37.1%** | 6 | 7 | **9** | 10/17 | 0.0 ms | **34.84 s** | **34.96 s** | 42 ms |

代表性单局亮点：
- `rem=2`：`2702195166`（`2v2`）在 **`1,596.8 ms`** 收敛（`[-0.7917, -0.7520]`，`w=0.0397`）；`2700388082`（`2v2`）宽度降至 **`1.0171`**（`[-0.3648, 0.6523]`，`173.6k` 格）；`2698386833`（`2v3`）展开格数达 **`148,781`**；`2699726408`（`2v2`）`155.0k` 格（`[-0.7572, 0.7896]`）；`3v1` 平均收敛 `10.3 ms`。
- `rem=3`：**全部 3 局 `3v3` 首次在 3 s 内同时突破 `[-1.0000, 1.0000]`**（`2698386833` `[-1.0000, 0.6166]` / `136.9k` 格、`2698512543` `[-1.0000, 0.8577]`、`2701004931` `[-1.0000, 0.8928]` / `120.0k` 格，`3v3` 平均宽度 `2.0000 → 1.7890`）；`2700392806`（`2v1`）收敛提速至 **`206.3 ms`**（`278.8 → 206.3 ms`）；`2701017094`（`3v2` `80×120`）`1,578.3 ms` 收敛。

## 4. 验证记录

- `cd native/vgc-core && cargo clippy --offline --all-targets -- -D warnings && cargo test --offline`：0 警告，**162/162** 通过（新增 `tests_box_split.rs` 覆盖 `Fairy Aura` 敌友招式/Pixilate/Copycat/倒下动态切换、逐轴违规保留未违规兄弟轴与 `NoDrainOpp` 高端剥离、`len<=4` 单次展开）。
- `npm run typecheck && npm run build && npm run engine:coverage:strict`：通过（`424/424` 种族、`80/80` Mega、`178/178` 道具、`237/237` 特性、`525/525` 招式，`0` 语义差异）。
- `npm run test:engine`（118/118）+ `npm run test:native`（231/231）+ `npm run test:async`（20/20）= **531/531** 通过，0 失败。
- 所有新增/修改的 Rust 源码与测试文件均 `<= 575` 行（上限 650 行），求解器与哈希路径零 `unsafe`。

## 5. 尚未解决的问题

- `2700995275`（`3v2`）与 `2698386833`（`2v3`）在 `SurviveSelf` 角点证明中，即使小概率击中要害（`1/24` crit）导致己方精灵倒下，也会将整个子树的 `lower_faint_mask` / `upper_faint_mask` 污染从而使盒角点失效（即便忽略该 `1/24` 分支仍可保留 `+0.9167` 的干净界）；后续可验证在 `compute_cell_bounds` / `SeqlockBound` 中引入双轨或条件干净界是否划算。
- `2700441321`（`2v1`）仍受 `Kingambit` 低 PP（`8 PP`）下的 `max_safe_streak` 保护收缩深度上限与 `Swords Dance` 3HKO 循环限制（8T `[0.9048, 1.0000]`）。
- `2699726408`、`2700388082` 等深层混合均衡 `2v2` 与 `3v3` 的剩余宽度主要来自多回合双边混合支撑规模与多轴永久阻断（`Sitrus Berry` + `alive_bench > 0`）。
