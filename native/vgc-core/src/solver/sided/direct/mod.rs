//! Fixed slots, no reserves. Direct damage, boosts, Protect and two known
//! timers. The lower proof may choose any subset of *our* available actions.
//! Even the coarsest cut has to account for all adversarial responses.
mod admission;
#[cfg(test)]
mod audit;
mod continuation;
mod duel;
#[cfg(test)]
mod duelcompare;
mod exchange;
mod finish;
mod guide;
mod mixture;
mod model;
mod replies;
mod root;
mod target;
pub(super) use exchange::Exchange;
pub(super) use target::Target;
mod turn;

use super::{Certificate, Stats};
use crate::{
    context::{MoveCategory, MoveSpecialKind, StaticContext},
    solver::matrix::MatrixScratch,
    state::PersistentState as State,
};
use mixture::safe;
use model::{Board, Game};
use rustc_hash::FxHashMap;
use std::time::{Duration, Instant};

const MAX_STATES: usize = 1 << 20;
const MIN_MASS: f64 = 1. / 64.;
const MIN_GAIN: f64 = 0.1 / 32.;

// A member with an ordinary attack initially at h PP can always act
// without Struggle for h turns. On our side only propose moves that must
// still have PP, even under repeated use. All initially available opponent
// moves are granted at every turn, apart from first-turn-only Fake Out.
fn horizon(ctx: &StaticContext, s: &State, depth: u8) -> Option<u8> {
    let mut limit = depth.min(16);
    for (team, side) in ctx.sides.iter().zip(&s.sides) {
        for (p, member) in team.team.iter().zip(&side.pokemon) {
            let mut attack = 0;
            for (m, &pp) in p.moves.iter().zip(&member.pp) {
                if pp == 0
                    || matches!(
                        m.special_kind,
                        MoveSpecialKind::Protect | MoveSpecialKind::FakeOut
                    )
                {
                    continue;
                }
                if m.category == MoveCategory::Physical
                    && m.special_kind != MoveSpecialKind::SuckerPunch
                {
                    attack = attack.max(pp);
                }
            }
            limit = limit.min(attack);
        }
    }
    (limit >= 3 && super::admission::can_factor(ctx, s, limit) && admission::supported(ctx, s))
        .then_some(limit)
}

struct Solver<'a> {
    g: &'a Game,
    side: usize,
    guide: guide::Guide,
    replies: replies::Tables,
    hints: bool,
    finisher: finish::Finish,
    lp: MatrixScratch,
    stats: Stats,
    deadline: Instant,
    target: Option<std::sync::Arc<Target>>,
    last_check: Instant,
    ended: bool,
    // Full keys include every HP endpoint. The stored effort is only a hint
    // about whether it would be worthwhile to revisit a certified lower bound.
    memo: FxHashMap<(Board, usize), (f64, f64)>,
    learned: FxHashMap<u64, continuation::Hint>,
    depth: usize,
    pp: [u8; 17],
    duel: duel::Duel,
    broad: bool,
    full_limit: usize,
    reduced_limit: usize,
    reply_group: u16,
}

impl Solver<'_> {
    // A deeper sweep can revisit an existing board as soon as more
    // effort is available. This ratio is never used to scale a score.
    fn reusable(&self, stored: f64, requested: f64) -> bool {
        stored >= requested * if self.broad { 1.0 } else { 0.4 }
    }

    fn stopped(&mut self) -> bool {
        if !self.ended && self.memo.len() >= MAX_STATES {
            self.stats.stop = Some("capacity");
            self.ended = true;
        }
        self.ended |=
            Instant::now() >= self.deadline || self.target.as_ref().is_some_and(|t| t.reached());
        self.ended
    }

    #[inline]
    fn finish_score(&mut self, b: Board, ply: usize, s: usize) -> f64 {
        self.stats.finishing_calls += 1;
        self.finisher.score(self.g, b, ply, s)
    }

    fn value(&mut self, b: Board, ply: usize, reach: f64) -> f64 {
        let mask = b.mask();
        let count = mask.count_ones();
        if ply >= self.depth || self.ended || (count == 4 && ply >= self.full_limit) {
            return 0.;
        }
        if count == 2 {
            return self
                .duel
                .score(b, ply, &mut self.lp, self.deadline, &mut self.ended);
        }
        if let Some(&(v, r)) = self.memo.get(&(b, ply)) {
            if self.reusable(r, reach) || v >= 0.9999 {
                self.stats.hits += 1;
                return v;
            }
        }
        let both = 3 << (self.side * 2);
        let mut low = 0.;
        if count == 3 {
            let duo = mask & both == both;
            if duo {
                low = self.finish_score(b, ply, self.side);
                if low >= 0.95 {
                    return low;
                }
            }
            if reach < MIN_MASS || ply >= self.reduced_limit || ply + 1 >= self.depth {
                return low;
            }
            if !duo && self.finish_score(b, ply, self.side ^ 1) >= 0.99 {
                return 0.;
            }
        } else if reach < MIN_MASS {
            return 0.;
        }
        if self.stats.policy_calls % 128 == 0 && self.stopped() {
            return low;
        }
        let val = self.node(b, ply, reach).max(low);
        let entry = self.memo.entry((b, ply)).or_default();
        entry.1 = entry.1.max(reach);
        entry.0 = entry.0.max(val);
        entry.0
    }

    fn node(&mut self, b: Board, ply: usize, reach: f64) -> f64 {
        let t = Instant::now();
        let s = self.side;
        let own = &self.g.reduced[b.mask() as usize][s];
        let [mut rows, mut cols] = self.guide.order(self.g, b, ply, s);
        // A partner must still submit an action when none of its hits
        // are effective. In particular the command can affect priority,
        // redirection and Sucker Punch. Do not replace a live slot by PASS.
        let useful = |a: model::Cmd| {
            !self.g.moves[a.index()].attack()
                || (a.target() / 2 != s && self.g.damage(&self.g.turns[ply], &b, a).normal[0] > 0)
        };
        let mut forced = [true; 2];
        for pair in own {
            for (slot, &a) in pair.iter().enumerate() {
                if forced[slot] && usize::from(self.pp[a.index()]) > ply && useful(a) {
                    forced[slot] = false;
                }
            }
            if forced == [false; 2] {
                break;
            }
        }
        rows.retain(|&i| {
            own[i].iter().all(|&a| {
                if usize::from(self.pp[a.index()]) <= ply {
                    return false;
                }
                !self.hints || useful(a) || (forced[a.user() % 2] && a.target() / 2 != s)
            })
        });
        if self.hints {
            rows.truncate(if b.mask().count_ones() == 3 || ply == 1 {
                24
            } else {
                12
            });
        }
        let key = guide::cluster(self.g.max, b, ply);
        if let Some(h) = self.learned.get(&key) {
            h.reorder(&mut rows, &mut cols, !self.broad && ply >= self.full_limit);
        }
        self.stats.policy_calls += 1;
        self.stats.policy_time += t.elapsed();
        if rows.is_empty() || cols.is_empty() {
            return 0.;
        }
        self.certify_node(b, ply, reach, &rows, &cols, key)
    }
}

#[cfg(test)]
pub(super) fn run(
    ctx: &StaticContext,
    s: &State,
    side: usize,
    depth: u8,
    budget: Duration,
    started: Instant,
    rollouts: u32,
    seed: u32,
) -> Option<Certificate> {
    run_with_workers(
        ctx, s, side, depth, budget, started, rollouts, seed, false, None,
    )
}

pub(super) fn run_with_workers(
    ctx: &StaticContext,
    s: &State,
    side: usize,
    depth: u8,
    budget: Duration,
    started: Instant,
    rollouts: u32,
    seed: u32,
    parallel: bool,
    exchange: Option<Exchange>,
) -> Option<Certificate> {
    let depth = horizon(ctx, s, depth)?;
    let deadline = started.checked_add(budget)?;
    let pp = std::array::from_fn(|i| {
        if i == 16 {
            u8::MAX
        } else {
            s.sides[i / 8].pokemon[i / 4 % 2].pp[i % 4]
        }
    });
    let g = Game::compile(ctx, s, depth);
    let seed = 0x243f_6a88_85a3_08d3 + 2 * u64::from(seed);
    let g = &g;
    let pages = duel::Pages::new(depth as usize);
    let t = Instant::now();
    let guide = guide::Guide::train(g, seed, rollouts as usize, deadline);
    let training_time = t.elapsed();
    let target = exchange.as_ref().and_then(|e| e.target.clone());
    let create = |guide: guide::Guide| Solver {
        stats: Stats {
            direct: true,
            adaptive: true,
            compact: true,
            factored: true,
            relaxed_reply_pp: true,
            horizon: depth,
            ..Default::default()
        },
        g,
        side,
        deadline,
        target: target.clone(),
        last_check: started,
        guide,
        hints: rollouts != 0,
        pp,
        depth: depth as usize,
        ended: false,
        broad: false,
        full_limit: 3,
        reduced_limit: 5,
        reply_group: u16::MAX,
        lp: Default::default(),
        replies: Default::default(),
        memo: Default::default(),
        learned: Default::default(),
        finisher: finish::Finish::new(g),
        duel: duel::Duel::shared(g, side, &pp, 4, depth as usize, pages.clone()),
    };
    let (mut stats, rows, scores) = std::thread::scope(|scope| {
        // Each worker owns its rollout tables and multiplayer proofs.
        // Both use the same orientation, PP and horizon for the shared duels.
        let (assistant, handle) = if parallel {
            let mut copy = guide.clone();
            copy.samples = 0;
            let (a, h) = root::Partner::attach(scope, || create(copy));
            (Some(a), Some(h))
        } else {
            (None, None)
        };
        let mut solver = create(guide);
        solver.stats.policy_time = training_time;
        solver.stats.rollouts = solver.guide.rollouts;
        let (rows, scores) = solver.search(assistant, exchange);
        let mut stats = solver.finish_stats();
        if let Some(h) = handle {
            let peer = h.join().expect("direct proof worker failed");
            stats.policy_calls += peer.policy_calls;
            stats.policy_time += peer.policy_time;
            stats.policy_samples += peer.policy_samples;
            stats.duels += peer.duels;
            stats.states += peer.states;
            stats.values += peer.values;
            stats.transitions += peer.transitions;
            stats.hits += peer.hits;
            stats.solves += peer.solves;
            stats.finishing_calls += peer.finishing_calls;
            stats.stop = stats.stop.or(peer.stop);
        }
        (stats, rows, scores)
    });
    stats.search_time = started.elapsed();
    if stats.stop.is_none() && stats.search_time >= budget {
        stats.stop = Some("time");
    }
    Some(Certificate {
        rows,
        scores,
        stats,
    })
}

impl Solver<'_> {
    fn finish_stats(self) -> Stats {
        let mut stats = self.stats;
        stats.states = self.memo.len() + self.duel.evals;
        stats.values = stats.states;
        stats.duels = self.duel.evals;
        stats.hits += self.duel.hits;
        stats.transitions += self.duel.moves;
        stats.policy_samples = self.guide.samples;
        if self.ended && stats.stop.is_none() {
            stats.stop = Some("time");
        }
        stats
    }
}

#[cfg(test)]
mod finish_tests;
#[cfg(test)]
mod regression;
#[cfg(test)]
mod reply_tests;
#[cfg(test)]
mod tests;
