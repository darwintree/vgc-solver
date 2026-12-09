"""Export VgcPrunerV1 weights to vgc-pruner-v1 JSON manifest + little-endian Float32 binary."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import numpy as np
import torch

from model import SIGNAL_NAMES, VgcPrunerV1


def collect_vgc_pruner_v1_tensors(model: VgcPrunerV1) -> list[tuple[str, np.ndarray]]:
    """Return ordered (name, float32_le_ndarray) pairs matching the vgc-pruner-v1 spec."""
    c = model.config

    def arr(t: torch.Tensor) -> np.ndarray:
        return np.ascontiguousarray(t.detach().cpu().numpy(), dtype="<f4")

    tensors: list[tuple[str, np.ndarray]] = [
        ("entity_mean", arr(model.entity_mean)),
        ("entity_std", arr(model.entity_std)),
        ("action_mean", arr(model.action_mean)),
        ("action_std", arr(model.action_std)),
        ("signal_mean", arr(model.signal_mean)),
        ("signal_std", arr(model.signal_std)),
        ("e_in_w", arr(model.e_in.weight)),
        ("e_in_b", arr(model.e_in.bias)),
        ("ln1_g", arr(model.ln1.weight)),
        ("ln1_b", arr(model.ln1.bias)),
        ("q_w", arr(model.q.weight)),
        ("q_b", arr(model.q.bias)),
        ("k_w", arr(model.k.weight)),
        ("k_b", arr(model.k.bias)),
        ("v_w", arr(model.v.weight)),
        ("v_b", arr(model.v.bias)),
        ("o_w", arr(model.o.weight)),
        ("o_b", arr(model.o.bias)),
        ("ln2_g", arr(model.ln2.weight)),
        ("ln2_b", arr(model.ln2.bias)),
        ("ff1_w", arr(model.ff1.weight)),
        ("ff1_b", arr(model.ff1.bias)),
        ("ff2_w", arr(model.ff2.weight)),
        ("ff2_b", arr(model.ff2.bias)),
        ("ln_out_g", arr(model.ln_out.weight)),
        ("ln_out_b", arr(model.ln_out.bias)),
        ("pool_w", arr(model.pool_proj.weight)),
        ("pool_b", arr(model.pool_proj.bias)),
        ("film_g_w", arr(model.film_g.weight)),
        ("film_g_b", arr(model.film_g.bias)),
        ("film_b_w", arr(model.film_b.weight)),
        ("film_b_b", arr(model.film_b.bias)),
        ("a_in_w", arr(model.a_in.weight)),
        ("a_in_b", arr(model.a_in.bias)),
        ("ln_a1_g", arr(model.ln_a1.weight)),
        ("ln_a1_b", arr(model.ln_a1.bias)),
        ("a_h1_w", arr(model.a_h1.weight)),
        ("a_h1_b", arr(model.a_h1.bias)),
        ("ln_a2_g", arr(model.ln_a2.weight)),
        ("ln_a2_b", arr(model.ln_a2.bias)),
        ("sig_w", arr(model.sig_head.weight)),
        ("sig_b", arr(model.sig_head.bias)),
    ]

    if c.has_prune_head:
        assert model.p1 is not None and model.p2 is not None
        tensors.extend(
            [
                ("p1_w", arr(model.p1.weight)),
                ("p1_b", arr(model.p1.bias)),
                ("p2_w", arr(model.p2.weight)),
                ("p2_b", arr(model.p2.bias)),
            ]
        )

    for name, data in tensors:
        if not np.all(np.isfinite(data)):
            raise ValueError(f"Non-finite weights detected in tensor '{name}'")
    return tensors


def export_vgc_pruner_v1(
    model: VgcPrunerV1,
    manifest_path: str | Path,
    weights_filename: str = "model.bin",
    extra_metadata: dict[str, Any] | None = None,
) -> Path:
    """Write <manifest_path> (model.json) and companion <weights_filename> (model.bin)."""
    manifest_file = Path(manifest_path)
    manifest_file.parent.mkdir(parents=True, exist_ok=True)
    weights_file = manifest_file.parent / weights_filename

    c = model.config
    tensors = collect_vgc_pruner_v1_tensors(model)

    tensor_meta: dict[str, dict[str, Any]] = {}
    offset_bytes = 0
    with weights_file.open("wb") as f:
        for name, arr in tensors:
            raw_bytes = arr.tobytes(order="C")
            length = int(arr.size)
            assert len(raw_bytes) == length * 4
            f.write(raw_bytes)
            tensor_meta[name] = {
                "shape": [int(d) for d in arr.shape],
                "offsetBytes": offset_bytes,
                "length": length,
            }
            offset_bytes += len(raw_bytes)

    manifest: dict[str, Any] = {
        "format": "vgc-pruner-v1",
        "schemaVersion": 1,
        "entityCount": c.entity_count,
        "entityDim": c.entity_dim,
        "actionDim": c.action_dim,
        "signalDim": c.signal_dim,
        "signalNames": list(SIGNAL_NAMES[: c.signal_dim]),
        "hiddenDim": c.hidden_dim,
        "numHeads": c.num_heads,
        "ffnDim": c.ffn_dim,
        "hasPruneHead": bool(c.has_prune_head),
        "pruneHiddenDim": c.prune_hidden_dim if c.has_prune_head else 0,
        "weightsFile": weights_filename,
        "tensors": tensor_meta,
    }
    if extra_metadata:
        manifest["trainingMetadata"] = extra_metadata

    manifest_file.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return manifest_file
