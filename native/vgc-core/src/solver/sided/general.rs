//! Lazy one-sided proofs. At each decision, seek a reply violating the
//! proposed mixture, expand its column and re-mix. Only the final matrix
//! with all missing cells set to zero is used as a certificate.
use super::*;
mod outcomes;
mod plan;
use plan::Plan;

#[derive(Clone, Copy)]
struct Stage {
    horizon: u8,
    cutoff: f64,
    root_rows: usize,
    child_rows: usize,
}

// Scheduling parameters, never assumptions about game value. Front-load a
// broad tactical probe, then try longer continuations with a smaller policy.
const PASSES: &[(u8, f64, usize, usize)] = &[
    (2, 0.04, 8, 2),
    (3, 0.05, 15, 4),
    (4, 0.017, 10, 1),
    (5, 0.008, 11, 1),
    (6, 0.004, 11, 2),
    (7, 0.002, 12, 2),
    (8, 0.0008, 14, 3),
    (10, 0.0002, 16, 4),
];
impl Stage {
    fn rows(self, a: &Plan, root: bool) -> usize {
        let count = if root {
            self.root_rows
        } else if self.horizon == 1 {
            3
        } else if self.cutoff > 0.25 {
            1
        } else if a.two_against_one && self.cutoff <= 0.04 {
            4
        } else {
            self.child_rows
        };
        count.min(a.rows.len())
    }
}

struct Proof<'a> {
    ctx: &'a StaticContext,
    side: usize,
    started: Instant,
    budget: Duration,
    stats: Stats,
    scratch: TurnScratch,
    lp: MatrixScratch,
    // A prior lower bound remains valid at a different probability cutoff.
    // The horizon is part of the key because of PP saturation.
    memo: FxHashMap<(State, u8), (f64, f64)>,
    fixed_slots: bool,
    analyzer: MonotoneAnalyzer,
    initial: Pp,
}

struct Matrix<'a> {
    plan: &'a Plan,
    scores: &'a mut [f64],
    visited: Vec<bool>,
}

impl Proof<'_> {
    fn stopped(&mut self) -> bool {
        if self.stats.stop.is_none() {
            if self.started.elapsed() >= self.budget {
                self.stats.stop = Some("time")
            } else if self.memo.len() >= MAX_STATES {
                self.stats.stop = Some("capacity")
            }
        }
        self.stats.stop.is_some()
    }
    fn plan(&mut self, s: &State, root: bool) -> Plan {
        let t = Instant::now();
        let a = Plan::new(self.ctx, s, self.side, root);
        self.stats.policy_time += t.elapsed();
        self.stats.policy_calls += 1;
        a
    }

    fn child(&mut self, s: State, pass: Stage) -> f64 {
        let key = (s, pass.horizon);
        let (prev, cut) = self.memo.get(&key).copied().unwrap_or((0., f64::INFINITY));
        if prev > 0.9999 || cut <= pass.cutoff * 1.1 {
            self.stats.hits += 1;
            return prev;
        }
        if self.stopped() {
            return prev;
        }
        let plan = self.plan(&key.0, false);
        let mut scores = vec![0.; pass.rows(&plan, false) * plan.order.len()];
        let v = self
            .solve(&key.0, pass, &plan, &mut scores, false)
            .max(prev);
        if self.memo.len() < MAX_STATES {
            self.memo.insert(key, (v, pass.cutoff));
            self.stats.values += 1;
        }
        v
    }

    fn fill(&mut self, s: &State, pass: Stage, m: &mut Matrix, i: usize, j: usize) {
        let a = m.plan;
        let n = a.order.len();
        if m.visited[i * n + j] || self.stopped() {
            return;
        }
        let (v, equivalent) = self.transition(s, &a.own[a.rows[i]], a, j, pass);
        for q in equivalent.into_iter().chain([j]) {
            let idx = i * n + q;
            m.scores[idx] = m.scores[idx].max(v);
            m.visited[idx] = true;
        }
    }

    fn solve(&mut self, s: &State, pass: Stage, a: &Plan, scores: &mut [f64], root: bool) -> f64 {
        let n = a.order.len();
        let k = pass.rows(a, root);
        if k == 0 || n == 0 {
            return 0.;
        }
        let mut m = Matrix {
            plan: a,
            scores: &mut scores[..k * n],
            visited: vec![false; k * n],
        };
        let mut constraints = Vec::<usize>::new();
        let mut mix = vec![0.; k];
        mix[0] = 1.;
        let cap = if root { 1. } else { 0.98 };
        let mut target = cap;
        // Each iteration adds one distinct column or terminates. The cap and
        // tolerance only limit how much effort to spend on the proposal.
        loop {
            let mut challenger = None;
            for &j in &a.order {
                if constraints.contains(&j) {
                    continue;
                }
                let mut v = 0.;
                for (i, &w) in mix.iter().enumerate() {
                    if w == 0. {
                        continue;
                    }
                    self.fill(s, pass, &mut m, i, j);
                    v += w * m.scores[i * n + j];
                }
                if self.stats.stop.is_some() {
                    break;
                }
                if v + 0.00001 < target {
                    challenger = Some(j);
                    break;
                }
            }
            let Some(j) = challenger else { break };
            constraints.push(j);
            for i in 0..k {
                self.fill(s, pass, &mut m, i, j);
            }
            if self.stats.stop.is_some() {
                break;
            }
            let sub = m
                .scores
                .chunks_exact(n)
                .flat_map(|row| constraints.iter().map(move |&q| row[q]))
                .collect::<Vec<_>>();
            self.stats.solves += 1;
            let Ok(sol) = solve_zero_sum_matrix(&sub, k, constraints.len(), &mut self.lp) else {
                break;
            };
            target = sol.value.min(cap);
            mix = sol.p1;
            if target < 0.00001 {
                break;
            }
        }
        guarantee(scores, n, &mut self.lp)
    }
}

pub(super) fn run(
    ctx: &StaticContext,
    s: &State,
    side: usize,
    depth: u8,
    budget: Duration,
    started: Instant,
    factored: bool,
) -> Certificate {
    let mut p = Proof {
        ctx,
        side,
        started,
        budget,
        stats: Stats {
            factored,
            adaptive: true,
            ..Default::default()
        },
        memo: Default::default(),
        scratch: TurnScratch::new(),
        lp: Default::default(),
        initial: read_pp(s),
        // Slot observations cannot justify reply equivalence if Ally
        // Switch can change which move a queued opponent action denotes.
        fixed_slots: !ctx
            .sides
            .iter()
            .flat_map(|t| &t.team)
            .flat_map(|p| &p.moves)
            .any(|m| m.special_kind == crate::context::MoveSpecialKind::AllySwitch),
        analyzer: MonotoneAnalyzer::new(ctx),
    };
    let a = p.plan(s, true);
    let mut scores = vec![0.; a.order.len() * a.rows.len()];
    for &(h, cutoff, root_rows, child_rows) in PASSES
        .iter()
        .chain(std::iter::once(&(depth, 0.0001, 16, 4)))
    {
        let pass = Stage {
            horizon: h.min(depth),
            cutoff,
            root_rows,
            child_rows,
        };
        let v = p.solve(s, pass, &a, &mut scores, true);
        if p.stats.stop.is_some() {
            break;
        }
        p.stats.finished_depth = pass.horizon;
        if h >= depth {
            break;
        }
        // Even the trivial opposing guarantee now suffices for the 10 pp goal.
        if v > 0.90 {
            p.stats.stop = Some("sufficient");
            break;
        }
    }
    p.stats.search_time = started.elapsed();
    p.stats.states = p.memo.len();
    Certificate {
        rows: a.rows,
        scores: scores
            .chunks_exact(a.order.len().max(1))
            .map(|r| r.to_vec())
            .collect(),
        stats: p.stats,
    }
}
