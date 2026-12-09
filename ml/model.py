"""Exact vgc-pruner-v1 PyTorch model matching the TS Float32Array inference backend."""

from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Tuple

import torch
import torch.nn as nn
import torch.nn.functional as F

SIGNAL_NAMES: Tuple[str, ...] = (
    "deltaAlive",
    "deltaEffectiveHp",
    "deltaFieldControl",
    "deltaResources",
    "underPressureSurvival",
)


@dataclass(frozen=True)
class PrunerConfig:
    entity_count: int = 9
    entity_dim: int = 143
    action_dim: int = 175
    signal_dim: int = 5
    hidden_dim: int = 96
    num_heads: int = 4
    ffn_dim: int = 192
    has_prune_head: bool = True
    prune_hidden_dim: int = 32
    clamp_norm: float = 10.0
    std_eps: float = 1e-5
    dropout: float = 0.0


class VgcPrunerV1(nn.Module):
    """Lightweight entity-attention + FiLM DFP 5-signal predictor and pruning head."""

    def __init__(self, config: PrunerConfig | None = None) -> None:
        super().__init__()
        self.config = config or PrunerConfig()
        c = self.config
        if c.hidden_dim % c.num_heads != 0:
            raise ValueError(
                f"hidden_dim ({c.hidden_dim}) must be divisible by num_heads ({c.num_heads})"
            )
        self.head_dim = c.hidden_dim // c.num_heads

        # Input/output standardization buffers (computed strictly on train split)
        self.register_buffer("entity_mean", torch.zeros(c.entity_dim, dtype=torch.float32))
        self.register_buffer("entity_std", torch.ones(c.entity_dim, dtype=torch.float32))
        self.register_buffer("action_mean", torch.zeros(c.action_dim, dtype=torch.float32))
        self.register_buffer("action_std", torch.ones(c.action_dim, dtype=torch.float32))
        self.register_buffer("signal_mean", torch.zeros(c.signal_dim, dtype=torch.float32))
        self.register_buffer("signal_std", torch.ones(c.signal_dim, dtype=torch.float32))

        D = c.hidden_dim
        F_dim = c.ffn_dim

        # Entity encoder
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

        # FiLM conditioning
        self.film_g = nn.Linear(D, D)
        self.film_b = nn.Linear(D, D)

        # Action encoder + 5-dim signal head
        self.a_in = nn.Linear(c.action_dim, D)
        self.ln_a1 = nn.LayerNorm(D, eps=1e-5)
        self.a_h1 = nn.Linear(D, D)
        self.ln_a2 = nn.LayerNorm(D, eps=1e-5)
        self.sig_head = nn.Linear(D, c.signal_dim)

        # Optional nonlinear pruning head
        if c.has_prune_head:
            if c.prune_hidden_dim <= 0:
                raise ValueError("prune_hidden_dim must be > 0 when has_prune_head is True")
            self.p1 = nn.Linear(D + c.signal_dim, c.prune_hidden_dim)
            self.p2 = nn.Linear(c.prune_hidden_dim, 1)
        else:
            self.p1 = None
            self.p2 = None

    @torch.no_grad()
    def set_normalization_stats(
        self,
        entity_mean: torch.Tensor,
        entity_std: torch.Tensor,
        action_mean: torch.Tensor,
        action_std: torch.Tensor,
        signal_mean: torch.Tensor,
        signal_std: torch.Tensor,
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
        self.signal_mean.copy_(signal_mean.to(dtype=torch.float32, device=self.signal_mean.device))
        self.signal_std.copy_(
            torch.clamp(signal_std.to(dtype=torch.float32, device=self.signal_std.device), min=eps)
        )

    def normalize_signals(self, signals_raw: torch.Tensor) -> torch.Tensor:
        return (signals_raw - self.signal_mean) / self.signal_std

    def encode_states(self, entities: torch.Tensor) -> Tuple[torch.Tensor, torch.Tensor]:
        """Encode [B, 9, E] entities into per-state FiLM scale fg and shift fb ([B, D])."""
        c = self.config
        B = entities.shape[0]
        x_e = torch.clamp((entities - self.entity_mean) / self.entity_std, -c.clamp_norm, c.clamp_norm)

        h0 = F.silu(self.e_in(x_e))  # [B, 9, D]
        ln1 = self.ln1(h0)

        H = c.num_heads
        Dh = self.head_dim
        E_cnt = c.entity_count

        q = self.q(ln1).view(B, E_cnt, H, Dh).transpose(1, 2)  # [B, H, 9, Dh]
        k = self.k(ln1).view(B, E_cnt, H, Dh).transpose(1, 2)
        v = self.v(ln1).view(B, E_cnt, H, Dh).transpose(1, 2)

        scores = torch.matmul(q, k.transpose(-2, -1)) / math.sqrt(Dh)
        attn = F.softmax(scores, dim=-1)
        attn_out = torch.matmul(attn, v).transpose(1, 2).contiguous().view(B, E_cnt, c.hidden_dim)

        h1 = h0 + F.dropout(self.o(attn_out), p=c.dropout, training=self.training)
        ln2 = self.ln2(h1)
        h2 = h1 + F.dropout(self.ff2(F.silu(self.ff1(ln2))), p=c.dropout, training=self.training)
        hn = self.ln_out(h2)  # [B, 9, D]

        pool_own = hn[:, 0:4, :].mean(dim=1)
        pool_foe = hn[:, 4:8, :].mean(dim=1)
        pool_field = hn[:, 8, :]
        pool = torch.cat([pool_own, pool_foe, pool_field], dim=-1)  # [B, 3*D]

        ctx = F.silu(self.pool_proj(pool))  # [B, D]
        fg = 1.0 + self.film_g(ctx)
        fb = self.film_b(ctx)
        return fg, fb

    def forward(
        self,
        entities: torch.Tensor,
        actions: torch.Tensor,
        state_idx: torch.Tensor,
        *,
        detach_prune_input: bool = False,
    ) -> dict[str, torch.Tensor | None]:
        """Forward pass on a CSR batch.

        Args:
            entities: [B, 9, E] float32 tensor.
            actions: [total_actions, A] float32 tensor.
            state_idx: [total_actions] int64 tensor mapping each action to state 0..B-1.
            detach_prune_input: if True, detach (a3, pred_norm) before the pruning head.
        """
        c = self.config
        fg, fb = self.encode_states(entities)
        fg_act = fg[state_idx]
        fb_act = fb[state_idx]

        x_a = torch.clamp((actions - self.action_mean) / self.action_std, -c.clamp_norm, c.clamp_norm)
        a0 = F.silu(self.a_in(x_a))
        a1 = self.ln_a1(a0) * fg_act + fb_act
        a2 = a1 + F.dropout(F.silu(self.a_h1(a1)), p=c.dropout, training=self.training)
        a3 = self.ln_a2(a2)

        pred_norm = self.sig_head(a3)
        pred_raw = pred_norm * self.signal_std + self.signal_mean

        prune_score: torch.Tensor | None = None
        if self.p1 is not None and self.p2 is not None:
            if detach_prune_input:
                p_in = torch.cat([a3.detach(), pred_norm.detach()], dim=-1)
            else:
                p_in = torch.cat([a3, pred_norm], dim=-1)
            prune_score = self.p2(F.silu(self.p1(p_in))).squeeze(-1)

        return {
            "pred_norm": pred_norm,
            "pred_raw": pred_raw,
            "prune_score": prune_score,
            "a3": a3,
        }

    def count_parameters(self) -> int:
        return sum(p.numel() for p in self.parameters())
