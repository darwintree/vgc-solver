//! Evaluate an action pair over a cartesian product of positive HP intervals.
//! Each chance event keeps its own mass. If its result depends on the hidden
//! exact HP within the box, take the *minimum* over feasible survival patterns.
//! Intermediate group widths set a refinement budget. Only the partition of
//! damage rolls depends on that budget. Each bucket retains all its outcomes.
use super::model::*;

// For the admitted u8 fractions, d * num + den / 2 < 2^24. Multiplying
// by ceil(2^32 / den) instead of 2^32 / den adds less than 1/256 to the
// quotient, smaller than the distance to the next integer (>= 1/den).
// Thus the high word gives exactly the integer division, including ties.
static RECIPROCAL: [u64; 256] = {
    let mut factors = [0; 256];
    let mut den = 1;
    while den < 256 {
        factors[den] = (1u64 << 32).div_ceil(den as u64);
        den += 1;
    }
    factors
};

// At most four actions. A nonzero branch costs at most a factor of
// 100 * 384 per action (Protect uses at most 3^6) and 4! for turn order.
// Both rounded intermediates are positive normal numbers. Decrementing the
// bit pattern is exactly next_down, with the same two rounding points.
#[inline]
fn scaled(p: f64, n: u32, d: u32) -> f64 {
    if n == d {
        return p;
    }
    debug_assert!(n > 0 && n < d && p.is_normal() && p > 0.);
    let product = f64::from_bits((p * f64::from(n)).to_bits() - 1);
    f64::from_bits((product / f64::from(d)).to_bits() - 1)
}

#[inline]
fn add(x: f64, y: f64) -> f64 {
    if x == 0. || y == 0. {
        x + y
    } else {
        (x + y).next_down()
    }
}

// Each nibble holds a tied rank. Its index is the number of faster
// commands, so ties can leave empty nibbles. Fainting only removes bits.
// A flinched actor remains in the draw until its own place in the queue.
#[derive(Clone, Copy)]
struct Order(u16);

impl Order {
    #[inline]
    fn new(ranks: [i32; 4]) -> Self {
        let bit = |i: usize| {
            let faster = ranks.iter().filter(|&&r| r > ranks[i]).count();
            1u16 << (4 * faster + i)
        };
        Self(bit(0) | bit(1) | bit(2) | bit(3))
    }

    #[inline]
    fn first(self, pending: u8) -> u8 {
        debug_assert!(pending != 0 && pending < 16);
        let live = self.0 & (u16::from(pending) * 0x1111);
        ((live >> (live.trailing_zeros() & 12)) & 15) as u8
    }
}

// Bits close buckets after rolls[k]. At full width the only possible
// boundaries within a sorted table are the two HP thresholds. Count all
// 16 lanes only on a crossing so LLVM can vectorize the fixed-size sum.
const WHOLE: u16 = 1 << 15;

#[inline]
fn class_cuts(rolls: &[u16; 16], h: Band) -> u16 {
    let mut cuts = WHOLE;
    if rolls[15] < h.lo || rolls[0] >= h.hi {
        return cuts;
    }
    let before = |hp| {
        let len: u16 = rolls.iter().map(|&r| u16::from(r < hp)).sum();
        1u16 << (len - 1)
    };
    if rolls[0] < h.lo {
        cuts |= before(h.lo);
    }
    if h.hi != h.lo && rolls[15] >= h.hi {
        cuts |= before(h.hi);
    }
    cuts
}

#[derive(Clone, Copy)]
struct Step {
    b: Board,
    pending: u8,
    skip: u8,
}
struct Play<'a, F> {
    game: &'a Game,
    t: &'a Turn,
    cmds: [Cmd; 4],
    order: Order,
    prior: [u8; 4],
    side: usize,
    ply: usize,
    group: u16,
    ambiguous: bool,
    visit: F,
}

// At each boundary before rolls[k], count how many normal rolls of another
// attack switch between leaving the target alive and knocking it out. This
// only scores cuts. The actual later attack keeps both normal and crit rolls.
fn mark_threat(
    jumps: &mut [u32; 16],
    rolls: &[u16],
    hp: u16,
    heal: u16,
    max_hp: u16,
    damage: &Damage,
    weight: u32,
) -> bool {
    let left = |r| hp.saturating_sub(r).max(1).saturating_add(heal).min(max_hp);
    let mut k = rolls.len() - 1;
    let (lo, hi) = (left(rolls[k]), left(rolls[0]));
    if lo == hi || damage.normal[15] < lo || damage.normal[0] >= hi {
        return false;
    }
    let mut any = false;
    for &d in &damage.normal {
        if d >= hi {
            break;
        }
        if d >= lo {
            // d < hi ensures that at least the first roll survives.
            while left(rolls[k - 1]) <= d {
                k -= 1;
            }
            jumps[k] += weight;
            any = true;
        }
    }
    any
}

// A bit at k closes a bucket after rolls[k]. Greedily reduce the total
// distance to the adverse endpoint in the scheduling metric. HP need not
// be monotone for certification. Every cut still produces a full HP box.
fn refine(rolls: &[u16], mut cuts: u16, target: u32, ours: bool, mut jumps: [u32; 16]) -> u16 {
    let span = u32::from(rolls[rolls.len() - 1] - rolls[0]);
    for k in 1..rolls.len() {
        // One full change in KO probability has the weight of the HP span.
        jumps[k] = jumps[k - 1] + u32::from(rolls[k] - rolls[k - 1]) * 16 + span * jumps[k];
    }
    while cuts.count_ones() < target {
        let mut best = 0;
        let mut bit = 0;
        let mut start = 0;
        let mut todo = cuts;
        while todo != 0 {
            let last = todo.trailing_zeros() as usize;
            todo &= todo - 1;
            for k in start + 1..=last {
                if rolls[k] == rolls[k - 1] {
                    continue;
                }
                let gain = if ours {
                    (k - start) as u32 * (jumps[last] - jumps[k - 1])
                } else {
                    (last + 1 - k) as u32 * (jumps[k] - jumps[start])
                };
                if gain > best {
                    best = gain;
                    bit = 1 << (k - 1);
                }
            }
            start = last + 1;
        }
        if bit == 0 {
            break;
        }
        cuts |= bit;
    }
    cuts
}

impl Game {
    pub fn evaluate(
        &self,
        side: usize,
        b: Board,
        ply: usize,
        actions: [Action; 2],
        group: u16,
        visit: impl FnMut(Board, f64) -> f64,
    ) -> f64 {
        self.evaluate_with_ambiguity(side, b, ply, actions, group, visit)
            .0
    }

    /// The second result flags a minimum over alternatives sharing one mass.
    /// Only a walk without such a minimum can be replayed as a sum of visits.
    pub(super) fn evaluate_with_ambiguity(
        &self,
        side: usize,
        b: Board,
        ply: usize,
        actions: [Action; 2],
        group: u16,
        visit: impl FnMut(Board, f64) -> f64,
    ) -> (f64, bool) {
        let t = &self.turns[ply];
        let cmds = [actions[0][0], actions[0][1], actions[1][0], actions[1][1]];
        let mut v = Play {
            game: self,
            t,
            cmds,
            order: Order::new(cmds.map(|a| t.rank[a.index()])),
            prior: b.guard,
            side,
            ply,
            group,
            ambiguous: false,
            visit,
        };
        let value = v.walk(
            Step {
                b: Board { guard: [0; 4], ..b },
                pending: b.mask(),
                skip: 0,
            },
            1.,
        );
        (value, v.ambiguous)
    }
}

impl<F: FnMut(Board, f64) -> f64> Play<'_, F> {
    // Plan a single class: either all rolls leave the target alive or each
    // can give either survival pattern depending on its hidden positive HP.
    fn partition(&self, x: &Step, i: usize, j: usize, mv: Move, rolls: &[u16], mass: f64) -> u16 {
        let last = rolls.len() - 1;
        let mut cuts = 1u16 << last;
        if rolls[last] == rolls[0] {
            return cuts;
        }
        // Preserve recoil and drain + orb survival boundaries even for
        // a rare hit. On the target-KO alternative actual damage is capped
        // by HP. That alternative uses its own full dealt band in landed().
        if mv.num != 0 {
            let status = |r| {
                let h = self.after_cost(x.b.hp[i], i, mv, Band::point(r));
                (h.lo > 0, h.hi > 0)
            };
            let mut prev = status(rolls[0]);
            if prev != status(rolls[last]) {
                for k in 1..=last {
                    let next = status(rolls[k]);
                    if next != prev {
                        cuts |= 1 << (k - 1);
                        prev = next;
                    }
                }
            }
        }
        let mut pending = x.pending & !x.skip;
        let mut cap = rolls[0].saturating_add(self.group);
        let mut extra = 0u32;
        if rolls[last] > cap {
            for &roll in rolls {
                if roll > cap {
                    extra += 1;
                    cap = roll.saturating_add(self.group);
                }
            }
        } else if pending == 0 {
            return cuts;
        }
        // A precision gain falling as 1 / buckets suggests a square-root
        // allocation in mass / cost. Skip lookahead if even unit cost
        // cannot pay for another cut. No mass is dropped.
        // Allow a single extra boundary even in a narrow class if a
        // high-mass queued hit straddles a KO (checked below).
        let budget = |cost: u32| {
            1 + (f64::from(extra.max(1)) * (mass / f64::from(cost)).sqrt()).round() as u32
        };
        let ceiling = budget(1);
        if ceiling <= cuts.count_ones() {
            return cuts;
        }
        let ours = j / 2 == self.side;
        let h = x.b.hp[j];
        let hp = if ours && rolls[0] < h.lo { h.lo } else { h.hi };
        let g = self.game;
        let mut jumps = [0; 16];
        let mut work = 1;
        let mut urgent = false;
        while pending != 0 {
            let a = self.cmds[pending.trailing_zeros() as usize];
            pending &= pending - 1;
            let m = g.moves[a.index()];
            if !m.attack() {
                continue;
            }
            let mut target = a.target();
            if x.b.hp[target].hi == 0 && target / 2 != a.user() / 2 {
                target ^= 1;
            }
            if x.b.hp[target].hi == 0
                || x.b.guard[target] != 0
                || (m.conditional
                    && (x.pending & (1 << target) == 0
                        || !g.moves[self.cmds[target].index()].attack()))
            {
                continue;
            }
            work += 1 + u32::from(m.accuracy < 100);
            if target == j {
                let d = g.damage(self.t, &x.b, a.aim(j));
                urgent |= mark_threat(&mut jumps, rolls, hp, 0, g.max[j], d, 2);
            }
        }
        // A queued KO can change the remaining turn itself. In that case
        // retain the mass-based budget without discounting for later attacks.
        let target = if urgent || (work == 1 && extra > 0) {
            ceiling
        } else if extra > 0 {
            budget(work)
        } else {
            1
        };
        if target <= cuts.count_ones() {
            return cuts;
        }
        if let Some(next) = g.turns.get(self.ply + 1) {
            let foe = (j / 2 ^ 1) * 2;
            for user in foe..foe + 2 {
                if x.b.hp[user].hi == 0 {
                    continue;
                }
                for slot in 4 * user..4 * user + 4 {
                    let m = g.moves[slot];
                    if m.attack() && !m.fake && m.initial_pp > 0 {
                        let d = g.damage(next, &x.b, Cmd((slot * 4 + j) as u8));
                        mark_threat(&mut jumps, rolls, hp, self.t.heal[j], g.max[j], d, 1);
                    }
                }
            }
        }
        refine(rolls, cuts, target, ours, jumps)
    }

    #[inline]
    fn walk(&mut self, x: Step, prob: f64) -> f64 {
        if x.pending == 0 {
            return self.finish(x.b, prob);
        }
        let mut actors = self.order.first(x.pending);
        if actors.is_power_of_two() {
            return self.act(x, prob, actors);
        }
        let mut v = 0.;
        let p = scaled(prob, 1, actors.count_ones());
        while actors != 0 {
            let actor = actors & actors.wrapping_neg();
            actors ^= actor;
            v = add(v, self.act(x, p, actor));
        }
        v
    }

    fn finish(&mut self, mut b: Board, prob: f64) -> f64 {
        // Admitted HP bands never exceed max. With zero healing and no
        // stages or streaks to clear, the board is ready for the visitor.
        if self.t.heal != [0; 4] || b.guard != [0; 4] || b.attack != [0; 4] {
            for i in 0..4 {
                let h = &mut b.hp[i];
                if h.hi != 0 {
                    *h = h.heal(Band::point(self.t.heal[i]), self.game.max[i]);
                } else {
                    b.guard[i] = 0;
                    b.attack[i] = 0;
                }
            }
        }
        (self.visit)(b, prob)
    }

    fn act(&mut self, mut x: Step, prob: f64, actor: u8) -> f64 {
        x.pending ^= actor;
        if x.skip & actor != 0 {
            return self.walk(x, prob);
        }
        let i = (actor.trailing_zeros() & 3) as usize;
        let a = self.cmds[i];
        let mv = self.game.moves[a.index()];
        if x.b.critical_pp[i] > 0 && self.game.is_tracked_critical(&x.b, a) {
            x.b.critical_pp[i] = x.b.critical_pp[i].saturating_sub(1);
        }
        if mv.guard {
            // Even failed attempts cost PP. The board retains only the
            // success streak, so bound previous attempts by elapsed turns.
            // An unverified proposal earns zero against every reply. Extra
            // opponent attempts only weaken this side's guarantee.
            if i / 2 == self.side && usize::from(mv.initial_pp) <= self.ply {
                return 0.;
            }
            // Protection always precedes the attacks. Only the last
            // command of an all-protection turn necessarily fails.
            if x.pending == 0 {
                return self.walk(x, prob);
            }
            let n = [1, 3, 9, 27, 81, 243, 729][usize::from(self.prior[i])];
            let f = if n == 1 {
                0.
            } else {
                self.walk(x, scaled(prob, n - 1, n))
            };
            x.b.guard[i] = (self.prior[i] + 1).min(6);
            return add(self.walk(x, scaled(prob, 1, n)), f);
        }
        if mv.boost != 0 {
            x.b.attack[i] = (x.b.attack[i] + mv.boost).min(6);
            return self.walk(x, prob);
        }
        let mut j = a.target();
        if x.b.hp[j].hi == 0 {
            if j / 2 == i / 2 {
                return self.walk(x, prob);
            }
            j ^= 1;
        }
        if x.b.guard[j] != 0
            || (mv.conditional
                && (x.pending & (1 << j) == 0 || !self.game.moves[self.cmds[j].index()].attack()))
        {
            return self.walk(x, prob);
        }
        let d = self.game.damage(self.t, &x.b, a.aim(j));
        if d.normal[0] == 0 {
            return self.walk(x, prob);
        }
        let mut v = 0.;
        if mv.accuracy < 100 {
            v = self.walk(x, scaled(prob, 100 - mv.accuracy as u32, 100))
        }
        let hit = scaled(prob, mv.accuracy as u32, 100);
        if mv.fake {
            x.skip |= 1 << j
        }
        let h = x.b.hp[j];
        // Every roll removes exactly all remaining HP.
        if d.normal[0].min(d.crit[0]) >= h.hi {
            return add(v, self.landed(x, hit, i, j, mv, h, Band::default()));
        }
        let [normal, crit] = if self.group == u16::MAX {
            [class_cuts(&d.normal, h), class_cuts(&d.crit, h)]
        } else {
            [
                self.fine_cuts(&x, i, j, mv, &d.normal, hit, 23),
                self.fine_cuts(&x, i, j, mv, &d.crit, hit, 1),
            ]
        };
        // With two intact tables the endpoints and both masses are known
        // before the first recursive call. Still visit and add in table order.
        if normal == WHOLE && crit == WHOLE {
            let pn = scaled(hit, 16 * 23, 384);
            let pc = scaled(hit, 16, 384);
            let band = |r: &[u16; 16]| Band {
                lo: r[0],
                hi: r[15],
            };
            v = add(v, self.bucket(x, pn, i, j, mv, band(&d.normal)));
            return add(v, self.bucket(x, pc, i, j, mv, band(&d.crit)));
        }
        let mut ko_units = 0;
        for (rolls, copies, mut cuts) in [(&d.normal, 23, normal), (&d.crit, 1, crit)] {
            let mut k = 0;
            while cuts != 0 {
                let last = cuts.trailing_zeros() as usize;
                cuts &= cuts - 1;
                let damage = Band {
                    lo: rolls[k],
                    hi: rolls[last],
                };
                let p = scaled(hit, (last + 1 - k) as u32 * copies, 384);
                v = add(v, self.bucket(x, p, i, j, mv, damage));
                k = last + 1;
            }
            // Only intermediate widths leave the guaranteed KO tail out
            // of both masks. The endpoint modes keep the tables separate.
            ko_units += (16 - k) as u32 * copies;
        }
        if ko_units != 0 {
            let p = scaled(hit, ko_units, 384);
            v = add(v, self.landed(x, p, i, j, mv, h, Band::default()));
        }
        v
    }

    // No bucket straddles an HP threshold. The KO alternative caps actual
    // damage by hidden HP. A survivor always takes the entire rolled damage.
    #[inline]
    fn bucket(&mut self, x: Step, p: f64, i: usize, j: usize, mv: Move, damage: Band) -> f64 {
        let h = x.b.hp[j];
        if damage.lo >= h.hi {
            return self.landed(x, p, i, j, mv, h, Band::default());
        }
        let mut val = p;
        if damage.hi >= h.lo {
            // A zero-valued collector can short-circuit before the survivor.
            self.ambiguous = true;
            let dealt = Band {
                lo: h.lo,
                hi: damage.hi,
            };
            val = self.landed(x, p, i, j, mv, dealt, Band::default());
            if val == 0. {
                return val;
            }
        }
        let hp = Band {
            lo: h.lo.saturating_sub(damage.hi).max(1),
            hi: h.hi - damage.lo,
        };
        val.min(self.landed(x, p, i, j, mv, damage, hp))
    }

    fn fine_cuts(
        &self,
        x: &Step,
        i: usize,
        j: usize,
        mv: Move,
        rolls: &[u16; 16],
        hit: f64,
        copies: u32,
    ) -> u16 {
        let h = x.b.hp[j];
        if self.group == 0 {
            let mut cuts = WHOLE;
            for k in 0..15 {
                if rolls[k] >= h.hi {
                    break;
                }
                if rolls[k] != rolls[k + 1] {
                    cuts |= 1 << k;
                }
            }
            return cuts;
        }
        let mut classes = class_cuts(rolls, h);
        let mut cuts = 0;
        let mut k = 0;
        while classes != 0 && rolls[k] < h.hi {
            let stop = classes.trailing_zeros() as usize + 1;
            classes &= classes - 1;
            let mass = hit * f64::from((stop - k) as u32 * copies) / 384.;
            cuts |= self.partition(x, i, j, mv, &rolls[k..stop], mass) << k;
            k = stop;
        }
        cuts
    }

    #[inline]
    fn after_cost(&self, mut own: Band, i: usize, mv: Move, dealt: Band) -> Band {
        if mv.num > 0 {
            debug_assert!(mv.num <= mv.den);
            let factor = RECIPROCAL[usize::from(mv.den)];
            let amount = |d: u16| {
                let rounded = u32::from(d) * u32::from(mv.num) + u32::from(mv.den / 2);
                (((u64::from(rounded) * factor) >> 32) as u16).max(1)
            };
            let delta = Band {
                lo: amount(dealt.lo),
                hi: amount(dealt.hi),
            };
            if mv.recoil {
                own.lo = own.lo.saturating_sub(delta.hi);
                own.hi = own.hi.saturating_sub(delta.lo);
            } else {
                own = own.heal(delta, self.game.max[i]);
            }
        }
        own.lo = own.lo.saturating_sub(self.game.orb[i]);
        own.hi = own.hi.saturating_sub(self.game.orb[i]);
        own
    }

    fn landed(
        &mut self,
        mut x: Step,
        p: f64,
        i: usize,
        j: usize,
        mv: Move,
        dealt: Band,
        hp: Band,
    ) -> f64 {
        x.b.hp[j] = hp;
        if hp.hi == 0 {
            x.pending &= !(1 << j);
            // The native engine awards simultaneous recoil/orb KOs
            // to the attacker. Only the target's side can lose here.
            if j / 2 != i / 2 && x.b.hp[j ^ 1].hi == 0 {
                return if i / 2 == self.side { p } else { 0. };
            }
        }
        if mv.num == 0 && self.game.orb[i] == 0 {
            return self.walk(x, p);
        }
        let mut own = self.after_cost(x.b.hp[i], i, mv, dealt);
        if own.lo == 0 {
            // Record a possible survivor even when the KO branch pays zero.
            self.ambiguous |= own.hi != 0;
            x.b.hp[i] = Band::default();
            let ko = if x.b.hp[i ^ 1].hi == 0 {
                if i / 2 == self.side {
                    0.
                } else {
                    p
                }
            } else {
                self.walk(x, p)
            };
            if own.hi == 0 || ko == 0. {
                return ko;
            }
            own.lo = 1;
            x.b.hp[i] = own;
            return ko.min(self.walk(x, p));
        }
        x.b.hp[i] = own;
        self.walk(x, p)
    }
}

#[cfg(test)]
pub(super) mod test_game {
    use super::*;

    // A synthetic turn with independent 16..31 and 32..47 damage tables.
    // Both attackers aim at slot 2. All other commands just raise Attack.
    pub const PAIR: [Action; 2] = [[Cmd(2), Cmd(18)], [Cmd(34), Cmd(51)]];

    pub fn game() -> Game {
        let mut moves = [Move::default(); 17];
        let mut rank = [0; 17];
        for a in PAIR.into_iter().flatten() {
            let m = &mut moves[a.index()];
            m.initial_pp = 16;
            if a.user() < 2 {
                m.accuracy = 100;
            } else {
                m.boost = 1;
            }
            rank[a.index()] = 4 - a.user() as i32;
        }
        let d = Damage {
            normal: std::array::from_fn(|i| 16 + i as u16),
            crit: std::array::from_fn(|i| 32 + i as u16),
        };
        Game {
            root: Board {
                hp: [Band::point(120); 4],
                ..Default::default()
            },
            max: [120; 4],
            orb: [0; 4],
            moves,
            turns: vec![Turn {
                rank,
                heal: [0; 4],
                grassy: 0,
            }],
            legal: PAIR.map(|a| vec![a]),
            reduced: Default::default(),
            damage: vec![d; 64 * 13 * 2],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{test_game::*, *};

    #[test]
    fn whole_tables_visit_miss_then_normal_ko_and_survivor_then_crit_ko() {
        let mut g = game();
        g.moves[4].accuracy = 0;
        g.moves[4].boost = 1;
        g.moves[0].accuracy = 90;
        g.moves[0].recoil = true;
        g.moves[0].num = 1;
        g.moves[0].den = 3;
        g.orb[0] = 12;
        let mut b = g.root;
        b.hp[2] = Band { lo: 16, hi: 32 };
        let mut trace = Vec::new();
        let actual = g.evaluate(0, b, 0, PAIR, u16::MAX, |child, p| {
            trace.push((child.hp[0], child.hp[2], p.to_bits()));
            if child.hp[2].lo == 1 {
                p / 2.
            } else {
                p
            }
        });
        let hit = (90f64.next_down() / 100.).next_down();
        let miss = (10f64.next_down() / 100.).next_down();
        let normal = ((hit * 368.).next_down() / 384.).next_down();
        let crit = ((hit * 16.).next_down() / 384.).next_down();
        let after_normal = Band { lo: 98, hi: 103 };
        let after_crit = Band { lo: 97, hi: 103 };
        let dead = Band::default();
        assert_eq!(
            trace,
            [
                (b.hp[0], b.hp[2], miss.to_bits()),
                (after_normal, dead, normal.to_bits()),
                (after_normal, Band { lo: 1, hi: 16 }, normal.to_bits()),
                (after_crit, dead, crit.to_bits()),
            ]
        );
        let expected = ((miss + normal / 2.).next_down() + crit).next_down();
        assert_eq!(actual.to_bits(), expected.to_bits());
    }

    #[test]
    fn one_hit_preserves_mass_and_both_endpoint_partitions() {
        let mut g = game();
        g.moves[4].accuracy = 0;
        g.moves[4].boost = 1;
        for width in [0, 4, u16::MAX] {
            let mut classes = [0; 2];
            let total = g.evaluate(0, g.root, 0, PAIR, width, |b, p| {
                let h = b.hp[2];
                classes[usize::from(h.hi <= 88)] += 1;
                if width == 0 {
                    assert_eq!(h.lo, h.hi);
                }
                p
            });
            assert!((total - 1.).abs() < 1e-12);
            match width {
                0 => assert_eq!(classes, [16, 16]),
                u16::MAX => assert_eq!(classes, [1, 1]),
                _ => assert!(classes[0] > classes[1] && classes[1] > 0),
            }
        }
    }

    // Express binary64 probabilities above 1/256 in exact 2^-60 units.
    // This catches differences much smaller than the replay tolerance.
    fn units(p: f64) -> u128 {
        assert!(p == 0. || (1. / 256. ..=1.).contains(&p));
        (p * (1u64 << 60) as f64) as u128
    }

    #[test]
    fn a_miss_is_bounded_by_the_exact_integer_fraction() {
        let mut g = game();
        g.moves[4].accuracy = 0;
        g.moves[4].boost = 1;
        for hit in 1..=100 {
            g.moves[0].accuracy = hit;
            let miss = g.evaluate(0, g.root, 0, PAIR, u16::MAX, |b, p| {
                if b.hp[2] == g.root.hp[2] {
                    p
                } else {
                    0.
                }
            });
            let exact = u128::from(100 - hit) << 60;
            assert!(100 * units(miss) <= exact);
            assert!(exact - 100 * units(miss) < 100 * 1024);
        }
    }

    #[test]
    fn mixed_ko_mass_is_counted_once_for_every_hidden_hp() {
        let mut g = game();
        g.moves[4].accuracy = 0;
        g.moves[4].boost = 1;
        let mut b = g.root;
        b.hp[2] = Band { lo: 16, hi: 20 };
        for group in [0, 1, 4, u16::MAX] {
            let score = |side| {
                g.evaluate(side, b, 0, PAIR, group, |child, p| {
                    if (child.hp[2].hi == 0) == (side == 0) {
                        p
                    } else {
                        0.
                    }
                })
            };
            let win = units(score(0)) * 384;
            let live = units(score(1)) * 384;
            // Target HP 20 survives rolls 16..19 of the normal table.
            // At 16 HP no roll leaves it alive.
            assert_eq!(live, 0);
            assert!(win >= (292u128 << 60) - 384 * 4096);
            for hp in 16..=20u128 {
                let survive = 23 * (hp - 16);
                assert!(live <= survive << 60);
                assert!(win <= (384 - survive) << 60);
            }
        }
    }

    #[test]
    fn two_hits_bound_every_point_with_capped_damage_and_orb() {
        let mut g = game();
        g.orb[0] = 12;
        for recoil in [true, false] {
            let own = if recoil { 20 } else { 5 };
            let den = if recoil { 3 } else { 4 };
            g.moves[0].num = 1;
            g.moves[0].den = den as u8;
            g.moves[0].recoil = recoil;
            let mut b = g.root;
            b.hp[0] = Band {
                lo: own,
                hi: own + 2,
            };
            b.hp[2] = Band { lo: 38, hi: 42 };
            let score = |board, side, group| {
                g.evaluate(side, board, 0, PAIR, group, |child, p| {
                    let (a, b) = (child.hp[0], child.hp[2]);
                    let points = if side == 0 {
                        a.lo + 120 - b.hi
                    } else {
                        b.lo + 120 - a.hi
                    };
                    p * f64::from(points) / 240.
                })
            };
            let bounds = [1, 4, 8, 32, u16::MAX].map(|w| (score(b, 0, w), 1. - score(b, 1, w)));
            for hp in own..=own + 2 {
                for target in 38u16..=42 {
                    let mut point = b;
                    point.hp[0] = Band::point(hp);
                    point.hp[2] = Band::point(target);
                    // The partner always survives a redirected second hit.
                    let weight = |d| if d < 32 { 23u64 } else { 1 };
                    let mut total = 0u64;
                    for first in 16u16..48 {
                        let delta = (first.min(target) + den / 2) / den;
                        let left = if recoil {
                            hp.saturating_sub(delta)
                        } else {
                            hp + delta
                        };
                        for second in 16u16..48 {
                            let foe = target.saturating_sub(first + second);
                            let points = left.saturating_sub(12) + 120 - foe;
                            total += weight(first) * weight(second) * u64::from(points);
                        }
                    }
                    let expected = total as f64 / (384. * 384. * 240.);
                    assert!((score(point, 0, 0) - expected).abs() < 1e-12);
                    for (lo, hi) in bounds {
                        assert!(lo <= expected + 1e-12 && expected <= hi + 1e-12);
                    }
                }
            }
        }
    }
}
