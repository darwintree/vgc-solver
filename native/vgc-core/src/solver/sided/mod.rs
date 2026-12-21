//! Finite-horizon lower certificates for either player's win-plus-half-draw score.
//! Only the proposing side is restricted (L8). The opponent has every legal
//! command, including empty and allied targets. All cutoffs give the proposer 0.
mod admission;
pub mod approx;
mod direct;
mod fixed_response;
mod general;
mod independent;
mod kernel;
use kernel::Kernel;
mod policy;
mod restriction;
mod turn_cache;
mod witness;
use turn_cache::TurnCache;
use witness::guarantee;
pub use witness::{upper_and_width, verify_pair, Witness, WEIGHT_SCALE};

use crate::{
    context::StaticContext,
    engine::{check_admission, legal_side_actions, step_battle, terminal_utility},
    solver::{
        matrix::{solve_zero_sum_matrix, MatrixScratch},
        signatures::MonotoneAnalyzer,
    },
    state::{BattlePhase, PersistentState as State, SideAction, SlotAction, TurnScratch},
};
use policy::Policy;
use rustc_hash::FxHashMap;
use std::{
    rc::Rc,
    time::{Duration, Instant},
};

type Pp = [u8; 16];
type Id = u32;
const UNKNOWN: Id = 0;
const WIN: Id = 1;
const DRAW: Id = 2;
const FIRST: Id = 3;
const MAX_STATES: usize = 90_000;
const MAX_VALUES: usize = 6_500_000;

// The live mask only needs PP below the root horizon. Pack them without
// collisions. If the key would overflow, retain actual PP in the state.
struct Memo {
    slots: Vec<(u64, f64)>,
    writes: usize,
    shift: u32,
}

impl Memo {
    fn index(&self, key: u64) -> usize {
        (key.wrapping_mul(0x9e3779b97f4a7c15) >> self.shift) as usize
    }
    fn get(&self, key: u64) -> Option<f64> {
        let (stored, value) = *self.slots.get(self.index(key))?;
        (stored == key).then_some(value)
    }
    fn set(&mut self, key: u64, value: f64) {
        if self.slots.is_empty() {
            self.slots.resize(1 << (64 - self.shift), (0, 0.));
        }
        let index = self.index(key);
        self.slots[index] = (key, value);
        self.writes += 1;
    }
}

const MAX_ENTRIES: usize = 12_000_000;

pub struct Certificate {
    pub rows: Vec<usize>,
    pub scores: Vec<Vec<f64>>,
    pub stats: Stats,
}

#[derive(Default)]
pub struct Stats {
    pub direct: bool,
    pub grid: bool,
    pub approximate: bool,
    pub approximate_contract: bool,
    pub approx_estimate: Option<f64>,
    pub approx_lower: Option<f64>,
    pub approx_upper: Option<f64>,
    pub approx_width: Option<f64>,
    pub approx_epsilon: Option<f64>,
    pub approx_delta: Option<f64>,
    pub approx_samples: usize,
    pub approx_attempted_samples: usize,
    pub approx_statistical_radius: Option<f64>,
    pub approx_base_lower: Option<f64>,
    pub approx_base_upper: Option<f64>,
    pub approx_observed_cells: usize,
    pub approx_censored: usize,
    pub approx_model_residual: Option<f64>,
    /// Empirical root-response diagnostics. They are never promoted to a
    /// full-game contract without independent continuation best responses.
    pub approx_p1_response_lower: Option<f64>,
    pub approx_p1_response_upper: Option<f64>,
    pub approx_p2_response_lower: Option<f64>,
    pub approx_p2_response_upper: Option<f64>,
    /// Restricted root-only response estimates. These remain informational.
    pub approx_p1_restricted_response_lower: Option<f64>,
    pub approx_p1_restricted_response_upper: Option<f64>,
    pub approx_p2_restricted_response_lower: Option<f64>,
    pub approx_p2_restricted_response_upper: Option<f64>,
    /// Full-game response evidence is true only after every continuation is
    /// expanded and the deterministic response graph is complete.
    pub approx_p1_response_complete: bool,
    pub approx_p2_response_complete: bool,
    pub approx_p1_response_unexpanded_continuations: usize,
    pub approx_p2_response_unexpanded_continuations: usize,
    /// Continuation-policy metadata. A zero stride and a width of one mean
    /// that the rollout uses the frozen state-conditioned policy directly.
    /// These fields describe the policy used by the observation stream,
    /// while response completeness remains a separate contract field.
    pub approx_continuation_search: bool,
    pub approx_continuation_phase_stride: u8,
    pub approx_continuation_min_width: u8,
    pub approx_continuation_max_width: u8,
    pub approx_p1_exploitability_upper: Option<f64>,
    pub approx_p2_exploitability_upper: Option<f64>,
    pub direct_pool: usize,
    pub horizon: u8,
    pub rollouts: usize,
    pub policy_samples: usize,
    pub duels: usize,
    pub refinements: usize,
    pub shared_prices: bool,
    pub sensitivity_calls: usize,
    pub sensitivity_time: Duration,
    pub finishing_calls: usize,
    pub finishing_time: Duration,
    pub adaptive: bool,
    pub factored: bool,
    pub compact: bool,
    pub move_calls: usize,
    pub move_kernels: usize,
    pub priority_race: bool,
    pub relaxed_reply_pp: bool,
    pub critical_resources: usize,
    pub finished_depth: u8,
    pub states: usize,
    pub values: usize,
    pub transitions: usize,
    pub turn_hits: usize,
    pub hits: usize,
    pub projections: usize,
    pub solves: usize,
    pub policy_calls: usize,
    pub policy_time: Duration,
    pub search_time: Duration,
    pub stop: Option<&'static str>,
}

fn read_pp(s: &State) -> Pp {
    let mut pp = [0; 16];
    for (i, p) in s.sides.iter().flat_map(|t| &t.pokemon).enumerate() {
        if !p.fainted {
            pp[i * 4..i * 4 + 4].copy_from_slice(&p.pp);
        }
    }
    pp
}

fn write_pp(s: &mut State, pp: &Pp) {
    for (i, p) in s.sides.iter_mut().flat_map(|t| &mut t.pokemon).enumerate() {
        if !p.fainted {
            p.pp.copy_from_slice(&pp[i * 4..i * 4 + 4]);
        }
    }
}

fn debit(s: &State, initial: &Pp) -> u16 {
    let mut bits = 0;
    for (i, p) in s.sides.iter().flat_map(|t| &t.pokemon).enumerate() {
        if p.fainted {
            continue;
        }
        for (j, &v) in p.pp.iter().enumerate() {
            let index = i * 4 + j;
            if initial[index] != v {
                assert_eq!(v.checked_add(1), Some(initial[index]));
                assert_eq!(bits & (15 << (i * 4)), 0);
                bits |= 1 << index;
            }
        }
    }
    bits
}

fn required(s: &State, side: usize, a: &SideAction) -> u16 {
    let mut mask = 0;
    for action in a {
        if let SlotAction::Move {
            slot, move_index, ..
        } = *action
        {
            let i = slot as usize;
            if s.sides[side].pokemon[i].charging_move_idx < 0 {
                assert!(move_index >= 0);
                mask |= 1 << (8 * side + 4 * i + move_index as usize);
            }
        }
    }
    mask
}

#[derive(Clone, Copy, PartialEq)]
struct Edge {
    next: Id,
    spent: u16,
    prob: f64,
}

#[derive(Clone, Copy, Default)]
struct Span {
    start: u32,
    len: u32,
}

struct Table {
    rows: Vec<usize>,
    own: Vec<u16>,
    replies: Vec<u16>,
    // Column-major. The root always retains the full native reply order.
    cells: Vec<Span>,
}

impl Table {
    // Missing mass has score zero. For every assignment of continuation
    // scores in [0,1], a response with less mass at each (child, cost)
    // is at least as adverse. Compare only identical PP eligibility masks.
    fn reduce_reply(&mut self, edges: &[Edge], mask: u16) {
        let width = self.rows.len();
        let slice = |s: Span| &edges[s.start as usize..(s.start + s.len) as usize];
        let below = |a: Span, b: Span| {
            let (lo, hi) = (slice(a), slice(b));
            if lo.is_empty() {
                return true;
            }
            if hi.is_empty() {
                return false;
            }
            // At most MAX_ENTRIES dyadic terms each at most 2^24 units.
            if hi[0].next == WIN && lo.iter().map(|e| e.prob).sum::<f64>() <= hi[0].prob {
                return true;
            }
            if lo.len() > hi.len() {
                return false;
            }
            let mut k = 0;
            for e in lo {
                while k < hi.len() && (hi[k].next, hi[k].spent) < (e.next, e.spent) {
                    k += 1
                }
                if k == hi.len()
                    || hi[k].next != e.next
                    || hi[k].spent != e.spent
                    || hi[k].prob < e.prob
                {
                    return false;
                }
            }
            true
        };
        let mut k = 0;
        while k < self.replies.len() {
            let base = self.replies.len() * width;
            if self.replies[k] == mask {
                if (0..width).all(|i| below(self.cells[k * width + i], self.cells[base + i])) {
                    self.cells.truncate(base);
                    return;
                }
                if (0..width).all(|i| below(self.cells[base + i], self.cells[k * width + i])) {
                    self.replies.swap_remove(k);
                    self.cells.copy_within(base - width..base, k * width);
                    self.cells.copy_within(base.., base - width);
                    self.cells.truncate(base);
                    continue;
                }
            }
            k += 1;
        }
        self.replies.push(mask)
    }
}

struct Node {
    state: Rc<State>,
    table: Option<Rc<Table>>,
    fainted: u8,
    horizon: u8,
}

struct Search<'a> {
    ctx: &'a StaticContext,
    policy: Policy,
    analyzer: MonotoneAnalyzer,
    scratch: TurnScratch,
    lp: MatrixScratch,
    ids: FxHashMap<Rc<State>, Id>,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    values: Memo,
    turns: Option<TurnCache>,
    kernel: Option<Kernel>,
    initial: Pp,
    significant: u16,
    cells: usize,
    stats: Stats,
    started: Instant,
    budget: Duration,
}

impl Search<'_> {
    fn stopped(&mut self) -> bool {
        if self.stats.stop.is_none() {
            self.stats.stop = if self.started.elapsed() >= self.budget {
                Some("time")
            } else if self.nodes.len() >= MAX_STATES
                || self.values.writes >= MAX_VALUES
                || self.cells >= MAX_ENTRIES
                || self.edges.len() >= MAX_ENTRIES
            {
                Some("capacity")
            } else {
                None
            };
        }
        self.stats.stop.is_some()
    }

    fn intern(&mut self, mut s: State, root: bool) -> Id {
        if !matches!(s.phase, BattlePhase::Turn) {
            return UNKNOWN;
        }
        if !root
            && s.sides.iter().any(|t| {
                t.pokemon
                    .iter()
                    .enumerate()
                    .any(|(i, p)| !p.fainted && (t.active[i] != i as i8 || p.hp_dist.is_some()))
            })
        {
            return UNKNOWN;
        }
        if self.stats.factored {
            write_pp(&mut s, &self.initial);
        }
        if !root && self.stats.factored {
            self.project(&mut s);
        }
        self.intern_prepared(s, root)
    }

    fn project(&mut self, s: &mut State) {
        for a in 0..2 {
            for i in 0..2 {
                let p = &s.sides[a].pokemon[i];
                if p.fainted || p.destiny_bond {
                    continue;
                }
                let hp = p.hp;
                let target = self.policy.hp_target(s, a, i);
                if hp == target {
                    continue;
                }
                assert!(target > 0 && target <= self.ctx.sides[a].team[i].max_hp);
                assert_eq!(a == self.policy.side, target < hp);
                if self.analyzer.is_poke_hp_range_monotone(
                    self.ctx,
                    s,
                    a,
                    i,
                    hp.min(target),
                    hp.max(target),
                ) {
                    self.stats.projections += 1;
                    s.sides[a].pokemon[i].hp = target;
                }
            }
        }
    }

    fn intern_prepared(&mut self, mut s: State, root: bool) -> Id {
        // Keep the original root and non-template histories intact. Template
        // admission checks all ongoing restrictions before using native graph keys.
        if !root && self.stats.factored {
            s.canonicalize_in_place(self.ctx);
        }
        if let Some(id) = self.ids.get(&s) {
            return *id;
        }
        if self.nodes.len() >= MAX_STATES {
            return UNKNOWN;
        }
        let id = self.nodes.len() as Id + FIRST;
        let fainted = s
            .sides
            .iter()
            .flat_map(|t| &t.pokemon)
            .enumerate()
            .fold(0u8, |m, (i, p)| m | ((p.fainted as u8) << i));
        let state = Rc::new(s);
        self.ids.insert(state.clone(), id);
        self.nodes.push(Node {
            horizon: self.policy.limit_depth(&state, u8::MAX),
            state,
            table: None,
            fainted,
        });
        id
    }

    fn transition(
        &mut self,
        s: &State,
        own: &SideAction,
        reply: &SideAction,
        root: bool,
        key: Option<u64>,
    ) -> Span {
        if self.policy.defer(s, own, reply, root) || self.stopped() {
            return Span::default();
        }
        if let (Some(cache), Some(key)) = (&self.turns, key) {
            if let Some(span) = cache.get(key) {
                self.stats.turn_hits += 1;
                return span;
            }
        }
        let (a, b) = if self.policy.side == 0 {
            (own, reply)
        } else {
            (reply, own)
        };
        self.stats.transitions += 1;
        let start = self.edges.len();
        if self.stats.compact {
            self.compose_turn(s, a, b, root);
        } else {
            let result = step_battle(self.ctx, s, a, b, &mut self.scratch);
            if result.outcomes.len() > MAX_ENTRIES - start {
                self.stats.stop = Some("capacity");
                return Span::default();
            }
            // The engine can report discarded mass. Only represented positive
            // outcomes count, divided by an upper bound on the total mass.
            let mut total = result.remaining_mass;
            for o in &result.outcomes {
                assert!(o.prob >= 0. && o.prob.is_finite());
                total = (total + o.prob).next_up();
            }
            let scale = total.max(1.);
            for o in result.outcomes {
                let (next, spent) = if let Some(v) = o.terminal {
                    if v == 0. {
                        (DRAW, 0)
                    } else if (v > 0.) == (self.policy.side == 0) {
                        (WIN, 0)
                    } else {
                        continue;
                    }
                } else {
                    let spent = if self.stats.factored {
                        debit(&o.state, &self.initial) & self.significant
                    } else {
                        0
                    };
                    if !self.policy.keep(&o.state, root) {
                        continue;
                    }
                    (self.intern(o.state, false), spent)
                };
                if next != UNKNOWN {
                    self.edges.push(Edge {
                        prob: (o.prob / scale).next_down().max(0.),
                        next,
                        spent,
                    });
                }
            }
        }
        let slice = &mut self.edges[start..];
        slice.sort_unstable_by_key(|e| (e.next, e.spent));
        let mut n = 0;
        for i in 0..slice.len() {
            let e = slice[i];
            if n > 0 && (slice[n - 1].next, slice[n - 1].spent) == (e.next, e.spent) {
                slice[n - 1].prob = (slice[n - 1].prob + e.prob).next_down().max(0.);
            } else {
                slice[n] = e;
                n += 1;
            }
        }
        self.edges.truncate(start + n);
        if self.stats.compact {
            // Exact dyadic counts make column comparison independent of
            // harmless roundoff differences between move decompositions.
            for e in &mut self.edges[start..] {
                e.prob = (e.prob * 16_777_216.).floor() / 16_777_216.;
            }
        }
        let span = Span {
            start: start as u32,
            len: n as u32,
        };
        if let (Some(cache), Some(key)) = (&mut self.turns, key) {
            cache.insert(key, span)
        }
        span
    }

    fn build(&mut self, id: Id, root: bool) -> Rc<Table> {
        let index = (id - FIRST) as usize;
        if let Some(t) = &self.nodes[index].table {
            return t.clone();
        }
        let s = self.nodes[index].state.clone();
        let side = self.policy.side;
        let a = legal_side_actions(self.ctx, &s, side);
        let b = legal_side_actions(self.ctx, &s, 1 - side);
        let start = Instant::now();
        let rows = self.policy.candidates(&s, &a, root);
        self.stats.policy_calls += 1;
        self.stats.policy_time += start.elapsed();
        let mask = |side, action| {
            if self.stats.factored {
                required(&s, side, action) & self.significant
            } else {
                0
            }
        };
        let own = rows.iter().map(|&i| mask(side, &a[i])).collect();
        let masks = b
            .iter()
            .map(|action| mask(1 - side, action))
            .collect::<Vec<_>>();
        let mut table = Table {
            rows,
            own,
            replies: vec![],
            cells: vec![],
        };
        let width = table.rows.len();
        if width != 0 {
            let keys = if root {
                None
            } else {
                self.turns
                    .as_mut()
                    .and_then(|cache| cache.keys(self.ctx, &s, side, &a, &b))
            };
            for (j, reply) in b.iter().enumerate() {
                let base = table.cells.len();
                for &i in &table.rows {
                    // Only native distributions are shared. Candidate selection,
                    // cell deferral and PP eligibility are local to this table.
                    let key = keys.as_ref().map(|keys| keys.key(i, j));
                    let span = self.transition(&s, &a[i], reply, root, key);
                    table.cells.push(span);
                }
                // Identical terminal mass, successor states and PP costs for every
                // proposed move imply identical columns in this lower matrix.
                let slice = |v: Span| &self.edges[v.start as usize..(v.start + v.len) as usize];
                if !root && self.stats.compact {
                    table.reduce_reply(&self.edges, masks[j]);
                } else if !root
                    && table.replies.iter().enumerate().any(|(k, &m)| {
                        m == masks[j]
                            && (0..width).all(|i| {
                                slice(table.cells[k * width + i]) == slice(table.cells[base + i])
                            })
                    })
                {
                    table.cells.truncate(base);
                } else {
                    table.replies.push(masks[j]);
                }
            }
            self.cells += table.cells.len();
        }
        let t = Rc::new(table);
        self.nodes[index].table = Some(t.clone());
        t
    }

    fn value(&mut self, id: Id, h: u8, mut pp: Pp) -> f64 {
        if id < FIRST {
            return [0., 1., 0.5][id as usize];
        }
        if h == 0 || self.stats.stop.is_some() {
            return 0.;
        }
        let node = &self.nodes[(id - FIRST) as usize];
        let h = h.min(node.horizon);
        // Only the key saturates at the remaining horizon. Keep actual
        // counts for spending, and ignore exhausted slots on fainted members.
        let mut key = ((id as u64) << 6) | h as u64;
        // The compact proposal can voluntarily give up future uses
        // of its own guards. Apply the cap to the actual proof budget
        // as well as its key, never to the adversary.
        let mut guards = self.policy.guard_slots() & self.significant;
        while guards != 0 {
            let i = guards.trailing_zeros() as usize;
            pp[i] = pp[i].min(self.policy.guard_budget(h));
            guards &= guards - 1;
        }
        let mut live = 0;
        let mut bits = self.significant;
        while bits != 0 {
            let i = bits.trailing_zeros() as usize;
            let count = if node.fainted & (1 << (i / 4)) == 0 {
                pp[i].min(h)
            } else {
                0
            };
            key = key * (self.initial[i] as u64 + 1) + count as u64;
            if count > 0 {
                live |= 1 << i
            }
            bits &= bits - 1;
        }
        if let Some(v) = self.values.get(key) {
            self.stats.hits += 1;
            return v;
        }
        if self.stopped() {
            return 0.;
        }
        let table = self.build(id, false);
        let rows = (0..table.rows.len())
            .filter(|&i| table.own[i] & !live == 0)
            .collect::<Vec<_>>();
        if rows.is_empty() {
            return 0.;
        }
        let cols = (0..table.replies.len())
            .filter(|&j| table.replies[j] & !live == 0)
            .collect::<Vec<_>>();
        let n = cols.len();
        if n == 0 {
            return 0.;
        }
        let mut m = vec![0.; n * rows.len()];
        let mut v = 0.;
        for (j, &col) in cols.iter().enumerate().rev() {
            let mut any = false;
            for (i, &row) in rows.iter().enumerate() {
                let x = self.cell(table.cells[col * table.rows.len() + row], h, pp);
                m[i * n + j] = x;
                any |= x > 0.;
            }
            if !any {
                break;
            }
            if j == 0 {
                self.stats.solves += 1;
                v = guarantee(&m, n, &mut self.lp);
            }
        }
        if self.stats.stop.is_none() {
            self.values.set(key, v);
        }
        v
    }

    fn cell(&mut self, span: Span, h: u8, pp: Pp) -> f64 {
        let mut sum = 0f64;
        for i in span.start..span.start + span.len {
            let e = self.edges[i as usize];
            if h == 1 && e.next >= FIRST {
                break;
            }
            let mut p = pp;
            let mut bits = e.spent;
            while bits != 0 {
                let k = bits.trailing_zeros() as usize;
                p[k] = p[k].checked_sub(1).expect("invalid template PP debit");
                bits &= bits - 1;
            }
            let v = self.value(e.next, h - 1, p);
            if v > 0. {
                sum = (sum + (e.prob * v).next_down()).next_down();
            }
        }
        (sum - 1e-10).clamp(0., 1.)
    }
}

pub fn certify(
    ctx: &StaticContext,
    s: &State,
    side: usize,
    depth: u8,
    budget: Duration,
) -> Result<Certificate, &'static str> {
    certify_with_options(ctx, s, side, depth, budget, true)
}

/// Select a proof strategy from the current position. Setting compact=false
/// requests the eager native table for comparison.
pub fn certify_with_options(
    ctx: &StaticContext,
    s: &State,
    side: usize,
    depth: u8,
    budget: Duration,
    compact: bool,
) -> Result<Certificate, &'static str> {
    let schedule = if compact {
        Schedule::Adaptive
    } else {
        Schedule::Full
    };
    certify_with_schedule(ctx, s, side, depth, budget, schedule)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Schedule {
    Full,
    Adaptive,
    Sensitivity,
    Direct {
        rollouts: u32,
        seed: u32,
        parallel: bool,
        approximate: bool,
    },
}

pub fn certify_with_schedule(
    ctx: &StaticContext,
    s: &State,
    side: usize,
    depth: u8,
    budget: Duration,
    schedule: Schedule,
) -> Result<Certificate, &'static str> {
    certify_side(ctx, s, side, depth, budget, schedule, Instant::now(), None)
}

/// Run the two proofs against identical input. Once a directional search
/// has priced the root it can tell the opposite side which plausible
/// deviations to investigate. Each side still proves its own floor.
pub fn certify_both(
    ctx: &StaticContext,
    s: &State,
    depth: u8,
    budget: Duration,
    schedule: Schedule,
) -> Result<[Certificate; 2], &'static str> {
    certify_both_until(ctx, s, depth, budget, schedule, None)
}

/// Only the paired direct proof has a live, shared target. An unsupported
/// battle follows the usual conservative fallback and uses its time budget.
pub fn certify_both_until(
    ctx: &StaticContext,
    s: &State,
    depth: u8,
    budget: Duration,
    schedule: Schedule,
    target_pp: Option<u8>,
) -> Result<[Certificate; 2], &'static str> {
    if target_pp
        .is_some_and(|pp| !(1..=100).contains(&pp) || !matches!(schedule, Schedule::Direct { .. }))
    {
        return Err("a target requires a paired direct proof and 1..100 percentage points");
    }
    let started = Instant::now();
    let target = target_pp.map(|pp| std::sync::Arc::new(direct::Target::new(pp)));
    let [a, b] = direct::Exchange::pair(target.clone());
    std::thread::scope(|scope| {
        let first =
            scope.spawn(move || certify_side(ctx, s, 0, depth, budget, schedule, started, Some(a)));
        let second = certify_side(ctx, s, 1, depth, budget, schedule, started, Some(b));
        let mut certs = [first.join().expect("first proof worker failed")?, second?];
        if let Some(t) = target {
            t.finish(&mut certs);
        }
        Ok(certs)
    })
}

/// Validate the fixed-slot root before indexing either side's active team.
pub fn validate_root(ctx: &StaticContext, s: &State, depth: u8) -> Result<(), &'static str> {
    if depth == 0
        || depth > 32
        || ctx.active_count != 2
        || !check_admission(ctx).supported
        || terminal_utility(s).is_some()
        || !admission::valid_history(ctx, s)
        || !matches!(s.phase, BattlePhase::Turn)
        || ctx.sides.iter().zip(&s.sides).any(|(team, t)| {
            team.team.len() != 2
                || t.pokemon.len() != 2
                || t.active_len != 2
                || t.active != [0, 1]
                || team.team.iter().zip(&t.pokemon).any(|(m, p)| {
                    p.fainted
                        || p.hp == 0
                        || p.hp > m.max_hp
                        || p.hp_dist.is_some()
                        || !(1..=4).contains(&m.moves.len())
                        || p.pp_len as usize != m.moves.len()
                })
        })
    {
        return Err(
            "requires an admitted two-on-two turn, active pairs in team order, and depth 1..32",
        );
    }
    restriction::check(ctx, s)
}

fn certify_side(
    ctx: &StaticContext,
    s: &State,
    side: usize,
    depth: u8,
    budget: Duration,
    schedule: Schedule,
    started: Instant,
    exchange: Option<direct::Exchange>,
) -> Result<Certificate, &'static str> {
    let compact = schedule != Schedule::Full;
    validate_root(ctx, s, depth)?;
    if side > 1 {
        return Err("expected a side index in 0..2");
    }
    if let Schedule::Direct {
        rollouts,
        seed,
        parallel,
        approximate,
    } = schedule
    {
        if let Some(result) = direct::run_with_workers(
            ctx,
            s,
            side,
            depth,
            budget,
            started,
            rollouts,
            seed,
            parallel,
            approximate,
            exchange,
        ) {
            return Ok(result);
        }
    }
    let initial = read_pp(s);
    let fit = initial
        .iter()
        .filter(|&&v| v < depth)
        .try_fold(
            ((MAX_STATES as u64 + FIRST as u64) << 6) + 63,
            |limit, &v| limit.checked_mul(v as u64 + 1),
        )
        .is_some();
    let factored = fit && admission::can_factor(ctx, s, depth);
    // Slots with at least h PP stay selectable at every decision in h turns.
    let t = Instant::now();
    let mut policy = Policy::new(ctx, s, side);
    // Small games can afford the full candidate table. Otherwise avoid
    // interning a large tree before the first strategy has been checked.
    if compact
        && !policy.is_race()
        && depth > 2
        && (0..2).any(|player| legal_side_actions(ctx, s, player).len() > 8)
    {
        return Ok(general::run(
            ctx, s, side, depth, budget, started, factored, schedule,
        ));
    }
    let analyzer = MonotoneAnalyzer::new(ctx);
    let kernel = policy
        .chip()
        .filter(|&(slot, _)| {
            compact
                && factored
                && independent::supported(ctx, s)
                && ctx
                    .sides
                    .iter()
                    .flat_map(|t| &t.team)
                    .enumerate()
                    .all(|(i, p)| {
                        p.moves.iter().all(|m| m.drain_num == 0)
                            || (i != slot
                                && analyzer.is_poke_hp_monotone(ctx, s, i / 2, i % 2, p.max_hp))
                    })
        })
        .map(|chip| Kernel::new(ctx, s, side, chip));
    let compact = kernel.is_some();
    if compact {
        policy.compact(s, depth);
    }
    let replies = policy.reply_mask();
    // Under a factored template we may also grant the adversary unlimited
    // uses of moves initially available, a superset of their actual replies.
    // Compact fast-side proofs still debit the selected priority threat.
    let significant = initial.iter().enumerate().fold(0, |m, (i, &v)| {
        if v < depth && (i / 8 == side || replies & (1 << i) != 0) {
            m | (1 << i)
        } else {
            m
        }
    });
    let stats = Stats {
        factored,
        compact,
        priority_race: policy.is_race(),
        relaxed_reply_pp: factored && replies != u16::MAX,
        policy_time: t.elapsed(),
        ..Default::default()
    };
    let mut g = Search {
        ctx,
        policy,
        analyzer,
        kernel,
        scratch: TurnScratch::new(),
        lp: Default::default(),
        ids: Default::default(),
        nodes: vec![],
        edges: vec![],
        turns: (factored && stats.priority_race && TurnCache::supported(ctx))
            .then(TurnCache::default),
        values: Memo {
            slots: vec![],
            writes: 0,
            shift: if compact { 45 } else { 42 },
        },
        initial,
        significant: if factored { significant } else { 0 },
        cells: 0,
        stats,
        started,
        budget,
    };
    let id = g.intern(s.clone(), true);
    let table = g.build(id, true);
    let mut scores = vec![vec![0f64; table.replies.len()]; table.rows.len()];
    // The small graph goes straight to the target horizon. The broad
    // search banks shallow guarantees first. A better continuation
    // may be chosen after observing the turn.
    for h in 1..=depth {
        if g.stats.priority_race && h < depth && (compact || !matches!(h, 1 | 2 | 4 | 6)) {
            continue;
        }
        for j in (0..table.replies.len()).rev() {
            for (i, row) in scores.iter_mut().enumerate() {
                row[j] = row[j].max(g.cell(table.cells[j * table.rows.len() + i], h, initial));
            }
        }
        if g.stats.stop.is_some() {
            break;
        }
        g.stats.finished_depth = h;
    }
    if let Some(k) = &g.kernel {
        g.stats.move_calls = k.calls;
        g.stats.move_kernels = k.compiled();
    }
    g.stats.states = g.nodes.len();
    g.stats.values = g.values.writes;
    g.stats.search_time = started.elapsed();
    Ok(Certificate {
        rows: table.rows.clone(),
        scores,
        stats: g.stats,
    })
}

#[cfg(test)]
mod tests;
