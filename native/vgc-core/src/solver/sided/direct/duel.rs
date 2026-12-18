//! One survivor on each side, after the root of an admitted direct game.
//!
//! Orient every state towards the proving side. Couple action order, accuracy,
//! criticals and damage rolls at two different positive HP points. A KO ends
//! the duel in the attacker's favour even on recoil. Otherwise the roll is
//! the exact damage dealt, so the heal/cost is independent of current HP.
//! Healing with a cap and subtracting costs preserve HP order. No other direct
//! effect reads HP. Induction therefore permits the adverse corner both on
//! entry and between the two attacks. This argument needs the last survivor
//! on *both* sides (no ally, redirection after a KO, or replacement).
use super::{model::*, safe, Instant, MatrixScratch};

#[cfg(test)]
#[path = "duel_tests.rs"]
mod tests;

// Scores are multiples of 2^-31. Even a full pair of attacks fits in u64
// before rounding. Round only after adding the mutually exclusive outcomes.
type Score = u32;
const WIN: Score = 1 << 31;
const UNKNOWN: Score = u32::MAX;
const UNIT: u64 = 100 * 24 * 16;
const STAGES: usize = 13;
const STREAKS: usize = 7;
const SHOTS: usize = 2 * 64 * STAGES;
const LIMIT: usize = 8; // Four moves, each aimed at the foe or a vacant ally.
const DEN: [u64; STREAKS] = [1, 3, 9, 27, 81, 243, 729];

#[derive(Clone, Copy, Default)]
struct Hit {
    damage: u16,
    heal: u16,
    cost: u16,
    mass: u16,
}

#[derive(Clone, Copy, Default)]
struct Split {
    ko: u16,
    start: u16,
    len: u16,
}

#[derive(Default)]
struct Shot {
    by_hp: Vec<u8>,
    splits: Vec<Split>,
    hits: Vec<Hit>,
    min: u16,
    max: u16,
    max_heal: u16,
    max_cost: u16,
}

impl Shot {
    // A KO wins before recoil or Life Orb. For nonlethal rolls, the damage
    // actually dealt is the roll itself. Thus the same list works up to the
    // next KO threshold. Misses pay neither recoil nor Life Orb.
    fn new(d: &Damage, m: Move, ours: bool, orb: u16, max_hp: u16, group: u16) -> Self {
        let amount = |x: u16| {
            if m.num == 0 {
                return 0;
            }
            let den = u32::from(m.den);
            ((u32::from(x) * u32::from(m.num) + den / 2) / den).max(1) as u16
        };
        let max = d.normal[15].max(d.crit[15]);
        let mut shot = Self {
            min: if m.accuracy == 100 {
                d.normal[0].min(d.crit[0])
            } else {
                0
            },
            max,
            max_heal: if m.recoil { 0 } else { amount(max) },
            max_cost: orb.saturating_add(if m.recoil { amount(max) } else { 0 }),
            by_hp: Vec::with_capacity(usize::from(max_hp.min(max.saturating_add(1))) + 1),
            splits: Vec::new(),
            hits: Vec::new(),
        };
        // HP above the largest roll shares the last nonlethal split.
        let max_hp = max_hp.min(max.saturating_add(1));
        shot.by_hp.push(0);
        let mut hp = 1;
        loop {
            // At most 33 different splits, each with at most 33 entries.
            let start = shot.hits.len() as u16;
            let mut ko = 0;
            let mut through = max_hp;
            if m.accuracy < 100 {
                shot.hits.push(Hit {
                    mass: (100 - u16::from(m.accuracy)) * 384,
                    ..Hit::default()
                });
            }
            for (rolls, copies) in [(&d.normal, 23), (&d.crit, 1)] {
                let mut pos = 0;
                let weight = copies * u16::from(m.accuracy);
                while pos < 16 {
                    let lo = rolls[pos];
                    if lo >= hp {
                        ko += weight * (16 - pos) as u16;
                        through = through.min(lo);
                        break;
                    }
                    let cap = lo.saturating_add(group).min(hp - 1);
                    let mut end = pos + 1;
                    while end < 16 && rolls[end] <= cap {
                        end += 1
                    }
                    let hi = rolls[end - 1];
                    let damage = if ours { lo } else { hi };
                    let recoil = if m.recoil {
                        amount(if ours { hi } else { lo })
                    } else {
                        0
                    };
                    shot.hits.push(Hit {
                        damage,
                        heal: if m.recoil { 0 } else { amount(damage) },
                        cost: orb.saturating_add(recoil),
                        mass: weight * (end - pos) as u16,
                    });
                    pos = end;
                }
            }
            let split = Split {
                ko,
                start,
                len: shot.hits.len() as u16 - start,
            };
            shot.by_hp
                .resize(usize::from(through) + 1, shot.splits.len() as u8);
            shot.splits.push(split);
            if through == max_hp {
                break;
            }
            hp = through + 1;
        }
        shot
    }

    #[inline]
    fn split(&self, hp: u16) -> (u64, &[Hit]) {
        let s = self.splits[self.by_hp[usize::from(hp).min(self.by_hp.len() - 1)] as usize];
        (
            u64::from(s.ko),
            &self.hits[s.start as usize..(s.start + s.len) as usize],
        )
    }
}

#[derive(Clone, Copy)]
struct Choice {
    base: usize,
    rank: i32,
    guard: bool,
    boost: u8,
    conditional: bool,
}

impl Choice {
    #[inline]
    fn attack(self) -> bool {
        !self.guard && self.boost == 0
    }
}

// A stronger directed attack must win the comparison on *every* quantile,
// including criticals, at every reachable stage. Equal rank and trigger keep
// both orders and opposing Sucker Punch behaviour unchanged. Equal accuracy
// couples misses and Life Orb payments. Equal drain fractions preserve healing.
// With recoil require identical rolls, since higher damage can kill the user.
fn covers(g: &Game, t: &Turn, a: Cmd, b: Cmd) -> bool {
    let (m, n) = (g.moves[a.index()], g.moves[b.index()]);
    if t.rank[a.index()] != t.rank[b.index()] || !m.attack() || !n.attack() {
        return false;
    }
    let i = a.user();
    if a.target() != b.target() {
        return false;
    }
    if a.target() == i ^ 1 {
        // Both fail. They are still attacks of this rank for Sucker Punch.
        return true;
    }
    if (m.accuracy, m.conditional, m.recoil, m.num, m.den)
        != (n.accuracy, n.conditional, n.recoil, n.num, n.den)
    {
        return false;
    }
    let mut point = Board::default(); // Partner down, including Last Respects.
    for stage in g.root.attack[i]..=6 {
        point.attack[i] = stage;
        let x = g.damage(t, &point, a);
        let y = g.damage(t, &point, b);
        if m.recoil {
            if x.normal != y.normal || x.crit != y.crit {
                return false;
            }
        } else if (x.normal[0] == 0) != (y.normal[0] == 0)
            || x.normal.iter().zip(y.normal.iter()).any(|(p, q)| p < q)
            || x.crit.iter().zip(y.crit.iter()).any(|(p, q)| p < q)
        {
            return false;
        }
    }
    true
}

fn commands(
    g: &Game,
    t: &Turn,
    i: usize,
    j: usize,
    ours: bool,
    pp: &[u8; 17],
    ply: usize,
) -> Vec<Cmd> {
    let legal = &g.reduced[(1 << i) | (1 << j)][i / 2];
    let mut kept = Vec::with_capacity(LIMIT);
    for pair in legal {
        let c = pair[i & 1];
        let m = g.moves[c.index()];
        // Direct admission rules out Struggle. A slot costs at most one PP
        // per turn. Only offer a guaranteed legal row, and give the opponent
        // every initially available move even if it might be exhausted.
        if ours && usize::from(pp[c.index()].min(m.initial_pp)) <= ply {
            continue;
        }
        // Compare the two aims of the SAME selectable move. They spend the
        // same PP and are both attacks, even if conditional or blocked. With
        // neither recoil nor orb, a successful hit can only help the actor.
        // Keep the empty aim if targeting the foe could cost any HP.
        if c.target() == i ^ 1
            && m.attack()
            && !m.recoil
            && g.orb[i] == 0
            && legal.iter().any(|p| p[i & 1] == c.aim(j))
        {
            continue;
        }
        // The horizon's action sets do not observe which of two equivalent
        // slots was used here. Never remove the last representative of a tie.
        if kept.iter().any(|&a| covers(g, t, a, c)) {
            continue;
        }
        kept.retain(|&a| !covers(g, t, c, a));
        kept.push(c);
    }
    kept
}

struct Hand {
    moves: Vec<Choice>,
    guard: bool,
}

// A cut at h separates h from h+1. Zero always separates a KO from a
// survivor. Pull cuts back through all possible effects of a turn, including
// doing nothing. We can use a superset of effects (even impossible orders):
// that only leaves extra cuts. No HP endpoint or roll is rounded here.
#[derive(Default)]
struct Grid {
    offsets: [Vec<usize>; 2],
    size: usize,
}

impl Grid {
    fn build(r: &Round, shots: &[Shot], next: &mut [Vec<bool>; 2]) -> Self {
        // Keep the original addressing on large or synthetic domains.
        let [a, b] = r.max.map(usize::from);
        if a.max(b) > 512 || a.min(b) == 0 {
            return Self {
                offsets: Default::default(),
                size: a * b,
            };
        }
        let mut size = 1;
        let offsets = std::array::from_fn(|i| {
            let max = usize::from(r.max[i]);
            let mut end = vec![false; max];
            end[0] = true;
            // Capped end-of-turn recovery, for positive HP only.
            for (h, &cut) in next[i].iter().enumerate().skip(usize::from(r.heal[i]) + 1) {
                end[h - usize::from(r.heal[i])] = cut;
            }
            // With zero continuation for two reset streaks, only a
            // successful guard can carry a nonzero value past this turn.
            // Such a branch changes no HP except end-of-turn recovery.
            let mut after = end.clone();
            if r.last_attack {
                after[1..].fill(false);
            }
            let mut damage = Vec::new();
            let mut effects = Vec::new();
            for who in 0..2 {
                for c in &r.hands[who].moves {
                    if c.base == SHOTS {
                        continue;
                    }
                    for s in &shots[c.base..c.base + STAGES] {
                        if who == i {
                            // The forced-win check allows even a maximum
                            // drain roll and ignores its subsequent cost.
                            // Keep that predicate fixed within each class.
                            if s.max_heal != 0 {
                                effects.push((usize::from(s.max_heal), 0));
                            }
                            for h in &s.hits {
                                if h.heal != 0 || h.cost != 0 {
                                    effects.push((usize::from(h.heal), usize::from(h.cost)));
                                }
                            }
                        } else {
                            // Split changes include every raw roll below max
                            // HP. Grouped nonlethal damage is itself a roll.
                            for (h, pair) in s.by_hp.windows(2).enumerate().skip(1) {
                                if pair[0] != pair[1] {
                                    damage.push(h);
                                }
                            }
                        }
                    }
                }
            }
            damage.sort_unstable();
            damage.dedup();
            effects.sort_unstable();
            effects.dedup();
            let incoming = |cuts: &[bool]| {
                let mut result = cuts.to_vec();
                for &d in &damage {
                    for (v, &cut) in result[d..].iter_mut().zip(cuts) {
                        *v |= cut;
                    }
                }
                result
            };
            let own = |cuts: &[bool]| {
                let mut result = cuts.to_vec();
                for &(heal, cost) in &effects {
                    // min(hp + heal, max) - cost crosses t at t + cost - heal,
                    // only when t + cost is below the cap.
                    let start = heal.saturating_sub(cost);
                    let shift = cost.saturating_sub(heal);
                    if heal.max(cost) < max {
                        for (v, &cut) in result[shift..].iter_mut().zip(&cuts[start..max - cost]) {
                            *v |= cut;
                        }
                    }
                }
                result
            };
            let mut cuts = incoming(&after);
            if !effects.is_empty() {
                cuts = own(&cuts);
                for (v, cut) in cuts.iter_mut().zip(incoming(&own(&after))) {
                    *v |= cut;
                }
            }
            if r.last_attack {
                for (v, cut) in cuts.iter_mut().zip(end) {
                    *v |= cut;
                }
            }
            let mut index = 0;
            let mut map = vec![0; max + 1];
            for hp in 1..=max {
                if hp > 1 && cuts[hp - 1] {
                    index += 1;
                }
                map[hp] = index * size;
            }
            size *= index + 1;
            next[i] = cuts;
            map
        });
        Self { offsets, size }
    }

    #[inline]
    fn cell(&self, hp: [u16; 2], width: u16) -> usize {
        if self.offsets[0].is_empty() {
            usize::from(hp[0] - 1) * usize::from(width) + usize::from(hp[1] - 1)
        } else {
            self.offsets[0][usize::from(hp[0])] + self.offsets[1][usize::from(hp[1])]
        }
    }
}

struct Round {
    hands: [Hand; 2],
    ceiling: [Score; STREAKS],
    max: [u16; 2],
    heal: [u16; 2],
    grid: Grid,
    last_attack: bool,
}

struct Book {
    rounds: Vec<[Round; 4]>,
    shots: Vec<Shot>,
    stages: [std::ops::RangeInclusive<i8>; 4],
    side: usize,
}

impl Book {
    fn new(g: &Game, side: usize, pp: &[u8; 17], group: u16, depth: usize) -> Self {
        let stages: [_; 4] = std::array::from_fn(|i| {
            let root = g.root.attack[i];
            let boost = g.moves[4 * i..4 * i + 4].iter().any(|m| m.boost > 0);
            root..=if boost { 6 } else { root }
        });
        let mut shots: Vec<Shot> = (0..SHOTS).map(|_| Shot::default()).collect();
        let mut rounds: Vec<[Round; 4]> = g
            .turns
            .iter()
            .take(depth)
            .enumerate()
            .map(|(ply, t)| {
                std::array::from_fn(|pair| {
                    let slots = [pair / 2, 2 + pair % 2];
                    let live = [slots[side], slots[side ^ 1]];
                    let hands = std::array::from_fn(|who| {
                        let (i, j) = (live[who], live[who ^ 1]);
                        let mut moves = Vec::new();
                        let mut guard = false;
                        for c in commands(g, t, i, j, who == 0, pp, ply) {
                            let m = g.moves[c.index()];
                            let rank = t.rank[c.index()];
                            let mut base = SHOTS;
                            if m.attack() && c.target() == j {
                                base = (64 * t.grassy + c.0 as usize) * STAGES;
                                let mut point = Board::default();
                                for stage in stages[i].clone() {
                                    let shot = &mut shots[base + (stage + 6) as usize];
                                    if !shot.by_hp.is_empty() {
                                        continue;
                                    }
                                    point.attack[i] = stage;
                                    let d = g.damage(t, &point, c);
                                    if d.normal[0] != 0 {
                                        *shot =
                                            Shot::new(d, m, who == 0, g.orb[i], g.max[j], group);
                                    }
                                }
                            }
                            guard |= m.guard;
                            moves.push(Choice {
                                base,
                                rank,
                                guard: m.guard,
                                boost: m.boost as u8,
                                conditional: m.conditional,
                            });
                        }
                        Hand { moves, guard }
                    });
                    Round {
                        hands,
                        ceiling: [WIN; STREAKS],
                        max: live.map(|i| g.max[i]),
                        heal: live.map(|i| t.heal[i]),
                        grid: Grid::default(),
                        last_attack: false,
                    }
                })
            })
            .collect();

        // Upper limit only for this truncated matrix. The opponent may
        // always Protect. Award us WIN on every failure, and zero after
        // uninterrupted successes. If both guard and theirs goes last,
        // no damage is possible and their streak returns to zero, which
        // can only increase the probability of stalling to the horizon.
        let mut future = [[0; STREAKS]; 4];
        let mut cuts: [[Vec<bool>; 2]; 4] = Default::default();
        for turn in rounds.iter_mut().rev() {
            for ((r, next), axis) in turn.iter_mut().zip(&mut future).zip(&mut cuts) {
                // An unblocked attack always resets both streaks. If the
                // next round then has zero ceiling, all survivors score zero.
                r.last_attack = next[0] == 0;
                r.grid = Grid::build(r, &shots, axis);
                if r.hands[1].guard {
                    r.ceiling = std::array::from_fn(|s| {
                        let n = DEN[s];
                        let v = next[(s + 1).min(6)];
                        ((u64::from(v) + (n - 1) * u64::from(WIN)) / n) as Score
                    });
                }
                *next = r.ceiling;
            }
        }
        Self {
            rounds,
            shots,
            stages,
            side,
        }
    }

    #[inline]
    fn shot(&self, c: Choice, stage: u8) -> Option<&Shot> {
        if c.base == SHOTS {
            return None;
        }
        let shot = &self.shots[c.base + usize::from(stage)];
        (!shot.by_hp.is_empty()).then_some(shot)
    }
}

// Always oriented with the proving side first. Stages are shifted by six.
#[derive(Clone, Copy)]
struct Position {
    hp: [u16; 2],
    stage: [u8; 2],
    streak: [u8; 2],
}

impl Position {
    #[inline]
    fn page(self, ply: usize, pair: usize) -> usize {
        let mut p = ply * 4 + pair;
        for a in self.stage {
            p = p * STAGES + usize::from(a)
        }
        for s in self.streak {
            p = p * STREAKS + usize::from(s)
        }
        p
    }

    #[inline]
    fn hit(mut self, actor: usize, h: Hit, max: u16) -> Self {
        self.hp[actor ^ 1] -= h.damage;
        self.hp[actor] = self.hp[actor]
            .saturating_add(h.heal)
            .min(max)
            .saturating_sub(h.cost);
        self
    }
}

// Dense HP grids are lazy. Reserve a small, direct-mapped fallback for
// unusually large domains and for pages first visited after the dense cap.
// Compare the full (page, cell) key on collisions. Replacement only loses work.
const CACHE_BYTES: usize = 128 << 20;
const SPARSE_LEN: usize = 1 << 16;
type Entry = (u64, Score);
// A non-Protect cell, or the failure branch of Protect, reads neither
// prior streak. Cache just these parts across pages. The slot may be overwritten
// during a recursive call, so always check the complete key before writing.
const SHARED_LEN: usize = 1 << 12;
#[derive(Clone, Copy)]
struct Shared {
    key: u64,
    valid: u64,
    cells: [Score; LIMIT * LIMIT],
}

// Even different HP and stages may lead to exactly the same lower matrix.
// Only cache a completed matrix. Hashes select slots, never equality.
const MIXED_LEN: usize = 1 << 10;
#[derive(Clone, Copy)]
struct Mixed {
    shape: (usize, usize),
    values: [Score; LIMIT * LIMIT],
    score: Score,
}

struct Prices {
    key: u64,
    slot: usize,
    blocked: [Score; 2],
}

impl Prices {
    #[inline]
    fn new(page: usize, cell: usize) -> Self {
        let base = page / (STREAKS * STREAKS);
        let key = ((base as u64) << 32) | cell as u64;
        let slot = key.wrapping_mul(0x9e3779b97f4a7c15) >> (64 - SHARED_LEN.ilog2());
        Self {
            key,
            slot: slot as usize,
            blocked: [UNKNOWN; 2],
        }
    }
}

// Pages belong to one oriented game, horizon, and search. A stored
// entry is a complete integer lower bound. No related mutable state is
// published, so concurrent fills can safely overwrite one another.
use std::sync::{
    atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed},
    Arc, OnceLock,
};
pub(super) struct Pages {
    ids: Box<[OnceLock<Box<[AtomicU32]>>]>,
    bytes: AtomicUsize,
}
impl Pages {
    pub(super) fn new(depth: usize) -> Arc<Self> {
        let pages = depth * 4 * STAGES * STAGES * STREAKS * STREAKS;
        Arc::new(Self {
            ids: (0..pages).map(|_| OnceLock::new()).collect(),
            bytes: AtomicUsize::new(CACHE_BYTES - 20 * 1024 * 1024),
        })
    }
}
struct Cache {
    pages: Arc<Pages>,
    sparse: Box<[Entry]>,
    shared: Box<[Shared]>,
    mixed: Box<[Mixed]>,
}

impl Cache {
    fn new(pages: Arc<Pages>) -> Self {
        Self {
            pages,
            sparse: Box::default(),
            shared: vec![
                Shared {
                    key: 0,
                    valid: 0,
                    cells: [0; LIMIT * LIMIT]
                };
                SHARED_LEN
            ]
            .into_boxed_slice(),
            mixed: Box::default(),
        }
    }

    fn mixed(&mut self, matrix: &[Score], n: usize, lp: &mut MatrixScratch) -> Score {
        let mut values = [0.; LIMIT * LIMIT];
        let values = &mut values[..matrix.len()];
        // The ordinary one- and two-dimensional solvers are already cheap.
        let slot = if n > 2 && matrix.len() > 2 * n {
            if self.mixed.is_empty() {
                self.mixed = vec![
                    Mixed {
                        shape: (0, 0),
                        values: [0; LIMIT * LIMIT],
                        score: 0
                    };
                    MIXED_LEN
                ]
                .into_boxed_slice();
            }
            let hash = matrix.iter().fold(n as u64, |h, &v| {
                (h.rotate_left(5) ^ u64::from(v)).wrapping_mul(0x9e3779b97f4a7c15)
            });
            let index = hash >> (64 - MIXED_LEN.ilog2());
            let e = &mut self.mixed[index as usize];
            if e.shape == (matrix.len(), n) && &e.values[..matrix.len()] == matrix {
                return e.score;
            }
            Some(e)
        } else {
            None
        };
        for (dst, &v) in values.iter_mut().zip(matrix) {
            *dst = f64::from(v) / f64::from(WIN);
        }
        let score = (safe(values, n, lp) * f64::from(WIN)) as Score;
        if let Some(e) = slot {
            e.shape = (matrix.len(), n);
            e.values[..matrix.len()].copy_from_slice(matrix);
            e.score = score;
        }
        score
    }

    #[inline]
    fn slot(page: usize, cell: usize) -> (usize, u64) {
        let key = ((page as u64) << 32) | cell as u64;
        let index = key.wrapping_mul(0x9e3779b97f4a7c15) >> (64 - SPARSE_LEN.ilog2());
        (index as usize, key)
    }

    #[inline]
    fn get(&self, page: usize, cell: usize) -> Score {
        if let Some(buf) = self.pages.ids[page].get() {
            if !buf.is_empty() {
                return buf[cell].load(Relaxed).wrapping_sub(1);
            }
        }
        if !self.sparse.is_empty() {
            let (i, key) = Self::slot(page, cell);
            let (stored, v) = self.sparse[i];
            if stored == key {
                return v;
            }
        }
        UNKNOWN
    }

    fn put(&mut self, r: &Round, page: usize, cell: usize, v: Score) {
        let page_data = self.pages.ids[page].get_or_init(|| {
            let size = r.grid.size;
            if size > 65536
                || self
                    .pages
                    .bytes
                    .fetch_update(Relaxed, Relaxed, |left| left.checked_sub(size * 4))
                    .is_err()
            {
                return Box::default();
            }
            (0..size).map(|_| AtomicU32::new(0)).collect()
        });
        if !page_data.is_empty() {
            page_data[cell].store(v + 1, Relaxed);
            return;
        }
        if self.sparse.is_empty() {
            self.sparse = vec![(0, UNKNOWN); SPARSE_LEN].into_boxed_slice();
        }
        let (i, key) = Self::slot(page, cell);
        self.sparse[i] = (key, v);
    }
}

pub(super) struct Duel {
    book: Book,
    cache: Cache,
    pub(super) evals: usize,
    pub(super) moves: usize,
    pub(super) pure: usize,
    pub(super) hits: usize,
    pub(super) calls: usize,
}

impl Duel {
    #[cfg(test)]
    pub(super) fn new(g: &Game, side: usize, pp: &[u8; 17], group: u16, depth: usize) -> Self {
        Self::shared(g, side, pp, group, depth, Pages::new(depth))
    }
    #[cfg(test)]
    pub(super) fn with_point_keys(mut self) -> Self {
        for r in self.book.rounds.iter_mut().flatten() {
            r.last_attack = false;
            r.grid = Grid {
                size: usize::from(r.max[0]) * usize::from(r.max[1]),
                ..Grid::default()
            };
        }
        self
    }

    pub(super) fn shared(
        g: &Game,
        side: usize,
        pp: &[u8; 17],
        group: u16,
        depth: usize,
        pages: Arc<Pages>,
    ) -> Self {
        let book = Book::new(g, side, pp, group, depth);
        let cache = Cache::new(pages);
        Self {
            book,
            cache,
            evals: 0,
            moves: 0,
            pure: 0,
            hits: 0,
            calls: 0,
        }
    }

    pub(super) fn score(
        &mut self,
        b: Board,
        ply: usize,
        lp: &mut MatrixScratch,
        deadline: Instant,
        ended: &mut bool,
    ) -> f64 {
        if *ended || (self.calls % 128 == 0 && Instant::now() >= deadline) {
            *ended = true;
            return 0.;
        }
        let book = &self.book;
        let mask = b.mask();
        if ply == 0
            || ply >= book.rounds.len()
            || !(mask & 3).is_power_of_two()
            || !(mask & 12).is_power_of_two()
        {
            return 0.;
        }
        let slots = [
            usize::from(b.hp[0].hi == 0),
            2 + usize::from(b.hp[2].hi == 0),
        ];
        let pair = slots[0] * 2 + slots[1] - 2;
        let live = [slots[book.side], slots[book.side ^ 1]];
        for (who, &i) in live.iter().enumerate() {
            let h = b.hp[i];
            if h.lo == 0
                || h.lo > h.hi
                || h.hi > book.rounds[ply][pair].max[who]
                || !book.stages[i].contains(&b.attack[i])
                || b.guard[i] > 6
            {
                return 0.;
            }
        }
        let x = Position {
            hp: [b.hp[live[0]].lo, b.hp[live[1]].hi],
            stage: live.map(|i| (b.attack[i] + 6) as u8),
            streak: live.map(|i| b.guard[i]),
        };
        let mut search = Search {
            book,
            pair,
            cache: &mut self.cache,
            lp,
            calls: &mut self.calls,
            hits: &mut self.hits,
            moves: &mut self.moves,
            evals: &mut self.evals,
            pure: &mut self.pure,
            deadline,
            ended,
        };
        f64::from(search.score(ply, x)) / f64::from(WIN)
    }
}

struct Search<'a> {
    book: &'a Book,
    pair: usize,
    cache: &'a mut Cache,
    lp: &'a mut MatrixScratch,
    calls: &'a mut usize,
    hits: &'a mut usize,
    moves: &'a mut usize,
    evals: &'a mut usize,
    pure: &'a mut usize,
    deadline: Instant,
    ended: &'a mut bool,
}

// A cycle of pure best replies often exposes a 2 x 2 support. For
// [a b; c d] with both diagonal entries larger than both off-diagonals,
// p=(d-c)/den and q=(d-b)/den equalize the two columns and rows. Verify
// the rational upper strategy against ALL rows. Accept a lower strategy
// only if its 2^-32 weights guarantee the floor of that upper bound
// against ALL columns. Neither search order nor an LP tolerance enters
// this certificate. A failed check falls back to the complete matrix.
fn crossing(
    rows: usize,
    cols: usize,
    (i, j): (usize, usize),
    (k, l): (usize, usize),
    mut entry: impl FnMut(usize, usize) -> Score,
) -> Option<Score> {
    let (a, b) = (entry(i, j), entry(i, l));
    let (c, d) = (entry(k, j), entry(k, l));
    if a.min(d) <= b.max(c) {
        return None;
    }
    const SCALE: u64 = 1 << 32;
    let den = u64::from(d - c) + u64::from(a - b);
    let q = u64::from(d - b);
    let p = (u64::from(d - c) * SCALE + den / 2) / den;
    // den <= 2^32, entries <= 2^31, so each dot product fits in u64.
    let cap = q * u64::from(a) + (den - q) * u64::from(b);
    let target = cap / den;
    for col in 0..cols {
        let low = p * u64::from(entry(i, col)) + (SCALE - p) * u64::from(entry(k, col));
        if low < target * SCALE {
            return None;
        }
    }
    for row in 0..rows {
        if row != i && row != k {
            let high = q * u64::from(entry(row, j)) + (den - q) * u64::from(entry(row, l));
            if high > cap {
                return None;
            }
        }
    }
    Some(target as Score)
}

impl Search<'_> {
    #[inline]
    fn score(&mut self, ply: usize, mut x: Position) -> Score {
        *self.calls += 1;
        if *self.ended || (*self.calls % 256 == 0 && Instant::now() >= self.deadline) {
            *self.ended = true;
            return 0;
        }
        let r = &self.book.rounds[ply][self.pair];
        if r.ceiling[usize::from(x.streak[1])] == 0 {
            return 0;
        }
        let cell = r.grid.cell(x.hp, r.max[1]);
        if !r.hands[0].guard {
            x.streak[0] = 0;
        }
        if !r.hands[1].guard {
            x.streak[1] = 0;
        }
        let page = x.page(ply, self.pair);
        let cached = self.cache.get(page, cell);
        if cached != UNKNOWN {
            *self.hits += 1;
            return cached;
        }
        *self.evals += 1;
        let v = self.solve(ply, r, x, Prices::new(page, cell));
        if *self.ended {
            return 0;
        }
        self.cache.put(r, page, cell, v);
        v
    }

    #[inline]
    fn next(&mut self, ply: usize, r: &Round, mut x: Position) -> Score {
        if (r.last_attack && x.streak[1] == 0) || ply + 1 == self.book.rounds.len() || *self.ended {
            return 0;
        }
        for k in 0..2 {
            x.hp[k] = x.hp[k].saturating_add(r.heal[k]).min(r.max[k]);
        }
        self.score(ply + 1, x)
    }

    // The last attack still to resolve. Its total weight is UNIT, including
    // misses. A double KO from damage to the attacker belongs to the attacker.
    #[inline]
    fn last(&mut self, ply: usize, r: &Round, x: Position, i: usize, shot: &Shot) -> u64 {
        let (ko, hits) = shot.split(x.hp[i ^ 1]);
        let mut total = if i == 0 { ko * u64::from(WIN) } else { 0 };
        if r.last_attack && (i == 0 || shot.max_cost < x.hp[i]) {
            // Nonlethal hits can only score via an opposing self-KO.
            return total;
        }
        for &h in hits {
            let y = x.hit(i, h, r.max[i]);
            let score = if y.hp[i] == 0 {
                if i == 0 {
                    0
                } else {
                    WIN
                }
            } else {
                self.next(ply, r, y)
            };
            total += u64::from(h.mass) * u64::from(score);
        }
        total
    }

    #[inline]
    fn unopposed(&mut self, ply: usize, r: &Round, x: Position, i: usize, c: Choice) -> Score {
        // A failed Protect is still a status action. A conditional attack
        // also fails after its target has already acted, even on an empty slot.
        if !c.conditional {
            let book = self.book;
            if let Some(shot) = book.shot(c, x.stage[i]) {
                return (self.last(ply, r, x, i, shot) / UNIT) as Score;
            }
        }
        self.next(ply, r, x)
    }

    #[inline]
    fn blocked(
        &mut self,
        ply: usize,
        r: &Round,
        mut x: Position,
        i: usize,
        boost: u8,
        prices: &mut Prices,
    ) -> Score {
        // Every blocked attack leaves the same successor, independent of
        // command, target or rank. A boost still changes the next stage.
        if boost == 0 && prices.blocked[i] != UNKNOWN {
            return prices.blocked[i];
        }
        x.streak = if i == 0 {
            [(x.streak[0] + 1).min(6), 0]
        } else {
            [0, (x.streak[1] + 1).min(6)]
        };
        let v = self.next(ply, r, x);
        if boost == 0 {
            prices.blocked[i] = v;
        }
        v
    }

    fn ordered(
        &mut self,
        ply: usize,
        r: &Round,
        x: Position,
        i: usize,
        cmds: [Choice; 2],
    ) -> Score {
        let j = i ^ 1;
        let a = cmds[i];
        let b = cmds[j];
        let book = self.book;
        let first = book
            .shot(a, x.stage[i])
            .filter(|_| !a.conditional || b.attack());
        let Some(first) = first else {
            return self.unopposed(ply, r, x, j, b);
        };
        let second = book.shot(b, x.stage[j]).filter(|_| !b.conditional);
        let Some(second) = second else {
            return (self.last(ply, r, x, i, first) / UNIT) as Score;
        };

        let (ko, hits) = first.split(x.hp[j]);
        // The first attack must KO to win if every nonlethal roll is
        // followed by certain defeat. A nonlethal self-KO also loses.
        if hits.is_empty() || second.min >= x.hp[i].saturating_add(first.max_heal).min(r.max[i]) {
            let won = if i == 0 { ko } else { UNIT - ko };
            return (won * u64::from(WIN) / UNIT) as Score;
        }
        if r.last_attack {
            // At the horizon a surviving pair earns zero. If we go first,
            // only an opposing self-KO could add to our initial KO mass.
            if i == 0 && second.max_cost == 0 {
                return (ko * u64::from(WIN) / UNIT) as Score;
            }
            // If the opponent goes first without changing its own HP, our
            // independent KO probability applies to every surviving roll.
            if i == 1 && first.max_cost == 0 && first.max_heal == 0 {
                let (reply, _) = second.split(x.hp[i]);
                return ((UNIT - ko) * reply * u64::from(WIN) / (UNIT * UNIT)) as Score;
            }
        }
        let mut total = if i == 0 {
            ko * UNIT * u64::from(WIN)
        } else {
            0
        };
        for &h in hits {
            let y = x.hit(i, h, r.max[i]);
            let mass = if y.hp[i] == 0 {
                if i == 0 {
                    0
                } else {
                    UNIT * u64::from(WIN)
                }
            } else {
                self.last(ply, r, y, j, second)
            };
            total += u64::from(h.mass) * mass;
        }
        (total / (UNIT * UNIT)) as Score
    }

    // In a tie between ordinary hits with no self HP effect, both orders
    // have the same surviving pairs and masses. Only mutual lethal rolls
    // change winner. Keep the original floor per order before averaging.
    fn race(&mut self, ply: usize, r: &Round, x: Position, a: &Shot, b: &Shot) -> Score {
        let (ours, hits) = a.split(x.hp[1]);
        let (theirs, replies) = b.split(x.hp[0]);
        let mut survivors = 0;
        if !r.last_attack && !replies.is_empty() {
            for hit in hits {
                let mut y = x;
                y.hp[1] -= hit.damage;
                let mut subtotal = 0;
                for reply in replies {
                    y.hp[0] = x.hp[0] - reply.damage;
                    subtotal += u64::from(reply.mass) * u64::from(self.next(ply, r, y));
                }
                survivors += u64::from(hit.mass) * subtotal;
            }
        }
        let won = ours * u64::from(WIN);
        let first = (survivors + won * UNIT) / (UNIT * UNIT);
        let second = (survivors + won * (UNIT - theirs)) / (UNIT * UNIT);
        ((first + second) / 2) as Score
    }

    #[inline]
    fn open(&mut self, ply: usize, r: &Round, mut x: Position, a: Choice, b: Choice) -> Score {
        x.streak = [0; 2];
        // A failed guard is a status action. A conditional attack cannot
        // trigger, even when both commands are guards and the last fails.
        if a.guard {
            return self.unopposed(ply, r, x, 1, b);
        }
        if b.guard {
            return self.unopposed(ply, r, x, 0, a);
        }
        if a.rank != b.rank {
            return self.ordered(ply, r, x, usize::from(b.rank > a.rank), [a, b]);
        }
        if !a.conditional && !b.conditional {
            let book = self.book;
            let Some(left) = book.shot(a, x.stage[0]) else {
                return self.unopposed(ply, r, x, 1, b);
            };
            let Some(right) = book.shot(b, x.stage[1]) else {
                return (self.last(ply, r, x, 0, left) / UNIT) as Score;
            };
            if left.max_heal | left.max_cost | right.max_heal | right.max_cost == 0 {
                return self.race(ply, r, x, left, right);
            }
        }
        let v = self.ordered(ply, r, x, 0, [a, b]);
        let w = self.ordered(ply, r, x, 1, [a, b]);
        ((u64::from(v) + u64::from(w)) / 2) as Score
    }

    #[inline]
    fn cell(
        &mut self,
        ply: usize,
        r: &Round,
        mut x: Position,
        cmds: [Choice; 2],
        k: usize,
        prices: &mut Prices,
    ) -> Score {
        *self.moves += 1;
        let [a, b] = cmds;
        x.stage[0] = (x.stage[0] + a.boost).min(12);
        x.stage[1] = (x.stage[1] + b.boost).min(12);
        let guard = a.guard || b.guard;
        let tie = a.guard && b.guard && a.rank == b.rank;
        let i = usize::from(b.rank > a.rank);
        let mut success = 0;
        if guard {
            success = self.blocked(ply, r, x, i, cmds[i ^ 1].boost, prices);
            if x.streak[i] == 0 {
                if !tie {
                    return success;
                }
                if x.streak[1] == 0 {
                    let other = self.blocked(ply, r, x, 1, 0, prices);
                    return ((u64::from(success) + u64::from(other)) / 2) as Score;
                }
            }
        }
        let open = if r.last_attack || !(r.hands[0].guard || r.hands[1].guard) {
            self.open(ply, r, x, a, b)
        } else {
            let entry = &self.cache.shared[prices.slot];
            if entry.key == prices.key && entry.valid & (1 << k) != 0 {
                entry.cells[k]
            } else {
                let v = self.open(ply, r, x, a, b);
                if *self.ended {
                    return 0;
                }
                let entry = &mut self.cache.shared[prices.slot];
                if entry.key != prices.key {
                    entry.key = prices.key;
                    entry.valid = 0;
                }
                entry.cells[k] = v;
                entry.valid |= 1 << k;
                v
            }
        };
        if !guard {
            return open;
        }
        let combine = |side: usize, blocked: Score| {
            let n = DEN[usize::from(x.streak[side])];
            ((u64::from(blocked) + (n - 1) * u64::from(open)) / n) as Score
        };
        let v = combine(i, success);
        if !tie {
            return v;
        }
        let w = combine(1, self.blocked(ply, r, x, 1, 0, prices));
        ((u64::from(v) + u64::from(w)) / 2) as Score
    }

    // A single command wins against every non-Protect and every failed
    // Protect. Check both orders in a tie, and allow a faster drain to heal
    // up to its full possible amount before the proposed KO.
    fn forced(&self, r: &Round, x: Position, i: usize) -> Option<usize> {
        let j = i ^ 1;
        'candidate: for (k, &a) in r.hands[i].moves.iter().enumerate() {
            let Some(s) = self.book.shot(a, x.stage[i]) else {
                continue;
            };
            if s.min < x.hp[j] {
                continue;
            }
            for &b in &r.hands[j].moves {
                if a.conditional && (!b.attack() || b.rank >= a.rank) {
                    continue 'candidate;
                }
                if b.rank < a.rank {
                    continue;
                }
                if let Some(t) = self.book.shot(b, x.stage[j]) {
                    if t.max >= x.hp[i] || s.min < x.hp[j].saturating_add(t.max_heal).min(r.max[j])
                    {
                        continue 'candidate;
                    }
                }
            }
            return Some(k);
        }
        None
    }

    // Ordering only. The matrix is still checked against every column.
    fn first_reply(&self, r: &Round, x: Position) -> usize {
        let mut best = 0;
        let mut high = (0, 0, i32::MIN);
        for (k, &a) in r.hands[1].moves.iter().enumerate() {
            let Some(s) = self.book.shot(a, x.stage[1]) else {
                continue;
            };
            let (ko, _) = s.split(x.hp[0]);
            let key = (ko, s.max.min(x.hp[0]), a.rank);
            if key > high {
                best = k;
                high = key
            }
        }
        best
    }

    #[inline(never)]
    fn solve(&mut self, ply: usize, r: &Round, x: Position, mut prices: Prices) -> Score {
        let rows = &r.hands[0].moves;
        let cols = &r.hands[1].moves;
        let n = cols.len();
        if rows.is_empty() || n == 0 || rows.len() > LIMIT || n > LIMIT {
            return 0;
        }
        let ceiling = r.ceiling[usize::from(x.streak[1])];
        if self.forced(r, x, 0).is_some() {
            if !r.hands[1].guard {
                *self.pure += 1;
                return WIN;
            }
            let protected = self.blocked(ply, r, x, 1, 0, &mut prices);
            let den = DEN[usize::from(x.streak[1])];
            let guaranteed = ((u64::from(protected) + (den - 1) * u64::from(WIN)) / den) as Score;
            // If every row attacks, the blocking branch is identical
            // and no row can improve on WIN when Protect fails.
            if guaranteed >= ceiling || rows.iter().all(|a| a.attack()) {
                *self.pure += 1;
                return guaranteed;
            }
        }
        let mut j = if let Some(k) = self.forced(r, x, 1) {
            if !r.hands[0].guard {
                return 0;
            }
            // Against this column only a successful Protect can earn
            // anything. If even that branch earns zero, stop at zero.
            if self.blocked(ply, r, x, 0, 0, &mut prices) == 0 {
                return 0;
            }
            k
        } else {
            self.first_reply(r, x)
        };

        // Search for a pure saddle in the *lower* matrix. A zero column
        // cannot be repaired by mixing. A positive pure result always
        // requires a complete row, irrespective of how the column was found.
        let mut m = [UNKNOWN; LIMIT * LIMIT];
        let mut reply = [LIMIT; LIMIT];
        let mut last = (0, 0);
        while reply[j] == LIMIT {
            let mut best = 0;
            let mut high = 0;
            for (i, &a) in rows.iter().enumerate() {
                let v = &mut m[i * n + j];
                if *v == UNKNOWN {
                    *v = self.cell(ply, r, x, [a, cols[j]], i * n + j, &mut prices)
                }
                if *self.ended {
                    return 0;
                }
                if *v > high {
                    high = *v;
                    best = i
                }
                if high >= ceiling {
                    break;
                }
            }
            if high == 0 {
                return 0;
            }
            reply[j] = best;
            last = (best, j);
            let mut low = high;
            for (k, &b) in cols.iter().enumerate() {
                let v = &mut m[best * n + k];
                if *v == UNKNOWN {
                    *v = self.cell(ply, r, x, [rows[best], b], best * n + k, &mut prices)
                }
                if *self.ended {
                    return 0;
                }
                if *v < low {
                    low = *v;
                    j = k
                }
                if low == 0 {
                    break;
                }
            }
            if high == low || low >= ceiling {
                *self.pure += 1;
                return low;
            }
        }
        if let Some(v) = crossing(rows.len(), n, (reply[j], j), last, |i, col| {
            let k = i * n + col;
            if m[k] == UNKNOWN && !*self.ended {
                m[k] = self.cell(ply, r, x, [rows[i], cols[col]], k, &mut prices);
            }
            if *self.ended {
                0
            } else {
                m[k]
            }
        }) {
            return v;
        }
        for (i, &a) in rows.iter().enumerate() {
            for (j, &b) in cols.iter().enumerate() {
                let k = i * n + j;
                if m[k] == UNKNOWN {
                    m[k] = self.cell(ply, r, x, [a, b], k, &mut prices);
                }
                if *self.ended {
                    return 0;
                }
            }
        }
        self.cache.mixed(&m[..rows.len() * n], n, self.lp)
    }
}

#[cfg(test)]
mod compression_tests {
    use super::*;
    use crate::{
        context::{move_flag, GameType, MoveSpec, MoveTargetType, TerrainId},
        solver::protect::tests_support::{make_ctx, make_state, poke, protect, tackle},
    };
    use std::time::Duration;

    #[test]
    fn support_checks_external_responses_and_exact_integer_weights() {
        let prove = |m: [[Score; 3]; 3]| crossing(3, 3, (0, 0), (1, 1), |i, j| m[i][j]);
        let mut m = [[WIN, 0, WIN], [0, WIN, WIN], [0, 0, WIN]];
        assert_eq!(prove(m), Some(WIN / 2));
        m[2] = [WIN; 3];
        assert_eq!(prove(m), None);
        m[2] = [0; 3];
        m[0][2] = 0;
        m[1][2] = 0;
        assert_eq!(prove(m), None);
        // The crossing of 6p and 3(1-p) is exactly 2, but no dyadic p
        // attains 2. The fast certificate must defer to full pricing.
        assert_eq!(prove([[6, 0, WIN], [0, 3, WIN], [0; 3]]), None);
    }

    #[test]
    fn hp_classes_match_point_keys_with_tied_attacks_and_guard_histories() {
        let attack = || MoveSpec {
            flags: move_flag::PROTECTABLE,
            accuracy: 90,
            ..tackle()
        };
        let guard = || MoveSpec {
            priority: 4,
            target: MoveTargetType::SelfTarget,
            ..protect()
        };
        let team = |other| vec![poke(vec![attack(), guard()]), poke(vec![other, guard()])];
        let ctx = make_ctx(
            GameType::Doubles,
            team(MoveSpec {
                recoil_num: 1,
                recoil_den: 3,
                ..attack()
            }),
            team(MoveSpec {
                drain_num: 1,
                drain_den: 2,
                ..attack()
            }),
        );
        let mut state = make_state(&ctx);
        state.field.terrain = TerrainId::Grassy;
        state.field.terrain_turns = 3;
        let game = Game::compile(&ctx, &state, 4);
        let pp = game.moves.map(|m| m.initial_pp);
        for side in 0..2 {
            for group in [0, 4, u16::MAX] {
                let mut packed = Duel::new(&game, side, &pp, group, 4);
                let mut raw = Duel::new(&game, side, &pp, group, 4).with_point_keys();
                let mut lp = MatrixScratch::new();
                let deadline = Instant::now() + Duration::from_secs(30);
                let mut ended = false;
                for (a, b) in [(0, 2), (0, 3), (1, 2), (1, 3)] {
                    for (hp, foe) in [(1, 2), (2, 1), (19, 20), (20, 21), (55, 61), (89, 104)] {
                        for (s, t) in [(0, 0), (0, 1), (1, 0), (2, 6), (6, 2)] {
                            let mut x = Board::default();
                            x.hp[a] = Band::point(hp);
                            x.hp[b] = Band::point(foe);
                            x.guard[a] = s;
                            x.guard[b] = t;
                            let value = packed.score(x, 1, &mut lp, deadline, &mut ended);
                            let reference = raw.score(x, 1, &mut lp, deadline, &mut ended);
                            assert!(!ended);
                            assert_eq!(value, reference, "side {side}, group {group}, {x:?}");
                        }
                    }
                }
            }
        }
    }
}
