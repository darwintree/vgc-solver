"""Smoke tests for vgc-pruner-v2: dynamic schema dims, Stage 1 & 2 losses, metrics, and export."""

from __future__ import annotations

import json
import tempfile
from pathlib import Path

import numpy as np
import torch

from export_v2 import export_vgc_pruner_v2
from model_v2 import WORLD_ENTITY_COUNT, WORLD_ENTITY_DIM, PrunerV2Config, VgcPrunerV2
from train_v2 import (
    EndgameBatch,
    _assert_dataset_matches_config,
    _benchmark_device,
    _build_key_world_mask,
    _read_meta_dims,
    _train_stage2_single_mode,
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


def expected_inference_param_count(entity_dim: int, action_dim: int, hidden_dim: int = 96, ffn_dim: int = 192, prune_hidden_dim: int = 64) -> int:
    """Analytical inference param count for VgcPrunerV2 backbone + prune head."""
    D = hidden_dim
    e_in = entity_dim * D + D
    ln1 = 2 * D
    qkv_o = 4 * (D * D + D)
    ln2 = 2 * D
    ff = (D * ffn_dim + ffn_dim) + (ffn_dim * D + D)
    ln_out = 2 * D
    pool = 3 * D * D + D
    film = 2 * (D * D + D)
    a_in = action_dim * D + D
    ln_a1 = 2 * D
    a_h1 = D * D + D
    ln_a2 = 2 * D
    backbone = e_in + ln1 + qkv_o + ln2 + ff + ln_out + pool + film + a_in + ln_a1 + a_h1 + ln_a2
    prune_head = (D * prune_hidden_dim + prune_hidden_dim) + (prune_hidden_dim * 1 + 1)
    return backbone + prune_head


def write_synthetic_world_shard(
    out_dir: Path,
    num_states: int = 16,
    seed: int = 7,
    *,
    schema_version: int = 2,
    entity_dim: int = 155,
    action_dim: int = 183,
) -> None:
    out_dir.mkdir(parents=True, exist_ok=True)
    rng = np.random.default_rng(seed)
    W = WORLD_ENTITY_DIM
    lengths = rng.integers(3, 24, size=num_states, dtype=np.int32)
    offsets = np.zeros(num_states + 1, dtype="<i4")
    offsets[1:] = np.cumsum(lengths, dtype="<i4")
    total_actions = int(offsets[-1])

    entities = rng.normal(size=(num_states, WORLD_ENTITY_COUNT, entity_dim)).astype("<f4")
    actions = rng.normal(size=(total_actions, action_dim)).astype("<f4")
    targets = rng.normal(scale=0.3, size=(total_actions, WORLD_ENTITY_COUNT, W)).astype("<f4")

    entities.tofile(out_dir / "entities.f32")
    actions.tofile(out_dir / "actions.f32")
    targets.tofile(out_dir / "world_targets.f32")
    offsets.tofile(out_dir / "offsets.i32")

    meta = {
        "schemaVersion": schema_version,
        "entityCount": WORLD_ENTITY_COUNT,
        "entityDim": entity_dim,
        "actionDim": action_dim,
        "worldEntityCount": WORLD_ENTITY_COUNT,
        "worldEntityDim": W,
        "split": "train",
        "numStates": num_states,
        "totalActions": total_actions,
    }
    (out_dir / "meta.json").write_text(json.dumps(meta), encoding="utf-8")


def write_synthetic_step2_data(
    root: Path,
    seed: int = 13,
    *,
    schema_version: int = 2,
    entity_dim: int = 155,
    action_dim: int = 183,
) -> None:
    rng = np.random.default_rng(seed)

    for split, n_states in (("replays-train", 20), ("replays-val", 8)):
        d = root / split
        d.mkdir(parents=True, exist_ok=True)
        lengths = rng.integers(4, 24, size=n_states, dtype=np.int32)
        offsets = np.zeros(n_states + 1, dtype="<i4")
        offsets[1:] = np.cumsum(lengths, dtype="<i4")
        total = int(offsets[-1])

        entities = rng.normal(size=(n_states, 9, entity_dim)).astype("<f4")
        actions = rng.normal(size=(total, action_dim)).astype("<f4")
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
            "schemaVersion": schema_version,
            "entityCount": 9,
            "entityDim": entity_dim,
            "actionDim": action_dim,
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

        entities = rng.normal(size=(n_states, 9, entity_dim)).astype("<f4")
        actions = rng.normal(size=(total, action_dim)).astype("<f4")
        eq_weights = np.zeros(total, dtype="<f4")
        br_mask = np.zeros(total, dtype=np.uint8)
        action_evs = np.zeros(total, dtype="<f4")

        for s in range(n_states):
            st, en = int(offsets[s]), int(offsets[s + 1])
            evs = rng.uniform(-0.8, 0.95, size=en - st).astype("<f4")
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
            "schemaVersion": schema_version,
            "entityCount": 9,
            "entityDim": entity_dim,
            "actionDim": action_dim,
            "numStates": n_states,
            "totalActions": total,
            "zeroHoldoutLeakage": True,
            "shapeCounts": {"2v2": n_states // 3, "3v2": n_states // 3, "1v2": n_states - 2 * (n_states // 3)},
        }
        (d / "meta.json").write_text(json.dumps(meta), encoding="utf-8")


def verify_endgame_pairwise_loss_semantics(cfg: PrunerV2Config, dev: torch.device) -> None:
    """Verify EV-weighted pairwise ranking filters good >= best-0.05 vs bad <= best-0.30 and 2x lethal weight."""
    m = VgcPrunerV2(cfg).to(dev)
    ent = torch.zeros((1, cfg.entity_count, cfg.entity_dim), device=dev)
    act = torch.randn((4, cfg.action_dim), device=dev)
    sidx = torch.zeros(4, dtype=torch.long, device=dev)
    starts = torch.zeros(1, dtype=torch.long, device=dev)
    lengths = torch.tensor([4], dtype=torch.long, device=dev)
    eq = torch.tensor([1.0, 0.0, 0.0, 0.0], dtype=torch.float32, device=dev)
    br = torch.tensor([1, 0, 0, 0], dtype=torch.uint8, device=dev)

    # Case A: near-ties only (all EVs within 0.25 of best) -> margin_loss must be 0
    evs_near = torch.tensor([0.90, 0.80, 0.75, 0.65], dtype=torch.float32, device=dev)
    b_near = EndgameBatch(ent, act, sidx, starts, lengths, eq, br, evs_near)
    _, _, mrg_near = compute_endgame_prune_loss(m, b_near)
    assert float(mrg_near.item()) == 0.0, f"expected 0 margin loss for near-ties, got {mrg_near.item()}"

    # Case B: lethal state (best_ev >= 0.85, ev_bad <= 0.25) -> margin_loss > 0
    evs_lethal = torch.tensor([0.95, 0.90, 0.20, -0.50], dtype=torch.float32, device=dev)
    b_lethal = EndgameBatch(ent, act, sidx, starts, lengths, eq, br, evs_lethal)
    tot_l, sce_l, mrg_l = compute_endgame_prune_loss(m, b_lethal)
    assert torch.isfinite(tot_l) and torch.isfinite(sce_l) and mrg_l.item() > 0.0


def run_schema_suite(schema_version: int, entity_dim: int, action_dim: int, devices: list[torch.device]) -> None:
    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = Path(tmp)
        s0 = tmp_path / "wm_s0"
        s1 = tmp_path / "wm_s1"
        write_synthetic_world_shard(
            s0, num_states=14, seed=1, schema_version=schema_version, entity_dim=entity_dim, action_dim=action_dim
        )
        write_synthetic_world_shard(
            s1, num_states=10, seed=2, schema_version=schema_version, entity_dim=entity_dim, action_dim=action_dim
        )

        # Dynamically read schemaVersion, entityDim, actionDim from dataset meta.json
        sv, ec, ed, ad = _read_meta_dims(s0 / "meta.json")
        assert (sv, ec, ed, ad) == (schema_version, WORLD_ENTITY_COUNT, entity_dim, action_dim)
        cfg = PrunerV2Config(schema_version=sv, entity_count=ec, entity_dim=ed, action_dim=ad)

        wm_ds = load_world_shards([s0, s1])
        assert wm_ds.num_states == 24
        assert (wm_ds.schema_version, wm_ds.entity_dim, wm_ds.action_dim) == (sv, ed, ad)
        stats = compute_world_normalization_stats(wm_ds)

        step2_root = tmp_path / "step2"
        write_synthetic_step2_data(
            step2_root, schema_version=schema_version, entity_dim=entity_dim, action_dim=action_dim
        )
        rep_tr = load_replay_step2_dataset(step2_root / "replays-train")
        rep_val = load_replay_step2_dataset(step2_root / "replays-val")
        end_tr = load_endgame_step2_dataset(step2_root / "endgames-train")
        end_val = load_endgame_step2_dataset(step2_root / "endgames-val")

        for name, ds in (("rep_tr", rep_tr), ("rep_val", rep_val), ("end_tr", end_tr), ("end_val", end_val)):
            _assert_dataset_matches_config(name, ds.schema_version, ds.entity_count, ds.entity_dim, ds.action_dim, cfg)

        cat_w = compute_category_weights(rep_tr.categories)
        assert np.allclose(cat_w.numpy(), [1.0, 1.1, 1.35, 1.15], atol=1e-6), f"unexpected cat_w: {cat_w}"

        for dev in devices:
            verify_endgame_pairwise_loss_semantics(cfg, dev)
            model = VgcPrunerV2(cfg).to(dev)
            model.set_input_normalization_stats(
                entity_mean=stats["entity_mean"],
                entity_std=stats["entity_std"],
                action_mean=stats["action_mean"],
                action_std=stats["action_std"],
            )
            model.set_world_target_std(stats["world_target_std"])

            exp_inf = expected_inference_param_count(ed, ad)
            assert model.count_inference_parameters() == exp_inf, (
                f"unexpected inference params: {model.count_inference_parameters()} vs {exp_inf}"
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

        # Verify Stage 2 1:1 balanced epoch driver for both frozen and low-lr
        import argparse
        s2_args = argparse.Namespace(
            seed=42,
            batch_size=8,
            endgame_batch_size=6,
            epochs_stage2=1,
            lr_prune=2e-3,
            lr_backbone_ft=5e-5,
            weight_decay=3e-4,
            replay_tau=1.0,
            endgame_tau=1.0,
            endgame_margin=1.0,
            endgame_rank_weight=1.5,
            endgame_loss_weight=2.0,
            wm_aux_weight=0.0,
        )
        base_cpu = VgcPrunerV2(cfg)
        base_cpu.set_input_normalization_stats(
            entity_mean=stats["entity_mean"],
            entity_std=stats["entity_std"],
            action_mean=stats["action_mean"],
            action_std=stats["action_std"],
        )
        for s2_mode in ("frozen", "low-lr"):
            st_dict, summ = _train_stage2_single_mode(
                base_cpu, s2_mode, rep_tr, rep_val, end_tr, end_val, None, cat_w, s2_args, torch.device("cpu")
            )
            assert summ["best_epoch"] == 1 and len(st_dict) > 0

        # Verify inference-only export propagates schemaVersion, entityDim, actionDim dynamically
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
        assert manifest["schemaVersion"] == schema_version
        assert manifest["entityDim"] == entity_dim
        assert manifest["actionDim"] == action_dim
        assert manifest["signalDim"] == 0
        assert manifest["signalNames"] == []
        assert manifest["hasSignalHead"] is False
        assert manifest["hasPruneHead"] is True
        assert manifest["pruneHiddenDim"] == 64
        assert len(manifest["tensors"]) == 42
        for forbidden in ("signal_mean", "signal_std", "sig_w", "sig_b", "wm_e_w", "wm_mon_out_w"):
            assert forbidden not in manifest["tensors"]
        assert manifest["tensors"]["e_in_w"]["shape"] == [96, entity_dim]
        assert manifest["tensors"]["a_in_w"]["shape"] == [96, action_dim]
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
        assert fix["schemaVersion"] == schema_version
        assert fix["entityDim"] == entity_dim
        assert fix["actionDim"] == action_dim
        assert len(fix["expectedPruneScores"]) == en0 - st0

        print(
            f"  [schemaVersion={schema_version}, E={entity_dim}, A={action_dim}] PASS: "
            f"total_params={model_cpu.count_parameters()}, inf_params={model_cpu.count_inference_parameters()}, "
            f"bin_bytes={len(bin_bytes)}"
        )


def main() -> None:
    v2_cfg = PrunerV2Config(schema_version=2, entity_dim=155, action_dim=183)
    print(f"PyTorch {torch.__version__}, MPS available={torch.backends.mps.is_available()}")

    cpu_ms = _benchmark_device(torch.device("cpu"), v2_cfg)
    print(f"CPU microbench v2 (schema=2, E=155, A=183, B=64, 96 act/st): {cpu_ms:.2f} ms/batch")
    devices = [torch.device("cpu")]
    if torch.backends.mps.is_available():
        mps_ms = _benchmark_device(torch.device("mps"), v2_cfg)
        print(f"MPS microbench v2 (schema=2, E=155, A=183, B=64, 96 act/st): {mps_ms:.2f} ms/batch")
        devices.append(torch.device("mps"))

    run_schema_suite(schema_version=2, entity_dim=155, action_dim=183, devices=devices)
    run_schema_suite(schema_version=1, entity_dim=143, action_dim=175, devices=[torch.device("cpu")])
    print("Smoke test v2 PASSED (dynamic schemaVersion=2 [155/183] & schemaVersion=1 [143/175])")


if __name__ == "__main__":
    main()
