# Rust 求解器 Auto 前沿子节点策略与 Joint 定向盒分裂修复

- **日期**：2026-12-13
- **代码基线**：`1472a01`（`main`，Round 4 之后）
- **环境**：macOS（Apple M2 Pro），Node.js 24+，Rust `vgc_core` release 构建（零 `unsafe`、零新增依赖），`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`

## 1. 瓶颈诊断与消融证伪

1. **`2700441321`（`2v1`）`1v1 Kingambit` 1-HP 断崖定位**：
   - 将 `2700441321` 的核心 `1v1` 子局面（`Kingambit 175/175` vs `Kingambit hp2`）逐档扫描后，发现 `hp2 = 65..71` 在默认 `selectionPolicy: 'auto'` 下 1T 400 ms 骤降至 `[-0.7335, 1.0000]`，而 `hp2 = 72` 为 `[0.9055, 1.0000]`，且 `selectionPolicy: 'security'` 在 `hp2 = 71` 同样达到 `[0.9045, 1.0000]`（Native 与 TS-compact 均存在同一断崖）。
   - 根因在 `frontier/descend.rs`：
     - 小矩阵根节点（`!root_is_large_matrix`）在暂态混合时置 `scratch.auto_joint = true`，随后对所有小矩阵子节点盲目继承 `Joint`（不调用 `local_policy`）；当纯策略子节点出现 `upper_val < 1.0` 时，`joint::node_strategies` 改用近乎平坦上界矩阵的任意 `upper_solution.p1`，彻底饿死主行与守住收缩。
     - 当根节点在 `Auto` 下选中 `Joint` 时，`if at_root && node_policy == Security` 跳过 `proof.lower` 初始化，导致后续切回 `Security` 的大子节点永远以默认的 `proof.lower = false`（`Upper`）错误方向搜索。
     - `Joint` 模式下盒分裂固定传 `SplitTarget::Any`，废除了 Round 4 的单边 `SurviveSelf` 保护，且在单边平界节点（如 `[0.76, 1.00]`）仍以 50/50 交替探测无用角点。
2. **明确证伪并回退的两项候选**：
   - **解除 `focus_side`（`bound.width() <= 0.25`）以试图压低 `2700441321` 上界**：实测 `1v1 Kingambit 175 vs 70` 本身真实值约 `[0.914, 0.965]`（对手存在 ~3–4% 剑舞要害翻盘），8T 需 4 s 才收至 `w=0.0509`；在 `policy.rs` 中放宽 `focus_side` 既未让 `2700441321` 在 3 s 内收敛，又使 `V* = +1.0` 的真必胜局 `2700392806`（`rem=3`）与 `2701017094` 浪费 25% 算力探上界。已完全回退。
   - **对大矩阵根（`root_is_large_matrix == true`）的小子节点无条件调用 `local_policy`**：实测使 `2700392806`（`rem=3`）从基线 5/5 收敛（`114–435 ms`，中位 `210 ms`）退化为仅 1–2/5 收敛（`2,157–3,001 ms`），因为剥夺了奇数工作线程在 `1v1` 子树保持 `Joint` 探索的多样性。将 `local_policy` 精确限定在 `is_large || (scratch.auto_joint && !config.root_is_large_matrix)` 后，`2700392806`（`rem=3`）恢复 **5/5 收敛（`201–581 ms`，中位 `237.8 ms`）**。

## 2. 本轮落地改动（纯前沿调度，100% 严格 sound、零 `unsafe`）

- `native/vgc-core/src/solver/frontier/descend.rs`：
  1. 对 `is_large || (scratch.auto_joint && !config.root_is_large_matrix)` 的子节点调用 `local_policy(&matrix)`（统一 `mixed_eps = 1e-3`），消除小矩阵根下的纯策略子节点被 `auto_joint` 污染的问题，同时完整保留大矩阵根 8T 奇偶线程的 `Security` / `Joint` 协作多样性。
  2. 在 `at_root && (node_policy == Security || config.selection_policy == Auto)` 时始终初始化 `proof.lower = choose_direction(...)`，避免后继 `Security` 子节点继承默认的 `false`。
  3. `Joint` 模式下对单边平界节点将 `prefer_lower` 设为 3/4 偏向活跃端（双边均非平界仍保持 50/50），并统一按 `prefer_lower` 传递定向 `SplitTarget::Lower` / `SplitTarget::Upper`（不再传 `SplitTarget::Any`）。
- `native/vgc-core/src/solver/frontier/tests_descend.rs`：新增单测覆盖小矩阵根纯子节点逃逸 `auto_joint`、根方向初始化及 `Joint` 单边定向盒分裂。

## 3. 性能测量与对照结果

### 3.1 `1v1 Kingambit` 断崖消除对照（1T、`400 ms`、`tol=0.01`、`selectionPolicy='auto'`）

| 子局面（`175` vs `hp2`） | Round 4 (`1472a01`) | 本轮 |
| --- | ---: | ---: |
| `hp2 = 65` | `[-0.7237, 0.9981]` | **`[0.9054, 1.0000]`** |
| `hp2 = 70` | `[-0.7335, 1.0000]` | **`[0.9045, 1.0000]`** |
| `hp2 = 71` | `[-0.7335, 1.0000]` | **`[0.9045, 1.0000]`** |
| `hp2 = 72` | `[0.9055, 1.0000]` | `[0.9055, 1.0000]` |

### 3.2 全量 `Native-8T`（`3000 ms`，`tol=0.04`，独立冷测、原生满 PP）

复现命令：

```bash
node scripts/vgc-endgame-bench.mjs --rem 2 --max-ms 3000 --tol 0.04 --engine native --threads 8
node scripts/vgc-endgame-bench.mjs --rem 3 --max-ms 3000 --tol 0.04 --engine native --threads 8
```

| 数据集 | 版本 | 收敛 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | `signCert` | `prepare` | `search` | `total` | `maxOverhead` |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `rem=2`（20 局） | Round 4 (`1472a01`) | 12/20 | 14.0% | 14 | 15 | 17 | 17/20 | 0.0 ms | 26.33 s | 26.43 s | 17 ms |
| `rem=2`（20 局） | 本轮 | **12/20** | 14.2% | 13 | **16** | 17 | 17/20 | 0.0 ms | **25.78 s** | **25.86 s** | 22 ms |
| `rem=3`（17 局） | Round 4 (`1472a01`) | 6/17 | 37.1% | 6 | 7 | 9 | 10/17 | 0.0 ms | 34.84 s | 34.96 s | 42 ms |
| `rem=3`（17 局） | 本轮 | **6/17** | 37.5% | **7** | 7 | 8 | **12/17** | 0.0 ms | 35.40 s | 35.51 s | 28 ms |

代表性单局变化：
- `rem=2`：`2702195166`（`2v2`）收敛提速至 **`1,218.8 ms`**（前轮 `1,596.8 ms`）；`2698512543`（`2v2`）收敛提速至 **`324.1 ms`**（前轮 `485.3 ms`）；`2699726408`（`2v2`）宽度 **`1.5468 → 1.1100`**（`-28.2%`，`199.3k` 格）；`2698386833`（`2v3`）宽度 `0.2717 → 0.2393`（`165.8k` 格）；`2700995275`（`3v2`）宽度 `0.2352 → 0.2027`；`totalSearchMs` 降至 **`25.78 s`** 历史新低，`wr<=12.5%` 达 **16/20**。
- `rem=3`：**`signCert` 创历史新高 `12/17`**（`2699182484` `3v2` `[0.0229, 1.0000]` 与 `2701260993` `2v3` `[-1.0000, -0.0704]` 新晋符号认证）；`2700284144`（`3v2`）宽度 `0.4437 → 0.3710`、`2700388082`（`2v2`）宽度 `1.2967 → 1.0865`、`2700441321`（`2v1`）宽度 `0.1026 → 0.0926`；`2700392806`（`2v1`）5 连测全部收敛（`201–581 ms`，中位 `237.8 ms`）。

## 4. 验证记录

- `cd native/vgc-core && cargo clippy --offline --all-targets -- -D warnings && cargo test --offline`：0 警告，**164/164** 通过。
- `npm run typecheck && npm run build && npm run engine:coverage:strict`：通过（`0` 语义差异）。
- `npm run test:engine`（118/118）+ `npm run test:native`（231/231）+ `npm run test:async`（20/20）= **533/533** 通过，0 失败。
- 所有改动/新增 Rust 文件均 `<= 461` 行，零 `unsafe`。

## 5. 尚未解决的问题

- `2700441321`（`2v1`）：已实测确认其核心 `1v1 Kingambit 175 vs 70` 真值落在 `[0.914, 0.965]`，3 s 内单靠推高 `L` 无法收敛至 `tol=0.04`，需在保持 `V*=1.0` 必胜局不退化的前提下更高效压低 `U`（`49` 行上界扫描）。
- `2699726408`、`2700388082`、`3v3` 的 8T 调度方差仍较明显，且 `2700995275`（`3v2`）在 `0.20` 附近波动（单次运行可在 `2.78 s` 收敛，仍有调度方差）。
