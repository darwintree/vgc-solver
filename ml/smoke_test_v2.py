"""Smoke tests for vgc-pruner-v2: model shapes, Stage 1 & 2 losses, metrics, and inference-only export."""

from __future__ import annotations

import json
import tempfile
from pathlib import Path

import numpy as np
import torch

from export_v2 import export_vgc_pruner_v2
from model_v2 import WORLD_ENTITY_COUNT, WORLD_ENTITY_DIM, PrunerV2Config, VgcPrunerV2
from train_v2 import (
    _benchmark_device,
    _build_key_world_mask,
    compute_category_weights,
    compute_endgame_prune_loss,
    compute_replay_prune_loss,
    compute_world_model_loss,
    compute_world_normalization_stats,
    evaluate_endgames_step2,
    evaluate_replays_step2,
    evaluate_world_model,
    iter_endgame_batches,
    iter_replay_batches,
    iter_world_csr_batches,
    load_endgame_step2_dataset,
    load_replay_step2_dataset,
    load_world_shards,
    write_v2_parity_fixture,
)


def write_synthetic_world_shard(out_dir: Path, num_states: int = 16, seed: int = 7) -> None:
    out_dir.mkdir(parents=True, exist_ok=True)
    rng = np.random.default_rng(seed)
    E, A, W = 143, 175, WORLD_ENTITY_DIM
    lengths = rng.integers(3, 24, size=num_states, dtype=np.int32)
    offsets = np.zeros(num_states + 1, dtype="<i4")
    offsets[1:] = np.cumsum(lengths, dtype="<i4")
    total_actions = int(offsets[-1])

    entities = rng.normal(size=(num_states, WORLD_ENTITY_COUNT, E)).astype("<f4")
    actions = rng.normal(size=(total_actions, A)).astype("<f4")
    targets = rng.normal(scale=0.3, size=(total_actions, WORLD_ENTITY_COUNT, W)).astype("<f4")

    entities.tofile(out_dir / "entities.f32")
    actions.tofile(out_dir / "actions.f32")
    targets.tofile(out_dir / "world_targets.f32")
    offsets.tofile(out_dir / "offsets.i32")

    meta = {
        "schemaVersion": 1,
        "entityCount": WORLD_ENTITY_COUNT,
        "entityDim": E,
        "actionDim": A,
        "worldEntityCount": WORLD_ENTITY_COUNT,
        "worldEntityDim": W,
        "split": "train",
        "numStates": num_states,
        "totalActions": total_actions,
    }
    (out_dir / "meta.json").write_text(json.dumps(meta), encoding="utf-8")


def write_synthetic_step2_data(root: Path, seed: int = 13) -> None:
    rng = np.random.default_rng(seed)
    E, A = 143, 175

    for split, n_states in (("replays-train", 20), ("replays-val", 8)):
        d = root / split
        d.mkdir(parents=True, exist_ok=True)
        lengths = rng.integers(4, 24, size=n_states, dtype=np.int32)
        offsets = np.zeros(n_states + 1, dtype="<i4")
        offsets[1:] = np.cumsum(lengths, dtype="<i4")
        total = int(offsets[-1])

        entities = rng.normal(size=(n_states, 9, E)).astype("<f4")
        actions = rng.normal(size=(total, A)).astype("<f4")
        human_idx = np.array([int(rng.integers(0, l)) for l in lengths], dtype="<i4")
        cats = rng.integers(0, 4, size=n_states, dtype=np.uint8)
        act_cats = rng.integers(0, 4, size=total, dtype=np.uint8)

        entities.tofile(d / "entities.f32")
        actions.tofile(d / "actions.f32")
        offsets.tofile(d / "offsets.i32")
        human_idx.tofile(d / "human_action_idx.i32")
        cats.tofile(d / "categories.u8")
        act_cats.tofile(d / "action_categories.u8")
        meta = {
            "entityCount": 9,
            "entityDim": E,
            "actionDim": A,
            "numStates": n_states,
            "totalActions": total,
            "heldOutOverlap": 0,
        }
        (d / "meta.json").write_text(json.dumps(meta), encoding="utf-8")

    for split, n_states in (("endgames-train", 12), ("endgames-val", 6)):
        d = root / split
        d.mkdir(parents=True, exist_ok=True)
        lengths = rng.integers(4, 20, size=n_states, dtype=np.int32)
        offsets = np.zeros(n_states + 1, dtype="<i4")
        offsets[1:] = np.cumsum(lengths, dtype="<i4")
        total = int(offsets[-1])

        entities = rng.normal(size=(n_states, 9, E)).astype("<f4")
        actions = rng.normal(size=(total, A)).astype("<f4")
        eq_weights = np.zeros(total, dtype="<f4")
        br_mask = np.zeros(total, dtype=np.uint8)
        action_evs = np.zeros(total, dtype="<f4")

        for s in range(n_states):
            st, en = int(offsets[s]), int(offsets[s + 1])
            evs = rng.uniform(-0.8, 0.8, size=en - st).astype("<f4")
            best = float(evs.max())
            br = (best - evs) <= 0.05
            w = np.where(br, 1.0, 0.0).astype(np.float64)
            w /= w.sum()
            eq_weights[st:en] = w.astype("<f4")
            br_mask[st:en] = br.astype(np.uint8)
            action_evs[st:en] = evs

        entities.tofile(d / "entities.f32")
        actions.tofile(d / "actions.f32")
        offsets.tofile(d / "offsets.i32")
        eq_weights.tofile(d / "eq_weights.f32")
        br_mask.tofile(d / "br_mask.u8")
        action_evs.tofile(d / "action_evs.f32")
        meta = {
            "entityCount": 9,
            "entityDim": E,
            "actionDim": A,
            "numStates": n_states,
            "totalActions": total,
            "zeroHoldoutLeakage": True,
        }
        (d / "meta.json").write_text(json.dumps(meta), encoding="utf-8")


def main() -> None:
    cfg = PrunerV2Config()
    print(f"PyTorch {torch.__version__}, MPS available={torch.backends.mps.is_available()}")

    cpu_ms = _benchmark_device(torch.device("cpu"), cfg)
    print(f"CPU microbench v2 (B=64, 96 act/st): {cpu_ms:.2f} ms/batch")
    devices = [torch.device("cpu")]
    if torch.backends.mps.is_available():
        mps_ms = _benchmark_device(torch.device("mps"), cfg)
        print(f"MPS microbench v2 (B=64, 96 act/st): {mps_ms:.2f} ms/batch")
        devices.append(torch.device("mps"))

    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = Path(tmp)
        s0 = tmp_path / "wm_s0"
        s1 = tmp_path / "wm_s1"
        write_synthetic_world_shard(s0, num_states=14, seed=1)
        write_synthetic_world_shard(s1, num_states=10, seed=2)

        wm_ds = load_world_shards([s0, s1])
        assert wm_ds.num_states == 24
        stats = compute_world_normalization_stats(wm_ds)

        step2_root = tmp_path / "step2"
        write_synthetic_step2_data(step2_root)
        rep_tr = load_replay_step2_dataset(step2_root / "replays-train")
        rep_val = load_replay_step2_dataset(step2_root / "replays-val")
        end_tr = load_endgame_step2_dataset(step2_root / "endgames-train")
        end_val = load_endgame_step2_dataset(step2_root / "endgames-val")
        cat_w = compute_category_weights(rep_tr.categories)

        for dev in devices:
            model = VgcPrunerV2(cfg).to(dev)
            model.set_input_normalization_stats(
                entity_mean=stats["entity_mean"],
                entity_std=stats["entity_std"],
                action_mean=stats["action_mean"],
                action_std=stats["action_std"],
            )
            model.set_world_target_std(stats["world_target_std"])

            # Verify parameter counts: backbone (161,760) + P=64 prune head (6,273) = 168,033
            assert model.count_inference_parameters() == 161760 + 6273, (
                f"unexpected inference params: {model.count_inference_parameters()}"
            )

            key_mask = _build_key_world_mask(dev)
            for batch in iter_world_csr_batches(wm_ds, batch_size=8, shuffle=True, device=dev):
                loss_wm, pt_l, pr_l = compute_world_model_loss(model, batch, key_mask)
                loss_wm.backward()
                assert torch.isfinite(loss_wm) and torch.isfinite(pt_l) and torch.isfinite(pr_l)
            wm_eval = evaluate_world_model(model, wm_ds, batch_size=12, device=dev)
            assert "core_spearman_mean" in wm_eval

            for rb in iter_replay_batches(rep_tr, batch_size=8, shuffle=True, device=dev):
                loss_rep = compute_replay_prune_loss(model, rb, cat_w)
                loss_rep.backward()
                assert torch.isfinite(loss_rep)
            for eb in iter_endgame_batches(end_tr, batch_size=6, shuffle=True, device=dev):
                loss_end, sce, mrg = compute_endgame_prune_loss(model, eb)
                loss_end.backward()
                assert torch.isfinite(loss_end) and torch.isfinite(sce) and torch.isfinite(mrg)

            rep_m = evaluate_replays_step2(model, rep_val, batch_size=8, device=dev)
            end_m = evaluate_endgames_step2(model, end_val, batch_size=6, device=dev)
            assert 0.0 <= rep_m["recall12"] <= 1.0
            assert 0.0 <= end_m["eqwt12"] <= 1.0

        # Verify inference-only export (drops world model head & signal head)
        model_cpu = VgcPrunerV2(cfg)
        model_cpu.set_input_normalization_stats(
            entity_mean=stats["entity_mean"],
            entity_std=stats["entity_std"],
            action_mean=stats["action_mean"],
            action_std=stats["action_std"],
        )
        manifest_path = export_vgc_pruner_v2(model_cpu, tmp_path / "export" / "model.json")
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        bin_bytes = (manifest_path.parent / manifest["weightsFile"]).read_bytes()

        assert manifest["format"] == "vgc-pruner-v2"
        assert manifest["schemaVersion"] == 1
        assert manifest["signalDim"] == 0
        assert manifest["signalNames"] == []
        assert manifest["hasSignalHead"] is False
        assert manifest["hasPruneHead"] is True
        assert manifest["pruneHiddenDim"] == 64
        assert len(manifest["tensors"]) == 42
        for forbidden in ("signal_mean", "signal_std", "sig_w", "sig_b", "wm_e_w", "wm_mon_out_w"):
            assert forbidden not in manifest["tensors"]
        assert manifest["tensors"]["p1_w"]["shape"] == [64, 96]
        assert manifest["tensors"]["p2_w"]["shape"] == [1, 64]

        total_elems = sum(t["length"] for t in manifest["tensors"].values())
        assert len(bin_bytes) == total_elems * 4

        st0, en0 = int(rep_val.offsets[0]), int(rep_val.offsets[1])
        fixture_path = tmp_path / "export" / "parity_fixture.json"
        write_v2_parity_fixture(
            model_cpu, rep_val.entities[0], rep_val.actions[st0:en0], fixture_path
        )
        fix = json.loads(fixture_path.read_text(encoding="utf-8"))
        assert fix["format"] == "vgc-pruner-v2-parity"
        assert len(fix["expectedPruneScores"]) == en0 - st0

        print(
            f"Smoke test v2 PASSED: total_params={model_cpu.count_parameters()}, "
            f"inf_params={model_cpu.count_inference_parameters()}, "
            f"tensors={len(manifest['tensors'])}, bin_bytes={len(bin_bytes)}"
        )


if __name__ == "__main__":
    main()
