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

/// Keep a positive upper bound for an underflowed branch until retain_mass
/// transfers it to the unknown tail. A genuinely impossible event stays zero.
#[inline]
pub(crate) fn probability_product(p: f64, factor: f64) -> f64 {
    let product = p * factor;
    if product == 0.0 && p > 0.0 && factor > 0.0 {
        f64::from_bits(1)
    } else {
        product
    }
}

/// A conditional weight can be folded back into another distribution
/// before absolute branch pruning. Charge any lost product here instead.
/// An upper bound on conditional mass also bounds its absolute contribution.
#[inline]
pub(crate) fn conditional_product(p: f64, factor: f64, scratch: &mut TurnScratch) -> f64 {
    let product = p * factor;
    if product == 0.0 && p > 0.0 && factor > 0.0 {
        add_unknown_mass(&mut scratch.discarded_mass, f64::from_bits(1));
    }
    product
}

impl WorkingBranch {
    #[inline]
    pub(crate) fn scale_probability(&mut self, factor: f64) {
        self.prob = probability_product(self.prob, factor);
    }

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
        set_hp_det(p, if e0.prob <= 0.0 { 0 } else { e0.hp });
        return;
    }

    let dense = &mut scratch.hp_dense_prob;
    scratch.hp_dense_idx.clear();
    let mut total = 0.0f64;
    let mut overflow = false;

    for &e in entries {
        if e.prob <= 0.0 {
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
        if count == 0 || total <= 0.0 {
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
        let mut dist = HpDist::with_capacity(count);
        for &hp in &scratch.hp_dense_idx {
            let prob = dense[hp as usize] / total;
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
        if e.prob > 0.0 {
            *by_hp.entry(e.hp).or_insert(0.0) += e.prob;
            total += e.prob;
        }
    }
    if by_hp.is_empty() || total <= 0.0 {
        set_hp_det(p, 0);
        return;
    }
    let mut sorted: SmallVec<[(u16, f64); 16]> = by_hp.into_iter().collect();
    sorted.sort_unstable_by_key(|&(hp, _)| hp);
    if sorted.len() == 1 {
        set_hp_det(p, sorted[0].0);
        return;
    }
    let mut dist = HpDist::with_capacity(sorted.len());
    for (hp, prob) in sorted {
        dist.push(HpEntry {
            hp,
            prob: prob / total,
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
                if ep == 0.0 && e.prob > 0.0 {
                    add_unknown_mass(&mut scratch.discarded_mass, e.prob);
                    continue;
                }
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
    b_yes.scale_probability(yes_prob);
    set_normalized_hp_dist(
        &mut b_yes.state.sides[side_idx].pokemon[poke_idx],
        &yes,
        scratch,
    );

    let mut b_no = branch;
    b_no.scale_probability(no_prob);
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

/// Materialize only the HP variable observed by an exact-value effect.
pub(crate) fn expand_slot_hp(
    current: Vec<WorkingBranch>,
    s: usize,
    i: usize,
) -> Vec<WorkingBranch> {
    if !current
        .iter()
        .any(|b| b.state.sides[s].pokemon[i].hp_dist.is_some())
    {
        return current;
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
            cloned.scale_probability(e.prob);
            next.push(cloned);
        }
        let pk = &mut item.state.sides[s].pokemon[i];
        pk.hp = last.hp;
        pk.fainted = last.hp == 0;
        item.scale_probability(last.prob);
        next.push(item);
    }
    next
}

/// Collapses all `HpDist`s in a `WorkingBranch` into discrete branches.
pub fn expand_branch_hp_dists(branch: WorkingBranch) -> Vec<WorkingBranch> {
    let mut current = vec![branch];
    for s in 0..2 {
        let team_len = current[0].state.sides[s].pokemon.len();
        for i in 0..team_len {
            current = expand_slot_hp(current, s, i);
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

fn build_mid_turn_key_into(
    ctx: &StaticContext,
    b: &WorkingBranch,
    mask_active_hp: bool,
    state: &mut PersistentState,
) -> ([TransientSide; 2], SmallVec<[PendingQueuedAction; 4]>) {
    state.copy_from_masked(&b.state, mask_active_hp);
    state.canonicalize_in_place(ctx);
    let mut trans = b.transient;
    if !matches!(state.phase, BattlePhase::Ended { .. }) {
        for (s, side_tr) in trans.iter_mut().enumerate() {
            let side = &state.sides[s];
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
            }
        }
    }
    let mut remaining = b.remaining_actions.clone();
    for a in &mut remaining {
        // Gale Wings priority is fixed before the first move and can differ by HP.
        a.speed = 0;
    }
    (trans, remaining)
}

/// Zero-copy fast check for two mid-turn branches: returns `None` if they cannot
/// share an active-HP-masked key or differ on >1 alive active slot's HP;
/// `Some(None)` if all HP/HpDists are identical; `Some(Some((s, idx)))` if they
/// differ on exactly one alive active slot's HP (eligible for in-place HpDist fold).
#[inline]
fn pair_hp_diff(a: &WorkingBranch, b: &WorkingBranch) -> Option<Option<(usize, usize)>> {
    if a.remaining_actions.len() != b.remaining_actions.len() {
        return None;
    }
    if std::mem::discriminant(&a.state.phase) != std::mem::discriminant(&b.state.phase) {
        return None;
    }
    if let (BattlePhase::Ended { winner: wa }, BattlePhase::Ended { winner: wb }) =
        (&a.state.phase, &b.state.phase)
    {
        return (wa == wb).then_some(None);
    }
    let mut diff_slot: Option<(usize, usize)> = None;
    for s in 0..2 {
        let sa = &a.state.sides[s];
        let sb = &b.state.sides[s];
        let act_n = (sa.active_len as usize).min(2);
        if sa.active_len != sb.active_len
            || sa.active[..act_n] != sb.active[..act_n]
            || sa.pokemon.len() != sb.pokemon.len()
        {
            return None;
        }
        let a0 = if act_n > 0 { sa.active[0] } else { -1 };
        let a1 = if act_n > 1 { sa.active[1] } else { -1 };
        for (i, (pa, pb)) in sa.pokemon.iter().zip(&sb.pokemon).enumerate() {
            if pa.fainted != pb.fainted {
                return None;
            }
            if pa.fainted {
                continue;
            }
            if pa.status != pb.status
                || pa.boosts[0] != pb.boosts[0]
                || pa.boosts[1] != pb.boosts[1]
            {
                return None;
            }
            if pa.hp != pb.hp || pa.hp_dist.as_deref() != pb.hp_dist.as_deref() {
                let is_active = i as i8 == a0 || i as i8 == a1;
                if !is_active || diff_slot.is_some() {
                    return None;
                }
                diff_slot = Some((s, i));
            }
        }
    }
    Some(diff_slot)
}

#[inline]
fn same_hp(a: &WorkingBranch, b: &WorkingBranch, (s, i): (usize, usize)) -> bool {
    let x = &a.state.sides[s].pokemon[i];
    let y = &b.state.sides[s].pokemon[i];
    x.fainted == y.fainted && x.hp == y.hp && x.hp_dist == y.hp_dist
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

#[inline]
fn active_hp_sig(b: &WorkingBranch, active_list: &[(usize, usize)]) -> [u64; 4] {
    let mut sig = [0u64; 4];
    for (k, &(s, idx)) in active_list.iter().enumerate() {
        sig[k] = hash_poke_hp(&b.state.sides[s].pokemon[idx]);
    }
    sig
}

fn fold_slot_hp_indices(
    branches: &mut [WorkingBranch],
    indices: &[usize],
    s: usize,
    idx: usize,
    scratch: &mut TurnScratch,
) {
    let total_p: f64 = indices.iter().map(|&bi| branches[bi].prob).sum();
    let inv_total = 1.0 / total_p;
    let mut merged: SmallVec<[HpEntry; 32]> = SmallVec::new();
    for &bi in indices {
        let w = branches[bi].prob * inv_total;
        let pk = &branches[bi].state.sides[s].pokemon[idx];
        match pk.hp_dist {
            Some(ref dist) => {
                for &e in dist.iter() {
                    merged.push(HpEntry {
                        hp: e.hp,
                        prob: conditional_product(e.prob, w, scratch),
                    });
                }
            }
            None => merged.push(HpEntry { hp: pk.hp, prob: w }),
        }
    }
    let rep = indices[0];
    branches[rep].prob = total_p;
    set_normalized_hp_dist(
        &mut branches[rep].state.sides[s].pokemon[idx],
        &merged,
        scratch,
    );
}

/// FastTwoSum for nonnegative probabilities. Round up only if the sum
/// lost mass, including when one contribution is below the other's ulp.
pub(crate) fn add_unknown_mass(total: &mut f64, p: f64) {
    let (large, small) = if *total >= p {
        (*total, p)
    } else {
        (p, *total)
    };
    let sum = large + small;
    *total = if sum - large < small {
        sum.next_up()
    } else {
        sum
    };
}

// Only prune absolute branch probabilities. HP entries are conditional
// weights and must survive normalization until their branch is known.
fn retain_mass(prob: f64, discarded: &mut f64) -> bool {
    if prob > EPS {
        return true;
    }
    if prob > 0.0 {
        add_unknown_mass(discarded, prob);
    }
    false
}

/// Merges identical mid-turn `WorkingBranch`es in place using scratch-pooled
/// base-key bucketing, 2-branch exact + single-slot HP folding, and stack HP signatures.
pub fn merge_active_branches(
    ctx: &StaticContext,
    mut branches: Vec<WorkingBranch>,
    scratch: &mut TurnScratch,
) -> Vec<WorkingBranch> {
    branches.retain(|b| retain_mass(b.prob, &mut scratch.discarded_mass));
    if branches.len() <= 1 {
        return branches;
    }
    if branches.len() == 2 {
        if !matches!(pair_hp_diff(&branches[0], &branches[1]), Some(None)) {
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

    let n = branches.len();
    let use_hash_index = n > 8;
    if use_hash_index {
        scratch.merge.index.clear();
    }
    let mut keys_used = 0usize;
    let mut buckets: SmallVec<[SmallVec<[usize; 4]>; 8]> = SmallVec::new();

    for (bi, b) in branches.iter().enumerate() {
        if keys_used == scratch.merge.keys.len() {
            scratch.merge.keys.push((
                0,
                PersistentState::default(),
                [TransientSide::default(), TransientSide::default()],
                SmallVec::new(),
            ));
        }
        let (trans, rem) =
            build_mid_turn_key_into(ctx, b, true, &mut scratch.merge.keys[keys_used].1);
        let mut hasher = FxHasher::default();
        scratch.merge.keys[keys_used].1.hash(&mut hasher);
        trans.hash(&mut hasher);
        rem.hash(&mut hasher);
        let h = hasher.finish();

        let (prefix, tail) = scratch.merge.keys.split_at(keys_used);
        let cand_state = &tail[0].1;
        let mut found: Option<usize> = None;
        if use_hash_index {
            if let Some(cands) = scratch.merge.index.get(&h) {
                for &ki in cands {
                    let k = &prefix[ki];
                    if k.2 == trans && k.3 == rem && k.1 == *cand_state {
                        found = Some(ki);
                        break;
                    }
                }
            }
        } else {
            for (ki, k) in prefix.iter().enumerate() {
                if k.0 == h && k.2 == trans && k.3 == rem && k.1 == *cand_state {
                    found = Some(ki);
                    break;
                }
            }
        }

        if let Some(ki) = found {
            buckets[ki].push(bi);
        } else {
            let slot = &mut scratch.merge.keys[keys_used];
            slot.0 = h;
            slot.2 = trans;
            slot.3 = rem;
            if use_hash_index {
                scratch.merge.index.entry(h).or_default().push(keys_used);
            }
            let mut list = SmallVec::new();
            list.push(bi);
            buckets.push(list);
            keys_used += 1;
        }
    }

    let mut alive: SmallVec<[bool; 32]> = SmallVec::from_elem(false, n);
    for bucket in buckets {
        if bucket.len() == 1 {
            alive[bucket[0]] = true;
            continue;
        }
        let mut active_list: SmallVec<[(usize, usize); 4]> = SmallVec::new();
        if !matches!(branches[bucket[0]].state.phase, BattlePhase::Ended { .. }) {
            let mut active_mask: u16 = 0;
            for s in 0..2 {
                let side = &branches[bucket[0]].state.sides[s];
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
        if matches!(branches[bucket[0]].state.phase, BattlePhase::Ended { .. })
            || active_list.is_empty()
        {
            let rep = bucket[0];
            for &bi in &bucket[1..] {
                branches[rep].prob += branches[bi].prob;
            }
            alive[rep] = true;
            continue;
        }
        if bucket.len() == 2 {
            let (i0, i1) = (bucket[0], bucket[1]);
            let mut diff_count = 0usize;
            let mut diff_slot = (0usize, 0usize);
            for &(s, idx) in &active_list {
                if !same_hp(&branches[i0], &branches[i1], (s, idx)) {
                    diff_count += 1;
                    diff_slot = (s, idx);
                }
            }
            if diff_count == 0 {
                branches[i0].prob += branches[i1].prob;
                alive[i0] = true;
            } else if diff_count == 1
                && !branches[i0].state.sides[diff_slot.0].pokemon[diff_slot.1].fainted
                && branches[i0].state.sides[diff_slot.0].pokemon[diff_slot.1].hp > 0
                && !branches[i1].state.sides[diff_slot.0].pokemon[diff_slot.1].fainted
                && branches[i1].state.sides[diff_slot.0].pokemon[diff_slot.1].hp > 0
            {
                fold_slot_hp_indices(&mut branches, &[i0, i1], diff_slot.0, diff_slot.1, scratch);
                alive[i0] = true;
            } else {
                alive[i0] = true;
                alive[i1] = true;
            }
            continue;
        }

        scratch.merge.exact_map.clear();
        let mut items: SmallVec<[usize; 8]> = SmallVec::with_capacity(bucket.len());
        for bi in bucket {
            let hp_sig = active_hp_sig(&branches[bi], &active_list);
            if let Some(&rep) = scratch.merge.exact_map.get(&hp_sig).filter(|&&r| {
                active_list
                    .iter()
                    .all(|&slot| same_hp(&branches[r], &branches[bi], slot))
            }) {
                branches[rep].prob += branches[bi].prob;
            } else {
                scratch.merge.exact_map.insert(hp_sig, bi);
                items.push(bi);
            }
        }

        for (slot_k, &(s, idx)) in active_list.iter().enumerate() {
            if items.len() <= 1 {
                break;
            }
            scratch.merge.group_map.clear();
            let mut next_items: SmallVec<[usize; 8]> = SmallVec::with_capacity(items.len());
            for &bi in &items {
                let pk = &branches[bi].state.sides[s].pokemon[idx];
                if pk.fainted || pk.hp == 0 {
                    next_items.push(bi);
                    continue;
                }
                let mut other_sig = active_hp_sig(&branches[bi], &active_list);
                other_sig[slot_k] = 0;
                scratch
                    .merge
                    .group_map
                    .entry(other_sig)
                    .or_default()
                    .push(bi);
            }
            let groups: SmallVec<[SmallVec<[usize; 4]>; 8]> =
                scratch.merge.group_map.drain().map(|(_, g)| g).collect();
            for g in groups {
                // Signatures only index candidates. Folding one slot requires
                // identical distributions on every other active slot.
                if g.len() == 1
                    || !g[1..].iter().all(|&bi| {
                        active_list.iter().all(|&slot| {
                            slot == (s, idx) || same_hp(&branches[g[0]], &branches[bi], slot)
                        })
                    })
                {
                    next_items.extend(g);
                } else {
                    fold_slot_hp_indices(&mut branches, &g, s, idx, scratch);
                    next_items.push(g[0]);
                }
            }
            items = next_items;
        }
        for bi in items {
            alive[bi] = true;
        }
    }

    let mut idx = 0usize;
    branches.retain(|_| {
        let keep = alive[idx];
        idx += 1;
        keep
    });
    branches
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
                    next.push((out_st, probability_product(p, e.prob)));
                }
                let pk = &mut st.sides[s].pokemon[i];
                pk.hp = last.hp;
                pk.fainted = last.hp == 0;
                next.push((st, probability_product(p, last.prob)));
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
    mut branches: Vec<WorkingBranch>,
    mut remaining_mass: f64,
    branches_evaluated: u32,
) -> StepResult {
    branches.retain(|b| retain_mass(b.prob, &mut remaining_mass));
    let mut outcomes: Vec<StepOutcome> = Vec::with_capacity(branches.len() * 4);
    // Fast single-branch path when no HP duplicates can exist across branches:
    // expand_state_hp_dists produces strictly distinct HP entries per single branch!
    if branches.len() == 1 {
        let b = branches.into_iter().next().unwrap();
        for (st, p) in expand_state_hp_dists(b.state, b.prob) {
            if retain_mass(p, &mut remaining_mass) {
                outcomes.push(StepOutcome {
                    prob: p,
                    terminal: terminal_utility(&st),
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
        // Check if this branch only varies by single-pokemon HP dist (fast canonicalization!)
        let mut base_key = b.state.clone();
        base_key.canonicalize_in_place(ctx);
        for (st, p) in expand_state_hp_dists(b.state, b.prob) {
            if !retain_mass(p, &mut remaining_mass) {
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
    mut remaining_mass: f64,
    branches_evaluated: u32,
) -> StepResult {
    branches.retain(|b| retain_mass(b.prob, &mut remaining_mass));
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
        let term = terminal_utility(&b.state);
        if !matches!(b.state.phase, BattlePhase::Ended { .. }) {
            b.state.canonicalize_in_place(ctx);
        }
        let outcomes = vec![StepOutcome {
            prob: b.prob,
            terminal: term,
            state: b.state,
        }];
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
        if let BattlePhase::Ended { winner } = b.state.phase {
            // The phase encodes P1, P2 and draw as 0, 1 and 2 respectively.
            let slot = usize::from(winner.min(2));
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
