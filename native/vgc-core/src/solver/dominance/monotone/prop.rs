//! Monotone propagation. Runs while the group shard write lock is held and
//! only touches peer `SeqlockBound` leaves and OnceLock signatures.

use crate::solver::arena::{
    BoundSnapshot, ChunkedArena, NodeId, DEFAULT_LOWER, DEFAULT_UPPER, EPSILON, MAX_ND_FRONTIER,
};
use crate::solver::signatures::{MonotoneKind, MonotoneSignature};

use super::{lower_pos, vec_dominates, Frontier2D, FrontierNd, MonotoneGroup};
use crate::solver::dominance::PropagationOutput;

fn push(
    arena: &ChunkedArena,
    id: NodeId,
    lower: bool,
    source: BoundSnapshot,
    out: &mut PropagationOutput,
    touched: &mut Vec<(NodeId, BoundSnapshot)>,
) {
    let result = arena
        .get(id)
        .bound
        .publish(&arena.domains, lower, source.endpoint(lower));
    if result.changed {
        out.monotone_updates += u64::from(result.lower_improved || result.upper_improved);
        out.updated_nodes.push(id);
        touched.push((id, result.snapshot));
    }
}

fn peer_sig(arena: &ChunkedArena, id: NodeId) -> Option<&MonotoneSignature> {
    arena.get(id).mono_sig.get().and_then(|sig| sig.as_ref())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn propagate_1d(
    arena: &ChunkedArena,
    source_id: NodeId,
    target: i16,
    flags: (bool, bool),
    group: &MonotoneGroup,
    root_id: Option<NodeId>,
    out: &mut PropagationOutput,
    touched: &mut Vec<(NodeId, BoundSnapshot)>,
) {
    let (can_lower, can_upper) = flags;
    let source = arena.get(source_id).bound.read();
    let lo = lower_pos(group, target);
    if can_lower {
        for entry in group.nodes.iter().skip(lo + 1) {
            let peer = arena.get(entry.id).bound.read();
            if peer.lower >= source.lower - EPSILON {
                break;
            }
            if Some(entry.id) == root_id {
                continue;
            }
            push(arena, entry.id, true, source, out, touched);
        }
    }
    if can_upper {
        for entry in group.nodes.iter().take(lo).rev() {
            let peer = arena.get(entry.id).bound.read();
            if peer.upper <= source.upper + EPSILON {
                break;
            }
            if Some(entry.id) == root_id {
                continue;
            }
            push(arena, entry.id, false, source, out, touched);
        }
    }
}

pub(super) fn would_insert_2d(
    source: &BoundSnapshot,
    hp: (i16, i16),
    flags: (bool, bool),
    group: &MonotoneGroup,
) -> (bool, bool) {
    let (h1, h2) = hp;
    let (can_lower, can_upper) = flags;
    let try_lo = can_lower
        && !group.lower_frontier.iter().any(|f| {
            f.h1 <= h1
                && f.h2 >= h2
                && f.val >= source.lower - EPSILON
                && f.depth <= source.lower_depth
                && (f.faint_mask & !source.lower_faint_mask) == 0
                && (!f.used_drain || source.lower_used_drain)
        });
    let try_hi = can_upper
        && !group.upper_frontier.iter().any(|f| {
            f.h1 >= h1
                && f.h2 <= h2
                && f.val <= source.upper + EPSILON
                && f.depth <= source.upper_depth
                && (f.faint_mask & !source.upper_faint_mask) == 0
                && (!f.used_drain || source.upper_used_drain)
        });
    (try_lo, try_hi)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn propagate_2d(
    arena: &ChunkedArena,
    source_id: NodeId,
    hp: (i16, i16),
    flags: (bool, bool),
    group: &mut MonotoneGroup,
    root_id: Option<NodeId>,
    out: &mut PropagationOutput,
    touched: &mut Vec<(NodeId, BoundSnapshot)>,
) {
    let (h1, h2) = hp;
    let (can_lower, can_upper) = flags;
    let source = arena.get(source_id).bound.read();
    if can_lower {
        let dominated = group.lower_frontier.iter().any(|f| {
            f.h1 <= h1
                && f.h2 >= h2
                && f.val >= source.lower - EPSILON
                && f.depth <= source.lower_depth
                && (f.faint_mask & !source.lower_faint_mask) == 0
                && (!f.used_drain || source.lower_used_drain)
        });
        if !dominated {
            group.lower_frontier.retain(|f| {
                !(f.h1 >= h1
                    && f.h2 <= h2
                    && f.val <= source.lower + EPSILON
                    && f.depth >= source.lower_depth
                    && (source.lower_faint_mask & !f.faint_mask) == 0
                    && (!source.lower_used_drain || f.used_drain))
            });
            group.lower_frontier.push(Frontier2D {
                h1,
                h2,
                val: source.lower,
                depth: source.lower_depth,
                faint_mask: source.lower_faint_mask,
                used_drain: source.lower_used_drain,
                domain: source.lower_pp_domain,
            });
            for entry in &group.nodes {
                if entry.id == source_id || Some(entry.id) == root_id {
                    continue;
                }
                let Some(sig) = peer_sig(arena, entry.id) else {
                    continue;
                };
                if sig.kind != MonotoneKind::TwoD {
                    continue;
                }
                let (ph1, ph2) = (sig.h1.unwrap_or(0), sig.h2.unwrap_or(0));
                let peer = arena.get(entry.id).bound.read();
                if ph1 >= h1 && ph2 <= h2 && peer.lower < source.lower - EPSILON {
                    push(arena, entry.id, true, source, out, touched);
                }
            }
        }
    }
    if can_upper {
        let dominated = group.upper_frontier.iter().any(|f| {
            f.h1 >= h1
                && f.h2 <= h2
                && f.val <= source.upper + EPSILON
                && f.depth <= source.upper_depth
                && (f.faint_mask & !source.upper_faint_mask) == 0
                && (!f.used_drain || source.upper_used_drain)
        });
        if !dominated {
            group.upper_frontier.retain(|f| {
                !(f.h1 <= h1
                    && f.h2 >= h2
                    && f.val >= source.upper - EPSILON
                    && f.depth >= source.upper_depth
                    && (source.upper_faint_mask & !f.faint_mask) == 0
                    && (!source.upper_used_drain || f.used_drain))
            });
            group.upper_frontier.push(Frontier2D {
                h1,
                h2,
                val: source.upper,
                depth: source.upper_depth,
                faint_mask: source.upper_faint_mask,
                used_drain: source.upper_used_drain,
                domain: source.upper_pp_domain,
            });
            for entry in &group.nodes {
                if entry.id == source_id || Some(entry.id) == root_id {
                    continue;
                }
                let Some(sig) = peer_sig(arena, entry.id) else {
                    continue;
                };
                if sig.kind != MonotoneKind::TwoD {
                    continue;
                }
                let (ph1, ph2) = (sig.h1.unwrap_or(0), sig.h2.unwrap_or(0));
                let peer = arena.get(entry.id).bound.read();
                if ph1 <= h1 && ph2 >= h2 && peer.upper > source.upper + EPSILON {
                    push(arena, entry.id, false, source, out, touched);
                }
            }
        }
    }
}

pub(super) fn would_insert_nd(
    source: &BoundSnapshot,
    vec: &[i16],
    flags: (bool, bool),
    group: &MonotoneGroup,
) -> (bool, bool) {
    let (can_lower, can_upper) = flags;
    let try_lo = can_lower
        && !group.lower_frontier_nd.iter().any(|f| {
            f.val >= source.lower - EPSILON
                && f.depth <= source.lower_depth
                && (f.faint_mask & !source.lower_faint_mask) == 0
                && (!f.used_drain || source.lower_used_drain)
                && vec_dominates(vec, &f.vec)
        });
    let try_hi = can_upper
        && !group.upper_frontier_nd.iter().any(|f| {
            f.val <= source.upper + EPSILON
                && f.depth <= source.upper_depth
                && (f.faint_mask & !source.upper_faint_mask) == 0
                && (!f.used_drain || source.upper_used_drain)
                && vec_dominates(&f.vec, vec)
        });
    (try_lo, try_hi)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn propagate_nd(
    arena: &ChunkedArena,
    source_id: NodeId,
    vec: &[i16],
    flags: (bool, bool),
    group: &mut MonotoneGroup,
    root_id: Option<NodeId>,
    out: &mut PropagationOutput,
    touched: &mut Vec<(NodeId, BoundSnapshot)>,
) {
    let (can_lower, can_upper) = flags;
    let source = arena.get(source_id).bound.read();
    if can_lower {
        let dominated = group.lower_frontier_nd.iter().any(|f| {
            f.val >= source.lower - EPSILON
                && f.depth <= source.lower_depth
                && (f.faint_mask & !source.lower_faint_mask) == 0
                && (!f.used_drain || source.lower_used_drain)
                && vec_dominates(vec, &f.vec)
        });
        if !dominated {
            group.lower_frontier_nd.retain(|f| {
                !(f.val <= source.lower + EPSILON
                    && f.depth >= source.lower_depth
                    && (source.lower_faint_mask & !f.faint_mask) == 0
                    && (!source.lower_used_drain || f.used_drain)
                    && vec_dominates(&f.vec, vec))
            });
            if group.lower_frontier_nd.len() < MAX_ND_FRONTIER {
                group.lower_frontier_nd.push(FrontierNd {
                    vec: vec.into(),
                    val: source.lower,
                    depth: source.lower_depth,
                    faint_mask: source.lower_faint_mask,
                    used_drain: source.lower_used_drain,
                    domain: source.lower_pp_domain,
                });
            }
            for entry in &group.nodes {
                if entry.id == source_id || Some(entry.id) == root_id {
                    continue;
                }
                let Some(sig) = peer_sig(arena, entry.id) else {
                    continue;
                };
                if sig.kind != MonotoneKind::ND {
                    continue;
                }
                let peer = arena.get(entry.id).bound.read();
                if peer.lower < source.lower - EPSILON && vec_dominates(&sig.vec, vec) {
                    push(arena, entry.id, true, source, out, touched);
                }
            }
        }
    }
    if can_upper {
        let dominated = group.upper_frontier_nd.iter().any(|f| {
            f.val <= source.upper + EPSILON
                && f.depth <= source.upper_depth
                && (f.faint_mask & !source.upper_faint_mask) == 0
                && (!f.used_drain || source.upper_used_drain)
                && vec_dominates(&f.vec, vec)
        });
        if !dominated {
            group.upper_frontier_nd.retain(|f| {
                !(f.val >= source.upper - EPSILON
                    && f.depth >= source.upper_depth
                    && (source.upper_faint_mask & !f.faint_mask) == 0
                    && (!source.upper_used_drain || f.used_drain)
                    && vec_dominates(vec, &f.vec))
            });
            if group.upper_frontier_nd.len() < MAX_ND_FRONTIER {
                group.upper_frontier_nd.push(FrontierNd {
                    vec: vec.into(),
                    val: source.upper,
                    depth: source.upper_depth,
                    faint_mask: source.upper_faint_mask,
                    used_drain: source.upper_used_drain,
                    domain: source.upper_pp_domain,
                });
            }
            for entry in &group.nodes {
                if entry.id == source_id || Some(entry.id) == root_id {
                    continue;
                }
                let Some(sig) = peer_sig(arena, entry.id) else {
                    continue;
                };
                if sig.kind != MonotoneKind::ND {
                    continue;
                }
                let peer = arena.get(entry.id).bound.read();
                if peer.upper > source.upper + EPSILON && vec_dominates(vec, &sig.vec) {
                    push(arena, entry.id, false, source, out, touched);
                }
            }
        }
    }
    let _ = (DEFAULT_LOWER, DEFAULT_UPPER);
}
