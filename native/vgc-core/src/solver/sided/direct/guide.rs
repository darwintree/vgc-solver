//! Simultaneous regret matching on sampled point states, used only to schedule
//! work. No value, policy probability or transition from this module may be
//! read as proof. In particular an opponent can deviate from every rollout.
use super::{model::*, FxHashMap, Instant};

// Four moves with at most three legal targets per active slot.
const MAX_ACTIONS: usize = 12 * 12;
const MAX_CLUSTERS: usize = 32768;
const LOCAL_VISITS: usize = 8;
struct Rng(u64);

impl Rng {
    #[inline]
    fn draw(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let bits = self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32;
        ((bits * u64::from(n)) >> 32) as u32
    }
}

// Cluster point samples and verification boxes by the midpoint's HP quintile.
// Keep fainting, attack stages, Protect history and both timers (ply) distinct.
// This key must never be used for a value or a transition cache.
#[inline]
pub(super) fn cluster(max: [u16; 4], b: Board, ply: usize) -> u64 {
    let mut key = ply as u64;
    for (i, h) in b.hp.iter().enumerate() {
        key <<= 10;
        if h.hi != 0 {
            let hp = ((u32::from(h.lo) + u32::from(h.hi)) * 5).div_ceil(2 * u32::from(max[i]));
            key |= u64::from(hp) | (u64::from(b.guard[i]) << 3) | (((b.attack[i] + 6) as u64) << 6);
        }
    }
    key
}

fn leaf(g: &Game, b: Board) -> f32 {
    let material = |i: usize| {
        if b.hp[i].hi == 0 {
            return 0.0;
        }
        0.6 + 0.4 * f32::from(b.hp[i].hi) / f32::from(g.max[i])
    };
    0.5 * (material(0) + material(1) - material(2) - material(3))
}

// A point trajectory through the direct model. Game::evaluate must enumerate
// and sometimes minimize over HP bands, so its callback is not a sampler.
fn sampled_turn(g: &Game, mut b: Board, ply: usize, pair: [Action; 2], rng: &mut Rng) -> Board {
    let t = &g.turns[ply];
    let cmds = [pair[0][0], pair[0][1], pair[1][0], pair[1][1]];
    let prior = b.guard;
    b.guard = [0; 4];
    let mut pending = b.mask();
    let mut flinched = 0u8;
    while pending != 0 {
        let mut best = i32::MIN;
        let mut tied = 0u8;
        let mut bits = pending;
        while bits != 0 {
            let i = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let rank = t.rank[cmds[i].index()];
            if rank > best {
                best = rank;
                tied = 1 << i;
            } else if rank == best {
                tied |= 1 << i;
            }
        }
        if !tied.is_power_of_two() {
            for _ in 0..rng.draw(tied.count_ones()) {
                tied &= tied - 1;
            }
        }
        let i = tied.trailing_zeros() as usize;
        pending &= !(1 << i);
        if flinched & (1 << i) != 0 {
            continue;
        }
        let a = cmds[i];
        let m = g.moves[a.index()];
        if m.guard {
            if pending != 0 && (prior[i] == 0 || rng.draw(3u32.pow(u32::from(prior[i]))) == 0) {
                b.guard[i] = (prior[i] + 1).min(6);
            }
            continue;
        }
        if m.boost != 0 {
            b.attack[i] = (b.attack[i] + m.boost).min(6);
            continue;
        }
        let mut j = a.target();
        if b.hp[j].hi == 0 {
            if j / 2 == i / 2 {
                continue;
            }
            j ^= 1;
        }
        if b.guard[j] != 0
            || (m.conditional && (pending & (1 << j) == 0 || !g.moves[cmds[j].index()].attack()))
        {
            continue;
        }
        let d = g.damage(t, &b, a.aim(j));
        if d.normal[0] == 0 || (m.accuracy < 100 && rng.draw(100) >= u32::from(m.accuracy)) {
            continue;
        }
        if m.fake {
            flinched |= 1 << j;
        }
        // One draw covers the 1/24 critical and all 16 damage rolls.
        let r = rng.draw(24 * 16) as usize;
        let rolls = if r < 16 { &d.crit } else { &d.normal };
        let dealt = rolls[r % 16].min(b.hp[j].hi);
        b.hp[j] = Band::point(b.hp[j].hi - dealt);
        if b.hp[j].hi == 0 {
            pending &= !(1 << j);
            // A last-enemy KO wins before recoil or Life Orb is applied.
            if j / 2 != i / 2 && b.hp[j ^ 1].hi == 0 {
                return b;
            }
        }
        let mut own = b.hp[i].hi;
        if m.num != 0 {
            let den = u32::from(m.den);
            let amount = ((u32::from(dealt) * u32::from(m.num) + den / 2) / den).max(1) as u16;
            own = if m.recoil {
                own.saturating_sub(amount)
            } else {
                own.saturating_add(amount).min(g.max[i])
            };
        }
        b.hp[i] = Band::point(own.saturating_sub(g.orb[i]));
        if b.hp[i].hi == 0 && b.hp[i ^ 1].hi == 0 {
            return b;
        }
    }
    for i in 0..4 {
        if b.hp[i].hi != 0 {
            b.hp[i] = b.hp[i].heal(Band::point(t.heal[i]), g.max[i]);
        } else {
            b.guard[i] = 0;
            b.attack[i] = 0;
        }
    }
    b
}

#[derive(Clone, Copy, Default)]
struct Arm {
    regret: f32,
    mass: f32,
}

#[derive(Clone, Default)]
struct StateHint {
    count: usize,
    value: f32,
    arms: [Vec<Arm>; 2],
}

#[derive(Clone, Default)]
pub(super) struct Guide {
    nodes: Vec<StateHint>,
    index: FxHashMap<u64, usize>,
    enabled: bool,
    rank: FxHashMap<u64, [Vec<usize>; 2]>,
    pub(super) rollouts: usize,
    pub(super) samples: usize,
}
fn actions(g: &Game, b: Board, ply: usize) -> &[Vec<Action>; 2] {
    if ply == 0 {
        &g.legal
    } else {
        &g.reduced[b.mask() as usize]
    }
}

impl Guide {
    pub(super) fn train(g: &Game, seed: u64, sims: usize, deadline: Instant) -> Self {
        let mut tree = Self {
            enabled: sims > 0,
            ..Self::default()
        };
        let mut rng = Rng(seed);
        for k in 0..sims {
            if k % 16 == 0 && (Instant::now() >= deadline || tree.nodes.len() >= MAX_CLUSTERS) {
                break;
            }
            tree.visit(g, &mut rng, g.root, 0, true);
            tree.rollouts += 1;
        }
        tree
    }

    #[inline]
    fn estimate(&self, g: &Game, b: Board, ply: usize) -> f32 {
        let m = b.mask();
        if m & 3 == 0 {
            return -1.;
        }
        if m & 12 == 0 {
            return 1.;
        }
        if let Some(&idx) = self.index.get(&cluster(g.max, b, ply)) {
            let h = &self.nodes[idx];
            let n = h.count as f32;
            return (h.value * n + leaf(g, b) * 2.) / (n + 2.);
        }
        leaf(g, b)
    }
    fn visit(&mut self, g: &Game, rng: &mut Rng, b: Board, ply: usize, descend: bool) {
        let m = b.mask();
        if m & 3 == 0 || m & 12 == 0 || ply >= g.turns.len() || self.nodes.len() >= MAX_CLUSTERS {
            return;
        }
        let a = actions(g, b, ply);
        if a.iter().any(Vec::is_empty) {
            return;
        }
        let key = cluster(g.max, b, ply);
        let index = *self.index.entry(key).or_insert_with(|| {
            let n = self.nodes.len();
            self.nodes.push(StateHint {
                arms: a.each_ref().map(|list| vec![Arm::default(); list.len()]),
                ..Default::default()
            });
            n
        });
        let node = &self.nodes[index];
        let count = node.count as f32 + 1.;
        let mut policy = [[0f32; MAX_ACTIONS]; 2];
        let mut sel = [0; 2];
        for s in 0..2 {
            let l = &node.arms[s];
            let sum = l.iter().map(|x| x.regret).sum::<f32>();
            let inv = if sum > 0. { sum.recip() } else { 0. };
            let uniform = 1. / l.len() as f32;
            let mut pick = rng.draw(1 << 24) as f32 / (1 << 24) as f32;
            for (i, x) in l.iter().enumerate() {
                let p = if sum > 0. {
                    if descend {
                        x.regret * inv
                    } else {
                        x.regret / sum
                    }
                } else {
                    uniform
                };
                policy[s][i] = p;
                if pick >= 0. {
                    sel[s] = i;
                    pick -= p;
                }
            }
            if descend && rng.draw(16) == 0 {
                sel[s] = rng.draw(l.len() as u32) as usize;
            }
        }
        let both = [a[0][sel[0]], a[1][sel[1]]];
        let next = descend.then(|| sampled_turn(g, b, ply, both, rng));
        if let Some(child) = next {
            self.visit(g, rng, child, ply + 1, true);
        }
        let mut means = [0.; 2];
        for s in 0..2 {
            let mut reward = [0f32; MAX_ACTIONS];
            for (i, &alt) in a[s].iter().enumerate() {
                let mut pair = both;
                pair[s] = alt;
                let y = match next {
                    Some(x) if i == sel[s] => x,
                    _ => sampled_turn(g, b, ply, pair, rng),
                };
                let v = self.estimate(g, y, ply + 1);
                reward[i] = v;
                means[s] += v * policy[s][i];
            }
            self.samples += a[s].len();
            let sign = if s == 0 { 1. } else { -1. };
            for (i, x) in self.nodes[index].arms[s].iter_mut().enumerate() {
                x.regret = (x.regret + sign * (reward[i] - means[s])).max(0.);
                x.mass += count * policy[s][i];
            }
        }
        let node = &mut self.nodes[index];
        node.count += 1;
        let value = (means[0] + means[1]) * 0.5;
        node.value += (value - node.value) * 2. / (count + 1.);
    }
    pub(super) fn mass(&self, g: &Game, b: Board, ply: usize, s: usize) -> Vec<f32> {
        let n = actions(g, b, ply)[s].len();
        if let Some(&idx) = self.index.get(&cluster(g.max, b, ply)) {
            let v = &self.nodes[idx].arms[s];
            let sum = v.iter().map(|x| x.mass).sum::<f32>();
            if sum > 0. {
                return v.iter().map(|x| x.mass / sum).collect();
            }
        }
        vec![1. / n as f32; n]
    }
}

impl Guide {
    pub(super) fn surface(&mut self, g: &Game, s: usize, deadline: Instant) -> Vec<f64> {
        let n = g.legal[1 - s].len();
        let mut mat = vec![0.5; g.legal[0].len() * g.legal[1].len()];
        if !self.enabled {
            return mat;
        }
        for (i, &a) in g.legal[0].iter().enumerate() {
            if Instant::now() >= deadline {
                break;
            }
            for (j, &b) in g.legal[1].iter().enumerate() {
                if j % 8 == 0 && Instant::now() >= deadline {
                    return mat;
                }
                // Integrate the two coarse projections of the one-turn
                // model. The midpoint only orders proposals. Estimates
                // below it need not be safe, and neither projection is
                // ever passed directly to the root witness.
                let estimate = |x: Board| 0.5 + 0.5 * f64::from(self.estimate(g, x, 1));
                let l = g.evaluate(0, g.root, 0, [a, b], u16::MAX, |x, p| p * estimate(x));
                let u = 1.
                    - g.evaluate(1, g.root, 0, [a, b], u16::MAX, |x, p| {
                        p * (1. - estimate(x))
                    });
                let v = 0.5 * (l + u);
                if s == 0 {
                    mat[i * n + j] = v;
                } else {
                    mat[j * n + i] = 1. - v;
                }
            }
        }
        mat
    }
}

impl Guide {
    // Local policy improvement on previously unseen HP buckets. No particular
    // rollout, mixture or action has to be found for the bounds to be valid.
    pub(super) fn order(&mut self, g: &Game, b: Board, ply: usize, s: usize) -> [Vec<usize>; 2] {
        let list = actions(g, b, ply);
        let fallback = || [s, s ^ 1].map(|who| (0..list[who].len()).collect::<Vec<_>>());
        if !self.enabled {
            return fallback();
        }
        let key = cluster(g.max, b, ply);
        if let Some(known) = self.rank.get(&key) {
            return known.clone();
        }
        let visits = self.index.get(&key).map_or(0, |&i| self.nodes[i].count);
        if visits < LOCAL_VISITS {
            let mut point = b;
            for h in &mut point.hp {
                *h = Band::point(h.lo + (h.hi - h.lo) / 2);
            }
            let mut rng = Rng(key.wrapping_mul(0x9e3779b97f4a7c15) | 1);
            for _ in visits..LOCAL_VISITS {
                self.visit(g, &mut rng, point, ply, false);
            }
        }
        let Some(&index) = self.index.get(&key) else {
            return fallback();
        };
        let out = [s, s ^ 1].map(|who| {
            let arms = &self.nodes[index].arms[who];
            let mut order = (0..arms.len()).collect::<Vec<_>>();
            order.sort_by(|&i, &j| arms[j].mass.total_cmp(&arms[i].mass));
            order
        });
        self.rank.insert(key, out.clone());
        out
    }
}
