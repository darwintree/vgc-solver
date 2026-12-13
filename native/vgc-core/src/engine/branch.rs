//! Working turn branches, inline `HpDist` arithmetic & threshold splitting,
//! zero-string-allocation mid-turn branch merging, and canonical outcome finalization.

use std::hash::{Hash, Hasher};

use rustc_hash::{FxHashMap, FxHasher};
use smallvec::SmallVec;

use crate::context::{ability_flag, MoveSpecialKind, StaticContext, StaticPokemonData};
use crate::engine::invariance::ActionObservation;
use crate::engine::{terminal_utility, StepOutcome, StepResult};
use crate::state::{
    BattlePhase, HpDist, HpEntry, PendingQueuedAction, PersistentState, PokemonState,
    SideTurnTransient, SlotTurnTransient, TurnScratch,
};

pub const EPS: f64 = 1e-12;
const HP_SCRATCH_CAP: usize = 1024;

pub type TransientPokemon = SlotTurnTransient;
pub type TransientSide = SideTurnTransient;

/// Active mid-turn branch carrying persistent state, probability mass,
/// intra-turn transient flags, and remaining queued move actions.
#[derive(Debug, Clone)]
pub struct WorkingBranch {
    pub state: PersistentState,
    pub prob: f64,
    pub transient: [TransientSide; 2],
    pub remaining_actions: SmallVec<[PendingQueuedAction; 4]>,
}

impl WorkingBranch {
    #[inline]
    pub fn from_root(state: PersistentState, prob: f64) -> Self {
        Self {
            state,
            prob,
            transient: [TransientSide::default(), TransientSide::default()],
            remaining_actions: SmallVec::new(),
        }
    }

    #[inline]
    pub fn with_actions(
        state: PersistentState,
        prob: f64,
        transient: [TransientSide; 2],
        remaining_actions: SmallVec<[PendingQueuedAction; 4]>,
    ) -> Self {
        Self {
            state,
            prob,
            transient,
            remaining_actions,
        }
    }
}

/// Behavioral HP thresholds where a sparse `HpDist` must split into separate branches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HpThreshold {
    Ko,
    FullHp,
    HalfOrLess,
    ThirdOrLess,
    QuarterOrLess,
    ExactAtMost(u16),
}

pub struct HpSplitResult {
    pub matched: Option<WorkingBranch>,
    pub unmatched: Option<WorkingBranch>,
    pub did_split: bool,
}

#[inline]
pub fn hp_min(p: &PokemonState) -> u16 {
    match p.hp_dist {
        Some(ref dist) if !dist.is_empty() => dist[0].hp,
        _ => p.hp,
    }
}

#[inline]
pub fn hp_max(p: &PokemonState) -> u16 {
    match p.hp_dist {
        Some(ref dist) if !dist.is_empty() => dist[dist.len() - 1].hp,
        _ => p.hp,
    }
}

#[inline]
fn set_hp_det(p: &mut PokemonState, hp: u16) {
    p.hp = hp;
    p.hp_dist = None;
    p.fainted = hp == 0;
}

/// Writes a sorted, probability-normalized `HpDist` onto `p`, collapsing to
/// deterministic `hp_dist = None` whenever <= 1 distinct HP outcome remains.
pub fn set_normalized_hp_dist(
    p: &mut PokemonState,
    entries: &[HpEntry],
    scratch: &mut TurnScratch,
) {
    if entries.is_empty() {
        set_hp_det(p, 0);
        return;
    }
    if entries.len() == 1 {
        let e0 = entries[0];
        set_hp_det(p, if e0.prob <= EPS { 0 } else { e0.hp });
        return;
    }

    let dense = &mut scratch.hp_dense_prob;
    scratch.hp_dense_idx.clear();
    let mut total = 0.0f64;
    let mut overflow = false;

    for &e in entries {
        if e.prob <= EPS {
            continue;
        }
        let hp_idx = e.hp as usize;
        if hp_idx >= HP_SCRATCH_CAP {
            overflow = true;
            break;
        }
        if dense[hp_idx] == 0.0 {
            scratch.hp_dense_idx.push(e.hp);
        }
        dense[hp_idx] += e.prob;
        total += e.prob;
    }

    if !overflow {
        let count = scratch.hp_dense_idx.len();
        if count == 0 || total <= EPS {
            for &hp in &scratch.hp_dense_idx {
                dense[hp as usize] = 0.0;
            }
            scratch.hp_dense_idx.clear();
            set_hp_det(p, 0);
            return;
        }
        if count == 1 {
            let hp = scratch.hp_dense_idx[0];
            dense[hp as usize] = 0.0;
            scratch.hp_dense_idx.clear();
            set_hp_det(p, hp);
            return;
        }
        scratch.hp_dense_idx.sort_unstable();
        let inv_total = 1.0 / total;
        let mut dist = HpDist::with_capacity(count);
        for &hp in &scratch.hp_dense_idx {
            let prob = dense[hp as usize] * inv_total;
            dense[hp as usize] = 0.0;
            dist.push(HpEntry { hp, prob });
        }
        scratch.hp_dense_idx.clear();
        p.hp = dist[0].hp;
        p.hp_dist = Some(Box::new(dist));
        p.fainted = false;
        return;
    }

    for &hp in &scratch.hp_dense_idx {
        dense[hp as usize] = 0.0;
    }
    scratch.hp_dense_idx.clear();
    let mut by_hp: FxHashMap<u16, f64> = FxHashMap::default();
    total = 0.0;
    for &e in entries {
        if e.prob > EPS {
            *by_hp.entry(e.hp).or_insert(0.0) += e.prob;
            total += e.prob;
        }
    }
    if by_hp.is_empty() || total <= EPS {
        set_hp_det(p, 0);
        return;
    }
    let mut sorted: SmallVec<[(u16, f64); 16]> = by_hp.into_iter().collect();
    sorted.sort_unstable_by_key(|&(hp, _)| hp);
    if sorted.len() == 1 {
        set_hp_det(p, sorted[0].0);
        return;
    }
    let inv_total = 1.0 / total;
    let mut dist = HpDist::with_capacity(sorted.len());
    for (hp, prob) in sorted {
        dist.push(HpEntry {
            hp,
            prob: prob * inv_total,
        });
    }
    p.hp = dist[0].hp;
    p.hp_dist = Some(Box::new(dist));
    p.fainted = false;
}

/// Convolves a 16-roll uniform damage vector into `p`'s HP (`min_hp = 1` for Sash/Sturdy/Endure).
pub fn apply_damage_rolls_to_hp(
    p: &mut PokemonState,
    rolls: &[u16; 16],
    min_hp: u16,
    scratch: &mut TurnScratch,
) {
    const ROLL_PROB: f64 = 1.0 / 16.0;
    let mut buf: SmallVec<[HpEntry; 32]> = SmallVec::new();
    match p.hp_dist {
        Some(ref dist) => {
            for &e in dist.iter() {
                let ep = e.prob * ROLL_PROB;
                for &dmg in rolls {
                    buf.push(HpEntry {
                        hp: e.hp.saturating_sub(dmg).max(min_hp),
                        prob: ep,
                    });
                }
            }
        }
        None => {
            let base_hp = p.hp;
            for &dmg in rolls {
                buf.push(HpEntry {
                    hp: base_hp.saturating_sub(dmg).max(min_hp),
                    prob: ROLL_PROB,
                });
            }
        }
    }
    set_normalized_hp_dist(p, &buf, scratch);
}

/// Subtracts fixed `damage` from `p`'s HP (deterministic or `HpDist`).
pub fn apply_fixed_damage_to_hp(p: &mut PokemonState, damage: u16, scratch: &mut TurnScratch) {
    if damage == 0 || p.fainted {
        return;
    }
    match p.hp_dist {
        Some(ref dist) => {
            let mut buf: SmallVec<[HpEntry; 16]> = SmallVec::with_capacity(dist.len());
            for &e in dist.iter() {
                buf.push(HpEntry {
                    hp: e.hp.saturating_sub(damage),
                    prob: e.prob,
                });
            }
            set_normalized_hp_dist(p, &buf, scratch);
        }
        None => {
            p.hp = p.hp.saturating_sub(damage);
            p.fainted = p.hp == 0;
        }
    }
}

/// Adds `amount` HP (capped at `max_hp`) to `p` (deterministic or `HpDist`).
pub fn apply_heal_to_hp(p: &mut PokemonState, max_hp: u16, amount: u16, scratch: &mut TurnScratch) {
    if amount == 0 || p.fainted {
        return;
    }
    match p.hp_dist {
        Some(ref dist) => {
            let mut buf: SmallVec<[HpEntry; 16]> = SmallVec::with_capacity(dist.len());
            for &e in dist.iter() {
                buf.push(HpEntry {
                    hp: e.hp.saturating_add(amount).min(max_hp),
                    prob: e.prob,
                });
            }
            set_normalized_hp_dist(p, &buf, scratch);
        }
        None => {
            p.hp = p.hp.saturating_add(amount).min(max_hp);
        }
    }
}

/// Splits a `WorkingBranch` by an arbitrary predicate on a single Pokemon's HP.
pub fn split_branch_by_hp_predicate<F: Fn(u16) -> bool>(
    branch: WorkingBranch,
    side_idx: usize,
    poke_idx: usize,
    scratch: &mut TurnScratch,
    pred: F,
) -> HpSplitResult {
    let p = &branch.state.sides[side_idx].pokemon[poke_idx];
    let Some(ref dist) = p.hp_dist else {
        return if pred(p.hp) {
            HpSplitResult {
                matched: Some(branch),
                unmatched: None,
                did_split: false,
            }
        } else {
            HpSplitResult {
                matched: None,
                unmatched: Some(branch),
                did_split: false,
            }
        };
    };

    let (mut yes, mut no): (SmallVec<[HpEntry; 16]>, SmallVec<[HpEntry; 16]>) =
        (SmallVec::new(), SmallVec::new());
    let (mut yes_prob, mut no_prob) = (0.0f64, 0.0f64);
    for &e in dist.iter() {
        if pred(e.hp) {
            yes.push(e);
            yes_prob += e.prob;
        } else {
            no.push(e);
            no_prob += e.prob;
        }
    }
    if yes.is_empty() {
        return HpSplitResult {
            matched: None,
            unmatched: Some(branch),
            did_split: false,
        };
    }
    if no.is_empty() {
        return HpSplitResult {
            matched: Some(branch),
            unmatched: None,
            did_split: false,
        };
    }

    let mut b_yes = branch.clone();
    b_yes.prob = branch.prob * yes_prob;
    set_normalized_hp_dist(
        &mut b_yes.state.sides[side_idx].pokemon[poke_idx],
        &yes,
        scratch,
    );

    let mut b_no = branch;
    b_no.prob *= no_prob;
    set_normalized_hp_dist(
        &mut b_no.state.sides[side_idx].pokemon[poke_idx],
        &no,
        scratch,
    );

    HpSplitResult {
        matched: Some(b_yes),
        unmatched: Some(b_no),
        did_split: true,
    }
}

/// Splits across standard behavioral HP thresholds (KO, Sash/Sturdy/Multiscale, Sitrus, pinch).
pub fn split_branch_by_threshold(
    branch: WorkingBranch,
    side_idx: usize,
    poke_idx: usize,
    max_hp: u16,
    threshold: HpThreshold,
    scratch: &mut TurnScratch,
) -> HpSplitResult {
    match threshold {
        HpThreshold::Ko => {
            split_branch_by_hp_predicate(branch, side_idx, poke_idx, scratch, |hp| hp == 0)
        }
        HpThreshold::FullHp => {
            split_branch_by_hp_predicate(branch, side_idx, poke_idx, scratch, |hp| hp >= max_hp)
        }
        HpThreshold::HalfOrLess => {
            let cut = max_hp / 2;
            split_branch_by_hp_predicate(branch, side_idx, poke_idx, scratch, |hp| hp <= cut)
        }
        HpThreshold::ThirdOrLess => {
            let cut = max_hp / 3;
            split_branch_by_hp_predicate(branch, side_idx, poke_idx, scratch, |hp| hp <= cut)
        }
        HpThreshold::QuarterOrLess => {
            let cut = max_hp / 4;
            split_branch_by_hp_predicate(branch, side_idx, poke_idx, scratch, |hp| hp <= cut)
        }
        HpThreshold::ExactAtMost(cut) => {
            split_branch_by_hp_predicate(branch, side_idx, poke_idx, scratch, |hp| hp <= cut)
        }
    }
}

/// Collapses all `HpDist`s in a `WorkingBranch` into discrete branches.
pub fn expand_branch_hp_dists(branch: WorkingBranch) -> Vec<WorkingBranch> {
    let mut current = vec![branch];
    for s in 0..2 {
        let team_len = current[0].state.sides[s].pokemon.len();
        for i in 0..team_len {
            if !current
                .iter()
                .any(|b| b.state.sides[s].pokemon[i].hp_dist.is_some())
            {
                continue;
            }
            let mut next = Vec::with_capacity(current.len() * 4);
            for mut item in current {
                let Some(dist) = item.state.sides[s].pokemon[i].hp_dist.take() else {
                    next.push(item);
                    continue;
                };
                let Some((&last, rest)) = dist.split_last() else {
                    continue;
                };
                for &e in rest {
                    let mut cloned = item.clone();
                    let pk = &mut cloned.state.sides[s].pokemon[i];
                    pk.hp = e.hp;
                    pk.fainted = e.hp == 0;
                    cloned.prob = item.prob * e.prob;
                    next.push(cloned);
                }
                let pk = &mut item.state.sides[s].pokemon[i];
                pk.hp = last.hp;
                pk.fainted = last.hp == 0;
                item.prob *= last.prob;
                next.push(item);
            }
            current = next;
        }
    }
    current
}

#[inline]
fn poke_reads_exact_damage(sp: &StaticPokemonData) -> bool {
    sp.moves.iter().any(|m| {
        matches!(
            m.special_kind,
            MoveSpecialKind::Counter | MoveSpecialKind::MirrorCoat | MoveSpecialKind::MetalBurst
        )
    })
}

/// Binary key for mid-turn branch deduplication (ZERO string allocations).
#[derive(Clone, PartialEq, Eq, Hash)]
struct MidTurnKey {
    state: PersistentState,
    transient: [TransientSide; 2],
    remaining: SmallVec<[PendingQueuedAction; 4]>,
}

fn build_mid_turn_key_into(
    ctx: &StaticContext,
    b: &WorkingBranch,
    mask_active_hp: bool,
    state: &mut PersistentState,
) -> ([TransientSide; 2], SmallVec<[PendingQueuedAction; 4]>) {
    state.copy_from(&b.state);
    state.canonicalize_in_place(ctx);
    let mut trans = b.transient;
    if !matches!(state.phase, BattlePhase::Ended { .. }) {
        for (s, side_tr) in trans.iter_mut().enumerate() {
            let side = &mut state.sides[s];
            for sl in 0..(side.active_len as usize).min(2) {
                let idx = side.active[sl];
                if idx < 0 {
                    continue;
                }
                let ui = idx as usize;
                let st_tr = &mut side_tr.slots[sl];
                if st_tr.damaged_this_turn > 0 && !poke_reads_exact_damage(&ctx.sides[s].team[ui]) {
                    st_tr.damaged_this_turn = 1;
                }
                st_tr.damaged_by_side = -1;
                st_tr.damaged_by_slot = -1;
                if mask_active_hp && !side.pokemon[ui].fainted {
                    side.pokemon[ui].hp = 0;
                    side.pokemon[ui].hp_dist = None;
                }
            }
        }
    }
    let mut remaining = b.remaining_actions.clone();
    for a in &mut remaining {
        a.priority = 0;
        a.speed = 0;
    }
    (trans, remaining)
}

/// Zero-copy fast-reject for two unmasked mid-turn branches: checks only fields
/// preserved identically by `canonicalize_in_place`.
#[inline]
fn mid_turn_pair_plausibly_equal(a: &WorkingBranch, b: &WorkingBranch) -> bool {
    if a.remaining_actions.len() != b.remaining_actions.len() {
        return false;
    }
    if std::mem::discriminant(&a.state.phase) != std::mem::discriminant(&b.state.phase) {
        return false;
    }
    if let (BattlePhase::Ended { winner: wa }, BattlePhase::Ended { winner: wb }) =
        (&a.state.phase, &b.state.phase)
    {
        return wa == wb;
    }
    for s in 0..2 {
        let sa = &a.state.sides[s];
        let sb = &b.state.sides[s];
        if sa.active_len != sb.active_len
            || sa.active[..(sa.active_len as usize).min(2)]
                != sb.active[..(sb.active_len as usize).min(2)]
            || sa.pokemon.len() != sb.pokemon.len()
        {
            return false;
        }
        for (pa, pb) in sa.pokemon.iter().zip(&sb.pokemon) {
            if pa.fainted != pb.fainted {
                return false;
            }
            if !pa.fainted
                && (pa.hp != pb.hp
                    || pa.status != pb.status
                    || pa.boosts[0] != pb.boosts[0]
                    || pa.boosts[1] != pb.boosts[1]
                    || pa.hp_dist.is_some() != pb.hp_dist.is_some())
            {
                return false;
            }
        }
    }
    true
}

#[inline]
fn hash_poke_hp(p: &PokemonState) -> u64 {
    let mut h = FxHasher::default();
    p.fainted.hash(&mut h);
    if !p.fainted {
        p.hp.hash(&mut h);
        p.hp_dist.hash(&mut h);
    }
    h.finish()
}

/// Merges identical mid-turn `WorkingBranch`es using base-key-first bucketing,
/// a 2-item fast path, binary `MidTurnKey` hashing, and single-slot HP distribution folding.
pub fn merge_active_branches(
    ctx: &StaticContext,
    mut branches: Vec<WorkingBranch>,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    if branches.len() <= 1 {
        branches.retain(|b| b.prob > EPS);
        return branches;
    }
    if branches.len() == 2 {
        if branches[0].prob <= EPS {
            branches.remove(0);
            return branches;
        }
        if branches[1].prob <= EPS {
            branches.pop();
            return branches;
        }
        if !mid_turn_pair_plausibly_equal(&branches[0], &branches[1]) {
            return branches;
        }
        let (t0, r0) =
            build_mid_turn_key_into(ctx, &branches[0], false, &mut scratch.mid_turn_state);
        let (t1, r1) =
            build_mid_turn_key_into(ctx, &branches[1], false, &mut scratch.mid_turn_state2);
        if t0 == t1 && r0 == r1 && scratch.mid_turn_state == scratch.mid_turn_state2 {
            branches[0].prob += branches[1].prob;
            branches.pop();
        }
        return branches;
    }

    let mut active_mask: u16 = 0;
    let mut active_list: SmallVec<[(usize, usize); 4]> = SmallVec::new();
    for b in &branches {
        if b.prob <= EPS || matches!(b.state.phase, BattlePhase::Ended { .. }) {
            continue;
        }
        for s in 0..2 {
            let side = &b.state.sides[s];
            for sl in 0..(side.active_len as usize).min(2) {
                let idx = side.active[sl];
                if idx >= 0 {
                    let bit = 1u16 << (s * 6 + idx as usize);
                    if (active_mask & bit) == 0 {
                        active_mask |= bit;
                        active_list.push((s, idx as usize));
                    }
                }
            }
        }
    }

    type MidTurnBucket = SmallVec<[(MidTurnKey, Vec<WorkingBranch>); 1]>;
    let mut by_base: FxHashMap<u64, MidTurnBucket> =
        FxHashMap::with_capacity_and_hasher(branches.len(), Default::default());
    for b in branches {
        if b.prob > EPS {
            let (trans, rem) = build_mid_turn_key_into(ctx, &b, true, &mut scratch.mid_turn_state);
            let mut hasher = FxHasher::default();
            scratch.mid_turn_state.hash(&mut hasher);
            trans.hash(&mut hasher);
            rem.hash(&mut hasher);
            let h = hasher.finish();
            let entry = by_base.entry(h).or_default();
            if let Some((_, list)) = entry.iter_mut().find(|(k, _)| {
                k.transient == trans && k.remaining == rem && k.state == scratch.mid_turn_state
            }) {
                list.push(b);
            } else {
                entry.push((
                    MidTurnKey {
                        state: scratch.mid_turn_state.clone(),
                        transient: trans,
                        remaining: rem,
                    },
                    vec![b],
                ));
            }
        }
    }

    let mut out = Vec::with_capacity(by_base.len());
    for (_, group_list) in by_base {
        for (_, mut bucket) in group_list {
        if bucket.len() == 1 {
            out.push(bucket.pop().unwrap());
            continue;
        }
        if matches!(bucket[0].state.phase, BattlePhase::Ended { .. }) || active_list.is_empty() {
            let mut first = bucket.remove(0);
            for b in bucket {
                first.prob += b.prob;
            }
            out.push(first);
            continue;
        }

        let mut exact: FxHashMap<SmallVec<[u64; 4]>, WorkingBranch> = FxHashMap::default();
        for b in bucket {
            let mut hp_sig: SmallVec<[u64; 4]> = SmallVec::with_capacity(active_list.len());
            for &(s, idx) in &active_list {
                hp_sig.push(hash_poke_hp(&b.state.sides[s].pokemon[idx]));
            }
            if let Some(prev) = exact.get_mut(&hp_sig) {
                prev.prob += b.prob;
            } else {
                exact.insert(hp_sig, b);
            }
        }

        let mut items: Vec<WorkingBranch> = exact.into_values().collect();
        for &(s, idx) in &active_list {
            if items.len() <= 1 {
                break;
            }
            let mut groups: FxHashMap<SmallVec<[u64; 4]>, Vec<WorkingBranch>> =
                FxHashMap::default();
            let mut passthrough = Vec::new();
            for it in items {
                let pk = &it.state.sides[s].pokemon[idx];
                if pk.fainted || pk.hp == 0 {
                    passthrough.push(it);
                    continue;
                }
                let mut other_sig: SmallVec<[u64; 4]> = SmallVec::with_capacity(active_list.len());
                for &(os, oidx) in &active_list {
                    other_sig.push(if os == s && oidx == idx {
                        0
                    } else {
                        hash_poke_hp(&it.state.sides[os].pokemon[oidx])
                    });
                }
                groups.entry(other_sig).or_default().push(it);
            }
            let mut next_items = passthrough;
            for (_, mut g) in groups {
                if g.len() == 1 {
                    next_items.push(g.pop().unwrap());
                    continue;
                }
                let total_p: f64 = g.iter().map(|x| x.prob).sum();
                let mut merged: SmallVec<[HpEntry; 32]> = SmallVec::new();
                for x in &g {
                    let w = x.prob / total_p;
                    let pk = &x.state.sides[s].pokemon[idx];
                    match pk.hp_dist {
                        Some(ref dist) => {
                            for &e in dist.iter() {
                                merged.push(HpEntry {
                                    hp: e.hp,
                                    prob: e.prob * w,
                                });
                            }
                        }
                        None => merged.push(HpEntry { hp: pk.hp, prob: w }),
                    }
                }
                let mut rep = g.remove(0);
                rep.prob = total_p;
                set_normalized_hp_dist(&mut rep.state.sides[s].pokemon[idx], &merged, scratch);
                next_items.push(rep);
            }
            items = next_items;
        }
        out.extend(items);
        }
    }
    out
}

/// Collapses all `HpDist`s in a `PersistentState` directly into `(PersistentState, prob)`
/// without carrying dead intra-turn `transient` or `remaining_actions` fields.
pub fn expand_state_hp_dists(state: PersistentState, prob: f64) -> Vec<(PersistentState, f64)> {
    let mut current: Vec<(PersistentState, f64)> = vec![(state, prob)];
    for s in 0..2 {
        let team_len = current[0].0.sides[s].pokemon.len();
        for i in 0..team_len {
            if !current
                .iter()
                .any(|(st, _)| st.sides[s].pokemon[i].hp_dist.is_some())
            {
                continue;
            }
            let mut next = Vec::with_capacity(current.len() * 4);
            for (mut st, p) in current {
                let Some(dist) = st.sides[s].pokemon[i].hp_dist.take() else {
                    next.push((st, p));
                    continue;
                };
                let Some((&last, rest)) = dist.split_last() else {
                    continue;
                };
                for &e in rest {
                    let mut out_st = st.clone();
                    let pk = &mut out_st.sides[s].pokemon[i];
                    pk.hp = e.hp;
                    pk.fainted = e.hp == 0;
                    next.push((out_st, p * e.prob));
                }
                let pk = &mut st.sides[s].pokemon[i];
                pk.hp = last.hp;
                pk.fainted = last.hp == 0;
                next.push((st, p * last.prob));
            }
            current = next;
        }
    }
    current
}

/// Collapses remaining `HpDist`s, deduplicates by canonical key (preserving live fields on
/// returned `StepOutcome.state` for multi-turn chaining), and attaches `terminal_utility`.
pub fn finalize_outcomes(
    ctx: &StaticContext,
    branches: Vec<WorkingBranch>,
    remaining_mass: f64,
    branches_evaluated: u32,
) -> StepResult {
    let mut outcomes: Vec<StepOutcome> = Vec::with_capacity(branches.len() * 4);
    // Fast single-branch path when no HP duplicates can exist across branches:
    // expand_state_hp_dists produces strictly distinct HP entries per single branch!
    if branches.len() == 1 {
        let b = branches.into_iter().next().unwrap();
        if b.prob > EPS {
            for (st, p) in expand_state_hp_dists(b.state, b.prob) {
                if p <= EPS {
                    continue;
                }
                let term = terminal_utility(&st);
                outcomes.push(StepOutcome {
                    prob: p,
                    terminal: term,
                    state: st,
                });
            }
        }
        return StepResult {
            outcomes,
            remaining_mass,
            branches_evaluated,
            obs: ActionObservation::all_observed(),
        };
    }

    let mut buckets: FxHashMap<u64, SmallVec<[usize; 2]>> =
        FxHashMap::with_capacity_and_hasher(branches.len() * 4, Default::default());
    let mut canon_keys: Vec<PersistentState> = Vec::with_capacity(branches.len() * 4);

    for b in branches {
        if b.prob <= EPS {
            continue;
        }
        // Check if this branch only varies by single-pokemon HP dist (fast canonicalization!)
        let mut base_key = b.state.clone();
        base_key.canonicalize_in_place(ctx);
        for (st, p) in expand_state_hp_dists(b.state, b.prob) {
            if p <= EPS {
                continue;
            }
            // Update only HP/fainted/ended on base_key without re-running full canonicalize_in_place
            let key = if matches!(st.phase, BattlePhase::Ended { .. }) {
                let mut k = st.clone();
                k.canonicalize_in_place(ctx);
                k
            } else {
                let mut k = base_key.clone();
                for s in 0..2 {
                    for i in 0..st.sides[s].pokemon.len() {
                        let sp = &st.sides[s].pokemon[i];
                        let kp = &mut k.sides[s].pokemon[i];
                        kp.hp = sp.hp;
                        kp.hp_dist = None;
                        kp.fainted = sp.fainted;
                        if sp.fainted {
                            *kp = PokemonState {
                                fainted: true,
                                ..PokemonState::default()
                            };
                        }
                    }
                }
                k
            };
            let mut hasher = FxHasher::default();
            key.hash(&mut hasher);
            let h = hasher.finish();
            let entry = buckets.entry(h).or_default();
            let mut found = None;
            for &pos in entry.iter() {
                if canon_keys[pos] == key {
                    found = Some(pos);
                    break;
                }
            }
            if let Some(pos) = found {
                outcomes[pos].prob += p;
            } else {
                let term = terminal_utility(&st);
                let pos = outcomes.len();
                entry.push(pos);
                canon_keys.push(key);
                outcomes.push(StepOutcome {
                    prob: p,
                    terminal: term,
                    state: st,
                });
            }
        }
    }

    StepResult {
        outcomes,
        remaining_mass,
        branches_evaluated,
        obs: ActionObservation::all_observed(),
    }
}

/// Distributional finalization: keeps `HpDist` intact on each returned state and merges
/// probabilities for branches whose canonical states are identical. Non-`Ended` states are
/// canonicalized in place so callers do not need to clone or re-canonicalize; `Ended` states
/// deduplicate by winner while preserving their `sides` so callers can compute faint masks.
pub fn finalize_outcomes_dist(
    ctx: &StaticContext,
    mut branches: Vec<WorkingBranch>,
    remaining_mass: f64,
    branches_evaluated: u32,
) -> StepResult {
    if branches.is_empty() {
        return StepResult {
            outcomes: Vec::new(),
            remaining_mass,
            branches_evaluated,
            obs: ActionObservation::all_observed(),
        };
    }
    if branches.len() == 1 {
        let mut b = branches.pop().unwrap();
        let outcomes = if b.prob > EPS {
            let term = terminal_utility(&b.state);
            if !matches!(b.state.phase, BattlePhase::Ended { .. }) {
                b.state.canonicalize_in_place(ctx);
            }
            vec![StepOutcome {
                prob: b.prob,
                terminal: term,
                state: b.state,
            }]
        } else {
            Vec::new()
        };
        return StepResult {
            outcomes,
            remaining_mass,
            branches_evaluated,
            obs: ActionObservation::all_observed(),
        };
    }
    if branches.len() == 2 {
        let mut b1 = branches.pop().unwrap();
        let mut b0 = branches.pop().unwrap();
        let mut outcomes = Vec::with_capacity(2);
        if b0.prob <= EPS && b1.prob <= EPS {
            return StepResult {
                outcomes,
                remaining_mass,
                branches_evaluated,
                obs: ActionObservation::all_observed(),
            };
        }
        if b0.prob <= EPS {
            let term = terminal_utility(&b1.state);
            if !matches!(b1.state.phase, BattlePhase::Ended { .. }) {
                b1.state.canonicalize_in_place(ctx);
            }
            outcomes.push(StepOutcome {
                prob: b1.prob,
                terminal: term,
                state: b1.state,
            });
            return StepResult {
                outcomes,
                remaining_mass,
                branches_evaluated,
                obs: ActionObservation::all_observed(),
            };
        }
        if b1.prob <= EPS {
            let term = terminal_utility(&b0.state);
            if !matches!(b0.state.phase, BattlePhase::Ended { .. }) {
                b0.state.canonicalize_in_place(ctx);
            }
            outcomes.push(StepOutcome {
                prob: b0.prob,
                terminal: term,
                state: b0.state,
            });
            return StepResult {
                outcomes,
                remaining_mass,
                branches_evaluated,
                obs: ActionObservation::all_observed(),
            };
        }
        let same = match (b0.state.phase.clone(), b1.state.phase.clone()) {
            (BattlePhase::Ended { winner: w0 }, BattlePhase::Ended { winner: w1 }) => w0 == w1,
            (BattlePhase::Ended { .. }, _) => {
                b1.state.canonicalize_in_place(ctx);
                false
            }
            (_, BattlePhase::Ended { .. }) => {
                b0.state.canonicalize_in_place(ctx);
                false
            }
            _ => {
                b0.state.canonicalize_in_place(ctx);
                b1.state.canonicalize_in_place(ctx);
                b0.state == b1.state
            }
        };
        if same {
            b0.prob += b1.prob;
            let term = terminal_utility(&b0.state);
            outcomes.push(StepOutcome {
                prob: b0.prob,
                terminal: term,
                state: b0.state,
            });
        } else {
            let t0 = terminal_utility(&b0.state);
            let t1 = terminal_utility(&b1.state);
            outcomes.push(StepOutcome {
                prob: b0.prob,
                terminal: t0,
                state: b0.state,
            });
            outcomes.push(StepOutcome {
                prob: b1.prob,
                terminal: t1,
                state: b1.state,
            });
        }
        return StepResult {
            outcomes,
            remaining_mass,
            branches_evaluated,
            obs: ActionObservation::all_observed(),
        };
    }

    let mut outcomes: Vec<StepOutcome> = Vec::with_capacity(branches.len());
    let mut buckets: FxHashMap<u64, SmallVec<[usize; 2]>> =
        FxHashMap::with_capacity_and_hasher(branches.len(), Default::default());
    let mut ended_slots: [Option<usize>; 3] = [None; 3];

    for mut b in branches {
        if b.prob <= EPS {
            continue;
        }
        if let BattlePhase::Ended { winner } = b.state.phase {
            let slot = (winner + 1).clamp(0, 2) as usize;
            if let Some(pos) = ended_slots[slot] {
                outcomes[pos].prob += b.prob;
            } else {
                let term = terminal_utility(&b.state);
                let pos = outcomes.len();
                ended_slots[slot] = Some(pos);
                outcomes.push(StepOutcome {
                    prob: b.prob,
                    terminal: term,
                    state: b.state,
                });
            }
            continue;
        }
        b.state.canonicalize_in_place(ctx);
        let mut hasher = FxHasher::default();
        b.state.hash(&mut hasher);
        let h = hasher.finish();
        let entry = buckets.entry(h).or_default();
        let mut found = None;
        for &pos in entry.iter() {
            if outcomes[pos].state == b.state {
                found = Some(pos);
                break;
            }
        }
        if let Some(pos) = found {
            outcomes[pos].prob += b.prob;
        } else {
            let term = terminal_utility(&b.state);
            let pos = outcomes.len();
            entry.push(pos);
            outcomes.push(StepOutcome {
                prob: b.prob,
                terminal: term,
                state: b.state,
            });
        }
    }

    StepResult {
        outcomes,
        remaining_mass,
        branches_evaluated,
        obs: ActionObservation::all_observed(),
    }
}

#[inline]
pub fn has_active_ability_flag(sp: &StaticPokemonData, p: &PokemonState, flag_bit: usize) -> bool {
    !p.fainted
        && p.ability_active
        && !p.gastro_acid
        && crate::engine::damage::active_ability_spec(sp, p).has_flag(flag_bit)
}

#[inline]
pub fn side_has_active_ability_flag(
    ctx: &StaticContext,
    state: &PersistentState,
    side_idx: usize,
    flag_bit: usize,
) -> bool {
    let side = &state.sides[side_idx];
    for sl in 0..(side.active_len as usize).min(2) {
        let idx = side.active[sl];
        if idx >= 0
            && has_active_ability_flag(
                &ctx.sides[side_idx].team[idx as usize],
                &side.pokemon[idx as usize],
                flag_bit,
            )
        {
            return true;
        }
    }
    false
}

#[inline]
pub fn is_unnerved(ctx: &StaticContext, state: &PersistentState, side_idx: usize) -> bool {
    side_has_active_ability_flag(ctx, state, 1 - side_idx, ability_flag::UNNERVE)
}
