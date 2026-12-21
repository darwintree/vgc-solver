//! Frozen attack policy for a lone survivor against a pair. On the first
//! turn without a successful double block, try to remove one target and
//! then race the other with a fixed attack. Reroll the same mixture after
//! a double block. The three possible open sets are priced *after* mixing.
use super::super::{
    model::{Band, Board, Cmd, Game},
    race::{convolve, rolls},
};
use super::ONE;
use smallvec::SmallVec;

type Damage = [u16; 32];

fn product(a: u32, b: u32) -> u32 {
    ((u64::from(a) * u64::from(b)) >> 30) as u32
}

// Grant each foe a hit on us even on a miss, failed guard, friendly
// fire or a command aimed at an empty slot. At equal rank charge the
// attack before ours. A lost partner can strengthen a later attack.
fn incoming(g: &Game, mut b: Board, foe: usize, user: usize, before: i32) -> Damage {
    let t = &g.turns[0];
    let mut hit = [0; 32];
    for k in 4 * foe..4 * foe + 4 {
        let m = g.moves[k];
        if m.initial_pp == 0 || !m.attack() || t.rank[k] < before {
            continue;
        }
        let a = Cmd((4 * k + user) as u8);
        for hp in [g.root.hp[foe ^ 1], Band::default()] {
            b.hp[foe ^ 1] = hp;
            for (x, d) in hit.iter_mut().zip(rolls(g.damage(t, &b, a))) {
                *x = (*x).max(d);
            }
        }
    }
    hit
}

struct AttackLine {
    opener: Cmd,
    #[cfg(test)]
    finish: Cmd,
    #[cfg(test)]
    hits: usize,
    // Last admissible prefix length, after charging PP and horizon.
    through: usize,
    with_guard: usize,
    kill: Vec<u32>,
    finish_kill: Vec<u32>,
    // Tail of our survival, jointly over all incoming attacks. The
    // second table grants the other target an extra hit on turn one.
    survive: [Vec<u32>; 2],
}

impl AttackLine {
    fn prices(&self, hp: usize, x: usize, y: usize) -> [u32; 2] {
        let p = product(self.kill[x], self.finish_kill[y]);
        self.survive.each_ref().map(|s| product(s[hp - 1], p))
    }
}

#[derive(Default)]
pub(super) struct Pressure {
    lines: [Vec<AttackLine>; 4],
    wait: [Option<Setup>; 4],
}

// x and our user must both block before y when all three Protect.
// Then x's success event does not reveal whether we chose to attack.
struct Setup {
    x: usize,
    pp: usize,
}

fn guard_rank(g: &Game, i: usize) -> Option<i32> {
    let mut ranks = (4 * i..4 * i + 4)
        .filter(|&k| g.moves[k].guard && g.moves[k].initial_pp != 0)
        .map(|k| g.turns[0].rank[k]);
    let rank = ranks.next()?;
    ranks.next().is_none().then_some(rank)
}

fn guard_pp(g: &Game, i: usize) -> usize {
    g.moves[4 * i..4 * i + 4]
        .iter()
        .filter(|m| m.guard)
        .map(|m| usize::from(m.initial_pp))
        .sum()
}

fn initial(hp: u16) -> Vec<u32> {
    let mut base = vec![0; usize::from(hp) + 1];
    base[0] = ONE;
    base
}

// For each potential first target, the two prices are the guarantee
// when only that target is open and when both are open. The price for
// aiming into a block is zero. Drop lines dominated in both columns.
type Choices<'a> = SmallVec<[(&'a AttackLine, [u32; 2]); 4]>;

pub(super) struct Witness<'a> {
    pub weight: u32,
    lines: [&'a AttackLine; 2],
}

impl Witness<'_> {
    // Reprice the frozen mix against all three classes. The adversary
    // selects a column without observing which attack was sampled.
    fn reprice(&self, b: Board) -> u32 {
        let [[a, c], [b, d]] = self.lines.map(|line| {
            let i = line.opener.user();
            let x = line.opener.target();
            line.prices(b.hp[i].lo.into(), b.hp[x].hi.into(), b.hp[x ^ 1].hi.into())
                .map(u64::from)
        });
        let w = u64::from(self.weight);
        let z = u64::from(ONE) - w;
        ((w * a).min(z * b).min(w * c + z * d) >> 30) as u32
    }

    #[cfg(test)]
    pub(super) fn commands(&self) -> [(Cmd, Cmd, usize); 2] {
        self.lines.map(|l| (l.opener, l.finish, l.hits))
    }
}

// Maximize min(w*a, (1-w)*b, w*c+(1-w)*d). All three constraints
// apply to the same weight. Only the final integer price is used.
fn mix([a, c]: [u32; 2], [b, d]: [u32; 2]) -> (u32, u32) {
    debug_assert!(a > 0 && b > 0 && a >= c && b >= d);
    let [a, b, c, d, one] = [a, b, c, d, ONE].map(u64::from);
    // If the both-open constraint binds, intersect it with the
    // decreasing line when c>=d, otherwise the increasing line.
    let mut w = one * b / (a + b);
    if c >= d {
        w = w.max(one * (b - d) / (b - d + c).max(1));
    } else {
        w = w.min(one * d / (a - c + d));
    }
    let price = |x: u64| {
        let y = one - x;
        (x * a).min(y * b).min(x * c + y * d) >> 30
    };
    let v = price(w);
    if w < one && price(w + 1) > v {
        w += 1;
    }
    (price(w) as u32, w as u32)
}

#[derive(Default)]
pub(super) struct Prices {
    base: u32,
    after: u32,
    wait: u32,
    x: u8,
    user: u8,
}

impl Prices {
    pub(super) fn get(&self, prior: u8) -> u32 {
        let mut v = self.base;
        if self.x & prior != 0 {
            v = v.max(self.after);
        }
        if self.user & prior == 0 {
            v = v.max(self.wait);
        }
        v
    }
}

impl Pressure {
    // Called only after grid admission. No timers, healing, evolving
    // stages, move lock, flinch or conditional effects throughout the
    // PP-safe direct horizon. Neither of our attacks can cost us HP.
    pub(super) fn new(g: &Game, side: usize) -> Self {
        let mut book = Self::default();
        let t = &g.turns[0];
        for i in 2 * side..2 * side + 2 {
            if g.orb[i] != 0 {
                continue;
            }
            let mut b = g.root;
            b.hp[i ^ 1] = Band::default();
            let shots = |j| {
                g.reduced[b.mask() as usize][side]
                    .iter()
                    .map(move |row| row[i % 2])
                    .filter(move |&a| {
                        let m = g.moves[a.index()];
                        a.user() == i
                            && a.target() == j
                            && m.accuracy == 100
                            && !m.recoil
                            && m.initial_pp != 0
                    })
            };
            for x in [i ^ 2, i ^ 3] {
                let y = x ^ 1;
                if let (Some(ours), Some(first), Some(last)) =
                    (guard_rank(g, i), guard_rank(g, x), guard_rank(g, y))
                {
                    if first > last && ours > last {
                        book.wait[i] = Some(Setup {
                            x,
                            pp: guard_pp(g, i),
                        });
                    }
                }
                let guards = guard_pp(g, y);
                let blocks = guards.min(guard_pp(g, x));
                let other = incoming(g, b, y, i, i32::MIN);
                for a in shots(x) {
                    let open_pp = usize::from(g.moves[a.index()].initial_pp);
                    let Some(last_open) = open_pp.checked_sub(blocks + 1) else {
                        continue;
                    };
                    let first = incoming(g, b, x, i, t.rank[a.index()]);
                    let kill = convolve(&initial(g.max[x]), rolls(g.damage(t, &b, a)), true);
                    let first_only = convolve(&vec![ONE; usize::from(g.max[i])], first, false);
                    for f in shots(y) {
                        let finish_pp = usize::from(g.moves[f.index()].initial_pp);
                        let early = incoming(g, b, y, i, t.rank[f.index()]);
                        let mut survives = convolve(&first_only, early, false);
                        let mut finish_kill = initial(g.max[y]);
                        for hits in 1..=3 {
                            // Each double block costs y one guard PP, hence
                            // the number of blocked turns across BOTH phases
                            // is at most guards. Each prior double block may
                            // have spent f, even if a and f differ this turn.
                            let turns = 1 + guards + hits;
                            let used = usize::from(a.index() == f.index()) + guards + hits;
                            if g.turns.len() < turns || finish_pp < used {
                                break;
                            }
                            let through =
                                last_open.min(g.turns.len() - turns).min(finish_pp - used);
                            finish_kill = convolve(&finish_kill, rolls(g.damage(t, &b, f)), true);
                            let extra = convolve(&survives, other, false);
                            if survives.last() == Some(&0) {
                                break;
                            }
                            book.lines[i].push(AttackLine {
                                opener: a,
                                #[cfg(test)]
                                finish: f,
                                #[cfg(test)]
                                hits,
                                through,
                                with_guard: g.turns.len() - turns,
                                kill: kill.clone(),
                                finish_kill: finish_kill.clone(),
                                survive: [survives, extra.clone()],
                            });
                            survives = extra;
                        }
                    }
                }
            }
        }
        book
    }

    pub(super) fn score(&self, b: Board, elapsed: usize) -> u32 {
        self.prices(b, elapsed).get(super::reprice::guards(&b))
    }

    pub(super) fn prices(&self, b: Board, elapsed: usize) -> Prices {
        let Some(w) = self.witness(b, elapsed) else {
            return Prices::default();
        };
        let base = w.reprice(b);
        let i = w.lines[0].opener.user();
        let Some(setup) = &self.wait[i] else {
            return Prices {
                base,
                ..Default::default()
            };
        };
        let x = setup.x;
        let q = x % 2;
        let y = x ^ 1;
        let [h, left, right] = [b.hp[i].lo, b.hp[x].hi, b.hp[y].hi].map(usize::from);
        let [a, c] = w.lines[q].prices(h, left, right).map(u64::from);
        let [v, d] = w.lines[q ^ 1].prices(h, right, left).map(u64::from);
        let unit = u64::from(ONE);
        // x just blocked. When x guards and y is open, x cannot attack,
        // even if it fails to block. Thus the y line earns v and the x
        // line earns at least 2c/3. When both block the same streak
        // condition still holds, so redraw without changing the mixture.
        let denom = 3 * (v - d) + c;
        let u = unit * (3 * (v - d)) / denom.max(1);
        let z = unit - u;
        let after = ((u * a).min(u * c + z * d).min(2 * u * c / 3 + z * v) >> 30) as u32;
        let mut out = Prices {
            base,
            after,
            x: 1 << x,
            user: 1 << i,
            wait: 0,
        };
        if after <= base || elapsed >= setup.pp || w.lines.iter().any(|l| elapsed >= l.with_guard) {
            return out;
        }
        // Randomize between attacking x and a fresh Protect. Condition
        // on x's success, which is independent of this choice. Protect
        // retains the base policy, or the stronger one if x blocked.
        // Friendly fire can only reduce the work left to do. If a foe
        // faints, go straight to the matching line's finishing attack.
        let gain = u64::from(after - base);
        let attack = unit * gain / (c + gain);
        let wait = unit - attack;
        out.wait =
            ((attack * c + wait * u64::from(base)).min(wait * u64::from(after)) >> 30) as u32;
        out
    }

    pub(super) fn witness(&self, b: Board, elapsed: usize) -> Option<Witness<'_>> {
        let active = b.mask();
        if active.count_ones() != 3 {
            return None;
        }
        let i = (active.trailing_ones() as usize) ^ 1;
        let hp = usize::from(b.hp[i].lo);
        let mut pair = [Choices::new(), Choices::new()];
        for line in &self.lines[i] {
            if elapsed > line.through {
                continue;
            }
            let x = line.opener.target();
            let y = x ^ 1;
            let p = line.prices(hp, b.hp[x].hi.into(), b.hp[y].hi.into());
            let set = &mut pair[x % 2];
            if p[0] == 0 || set.iter().any(|(_, q)| q[0] >= p[0] && q[1] >= p[1]) {
                continue;
            }
            set.retain(|(_, q)| p[0] < q[0] || p[1] < q[1]);
            set.push((line, p));
        }
        let mut best = None;
        let mut score = 0;
        for &(left, a) in &pair[0] {
            for &(right, b) in &pair[1] {
                let (v, weight) = mix(a, b);
                if v > score {
                    score = v;
                    best = Some(Witness {
                        weight,
                        lines: [left, right],
                    });
                }
            }
        }
        best
    }
}

#[test]
fn three_replies_price_the_same_random_choice() {
    // Against one attacker without seeing its sampled target, three
    // reply classes constrain a single mixing probability.
    for a in 1..=6 {
        for b in 1..=6 {
            for c in 0..=a {
                for d in 0..=b {
                    let [a, b, c, d] = [a, b, c, d].map(|x| x * (ONE / 8));
                    let (v, w) = mix([a, c], [b, d]);
                    let price = |x: u32| {
                        let y = u64::from(ONE - x);
                        let x = u64::from(x);
                        (x * u64::from(a))
                            .min(y * u64::from(b))
                            .min(x * u64::from(c) + y * u64::from(d))
                    };
                    assert_eq!(v, (price(w) >> 30) as u32);
                    for k in 0..=64 {
                        assert!(price(k * (ONE / 64)) >> 30 <= u64::from(v));
                    }
                }
            }
        }
    }
}
