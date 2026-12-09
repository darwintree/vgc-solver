"""Training, evaluation, and export pipeline for Tier 1 vgc-pruner-v1."""

from __future__ import annotations

import argparse
import copy
import json
import math
import time
from pathlib import Path
from typing import Any

import numpy as np
import torch
import torch.nn.functional as F

from dataset import (
    CSRBatch,
    PruningDataset,
    compute_multiview_union_ranks,
    compute_normalization_stats,
    iter_csr_batches,
    load_shards,
)
from export_weights import export_vgc_pruner_v1
from model import SIGNAL_NAMES, PrunerConfig, VgcPrunerV1


def set_seed(seed: int) -> None:
    np.random.seed(seed)
    torch.manual_seed(seed)
    if torch.cuda.is_available():
        torch.cuda.manual_seed_all(seed)


def _rankdata_average(arr: np.ndarray) -> np.ndarray:
    """Compute average ranks (1..n) without scipy, matching scipy.stats.rankdata."""
    n = len(arr)
    order = np.argsort(arr, kind="mergesort")
    sorted_vals = arr[order]
    ranks = np.empty(n, dtype=np.float64)
    i = 0
    while i < n:
        j = i + 1
        while j < n and sorted_vals[j] == sorted_vals[i]:
            j += 1
        avg_rank = 0.5 * (i + j - 1) + 1.0
        for k in range(i, j):
            ranks[order[k]] = avg_rank
        i = j
    return ranks


def _pearson_1d(x: np.ndarray, y: np.ndarray) -> float | None:
    dx = x - x.mean()
    dy = y - y.mean()
    denom = math.sqrt(float(np.dot(dx, dx) * np.dot(dy, dy)))
    if denom <= 1e-12:
        return None
    return float(np.dot(dx, dy) / denom)


def _spearman_1d(x: np.ndarray, y: np.ndarray) -> float | None:
    if len(x) < 2:
        return None
    if np.all(y == y[0]):
        return None
    rx = _rankdata_average(x)
    ry = _rankdata_average(y)
    return _pearson_1d(rx, ry)


def _benchmark_device(dev: torch.device, model_cfg: PrunerConfig) -> float:
    """Measure ms/batch for one forward+backward step on a small synthetic CSR batch."""
    set_seed(0)
    m = VgcPrunerV1(model_cfg).to(dev)
    B = 64
    A_per = 96
    ent = torch.randn(B, model_cfg.entity_count, model_cfg.entity_dim, device=dev)
    act = torch.randn(B * A_per, model_cfg.action_dim, device=dev)
    targ = torch.randn(B * A_per, model_cfg.signal_dim, device=dev)
    sidx = torch.arange(B, device=dev).repeat_interleave(A_per)
    opt = torch.optim.AdamW(m.parameters(), lr=1e-3)

    def sync() -> None:
        if dev.type == "mps":
            torch.mps.synchronize()
        elif dev.type == "cuda":
            torch.cuda.synchronize()

    for _ in range(3):
        opt.zero_grad(set_to_none=True)
        out = m(ent, act, sidx)
        loss = F.smooth_l1_loss(out["pred_norm"], targ)  # type: ignore[arg-type]
        loss.backward()
        opt.step()
    sync()

    t0 = time.perf_counter()
    iters = 15
    for _ in range(iters):
        opt.zero_grad(set_to_none=True)
        out = m(ent, act, sidx)
        loss = F.smooth_l1_loss(out["pred_norm"], targ)  # type: ignore[arg-type]
        loss.backward()
        opt.step()
    sync()
    return ((time.perf_counter() - t0) * 1000.0) / iters


def resolve_device(requested: str, config: PrunerConfig) -> tuple[torch.device, dict[str, float]]:
    """Resolve training device (`auto|cuda|mps|cpu`) and benchmark cpu vs mps when relevant."""
    timings: dict[str, float] = {}
    req = requested.lower()
    if req == "cuda":
        if not torch.cuda.is_available():
            raise RuntimeError("Requested --device cuda, but CUDA is unavailable")
        return torch.device("cuda"), timings
    if req == "mps":
        if not torch.backends.mps.is_available():
            raise RuntimeError("Requested --device mps, but MPS is unavailable")
        return torch.device("mps"), timings
    if req == "cpu":
        return torch.device("cpu"), timings
    if req != "auto":
        raise ValueError(f"Unsupported --device '{requested}'; expected auto|cuda|mps|cpu")

    if torch.cuda.is_available():
        return torch.device("cuda"), timings

    cpu_ms = _benchmark_device(torch.device("cpu"), config)
    timings["cpu_ms_per_batch"] = cpu_ms
    if torch.backends.mps.is_available():
        try:
            mps_ms = _benchmark_device(torch.device("mps"), config)
            timings["mps_ms_per_batch"] = mps_ms
            if mps_ms < cpu_ms:
                return torch.device("mps"), timings
            return torch.device("cpu"), timings
        except Exception:
            return torch.device("cpu"), timings
    return torch.device("cpu"), timings


def compute_backbone_loss(
    model: VgcPrunerV1,
    batch: CSRBatch,
    *,
    pairs_per_state: int = 24,
    pair_weight: float = 1.0,
) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
    """SmoothL1 signal regression + within-state pairwise relative ordering loss."""
    out = model(batch.entities, batch.actions, batch.state_idx)
    pred_norm = out["pred_norm"]
    assert pred_norm is not None
    target_norm = model.normalize_signals(batch.signals)

    point_loss = F.smooth_l1_loss(pred_norm, target_norm, beta=0.5)

    valid = batch.lengths >= 2
    if valid.any() and pairs_per_state > 0:
        v_starts = batch.starts[valid]
        v_lengths = batch.lengths[valid]
        Bv = int(v_starts.shape[0])
        dev = pred_norm.device

        r1 = torch.rand((Bv, pairs_per_state), device=dev)
        r2 = torch.rand((Bv, pairs_per_state), device=dev)
        u1 = torch.clamp((r1 * v_lengths.unsqueeze(1)).long(), max=v_lengths.unsqueeze(1) - 1)
        step = 1 + torch.clamp(
            (r2 * (v_lengths.unsqueeze(1) - 1)).long(), max=v_lengths.unsqueeze(1) - 2
        )
        u2 = (u1 + step) % v_lengths.unsqueeze(1)

        idx1 = (v_starts.unsqueeze(1) + u1).reshape(-1)
        idx2 = (v_starts.unsqueeze(1) + u2).reshape(-1)

        diff_pred = pred_norm[idx1] - pred_norm[idx2]
        diff_targ = target_norm[idx1] - target_norm[idx2]
        pair_loss = F.smooth_l1_loss(diff_pred, diff_targ, beta=0.5)
    else:
        pair_loss = pred_norm.new_zeros(())

    total_loss = point_loss + pair_weight * pair_loss
    return total_loss, point_loss, pair_loss


def compute_prune_head_loss(
    model: VgcPrunerV1,
    batch: CSRBatch,
    *,
    pairs_per_state: int = 48,
    listnet_tau: float = 4.5,
) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
    """Train nonlinear prune head with ListNet + Top-12-focused pairwise logistic ranking loss."""
    with torch.no_grad():
        fg, fb = model.encode_states(batch.entities)
        fg_act = fg[batch.state_idx]
        fb_act = fb[batch.state_idx]
        c = model.config
        x_a = torch.clamp(
            (batch.actions - model.action_mean) / model.action_std, -c.clamp_norm, c.clamp_norm
        )
        a0 = F.silu(model.a_in(x_a))
        a1 = model.ln_a1(a0) * fg_act + fb_act
        a2 = a1 + F.silu(model.a_h1(a1))
        a3 = model.ln_a2(a2)
        pred_norm = model.sig_head(a3)
        p_in = torch.cat([a3, pred_norm], dim=-1)

    assert model.p1 is not None and model.p2 is not None
    prune_score = model.p2(F.silu(model.p1(p_in))).squeeze(-1)

    B = int(batch.lengths.shape[0])
    max_n = int(batch.lengths.max().item())
    dev = prune_score.device

    # Vectorized per-state ListNet over padded [B, max_n]
    logits_pad = prune_score.new_full((B, max_n), -1e9)
    rel_pad = prune_score.new_zeros((B, max_n))
    mask_pad = torch.zeros((B, max_n), dtype=torch.bool, device=dev)

    # Compute intra-state position for each action in [0..total_actions-1]
    action_pos = torch.arange(prune_score.shape[0], device=dev) - batch.starts[batch.state_idx]
    logits_pad[batch.state_idx, action_pos] = prune_score
    mask_pad[batch.state_idx, action_pos] = True

    ranks_f = batch.teacher_ranks.float()
    rel = torch.exp(-ranks_f / listnet_tau) + 0.35 * (batch.teacher_ranks < 12).float()
    rel_pad[batch.state_idx, action_pos] = rel
    rel_sum = rel_pad.sum(dim=1, keepdim=True).clamp(min=1e-8)
    target_dist = rel_pad / rel_sum

    log_probs = F.log_softmax(logits_pad, dim=1)
    # Zero out masked entries before multiplying so -1e9 doesn't produce 0 * -inf issues
    safe_log_probs = torch.where(mask_pad, log_probs, torch.zeros_like(log_probs))
    listnet_loss = -(target_dist * safe_log_probs).sum(dim=1).mean()

    # Pairwise logistic ranking loss emphasizing Top-12 boundary
    valid = batch.lengths >= 2
    if valid.any() and pairs_per_state > 0:
        v_starts = batch.starts[valid]
        v_lengths = batch.lengths[valid]
        Bv = int(v_starts.shape[0])

        r1 = torch.rand((Bv, pairs_per_state), device=dev)
        r2 = torch.rand((Bv, pairs_per_state), device=dev)
        u1 = torch.clamp((r1 * v_lengths.unsqueeze(1)).long(), max=v_lengths.unsqueeze(1) - 1)
        step = 1 + torch.clamp(
            (r2 * (v_lengths.unsqueeze(1) - 1)).long(), max=v_lengths.unsqueeze(1) - 2
        )
        u2 = (u1 + step) % v_lengths.unsqueeze(1)

        idx1 = (v_starts.unsqueeze(1) + u1).reshape(-1)
        idx2 = (v_starts.unsqueeze(1) + u2).reshape(-1)

        rk1 = batch.teacher_ranks[idx1]
        rk2 = batch.teacher_ranks[idx2]
        first_better = rk1 < rk2
        pos_idx = torch.where(first_better, idx1, idx2)
        neg_idx = torch.where(first_better, idx2, idx1)
        pos_rk = batch.teacher_ranks[pos_idx]
        neg_rk = batch.teacher_ranks[neg_idx]

        # Higher weight when pos is in top-12 and neg is outside top-12
        cross_boundary = (pos_rk < 12) & (neg_rk >= 12)
        in_top12 = pos_rk < 12
        weights = torch.where(
            cross_boundary,
            torch.full_like(pos_rk, 2.5, dtype=torch.float32),
            torch.where(
                in_top12,
                torch.full_like(pos_rk, 1.25, dtype=torch.float32),
                torch.full_like(pos_rk, 0.5, dtype=torch.float32),
            ),
        )
        margin = prune_score[pos_idx] - prune_score[neg_idx]
        pair_loss = (weights * F.softplus(-margin)).mean()
    else:
        pair_loss = prune_score.new_zeros(())

    total_loss = listnet_loss + pair_loss
    return total_loss, listnet_loss, pair_loss


@torch.no_grad()
def evaluate_dataset(
    model: VgcPrunerV1,
    dataset: PruningDataset,
    batch_size: int,
    device: torch.device,
) -> dict[str, Any]:
    """Evaluate signal R^2, within-state correlations, and Top-8/Top-12 MultiView & LearnedHead overlap."""
    model.eval()
    n_act = dataset.total_actions
    sig_dim = dataset.signal_dim

    pred_raw_all = np.empty((n_act, sig_dim), dtype=np.float32)
    prune_all = np.empty(n_act, dtype=np.float32) if model.config.has_prune_head else None

    cursor = 0
    for batch in iter_csr_batches(dataset, batch_size, shuffle=False, device=device):
        out = model(batch.entities, batch.actions, batch.state_idx)
        pred_raw = out["pred_raw"]
        assert pred_raw is not None
        m = int(pred_raw.shape[0])
        pred_raw_all[cursor : cursor + m] = pred_raw.cpu().numpy()
        if prune_all is not None and out["prune_score"] is not None:
            prune_all[cursor : cursor + m] = out["prune_score"].cpu().numpy()
        cursor += m

    assert cursor == n_act
    targets = dataset.signals

    # Global per-signal R^2
    r2_per_signal: dict[str, float] = {}
    for d, name in enumerate(SIGNAL_NAMES[:sig_dim]):
        y = targets[:, d].astype(np.float64)
        yhat = pred_raw_all[:, d].astype(np.float64)
        ss_res = float(np.sum((y - yhat) ** 2))
        ss_tot = float(np.sum((y - y.mean()) ** 2))
        r2_per_signal[name] = 1.0 - (ss_res / max(ss_tot, 1e-12))
    r2_mean = float(np.mean(list(r2_per_signal.values())))

    # Within-state Pearson & Spearman + Top-K recall vs Teacher Multi-View Top-12
    pearson_lists: list[list[float]] = [[] for _ in range(sig_dim)]
    spearman_lists: list[list[float]] = [[] for _ in range(sig_dim)]

    mv_top8_list: list[float] = []
    mv_top12_list: list[float] = []
    mv_top8_in_t12_list: list[float] = []
    mv_t8_in_top12_list: list[float] = []
    lh_top8_list: list[float] = []
    lh_top12_list: list[float] = []
    lh_top8_in_t12_list: list[float] = []
    lh_t8_in_top12_list: list[float] = []
    heur_top8_list: list[float] = []
    heur_top12_list: list[float] = []

    offsets = dataset.offsets
    tranks = dataset.teacher_ranks
    hranks = dataset.heuristic_ranks

    for s in range(dataset.num_states):
        start = int(offsets[s])
        end = int(offsets[s + 1])
        n = end - start
        if n <= 1:
            continue

        y_s = targets[start:end]
        p_s = pred_raw_all[start:end]

        for d in range(sig_dim):
            pc = _pearson_1d(p_s[:, d].astype(np.float64), y_s[:, d].astype(np.float64))
            if pc is not None:
                pearson_lists[d].append(pc)
            sc = _spearman_1d(p_s[:, d].astype(np.float64), y_s[:, d].astype(np.float64))
            if sc is not None:
                spearman_lists[d].append(sc)

        t_order = np.argsort(tranks[start:end], kind="mergesort")
        k8 = min(8, n)
        k12 = min(12, n)
        t_top8 = set(int(i) for i in t_order[:k8])
        t_top12 = set(int(i) for i in t_order[:k12])

        mv_ranks = compute_multiview_union_ranks(p_s)
        mv_order = np.argsort(mv_ranks, kind="mergesort")
        mv_top8 = set(int(i) for i in mv_order[:k8])
        mv_top12 = set(int(i) for i in mv_order[:k12])
        mv_top8_list.append(len(mv_top8 & t_top8) / k8)
        mv_top12_list.append(len(mv_top12 & t_top12) / k12)
        mv_top8_in_t12_list.append(len(mv_top8 & t_top12) / k8)
        mv_t8_in_top12_list.append(len(mv_top12 & t_top8) / k8)

        h_order = np.argsort(hranks[start:end], kind="mergesort")
        h_top8 = set(int(i) for i in h_order[:k8])
        h_top12 = set(int(i) for i in h_order[:k12])
        heur_top8_list.append(len(h_top8 & t_top8) / k8)
        heur_top12_list.append(len(h_top12 & t_top12) / k12)

        if prune_all is not None:
            lh_order = np.argsort(-prune_all[start:end], kind="mergesort")
            lh_top8 = set(int(i) for i in lh_order[:k8])
            lh_top12 = set(int(i) for i in lh_order[:k12])
            lh_top8_list.append(len(lh_top8 & t_top8) / k8)
            lh_top12_list.append(len(lh_top12 & t_top12) / k12)
            lh_top8_in_t12_list.append(len(lh_top8 & t_top12) / k8)
            lh_t8_in_top12_list.append(len(lh_top12 & t_top8) / k8)

    pearson_per_sig = {
        name: float(np.mean(pearson_lists[d])) if pearson_lists[d] else 0.0
        for d, name in enumerate(SIGNAL_NAMES[:sig_dim])
    }
    spearman_per_sig = {
        name: float(np.mean(spearman_lists[d])) if spearman_lists[d] else 0.0
        for d, name in enumerate(SIGNAL_NAMES[:sig_dim])
    }

    res: dict[str, Any] = {
        "r2_mean": r2_mean,
        "r2": r2_per_signal,
        "pearson_mean": float(np.mean(list(pearson_per_sig.values()))),
        "pearson": pearson_per_sig,
        "spearman_mean": float(np.mean(list(spearman_per_sig.values()))),
        "spearman": spearman_per_sig,
        "mv_top8": float(np.mean(mv_top8_list)),
        "mv_top12": float(np.mean(mv_top12_list)),
        "mv_top8_in_t12": float(np.mean(mv_top8_in_t12_list)),
        "mv_t8_in_top12": float(np.mean(mv_t8_in_top12_list)),
        "heur_top8": float(np.mean(heur_top8_list)),
        "heur_top12": float(np.mean(heur_top12_list)),
    }
    if prune_all is not None:
        res["lh_top8"] = float(np.mean(lh_top8_list))
        res["lh_top12"] = float(np.mean(lh_top12_list))
        res["lh_top8_in_t12"] = float(np.mean(lh_top8_in_t12_list))
        res["lh_t8_in_top12"] = float(np.mean(lh_t8_in_top12_list))
    return res


def format_metrics_line(tag: str, m: dict[str, Any], include_lh: bool) -> str:
    sig_str = " ".join(
        f"{name[:5]}:{m['r2'][name]:.3f}/{m['spearman'][name]:.3f}"
        for name in SIGNAL_NAMES[: len(m["r2"])]
    )
    lh_part = (
        f" | LH@8={m['lh_top8']*100:.1f}% LH@12={m['lh_top12']*100:.1f}%"
        if include_lh and "lh_top8" in m
        else ""
    )
    return (
        f"  [{tag}] R2={m['r2_mean']:.3f} Pear={m['pearson_mean']:.3f} Spear={m['spearman_mean']:.3f} "
        f"| MV@8={m['mv_top8']*100:.1f}% MV@12={m['mv_top12']*100:.1f}%{lh_part} "
        f"(Heur@12={m['heur_top12']*100:.1f}%) | ({sig_str})"
    )


def format_gap_line(val_m: dict[str, Any], hold_m: dict[str, Any], include_lh: bool) -> str:
    lh_gap = (
        f" LH@12_gap={(val_m['lh_top12'] - hold_m['lh_top12'])*100:+.2f}pp"
        if include_lh and "lh_top12" in val_m
        else ""
    )
    return (
        f"  [gap val-holdout] R2_gap={val_m['r2_mean'] - hold_m['r2_mean']:+.4f} "
        f"Spear_gap={val_m['spearman_mean'] - hold_m['spearman_mean']:+.4f} "
        f"MV@12_gap={(val_m['mv_top12'] - hold_m['mv_top12'])*100:+.2f}pp{lh_gap}"
    )


@torch.no_grad()
def write_parity_fixture(
    model: VgcPrunerV1,
    dataset: PruningDataset,
    fixture_path: Path,
    state_index: int = 0,
) -> None:
    """Export one deterministic sample state's inputs + PyTorch outputs for TS parity verification."""
    cpu_model = copy.deepcopy(model).to("cpu").eval()
    start = int(dataset.offsets[state_index])
    end = int(dataset.offsets[state_index + 1])

    ent = torch.from_numpy(np.ascontiguousarray(dataset.entities[state_index : state_index + 1]))
    act = torch.from_numpy(np.ascontiguousarray(dataset.actions[start:end]))
    sidx = torch.zeros(end - start, dtype=torch.long)

    out = cpu_model(ent, act, sidx)
    pred_norm = out["pred_norm"]
    pred_raw = out["pred_raw"]
    prune_score = out["prune_score"]
    assert pred_norm is not None and pred_raw is not None

    payload: dict[str, Any] = {
        "format": "vgc-pruner-v1-parity",
        "stateIndex": state_index,
        "entityCount": dataset.entity_count,
        "entityDim": dataset.entity_dim,
        "actionDim": dataset.action_dim,
        "signalDim": dataset.signal_dim,
        "numActions": end - start,
        "entities": ent[0].reshape(-1).tolist(),
        "actions": act.reshape(-1).tolist(),
        "expectedPredNorm": pred_norm.reshape(-1).tolist(),
        "expectedPredRaw": pred_raw.reshape(-1).tolist(),
        "expectedPruneScores": prune_score.reshape(-1).tolist() if prune_score is not None else None,
    }
    fixture_path.parent.mkdir(parents=True, exist_ok=True)
    fixture_path.write_text(json.dumps(payload), encoding="utf-8")


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Train Tier 1 vgc-pruner-v1 model")
    p.add_argument(
        "--train-shards",
        nargs="+",
        default=[
            ".pruning-cache/datasets/train-s0",
            ".pruning-cache/datasets/train-s1",
            ".pruning-cache/datasets/train-s2",
            ".pruning-cache/datasets/train-s3",
        ],
    )
    p.add_argument("--val-shards", nargs="+", default=[".pruning-cache/datasets/val"])
    p.add_argument("--holdout-shards", nargs="+", default=[".pruning-cache/datasets/holdout"])
    p.add_argument("--out-dir", default=".pruning-cache/models/tier1-dfp")
    p.add_argument(
        "--parity-fixture",
        default=None,
        help="Output path for parity_fixture.json (defaults to <out-dir>/parity_fixture.json)",
    )
    p.add_argument("--device", default="auto", choices=["auto", "cuda", "mps", "cpu"])
    p.add_argument("--seed", type=int, default=42)
    p.add_argument("--batch-size", type=int, default=64)
    p.add_argument("--epochs-backbone", type=int, default=25)
    p.add_argument("--epochs-prune", type=int, default=15)
    p.add_argument("--lr-backbone", type=float, default=1.5e-3)
    p.add_argument("--lr-prune", type=float, default=3e-3)
    p.add_argument("--weight-decay", type=float, default=1e-4)
    p.add_argument("--dropout", type=float, default=0.0)
    p.add_argument("--pair-weight", type=float, default=1.0)
    p.add_argument("--hidden-dim", type=int, default=96)
    p.add_argument("--num-heads", type=int, default=4)
    p.add_argument("--ffn-dim", type=int, default=192)
    p.add_argument("--prune-hidden-dim", type=int, default=32)
    return p.parse_args()


def main() -> None:
    args = parse_args()
    set_seed(args.seed)
    t_total0 = time.perf_counter()

    print(f"Loading train shards: {args.train_shards}")
    train_ds = load_shards(args.train_shards)
    print(f"Loading val shards: {args.val_shards}")
    val_ds = load_shards(args.val_shards)
    print(f"Loading holdout shards: {args.holdout_shards}")
    holdout_ds = load_shards(args.holdout_shards)

    print(
        f"Datasets loaded: train=({train_ds.num_states} st, {train_ds.total_actions} act), "
        f"val=({val_ds.num_states} st, {val_ds.total_actions} act), "
        f"holdout=({holdout_ds.num_states} st, {holdout_ds.total_actions} act)"
    )

    config = PrunerConfig(
        entity_count=train_ds.entity_count,
        entity_dim=train_ds.entity_dim,
        action_dim=train_ds.action_dim,
        signal_dim=train_ds.signal_dim,
        hidden_dim=args.hidden_dim,
        num_heads=args.num_heads,
        ffn_dim=args.ffn_dim,
        has_prune_head=args.prune_hidden_dim > 0,
        prune_hidden_dim=args.prune_hidden_dim,
        dropout=args.dropout,
    )

    device, dev_timings = resolve_device(args.device, config)
    print(f"Selected device: {device} (microbench: {dev_timings})")

    model = VgcPrunerV1(config).to(device)
    norm_stats = compute_normalization_stats(train_ds, std_eps=config.std_eps)
    model.set_normalization_stats(**norm_stats)
    param_count = model.count_parameters()
    print(f"Model Tier 1 params: {param_count:,}")

    # Stage 2A: Train DFP 5-signal backbone
    backbone_params = [
        p for name, p in model.named_parameters() if not name.startswith(("p1.", "p2."))
    ]
    opt_bb = torch.optim.AdamW(
        backbone_params, lr=args.lr_backbone, weight_decay=args.weight_decay
    )
    sched_bb = torch.optim.lr_scheduler.CosineAnnealingLR(
        opt_bb, T_max=max(1, args.epochs_backbone), eta_min=args.lr_backbone * 0.05
    )

    rng = np.random.default_rng(args.seed)
    best_bb_score = -1e9
    best_bb_state: dict[str, torch.Tensor] | None = None
    best_bb_epoch = 0

    print("\n=== Stage 2A: Training 5-Signal DFP Backbone ===")
    t_train0 = time.perf_counter()
    for epoch in range(1, args.epochs_backbone + 1):
        model.train()
        loss_sum = 0.0
        pt_sum = 0.0
        pr_sum = 0.0
        steps = 0
        t_ep0 = time.perf_counter()

        for batch in iter_csr_batches(
            train_ds, args.batch_size, shuffle=True, rng=rng, device=device
        ):
            opt_bb.zero_grad(set_to_none=True)
            loss, pt_loss, pr_loss = compute_backbone_loss(
                model, batch, pairs_per_state=24, pair_weight=args.pair_weight
            )
            loss.backward()
            torch.nn.utils.clip_grad_norm_(backbone_params, max_norm=1.0)
            opt_bb.step()

            loss_sum += float(loss.item())
            pt_sum += float(pt_loss.item())
            pr_sum += float(pr_loss.item())
            steps += 1

        sched_bb.step()
        ep_s = time.perf_counter() - t_ep0

        val_m = evaluate_dataset(model, val_ds, args.batch_size * 2, device)
        hold_m = evaluate_dataset(model, holdout_ds, args.batch_size * 2, device)

        # Select strictly on val split (zero holdout leakage)
        sel_score = 0.5 * val_m["mv_top12"] + 0.5 * val_m["spearman_mean"]
        marker = ""
        if sel_score > best_bb_score:
            best_bb_score = sel_score
            best_bb_state = {k: v.detach().cpu().clone() for k, v in model.state_dict().items()}
            best_bb_epoch = epoch
            marker = " *"

        print(
            f"Epoch {epoch:02d}/{args.epochs_backbone:02d} ({ep_s:.2f}s) "
            f"loss={loss_sum/steps:.4f} (pt={pt_sum/steps:.4f}, pair={pr_sum/steps:.4f}){marker}"
        )
        print(format_metrics_line("val    ", val_m, include_lh=False))
        print(format_metrics_line("holdout", hold_m, include_lh=False))
        print(format_gap_line(val_m, hold_m, include_lh=False))

    assert best_bb_state is not None
    model.load_state_dict(best_bb_state)
    print(f"\nLoaded best Stage 2A backbone from epoch {best_bb_epoch} (val sel={best_bb_score:.4f})")

    # Stage 2B: Train nonlinear pruning head on frozen backbone
    if config.has_prune_head and args.epochs_prune > 0:
        for name, p in model.named_parameters():
            p.requires_grad_(name.startswith(("p1.", "p2.")))

        prune_params = [p for p in model.parameters() if p.requires_grad]
        opt_pr = torch.optim.AdamW(
            prune_params, lr=args.lr_prune, weight_decay=args.weight_decay
        )
        sched_pr = torch.optim.lr_scheduler.CosineAnnealingLR(
            opt_pr, T_max=max(1, args.epochs_prune), eta_min=args.lr_prune * 0.05
        )

        best_pr_score = -1e9
        best_pr_state: dict[str, torch.Tensor] | None = None
        best_pr_epoch = 0

        print("\n=== Stage 2B: Training Nonlinear Pruning Head ===")
        for epoch in range(1, args.epochs_prune + 1):
            model.train()
            loss_sum = 0.0
            ln_sum = 0.0
            pr_sum = 0.0
            steps = 0
            t_ep0 = time.perf_counter()

            for batch in iter_csr_batches(
                train_ds, args.batch_size, shuffle=True, rng=rng, device=device
            ):
                opt_pr.zero_grad(set_to_none=True)
                loss, ln_loss, pr_loss = compute_prune_head_loss(model, batch)
                loss.backward()
                torch.nn.utils.clip_grad_norm_(prune_params, max_norm=1.0)
                opt_pr.step()

                loss_sum += float(loss.item())
                ln_sum += float(ln_loss.item())
                pr_sum += float(pr_loss.item())
                steps += 1

            sched_pr.step()
            ep_s = time.perf_counter() - t_ep0

            val_m = evaluate_dataset(model, val_ds, args.batch_size * 2, device)
            hold_m = evaluate_dataset(model, holdout_ds, args.batch_size * 2, device)

            # Select strictly on val LearnedHead Top12 + Top8
            sel_score = 0.7 * val_m["lh_top12"] + 0.3 * val_m["lh_top8"]
            marker = ""
            if sel_score > best_pr_score:
                best_pr_score = sel_score
                best_pr_state = {k: v.detach().cpu().clone() for k, v in model.state_dict().items()}
                best_pr_epoch = epoch
                marker = " *"

            print(
                f"Prune Epoch {epoch:02d}/{args.epochs_prune:02d} ({ep_s:.2f}s) "
                f"loss={loss_sum/steps:.4f} (listnet={ln_sum/steps:.4f}, pair={pr_sum/steps:.4f}){marker}"
            )
            print(format_metrics_line("val    ", val_m, include_lh=True))
            print(format_metrics_line("holdout", hold_m, include_lh=True))
            print(format_gap_line(val_m, hold_m, include_lh=True))

        assert best_pr_state is not None
        model.load_state_dict(best_pr_state)
        print(
            f"\nLoaded best Stage 2B prune head from epoch {best_pr_epoch} "
            f"(val sel={best_pr_score:.4f})"
        )

    train_elapsed = time.perf_counter() - t_train0
    final_val = evaluate_dataset(model, val_ds, args.batch_size * 2, device)
    final_hold = evaluate_dataset(model, holdout_ds, args.batch_size * 2, device)

    print("\n=== Final Evaluation Summary ===")
    print(format_metrics_line("val    ", final_val, include_lh=config.has_prune_head))
    print(format_metrics_line("holdout", final_hold, include_lh=config.has_prune_head))
    print(format_gap_line(final_val, final_hold, include_lh=config.has_prune_head))

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    ckpt_path = out_dir / "checkpoint.pt"
    torch.save(
        {
            "config": vars(config),
            "state_dict": {k: v.cpu() for k, v in model.state_dict().items()},
            "val_metrics": final_val,
            "holdout_metrics": final_hold,
        },
        ckpt_path,
    )

    manifest_path = export_vgc_pruner_v1(
        model,
        out_dir / "model.json",
        weights_filename="model.bin",
        extra_metadata={
            "paramCount": param_count,
            "device": str(device),
            "trainSeconds": round(train_elapsed, 2),
            "valMetrics": final_val,
            "holdoutMetrics": final_hold,
        },
    )
    fixture_path = (
        Path(args.parity_fixture)
        if args.parity_fixture
        else out_dir / "parity_fixture.json"
    )
    write_parity_fixture(model, val_ds, fixture_path, state_index=0)

    total_elapsed = time.perf_counter() - t_total0
    print(
        f"\nExported vgc-pruner-v1 model to {manifest_path} (+ model.bin) "
        f"and parity fixture to {fixture_path}. "
        f"Train time={train_elapsed:.2f}s, Total time={total_elapsed:.2f}s"
    )


if __name__ == "__main__":
    main()
