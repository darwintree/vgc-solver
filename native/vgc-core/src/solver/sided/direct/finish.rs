//! One turn against the last opponent, continuing only on successful Protect.
//! Compile legal attacking rows and worst single-target replies once per
//! distinct terrain / action order. All other continuations score zero.
use super::model::{Band, Board, Cmd, Game, Turn, PASS};
use rustc_hash::FxHasher;
use std::cell::Cell;
use std::hash::{Hash, Hasher};

// Accuracy, 23:1 critical split and 16 rolls. A tie against the reply costs
// a factor of two even in a three-way tie (pairwise order is uniform).
const UNIT: u64 = 100 * 24 * 16;
const ORDER: u64 = 2 * UNIT;
const FULL: u64 = UNIT * UNIT * ORDER;
const STAGES: usize = 13;

#[derive(Clone, Copy)]
struct Roll {
    damage: u16,
    mass: u16,
    tail: u16,
}

// Couple Last Respects with and without its partner at execution time.
// Even if the partner faints on recoil, each critical / roll quantile
// deals at least this much. A zero normal minimum denotes immunity.
fn rolls(g: &Game, t: &Turn, mut b: Board, a: Cmd) -> Vec<Roll> {
    let m = g.moves[a.index()];
    let d = g.damage(t, &b, a);
    b.hp[a.user() ^ 1] = Band::default();
    let alone = if m.respects { g.damage(t, &b, a) } else { d };
    if d.normal[0] == 0 || alone.normal[0] == 0 {
        return Vec::new();
    }
    let mut bins = Vec::<Roll>::with_capacity(32);
    for (xs, ys, copies) in [(&d.normal, &alone.normal, 23), (&d.crit, &alone.crit, 1)] {
        let mass = copies * u16::from(m.accuracy);
        for (&x, &y) in xs.iter().zip(ys) {
            let damage = x.min(y);
            if let Some(last) = bins.last_mut().filter(|r| r.damage == damage) {
                last.mass += mass;
            } else {
                bins.push(Roll {
                    damage,
                    mass,
                    tail: 0,
                });
            }
        }
    }
    bins.sort_unstable_by_key(|r| r.damage);
    let mut tail = 0;
    for r in bins.iter_mut().rev() {
        tail += r.mass;
        r.tail = tail;
    }
    bins
}

struct Drain {
    target: usize,
    can_gain_hp: bool,
    damage: u16,
    num: u8,
    den: u8,
}

#[derive(Default)]
struct Counter {
    // Increasing damage thresholds, strictly decreasing worst KO masses.
    risk: Vec<(u16, u32)>,
    drain: Vec<Drain>,
}

impl Counter {
    fn include(&mut self, g: &Game, r: Cmd, hits: &[Roll], i: usize, tied: bool) {
        let m = g.moves[r.index()];
        if r.target() == i {
            let weight = if tied { 1 } else { 2 };
            self.risk
                .extend(hits.iter().map(|h| (h.damage, weight * u32::from(h.tail))));
        }
        if !m.recoil && m.num != 0 {
            if let Some(hit) = hits.last() {
                // Before i's shot, i cannot yet have drained. Its partner
                // may already have hit and healed (also under a speed tie).
                let target = r.target();
                let can_gain_hp = target != i
                    && g.moves[4 * target..4 * target + 4]
                        .iter()
                        .any(|m| !m.recoil && m.num != 0);
                self.drain.push(Drain {
                    target,
                    can_gain_hp,
                    damage: hit.damage.min(g.max[target]),
                    num: m.num,
                    den: m.den,
                });
            }
        }
    }

    fn compress(&mut self) {
        self.risk.sort_unstable_by(|a, b| b.cmp(a));
        let mut worst = 0;
        self.risk.retain(|&(_, risk)| {
            if risk <= worst {
                return false;
            }
            worst = risk;
            true
        });
        self.risk.reverse();
    }

    #[inline]
    fn lookup(&self, b: &Board, i: usize) -> (u64, u16) {
        let idx = self
            .risk
            .partition_point(|&(damage, _)| damage < b.hp[i].lo);
        let risk = self.risk.get(idx).map_or(0, |&(_, risk)| u64::from(risk));
        let mut heal = 0;
        for d in &self.drain {
            let dealt = if d.can_gain_hp {
                d.damage
            } else {
                d.damage.min(b.hp[d.target].hi)
            };
            let den = u32::from(d.den);
            let amount = (u32::from(dealt) * u32::from(d.num) + den / 2) / den;
            heal = heal.max(amount.max(1) as u16);
        }
        (ORDER - risk, heal)
    }
}

struct Attack {
    cmd: Cmd,
    rank: i32,
    damage: [Vec<Roll>; STAGES],
    replies: [Counter; STAGES],
}

impl Attack {
    // Compare the *compiled lower distributions*, including misses. At each
    // damage in the weaker distribution, the stronger one must have at least
    // as much mass at or above it. This couples shared hit quantiles in order.
    fn covers(&self, g: &Game, other: &Self) -> bool {
        let m = g.moves[self.cmd.index()];
        let n = g.moves[other.cmd.index()];
        if self.cmd.user() != other.cmd.user()
            || self.rank < other.rank
            || m.conditional != n.conditional
            || (m.recoil && !n.recoil)
        {
            return false;
        }
        self.damage.iter().zip(&other.damage).all(|(a, b)| {
            let mut j = 0;
            b.iter().all(|x| {
                while j < a.len() && a[j].damage < x.damage {
                    j += 1;
                }
                j < a.len() && a[j].tail >= x.tail
            })
        })
    }
}

// For this fixed command, ready bounds the chance of getting to attack,
// conditional on any pair of our potential damage rolls. ko includes the
// chance to hit, but requires enough damage even after an earlier drain.
#[derive(Clone, Copy, Default)]
struct Shot<'a> {
    hits: &'a [Roll],
    ko: u64,
    ready: u64,
    heal: u16,
    conditional: bool,
    self_damage: bool,
}

impl Shot<'_> {
    #[inline]
    fn lethal(&self, hp: u16) -> u64 {
        let Some(min) = self.hits.first() else {
            return 0;
        };
        if min.damage >= hp {
            return u64::from(min.tail);
        }
        if self.hits.last().unwrap().damage < hp {
            return 0;
        }
        let idx = self.hits.partition_point(|h| h.damage < hp);
        u64::from(self.hits[idx].tail)
    }

    // A boost and a failed Protect are both status moves. Neither can
    // trigger Sucker Punch, damage us or heal the target before a hit.
    #[inline]
    fn unopposed(self, hp: u16) -> Self {
        if self.conditional {
            return Self::default();
        }
        let ko = if self.heal == 0 {
            self.ko
        } else {
            self.lethal(hp)
        };
        Self {
            ko,
            ready: ORDER,
            heal: 0,
            ..self
        }
    }

    // Disjoint from the two individual KO events. A drain between hits
    // can restore HP even to an opponent that began the turn at full HP.
    #[inline]
    fn combined(self, other: Self, hp: u16) -> u64 {
        let (Some(a), Some(b)) = (self.hits.first(), other.hits.first()) else {
            return 0;
        };
        let left = u64::from(a.tail) - self.ko;
        let right = u64::from(b.tail) - other.ko;
        if left == 0 || right == 0 {
            return 0;
        }
        let need = u32::from(hp) + u32::from(self.heal.max(other.heal));
        if u32::from(a.damage) + u32::from(b.damage) >= need {
            return left * right;
        }
        if u32::from(self.hits.last().unwrap().damage)
            + u32::from(other.hits.last().unwrap().damage)
            < need
        {
            return 0;
        }
        let mut j = other.hits.len();
        let mut sum = 0;
        for x in self.hits {
            if u64::from(x.tail) <= self.ko {
                break;
            }
            while j > 0 && u32::from(other.hits[j - 1].damage) + u32::from(x.damage) >= need {
                j -= 1;
            }
            if let Some(y) = other.hits.get(j) {
                sum += u64::from(x.mass) * u64::from(y.tail).saturating_sub(other.ko);
            }
        }
        sum
    }

    #[inline]
    fn win(self, other: Self, hp: u16) -> u64 {
        let (a, b) = (self, other);
        if a.hits.is_empty() {
            return b.ko * b.ready * UNIT;
        }
        if b.hits.is_empty() {
            return a.ko * a.ready * UNIT;
        }
        let only_a = a.ko * (UNIT - b.ko);
        let only_b = b.ko * (UNIT - a.ko);
        let lethal = a.ko * b.ko;
        if lethal == UNIT * UNIT && (a.ready == ORDER || b.ready == ORDER) {
            return FULL;
        }
        // One reply can stop only one ordinary attack. A conditional attack
        // can also fail on order alone. A recoil KO can redirect a reply:
        // use a union bound for both attacks in either uncertain case.
        let uncertain = (a.conditional && a.ready < ORDER) || (b.conditional && b.ready < ORDER);
        if uncertain || a.self_damage || b.self_damage {
            let either = if uncertain {
                a.ready.max(b.ready)
            } else {
                ORDER
            };
            let both = (a.ready + b.ready).saturating_sub(ORDER);
            let single = lethal * either + only_a * a.ready + only_b * b.ready;
            if both == 0 || single == FULL {
                return single;
            }
            return single + a.combined(b, hp) * both;
        }
        // Without redirection the target is fixed before the rolls. If the
        // opponent aims at A, B always acts and vice versa.
        let chip = a.combined(b, hp);
        let lost_a = (only_a + chip) * (ORDER - a.ready);
        let lost_b = (only_b + chip) * (ORDER - b.ready);
        (lethal + only_a + only_b + chip) * ORDER - lost_a.max(lost_b)
    }
}

#[derive(Default)]
struct Plan {
    attacks: Vec<Attack>,
    rows: Vec<[usize; 2]>,
    fastest: i32,
    guard: bool,
    boost: bool,
}

impl Plan {
    // A higher rank cannot increase either the KO risk or the drain cap.
    // In win(), improving a roll can promote a joint hit to an individual
    // KO, then to two lethal hits. Each promotion is nondecreasing for
    // either fixed reply target and for the union bound. Losing the recoil
    // or order penalty can only improve that bound. The conditional flag
    // stays fixed, so the same comparison holds against status moves.
    //
    // Remove a row only in favour of another legal row. Break equivalences
    // by index. The cover relation is transitive, so a survivor always exists.
    fn reduce(&mut self, g: &Game) {
        if self.rows.len() < 2 {
            return;
        }
        let mut covers = [[false; 9]; 9];
        covers[0][0] = true;
        for (i, a) in self.attacks.iter().enumerate() {
            for (j, b) in self.attacks.iter().enumerate() {
                covers[i + 1][j + 1] = i == j || a.covers(g, b);
            }
        }
        let rows = std::mem::take(&mut self.rows);
        let mut used = [false; 9];
        for (k, &[a, b]) in rows.iter().enumerate() {
            if rows.iter().enumerate().any(|(l, &[x, y])| {
                covers[x][a] && covers[y][b] && (l < k || !covers[a][x] || !covers[b][y])
            }) {
                continue;
            }
            used[a] = true;
            used[b] = true;
            self.rows.push([a, b]);
        }
        let mut remap = [0; 9];
        let mut old = 0;
        let mut new = 0;
        self.attacks.retain(|_| {
            old += 1;
            if used[old] {
                new += 1;
                remap[old] = new;
            }
            used[old]
        });
        for row in &mut self.rows {
            *row = row.map(|i| remap[i]);
        }
    }

    fn new(g: &Game, t: &Turn, foe: usize, ours: usize, ply: usize) -> Self {
        let side = (foe / 2) ^ 1;
        let mask = (ours << (2 * side)) | (1 << foe);
        let legal = &g.reduced[mask];
        let mut plan = Self {
            fastest: i32::MIN,
            ..Self::default()
        };
        if legal[side ^ 1].is_empty() {
            return plan;
        }
        let mut b = g.root;
        for i in 0..4 {
            if mask & (1 << i) == 0 {
                b.hp[i] = Band::default();
            }
        }
        // Each admitted member has a repeatable attack. Use only legal
        // joint rows aimed at the lone foe; no own Protect PP is needed.
        let mut ids = [0; 17];
        for action in &legal[side] {
            if action.iter().any(|&a| {
                a != PASS
                    && (a.target() != foe || usize::from(g.moves[a.index()].initial_pp) <= ply)
            }) {
                continue;
            }
            let mut row = [0; 2];
            for (slot, &cmd) in action.iter().enumerate() {
                if cmd == PASS {
                    continue;
                }
                if ids[cmd.index()] == 0 {
                    let damage = std::array::from_fn(|stage| {
                        let mut x = b;
                        x.attack[cmd.user()] = stage as i8 - 6;
                        rolls(g, t, x, cmd)
                    });
                    plan.attacks.push(Attack {
                        cmd,
                        rank: t.rank[cmd.index()],
                        damage,
                        replies: Default::default(),
                    });
                    ids[cmd.index()] = plan.attacks.len();
                }
                row[slot] = ids[cmd.index()];
            }
            plan.rows.push(row);
        }
        if plan.rows.is_empty() {
            return plan;
        }
        plan.reduce(g);
        for reply in &legal[side ^ 1] {
            let r = reply[foe & 1];
            let m = g.moves[r.index()];
            if !m.attack() {
                plan.guard |= m.guard;
                plan.boost |= !m.guard;
                continue;
            }
            let rank = t.rank[r.index()];
            plan.fastest = plan.fastest.max(rank);
            // An empty ally aim still consumes the action and its rank.
            // Every possible redirect also exists as a direct enemy aim.
            if r.target() / 2 != side {
                continue;
            }
            for stage in 0..STAGES {
                b.attack[foe] = stage as i8 - 6;
                let hits = rolls(g, t, b, r);
                if hits.is_empty() {
                    continue;
                }
                for a in &mut plan.attacks {
                    if rank >= a.rank && !g.moves[a.cmd.index()].conditional {
                        a.replies[stage].include(g, r, &hits, a.cmd.user(), rank == a.rank);
                    }
                }
            }
        }
        for a in &mut plan.attacks {
            for counter in &mut a.replies {
                counter.compress();
            }
        }
        plan
    }

    fn shot<'a>(&self, g: &Game, b: &Board, foe: usize, a: &'a Attack) -> Shot<'a> {
        let i = a.cmd.user();
        let m = g.moves[a.cmd.index()];
        let (ready, heal) = if a.rank > self.fastest {
            (ORDER, 0)
        } else if m.conditional {
            (if a.rank == self.fastest { ORDER / 2 } else { 0 }, 0)
        } else {
            a.replies[(b.attack[foe] + 6) as usize].lookup(b, i)
        };
        let mut shot = Shot {
            hits: &a.damage[(b.attack[i] + 6) as usize],
            ready,
            heal,
            conditional: m.conditional,
            self_damage: m.recoil || g.orb[i] >= b.hp[i].lo,
            ko: 0,
        };
        shot.ko = shot.lethal(b.hp[foe].hi.saturating_add(heal).min(g.max[foe]));
        shot
    }
}

// Only successful Protect has a child. Along that path the live slots and
// stages stay fixed and each endpoint becomes min(max_hp, hp + total_heal).
// Pull every observable threshold back through those heals, using the
// actual plan at each ply (terrain and action order can both change).
struct HpKey {
    low: Vec<u16>,
    drain_cap: u16,
}

impl HpKey {
    fn new<'a>(
        g: &Game,
        i: usize,
        stage: usize,
        future: impl Iterator<Item = (&'a Turn, &'a [Plan; 3])>,
    ) -> Self {
        // This limit bounds table space only. Higher HP is keyed verbatim.
        let limit = g.max[i].min(1024);
        let mut low = vec![limit; usize::from(limit) + 1];
        low[0] = 0;
        let mut drain_cap = 0;
        let mut healed = 0u16;
        for (turn, plans) in future {
            let mut cut = |damage: u16| {
                let through = damage.saturating_sub(healed);
                if through < limit {
                    low[usize::from(through)] = through;
                }
            };
            cut(g.orb[i]);
            // Union over the three possible friendly live masks. A drain
            // aimed at i can affect the partner's KO threshold too.
            for plan in plans {
                for a in &plan.attacks {
                    let c = &a.replies[stage];
                    if a.cmd.user() == i {
                        for &(damage, _) in &c.risk {
                            cut(damage);
                        }
                    }
                    for d in &c.drain {
                        if d.target == i && !d.can_gain_hp {
                            drain_cap = drain_cap.max(d.damage.saturating_sub(healed));
                        }
                    }
                }
            }
            if !plans.iter().any(|p| p.guard) {
                break;
            }
            healed = healed.saturating_add(turn.heal[i]);
        }
        // Equal keys give the same answer to every hp.lo <= threshold.
        for h in (1..usize::from(limit)).rev() {
            low[h] = low[h].min(low[h + 1]);
        }
        Self { low, drain_cap }
    }

    #[inline]
    fn key(&self, h: Band) -> Band {
        // hi enters only as min(hi, damage) before rounding the drain.
        // These are labels, never substitute them into the actual Board.
        Band {
            lo: self.low.get(usize::from(h.lo)).copied().unwrap_or(h.lo),
            hi: h.hi.min(self.drain_cap),
        }
    }
}

#[derive(Clone, Copy, Default, Hash, PartialEq, Eq)]
struct Key {
    ours: [Band; 2],
    hp: u16,
    stages: [i8; 3],
    streak: u8,
    plan: u8,
    ply: u8,
}

type Phase = [[Plan; 3]; 4];
type HpKeys = [[[HpKey; 2]; STAGES]; 4];

pub(super) struct Finish {
    phases: Vec<Phase>,
    by_ply: Vec<usize>,
    keys: Vec<HpKeys>,
    // Private to this solver and compiled game. Hash collisions evict
    // entries, never certify them. The default key has invalid ply zero.
    cache: Vec<Cell<(Key, f64)>>,
}

impl Finish {
    pub(super) fn new(g: &Game) -> Self {
        let mut phases = Vec::<Phase>::new();
        let mut by_ply = vec![0; g.turns.len()];
        for (ply, t) in g.turns.iter().enumerate().skip(1) {
            if ply > 1 {
                let prev = &g.turns[ply - 1];
                if prev.rank == t.rank
                    && prev.grassy == t.grassy
                    && !g
                        .moves
                        .iter()
                        .any(|m| m.attack() && m.initial_pp as usize == ply)
                {
                    by_ply[ply] = by_ply[ply - 1];
                    continue;
                }
            }
            by_ply[ply] = phases.len();
            phases.push(std::array::from_fn(|foe| {
                std::array::from_fn(|ours| Plan::new(g, t, foe, ours + 1, ply))
            }));
        }
        let keys = (1..g.turns.len())
            .map(|ply| {
                std::array::from_fn(|foe| {
                    let base = (foe & 2) ^ 2;
                    let future = g.turns[ply..]
                        .iter()
                        .zip(&by_ply[ply..])
                        .map(|(t, &p)| (t, &phases[p][foe]));
                    std::array::from_fn(|stage| {
                        std::array::from_fn(|slot| {
                            HpKey::new(g, base + slot, stage, future.clone())
                        })
                    })
                })
            })
            .collect();
        Self {
            phases,
            by_ply,
            keys,
            cache: vec![Cell::default(); 1 << 15],
        }
    }

    pub(super) fn score(&self, g: &Game, b: Board, ply: usize, side: usize) -> f64 {
        let mask = b.mask() as usize;
        let ours = (mask >> (2 * side)) & 3;
        let enemies = mask & (3 << (2 * (side ^ 1)));
        if ply == 0 || ply >= g.turns.len() || ours == 0 || !enemies.is_power_of_two() {
            return 0.;
        }
        let foe = enemies.trailing_zeros() as usize;
        self.cached(g, b, ply, foe, ours)
    }

    fn cached(&self, g: &Game, mut b: Board, ply: usize, foe: usize, ours: usize) -> f64 {
        let plan = &self.phases[self.by_ply[ply]][foe][ours - 1];
        let streak = b.guard[foe];
        if plan.rows.is_empty() || (plan.guard && streak == 0 && ply + 1 == g.turns.len()) {
            return 0.;
        }
        let base = (foe & 2) ^ 2;
        let axes = &self.keys[ply - 1][foe][(b.attack[foe] + 6) as usize];
        let key = Key {
            ours: [axes[0].key(b.hp[base]), axes[1].key(b.hp[base + 1])],
            hp: b.hp[foe].hi,
            stages: [b.attack[base], b.attack[base + 1], b.attack[foe]],
            streak: if plan.guard { streak } else { 0 },
            plan: (4 * foe + ours) as u8,
            ply: ply as u8, // Game::compile takes a u8 horizon.
        };
        let mut hasher = FxHasher::default();
        key.hash(&mut hasher);
        let slot = &self.cache[hasher.finish() as usize & (self.cache.len() - 1)];
        let (stored, score) = slot.get();
        if stored == key {
            return score;
        }
        let hp = key.hp;
        let mut shots = [Shot::default(); 9]; // Empty slot + at most four moves per attacker.
        for (i, a) in plan.attacks.iter().enumerate() {
            shots[i + 1] = plan.shot(g, &b, foe, a);
        }
        let mut next = None;
        let mut best = 0_f64;
        for &[i, j] in &plan.rows {
            let (a, c) = (shots[i], shots[j]);
            let mut open = a.win(c, hp);
            let mut value = lower(open);
            if value <= best {
                continue;
            }
            // Reuse the same two commands against boosts and failed guards.
            let conditional = a.conditional || c.conditional;
            let idle = if (plan.boost && conditional)
                || (plan.guard && streak > 0 && (conditional || open != FULL))
            {
                a.unopposed(hp).win(c.unopposed(hp), hp)
            } else {
                open
            };
            if plan.boost && idle < open {
                open = idle;
                value = lower(open);
                if value <= best {
                    continue;
                }
            }
            if plan.guard {
                let success = *next.get_or_insert_with(|| {
                    if ply + 1 == g.turns.len() {
                        return 0.;
                    }
                    // Protect precedes every attack, so never acts last.
                    // All attacks are blocked without drain, recoil or orb.
                    b.guard = [0; 4];
                    b.guard[foe] = (streak + 1).min(6);
                    for (i, h) in b.hp.iter_mut().enumerate() {
                        if h.hi != 0 {
                            *h = h.heal(Band::point(g.turns[ply].heal[i]), g.max[i]);
                        }
                    }
                    self.cached(g, b, ply + 1, foe, ours)
                });
                if streak == 0 {
                    value = value.min(success);
                } else if success < value || idle < open {
                    let n = 3u32.pow(u32::from(streak)) as f64;
                    let failure = lower(idle);
                    let failed = (failure * (n - 1.)).next_down();
                    let mixed = (((failed + success).next_down()) / n).next_down();
                    // Both outcomes guarantee their minimum. Keeping it
                    // makes the guard bound monotone even when improving
                    // a row changes the shortcut above into a rounded mix.
                    value = value.min(mixed.max(failure.min(success)));
                }
            }
            best = best.max(value);
            if best == 1. || (streak == 0 && next == Some(best)) {
                break;
            }
        }
        slot.set((key, best));
        best
    }
}

#[inline]
fn lower(n: u64) -> f64 {
    if n == FULL {
        1.
    } else {
        (n as f64 / FULL as f64).next_down().max(0.)
    }
}

/// One-off entry point. Repeated queries should share a Finish for this game.
#[cfg(test)]
pub(super) fn finish(g: &Game, b: Board, ply: usize, side: usize) -> f64 {
    Finish::new(g).score(g, b, ply, side)
}
