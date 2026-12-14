//! Monotone-group corner selection: H1 / H2 / TwoD / ND.

use crate::solver::arena::{ChunkedArena, NodeId, EPSILON};
use crate::solver::dominance::vec_dominates;
use crate::solver::signatures::MonotoneKind;

use super::scratch::{GroupEntry, GroupMember};

fn mono_h1(arena: &ChunkedArena, id: NodeId) -> i16 {
    arena
        .get(id)
        .mono_sig
        .get()
        .and_then(|s| s.as_ref())
        .and_then(|s| s.h1)
        .unwrap_or(0)
}

fn mono_h2(arena: &ChunkedArena, id: NodeId) -> i16 {
    arena
        .get(id)
        .mono_sig
        .get()
        .and_then(|s| s.as_ref())
        .and_then(|s| s.h2)
        .unwrap_or(0)
}

fn mono_vec(arena: &ChunkedArena, id: NodeId) -> &[i16] {
    arena
        .get(id)
        .mono_sig
        .get()
        .and_then(|s| s.as_ref())
        .map(|s| s.vec.as_slice())
        .unwrap_or(&[])
}

fn bound(arena: &ChunkedArena, id: NodeId) -> (f64, f64) {
    let snap = arena.get(id).bound.read();
    (snap.lower, snap.upper)
}

/// Picks the winning outcome from one monotone group.
pub(crate) fn pick(arena: &ChunkedArena, group: &GroupEntry, prefer_lower: bool) -> GroupMember {
    let kind = group.kind;
    let members = group.members.as_slice();
    if members.len() == 1 {
        return members[0];
    }
    match kind {
        MonotoneKind::ND => pick_nd(arena, members, prefer_lower),
        MonotoneKind::TwoD => pick_two_d(arena, members, prefer_lower),
        MonotoneKind::H1 | MonotoneKind::H2 => {
            pick_ordered(arena, members, prefer_lower, kind == MonotoneKind::H1)
        }
    }
}

/// ND: Pareto filter on the monotone vector, then weighted-gain maximisation.
fn pick_nd(arena: &ChunkedArena, members: &[GroupMember], prefer_lower: bool) -> GroupMember {
    let mut candidates: Vec<&GroupMember> = Vec::new();
    for m in members {
        let c = m.child;
        let cv = mono_vec(arena, c);
        let mut dominated = false;
        if prefer_lower {
            let cu = bound(arena, c).1;
            for candidate in &candidates {
                let cand = candidate.child;
                let cand_u = bound(arena, cand).1;
                if cand_u >= cu - EPSILON && vec_dominates(cv, mono_vec(arena, cand)) {
                    dominated = true;
                    break;
                }
            }
        } else {
            let cl = bound(arena, c).0;
            for candidate in &candidates {
                let cand = candidate.child;
                let cand_l = bound(arena, cand).0;
                if cand_l <= cl + EPSILON && vec_dominates(mono_vec(arena, cand), cv) {
                    dominated = true;
                    break;
                }
            }
        }
        if !dominated {
            candidates.push(m);
        }
    }
    if candidates.len() == 1 {
        return *candidates[0];
    }
    let mut best = *candidates[0];
    let mut best_gain = -1.0;
    for member in candidates {
        let c = member.child;
        let cv = mono_vec(arena, c);
        let mut gain = 0.0;
        if prefer_lower {
            let cu = bound(arena, c).1;
            for m in members {
                let p = m.child;
                if vec_dominates(mono_vec(arena, p), cv) {
                    let d = cu - bound(arena, p).0;
                    if d > 0.0 {
                        gain += m.prob * d;
                    }
                }
            }
        } else {
            let cl = bound(arena, c).0;
            for m in members {
                let p = m.child;
                if vec_dominates(cv, mono_vec(arena, p)) {
                    let d = bound(arena, p).1 - cl;
                    if d > 0.0 {
                        gain += m.prob * d;
                    }
                }
            }
        }
        if gain > best_gain + EPSILON {
            best_gain = gain;
            best = *member;
        }
    }
    best
}

/// H1 / H2: sort by the monotone coordinate, then maximise prefix/suffix gain.
fn pick_ordered(
    arena: &ChunkedArena,
    members: &[GroupMember],
    prefer_lower: bool,
    is_h1: bool,
) -> GroupMember {
    let key = |id: NodeId| {
        if is_h1 {
            mono_h1(arena, id)
        } else {
            -mono_h2(arena, id)
        }
    };
    let mut order: Vec<GroupMember> = members.to_vec();
    order.sort_by(|a, b| key(a.child).cmp(&key(b.child)));
    let mut best = order[0];
    let mut best_gain = -1.0;
    for i in 0..order.len() {
        let c = order[i].child;
        let mut gain = 0.0;
        if prefer_lower {
            let cu = bound(arena, c).1;
            for m in order.iter().skip(i) {
                let d = cu - bound(arena, m.child).0;
                if d > 0.0 {
                    gain += m.prob * d;
                }
            }
        } else {
            let cl = bound(arena, c).0;
            for m in order.iter().take(i + 1) {
                let d = bound(arena, m.child).1 - cl;
                if d > 0.0 {
                    gain += m.prob * d;
                }
            }
        }
        if gain > best_gain + EPSILON {
            best_gain = gain;
            best = order[i];
        }
    }
    best
}

/// TwoD: sort one coordinate, prune Pareto-undominated corners, then maximise gain.
fn pick_two_d(arena: &ChunkedArena, members: &[GroupMember], prefer_lower: bool) -> GroupMember {
    let mut order: Vec<GroupMember> = members.to_vec();
    if prefer_lower {
        order.sort_by(|a, b| {
            let ka = mono_h1(arena, a.child);
            let kb = mono_h1(arena, b.child);
            ka.cmp(&kb)
                .then_with(|| mono_h2(arena, b.child).cmp(&mono_h2(arena, a.child)))
        });
    } else {
        order.sort_by(|a, b| {
            let ka = mono_h1(arena, b.child);
            let kb = mono_h1(arena, a.child);
            ka.cmp(&kb)
                .then_with(|| mono_h2(arena, a.child).cmp(&mono_h2(arena, b.child)))
        });
    }

    let mut candidates: Vec<&GroupMember> = Vec::new();
    for m in &order {
        let c = m.child;
        let h1 = mono_h1(arena, c);
        let h2 = mono_h2(arena, c);
        let mut dominated = false;
        for candidate in &candidates {
            let cand = candidate.child;
            let ch1 = mono_h1(arena, cand);
            let ch2 = mono_h2(arena, cand);
            if prefer_lower {
                let cu = bound(arena, c).1;
                let cand_u = bound(arena, cand).1;
                if ch1 <= h1 && ch2 >= h2 && cand_u >= cu - EPSILON {
                    dominated = true;
                    break;
                }
            } else {
                let cl = bound(arena, c).0;
                let cand_l = bound(arena, cand).0;
                if ch1 >= h1 && ch2 <= h2 && cand_l <= cl + EPSILON {
                    dominated = true;
                    break;
                }
            }
        }
        if !dominated {
            candidates.push(m);
        }
    }
    if candidates.len() == 1 {
        return *candidates[0];
    }

    let mut best = *candidates[0];
    let mut best_gain = -1.0;
    for member in candidates {
        let c = member.child;
        let ch1 = mono_h1(arena, c);
        let ch2 = mono_h2(arena, c);
        let mut gain = 0.0;
        if prefer_lower {
            let cu = bound(arena, c).1;
            for m in members {
                let p = m.child;
                if mono_h1(arena, p) >= ch1 && mono_h2(arena, p) <= ch2 {
                    let d = cu - bound(arena, p).0;
                    if d > 0.0 {
                        gain += m.prob * d;
                    }
                }
            }
        } else {
            let cl = bound(arena, c).0;
            for m in members {
                let p = m.child;
                if mono_h1(arena, p) <= ch1 && mono_h2(arena, p) >= ch2 {
                    let d = bound(arena, p).1 - cl;
                    if d > 0.0 {
                        gain += m.prob * d;
                    }
                }
            }
        }
        if gain > best_gain + EPSILON {
            best_gain = gain;
            best = *member;
        }
    }
    best
}
