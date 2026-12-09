"""Multi-shard CSR dataset loader and offline Multi-View teacher for vgc-pruner-v1."""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path
from typing import Iterator, Sequence

import numpy as np
import torch

from model import SIGNAL_NAMES

NATURAL_SCALE_FLOORS = np.array([0.25, 0.20, 0.15, 0.15, 0.25], dtype=np.float64)

DEFAULT_TACTICAL_VIEWS: tuple[tuple[str, np.ndarray], ...] = (
    ("aggressive", np.array([0.48, 0.44, 0.04, 0.04, 0.00], dtype=np.float64)),
    ("defensive", np.array([0.25, 0.15, 0.05, 0.05, 0.50], dtype=np.float64)),
    ("control", np.array([0.15, 0.15, 0.40, 0.25, 0.05], dtype=np.float64)),
    ("balanced", np.array([0.30, 0.30, 0.15, 0.10, 0.15], dtype=np.float64)),
)


def compute_multiview_union_ranks(signals_state: np.ndarray) -> np.ndarray:
    """Compute offline Multi-View Union ranks (0 = best, n-1 = worst) for one state.

    Matches `rankActionsMultiViewUnion` in `src/pruning/signals.ts`.
    Args:
        signals_state: [n, 5] float array for a single state's legal actions.
    Returns:
        ranks: [n] int32 array where ranks[action_idx] in 0..n-1 (0 is top-ranked).
    """
    n, d = signals_state.shape
    if n <= 1:
        return np.zeros(n, dtype=np.int32)

    s64 = signals_state.astype(np.float64, copy=False)
    mean = s64.mean(axis=0)
    std = s64.std(axis=0, ddof=0)
    scale = np.maximum(std, NATURAL_SCALE_FLOORS[:d])
    norm = (s64 - mean) / scale

    num_views = len(DEFAULT_TACTICAL_VIEWS)
    view_orders = np.empty((num_views, n), dtype=np.int32)
    rrf_scores = np.zeros(n, dtype=np.float64)

    for v, (_, w) in enumerate(DEFAULT_TACTICAL_VIEWS):
        v_scores = norm @ w[:d]
        # Descending score, tie-break by smaller original index
        order = np.argsort(-v_scores, kind="mergesort")
        view_orders[v] = order
        ranks_v = np.empty(n, dtype=np.int32)
        ranks_v[order] = np.arange(n, dtype=np.int32)
        rrf_scores += 1.0 / (ranks_v + 2.0)

    selected = np.zeros(n, dtype=bool)
    final_order = np.empty(n, dtype=np.int32)
    pos = 0
    for r in range(n):
        if pos >= n:
            break
        tier: list[int] = []
        for v in range(num_views):
            idx = int(view_orders[v, r])
            if not selected[idx]:
                selected[idx] = True
                tier.append(idx)
        if tier:
            tier.sort(key=lambda idx: (-rrf_scores[idx], idx))
            for idx in tier:
                final_order[pos] = idx
                pos += 1

    ranks = np.empty(n, dtype=np.int32)
    ranks[final_order] = np.arange(n, dtype=np.int32)
    return ranks


def compute_all_teacher_ranks(signals: np.ndarray, offsets: np.ndarray) -> np.ndarray:
    """Compute Multi-View Union ranks across all states in a CSR dataset."""
    total_actions = int(offsets[-1])
    teacher_ranks = np.empty(total_actions, dtype=np.int32)
    num_states = len(offsets) - 1
    for s in range(num_states):
        start = int(offsets[s])
        end = int(offsets[s + 1])
        teacher_ranks[start:end] = compute_multiview_union_ranks(signals[start:end])
    return teacher_ranks


@dataclass
class PruningDataset:
    """In-memory CSR dataset loaded from one or more binary shards."""

    entities: np.ndarray  # [N_states, 9, E] float32
    actions: np.ndarray  # [N_actions, A] float32
    signals: np.ndarray  # [N_actions, 5] float32
    offsets: np.ndarray  # [N_states + 1] int64
    heuristic_ranks: np.ndarray  # [N_actions] int32
    teacher_ranks: np.ndarray  # [N_actions] int32 (0 = best)
    entity_count: int
    entity_dim: int
    action_dim: int
    signal_dim: int
    split_names: list[str]

    @property
    def num_states(self) -> int:
        return int(self.entities.shape[0])

    @property
    def total_actions(self) -> int:
        return int(self.actions.shape[0])


def _load_single_shard(shard_dir: Path) -> tuple[dict, np.ndarray, np.ndarray, np.ndarray, np.ndarray, np.ndarray]:
    meta_path = shard_dir / "meta.json"
    if not meta_path.exists():
        raise FileNotFoundError(f"Missing meta.json in shard {shard_dir}")
    meta = json.loads(meta_path.read_text(encoding="utf-8"))

    num_states = int(meta["numStates"])
    total_actions = int(meta["totalActions"])
    entity_count = int(meta["entityCount"])
    entity_dim = int(meta["entityDim"])
    action_dim = int(meta["actionDim"])
    signal_dim = int(meta["signalDim"])

    if tuple(meta.get("signalNames", ())) != SIGNAL_NAMES[:signal_dim]:
        raise ValueError(f"Unexpected signalNames in {meta_path}: {meta.get('signalNames')}")

    entities = np.fromfile(shard_dir / "entities.f32", dtype="<f4").astype(np.float32, copy=False)
    actions = np.fromfile(shard_dir / "actions.f32", dtype="<f4").astype(np.float32, copy=False)
    signals = np.fromfile(shard_dir / "signals.f32", dtype="<f4").astype(np.float32, copy=False)
    offsets = np.fromfile(shard_dir / "offsets.i32", dtype="<i4").astype(np.int64, copy=False)
    heuristic_ranks = np.fromfile(shard_dir / "heuristic_ranks.i32", dtype="<i4").astype(
        np.int32, copy=False
    )

    if entities.size != num_states * entity_count * entity_dim:
        raise ValueError(f"{shard_dir}/entities.f32 size mismatch")
    if actions.size != total_actions * action_dim:
        raise ValueError(f"{shard_dir}/actions.f32 size mismatch")
    if signals.size != total_actions * signal_dim:
        raise ValueError(f"{shard_dir}/signals.f32 size mismatch")
    if offsets.size != num_states + 1 or offsets[0] != 0 or offsets[-1] != total_actions:
        raise ValueError(f"{shard_dir}/offsets.i32 invalid")
    if heuristic_ranks.size != total_actions:
        raise ValueError(f"{shard_dir}/heuristic_ranks.i32 size mismatch")

    entities = entities.reshape(num_states, entity_count, entity_dim)
    actions = actions.reshape(total_actions, action_dim)
    signals = signals.reshape(total_actions, signal_dim)

    for label, arr in (("entities", entities), ("actions", actions), ("signals", signals)):
        if not np.all(np.isfinite(arr)):
            raise ValueError(f"Non-finite values in {shard_dir}/{label}")

    return meta, entities, actions, signals, offsets, heuristic_ranks


def load_shards(shard_dirs: Sequence[str | Path]) -> PruningDataset:
    """Load and concatenate one or more shard directories into a PruningDataset."""
    if not shard_dirs:
        raise ValueError("At least one shard directory is required")

    entities_list: list[np.ndarray] = []
    actions_list: list[np.ndarray] = []
    signals_list: list[np.ndarray] = []
    offsets_list: list[np.ndarray] = []
    heuristic_list: list[np.ndarray] = []
    split_names: list[str] = []

    ref_dims: tuple[int, int, int, int] | None = None
    action_cursor = 0

    for raw_dir in shard_dirs:
        shard_dir = Path(raw_dir)
        meta, ent, act, sig, off, hr = _load_single_shard(shard_dir)
        dims = (
            int(meta["entityCount"]),
            int(meta["entityDim"]),
            int(meta["actionDim"]),
            int(meta["signalDim"]),
        )
        if ref_dims is None:
            ref_dims = dims
        elif dims != ref_dims:
            raise ValueError(f"Shard {shard_dir} dims {dims} != {ref_dims}")

        entities_list.append(ent)
        actions_list.append(act)
        signals_list.append(sig)
        heuristic_list.append(hr)
        split_names.append(str(meta.get("split", "unknown")))

        if not offsets_list:
            offsets_list.append(off)
        else:
            offsets_list.append(off[1:] + action_cursor)
        action_cursor += int(off[-1])

    assert ref_dims is not None
    entities = np.concatenate(entities_list, axis=0) if len(entities_list) > 1 else entities_list[0]
    actions = np.concatenate(actions_list, axis=0) if len(actions_list) > 1 else actions_list[0]
    signals = np.concatenate(signals_list, axis=0) if len(signals_list) > 1 else signals_list[0]
    offsets = np.concatenate(offsets_list, axis=0) if len(offsets_list) > 1 else offsets_list[0]
    heuristic_ranks = (
        np.concatenate(heuristic_list, axis=0) if len(heuristic_list) > 1 else heuristic_list[0]
    )

    teacher_ranks = compute_all_teacher_ranks(signals, offsets)

    return PruningDataset(
        entities=entities,
        actions=actions,
        signals=signals,
        offsets=offsets,
        heuristic_ranks=heuristic_ranks,
        teacher_ranks=teacher_ranks,
        entity_count=ref_dims[0],
        entity_dim=ref_dims[1],
        action_dim=ref_dims[2],
        signal_dim=ref_dims[3],
        split_names=split_names,
    )


def compute_normalization_stats(
    dataset: PruningDataset, std_eps: float = 1e-5
) -> dict[str, torch.Tensor]:
    """Compute feature/signal means and stds strictly on the given (train) dataset."""
    ent64 = dataset.entities.reshape(-1, dataset.entity_dim).astype(np.float64)
    act64 = dataset.actions.astype(np.float64)
    sig64 = dataset.signals.astype(np.float64)

    def stats(x: np.ndarray) -> tuple[torch.Tensor, torch.Tensor]:
        mean = x.mean(axis=0).astype(np.float32)
        std = np.maximum(x.std(axis=0, ddof=0), std_eps).astype(np.float32)
        return torch.from_numpy(mean), torch.from_numpy(std)

    e_mean, e_std = stats(ent64)
    a_mean, a_std = stats(act64)
    s_mean, s_std = stats(sig64)

    return {
        "entity_mean": e_mean,
        "entity_std": e_std,
        "action_mean": a_mean,
        "action_std": a_std,
        "signal_mean": s_mean,
        "signal_std": s_std,
    }


@dataclass
class CSRBatch:
    entities: torch.Tensor  # [B, 9, E]
    actions: torch.Tensor  # [total_actions, A]
    signals: torch.Tensor  # [total_actions, 5]
    teacher_ranks: torch.Tensor  # [total_actions] int64
    state_idx: torch.Tensor  # [total_actions] int64
    starts: torch.Tensor  # [B] int64
    lengths: torch.Tensor  # [B] int64


def iter_csr_batches(
    dataset: PruningDataset,
    batch_size: int,
    *,
    shuffle: bool,
    rng: np.random.Generator | None = None,
    device: torch.device | str = "cpu",
) -> Iterator[CSRBatch]:
    """Yield CSR batches of states and their corresponding variable-length actions."""
    n_states = dataset.num_states
    indices = np.arange(n_states, dtype=np.int64)
    if shuffle:
        if rng is None:
            rng = np.random.default_rng()
        rng.shuffle(indices)

    offsets = dataset.offsets
    entities_np = dataset.entities
    actions_np = dataset.actions
    signals_np = dataset.signals
    tranks_np = dataset.teacher_ranks

    for start_pos in range(0, n_states, batch_size):
        batch_ids = indices[start_pos : start_pos + batch_size]
        B = len(batch_ids)

        s_starts = offsets[batch_ids]
        s_ends = offsets[batch_ids + 1]
        lengths_np = (s_ends - s_starts).astype(np.int64)
        total_act = int(lengths_np.sum())

        batch_ent = torch.from_numpy(np.ascontiguousarray(entities_np[batch_ids]))

        act_slices = [actions_np[s:e] for s, e in zip(s_starts, s_ends)]
        sig_slices = [signals_np[s:e] for s, e in zip(s_starts, s_ends)]
        rank_slices = [tranks_np[s:e] for s, e in zip(s_starts, s_ends)]

        batch_act = torch.from_numpy(np.concatenate(act_slices, axis=0))
        batch_sig = torch.from_numpy(np.concatenate(sig_slices, axis=0))
        batch_trank = torch.from_numpy(np.concatenate(rank_slices, axis=0).astype(np.int64))

        state_idx_np = np.repeat(np.arange(B, dtype=np.int64), lengths_np)
        batch_state_idx = torch.from_numpy(state_idx_np)

        starts_np = np.zeros(B, dtype=np.int64)
        if B > 1:
            starts_np[1:] = np.cumsum(lengths_np[:-1])
        batch_starts = torch.from_numpy(starts_np)
        batch_lengths = torch.from_numpy(lengths_np)

        dev = torch.device(device)
        if dev.type != "cpu":
            batch_ent = batch_ent.to(dev)
            batch_act = batch_act.to(dev)
            batch_sig = batch_sig.to(dev)
            batch_trank = batch_trank.to(dev)
            batch_state_idx = batch_state_idx.to(dev)
            batch_starts = batch_starts.to(dev)
            batch_lengths = batch_lengths.to(dev)

        yield CSRBatch(
            entities=batch_ent,
            actions=batch_act,
            signals=batch_sig,
            teacher_ranks=batch_trank,
            state_idx=batch_state_idx,
            starts=batch_starts,
            lengths=batch_lengths,
        )
