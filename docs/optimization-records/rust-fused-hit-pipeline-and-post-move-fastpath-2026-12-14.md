# Rust 模拟器单次命中流水线融合与零分配后置快路径优化（2026-12-14）

## 基线与目标

- **代码基线**：`84bffa1`（`main`，Round 13 增量单调回溯、稀疏支撑缓存与扁平边界快路径优化）
- **环境与依赖**：Apple Silicon M2 Pro（8 线程），Node.js v25.8.1，Rust release `native/vgc-core`，`@pkmn/sim@0.11.2` / `@pkmn/mods@0.11.2`
- **硬约束**：`solver/` 与 `state/hash.rs` 零 `unsafe`（`#![forbid(unsafe_code)]`）、零新增 Cargo 依赖、严格保持与 `@pkmn/mods/champions` 100% 规则等价与 `[L, U]` 证书健全性
- **目标**：消除 Round 13 采样暴露的模拟层新第一热点——单次命中与招式后置阶段反复分配临时 `Vec<WorkingBranch>` 并反复搬运 500 B 分支状态（`_platform_memmove` `1,065`、`_xzm_xzone_malloc_tiny` `786`、`execute_single_hit_on_target` `418`、`apply_cursed_body` `50`、`execute_damaging_targets`），并实测消融 `PokemonState::eq` 的字宽打包方案。

## 瓶颈证据

对 Round 13 5s 8T CPU 采样（`2699726408`）按调用栈归因 `_platform_memmove`（`1,065`）与 `_xzm_xzone_malloc_tiny`（`786`），暴露出极度集中的模拟热路径浪费：

1. **`execute_single_hit_on_target` 每次普通命中执行 12–15 次堆分配与 15–20 次 500 B `memmove`**
   - 阶段 1–4 依次分配 `after_disguise`、`need_damage`、`after_thresh`、`sub: SmallVec`、`after_crit`、`after_damage`、`target_branches`（`Vec::with_capacity(4)` = 2 KB）7 个中间容器，将每条 `WorkingBranch` 逐阶段整块搬运 5 次以上；
   - `run_surviving_hit_triggers` 无条件构造 `vec![b]`，再经 `apply_cursed_body`（未先判 `CURSED_BODY` 即分配 `Vec` 并扫描 `AROMA_VEIL`）、`after_sitrus`（未先判 Sitrus/Oran Berry 即分配 2 个 `Vec`）、`apply_secondaries`（未先判 `mv.secondaries.is_empty()` 即分配 2 个 `Vec`）连续搬运；
   - KO 路径无条件构造 `vec![ko_b]` 经 `apply_contact_punish` 与 `apply_cursed_body`。
2. **`execute_damaging_targets` 后置阶段对每条分支无条件 `let mut post = vec![mb]`**
   - 即使无 `CrashRecoil`/`SteelBeam`/`SELF_LOCKED_MOVE`/`Struggle`/`lockedmove`，甚至常见 Life Orb 反伤也要多包一层 `Vec` 并二次搬运。

## 证伪与未采纳候选

- **手工字宽打包 `PartialEq`（`u64::from_ne_bytes` + 18 字异或归约）——采样与 1T 消融证伪并回退**
  - 在 `Hash` 中字宽打包收益显著（将 90 次 `FxHasher` 乘法压至 18 次）；但用于 `PartialEq` 时，由于无乘法开销，反而需要先从结构体各偏移拼装 18 个 `u64` 寄存器才能比较。实测 `PersistentState::eq` 在 5s 采样中反而从 `573` 升至 `684`，改回按结构体字段顺序的直接比较（允许 LLVM 自动合并邻近标量加载并保留 `#[derive(PartialEq)]` 于 `FieldState`/`SideState`）后，回落至 `634` 且 `2699726408` 1T 吞吐进一步从 `106,226` 增至 `107,807` 格。保留 `state/hash.rs` 中的结构体顺序直接 `PartialEq` 与单元测试。

## 落地优化与正确性条件（100% 规则逐位等价）

1. **单次命中 5 阶段流式融合**（`engine/hit/pipeline.rs`）
   - 将 Disguise、Pinch/Multiscale/Tera Shell、Crit、伤害计算、KO/存活触发融合为逐分支流式写入单一 `all: Vec<WorkingBranch>`，删除 `after_disguise`、`need_damage`、`after_thresh`、`after_crit`、`after_damage` 与 `target_branches` 全部中间容器。
   - 在暴击分裂前先做 `eff_immune` 判定（免疫判定不依赖暴击），避免对免疫目标白克隆 `WorkingBranch`；Focus Sash 未触发（`sash_prob <= EPS`）时直接移动 `pre_b` 而不克隆。

2. **零分配存活与 KO 触发快路径**（`engine/hit.rs`、`engine/hit/triggers.rs`）
   - 在 `hit.rs` 新增 `may_contact_punish` 精确 `O(1)` 守卫（覆盖全部 6 类接触反制）；`apply_cursed_body` 先判 `CURSED_BODY` 存在性再分配与查 `AROMA_VEIL`。
   - `finish_ko_branch` 与 `run_surviving_hit_triggers` 直接接收 `out: &mut Vec<WorkingBranch>`，在无分支型触发（95%+ 常规命中与击倒）时零堆分配就地执行并单次 `out.push`；多分支路径中亦为 Sitrus/Oran Berry 与 `apply_secondaries` 加上精确前置守卫。

3. **招式后置效果零分配快路径**（`engine/move_exec.rs`）
   - 在 `execute_damaging_targets` 中，对无 `CrashRecoil`/`SteelBeam`/`SELF_LOCKED_MOVE`/`Struggle`/`lockedmove` 的常规分支跳过 `vec![mb]` 就地执行后置效果（含 Life Orb 直连 `apply_fixed_damage_with_thresholds`）并直接分派至 `ended`/`paused`/`out_active`。

4. **结构体顺序直接 `PartialEq` 与 `pack_words` 哈希整理**（`state/hash.rs`）
   - 保持 `Hash` 字宽打包，将 `PokemonState::eq` 改为结构体字段顺序直接比较（经消融优于手工字宽打包），补充单测 `word_packed_eq_detects_single_field_changes_and_matches_hash`。

## 测量与结果

### 1. 1T 确定性吞吐与 8T CPU 采样对照（`2699726408`）

| 指标 / 热点符号 | Round 13 基线 | Round 14 最终版 | 变化 |
| --- | --- | --- | --- |
| `2699726408` 1T 3s 格数（区间精确一致 `[-0.8206, 0.9339]`） | `100,341` | **`107,807`** | **`+7.4%`**（较 R12 `+13.5%`） |
| `2700388082` 1T 3s 格数（区间精确一致 `[-0.6416, 1.0000]`） | `121,192` | **`123,256`** | **`+1.7%`** |
| `2699726408` 5s 8T 采样格数 | `289,225` | **`335,485`** | **`+16.0%`** |
| `_platform_memmove` | `1,065` | **`845`** | **`-20.7%`** |
| `_xzm_xzone_malloc_tiny` | `786` | **`711`** | **`-9.5%`** |
| `execute_single_hit_on_target` / `execute_damage_entry` | `418` | **`187`** | **`-55.3%`** |
| `execute_damaging_targets` | `143`（v1 `187`） | **跌出 Top 25（`< 161`）** | 显著下降 |

### 2. 8 局 5 连测稳定性对照（`Native-8T`, `3s`, `tol=0.04`）

| 局面（`rem`） | Round 13（5 连测） | Round 14 最终版（5 连测） | 变化 |
| --- | --- | --- | --- |
| `2699726408`（`2`, `2v2`） | `medW=0.9845`, `291.8k` 格 | `medW=1.0199 [0.8630..1.4273]`, **`321.8k` 格** | 吞吐 **`+10.3%`** |
| `2700388082`（`2`, `2v2`） | `medW=0.8350`, `372.5k` 格 | **`medW=0.8020 [0.7081..0.8468]`**, **`374.6k` 格** | **历史新低**（5 局全 `< 0.85`） |
| `2698386833`（`2`, `2v3`） | `medW=0.0908`, `224.3k` 格 | **`medW=0.0826 [0.0804..0.0861]`**, **`236.2k` 格** | **历史新低**（`-9.0%`，吞吐 `+5.3%`） |
| `2700995275`（`2`, `3v2`） | 热跑 `0/5` | **`3/5` 收敛**, `medW=0.0400`, **`medMs=1,939 ms`** | 亚 2 秒中位收敛 |
| `2702195166`（`2`, `2v2`） | `5/5`, `medMs=830 ms` | **`5/5`**, **`medMs=721 ms`** | 再提速 **`-13.1%`**（历史最快） |
| `2700441321`（`2`, `2v1`） | `medW=0.0750`, `303.3k` 格 | **`medW=0.0732 [0.0662..0.0779]`**, **`322.4k` 格** | **历史新低**，吞吐 **`+6.3%`** |
| `2700284144`（`3`, `3v2`） | `medW=0.3037`, `318.0k` 格 | `medW=0.4518`, **`364.4k` 格** | 吞吐 **`+14.6%`**，独立测 `0.3520` |
| `2701017094`（`3`, `3v2`） | `5/5`, `medMs=267 ms` | **`5/5`**, **`medMs=207 ms`** | 提速 **`-22.5%`** |

### 3. 最终提交版独立全量 Benchmark（`Native-8T`, `3s`, `tol=0.04`）

- **命令与口径**：`Native-8T`，Node.js v25.8.1，真实 Champions 回放满原生 PP，1 次短预热（`--filter 2700945124`），独立于功能测试运行：
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 2`
  - `node scripts/vgc-endgame-bench.mjs --engine native --threads 8 --max-ms 3000 --tol 0.04 --rem 3`

| 基准集 | 收敛数 | 平均胜率宽度 | `wr<=5%` | `wr<=12.5%` | `wr<=25%` | 已定胜负 | `prepare` | `search` 合计 | `total` 合计 | `maxOverhead` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `rem=2`（20 局） | `12/20` | `11.8%` | **`16/20`**（平历史新高） | `16/20` | `17/20` | `17/20` | `0.0 ms`/局 | `25.73 s` | `25.89 s` | `82 ms` |
| `rem=3`（17 局） | `6/17` | **`34.2%`**（历史新低） | `7/17` | `7/17` | **`9/17`** | `10/17` | `0.0 ms`/局 | **`34.22 s`** | `34.41 s` | `90 ms` |

独立全量运行关键数据与诚实方差说明：
- `rem=3`：**`avgWinRateWidth = 34.2%` 再创全库历史新低**（刷新上轮 `34.8%`）；**`2v2` 均宽创历史新低 `0.6571`**（`2704565612` **`0.2648`**）；**`3v2` 均宽创历史新低 `0.3442`**（`2700284144` **`0.3520`** / `306.1k` 格、`2699182484` `0.6407`、`2701017094` **`855.1 ms`**）；`2698386833`（`3v3`）**`1.5133`**、`2704624028`（`3v1`）**`36.6 ms`**。
- `rem=2`：**`wr<=5%` 保持历史新高 `16/20`**，`2700388082` **`0.7763`**、`2699182484` **`0.0544`**（`259.5k` 格）、`2701004931`（`3v3`）**`1.5778`**（`238.7k` 格）、`2698512543` **`306.8 ms`**；受该单次 8T 运行中 `2700995275`（`0.0985`，5 连测中位 `1,939 ms` `3/5` 收敛）与 `2699726408`（`1.4055`，5 连测中位 `1.0199`）波动影响，单次收敛 `12/20`、均宽 `11.8%`。

## 验证清单

- `cargo clippy --manifest-path native/vgc-core/Cargo.toml --offline --all-targets -- -D warnings`：0 警告
- `cargo test --manifest-path native/vgc-core/Cargo.toml --offline`：**182/182** 通过（新增 `word_packed_eq_detects_single_field_changes_and_matches_hash`）
- `npm run typecheck`、`npm run build`、`npm run engine:coverage:strict`：424 精灵 / 80 Mega / 178 道具 / 237 特性 / 525 招式，0 语义差异
- 全量 Node 分片测试：`test:engine` **118/118**、`test:native` **198/198**、`test:async` **20/20**，合计 **518/518** 全通过
- 未触及 `solver/` 任何文件，`state/hash.rs` 609 行（`<= 650`），零 `unsafe`，零新增依赖。

## 遗留问题与下一步方向

- 连续三轮底层零分配与增量回溯优化（Rounds 12–14）后，1T 与 8T 吞吐已达 `320k–375k` 格/3s，主要残余热点分布高度均衡（`_platform_memmove` `845`、`_xzm_xzone_malloc_tiny` `711`、`PersistentState::eq` `634`、`frontier::traverse` `632`、`notify_group` `561`、`merge_active_branches` `524`）。
- 下一步最高杠杆的两条方向：（1）**算法/状态表示层**——检查 `WorkingBranch` / `PersistentState` 紧凑化或 2v2 多精灵 `MonotoneBox` 聚合/动作等价折叠是否存在未被覆盖的树规模缩减机会；（2）**并发方差与 `2700995275` / `2699726408` 稳定性**——排查 8 线程下 `2699726408`（`0.79–1.43`）与 `2700995275`（`1.58s` vs `0.098`）高方差根源（如 rollout 先验随机种子/时间预算波动或 8T `virtual_loss` 分流）。
