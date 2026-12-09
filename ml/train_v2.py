"""Two-stage self-supervised 9x16 world model + hybrid cold-start prune head training for vgc-pruner-v2."""

from __future__ import annotations

import argparse
import copy
import glob
import json
import math
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Iterator, Sequence

import numpy as np
import torch
import torch.nn.functional as F

from export_v2 import export_vgc_pruner_v2
from model_v2 import (
    KEY_FIELD_PAIRWISE_COLS,
    KEY_MON_PAIRWISE_COLS,
    WORLD_ENTITY_COUNT,
    WORLD_ENTITY_DIM,
    WORLD_GLOBAL_FIELD_NAMES,
    WORLD_MON_FIELD_NAMES,
    PrunerV2Config,
    VgcPrunerV2,
)

# Category indices matching scripts/collect-step2-data.mjs
CAT_ATTACK = 0
CAT_PROTECT = 1
CAT_SWITCH = 2
CAT_SPEEDCTRL = 3
CATEGORY_NAMES: tuple[str, ...] = ("Attack", "Protect", "Switch", "SpeedCtrl")


def set_seed(seed: int) -> None:
    np.random.seed(seed)
    torch.manual_seed(seed)
    if torch.cuda.is_available():
        torch.cuda.manual_seed_all(seed)


def _rankdata_average(arr: np.ndarray) -> np.ndarray:
    """Compute average ranks (1..n) matching scipy.stats.rankdata."""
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
    if np.all(x == x[0]):
        return 0.0
    rx = _rankdata_average(x)
    ry = _rankdata_average(y)
    return _pearson_1d(rx, ry)


def _benchmark_device(dev: torch.device, model_cfg: PrunerV2Config) -> float:
    """Measure ms/batch for one forward+backward world-model step on a synthetic CSR batch."""
    set_seed(0)
    m = VgcPrunerV2(model_cfg).to(dev)
    B = 64
    A_per = 96
    ent = torch.randn(B, model_cfg.entity_count, model_cfg.entity_dim, device=dev)
    act = torch.randn(B * A_per, model_cfg.action_dim, device=dev)
    targ = torch.randn(B * A_per, model_cfg.entity_count, model_cfg.world_entity_dim, device=dev)
    sidx = torch.arange(B, device=dev).repeat_interleave(A_per)
    opt = torch.optim.AdamW(m.parameters(), lr=1e-3)

    def sync() -> None:
        if dev.type == "mps":
            torch.mps.synchronize()
        elif dev.type == "cuda":
            torch.cuda.synchronize()

    for _ in range(3):
        opt.zero_grad(set_to_none=True)
        out = m(ent, act, sidx, compute_world=True, compute_prune=False)
        loss = F.smooth_l1_loss(out["pred_world"], targ)  # type: ignore[arg-type]
        loss.backward()
        opt.step()
    sync()

    t0 = time.perf_counter()
    iters = 15
    for _ in range(iters):
        opt.zero_grad(set_to_none=True)
        out = m(ent, act, sidx, compute_world=True, compute_prune=False)
        loss = F.smooth_l1_loss(out["pred_world"], targ)  # type: ignore[arg-type]
        loss.backward()
        opt.step()
    sync()
    return ((time.perf_counter() - t0) * 1000.0) / iters


def resolve_device(requested: str, config: PrunerV2Config) -> tuple[torch.device, dict[str, float]]:
    """Resolve training device (auto|cuda|mps|cpu) and benchmark cpu vs mps when relevant."""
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


# ---------------------------------------------------------------------------
# Stage 1 Dataset: World Model 9x16 CSR Shards
# ---------------------------------------------------------------------------

@dataclass
class WorldModelDataset:
    entities: np.ndarray  # [N_states, 9, entity_dim] float32
    actions: np.ndarray  # [N_actions, action_dim] float32
    world_targets: np.ndarray  # [N_actions, 9, 16] float32
    offsets: np.ndarray  # [N_states + 1] int64
    schema_version: int
    entity_count: int
    entity_dim: int
    action_dim: int
    world_entity_dim: int
    split_names: list[str]

    @property
    def num_states(self) -> int:
        return int(self.entities.shape[0])

    @property
    def total_actions(self) -> int:
        return int(self.actions.shape[0])


def _load_single_world_shard(
    shard_dir: Path,
) -> tuple[dict[str, Any], np.ndarray, np.ndarray, np.ndarray, np.ndarray]:
    meta_path = shard_dir / "meta.json"
    if not meta_path.exists():
        raise FileNotFoundError(f"Missing meta.json in world-model shard {shard_dir}")
    meta = json.loads(meta_path.read_text(encoding="utf-8"))

    num_states = int(meta["numStates"])
    total_actions = int(meta["totalActions"])
    entity_count = int(meta.get("entityCount", WORLD_ENTITY_COUNT))
    entity_dim = int(meta["entityDim"])
    action_dim = int(meta["actionDim"])
    world_dim = int(meta.get("worldEntityDim", WORLD_ENTITY_DIM))

    entities = np.fromfile(shard_dir / "entities.f32", dtype="<f4").astype(np.float32, copy=False)
    actions = np.fromfile(shard_dir / "actions.f32", dtype="<f4").astype(np.float32, copy=False)
    targets = np.fromfile(shard_dir / "world_targets.f32", dtype="<f4").astype(np.float32, copy=False)
    offsets = np.fromfile(shard_dir / "offsets.i32", dtype="<i4").astype(np.int64, copy=False)

    if entities.size != num_states * entity_count * entity_dim:
        raise ValueError(f"{shard_dir}/entities.f32 size mismatch")
    if actions.size != total_actions * action_dim:
        raise ValueError(f"{shard_dir}/actions.f32 size mismatch")
    if targets.size != total_actions * entity_count * world_dim:
        raise ValueError(f"{shard_dir}/world_targets.f32 size mismatch")
    if offsets.size != num_states + 1 or offsets[0] != 0 or offsets[-1] != total_actions:
        raise ValueError(f"{shard_dir}/offsets.i32 invalid")

    entities = entities.reshape(num_states, entity_count, entity_dim)
    actions = actions.reshape(total_actions, action_dim)
    targets = targets.reshape(total_actions, entity_count, world_dim)

    for label, arr in (("entities", entities), ("actions", actions), ("world_targets", targets)):
        if not np.all(np.isfinite(arr)):
            raise ValueError(f"Non-finite values in {shard_dir}/{label}")

    return meta, entities, actions, targets, offsets


def load_world_shards(shard_dirs: Sequence[str | Path]) -> WorldModelDataset:
    if not shard_dirs:
        raise ValueError("At least one world-model shard directory is required")

    entities_list: list[np.ndarray] = []
    actions_list: list[np.ndarray] = []
    targets_list: list[np.ndarray] = []
    offsets_list: list[np.ndarray] = []
    split_names: list[str] = []

    ref_dims: tuple[int, int, int, int, int] | None = None
    action_cursor = 0

    for raw_dir in shard_dirs:
        shard_dir = Path(raw_dir)
        meta, ent, act, targ, off = _load_single_world_shard(shard_dir)
        dims = (
            int(meta.get("schemaVersion", 1)),
            int(meta.get("entityCount", WORLD_ENTITY_COUNT)),
            int(meta["entityDim"]),
            int(meta["actionDim"]),
            int(meta.get("worldEntityDim", WORLD_ENTITY_DIM)),
        )
        if ref_dims is None:
            ref_dims = dims
        elif dims != ref_dims:
            raise ValueError(f"Shard {shard_dir} schema/dims {dims} != {ref_dims}")

        entities_list.append(ent)
        actions_list.append(act)
        targets_list.append(targ)
        split_names.append(str(meta.get("split", "unknown")))

        if not offsets_list:
            offsets_list.append(off)
        else:
            offsets_list.append(off[1:] + action_cursor)
        action_cursor += int(off[-1])

    assert ref_dims is not None
    entities = np.concatenate(entities_list, axis=0) if len(entities_list) > 1 else entities_list[0]
    actions = np.concatenate(actions_list, axis=0) if len(actions_list) > 1 else actions_list[0]
    targets = np.concatenate(targets_list, axis=0) if len(targets_list) > 1 else targets_list[0]
    offsets = np.concatenate(offsets_list, axis=0) if len(offsets_list) > 1 else offsets_list[0]

    return WorldModelDataset(
        entities=entities,
        actions=actions,
        world_targets=targets,
        offsets=offsets,
        schema_version=ref_dims[0],
        entity_count=ref_dims[1],
        entity_dim=ref_dims[2],
        action_dim=ref_dims[3],
        world_entity_dim=ref_dims[4],
        split_names=split_names,
    )


def compute_world_normalization_stats(
    dataset: WorldModelDataset,
    *,
    std_eps: float = 1e-5,
    world_std_floor: float = 0.05,
) -> dict[str, torch.Tensor]:
    """Compute entity/action mean/std and per-column world_target_std strictly on train split."""
    ent64 = dataset.entities.reshape(-1, dataset.entity_dim).astype(np.float64)
    act64 = dataset.actions.astype(np.float64)
    targ64 = dataset.world_targets.reshape(-1, dataset.entity_count * dataset.world_entity_dim).astype(
        np.float64
    )

    e_mean = torch.from_numpy(ent64.mean(axis=0).astype(np.float32))
    e_std = torch.from_numpy(np.maximum(ent64.std(axis=0, ddof=0), std_eps).astype(np.float32))
    a_mean = torch.from_numpy(act64.mean(axis=0).astype(np.float32))
    a_std = torch.from_numpy(np.maximum(act64.std(axis=0, ddof=0), std_eps).astype(np.float32))

    targ_std_flat = np.maximum(targ64.std(axis=0, ddof=0), world_std_floor).astype(np.float32)
    w_std = torch.from_numpy(targ_std_flat.reshape(dataset.entity_count, dataset.world_entity_dim))

    return {
        "entity_mean": e_mean,
        "entity_std": e_std,
        "action_mean": a_mean,
        "action_std": a_std,
        "world_target_std": w_std,
    }


@dataclass
class WorldCSRBatch:
    entities: torch.Tensor
    actions: torch.Tensor
    world_targets: torch.Tensor
    state_idx: torch.Tensor
    starts: torch.Tensor
    lengths: torch.Tensor


def iter_world_csr_batches(
    dataset: WorldModelDataset,
    batch_size: int,
    *,
    shuffle: bool,
    rng: np.random.Generator | None = None,
    device: torch.device | str = "cpu",
) -> Iterator[WorldCSRBatch]:
    n_states = dataset.num_states
    indices = np.arange(n_states, dtype=np.int64)
    if shuffle:
        if rng is None:
            rng = np.random.default_rng()
        rng.shuffle(indices)

    offsets = dataset.offsets
    entities_np = dataset.entities
    actions_np = dataset.actions
    targets_np = dataset.world_targets
    dev = torch.device(device)

    for start_pos in range(0, n_states, batch_size):
        batch_ids = indices[start_pos : start_pos + batch_size]
        B = len(batch_ids)
        s_starts = offsets[batch_ids]
        s_ends = offsets[batch_ids + 1]
        lengths_np = (s_ends - s_starts).astype(np.int64)

        batch_ent = torch.from_numpy(np.ascontiguousarray(entities_np[batch_ids]))
        batch_act = torch.from_numpy(np.concatenate([actions_np[s:e] for s, e in zip(s_starts, s_ends)], axis=0))
        batch_targ = torch.from_numpy(
            np.concatenate([targets_np[s:e] for s, e in zip(s_starts, s_ends)], axis=0)
        )

        state_idx_np = np.repeat(np.arange(B, dtype=np.int64), lengths_np)
        batch_state_idx = torch.from_numpy(state_idx_np)
        starts_np = np.zeros(B, dtype=np.int64)
        if B > 1:
            starts_np[1:] = np.cumsum(lengths_np[:-1])
        batch_starts = torch.from_numpy(starts_np)
        batch_lengths = torch.from_numpy(lengths_np)

        if dev.type != "cpu":
            batch_ent = batch_ent.to(dev)
            batch_act = batch_act.to(dev)
            batch_targ = batch_targ.to(dev)
            batch_state_idx = batch_state_idx.to(dev)
            batch_starts = batch_starts.to(dev)
            batch_lengths = batch_lengths.to(dev)

        yield WorldCSRBatch(
            entities=batch_ent,
            actions=batch_act,
            world_targets=batch_targ,
            state_idx=batch_state_idx,
            starts=batch_starts,
            lengths=batch_lengths,
        )


def _build_key_world_mask(device: torch.device) -> torch.Tensor:
    """Boolean [9, 16] mask of key action-differentiating columns for within-state pairwise loss."""
    mask = torch.zeros((WORLD_ENTITY_COUNT, WORLD_ENTITY_DIM), dtype=torch.bool, device=device)
    for col in KEY_MON_PAIRWISE_COLS:
        mask[0:8, col] = True
    for col in KEY_FIELD_PAIRWISE_COLS:
        mask[8, col] = True
    return mask


def compute_world_model_loss(
    model: VgcPrunerV2,
    batch: WorldCSRBatch,
    key_mask: torch.Tensor,
    *,
    pairs_per_state: int = 24,
    pair_weight: float = 1.0,
) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
    """Balanced SmoothL1 over 9x16 objective dims + within-state pairwise SmoothL1 on key columns."""
    out = model(batch.entities, batch.actions, batch.state_idx, compute_world=True, compute_prune=False)
    pred = out["pred_world"]
    assert pred is not None

    scale = model.world_target_std.unsqueeze(0)  # [1, 9, 16]
    diff_norm = (pred - batch.world_targets) / scale
    point_loss = F.smooth_l1_loss(diff_norm, torch.zeros_like(diff_norm), beta=0.5)

    valid = batch.lengths >= 2
    if valid.any() and pairs_per_state > 0 and pair_weight > 0.0:
        v_starts = batch.starts[valid]
        v_lengths = batch.lengths[valid]
        Bv = int(v_starts.shape[0])
        dev = pred.device

        r1 = torch.rand((Bv, pairs_per_state), device=dev)
        r2 = torch.rand((Bv, pairs_per_state), device=dev)
        u1 = torch.clamp((r1 * v_lengths.unsqueeze(1)).long(), max=v_lengths.unsqueeze(1) - 1)
        step = 1 + torch.clamp(
            (r2 * (v_lengths.unsqueeze(1) - 1)).long(), max=v_lengths.unsqueeze(1) - 2
        )
        u2 = (u1 + step) % v_lengths.unsqueeze(1)

        idx1 = (v_starts.unsqueeze(1) + u1).reshape(-1)
        idx2 = (v_starts.unsqueeze(1) + u2).reshape(-1)

        pred_key = pred[:, key_mask]
        targ_key = batch.world_targets[:, key_mask]
        scale_key = model.world_target_std[key_mask].unsqueeze(0)

        diff_pred = (pred_key[idx1] - pred_key[idx2]) / scale_key
        diff_targ = (targ_key[idx1] - targ_key[idx2]) / scale_key
        pair_loss = F.smooth_l1_loss(diff_pred, diff_targ, beta=0.5)
    else:
        pair_loss = pred.new_zeros(())

    total = point_loss + pair_weight * pair_loss
    return total, point_loss, pair_loss


@torch.no_grad()
def evaluate_world_model(
    model: VgcPrunerV2,
    dataset: WorldModelDataset,
    batch_size: int,
    device: torch.device,
) -> dict[str, Any]:
    """Evaluate per-group R^2 and within-state Spearman on 9x16 objective world targets."""
    model.eval()
    n_act = dataset.total_actions
    pred_all = np.empty((n_act, dataset.entity_count, dataset.world_entity_dim), dtype=np.float32)

    cursor = 0
    for batch in iter_world_csr_batches(dataset, batch_size, shuffle=False, device=device):
        out = model(
            batch.entities, batch.actions, batch.state_idx, compute_world=True, compute_prune=False
        )
        pw = out["pred_world"]
        assert pw is not None
        m = int(pw.shape[0])
        pred_all[cursor : cursor + m] = pw.cpu().numpy()
        cursor += m
    assert cursor == n_act

    targ = dataset.world_targets
    # Per-(row, col) global R^2 for active columns (target std > 1e-4)
    r2_grid = np.full((9, 16), np.nan, dtype=np.float64)
    for r in range(9):
        for c in range(16):
            y = targ[:, r, c].astype(np.float64)
            if y.std() < 1e-4:
                continue
            yhat = pred_all[:, r, c].astype(np.float64)
            ss_res = float(np.sum((y - yhat) ** 2))
            ss_tot = float(np.sum((y - y.mean()) ** 2))
            r2_grid[r, c] = 1.0 - (ss_res / max(ss_tot, 1e-12))

    # Group R^2 summaries
    def mean_valid(arr: np.ndarray) -> float:
        vals = arr[np.isfinite(arr)]
        return float(vals.mean()) if vals.size > 0 else 0.0

    r2_groups = {
        "hp_cvar": mean_valid(r2_grid[0:8, [0, 1, 15]]),
        "alive_sw": mean_valid(r2_grid[0:8, [2, 3, 4, 5]]),
        "off_thr_spd": mean_valid(r2_grid[0:8, [7, 8, 9]]),
        "status_vol": mean_valid(r2_grid[0:8, [10, 11, 12, 13, 14]]),
        "field": mean_valid(r2_grid[8, :]),
    }
    r2_active_mean = mean_valid(r2_grid)

    # Key-column R^2 (averaged across own/foe active & bench 0..7)
    key_col_indices = {
        "deltaHpFrac": (list(range(8)), 0),
        "deltaAlive": (list(range(8)), 3),
        "switchedThisTurn": (list(range(8)), 5),
        "postMaxOffense": (list(range(8)), 7),
        "postMaxThreat": (list(range(8)), 8),
        "underPressureHpAfter": (list(range(8)), 15),
        "deltaOwnTailwind": ([8], 3),
        "deltaTrickRoom": ([8], 5),
    }
    key_r2 = {name: mean_valid(r2_grid[rows, col]) for name, (rows, col) in key_col_indices.items()}

    # Within-state Spearman on key action-differentiating columns (own active 0..1, own bench 2..3, field 8)
    spearman_buckets: dict[str, list[float]] = {k: [] for k in key_col_indices}
    offsets = dataset.offsets
    for s in range(dataset.num_states):
        st, en = int(offsets[s]), int(offsets[s + 1])
        if en - st < 2:
            continue
        p_s = pred_all[st:en]
        y_s = targ[st:en]
        # Own/foe active slots (0,1,4,5) + bench (2,3,6,7) for mon columns; row 8 for field
        for name, (rows, col) in key_col_indices.items():
            for r in rows:
                sc = _spearman_1d(p_s[:, r, col].astype(np.float64), y_s[:, r, col].astype(np.float64))
                if sc is not None:
                    spearman_buckets[name].append(sc)

    key_spearman = {
        name: float(np.mean(vals)) if vals else 0.0 for name, vals in spearman_buckets.items()
    }
    core_keys = (
        "postMaxOffense",
        "postMaxThreat",
        "underPressureHpAfter",
        "deltaHpFrac",
        "switchedThisTurn",
    )
    core_spear_mean = float(np.mean([key_spearman[k] for k in core_keys]))
    core_r2_mean = float(np.mean([key_r2[k] for k in core_keys]))

    return {
        "r2_active_mean": r2_active_mean,
        "r2_groups": r2_groups,
        "key_r2": key_r2,
        "key_spearman": key_spearman,
        "core_r2_mean": core_r2_mean,
        "core_spearman_mean": core_spear_mean,
    }


def format_world_metrics(tag: str, m: dict[str, Any]) -> str:
    g = m["r2_groups"]
    kr = m["key_r2"]
    ks = m["key_spearman"]
    return (
        f"  [{tag}] R2_act={m['r2_active_mean']:.3f} "
        f"(hp={g['hp_cvar']:.3f}, alv/sw={g['alive_sw']:.3f}, off/thr={g['off_thr_spd']:.3f}, "
        f"stat={g['status_vol']:.3f}, fld={g['field']:.3f}) | "
        f"Core R2/Spear: off={kr['postMaxOffense']:.3f}/{ks['postMaxOffense']:.3f} "
        f"thr={kr['postMaxThreat']:.3f}/{ks['postMaxThreat']:.3f} "
        f"cvar={kr['underPressureHpAfter']:.3f}/{ks['underPressureHpAfter']:.3f} "
        f"dHp={kr['deltaHpFrac']:.3f}/{ks['deltaHpFrac']:.3f} "
        f"sw={kr['switchedThisTurn']:.3f}/{ks['switchedThisTurn']:.3f}"
    )


# ---------------------------------------------------------------------------
# Stage 2 Datasets: Replays + Exact Endgames
# ---------------------------------------------------------------------------

@dataclass
class ReplayStep2Dataset:
    entities: np.ndarray  # [N, 9, entity_dim] float32
    actions: np.ndarray  # [M, action_dim] float32
    offsets: np.ndarray  # [N+1] int64
    human_action_idx: np.ndarray  # [N] int64
    categories: np.ndarray  # [N] uint8
    action_categories: np.ndarray  # [M] uint8
    schema_version: int
    entity_count: int
    entity_dim: int
    action_dim: int
    meta: dict[str, Any]

    @property
    def num_states(self) -> int:
        return int(self.entities.shape[0])

    @property
    def total_actions(self) -> int:
        return int(self.actions.shape[0])


@dataclass
class EndgameStep2Dataset:
    entities: np.ndarray  # [N, 9, entity_dim] float32
    actions: np.ndarray  # [M, action_dim] float32
    offsets: np.ndarray  # [N+1] int64
    eq_weights: np.ndarray  # [M] float32
    br_mask: np.ndarray  # [M] uint8
    action_evs: np.ndarray  # [M] float32
    schema_version: int
    entity_count: int
    entity_dim: int
    action_dim: int
    meta: dict[str, Any]

    @property
    def num_states(self) -> int:
        return int(self.entities.shape[0])

    @property
    def total_actions(self) -> int:
        return int(self.actions.shape[0])


def load_replay_step2_dataset(data_dir: str | Path) -> ReplayStep2Dataset:
    d = Path(data_dir)
    meta = json.loads((d / "meta.json").read_text(encoding="utf-8"))
    if meta.get("heldOutOverlap", 0) != 0:
        raise ValueError(f"Refusing replay dataset with non-zero heldOutOverlap: {meta['heldOutOverlap']}")

    n = int(meta["numStates"])
    m = int(meta["totalActions"])
    sv = int(meta.get("schemaVersion", 1))
    ec = int(meta.get("entityCount", 9))
    ed = int(meta["entityDim"])
    ad = int(meta["actionDim"])

    entities = np.fromfile(d / "entities.f32", dtype="<f4").astype(np.float32, copy=False).reshape(n, ec, ed)
    actions = np.fromfile(d / "actions.f32", dtype="<f4").astype(np.float32, copy=False).reshape(m, ad)
    offsets = np.fromfile(d / "offsets.i32", dtype="<i4").astype(np.int64, copy=False)
    human_idx = np.fromfile(d / "human_action_idx.i32", dtype="<i4").astype(np.int64, copy=False)
    categories = np.fromfile(d / "categories.u8", dtype=np.uint8)
    act_cats = np.fromfile(d / "action_categories.u8", dtype=np.uint8)

    if offsets.size != n + 1 or offsets[0] != 0 or offsets[-1] != m:
        raise ValueError(f"{d}/offsets.i32 invalid")
    if human_idx.size != n or categories.size != n or act_cats.size != m:
        raise ValueError(f"{d} replay label sizes invalid")
    if not np.all(np.isfinite(entities)) or not np.all(np.isfinite(actions)):
        raise ValueError(f"Non-finite inputs in {d}")

    return ReplayStep2Dataset(
        entities=entities,
        actions=actions,
        offsets=offsets,
        human_action_idx=human_idx,
        categories=categories,
        action_categories=act_cats,
        schema_version=sv,
        entity_count=ec,
        entity_dim=ed,
        action_dim=ad,
        meta=meta,
    )


def load_endgame_step2_dataset(data_dir: str | Path) -> EndgameStep2Dataset:
    d = Path(data_dir)
    meta = json.loads((d / "meta.json").read_text(encoding="utf-8"))
    if meta.get("zeroHoldoutLeakage") is False:
        raise ValueError(f"Refusing endgame dataset with zeroHoldoutLeakage=false in {d}")

    n = int(meta["numStates"])
    m = int(meta["totalActions"])
    sv = int(meta.get("schemaVersion", 1))
    ec = int(meta.get("entityCount", 9))
    ed = int(meta["entityDim"])
    ad = int(meta["actionDim"])

    entities = np.fromfile(d / "entities.f32", dtype="<f4").astype(np.float32, copy=False).reshape(n, ec, ed)
    actions = np.fromfile(d / "actions.f32", dtype="<f4").astype(np.float32, copy=False).reshape(m, ad)
    offsets = np.fromfile(d / "offsets.i32", dtype="<i4").astype(np.int64, copy=False)
    eq_weights = np.fromfile(d / "eq_weights.f32", dtype="<f4").astype(np.float32, copy=False)
    br_mask = np.fromfile(d / "br_mask.u8", dtype=np.uint8)
    action_evs = np.fromfile(d / "action_evs.f32", dtype="<f4").astype(np.float32, copy=False)

    if offsets.size != n + 1 or offsets[0] != 0 or offsets[-1] != m:
        raise ValueError(f"{d}/offsets.i32 invalid")
    if eq_weights.size != m or br_mask.size != m or action_evs.size != m:
        raise ValueError(f"{d} endgame label sizes invalid")
    for label, arr in (
        ("entities", entities),
        ("actions", actions),
        ("eq_weights", eq_weights),
        ("action_evs", action_evs),
    ):
        if not np.all(np.isfinite(arr)):
            raise ValueError(f"Non-finite values in {d}/{label}")

    return EndgameStep2Dataset(
        entities=entities,
        actions=actions,
        offsets=offsets,
        eq_weights=eq_weights,
        br_mask=br_mask,
        action_evs=action_evs,
        schema_version=sv,
        entity_count=ec,
        entity_dim=ed,
        action_dim=ad,
        meta=meta,
    )


@dataclass
class ReplayBatch:
    entities: torch.Tensor
    actions: torch.Tensor
    state_idx: torch.Tensor
    starts: torch.Tensor
    lengths: torch.Tensor
    human_action_idx: torch.Tensor
    categories: torch.Tensor


@dataclass
class EndgameBatch:
    entities: torch.Tensor
    actions: torch.Tensor
    state_idx: torch.Tensor
    starts: torch.Tensor
    lengths: torch.Tensor
    eq_weights: torch.Tensor
    br_mask: torch.Tensor
    action_evs: torch.Tensor


def iter_replay_batches(
    dataset: ReplayStep2Dataset,
    batch_size: int,
    *,
    shuffle: bool,
    rng: np.random.Generator | None = None,
    device: torch.device | str = "cpu",
) -> Iterator[ReplayBatch]:
    n_states = dataset.num_states
    indices = np.arange(n_states, dtype=np.int64)
    if shuffle:
        if rng is None:
            rng = np.random.default_rng()
        rng.shuffle(indices)

    offsets = dataset.offsets
    dev = torch.device(device)

    for start_pos in range(0, n_states, batch_size):
        batch_ids = indices[start_pos : start_pos + batch_size]
        B = len(batch_ids)
        s_starts = offsets[batch_ids]
        s_ends = offsets[batch_ids + 1]
        lengths_np = (s_ends - s_starts).astype(np.int64)

        b_ent = torch.from_numpy(np.ascontiguousarray(dataset.entities[batch_ids]))
        b_act = torch.from_numpy(
            np.concatenate([dataset.actions[s:e] for s, e in zip(s_starts, s_ends)], axis=0)
        )
        b_sidx = torch.from_numpy(np.repeat(np.arange(B, dtype=np.int64), lengths_np))
        starts_np = np.zeros(B, dtype=np.int64)
        if B > 1:
            starts_np[1:] = np.cumsum(lengths_np[:-1])
        b_starts = torch.from_numpy(starts_np)
        b_lengths = torch.from_numpy(lengths_np)
        b_hidx = torch.from_numpy(np.ascontiguousarray(dataset.human_action_idx[batch_ids]))
        b_cats = torch.from_numpy(np.ascontiguousarray(dataset.categories[batch_ids].astype(np.int64)))

        if dev.type != "cpu":
            b_ent = b_ent.to(dev)
            b_act = b_act.to(dev)
            b_sidx = b_sidx.to(dev)
            b_starts = b_starts.to(dev)
            b_lengths = b_lengths.to(dev)
            b_hidx = b_hidx.to(dev)
            b_cats = b_cats.to(dev)

        yield ReplayBatch(
            entities=b_ent,
            actions=b_act,
            state_idx=b_sidx,
            starts=b_starts,
            lengths=b_lengths,
            human_action_idx=b_hidx,
            categories=b_cats,
        )


def iter_endgame_batches(
    dataset: EndgameStep2Dataset,
    batch_size: int,
    *,
    shuffle: bool,
    rng: np.random.Generator | None = None,
    device: torch.device | str = "cpu",
) -> Iterator[EndgameBatch]:
    n_states = dataset.num_states
    indices = np.arange(n_states, dtype=np.int64)
    if shuffle:
        if rng is None:
            rng = np.random.default_rng()
        rng.shuffle(indices)

    offsets = dataset.offsets
    dev = torch.device(device)

    for start_pos in range(0, n_states, batch_size):
        batch_ids = indices[start_pos : start_pos + batch_size]
        B = len(batch_ids)
        s_starts = offsets[batch_ids]
        s_ends = offsets[batch_ids + 1]
        lengths_np = (s_ends - s_starts).astype(np.int64)

        b_ent = torch.from_numpy(np.ascontiguousarray(dataset.entities[batch_ids]))
        b_act = torch.from_numpy(
            np.concatenate([dataset.actions[s:e] for s, e in zip(s_starts, s_ends)], axis=0)
        )
        b_eq = torch.from_numpy(
            np.concatenate([dataset.eq_weights[s:e] for s, e in zip(s_starts, s_ends)], axis=0)
        )
        b_br = torch.from_numpy(
            np.concatenate([dataset.br_mask[s:e] for s, e in zip(s_starts, s_ends)], axis=0)
        )
        b_ev = torch.from_numpy(
            np.concatenate([dataset.action_evs[s:e] for s, e in zip(s_starts, s_ends)], axis=0)
        )
        b_sidx = torch.from_numpy(np.repeat(np.arange(B, dtype=np.int64), lengths_np))
        starts_np = np.zeros(B, dtype=np.int64)
        if B > 1:
            starts_np[1:] = np.cumsum(lengths_np[:-1])
        b_starts = torch.from_numpy(starts_np)
        b_lengths = torch.from_numpy(lengths_np)

        if dev.type != "cpu":
            b_ent = b_ent.to(dev)
            b_act = b_act.to(dev)
            b_sidx = b_sidx.to(dev)
            b_starts = b_starts.to(dev)
            b_lengths = b_lengths.to(dev)
            b_eq = b_eq.to(dev)
            b_br = b_br.to(dev)
            b_ev = b_ev.to(dev)

        yield EndgameBatch(
            entities=b_ent,
            actions=b_act,
            state_idx=b_sidx,
            starts=b_starts,
            lengths=b_lengths,
            eq_weights=b_eq,
            br_mask=b_br,
            action_evs=b_ev,
        )


def compute_category_weights(
    categories: np.ndarray,
    boosted_weights: tuple[float, float, float, float] = (1.0, 1.1, 1.35, 1.15),
) -> torch.Tensor:
    """Return balanced per-category weights [Attack, Protect, Switch, SpeedCtrl] without flooding Protect/Switch."""
    del categories
    return torch.tensor(boosted_weights, dtype=torch.float32)


def compute_replay_prune_loss(
    model: VgcPrunerV2,
    batch: ReplayBatch,
    cat_weights: torch.Tensor,
    *,
    tau: float = 1.0,
    detach_backbone: bool = False,
) -> torch.Tensor:
    """Category-weighted temperature-scaled Cross-Entropy over legal actions for human_action_idx."""
    out = model(
        batch.entities,
        batch.actions,
        batch.state_idx,
        compute_world=False,
        compute_prune=True,
        detach_prune_input=detach_backbone,
    )
    scores = out["prune_score"]
    assert scores is not None

    B = int(batch.lengths.shape[0])
    max_n = int(batch.lengths.max().item())
    dev = scores.device
    logits_pad = scores.new_full((B, max_n), -1e9)
    action_pos = torch.arange(scores.shape[0], device=dev) - batch.starts[batch.state_idx]
    logits_pad[batch.state_idx, action_pos] = scores / tau

    log_probs = F.log_softmax(logits_pad, dim=1)
    nll = -log_probs[torch.arange(B, device=dev), batch.human_action_idx]

    valid = (batch.lengths >= 2).float()
    w = cat_weights.to(dev)[batch.categories] * valid
    denom = w.sum().clamp(min=1e-6)
    return (nll * w).sum() / denom


def compute_endgame_prune_loss(
    model: VgcPrunerV2,
    batch: EndgameBatch,
    *,
    tau: float = 1.0,
    margin: float = 1.0,
    rank_weight: float = 1.0,
    good_tol: float = 0.05,
    bad_gap: float = 0.30,
    lethal_best_ev: float = 0.85,
    lethal_bad_ev: float = 0.25,
    lethal_weight: float = 2.0,
    detach_backbone: bool = False,
) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
    """Soft Cross-Entropy vs eq_weights + EV-gap-weighted pairwise margin loss with lethal blunder emphasis."""
    out = model(
        batch.entities,
        batch.actions,
        batch.state_idx,
        compute_world=False,
        compute_prune=True,
        detach_prune_input=detach_backbone,
    )
    scores = out["prune_score"]
    assert scores is not None

    B = int(batch.lengths.shape[0])
    max_n = int(batch.lengths.max().item())
    dev = scores.device
    action_pos = torch.arange(scores.shape[0], device=dev) - batch.starts[batch.state_idx]

    logits_pad = scores.new_full((B, max_n), -1e9)
    raw_scores_pad = scores.new_zeros((B, max_n))
    eq_pad = scores.new_zeros((B, max_n))
    ev_pad = scores.new_full((B, max_n), -1e9)
    mask_pad = torch.zeros((B, max_n), dtype=torch.bool, device=dev)

    logits_pad[batch.state_idx, action_pos] = scores / tau
    raw_scores_pad[batch.state_idx, action_pos] = scores
    eq_pad[batch.state_idx, action_pos] = batch.eq_weights
    ev_pad[batch.state_idx, action_pos] = batch.action_evs
    mask_pad[batch.state_idx, action_pos] = True

    eq_sum = eq_pad.sum(dim=1, keepdim=True).clamp(min=1e-8)
    target_dist = eq_pad / eq_sum
    log_probs = F.log_softmax(logits_pad, dim=1)
    safe_log_probs = torch.where(mask_pad, log_probs, torch.zeros_like(log_probs))
    soft_ce = -(target_dist * safe_log_probs).sum(dim=1).mean()

    # Pairwise margin ranking loss:
    # Enforce score(good_action) > score(bad_action) + margin whenever
    # ev_good >= best_ev - good_tol and ev_bad <= best_ev - bad_gap,
    # weighted by (ev_good - ev_bad), with extra lethal_weight (2.0) on winning states
    # where best_ev >= lethal_best_ev (0.85) and ev_bad <= lethal_bad_ev (0.25).
    best_ev = ev_pad.masked_fill(~mask_pad, -1e9).max(dim=1, keepdim=True).values  # [B, 1]
    good_mask = mask_pad & (ev_pad >= best_ev - good_tol)
    bad_mask = mask_pad & (ev_pad <= best_ev - bad_gap)
    pair_valid = good_mask.unsqueeze(2) & bad_mask.unsqueeze(1)  # [B, i(good), j(bad)]
    if pair_valid.any():
        score_diff = raw_scores_pad.unsqueeze(2) - raw_scores_pad.unsqueeze(1)
        hinge = F.relu(margin - score_diff)
        ev_diff = (ev_pad.unsqueeze(2) - ev_pad.unsqueeze(1)).clamp(min=0.0)
        lethal_mask = (best_ev.unsqueeze(2) >= lethal_best_ev) & (ev_pad.unsqueeze(1) <= lethal_bad_ev)
        pair_w = torch.where(lethal_mask, ev_diff * lethal_weight, ev_diff)
        weighted_hinge = torch.where(pair_valid, hinge * pair_w, torch.zeros_like(hinge))
        weight_sum = torch.where(pair_valid, pair_w, torch.zeros_like(pair_w)).sum().clamp(min=1e-6)
        margin_loss = weighted_hinge.sum() / weight_sum
    else:
        margin_loss = scores.new_zeros(())

    total = soft_ce + rank_weight * margin_loss
    return total, soft_ce, margin_loss


@torch.no_grad()
def evaluate_replays_step2(
    model: VgcPrunerV2,
    dataset: ReplayStep2Dataset,
    batch_size: int,
    device: torch.device,
) -> dict[str, Any]:
    """Compute Recall@8 and Recall@12 (overall + Protect/Switch/SpeedCtrl/Attack) on replays-val."""
    model.eval()
    n_act = dataset.total_actions
    scores_all = np.empty(n_act, dtype=np.float32)

    cursor = 0
    for batch in iter_replay_batches(dataset, batch_size, shuffle=False, device=device):
        out = model(
            batch.entities, batch.actions, batch.state_idx, compute_world=False, compute_prune=True
        )
        ps = out["prune_score"]
        assert ps is not None
        m = int(ps.shape[0])
        scores_all[cursor : cursor + m] = ps.cpu().numpy()
        cursor += m
    assert cursor == n_act

    r8_all: list[float] = []
    r12_all: list[float] = []
    cat_r8: dict[int, list[float]] = {0: [], 1: [], 2: [], 3: []}
    cat_r12: dict[int, list[float]] = {0: [], 1: [], 2: [], 3: []}

    offsets = dataset.offsets
    for s in range(dataset.num_states):
        st, en = int(offsets[s]), int(offsets[s + 1])
        order = np.argsort(-scores_all[st:en], kind="mergesort")
        target = int(dataset.human_action_idx[s])
        hit8 = 1.0 if target in order[: min(8, en - st)] else 0.0
        hit12 = 1.0 if target in order[: min(12, en - st)] else 0.0
        r8_all.append(hit8)
        r12_all.append(hit12)
        cat = int(dataset.categories[s])
        if cat in cat_r8:
            cat_r8[cat].append(hit8)
            cat_r12[cat].append(hit12)

    by_cat = {}
    for cid, cname in enumerate(CATEGORY_NAMES):
        by_cat[cname] = {
            "count": len(cat_r12[cid]),
            "r8": float(np.mean(cat_r8[cid])) if cat_r8[cid] else 0.0,
            "r12": float(np.mean(cat_r12[cid])) if cat_r12[cid] else 0.0,
        }

    return {
        "samples": dataset.num_states,
        "recall8": float(np.mean(r8_all)) if r8_all else 0.0,
        "recall12": float(np.mean(r12_all)) if r12_all else 0.0,
        "by_category": by_cat,
    }


@torch.no_grad()
def evaluate_endgames_step2(
    model: VgcPrunerV2,
    dataset: EndgameStep2Dataset,
    batch_size: int,
    device: torch.device,
    *,
    br_tolerance: float = 0.05,
) -> dict[str, Any]:
    """Compute EqWt@12, EqSet@12, OracBR@12, FalseSafe@12 (all + non-degenerate) on endgames-val."""
    model.eval()
    n_act = dataset.total_actions
    scores_all = np.empty(n_act, dtype=np.float32)

    cursor = 0
    for batch in iter_endgame_batches(dataset, batch_size, shuffle=False, device=device):
        out = model(
            batch.entities, batch.actions, batch.state_idx, compute_world=False, compute_prune=True
        )
        ps = out["prune_score"]
        assert ps is not None
        m = int(ps.shape[0])
        scores_all[cursor : cursor + m] = ps.cpu().numpy()
        cursor += m
    assert cursor == n_act

    eqwt_list: list[float] = []
    eqset_list: list[float] = []
    br_list: list[float] = []
    fs_list: list[float] = []
    nd_eqwt: list[float] = []
    nd_br: list[float] = []
    nd_fs: list[float] = []

    offsets = dataset.offsets
    for s in range(dataset.num_states):
        st, en = int(offsets[s]), int(offsets[s + 1])
        n = en - st
        order = np.argsort(-scores_all[st:en], kind="mergesort")
        top12 = set(int(i) for i in order[: min(12, n)])

        eq_s = dataset.eq_weights[st:en]
        br_s = dataset.br_mask[st:en]
        ev_s = dataset.action_evs[st:en]

        sup_idx = [i for i in range(n) if eq_s[i] > 1e-6]
        eqwt = float(sum(eq_s[i] for i in top12))
        eqset = float(sum(1 for i in sup_idx if i in top12) / len(sup_idx)) if sup_idx else 1.0
        br_hit = 1.0 if any(br_s[i] > 0 for i in top12) else 0.0

        best_in = max(float(ev_s[i]) for i in top12)
        outside = [float(ev_s[i]) for i in range(n) if i not in top12]
        best_out = max(outside) if outside else -1e9
        false_safe = 1.0 if (best_out - best_in) > br_tolerance else 0.0

        eqwt_list.append(eqwt)
        eqset_list.append(eqset)
        br_list.append(br_hit)
        fs_list.append(false_safe)

        if float(ev_s.max() - ev_s.min()) > br_tolerance:
            nd_eqwt.append(eqwt)
            nd_br.append(br_hit)
            nd_fs.append(false_safe)

    return {
        "states": dataset.num_states,
        "non_degen_states": len(nd_eqwt),
        "eqwt12": float(np.mean(eqwt_list)) if eqwt_list else 0.0,
        "eqset12": float(np.mean(eqset_list)) if eqset_list else 0.0,
        "oracbr12": float(np.mean(br_list)) if br_list else 0.0,
        "falsesafe12": float(np.mean(fs_list)) if fs_list else 0.0,
        "nd_eqwt12": float(np.mean(nd_eqwt)) if nd_eqwt else 0.0,
        "nd_oracbr12": float(np.mean(nd_br)) if nd_br else 0.0,
        "nd_falsesafe12": float(np.mean(nd_fs)) if nd_fs else 0.0,
    }


def compute_stage2_selection_score(rep_m: dict[str, Any], end_m: dict[str, Any]) -> float:
    """Combined replays-val + endgames-val selection objective in [0, 1]."""
    cats = rep_m["by_category"]
    all_cats = [cats[c]["r12"] for c in CATEGORY_NAMES if cats[c]["count"] > 0]
    macro_r12 = float(np.mean(all_cats)) if all_cats else rep_m["recall12"]
    rep_score = 0.40 * rep_m["recall8"] + 0.30 * rep_m["recall12"] + 0.30 * macro_r12

    use_nd = end_m["non_degen_states"] > 0
    eqwt = end_m["nd_eqwt12"] if use_nd else end_m["eqwt12"]
    orac = end_m["nd_oracbr12"] if use_nd else end_m["oracbr12"]
    fs = end_m["nd_falsesafe12"] if use_nd else end_m["falsesafe12"]
    end_score = 0.40 * eqwt + 0.40 * orac + 0.20 * (1.0 - fs)
    return 0.50 * rep_score + 0.50 * end_score


def format_stage2_metrics(tag: str, rep_m: dict[str, Any], end_m: dict[str, Any]) -> str:
    c = rep_m["by_category"]
    return (
        f"  [{tag}] Replays: R@8={rep_m['recall8']*100:.1f}% R@12={rep_m['recall12']*100:.1f}% "
        f"(Prot@12={c['Protect']['r12']*100:.1f}% Sw@12={c['Switch']['r12']*100:.1f}% "
        f"Spd@12={c['SpeedCtrl']['r12']*100:.1f}% Atk@12={c['Attack']['r12']*100:.1f}%) | "
        f"Endgames(ND={end_m['non_degen_states']}/{end_m['states']}): "
        f"EqWt@12={end_m['eqwt12']*100:.1f}% (ND={end_m['nd_eqwt12']*100:.1f}%) "
        f"OracBR@12={end_m['oracbr12']*100:.1f}% FalseSafe@12={end_m['falsesafe12']*100:.1f}%"
    )


@torch.no_grad()
def write_v2_parity_fixture(
    model: VgcPrunerV2,
    entities_sample: np.ndarray,
    actions_sample: np.ndarray,
    fixture_path: Path,
    state_index: int = 0,
) -> None:
    """Export one deterministic sample state's inputs + PyTorch v2 outputs for TS parity verification."""
    cpu_model = copy.deepcopy(model).to("cpu").eval()
    ent = torch.from_numpy(np.ascontiguousarray(entities_sample[None, ...]))
    act = torch.from_numpy(np.ascontiguousarray(actions_sample))
    sidx = torch.zeros(act.shape[0], dtype=torch.long)

    out = cpu_model(ent, act, sidx, compute_world=False, compute_prune=True)
    prune_score = out["prune_score"]
    assert prune_score is not None

    payload: dict[str, Any] = {
        "format": "vgc-pruner-v2-parity",
        "schemaVersion": cpu_model.config.schema_version,
        "stateIndex": state_index,
        "entityCount": cpu_model.config.entity_count,
        "entityDim": cpu_model.config.entity_dim,
        "actionDim": cpu_model.config.action_dim,
        "signalDim": 0,
        "numActions": int(act.shape[0]),
        "entities": ent[0].reshape(-1).tolist(),
        "actions": act.reshape(-1).tolist(),
        "expectedPruneScores": prune_score.reshape(-1).tolist(),
    }
    fixture_path.parent.mkdir(parents=True, exist_ok=True)
    fixture_path.write_text(json.dumps(payload), encoding="utf-8")


# ---------------------------------------------------------------------------
# Stage 1 & Stage 2 Drivers
# ---------------------------------------------------------------------------

def _assert_dataset_matches_config(
    label: str,
    schema_version: int,
    entity_count: int,
    entity_dim: int,
    action_dim: int,
    config: PrunerV2Config,
) -> None:
    expected = (config.schema_version, config.entity_count, config.entity_dim, config.action_dim)
    actual = (schema_version, entity_count, entity_dim, action_dim)
    if actual != expected:
        raise ValueError(
            f"Dataset '{label}' schema/dims (schemaVersion={schema_version}, entityCount={entity_count}, "
            f"entityDim={entity_dim}, actionDim={action_dim}) != model config "
            f"(schemaVersion={config.schema_version}, entityCount={config.entity_count}, "
            f"entityDim={config.entity_dim}, actionDim={config.action_dim})"
        )


def _resolve_stage1_shard_paths(args: argparse.Namespace) -> tuple[list[Path], list[Path], list[Path]]:
    datasets_dir = Path(args.datasets_v2_dir)
    if args.train_shards:
        train_shards = [Path(p) for p in args.train_shards]
    else:
        train_shards = sorted(Path(p) for p in glob.glob(str(datasets_dir / "train-s*")))
        if not train_shards and (datasets_dir / "train").exists():
            train_shards = [datasets_dir / "train"]
    val_shards = [Path(p) for p in args.val_shards] if args.val_shards else [datasets_dir / "val"]
    hold_shards = (
        [Path(p) for p in args.holdout_shards] if args.holdout_shards else [datasets_dir / "holdout"]
    )
    return train_shards, val_shards, hold_shards


def _read_meta_dims(meta_path: Path) -> tuple[int, int, int, int]:
    if not meta_path.exists():
        raise FileNotFoundError(f"Missing dataset metadata: {meta_path}")
    meta = json.loads(meta_path.read_text(encoding="utf-8"))
    return (
        int(meta.get("schemaVersion", 1)),
        int(meta.get("entityCount", WORLD_ENTITY_COUNT)),
        int(meta["entityDim"]),
        int(meta["actionDim"]),
    )


def run_stage1(
    args: argparse.Namespace,
    config: PrunerV2Config,
    device: torch.device,
) -> tuple[VgcPrunerV2, dict[str, Any]]:
    train_shards, val_shards, hold_shards = _resolve_stage1_shard_paths(args)

    print(f"Stage 1 loading train shards: {[str(p) for p in train_shards]}")
    train_ds = load_world_shards(train_shards)
    val_ds = load_world_shards(val_shards)
    hold_ds = load_world_shards(hold_shards)
    for name, ds in (("stage1-train", train_ds), ("stage1-val", val_ds), ("stage1-holdout", hold_ds)):
        _assert_dataset_matches_config(
            name, ds.schema_version, ds.entity_count, ds.entity_dim, ds.action_dim, config
        )
    print(
        f"Stage 1 datasets (schemaVersion={train_ds.schema_version}, E={train_ds.entity_dim}, A={train_ds.action_dim}): "
        f"train=({train_ds.num_states} st, {train_ds.total_actions} act), "
        f"val=({val_ds.num_states} st, {val_ds.total_actions} act), "
        f"holdout=({hold_ds.num_states} st, {hold_ds.total_actions} act)"
    )

    model = VgcPrunerV2(config).to(device)
    norm_stats = compute_world_normalization_stats(
        train_ds, std_eps=config.std_eps, world_std_floor=config.world_std_floor
    )
    model.set_input_normalization_stats(
        entity_mean=norm_stats["entity_mean"],
        entity_std=norm_stats["entity_std"],
        action_mean=norm_stats["action_mean"],
        action_std=norm_stats["action_std"],
    )
    model.set_world_target_std(norm_stats["world_target_std"])

    params = model.backbone_parameters() + model.world_head_parameters()
    opt = torch.optim.AdamW(params, lr=args.lr_stage1, weight_decay=args.weight_decay)
    sched = torch.optim.lr_scheduler.CosineAnnealingLR(
        opt, T_max=max(1, args.epochs_stage1), eta_min=args.lr_stage1 * 0.05
    )

    key_mask = _build_key_world_mask(device)
    rng = np.random.default_rng(args.seed)
    best_sel = -1e9
    best_state: dict[str, torch.Tensor] | None = None
    best_val_m: dict[str, Any] = {}
    best_hold_m: dict[str, Any] = {}
    best_epoch = 0

    print("\n=== Stage 1: Self-Supervised 9x16 World Model Pretraining ===")
    t0 = time.perf_counter()
    for epoch in range(1, args.epochs_stage1 + 1):
        model.train()
        loss_sum = pt_sum = pr_sum = 0.0
        steps = 0
        ep0 = time.perf_counter()

        for batch in iter_world_csr_batches(
            train_ds, args.batch_size, shuffle=True, rng=rng, device=device
        ):
            opt.zero_grad(set_to_none=True)
            loss, pt_loss, pr_loss = compute_world_model_loss(
                model,
                batch,
                key_mask,
                pairs_per_state=24,
                pair_weight=args.pair_weight_stage1,
            )
            loss.backward()
            torch.nn.utils.clip_grad_norm_(params, max_norm=1.0)
            opt.step()

            loss_sum += float(loss.item())
            pt_sum += float(pt_loss.item())
            pr_sum += float(pr_loss.item())
            steps += 1

        sched.step()
        ep_s = time.perf_counter() - ep0

        val_m = evaluate_world_model(model, val_ds, args.batch_size * 2, device)
        hold_m = evaluate_world_model(model, hold_ds, args.batch_size * 2, device)

        # Select strictly on val split (zero holdout leakage)
        sel = 0.5 * val_m["core_spearman_mean"] + 0.5 * val_m["r2_active_mean"]
        marker = ""
        if sel > best_sel:
            best_sel = sel
            best_state = {k: v.detach().cpu().clone() for k, v in model.state_dict().items()}
            best_val_m = val_m
            best_hold_m = hold_m
            best_epoch = epoch
            marker = " *"

        print(
            f"S1 Epoch {epoch:02d}/{args.epochs_stage1:02d} ({ep_s:.2f}s) "
            f"loss={loss_sum/steps:.4f} (pt={pt_sum/steps:.4f}, pair={pr_sum/steps:.4f}){marker}"
        )
        print(format_world_metrics("val    ", val_m))
        print(format_world_metrics("holdout", hold_m))

    assert best_state is not None
    model.load_state_dict(best_state)
    elapsed = time.perf_counter() - t0
    print(
        f"\nLoaded best Stage 1 world model from epoch {best_epoch} ({elapsed:.2f}s, "
        f"val core_spear={best_val_m['core_spearman_mean']:.3f}, holdout core_spear={best_hold_m['core_spearman_mean']:.3f})"
    )

    summary = {
        "best_epoch": best_epoch,
        "train_seconds": round(elapsed, 2),
        "val": best_val_m,
        "holdout": best_hold_m,
    }
    return model, summary


def _train_stage2_single_mode(
    base_model: VgcPrunerV2,
    mode: str,
    replays_train: ReplayStep2Dataset,
    replays_val: ReplayStep2Dataset,
    endgames_train: EndgameStep2Dataset,
    endgames_val: EndgameStep2Dataset,
    wm_train_ds: WorldModelDataset | None,
    cat_weights: torch.Tensor,
    args: argparse.Namespace,
    device: torch.device,
) -> tuple[dict[str, torch.Tensor], dict[str, Any]]:
    """Train Stage 2 prune head from a fresh copy of Stage 1 backbone under 'frozen' or 'low-lr'."""
    model = copy.deepcopy(base_model).to(device)
    # Re-initialize prune head identically per mode for fair comparison
    set_seed(args.seed + 1000)
    model.p1.reset_parameters()
    model.p2.reset_parameters()

    use_wm_aux = mode == "low-lr" and wm_train_ds is not None and args.wm_aux_weight > 0.0
    for p in model.world_head_parameters():
        p.requires_grad_(use_wm_aux)

    if mode == "frozen":
        for p in model.backbone_parameters():
            p.requires_grad_(False)
        for p in model.prune_head_parameters():
            p.requires_grad_(True)
        opt_groups = [
            {"params": model.prune_head_parameters(), "lr": args.lr_prune},
        ]
        detach_backbone = True
    elif mode == "low-lr":
        for p in model.backbone_parameters():
            p.requires_grad_(True)
        for p in model.prune_head_parameters():
            p.requires_grad_(True)
        opt_groups = [
            {"params": model.backbone_parameters(), "lr": args.lr_backbone_ft},
            {"params": model.prune_head_parameters(), "lr": args.lr_prune},
        ]
        if use_wm_aux:
            opt_groups.append({"params": model.world_head_parameters(), "lr": args.lr_backbone_ft})
        detach_backbone = False
    else:
        raise ValueError(f"Unsupported backbone mode '{mode}'")

    opt = torch.optim.AdamW(opt_groups, weight_decay=args.weight_decay)
    sched = torch.optim.lr_scheduler.CosineAnnealingLR(
        opt, T_max=max(1, args.epochs_stage2), eta_min=1e-5
    )

    rng_rep = np.random.default_rng(args.seed + 11)
    rng_end = np.random.default_rng(args.seed + 29)
    rng_wm = np.random.default_rng(args.seed + 47)
    n_rep_batches = max(1, math.ceil(replays_train.num_states / args.batch_size))
    n_end_batches = max(1, math.ceil(endgames_train.num_states / args.endgame_batch_size))
    steps_per_epoch = max(n_rep_batches, n_end_batches)
    rep_iter = iter_replay_batches(
        replays_train, args.batch_size, shuffle=True, rng=rng_rep, device=device
    )
    end_iter = iter_endgame_batches(
        endgames_train, args.endgame_batch_size, shuffle=True, rng=rng_end, device=device
    )
    key_mask = _build_key_world_mask(device) if use_wm_aux else None
    wm_iter = (
        iter_world_csr_batches(wm_train_ds, args.batch_size, shuffle=True, rng=rng_wm, device=device)
        if use_wm_aux and wm_train_ds is not None
        else None
    )

    best_sel = -1e9
    best_state: dict[str, torch.Tensor] | None = None
    best_rep_val: dict[str, Any] = {}
    best_end_val: dict[str, Any] = {}
    best_epoch = 0

    print(
        f"\n=== Stage 2 [{mode}]: Hybrid Cold-Start Prune Head Training "
        f"(1:1 replay/endgame steps_per_epoch={steps_per_epoch}, wm_aux={use_wm_aux}) ==="
    )
    t0 = time.perf_counter()
    for epoch in range(1, args.epochs_stage2 + 1):
        model.train()
        rep_loss_sum = end_loss_sum = wm_loss_sum = 0.0
        steps = 0
        ep0 = time.perf_counter()

        for _ in range(steps_per_epoch):
            try:
                rep_batch = next(rep_iter)
            except StopIteration:
                rep_iter = iter_replay_batches(
                    replays_train, args.batch_size, shuffle=True, rng=rng_rep, device=device
                )
                rep_batch = next(rep_iter)
            try:
                end_batch = next(end_iter)
            except StopIteration:
                end_iter = iter_endgame_batches(
                    endgames_train, args.endgame_batch_size, shuffle=True, rng=rng_end, device=device
                )
                end_batch = next(end_iter)

            opt.zero_grad(set_to_none=True)
            rep_loss = compute_replay_prune_loss(
                model,
                rep_batch,
                cat_weights,
                tau=args.replay_tau,
                detach_backbone=detach_backbone,
            )
            end_loss, _, _ = compute_endgame_prune_loss(
                model,
                end_batch,
                tau=args.endgame_tau,
                margin=args.endgame_margin,
                rank_weight=args.endgame_rank_weight,
                detach_backbone=detach_backbone,
            )
            loss = rep_loss + args.endgame_loss_weight * end_loss

            if use_wm_aux and wm_iter is not None and key_mask is not None and wm_train_ds is not None:
                try:
                    wm_batch = next(wm_iter)
                except StopIteration:
                    wm_iter = iter_world_csr_batches(
                        wm_train_ds, args.batch_size, shuffle=True, rng=rng_wm, device=device
                    )
                    wm_batch = next(wm_iter)
                wm_loss, _, _ = compute_world_model_loss(
                    model, wm_batch, key_mask, pairs_per_state=16, pair_weight=1.0
                )
                loss = loss + args.wm_aux_weight * wm_loss
                wm_loss_sum += float(wm_loss.item())

            loss.backward()
            trainable = [p for p in model.parameters() if p.requires_grad]
            torch.nn.utils.clip_grad_norm_(trainable, max_norm=1.0)
            opt.step()

            rep_loss_sum += float(rep_loss.item())
            end_loss_sum += float(end_loss.item())
            steps += 1

        sched.step()
        ep_s = time.perf_counter() - ep0

        rep_val = evaluate_replays_step2(model, replays_val, args.batch_size * 2, device)
        end_val = evaluate_endgames_step2(model, endgames_val, args.endgame_batch_size * 2, device)
        sel = compute_stage2_selection_score(rep_val, end_val)
        marker = ""
        if sel > best_sel:
            best_sel = sel
            best_state = {k: v.detach().cpu().clone() for k, v in model.state_dict().items()}
            best_rep_val = rep_val
            best_end_val = end_val
            best_epoch = epoch
            marker = " *"

        wm_part = f" wm_aux={wm_loss_sum/steps:.4f}" if use_wm_aux else ""
        print(
            f"S2[{mode}] Epoch {epoch:02d}/{args.epochs_stage2:02d} ({ep_s:.2f}s) "
            f"rep_ce={rep_loss_sum/steps:.4f} end_loss={end_loss_sum/steps:.4f}{wm_part} sel={sel:.4f}{marker}"
        )
        print(format_stage2_metrics("val", rep_val, end_val))

    assert best_state is not None
    elapsed = time.perf_counter() - t0
    print(
        f"Finished Stage 2 [{mode}] in {elapsed:.2f}s (best epoch {best_epoch}, sel={best_sel:.4f})"
    )
    return best_state, {
        "mode": mode,
        "best_epoch": best_epoch,
        "selection_score": round(best_sel, 5),
        "train_seconds": round(elapsed, 2),
        "replays_val": best_rep_val,
        "endgames_val": best_end_val,
    }


def run_stage2(
    base_model: VgcPrunerV2,
    args: argparse.Namespace,
    device: torch.device,
    wm_train_ds: WorldModelDataset | None = None,
) -> tuple[VgcPrunerV2, dict[str, Any], ReplayStep2Dataset]:
    step2_dir = Path(args.step2_dir)
    replays_train = load_replay_step2_dataset(step2_dir / "replays-train")
    replays_val = load_replay_step2_dataset(step2_dir / "replays-val")
    endgames_train = load_endgame_step2_dataset(step2_dir / "endgames-train")
    endgames_val = load_endgame_step2_dataset(step2_dir / "endgames-val")

    for name, ds in (
        ("replays-train", replays_train),
        ("replays-val", replays_val),
        ("endgames-train", endgames_train),
        ("endgames-val", endgames_val),
    ):
        _assert_dataset_matches_config(
            name, ds.schema_version, ds.entity_count, ds.entity_dim, ds.action_dim, base_model.config
        )

    if wm_train_ds is None and args.wm_aux_weight > 0.0 and args.backbone_mode in ("auto", "low-lr"):
        datasets_dir = Path(args.datasets_v2_dir)
        train_shards = (
            [Path(p) for p in args.train_shards]
            if args.train_shards
            else sorted(Path(p) for p in glob.glob(str(datasets_dir / "train-s*")))
        )
        if train_shards:
            wm_train_ds = load_world_shards(train_shards)
            _assert_dataset_matches_config(
                "wm-aux-train",
                wm_train_ds.schema_version,
                wm_train_ds.entity_count,
                wm_train_ds.entity_dim,
                wm_train_ds.action_dim,
                base_model.config,
            )

    cat_weights = compute_category_weights(replays_train.categories)
    counts = np.bincount(replays_train.categories.astype(np.int64), minlength=4)
    print(
        f"Stage 2 datasets: replays_train=({replays_train.num_states} st, {replays_train.total_actions} act, "
        f"cats={counts.tolist()}), replays_val=({replays_val.num_states} st), "
        f"endgames_train=({endgames_train.num_states} st), endgames_val=({endgames_val.num_states} st)"
    )
    print(f"Stage 2 category loss weights [Atk, Prot, Sw, Spd]: {[round(float(x), 3) for x in cat_weights]}")

    modes = ["frozen", "low-lr"] if args.backbone_mode == "auto" else [args.backbone_mode]
    results: dict[str, tuple[dict[str, torch.Tensor], dict[str, Any]]] = {}

    for mode in modes:
        results[mode] = _train_stage2_single_mode(
            base_model,
            mode,
            replays_train,
            replays_val,
            endgames_train,
            endgames_val,
            wm_train_ds,
            cat_weights,
            args,
            device,
        )

    winner_mode = max(results.keys(), key=lambda m: results[m][1]["selection_score"])
    winner_state, winner_summary = results[winner_mode]

    final_model = copy.deepcopy(base_model).to(device)
    final_model.load_state_dict(winner_state)

    print(f"\n=== Stage 2 Backbone Ablation Winner: {winner_mode} ===")
    for mode, (_, summary) in results.items():
        print(
            f"  Mode {mode:6s} | sel={summary['selection_score']:.4f} | "
            + format_stage2_metrics(mode, summary["replays_val"], summary["endgames_val"]).strip()
        )

    stage2_summary = {
        "winner": winner_mode,
        "modes": {m: s for m, (_, s) in results.items()},
    }
    return final_model, stage2_summary, replays_val


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Train vgc-pruner-v2 (9x16 World Model + Hybrid Cold-Start Prune Head)")
    p.add_argument("--stage", default="all", choices=["all", "1", "2"])
    p.add_argument("--backbone-mode", default="auto", choices=["auto", "frozen", "low-lr"])
    p.add_argument("--datasets-v2-dir", default=".pruning-cache/datasets-v2")
    p.add_argument("--train-shards", nargs="*", default=None)
    p.add_argument("--val-shards", nargs="*", default=None)
    p.add_argument("--holdout-shards", nargs="*", default=None)
    p.add_argument("--step2-dir", default=".pruning-cache/step2-data-v3")
    p.add_argument("--out-dir", default=".pruning-cache/models/tier1-wm-v2")
    p.add_argument("--wm-ckpt", default=None, help="Optional Stage 1 checkpoint path when running --stage 2")
    p.add_argument("--device", default="auto", choices=["auto", "cuda", "mps", "cpu"])
    p.add_argument("--seed", type=int, default=42)

    p.add_argument("--batch-size", type=int, default=64)
    p.add_argument("--endgame-batch-size", type=int, default=32)
    p.add_argument("--epochs-stage1", type=int, default=25)
    p.add_argument("--epochs-stage2", type=int, default=25)
    p.add_argument("--lr-stage1", type=float, default=1.5e-3)
    p.add_argument("--lr-prune", type=float, default=2.5e-3)
    p.add_argument("--lr-backbone-ft", type=float, default=5e-5)
    p.add_argument("--weight-decay", type=float, default=3e-4)
    p.add_argument("--pair-weight-stage1", type=float, default=1.0)

    p.add_argument("--replay-tau", type=float, default=1.0)
    p.add_argument("--endgame-tau", type=float, default=1.0)
    p.add_argument("--endgame-margin", type=float, default=1.0)
    p.add_argument("--endgame-rank-weight", type=float, default=1.5)
    p.add_argument("--endgame-loss-weight", type=float, default=2.5)
    p.add_argument("--wm-aux-weight", type=float, default=0.0)

    p.add_argument("--hidden-dim", type=int, default=96)
    p.add_argument("--num-heads", type=int, default=4)
    p.add_argument("--ffn-dim", type=int, default=192)
    p.add_argument("--prune-hidden-dim", type=int, default=64)
    p.add_argument("--dropout", type=float, default=0.0)
    return p.parse_args()


def main() -> None:
    args = parse_args()
    set_seed(args.seed)
    t_total0 = time.perf_counter()

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    wm_ckpt_path = Path(args.wm_ckpt) if args.wm_ckpt else out_dir / "stage1_world_model.pt"

    ckpt_loaded: dict[str, Any] | None = None
    if args.stage in ("all", "1"):
        train_shards, _, _ = _resolve_stage1_shard_paths(args)
        if not train_shards:
            raise FileNotFoundError(f"No Stage 1 train shards found under {args.datasets_v2_dir}")
        schema_ver, entity_cnt, entity_dim, action_dim = _read_meta_dims(train_shards[0] / "meta.json")
    else:
        ckpt_loaded = torch.load(wm_ckpt_path, map_location="cpu", weights_only=False)
        ckpt_cfg = dict(ckpt_loaded["config"])
        rep_meta_dims = _read_meta_dims(Path(args.step2_dir) / "replays-train" / "meta.json")
        schema_ver = int(ckpt_cfg.get("schema_version", rep_meta_dims[0]))
        entity_cnt = int(ckpt_cfg.get("entity_count", rep_meta_dims[1]))
        entity_dim = int(ckpt_cfg["entity_dim"])
        action_dim = int(ckpt_cfg["action_dim"])

    config = PrunerV2Config(
        schema_version=schema_ver,
        entity_count=entity_cnt,
        entity_dim=entity_dim,
        action_dim=action_dim,
        hidden_dim=args.hidden_dim,
        num_heads=args.num_heads,
        ffn_dim=args.ffn_dim,
        prune_hidden_dim=args.prune_hidden_dim,
        dropout=args.dropout,
    )
    print(
        f"Resolved model schema from dataset meta.json: schemaVersion={config.schema_version}, "
        f"entityCount={config.entity_count}, entityDim={config.entity_dim}, actionDim={config.action_dim}"
    )
    device, dev_timings = resolve_device(args.device, config)
    print(f"Selected device: {device} (microbench: {dev_timings})")

    stage1_summary: dict[str, Any] | None = None
    if args.stage in ("all", "1"):
        model, stage1_summary = run_stage1(args, config, device)
        torch.save(
            {
                "config": vars(config),
                "state_dict": {k: v.cpu() for k, v in model.state_dict().items()},
                "stage1_summary": stage1_summary,
            },
            wm_ckpt_path,
        )
        print(f"Saved Stage 1 world-model checkpoint to {wm_ckpt_path}")
    else:
        assert ckpt_loaded is not None
        ckpt_cfg = dict(ckpt_loaded["config"])
        ckpt_cfg.setdefault("schema_version", config.schema_version)
        config = PrunerV2Config(**ckpt_cfg)
        model = VgcPrunerV2(config).to(device)
        model.load_state_dict(ckpt_loaded["state_dict"])
        stage1_summary = ckpt_loaded.get("stage1_summary")
        print(f"Loaded Stage 1 checkpoint from {wm_ckpt_path}")

    if args.stage == "1":
        print(f"Stage 1 only finished in {time.perf_counter() - t_total0:.2f}s")
        return

    final_model, stage2_summary, replays_val = run_stage2(model, args, device)

    ckpt_path = out_dir / "checkpoint.pt"
    torch.save(
        {
            "config": vars(final_model.config),
            "state_dict": {k: v.cpu() for k, v in final_model.state_dict().items()},
            "stage1_summary": stage1_summary,
            "stage2_summary": stage2_summary,
        },
        ckpt_path,
    )

    total_elapsed = time.perf_counter() - t_total0
    manifest_path = export_vgc_pruner_v2(
        final_model,
        out_dir / "model.json",
        weights_filename="model.bin",
        schema_version=final_model.config.schema_version,
        extra_metadata={
            "schemaVersion": final_model.config.schema_version,
            "totalParams": final_model.count_parameters(),
            "inferenceParams": final_model.count_inference_parameters(),
            "device": str(device),
            "totalSeconds": round(total_elapsed, 2),
            "stage1Summary": stage1_summary,
            "stage2Summary": stage2_summary,
        },
    )

    fixture_path = out_dir / "parity_fixture.json"
    st0, en0 = int(replays_val.offsets[0]), int(replays_val.offsets[1])
    write_v2_parity_fixture(
        final_model,
        replays_val.entities[0],
        replays_val.actions[st0:en0],
        fixture_path,
        state_index=0,
    )

    print(
        f"\nExported vgc-pruner-v2 inference model to {manifest_path} (+ model.bin, "
        f"inferenceParams={final_model.count_inference_parameters():,}) "
        f"and parity fixture to {fixture_path}. Total time={total_elapsed:.2f}s"
    )


if __name__ == "__main__":
    main()
