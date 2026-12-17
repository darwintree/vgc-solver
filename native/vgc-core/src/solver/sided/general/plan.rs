//! A restricted proposing strategy with every native opponent action.
//! Scores and tactical roles only decide what to try. They never score a leaf.
use super::*;
use crate::context::{MoveCategory, MoveSpecialKind as Kind};
use crate::engine::{
    sort_legal_actions,
    speed::{effective_poke_speed, get_move_for_action},
};

const GUARDS: usize = 3; // One bit for each slot
const HELP: usize = 4;
const REDIRECT: usize = 8;
const FAKE_OUT: usize = 16;
const PRIORITY: usize = 32;
const MULTI_HIT: usize = 64;
const WIND: usize = 128;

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

fn changes_order(c: &StaticContext, s: &State, me: usize) -> bool {
    if s.sides[me].tailwind_turns > 0 || s.field.trick_room_turns > 0 {
        return false;
    }
    (0..2).any(|i| {
        let v = effective_poke_speed(c, s, me, i);
        (0..2).any(|j| {
            if s.sides[1 - me].pokemon[j].fainted {
                return false;
            }
            let w = effective_poke_speed(c, s, 1 - me, j);
            v <= w && v.saturating_mul(2) > w
        })
    })
}

fn role(
    c: &StaticContext,
    s: &State,
    me: usize,
    wind: bool,
    action: &SideAction,
) -> Option<(usize, usize)> {
    let (mut mask, mut targets) = (0, 0);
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
                    targets |= 1 << j;
                }
            }
        }
        mask |= match m.special_kind {
            Kind::Protect | Kind::SpikyShield | Kind::KingsShield | Kind::BanefulBunker => {
                1 << slot
            }
            Kind::Tailwind if wind => WIND,
            Kind::HelpingHand => HELP,
            Kind::Redirect => REDIRECT,
            Kind::FakeOut => FAKE_OUT,
            _ if m.priority > 0 => PRIORITY,
            _ if m.multihit_min > 1 => MULTI_HIT,
            _ => 0,
        };
    }
    Some((mask, targets))
}

impl Plan {
    pub(super) fn new(c: &StaticContext, s: &State, me: usize, root: bool) -> Self {
        let (own, ranking) = ranked(c, s, me);
        let (replies, order) = ranked(c, s, 1 - me);
        let pair = s.sides[me].pokemon.iter().all(|p| !p.fainted);
        let two_against_one = pair && s.sides[1 - me].pokemon.iter().any(|p| p.fainted);
        let wind = pair && changes_order(c, s, me);
        let mut groups = [[0usize; 4]; 256];
        let mut seen = [0usize; 256];
        let mut scored = vec![];
        for &i in &ranking {
            let Some((mask, targets)) = role(c, s, me, wind, &own[i]) else {
                continue;
            };
            let repeat = groups[mask][targets];
            if repeat >= if root { 4 } else { 2 } {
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
                usize::from(pos >= 3 && repeat > 0)
            } else if two_against_one {
                match mask {
                    _ if pos > 0 => 10 + pos,
                    0 => 0,
                    WIND => 1,
                    _ if mask != GUARDS
                        && (0..2usize).any(|i| {
                            mask & (1 << i) != 0 && s.sides[me].pokemon[i].protect_streak == 0
                        }) =>
                    {
                        2
                    }
                    FAKE_OUT | PRIORITY | MULTI_HIT => 3,
                    _ => 4 + penalty,
                }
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
        rows.truncate(if root { 16 } else { 4 });
        Self {
            own,
            rows,
            order,
            replies,
            two_against_one,
        }
    }
}
