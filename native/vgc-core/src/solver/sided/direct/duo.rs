//! Lower proof for the two surviving allies against one enemy.
//!
//! Grant the lone attacker free recoil and an idle action. Our team only
//! attacks the opponent or uses Protect. Without healing, boosts, ally-down
//! bonuses on our side, or HP triggers, a larger friendly live set with
//! more HP can implement the policy of a smaller set. Give extra allies a
//! cost-free attack. If the enemy aims at an extra ally, redirect it to the
//! only ally in the comparison game. A common attack either ends the game
//! or inflicts the same recoil whenever the enemy survives on both boards.
//! The solo pays no cost on either target. The enemy can therefore be
//! rounded up and both allies down after each complete turn.
//!
//! The actual opposing command is selected before seeing our action.
//! Every reply has a single representative for the entire matrix, including
//! after our own recoil can change which target is hit.
use super::{
    model::{Action, Band, Board, Cmd, Game},
    race::Race,
    safe, Instant, MatrixScratch,
};
use rustc_hash::FxHashMap;

const LIMIT: usize = 1 << 17;

struct Plan {
    attacks: Vec<Action>,
    replies: Vec<Action>,
}

fn covers(g: &Game, b: &Board, a: Cmd, c: Cmd, first: usize) -> bool {
    if a == c {
        return true;
    }
    let (m, n) = (g.moves[a.index()], g.moves[c.index()]);
    if !m.attack() || !n.attack() {
        return false;
    }
    if c.target() / 2 == c.user() / 2 {
        return true;
    }
    let t = &g.turns[0];
    if a.target() != c.target() || t.rank[a.index()] != t.rank[c.index()] || m.accuracy < n.accuracy
    {
        return false;
    }
    (first..first + 2).all(|i| {
        let x = g.damage(t, b, a.aim(i));
        let y = g.damage(t, b, c.aim(i));
        x.normal.iter().zip(y.normal).all(|(&u, v)| u >= v)
            && x.crit.iter().zip(y.crit).all(|(&u, v)| u >= v)
    })
}

fn plan(g: &Game, side: usize, enemy: usize) -> Option<Plan> {
    let first = 2 * side;
    let mask = (3 << first) | (1 << enemy);
    let mut b = g.root;
    b.hp[enemy ^ 1] = Band::default();
    let mut options: [Vec<Cmd>; 2] = Default::default();
    for (slot, cmds) in options.iter_mut().enumerate() {
        let i = first + slot;
        if g.orb[i] != 0 {
            return None;
        }
        for k in 4 * i..4 * i + 4 {
            let m = g.moves[k];
            if m.initial_pp == 0 {
                continue;
            }
            if m.respects {
                return None;
            }
            if m.guard {
                cmds.push(Cmd((k * 4 + i) as u8));
            } else if m.attack() && !m.fake {
                let a = Cmd((k * 4 + enemy) as u8);
                if g.damage(&g.turns[0], &b, a).normal[0] != 0 {
                    cmds.push(a);
                }
            }
        }
        // This also supplies the extra ally's neutral action in a coupling.
        if !g.reduced[mask][side].iter().any(|pair| {
            let a = pair[slot];
            let m = g.moves[a.index()];
            a.target() == enemy
                && m.attack()
                && !m.fake
                && !m.recoil
                && usize::from(m.initial_pp) >= g.turns.len()
        }) {
            return None;
        }
    }
    let mut attacks = Vec::new();
    for &a in &options[0] {
        for &c in &options[1] {
            let row = [a, c];
            if !row.iter().any(|a| g.moves[a.index()].attack()) {
                continue;
            }
            if g.reduced[mask][side].contains(&row) {
                attacks.push(row);
            }
        }
    }
    if attacks.is_empty() {
        return None;
    }
    // An attack on a vacant ally never redirects. Its priority is
    // immaterial since no conditional moves or all-Protect rows remain.
    let idle = g.reduced[mask][1 - side].iter().copied().find(|a| {
        let cmd = a[enemy % 2];
        cmd.target() == enemy ^ 1 && g.moves[cmd.index()].attack()
    })?;
    let mut replies = Vec::<Action>::new();
    let e = enemy % 2;
    for &pair in &g.reduced[mask][1 - side] {
        if pair[e].target() == enemy ^ 1 {
            continue;
        }
        if replies.iter().any(|a| covers(g, &b, a[e], pair[e], first)) {
            continue;
        }
        replies.retain(|a| !covers(g, &b, pair[e], a[e], first));
        replies.push(pair);
    }
    replies.push(idle);
    if attacks.len() > 16 || replies.len() > 12 {
        return None;
    }
    Some(Plan { attacks, replies })
}

pub(super) struct Duo {
    game: Option<Game>,
    side: usize,
    plans: [Option<Plan>; 2],
    memo: FxHashMap<u64, f64>,
}

impl Duo {
    pub(super) fn new(g: &Game, side: usize) -> Self {
        let mut out = Self {
            game: None,
            side,
            plans: [None, None],
            memo: Default::default(),
        };
        if g.turns.is_empty()
            || g.turns.len() > 16
            || g.max.iter().any(|&hp| hp > 512)
            || g.turns
                .iter()
                .any(|t| t.heal != [0; 4] || t.rank != g.turns[0].rank || t.grassy != 0)
            || g.moves
                .iter()
                .any(|m| m.conditional || m.boost != 0 || (!m.recoil && m.num != 0))
        {
            return out;
        }
        let mut generous = g.clone();
        for i in (1 - side) * 2..(1 - side) * 2 + 2 {
            generous.orb[i] = 0;
            for m in &mut generous.moves[4 * i..4 * i + 4] {
                m.recoil = false;
                m.num = 0;
            }
        }
        out.plans = std::array::from_fn(|i| plan(&generous, side, 2 * (1 - side) + i));
        if out.plans.iter().any(Option::is_some) {
            out.game = Some(generous);
        }
        out
    }

    pub(super) fn score(
        &mut self,
        b: Board,
        ply: usize,
        race: &Race,
        lp: &mut MatrixScratch,
        deadline: Instant,
    ) -> f64 {
        let Some(g) = &self.game else {
            return 0.;
        };
        let enemies = b.mask() & (3 << (2 * (1 - self.side)));
        if !enemies.is_power_of_two()
            || b.mask().count_ones() != 3
            || ply == 0
            || ply >= g.turns.len()
            || (0..4).any(|i| {
                let h = b.hp[i];
                h.lo > h.hi
                    || h.hi > g.max[i]
                    || (h.hi > 0
                        && (h.lo == 0 || b.guard[i] > 6 || b.attack[i] != g.root.attack[i]))
            })
        {
            return 0.;
        }
        let foe = enemies.trailing_zeros() as usize;
        let Some(plan) = &self.plans[foe % 2] else {
            return 0.;
        };
        let mut search = Search {
            g,
            side: self.side,
            foe,
            plan,
            memo: &mut self.memo,
            race,
            lp,
            deadline,
            stopped: false,
            visits: 0,
        };
        search.value(b, ply)
    }
}

struct Search<'a> {
    g: &'a Game,
    side: usize,
    foe: usize,
    plan: &'a Plan,
    memo: &'a mut FxHashMap<u64, f64>,
    race: &'a Race,
    lp: &'a mut MatrixScratch,
    deadline: Instant,
    stopped: bool,
    visits: usize,
}

impl Search<'_> {
    fn value(&mut self, mut b: Board, ply: usize) -> f64 {
        let g = self.g;
        if self.stopped || ply >= g.turns.len() {
            return 0.;
        }
        let (i, j) = (2 * self.side, self.foe);
        if b.mask().count_ones() == 2 {
            return self.race.score(b, ply);
        }
        const GRID: u16 = 4;
        for k in [i, i + 1] {
            b.hp[k] = Band::point((b.hp[k].lo / GRID * GRID).max(1));
        }
        b.hp[j] = Band::point((b.hp[j].hi.div_ceil(GRID) * GRID).min(g.max[j]));
        // With no consecutive friendly Protects, only freshness matters.
        // The opponent can imitate a longer streak by mixing the first
        // repeat attempt with the harmless idle command. The success mass
        // can only decrease with streak length.
        for a in &mut b.guard {
            *a = (*a).min(1);
        }
        let key = u64::from(b.hp[i].lo)
            | (u64::from(b.hp[i + 1].lo) << 10)
            | (u64::from(b.hp[j].hi) << 20)
            | (u64::from(b.guard[i]) << 30)
            | (u64::from(b.guard[i + 1]) << 31)
            | (u64::from(b.guard[j]) << 32)
            | ((j as u64) << 33)
            | ((ply as u64) << 35);
        if let Some(&v) = self.memo.get(&key) {
            return v;
        }
        self.visits += 1;
        if self.memo.len() >= LIMIT || (self.visits % 32 == 1 && Instant::now() >= self.deadline) {
            self.stopped = true;
            return 0.;
        }
        let p = self.plan;
        let n = p.replies.len();
        let mut matrix = [0.; 16 * 12];
        let mut length = 0;
        for &row in &p.attacks {
            if row.iter().any(|&a| {
                let m = g.moves[a.index()];
                usize::from(m.initial_pp) <= ply || (m.guard && b.guard[a.user()] != 0)
            }) {
                continue;
            }
            for &reply in &p.replies {
                let pair = if self.side == 0 {
                    [row, reply]
                } else {
                    [reply, row]
                };
                matrix[length] = g.evaluate(self.side, b, ply, pair, u16::MAX, |child, prob| {
                    (prob * self.value(child, ply + 1)).next_down().max(0.)
                });
                if self.stopped {
                    return 0.;
                }
                length += 1;
            }
        }
        let v = if length == 0 {
            0.
        } else {
            safe(&matrix[..length], n, self.lp)
        };
        self.memo.insert(key, v);
        v
    }
}

#[cfg(test)]
#[path = "duo_tests.rs"]
mod tests;
