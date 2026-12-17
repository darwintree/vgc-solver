//! Reuse one-turn distributions, not values. A non-guarding slot can have a
//! different Protect streak at every visit, even when all four commands and
//! everything else affecting this turn are identical.
use super::{Span, State, MAX_STATES};
use crate::{
    context::{move_flag, MoveSpecialKind as Kind, StaticContext},
    state::{SideAction, SlotAction},
};
use rustc_hash::FxHashMap;

const INDEX_BITS: u32 = 20;
const _: () = assert!(MAX_STATES < 1 << 20);

#[derive(Default)]
pub(super) struct TurnCache {
    groups: FxHashMap<State, u32>,
    slots: Vec<(u64, Span)>,
}

pub(super) struct TurnKeys {
    group: u32,
    own: Vec<u16>,
    replies: Vec<u16>,
}

impl TurnKeys {
    // legal_side_actions does not read streaks. Within a group, the raw
    // indices specify identical slot commands, targets and Mega choices.
    pub(super) fn key(&self, i: usize, j: usize) -> u64 {
        // group (20 bits), four 3-bit streaks, two 16-bit action indices.
        ((self.group as u64) << 44)
            | (u64::from(self.own[i] | self.replies[j]) << 32)
            | ((i as u64) << 16)
            | j as u64
    }
}

impl TurnCache {
    // The PP template already excludes mid-turn switches and forced locks.
    // Exclude moves which can invoke or replace a selected command as well.
    pub(super) fn supported(ctx: &StaticContext) -> bool {
        ctx.sides
            .iter()
            .flat_map(|s| &s.team)
            .flat_map(|p| &p.moves)
            .all(|m| {
                !matches!(
                    m.special_kind,
                    Kind::Copycat | Kind::Instruct | Kind::SleepTalk | Kind::Transform
                )
            })
    }

    pub(super) fn keys(
        &mut self,
        ctx: &StaticContext,
        s: &State,
        side: usize,
        own: &[SideAction],
        replies: &[SideAction],
    ) -> Option<TurnKeys> {
        if own.len() > u16::MAX as usize || replies.len() > u16::MAX as usize {
            return None;
        }
        let mut base = s.clone();
        for p in base.sides.iter_mut().flat_map(|t| &mut t.pokemon) {
            if p.protect_streak > 6 {
                return None;
            }
            p.protect_streak = 0;
        }
        let next = self.groups.len() as u32 + 1;
        let group = *self.groups.entry(base).or_insert(next);
        // status_moves reads a streak only for a protection move or Endure.
        // residual clears it on every live, non-protecting slot (including
        // when unable to move). Fainted slots are canonicalized by intern.
        let signature = |a: usize, actions: &[SideAction]| {
            actions
                .iter()
                .map(|action| {
                    let mut bits = 0;
                    for slot_action in action {
                        if let SlotAction::Move {
                            slot, move_index, ..
                        } = *slot_action
                        {
                            let slot = slot as usize;
                            let m = &ctx.sides[a].team[slot].moves[move_index as usize];
                            if m.flags & move_flag::PROTECT != 0 || m.special_kind == Kind::Endure {
                                bits |= u16::from(s.sides[a].pokemon[slot].protect_streak)
                                    << (3 * (2 * a + slot));
                            }
                        }
                    }
                    bits
                })
                .collect()
        };
        Some(TurnKeys {
            group,
            own: signature(side, own),
            replies: signature(1 - side, replies),
        })
    }

    // A collision evicts the older entry. Only a full key match is a hit.
    fn index(key: u64) -> usize {
        (key.wrapping_mul(0x9e3779b97f4a7c15) >> (64 - INDEX_BITS)) as usize
    }
    pub(super) fn get(&self, key: u64) -> Option<Span> {
        let &(stored, span) = self.slots.get(Self::index(key))?;
        (stored == key).then_some(span)
    }
    pub(super) fn insert(&mut self, key: u64, span: Span) {
        if self.slots.is_empty() {
            self.slots.resize(1 << INDEX_BITS, (0, Span::default()))
        }
        self.slots[Self::index(key)] = (key, span);
    }
}
