//! A restricted proposing strategy with every native opponent action.
//! Scores and tactical roles only decide what to try. They never score a leaf.
use super::*;
use crate::context::{MoveCategory, MoveSpecialKind as Kind, MoveTargetType as Target};
use crate::engine::{
    sort_legal_actions,
    speed::{effective_poke_speed, effective_priority, get_move_for_action},
};

const GUARDS: usize = 3; // One bit for each slot
const HELP: usize = 4;
const REDIRECT: usize = 8;
const FAKE_OUT: usize = 16;
const PRIORITY: usize = 32;
const MULTI_HIT: usize = 64;
const SPEED_CONTROL: usize = 128;

pub(super) struct Plan {
    pub rows: Vec<usize>,
    pub own: Vec<SideAction>,
    pub order: Vec<usize>,
    pub replies: Vec<SideAction>,
    pub two_against_one: bool,
}
fn ranked(c: &StaticContext, s: &State, side: usize) -> (Vec<SideAction>, Vec<usize>) {
    let legal = legal_side_actions(c, s, side);
    let mut actions = legal.clone();
    sort_legal_actions(c, s, side, &mut actions);
    let order = actions
        .iter()
        .map(|a| legal.iter().position(|b| a == b).unwrap())
        .collect();
    (legal, order)
}

fn is_guard(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Protect | Kind::SpikyShield | Kind::KingsShield | Kind::BanefulBunker
    )
}

// Focus and split targeting are poor predictors when attacks can hit
// both slots or be redirected. Select the schedule once for the root.
pub(super) fn direct_threats(c: &StaticContext, s: &State) -> bool {
    let (mut guard, mut quick) = (false, false);
    for (side, t) in c.sides.iter().enumerate() {
        for (slot, p) in t.team.iter().enumerate() {
            for (idx, m) in p.moves.iter().enumerate() {
                if s.sides[side].pokemon[slot].pp[idx] == 0 {
                    continue;
                }
                if m.special_kind == Kind::Redirect {
                    return false;
                }
                guard |= is_guard(m.special_kind);
                if m.category == MoveCategory::Status {
                    continue;
                }
                if !matches!(m.target, Target::Normal | Target::AdjacentFoe | Target::Any) {
                    return false;
                }
                quick |=
                    m.special_kind != Kind::FakeOut && effective_priority(c, s, side, slot, m) > 0;
            }
        }
    }
    guard && quick
}

#[derive(Default)]
struct Timing {
    speeds: [i32; 2],
    guards: usize,
    wind: bool,
    room: bool,
    // Only needed against a lone survivor. A tie is not a guaranteed lead.
    fastest_attack: Option<(i8, i32)>,
}

impl Timing {
    fn new(
        c: &StaticContext,
        s: &State,
        me: usize,
        replies: &[SideAction],
        lone: bool,
        tactical: bool,
    ) -> Self {
        let foe = 1 - me;
        let speeds = std::array::from_fn(|i| effective_poke_speed(c, s, me, i));
        let mut t = Self {
            speeds,
            ..Self::default()
        };
        let foe_speeds: [i32; 2] = std::array::from_fn(|j| effective_poke_speed(c, s, foe, j));
        for (j, &w) in foe_speeds.iter().enumerate() {
            if s.sides[foe].pokemon[j].fainted {
                continue;
            }
            for v in speeds {
                t.wind |= s.sides[me].tailwind_turns == 0
                    && s.field.trick_room_turns == 0
                    && v <= w
                    && v.saturating_mul(2) > w;
                // Trick Room can also cancel an existing adverse inversion.
                t.room |= tactical && v < w && s.field.trick_room_turns != 1;
            }
        }
        if !tactical {
            return t;
        }
        // A legal guard and the fastest legal attack can occur in different replies.
        for &a in replies.iter().flatten() {
            let SlotAction::Move {
                slot,
                move_index,
                target_side,
                ..
            } = a
            else {
                continue;
            };
            let j = slot as usize;
            let m = get_move_for_action(c, foe, j, move_index);
            if is_guard(m.special_kind) {
                t.guards |= 1 << j;
            }
            if lone && m.category != MoveCategory::Status && target_side != Some(foe as u8) {
                let key = (effective_priority(c, s, foe, j, m), foe_speeds[j]);
                t.fastest_attack = t.fastest_attack.max(Some(key));
            }
        }
        t
    }
}

#[derive(Default)]
struct Role {
    mask: usize,
    targets: usize,
    aimed: usize,
    attacks: usize,
    ahead: bool,
    setup: bool,
}

// Claim representatives in native score order, before the group and row caps.
// One aimed attack plus a status move is not focus fire. Fake Out has its own
// tactical role and cannot stand in for repeatable priority damage.
#[derive(Default)]
struct Coverage {
    focus: [[bool; 2]; 2],
    split_priority: bool,
    guard: bool,
    control: bool,
    setup: bool,
    stall: bool,
}

impl Coverage {
    fn claim(&mut self, r: &Role, guards: usize, root: bool) -> bool {
        let quick = r.mask & PRIORITY != 0;
        let covered = if r.mask & SPEED_CONTROL != 0 && r.attacks == 1 {
            &mut self.control
        } else if root && guards != 0 && r.setup && quick && r.mask & FAKE_OUT == 0 {
            &mut self.setup
        } else if r.mask & FAKE_OUT != 0 && r.mask & GUARDS != 0 && root {
            &mut self.stall
        } else if r.mask & FAKE_OUT != 0 {
            return false;
        } else if r.focus() {
            let target = r.targets.trailing_zeros() as usize;
            &mut self.focus[target][usize::from(root && quick)]
        } else if r.aimed == 2 && quick {
            &mut self.split_priority
        } else if r.mask & GUARDS != 0
            && r.aimed == 1
            && guards != 0
            && (guards == GUARDS || r.targets & guards == 0)
        {
            // If only one foe can protect, cover its partner while guarding.
            &mut self.guard
        } else {
            return false;
        };
        !std::mem::replace(covered, true)
    }
}

fn role(
    c: &StaticContext,
    s: &State,
    me: usize,
    timing: &Timing,
    action: &SideAction,
    tactical: bool,
) -> Option<Role> {
    let mut r = Role::default();
    for &a in action {
        let SlotAction::Move {
            slot,
            move_index,
            target_side,
            target_slot,
            ..
        } = a
        else {
            continue;
        };
        let m = get_move_for_action(c, me, slot as usize, move_index);
        let priority = if tactical {
            effective_priority(c, s, me, slot as usize, m)
        } else {
            m.priority
        };
        r.setup |= tactical
            && m.category == MoveCategory::Status
            && (m.self_boosts[0] > 0
                || m.self_boosts[2] > 0
                || m.target_boosts[0] > 0
                || m.target_boosts[2] > 0);
        if m.category != MoveCategory::Status {
            if target_side == Some(me as u8) {
                return None;
            }
            if let (Some(t), Some(j)) = (target_side, target_slot) {
                if t as usize == 1 - me {
                    if s.sides[1 - me].active[j as usize] < 0
                        || s.sides[1 - me].pokemon[j as usize].fainted
                    {
                        return None;
                    }
                    r.targets |= 1 << j;
                    r.aimed += 1;
                }
            }
            r.attacks += 1;
            r.ahead |= timing
                .fastest_attack
                .is_some_and(|foe| (priority, timing.speeds[slot as usize]) > foe);
        }
        r.mask |= match m.special_kind {
            kind if is_guard(kind) => 1 << slot,
            Kind::Tailwind if timing.wind => SPEED_CONTROL,
            Kind::TrickRoom if timing.room => SPEED_CONTROL,
            Kind::HelpingHand => HELP,
            Kind::Redirect => REDIRECT,
            Kind::FakeOut => FAKE_OUT,
            _ if priority > 0 && (!tactical || m.category != MoveCategory::Status) => PRIORITY,
            _ if m.multihit_min > 1 => MULTI_HIT,
            _ => 0,
        };
    }
    Some(r)
}

impl Role {
    fn focus(&self) -> bool {
        self.aimed == 2 && self.targets.count_ones() == 1
    }

    // Visit unguarded targets first. A missing rank skips only the optional
    // probe. It never removes an opponent action from the security check.
    fn probe_rank(&self, reply: &Role) -> Option<u8> {
        let guards = reply.mask & GUARDS;
        let quick = self.mask & (PRIORITY | FAKE_OUT) != 0;
        if self.attacks == 0 || guards == GUARDS {
            return None;
        }
        if self.focus() && guards != 0 && self.targets & guards == 0 {
            Some(0)
        } else if quick && self.targets == GUARDS && reply.focus() {
            Some(1)
        } else if guards != 0 && self.targets & !guards != 0 {
            Some(2)
        } else if self.focus() || quick {
            Some(3)
        } else {
            None
        }
    }
}

impl Plan {
    pub(super) fn probe_order(
        &self,
        c: &StaticContext,
        s: &State,
        me: usize,
    ) -> Vec<(u8, usize, usize)> {
        let timing = Timing::default();
        let replies = self
            .replies
            .iter()
            .map(|r| role(c, s, 1 - me, &timing, r, true))
            .collect::<Vec<_>>();
        let mut pairs = Vec::new();
        for (i, &idx) in self.rows.iter().enumerate() {
            let Some(own) = role(c, s, me, &timing, &self.own[idx], true) else {
                continue;
            };
            for &j in &self.order {
                if let Some(rank) = replies[j].as_ref().and_then(|r| own.probe_rank(r)) {
                    pairs.push((rank, i, j))
                }
            }
        }
        pairs.sort_by_key(|&(rank, ..)| rank);
        pairs
    }

    pub(super) fn new(c: &StaticContext, s: &State, me: usize, root: bool, tactical: bool) -> Self {
        let (own, ranking) = ranked(c, s, me);
        let (replies, order) = ranked(c, s, 1 - me);
        let pair = s.sides[me].pokemon.iter().all(|p| !p.fainted);
        let two_against_one = pair && s.sides[1 - me].pokemon.iter().any(|p| p.fainted);
        let timing = if pair {
            Timing::new(c, s, me, &replies, two_against_one, tactical)
        } else {
            Timing::default()
        };
        let mut coverage = Coverage::default();
        let mut groups = [[0usize; 4]; 256];
        let mut seen = [0usize; 256];
        let mut scored = vec![];
        for &i in &ranking {
            let Some(r) = role(c, s, me, &timing, &own[i], tactical) else {
                continue;
            };
            let (mask, targets) = (r.mask, r.targets);
            let representative =
                tactical && pair && !two_against_one && coverage.claim(&r, timing.guards, root);
            let repeat = groups[mask][targets];
            if !representative && repeat >= if root { 4 } else { 2 } {
                continue;
            }
            groups[mask][targets] += 1;
            let pos = seen[mask];
            seen[mask] += 1;
            // Avoid filling a small proposal set with near-identical targets.
            // With two survivors against one, keep a way to change speed order
            // and a way to protect the threatened partner.
            let penalty = repeat * 3
                + match mask {
                    0 => 0,
                    GUARDS => 5,
                    _ => 1,
                };
            let priority = if root {
                // Keep the native leaders. Diversify the first (eight-row)
                // pass, then retain the existing order among other proposals.
                if tactical && (scored.len() < 2 || representative) {
                    0
                } else {
                    usize::from(tactical) + usize::from(pos >= 3 && repeat > 0)
                }
            } else if two_against_one {
                let guard = mask != GUARDS
                    && (0..2).any(|i| {
                        mask & (1 << i) != 0 && s.sides[me].pokemon[i].protect_streak == 0
                    });
                if pos > 0 {
                    10 + pos
                } else if tactical {
                    match r.attacks {
                        2 => usize::from(!r.ahead),
                        1 if mask & SPEED_CONTROL != 0 => 2,
                        _ if guard => 3 + usize::from(!r.ahead),
                        _ => 5 + penalty,
                    }
                } else {
                    match mask {
                        0 => 0,
                        SPEED_CONTROL => 1,
                        _ if guard => 2,
                        FAKE_OUT | PRIORITY | MULTI_HIT => 3,
                        _ => 4 + penalty,
                    }
                }
            } else if representative {
                0
            } else {
                pos / 2 + penalty
            };
            scored.push((priority, i));
        }
        scored.sort_by_key(|v| v.0);
        let mut rows = scored.into_iter().map(|(_, i)| i).collect::<Vec<_>>();
        if rows.is_empty() {
            rows.extend(ranking.first().copied())
        }
        rows.truncate(if root {
            16
        } else if tactical && two_against_one {
            8
        } else {
            4
        });
        Self {
            own,
            rows,
            order,
            replies,
            two_against_one,
        }
    }
}
