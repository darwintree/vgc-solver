//! PP premises for one candidate proving action in a streak contraction.
use super::CellView;
use crate::context::StaticContext;
use crate::solver::arena::{ChunkedArena, SearchNode};
use crate::solver::pp_domain::{debit, PpDomainId, Requirements, Roster};
use crate::solver::signatures::ProtectContractionInfo;
use crate::state::{PersistentState, SideAction};

pub(super) struct StallProof {
    source: Option<Roster>,
    pub exits: Requirements,
}

impl StallProof {
    pub fn new(node: &SearchNode) -> Self {
        Self {
            source: node.roster,
            exits: Requirements::default(),
        }
    }

    pub fn cell(&mut self, cell: &CellView<'_>, lower: bool) {
        if let Some(group) = cell.group {
            self.exits.join(&group.pp_proofs[usize::from(!lower)]);
        } else {
            self.exits.block();
        }
    }

    pub fn steps(
        &mut self,
        info: &ProtectContractionInfo,
        ctx: &StaticContext,
        state: &PersistentState,
        opp: &SideAction,
        shifts: &[&SideAction],
        depth: u16,
    ) -> u32 {
        let mut backup = Requirements::default();
        let target = info.streak_plan(ctx, state, opp, shifts, depth, &mut backup);
        let mut steps = target.saturating_sub(info.streak);
        if steps == 0 {
            return 0;
        }
        let Some(src) = &self.source else {
            return 1;
        };
        if self.exits.blocked() {
            return 1;
        }

        // At most one of these complete action pairs executes per shift.
        // A partner's move is spent even if only one slot is stalling.
        let mut shift = [0u8; 24];
        for &action in shifts {
            let acts = if info.stalling_side == 0 {
                [action, opp]
            } else {
                [opp, action]
            };
            for (x, d) in shift
                .iter_mut()
                .zip(debit(ctx, state, acts, info.move_loss))
            {
                *x = (*x).max(d);
            }
        }
        // Recheck all exit proofs, including inherited domains whose exact
        // positions cannot be justified by a scalar depth. At step zero no
        // previous success has been assumed. An unchanged slot pays nothing.
        for (k, &d) in shift.iter().enumerate() {
            if d == 0 {
                continue;
            }
            if self.exits.pinned & (1 << k) != 0 {
                steps = 1;
            }
            let room = src.pp[k].saturating_sub(self.exits.req[k].saturating_add(1));
            steps = steps.min(1 + room / d);
        }
        self.exits.join(&backup);
        for (k, &d) in shift.iter().enumerate() {
            if d == 0 {
                continue;
            }
            let prior = d.saturating_mul(steps - 1);
            // Preserve the original streak guard and masked self-loop test.
            // If the source itself is below a conservative threshold, exact
            // equality preserves its particular trace (including the backup).
            let guard = (u32::from(info.max_pp_loss_per_turn) * u32::from(depth) + 1).max(3)
                + u32::from(steps - 1) * u32::from(info.max_pp_loss_per_turn);
            self.exits.req[k] = self.exits.req[k]
                .saturating_add(prior)
                .max((guard - 1).min(255) as u8)
                .max(2 + d);
        }
        steps.into()
    }

    pub fn publish(&self, arena: &ChunkedArena) -> PpDomainId {
        self.exits.publish(&arena.domains, self.source.as_ref())
    }
}
