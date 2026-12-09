"""Smoke tests and CPU vs MPS microbenchmark for vgc-pruner-v1."""

from __future__ import annotations

import json
import tempfile
from pathlib import Path

import numpy as np
import torch

from dataset import (
    compute_multiview_union_ranks,
    compute_normalization_stats,
    iter_csr_batches,
    load_shards,
)
from export_weights import export_vgc_pruner_v1
from model import SIGNAL_NAMES, PrunerConfig, VgcPrunerV1
from train import _benchmark_device, compute_backbone_loss, compute_prune_head_loss


def write_synthetic_shard(out_dir: Path, num_states: int = 24, seed: int = 7) -> None:
    out_dir.mkdir(parents=True, exist_ok=True)
    rng = np.random.default_rng(seed)
    E, A, S = 143, 175, 5
    lengths = rng.integers(2, 30, size=num_states, dtype=np.int32)
    offsets = np.zeros(num_states + 1, dtype="<i4")
    offsets[1:] = np.cumsum(lengths, dtype="<i4")
    total_actions = int(offsets[-1])

    entities = rng.normal(size=(num_states, 9, E)).astype("<f4")
    actions = rng.normal(size=(total_actions, A)).astype("<f4")
    signals = rng.normal(scale=0.3, size=(total_actions, S)).astype("<f4")
    hranks = np.zeros(total_actions, dtype="<i4")
    for s in range(num_states):
        st, en = int(offsets[s]), int(offsets[s + 1])
        hranks[st:en] = rng.permutation(en - st).astype("<i4")

    entities.tofile(out_dir / "entities.f32")
    actions.tofile(out_dir / "actions.f32")
    signals.tofile(out_dir / "signals.f32")
    offsets.tofile(out_dir / "offsets.i32")
    hranks.tofile(out_dir / "heuristic_ranks.i32")

    meta = {
        "schemaVersion": 1,
        "entityCount": 9,
        "entityDim": E,
        "actionDim": A,
        "signalDim": S,
        "signalNames": list(SIGNAL_NAMES),
        "split": "train",
        "numStates": num_states,
        "totalActions": total_actions,
    }
    (out_dir / "meta.json").write_text(json.dumps(meta), encoding="utf-8")


def main() -> None:
    cfg = PrunerConfig()
    print(f"PyTorch {torch.__version__}, MPS available={torch.backends.mps.is_available()}")

    cpu_ms = _benchmark_device(torch.device("cpu"), cfg)
    print(f"CPU microbench (B=64, 96 act/st): {cpu_ms:.2f} ms/batch")
    devices = [torch.device("cpu")]
    if torch.backends.mps.is_available():
        mps_ms = _benchmark_device(torch.device("mps"), cfg)
        print(f"MPS microbench (B=64, 96 act/st): {mps_ms:.2f} ms/batch")
        devices.append(torch.device("mps"))

    # Verify multiview union ranking invariants
    sig = np.array(
        [
            [0.5, 0.4, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 0.0, 0.8],
            [-0.5, -0.4, -0.2, -0.1, -0.5],
        ],
        dtype=np.float32,
    )
    ranks = compute_multiview_union_ranks(sig)
    assert set(ranks.tolist()) == {0, 1, 2}
    assert ranks[2] == 2  # worst action must be ranked last

    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = Path(tmp)
        s0 = tmp_path / "shard0"
        s1 = tmp_path / "shard1"
        write_synthetic_shard(s0, num_states=16, seed=1)
        write_synthetic_shard(s1, num_states=12, seed=2)

        ds = load_shards([s0, s1])
        assert ds.num_states == 28
        stats = compute_normalization_stats(ds)

        for dev in devices:
            model = VgcPrunerV1(cfg).to(dev)
            model.set_normalization_stats(**stats)
            assert model.count_parameters() == 165542, f"got {model.count_parameters()}"

            for batch in iter_csr_batches(ds, batch_size=8, shuffle=True, device=dev):
                loss_bb, _, _ = compute_backbone_loss(model, batch)
                loss_bb.backward()
                loss_pr, _, _ = compute_prune_head_loss(model, batch)
                loss_pr.backward()
                assert torch.isfinite(loss_bb) and torch.isfinite(loss_pr)

        # Verify weight export manifest & binary sizes
        model_cpu = VgcPrunerV1(cfg)
        model_cpu.set_normalization_stats(**stats)
        manifest_path = export_vgc_pruner_v1(model_cpu, tmp_path / "export" / "model.json")
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        bin_bytes = (manifest_path.parent / manifest["weightsFile"]).read_bytes()
        assert manifest["format"] == "vgc-pruner-v1"
        assert len(manifest["tensors"]) == 46
        total_elems = sum(t["length"] for t in manifest["tensors"].values())
        assert len(bin_bytes) == total_elems * 4
        print(
            f"Smoke test PASSED: params={model_cpu.count_parameters()}, "
            f"tensors={len(manifest['tensors'])}, bin_bytes={len(bin_bytes)}"
        )


if __name__ == "__main__":
    main()
