//! Per-move native kernels for the fixed-order class in independent.rs.
//! Only represented branches contribute to the score.
use super::*;
use crate::context::{MoveSpecialKind as Kind, StatusId};
use crate::engine::{
    branch::{expand_branch_hp_dists, WorkingBranch},
    move_exec::execute_move_action,
    speed::effective_poke_speed,
};
use crate::state::{PendingQueuedAction as Action, PokemonState};
use smallvec::SmallVec;

#[derive(Clone, Copy, Default, Eq, PartialEq, Hash, Debug)]
struct Mon {
    hp: u16,
    boosts: [i8; 4],
    charge: i8,
}
impl Mon {
    fn read(p: &PokemonState) -> Self {
        if p.fainted {
            return Self::default();
        }
        Self {
            hp: p.hp,
            boosts: [p.boosts[1], p.boosts[2], p.boosts[3], p.boosts[5]],
            charge: p.charging_move_idx,
        }
    }
    fn write(self, p: &mut PokemonState) {
        p.hp = self.hp;
        let [d, a, r, h] = self.boosts;
        p.boosts = [0, d, a, r, 0, h, 0];
        p.charging_move_idx = if self.hp == 0 { -1 } else { self.charge };
        p.fainted = self.hp == 0;
    }
}
#[derive(Clone, Copy, Default, Eq, PartialEq, Hash, Debug)]
struct Board {
    mons: [Mon; 4],
    guards: [u8; 4],
}
impl Board {
    fn read(s: &State) -> Self {
        let p = |i: usize| &s.sides[i / 2].pokemon[i % 2];
        Self {
            mons: std::array::from_fn(|i| Mon::read(p(i))),
            guards: std::array::from_fn(|i| p(i).protect_streak),
        }
    }
    fn state(self, base: &State) -> State {
        let mut s = base.clone();
        self.fill(&mut s);
        s
    }
    fn fill(self, s: &mut State) {
        for (i, p) in s.sides.iter_mut().flat_map(|t| &mut t.pokemon).enumerate() {
            self.mons[i].write(p);
            p.protect_streak = self.guards[i];
        }
    }
}
#[derive(Clone, Copy)]
struct Part {
    b: Board,
    prob: f64,
    spent: u16,
}
#[derive(Clone, Copy, Hash, Eq, PartialEq)]
struct Key {
    mons: [Mon; 4],
    protect: u8,
    action: Action,
    pending: u8,
}
#[derive(Clone, Copy)]
struct MoveOutcome {
    mons: [Mon; 4],
    prob: f64,
}
const MAX_BRANCHES: usize = 65_536;
const MAX_OUTPUTS: usize = 1_000_000;
const MAX_KERNELS: usize = 100_000;

pub(super) struct Kernel {
    base: State,
    speeds: [i32; 4],
    moves: FxHashMap<Key, (usize, usize)>,
    outputs: Vec<MoveOutcome>,
    projected: FxHashMap<Board, Id>,
    work: State,
    side: usize,
    chip: (usize, u16),
    pub(super) calls: usize,
    buffer: Vec<Part>,
}
impl Kernel {
    pub(super) fn new(c: &StaticContext, s: &State, side: usize, chip: (usize, u16)) -> Self {
        Self {
            side,
            chip,
            buffer: vec![],
            base: s.clone(),
            speeds: std::array::from_fn(|i| effective_poke_speed(c, s, i / 2, i % 2)),
            moves: Default::default(),
            outputs: vec![],
            projected: Default::default(),
            work: s.clone(),
            calls: 0,
        }
    }
    fn at_capacity(&self, branches: usize) -> bool {
        branches >= MAX_BRANCHES
            || self.outputs.len() >= MAX_OUTPUTS
            || self.moves.len() >= MAX_KERNELS
    }
    pub(super) fn compiled(&self) -> usize {
        self.moves.len()
    }
    fn compile(
        &mut self,
        c: &StaticContext,
        k: Key,
        rest: &[Action],
        scratch: &mut TurnScratch,
    ) -> (usize, usize) {
        let mut t = WorkingBranch::from_root(
            Board {
                mons: k.mons,
                guards: [0; 4],
            }
            .state(&self.base),
            1.,
        );
        t.remaining_actions.extend_from_slice(rest);
        for i in 0..4 {
            if k.protect & (1 << i) != 0 {
                let z = &mut t.transient[i / 2].slots[i % 2];
                z.protecting = true;
                z.protect_kind = 1;
            }
        }
        scratch.clear();
        let r = execute_move_action(c, t, k.action, scratch);
        assert!(r.paused.is_empty());
        // Normalize against an upper bound including omitted native mass.
        let mut total = scratch.discarded_mass;
        let a = self.outputs.len();
        for o in r
            .active
            .into_iter()
            .chain(r.ended)
            .flat_map(expand_branch_hp_dists)
        {
            total = (total + o.prob).next_up();
            if o.state
                .sides
                .iter()
                .flat_map(|t| &t.pokemon)
                .any(|p| !p.fainted && p.status != StatusId::None)
            {
                continue;
            }
            self.outputs.push(MoveOutcome {
                prob: o.prob,
                mons: Board::read(&o.state).mons,
            });
        }
        for o in &mut self.outputs[a..] {
            o.prob = (o.prob / total.max(1.)).next_down().max(0.);
        }
        let span = (a, self.outputs.len());
        self.moves.insert(k, span);
        span
    }
    fn walk(
        &mut self,
        c: &StaticContext,
        p: Part,
        actions: &[Action],
        prev: &[u8; 4],
        scratch: &mut TurnScratch,
        out: &mut Vec<Part>,
    ) {
        if self.at_capacity(out.len()) {
            return;
        }
        let Some((a, rest)) = actions.split_first() else {
            out.push(p);
            return;
        };
        let i = 2 * a.side as usize + a.slot as usize;
        if p.b.mons[i].hp == 0 {
            self.walk(c, p, rest, prev, scratch, out);
            return;
        }
        if p.b.mons[0].hp | p.b.mons[1].hp == 0 || p.b.mons[2].hp | p.b.mons[3].hp == 0 {
            out.push(p);
            return;
        }
        let mut p = p;
        if p.b.mons[i].charge < 0 {
            p.spent |= 1 << (i * 4 + a.move_index as usize)
        }
        let atk = &c.sides[i / 2].team[i % 2].moves[a.move_index as usize];
        let kind = atk.special_kind;
        if kind == Kind::Protect {
            // All guard actions precede every attack; no one can have
            // fainted earlier in this bracket. The last action fails.
            if !rest.is_empty() {
                let chance = 1. / (3u32.pow(prev[i] as u32) as f64);
                let mut q = p;
                q.b.guards[i] = (prev[i] + 1).min(6);
                q.prob = (q.prob * chance).next_down();
                self.walk(c, q, rest, prev, scratch, out);
                if prev[i] == 0 {
                    return;
                }
                p.prob = (p.prob * (1. - chance)).next_down();
            }
            self.walk(c, p, rest, prev, scratch, out);
            return;
        }
        // The only move which reads the pending queue is conditional
        // priority. All status commands have already acted.
        let mut mask = 0;
        for (slot, streak) in p.b.guards.iter().enumerate() {
            if *streak > 0 {
                mask |= 1 << slot
            }
        }
        let pending = if kind == Kind::SuckerPunch {
            rest.iter().fold(0, |m, a| m | (1 << (2 * a.side + a.slot)))
        } else {
            0
        };
        // The native resolver redirects a dead enemy target to its partner.
        // Ally targets never redirect. Spread attacks keep both actual foes.
        let mut mons = p.b.mons;
        let mut targets = 1 << i;
        if let (Some(ts), Some(ti)) = (a.target_side, a.target_slot) {
            let t = (2 * ts + ti) as usize;
            targets |= 1
                << if mons[t].hp == 0 && t / 2 != i / 2 {
                    t ^ 1
                } else {
                    t
                };
        } else {
            targets |= 3 << ((1 - i / 2) * 2);
        }
        for d in 0..4 {
            if targets & (1 << d) == 0 && mons[d].hp > 0 {
                mons[d] = Mon {
                    hp: 1,
                    charge: -1,
                    ..Mon::default()
                }
            }
        }
        let hp = mons[i].hp;
        // The user cannot take damage from its own move. From 1 HP
        // the recorded gain is min(healing, max_hp - 1), sufficient to
        // recover min(hp + healing, max_hp) for every positive hp.
        mons[i].hp = 1;
        let k = Key {
            mons,
            action: *a,
            protect: mask & targets,
            pending,
        };
        self.calls += 1;
        let (lo, hi) = self
            .moves
            .get(&k)
            .copied()
            .unwrap_or_else(|| self.compile(c, k, rest, scratch));
        for j in lo..hi {
            let m = self.outputs[j];
            let mut q = p;
            for d in 0..4 {
                if targets & (1 << d) != 0 {
                    q.b.mons[d] = m.mons[d]
                }
            }
            q.b.mons[i].hp = hp
                .saturating_add(m.mons[i].hp - 1)
                .min(c.sides[i / 2].team[i % 2].max_hp);
            // Cap denotes every positive HP through cap, even when the
            // actual value happens to equal cap. Couple each individual hit
            // at the high end. If that end takes damage and lives, decline
            // the branch before another actor could observe a different KO.
            let (slot, cap) = self.chip;
            if p.b.mons[slot].hp == cap {
                let after = q.b.mons[slot].hp;
                if after != 0 && after != cap {
                    continue;
                }
                if after == 0 && atk.drain_num > 0 && self.side == i / 2 {
                    // Draining is always the last move. Ignore our gain.
                    // An adversary keeps the high-end gain. Its actual gain
                    // cannot exceed that amount. Admission checks the HP axis.
                    q.b.mons[i].hp = hp;
                }
            }
            q.prob = (q.prob * m.prob).next_down();
            if q.prob <= 1.0e-12 {
                continue;
            }
            self.walk(c, q, rest, prev, scratch, out)
        }
    }
    fn step(
        &mut self,
        c: &StaticContext,
        s: &State,
        act: [&SideAction; 2],
        scratch: &mut TurnScratch,
        out: &mut Vec<Part>,
    ) {
        let b = Board::read(s);
        let mut actions = SmallVec::<[Action; 4]>::new();
        for (side, acts) in act.into_iter().enumerate() {
            for &a in acts {
                if let SlotAction::Move {
                    slot,
                    move_index,
                    mega,
                    target_side,
                    target_slot,
                } = a
                {
                    let m = &c.sides[side].team[slot as usize].moves[move_index as usize];
                    actions.push(Action {
                        side: side as u8,
                        slot,
                        move_index,
                        mega,
                        target_side,
                        target_slot,
                        speed: self.speeds[side * 2 + slot as usize],
                        sub_order: 1,
                        priority: m.priority,
                    })
                }
            }
        }
        actions.sort_unstable_by_key(|a| std::cmp::Reverse((a.priority, a.speed)));
        self.walk(
            c,
            Part {
                b: Board {
                    mons: b.mons,
                    guards: [0; 4],
                },
                prob: 1.,
                spent: 0,
            },
            &actions,
            &b.guards,
            scratch,
            out,
        );
    }
}

impl Search<'_> {
    pub(super) fn compose_turn(&mut self, s: &State, a: &SideAction, b: &SideAction, root: bool) {
        let mut k = self.kernel.take().unwrap();
        let mut out = std::mem::take(&mut k.buffer);
        out.clear();
        k.step(self.ctx, s, [a, b], &mut self.scratch, &mut out);
        #[cfg(test)]
        tests::compare(self.ctx, s, [a, b], &k, &out);
        let total = out.iter().fold(0f64, |v, p| (v + p.prob).next_up()).max(1.);
        for p in &out {
            let l = p.b.mons[0].hp | p.b.mons[1].hp == 0;
            let r = p.b.mons[2].hp | p.b.mons[3].hp == 0;
            // Simultaneous fainting is outside admission. Decline it.
            if l && r {
                continue;
            }
            let (next, spent) = if l || r {
                (
                    if l == (self.policy.side == 1) {
                        WIN
                    } else {
                        UNKNOWN
                    },
                    0,
                )
            } else {
                // Keep/defer is specific to this turn. Cache only the
                // admitted board after HP projection and before PP costs.
                p.b.fill(&mut k.work);
                if !self.policy.keep(&k.work, root) {
                    continue;
                }
                let (slot, cap) = k.chip;
                let y = &mut k.work.sides[slot / 2].pokemon[slot % 2];
                if !y.fainted && y.hp < cap {
                    y.hp = cap;
                }
                self.project(&mut k.work);
                let normalized = Board::read(&k.work);
                let next = *k
                    .projected
                    .entry(normalized)
                    .or_insert_with(|| self.intern_prepared(k.work.clone(), false));
                (next, p.spent & self.significant)
            };
            if self.edges.len() >= MAX_ENTRIES {
                self.stats.stop = Some("capacity");
                break;
            }
            if next != UNKNOWN {
                self.edges.push(Edge {
                    prob: (p.prob / total).next_down().max(0.),
                    next,
                    spent,
                })
            }
        }
        if k.at_capacity(out.len()) {
            self.stats.stop = Some("capacity");
        }
        k.buffer = out;
        self.kernel = Some(k)
    }
}

#[cfg(test)]
mod tests;
