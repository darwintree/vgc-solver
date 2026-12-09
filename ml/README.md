# VGC 4v4 Neural Action Pruner (`vgc-pruner-v1` & `vgc-pruner-v2`)

PyTorch training pipelines for the Tier 1 VGC 4v4 neural action pruner:
- **`vgc-pruner-v1`**: `~0.17M` params (`D=96, H=4, F=192, P=32`) Direct Future Prediction (DFP) 5-signal backbone + nonlinear pruning head.
- **`vgc-pruner-v2`**: Same shared `D=96, H=4, F=192` WASM-SIMD-compatible backbone trained in two stages (with `schemaVersion`, `entityDim`, and `actionDim` read dynamically from dataset `meta.json`, e.g. v2 schema `entityDim=155, actionDim=183`):
  1. **Stage 1 (Self-Supervised `9x16` Entity World Model)**: Training-only entity-interaction head predicting objective physical post-turn transitions (`8` Pokemon x `16` + `1` Global Field x `16`, dropped at export).
  2. **Stage 2 (Hybrid Cold-Start Prune Head, `P=64`)**: Reads `a3` (`[D]`) directly, trained with 1:1 balanced epoch exposure between public OTS Champions VGC replays (`replays-train`, category weights `Attack=1.0, Protect=1.1, Switch=1.35, SpeedControl=1.15`) and shape-stratified synthetic exact `train`-split endgames (`endgames-train`, soft CE + EV-weighted pairwise ranking with `2.0x` weight on lethal `best_ev >= 0.85` vs `ev_bad <= 0.25`), automatically ablating `--backbone-mode frozen|low-lr` strictly on `replays-val` + `endgames-val`.

## 1. Environment Setup

Requires Python `>= 3.11` and [`uv`](https://docs.astral.sh/uv/):

```bash
cd ml && uv sync
```

Verify PyTorch and run the synthetic smoke tests + CPU/MPS microbenchmarks:

```bash
uv run --project ml python ml/smoke_test.py
uv run --project ml python ml/smoke_test_v2.py
```

## 2. Export `vgc-pruner-v2` Datasets

From the repo root (after `npm run build`):

1. **Stage 1 Objective `9x16` World-Model Shards** into `.pruning-cache/datasets-v2/`:

```bash
node scripts/export-world-dataset.mjs --split train   --states 1500 --seed 101 --format regmd --out .pruning-cache/datasets-v2/train-s0
node scripts/export-world-dataset.mjs --split train   --states 1500 --seed 102 --format regmd --out .pruning-cache/datasets-v2/train-s1
node scripts/export-world-dataset.mjs --split train   --states 1500 --seed 103 --format regmd --out .pruning-cache/datasets-v2/train-s2
node scripts/export-world-dataset.mjs --split train   --states 1500 --seed 104 --format regmd --out .pruning-cache/datasets-v2/train-s3
node scripts/export-world-dataset.mjs --split train   --states 800  --seed 201 --format regmd --out .pruning-cache/datasets-v2/val
node scripts/export-world-dataset.mjs --split holdout --states 800  --seed 301 --format regmd --out .pruning-cache/datasets-v2/holdout
```

2. **Stage 2 Hybrid Cold-Start Datasets** (public OTS replays excluding held-out `data/champions-replays/doubles/` + shape-stratified synthetic exact `train`-split endgames: `2v2 >= 120` @ `maxMs=2000`, `3v2/2v3 >= 60` @ `maxMs=2000`, `1v2/2v1/1v3/3v1 >= 220` @ `maxMs=1200`) into `.pruning-cache/step2-data-v3/`:

```bash
node scripts/collect-step2-data.mjs --mode all --reuse-cached-replays --out-dir .pruning-cache/step2-data-v3
```

(`--reuse-cached-replays` defaults to `true` when `.pruning-cache/train-replays/doubles/` already has `>= 200` JSON files; `--out-dir` defaults to `.pruning-cache/step2-data-v3`.)

## 3. Train & Export `vgc-pruner-v2`

`--device` supports `auto` (CUDA if present, else benchmarks MPS vs CPU), `cuda`, `mps`, or `cpu`; `--backbone-mode` supports `auto` (runs both `frozen` and `low-lr` and selects best strictly on `replays-val` + `endgames-val`), `frozen`, or `low-lr`; `--step2-dir` defaults to `.pruning-cache/step2-data-v3`:

```bash
uv run --project ml python ml/train_v2.py --stage all --backbone-mode auto --device auto --step2-dir .pruning-cache/step2-data-v3
```

Outputs written under `.pruning-cache/models/tier1-wm-v2/` (gitignored):
- `model.json` + `model.bin`: inference-only `vgc-pruner-v2` manifest (`42` tensors, `hasSignalHead: false`, `hasPruneHead: true`, `pruneHiddenDim: 64`) and little-endian Float32 weights for `Float32PrunerBackend`.
- `stage1_world_model.pt` & `checkpoint.pt`: Stage 1 and final PyTorch checkpoints + metrics.
- `parity_fixture.json`: Deterministic single-state input/output fixture for TS-vs-PyTorch parity checks (`< 1e-4`).

## 4. Evaluate in TypeScript

Run the Phase 1/2 replay + endgame evaluation gate on `vgc-pruner-v2`:

```bash
node scripts/pruning-phase1-eval.mjs --model .pruning-cache/models/tier1-wm-v2/model.json --head learned --skip-proxy --horizon 1 --max-ms 3000
```

## 5. Legacy `vgc-pruner-v1` Pipeline

To reproduce the Iter 1 `vgc-pruner-v1` 5-signal DFP model:

```bash
node scripts/export-pruning-dataset.mjs --split train   --states 1500 --seed 101 --horizon 1 --format regmd --out .pruning-cache/datasets/train-s0
node scripts/export-pruning-dataset.mjs --split train   --states 1500 --seed 102 --horizon 1 --format regmd --out .pruning-cache/datasets/train-s1
node scripts/export-pruning-dataset.mjs --split train   --states 1500 --seed 103 --horizon 1 --format regmd --out .pruning-cache/datasets/train-s2
node scripts/export-pruning-dataset.mjs --split train   --states 1500 --seed 104 --horizon 1 --format regmd --out .pruning-cache/datasets/train-s3
node scripts/export-pruning-dataset.mjs --split train   --states 800  --seed 201 --horizon 1 --format regmd --out .pruning-cache/datasets/val
node scripts/export-pruning-dataset.mjs --split holdout --states 800  --seed 301 --horizon 1 --format regmd --out .pruning-cache/datasets/holdout
uv run --project ml python ml/train.py --device auto
node scripts/pruning-phase1-eval.mjs --model .pruning-cache/models/tier1-dfp/model.json --head both --skip-proxy --horizon 1 --max-ms 3000
```
