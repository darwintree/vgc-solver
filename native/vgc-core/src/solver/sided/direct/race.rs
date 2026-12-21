//! A repeated attack guarantee against a single remaining opponent.
//!
//! Pre-draw three independent tapes per ally: its outgoing rolls, incoming
//! rolls indexed by the number of times *that ally* is attacked, and (shared
//! across the team) Protect attempts. For each possible allocation of the
//! opponent's attacks, bound how many of our attacks must land. A union
//! bound over allocations lets the opponent retarget adaptively, even after
//! observing rolls. Only our legal fixed attack pairs are restricted.
use super::model::{Band, Board, Cmd, Damage, Game, PASS};

const N: usize = 5;
const WIDTH: usize = N + 1;
const WIN: u32 = 1 << 30;
const HORIZON: usize = 16;
type Rolls = [u16; 32];

pub(super) fn rolls(d: &Damage) -> Rolls {
    std::array::from_fn(|i| if i < 16 { d.normal[i] } else { d.crit[i - 16] })
}

// All arrays are lower probabilities in units of 2^-30. Directly convolve
// CDFs (or tails) rather than taking differences of rounded probabilities.
pub(super) fn convolve(prev: &[u32], damage: Rolls, outgoing: bool) -> Vec<u32> {
    let mut v = vec![0; prev.len()];
    for (h, p) in v.iter_mut().enumerate() {
        let mut sum = 0u64;
        for (i, &d) in damage.iter().enumerate() {
            let x = if outgoing {
                prev[h.saturating_sub(usize::from(d))]
            } else {
                h.checked_sub(usize::from(d)).map_or(0, |i| prev[i])
            };
            sum += if i < 16 { 23 } else { 1 } * u64::from(x);
        }
        *p = (sum / 384) as u32;
    }
    v
}

// Worst initial run of successful Protects before each open turn. A real
// opponent can end a run early by attacking, then resets its streak as on a
// failed Protect. No healing, timers or changes in rank are admitted here.
struct Clock {
    tail: Vec<[[u32; WIDTH]; 7]>,
}

impl Clock {
    fn new() -> Self {
        let base = std::array::from_fn(|k| if k == 0 { WIN } else { 0 });
        let mut tail = vec![[base; 7]; HORIZON + 1];
        for h in 1..=HORIZON {
            for (s, d) in [1u64, 3, 9, 27, 81, 243, 729].into_iter().enumerate() {
                for k in 1..=N {
                    let block = tail[h - 1][(s + 1).min(6)][k];
                    let open = tail[h - 1][0][k - 1];
                    tail[h][s][k] = ((u64::from(block) + (d - 1) * u64::from(open)) / d) as u32;
                }
            }
        }
        Self { tail }
    }
}

// Before our j-th shot at most j-1 ordinary replies and one faster reply
// can land. Treat speed ties as losses. Ignore opposing misses and recoil.
// Charge us the maximum recoil on every earlier shot. Our lower outgoing
// rolls include the weaker of both ally-alive and ally-down damage tables.
struct Attack {
    #[cfg(test)]
    index: usize,
    damage: Rolls,
    cost: usize,
    before: Vec<Vec<u32>>,
    fast: Vec<Vec<u32>>,
    pp: usize,
}

impl Attack {
    fn new(g: &Game, mut b: Board, a: Cmd, foe: usize) -> Self {
        let user = a.user();
        let m = g.moves[a.index()];
        let t = &g.turns[0];
        let paired = rolls(g.damage(t, &b, a));
        b.hp[user ^ 1] = Band::default();
        let alone = rolls(g.damage(t, &b, a));
        let damage = std::array::from_fn(|i| paired[i].min(alone[i]));
        let mut cost = usize::from(g.orb[user]);
        if m.recoil {
            let hi = paired.iter().chain(&alone).copied().max().unwrap();
            let den = usize::from(m.den);
            cost += ((usize::from(hi) * usize::from(m.num) + den / 2) / den).max(1);
        }
        let mut hard = [0; 32];
        let mut early = [0; 32];
        for k in 4 * foe..4 * foe + 4 {
            let reply = g.moves[k];
            if !reply.attack() || reply.fake || reply.initial_pp == 0 {
                continue;
            }
            let d = rolls(g.damage(t, &b, Cmd((k * 4 + user) as u8)));
            for i in 0..32 {
                hard[i] = hard[i].max(d[i]);
                if t.rank[k] >= t.rank[a.index()] {
                    early[i] = early[i].max(d[i]);
                }
            }
        }
        let mut before = vec![vec![WIN; usize::from(g.max[user]) + 1]];
        let mut fast = Vec::new();
        for j in 0..N {
            fast.push(convolve(&before[j], early, false));
            before.push(convolve(&before[j], hard, false));
        }
        Self {
            #[cfg(test)]
            index: a.index(),
            damage,
            cost,
            before,
            fast,
            pp: usize::from(m.initial_pp),
        }
    }

    fn survival(&self, hp: u16, hits: usize, j: usize) -> u32 {
        let Some(budget) = usize::from(hp).checked_sub(1 + (j - 1) * self.cost) else {
            return 0;
        };
        let bit = 1 << (j - 1);
        let previous = (hits & (bit - 1)).count_ones() as usize;
        if hits & bit != 0 {
            self.fast[previous][budget]
        } else {
            self.before[previous][budget]
        }
    }
}

struct Plan {
    shots: [Option<Attack>; 2],
    // kill[x][y][h] guarantees that x and y attacks together deal >= h.
    kill: Vec<Vec<Vec<u32>>>,
    pp: usize,
}

impl Plan {
    fn new(shots: [Option<Attack>; 2], max_hp: u16) -> Self {
        let pp = shots.iter().flatten().map(|s| s.pp).min().unwrap();
        let mut base = vec![0; usize::from(max_hp) + 1];
        base[0] = WIN;
        let mut kill = vec![vec![base]];
        for i in 0..=if shots[0].is_some() { N } else { 0 } {
            if i > 0 {
                let next = convolve(&kill[i - 1][0], shots[0].as_ref().unwrap().damage, true);
                kill.push(vec![next]);
            }
            if let Some(shot) = &shots[1] {
                for j in 0..N {
                    let next = convolve(&kill[i][j], shot.damage, true);
                    kill[i].push(next);
                }
            }
        }
        Self { shots, kill, pp }
    }

    // Convert a stochastic lower tail to an exact probability distribution
    // on a dominated shot count. All quantities in this step are integers.
    fn counts(&self, i: usize, hp: u16, incoming: usize, rounds: usize) -> [u32; WIDTH] {
        let mut mass = [0; WIDTH];
        mass[0] = WIN;
        if let Some(shot) = &self.shots[i] {
            for j in 1..=rounds {
                let at_least = shot.survival(hp, incoming, j).min(mass[j - 1]);
                mass[j - 1] -= at_least;
                mass[j] = at_least;
                if at_least == 0 {
                    break;
                }
            }
        }
        mass
    }

    fn guarantee(&self, hp: [u16; 2], foe: usize, k: usize) -> u32 {
        let mut low = WIN;
        // Each set bit means slot 0 takes the reply that turn. Grant
        // an attack even on a miss, failed Protect or empty ally aim.
        let all = (1 << k) - 1;
        let first = if self.shots[1].is_none() { all } else { 0 };
        let last = if self.shots[0].is_none() { 0 } else { all };
        for x in first..=last {
            let a = self.counts(0, hp[0], x, k);
            let b = self.counts(1, hp[1], all ^ x, k);
            let mut p = 0u64;
            for (i, &u) in a.iter().enumerate().take(k + 1) {
                if u == 0 {
                    continue;
                }
                let mut q = 0u64;
                for (j, &v) in b.iter().enumerate().take(k + 1) {
                    if v != 0 {
                        q += u64::from(v) * u64::from(self.kill[i][j][foe]);
                    }
                }
                p += (q >> 30) * u64::from(u);
            }
            low = low.saturating_sub(WIN - (p >> 30) as u32);
            if low == 0 {
                break;
            }
        }
        low
    }
}

#[derive(Default)]
struct Book {
    plans: Vec<Plan>,
    guard_pp: usize,
    foe: usize,
}

pub(super) struct Race {
    side: usize,
    books: [Book; 16],
    clock: Clock,
    depth: usize,
    stages: [i8; 4],
    max: [u16; 4],
}

impl Race {
    pub(super) fn new(g: &Game, side: usize) -> Self {
        let mut race = Self {
            side,
            books: std::array::from_fn(|_| Book::default()),
            clock: Clock::new(),
            depth: g.turns.len().min(HORIZON),
            stages: g.root.attack,
            max: g.max,
        };
        if g.turns.is_empty()
            || g.max.iter().any(|&x| x > 512)
            || g.moves
                .iter()
                .any(|m| m.boost != 0 || (!m.recoil && m.num != 0))
            || g.turns.iter().any(|t| {
                t.heal != [0; 4] || t.rank != g.turns[0].rank || t.grassy != g.turns[0].grassy
            })
        {
            return race;
        }
        let friendly = 3 << (2 * side);
        for (mask, book) in race.books.iter_mut().enumerate() {
            let enemies = mask & !friendly;
            if mask & friendly == 0 || !enemies.is_power_of_two() {
                continue;
            }
            let foe = enemies.trailing_zeros() as usize;
            book.foe = foe;
            book.guard_pp = g.moves[4 * foe..4 * foe + 4]
                .iter()
                .filter(|m| m.guard)
                .map(|m| usize::from(m.initial_pp))
                .sum();
            let mut b = g.root;
            for i in 0..4 {
                if mask & (1 << i) == 0 {
                    b.hp[i] = Band::default();
                }
            }
            for pair in &g.reduced[mask][side] {
                if !pair.iter().all(|&a| {
                    let m = g.moves[a.index()];
                    a == PASS
                        || (a.target() == foe
                            && m.accuracy == 100
                            && !m.conditional
                            && !m.fake
                            && m.initial_pp > 0
                            && g.damage(&g.turns[0], &b, a).normal[0] != 0)
                }) || pair == &[PASS; 2]
                {
                    continue;
                }
                let shots = pair.map(|a| (a != PASS).then(|| Attack::new(g, b, a, foe)));
                book.plans.push(Plan::new(shots, g.max[foe]));
            }
        }
        race
    }

    pub(super) fn score(&self, b: Board, ply: usize) -> f64 {
        let book = &self.books[b.mask() as usize];
        self.price(b, book, book.guard_pp, |plan| {
            self.depth.min(plan.pp).saturating_sub(ply)
        })
    }

    // A replayed checkpoint can supply the exact remaining PP for each
    // active slot. Use the same static damage tables as its admitted root.
    // Both the lookahead and access to Protect now start at that checkpoint.
    // The reserve test keeps even the opponent out of Struggle throughout.
    #[cfg(test)]
    pub(super) fn checkpoint(&self, g: &Game, b: Board, pp: &[u8; 16]) -> f64 {
        let book = &self.books[b.mask() as usize];
        let mut horizon = self.depth;
        for i in 0..4 {
            if b.hp[i].hi == 0 {
                continue;
            }
            let mut reserve = 0;
            for k in 4 * i..4 * i + 4 {
                let m = g.moves[k];
                if pp[k] > m.initial_pp {
                    return 0.;
                }
                if m.attack() && !m.fake && !m.conditional {
                    reserve += usize::from(pp[k]);
                }
            }
            horizon = horizon.min(reserve);
        }
        let guard = (4 * book.foe..4 * book.foe + 4)
            .filter(|&k| g.moves[k].guard)
            .map(|k| usize::from(pp[k]))
            .sum();
        self.price(b, book, guard, |plan| {
            plan.shots
                .iter()
                .flatten()
                .fold(horizon, |h, shot| h.min(usize::from(pp[shot.index])))
        })
    }

    fn price(
        &self,
        b: Board,
        book: &Book,
        guard_pp: usize,
        horizon: impl Fn(&Plan) -> usize,
    ) -> f64 {
        if book.plans.is_empty()
            || (0..4).any(|i| {
                let h = b.hp[i];
                h.lo > h.hi
                    || h.hi > self.max[i]
                    || (h.hi > 0 && (h.lo == 0 || b.guard[i] > 6 || b.attack[i] != self.stages[i]))
            })
        {
            return 0.;
        }
        let hp = [b.hp[2 * self.side].lo, b.hp[2 * self.side + 1].lo];
        let foe = usize::from(b.hp[book.foe].hi);
        let streak = usize::from(b.guard[book.foe]);
        let mut best = 0u64;
        for plan in &book.plans {
            let h = horizon(plan);
            let mut v = 0u64;
            // A guarantee by the k-th open turn also holds for all later
            // turns. The union bound over target sequences can get looser
            // with k, so integrate increments of the running maximum.
            // Each increment is nonnegative and multiplies just one lower
            // tail. No subtraction of rounded Protect tails is needed.
            let mut by_now = 0;
            for k in 1..=N.min(h) {
                let p = if h >= guard_pp + k {
                    WIN
                } else {
                    self.clock.tail[h][streak][k]
                };
                if p == 0 {
                    break;
                }
                let i = if plan.shots[0].is_some() { k } else { 0 };
                let j = if plan.shots[1].is_some() { k } else { 0 };
                if plan.kill[i][j][foe] <= by_now {
                    continue;
                }
                let win = plan.guarantee(hp, foe, k);
                if win > by_now {
                    v += u64::from(p) * u64::from(win - by_now);
                    by_now = win;
                    if by_now == WIN {
                        break;
                    }
                }
            }
            best = best.max(v);
            if best == 1 << 60 {
                break;
            }
        }
        (best >> 30) as f64 / f64::from(WIN)
    }
}

#[cfg(test)]
#[path = "race_tests.rs"]
mod tests;
