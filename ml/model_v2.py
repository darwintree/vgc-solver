"""VgcPrunerV2 PyTorch model: shared v1/v2 backbone + 9x16 objective world model head + P=64 prune head."""

from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Tuple

import torch
import torch.nn as nn
import torch.nn.functional as F

WORLD_ENTITY_COUNT: int = 9
WORLD_ENTITY_DIM: int = 16

WORLD_MON_FIELD_NAMES: Tuple[str, ...] = (
    "deltaHpFrac",
    "hpFracAfter",
    "aliveAfter",
    "deltaAlive",
    "onFieldAfter",
    "switchedThisTurn",
    "subHpFracAfter",
    "postMaxOffense",
    "postMaxThreat",
    "postSpeedAdv",
    "deltaAtkSpaBoost",
    "deltaDefSpdSpeBoost",
    "statusAfflictedAfter",
    "volatileLockedAfter",
    "assetIntactAfter",
    "underPressureHpAfter",
)

WORLD_GLOBAL_FIELD_NAMES: Tuple[str, ...] = (
    "ownTailwindAfter",
    "foeTailwindAfter",
    "trickRoomAfter",
    "deltaOwnTailwind",
    "deltaFoeTailwind",
    "deltaTrickRoom",
    "weatherSunAfter",
    "weatherRainAfter",
    "weatherSandSnowAfter",
    "terrainElecGrassAfter",
    "terrainPsyMistyAfter",
    "ownScreensAfter",
    "foeScreensAfter",
    "ownHazardsAfter",
    "foeHazardsAfter",
    "terminalOutcome",
)

# Key action-differentiating columns for within-state pairwise relative SmoothL1 loss
KEY_MON_PAIRWISE_COLS: Tuple[int, ...] = (0, 3, 5, 7, 8, 15)
KEY_FIELD_PAIRWISE_COLS: Tuple[int, ...] = (3, 5)


@dataclass(frozen=True)
class PrunerV2Config:
    schema_version: int = 2
    entity_count: int = 9
    entity_dim: int = 155
    action_dim: int = 183
    world_entity_dim: int = WORLD_ENTITY_DIM
    hidden_dim: int = 96
    num_heads: int = 4
    ffn_dim: int = 192
    prune_hidden_dim: int = 64
    clamp_norm: float = 10.0
    std_eps: float = 1e-5
    world_std_floor: float = 0.05
    dropout: float = 0.0


BACKBONE_MODULE_PREFIXES: Tuple[str, ...] = (
    "e_in.",
    "ln1.",
    "q.",
    "k.",
    "v.",
    "o.",
    "ln2.",
    "ff1.",
    "ff2.",
    "ln_out.",
    "pool_proj.",
    "film_g.",
    "film_b.",
    "a_in.",
    "ln_a1.",
    "a_h1.",
    "ln_a2.",
)

WORLD_HEAD_MODULE_PREFIXES: Tuple[str, ...] = (
    "wm_e.",
    "wm_a.",
    "wm_mon_out.",
    "wm_field_out.",
)

PRUNE_HEAD_MODULE_PREFIXES: Tuple[str, ...] = (
    "p1.",
    "p2.",
)


class VgcPrunerV2(nn.Module):
    """Shared entity-attention + FiLM backbone with training-only 9x16 world model and P=64 prune head."""

    def __init__(self, config: PrunerV2Config | None = None) -> None:
        super().__init__()
        self.config = config or PrunerV2Config()
        c = self.config
        if c.schema_version < 1:
            raise ValueError(f"schema_version must be >= 1, got {c.schema_version}")
        if c.entity_dim <= 0 or c.action_dim <= 0:
            raise ValueError(f"entity_dim ({c.entity_dim}) and action_dim ({c.action_dim}) must be > 0")
        if c.hidden_dim % c.num_heads != 0:
            raise ValueError(
                f"hidden_dim ({c.hidden_dim}) must be divisible by num_heads ({c.num_heads})"
            )
        if c.entity_count != WORLD_ENTITY_COUNT:
            raise ValueError(f"entity_count must be {WORLD_ENTITY_COUNT}, got {c.entity_count}")
        if c.prune_hidden_dim <= 0:
            raise ValueError("prune_hidden_dim must be > 0")
        self.head_dim = c.hidden_dim // c.num_heads

        # Input standardization buffers (computed strictly on Step-1 train split)
        self.register_buffer("entity_mean", torch.zeros(c.entity_dim, dtype=torch.float32))
        self.register_buffer("entity_std", torch.ones(c.entity_dim, dtype=torch.float32))
        self.register_buffer("action_mean", torch.zeros(c.action_dim, dtype=torch.float32))
        self.register_buffer("action_std", torch.ones(c.action_dim, dtype=torch.float32))
        # Stage-1 world-target per-column scale buffer (not exported to vgc-pruner-v2 inference binary)
        self.register_buffer(
            "world_target_std",
            torch.ones((c.entity_count, c.world_entity_dim), dtype=torch.float32),
        )

        D = c.hidden_dim
        F_dim = c.ffn_dim
        P = c.prune_hidden_dim
        W = c.world_entity_dim

        # Shared State Encoder (identical math & tensor names to vgc-pruner-v1)
        self.e_in = nn.Linear(c.entity_dim, D)
        self.ln1 = nn.LayerNorm(D, eps=1e-5)
        self.q = nn.Linear(D, D)
        self.k = nn.Linear(D, D)
        self.v = nn.Linear(D, D)
        self.o = nn.Linear(D, D)
        self.ln2 = nn.LayerNorm(D, eps=1e-5)
        self.ff1 = nn.Linear(D, F_dim)
        self.ff2 = nn.Linear(F_dim, D)
        self.ln_out = nn.LayerNorm(D, eps=1e-5)
        self.pool_proj = nn.Linear(3 * D, D)

        # Shared FiLM + Action Encoder (identical math & tensor names to vgc-pruner-v1)
        self.film_g = nn.Linear(D, D)
        self.film_b = nn.Linear(D, D)
        self.a_in = nn.Linear(c.action_dim, D)
        self.ln_a1 = nn.LayerNorm(D, eps=1e-5)
        self.a_h1 = nn.Linear(D, D)
        self.ln_a2 = nn.LayerNorm(D, eps=1e-5)

        # Step 1 Training-Only Entity-Interaction World Model Head (dropped at export/inference)
        self.wm_e = nn.Linear(D, D)
        self.wm_a = nn.Linear(D, D)
        self.wm_mon_out = nn.Linear(D, W)
        self.wm_field_out = nn.Linear(D, W)

        # Step 2 Online Prune Head (reads a3 [D] directly)
        self.p1 = nn.Linear(D, P)
        self.p2 = nn.Linear(P, 1)

    @torch.no_grad()
    def set_input_normalization_stats(
        self,
        entity_mean: torch.Tensor,
        entity_std: torch.Tensor,
        action_mean: torch.Tensor,
        action_std: torch.Tensor,
    ) -> None:
        eps = self.config.std_eps
        self.entity_mean.copy_(entity_mean.to(dtype=torch.float32, device=self.entity_mean.device))
        self.entity_std.copy_(
            torch.clamp(entity_std.to(dtype=torch.float32, device=self.entity_std.device), min=eps)
        )
        self.action_mean.copy_(action_mean.to(dtype=torch.float32, device=self.action_mean.device))
        self.action_std.copy_(
            torch.clamp(action_std.to(dtype=torch.float32, device=self.action_std.device), min=eps)
        )

    @torch.no_grad()
    def set_world_target_std(self, world_target_std: torch.Tensor) -> None:
        floor = self.config.world_std_floor
        self.world_target_std.copy_(
            torch.clamp(
                world_target_std.to(dtype=torch.float32, device=self.world_target_std.device),
                min=floor,
            )
        )

    def encode_states(self, entities: torch.Tensor) -> Tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
        """Encode [B, 9, E] entities into entity embeddings hn [B, 9, D] and FiLM (fg, fb) [B, D]."""
        c = self.config
        B = entities.shape[0]
        x_e = torch.clamp((entities - self.entity_mean) / self.entity_std, -c.clamp_norm, c.clamp_norm)

        h0 = F.silu(self.e_in(x_e))
        ln1 = self.ln1(h0)

        H = c.num_heads
        Dh = self.head_dim
        E_cnt = c.entity_count

        q = self.q(ln1).view(B, E_cnt, H, Dh).transpose(1, 2)
        k = self.k(ln1).view(B, E_cnt, H, Dh).transpose(1, 2)
        v = self.v(ln1).view(B, E_cnt, H, Dh).transpose(1, 2)

        scores = torch.matmul(q, k.transpose(-2, -1)) / math.sqrt(Dh)
        attn = F.softmax(scores, dim=-1)
        attn_out = torch.matmul(attn, v).transpose(1, 2).contiguous().view(B, E_cnt, c.hidden_dim)

        h1 = h0 + F.dropout(self.o(attn_out), p=c.dropout, training=self.training)
        ln2 = self.ln2(h1)
        h2 = h1 + F.dropout(self.ff2(F.silu(self.ff1(ln2))), p=c.dropout, training=self.training)
        hn = self.ln_out(h2)

        pool_own = hn[:, 0:4, :].mean(dim=1)
        pool_foe = hn[:, 4:8, :].mean(dim=1)
        pool_field = hn[:, 8, :]
        pool = torch.cat([pool_own, pool_foe, pool_field], dim=-1)

        ctx = F.silu(self.pool_proj(pool))
        fg = 1.0 + self.film_g(ctx)
        fb = self.film_b(ctx)
        return hn, fg, fb

    def encode_actions(
        self,
        actions: torch.Tensor,
        state_idx: torch.Tensor,
        fg: torch.Tensor,
        fb: torch.Tensor,
    ) -> torch.Tensor:
        """Encode [total_actions, A] actions conditioned on per-state FiLM -> a3 [total_actions, D]."""
        c = self.config
        x_a = torch.clamp((actions - self.action_mean) / self.action_std, -c.clamp_norm, c.clamp_norm)
        a0 = F.silu(self.a_in(x_a))
        a1 = self.ln_a1(a0) * fg[state_idx] + fb[state_idx]
        a2 = a1 + F.dropout(F.silu(self.a_h1(a1)), p=c.dropout, training=self.training)
        return self.ln_a2(a2)

    def predict_world(
        self,
        hn: torch.Tensor,
        a3: torch.Tensor,
        state_idx: torch.Tensor,
    ) -> torch.Tensor:
        """Predict 9x16 objective physical transition tensor from entity embeddings hn and action code a3."""
        e_proj = self.wm_e(hn)
        a_proj = self.wm_a(a3)
        e_gathered = e_proj[state_idx]
        a_exp = a_proj.unsqueeze(1)
        z = F.silu(e_gathered + a_exp + e_gathered * a_exp)
        pred_mon = self.wm_mon_out(z[:, 0:8, :])
        pred_field = self.wm_field_out(z[:, 8:9, :])
        return torch.cat([pred_mon, pred_field], dim=1)

    def predict_prune_score(self, a3: torch.Tensor) -> torch.Tensor:
        """Compute scalar pruning logit directly from a3 [total_actions, D]."""
        p_h = F.silu(self.p1(a3))
        return self.p2(p_h).squeeze(-1)

    def forward(
        self,
        entities: torch.Tensor,
        actions: torch.Tensor,
        state_idx: torch.Tensor,
        *,
        compute_world: bool = True,
        compute_prune: bool = True,
        detach_prune_input: bool = False,
    ) -> dict[str, torch.Tensor | None]:
        hn, fg, fb = self.encode_states(entities)
        a3 = self.encode_actions(actions, state_idx, fg, fb)

        pred_world: torch.Tensor | None = None
        if compute_world:
            pred_world = self.predict_world(hn, a3, state_idx)

        prune_score: torch.Tensor | None = None
        if compute_prune:
            p_in = a3.detach() if detach_prune_input else a3
            prune_score = self.predict_prune_score(p_in)

        return {
            "pred_world": pred_world,
            "prune_score": prune_score,
            "a3": a3,
            "hn": hn,
        }

    def backbone_parameters(self) -> list[nn.Parameter]:
        return [p for n, p in self.named_parameters() if n.startswith(BACKBONE_MODULE_PREFIXES)]

    def world_head_parameters(self) -> list[nn.Parameter]:
        return [p for n, p in self.named_parameters() if n.startswith(WORLD_HEAD_MODULE_PREFIXES)]

    def prune_head_parameters(self) -> list[nn.Parameter]:
        return [p for n, p in self.named_parameters() if n.startswith(PRUNE_HEAD_MODULE_PREFIXES)]

    def count_parameters(self) -> int:
        return sum(p.numel() for p in self.parameters())

    def count_inference_parameters(self) -> int:
        return sum(p.numel() for p in self.backbone_parameters()) + sum(
            p.numel() for p in self.prune_head_parameters()
        )
