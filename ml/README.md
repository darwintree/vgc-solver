# VGC 4v4 Neural Action Pruner (`vgc-pruner-v1`)

PyTorch training pipeline for the Tier 1 (`~0.17M` params, `D=96, H=4, F=192, P=32`) Direct Future Prediction (DFP) 5-signal backbone + nonlinear pruning head.

## 1. Environment Setup

Requires Python `>= 3.11` and [`uv`](https://docs.astral.sh/uv/):

```bash
cd ml && uv sync
```

Verify PyTorch and run the synthetic smoke test + CPU/MPS microbenchmark:

```bash
uv run --project ml python ml/smoke_test.py
```

## 2. Export Training & Evaluation Datasets

From the repo root (after `npm run build`), export disjoint `train` shards, unseen-seed `val`, and zero-shot cross-species `holdout` datasets into `.pruning-cache/datasets/`:

```bash
node scripts/export-pruning-dataset.mjs --split train   --states 1500 --seed 101 --horizon 1 --format regmd --out .pruning-cache/datasets/train-s0
node scripts/export-pruning-dataset.mjs --split train   --states 1500 --seed 102 --horizon 1 --format regmd --out .pruning-cache/datasets/train-s1
node scripts/export-pruning-dataset.mjs --split train   --states 1500 --seed 103 --horizon 1 --format regmd --out .pruning-cache/datasets/train-s2
node scripts/export-pruning-dataset.mjs --split train   --states 1500 --seed 104 --horizon 1 --format regmd --out .pruning-cache/datasets/train-s3
node scripts/export-pruning-dataset.mjs --split train   --states 800  --seed 201 --horizon 1 --format regmd --out .pruning-cache/datasets/val
node scripts/export-pruning-dataset.mjs --split holdout --states 800  --seed 301 --horizon 1 --format regmd --out .pruning-cache/datasets/holdout
```

## 3. Train & Export `vgc-pruner-v1`

`--device` supports `auto` (CUDA if present, else benchmarks MPS vs CPU), `cuda`, `mps`, or `cpu`:

```bash
uv run --project ml python ml/train.py --device auto
```

Outputs written under `.pruning-cache/models/tier1-dfp/` (gitignored):
- `model.json` + `model.bin`: `vgc-pruner-v1` manifest and little-endian Float32 weights for the TS `Float32PrunerBackend`.
- `checkpoint.pt`: PyTorch checkpoint and evaluation metrics.
- `parity_fixture.json`: Deterministic single-state input/output fixture for TS-vs-PyTorch parity checks (`< 1e-4`).

## 4. Evaluate in TypeScript

Run the Phase 1/2 replay + endgame evaluation gate with the exported model:

```bash
node scripts/pruning-phase1-eval.mjs --model .pruning-cache/models/tier1-dfp/model.json --head both --skip-proxy --horizon 1 --max-ms 3000
```
