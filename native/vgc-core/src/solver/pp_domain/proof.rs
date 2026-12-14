use super::{CanonicalPpDomain, PpDomainId as Id, PpDomainInterner, PpVector, Roster};
use crate::context::{MoveSpecialKind, MoveTargetType, StaticContext};
use crate::state::{BattlePhase, PersistentState, SideAction, SlotAction};

const BLOCKED: u32 = 1 << 31;

/// Intersection before normalization. All terms have the same source on
/// this side of the edge, so pinning wins over any threshold.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Requirements {
    pub req: PpVector,
    pub pinned: u32,
}

impl Requirements {
    pub const BLOCKED: Self = Self {
        req: [0; 24],
        pinned: BLOCKED,
    };

    pub fn blocked(&self) -> bool {
        self.pinned & BLOCKED != 0
    }
    pub fn block(&mut self) {
        self.pinned |= BLOCKED;
    }

    pub fn join(&mut self, other: &Self) {
        self.pinned |= other.pinned;
        for (x, y) in self.req.iter_mut().zip(other.req) {
            *x = (*x).max(y);
        }
    }

    pub fn include(&mut self, pool: &PpDomainInterner, id: Id, source: &Roster) {
        self.include_alive(pool, id, source.alive);
        debug_assert!(id == Id::SOURCE_ONLY || pool.matches(id, &source.pp));
    }

    #[inline]
    pub fn include_alive(&mut self, pool: &PpDomainInterner, id: Id, alive: u32) {
        match id {
            Id::SOURCE_ONLY => self.block(),
            Id::UNIVERSAL => (),
            _ => {
                let d = pool.get(id);
                // A child KO removes its constraints, even though the
                // canonical child contains exact zeroes at those positions.
                self.pinned |= d.exact_mask & alive;
                for (x, y) in self.req.iter_mut().zip(d.val) {
                    *x = (*x).max(y);
                }
            }
        }
    }

    pub fn child(&mut self, pool: &PpDomainInterner, id: Id, state: Option<&PersistentState>) {
        if id == Id::UNIVERSAL {
            return;
        }
        if let Some(source) = state.and_then(Roster::read) {
            self.include(pool, id, &source);
        } else {
            self.block();
        }
    }

    /// Distributes over join for a common (possibly conservative) debit.
    /// Even a terminal edge pays once, preventing a changed zero mask.
    pub fn charge(&mut self, cost: &PpVector) {
        for (x, &d) in self.req.iter_mut().zip(cost) {
            *x = x.saturating_add(d);
        }
    }

    pub fn publish(&self, pool: &PpDomainInterner, source: Option<&Roster>) -> Id {
        let Some(source) = source else {
            return Id::SOURCE_ONLY;
        };
        if self.pinned & BLOCKED != 0 {
            return Id::SOURCE_ONLY;
        }
        if self.pinned == 0 && self.req == [0; 24] {
            return Id::UNIVERSAL;
        }
        pool.intern(CanonicalPpDomain::new(
            &source.pp,
            self.req,
            self.pinned,
            source.alive,
        ))
    }
}

/// Upper bound across every random branch, including a forced pivot followed
/// by queued moves. Pressure can change with switches and target redirection.
pub(crate) fn debit(
    ctx: &StaticContext,
    state: &PersistentState,
    actions: [&SideAction; 2],
    move_loss: [u8; 2],
) -> PpVector {
    let mut cost = [0; 24];
    let mut encore = false;
    let mut visit = |side: usize, slot: u8, mi: i8, redirect: bool| {
        let idx = state.sides[side].active[slot as usize];
        if !(0..3).contains(&idx) {
            return false;
        }
        let loss = move_loss[side];
        let i = idx as usize;
        let p = &state.sides[side].pokemon[i];
        let mut add = |m: i8| {
            if !(0..4).contains(&m) {
                return false;
            }
            let mv = ctx.sides[side].team[i].moves.get(m as usize);
            let d = match mv.map(|v| v.target) {
                Some(
                    MoveTargetType::SelfTarget | MoveTargetType::AllySide | MoveTargetType::FoeSide,
                ) => 1,
                Some(MoveTargetType::AllAdjacent | MoveTargetType::AllAdjacentFoes) | None => loss,
                _ => loss.min(2),
            };
            cost[side * 12 + i * 4 + m as usize] = d;
            mv.is_some_and(|v| v.special_kind == MoveSpecialKind::Encore)
        };
        if redirect {
            add(p.last_move_idx);
            false
        } else {
            add(mi) | add(p.encore_move_idx)
        }
    };
    for redirect in [false, true] {
        if redirect && !encore {
            break;
        }
        if let BattlePhase::Switch {
            remaining_actions, ..
        } = &state.phase
        {
            for a in remaining_actions {
                encore |= visit(a.side as usize, a.slot, a.move_index, redirect);
            }
        } else {
            for (s, acts) in actions.iter().enumerate() {
                for act in *acts {
                    if let SlotAction::Move {
                        slot, move_index, ..
                    } = act
                    {
                        encore |= visit(s, *slot, *move_index, redirect);
                    }
                }
            }
        }
    }
    cost
}
