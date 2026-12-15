use super::backup::{chance, conditional, gain, security, Proof};
use super::transfer::{image, transfer};
use super::{Axis, HpSetBox};
use crate::context::{ItemArchetype, MoveTargetType, StaticContext};
use crate::engine::speed::get_move_for_action;
use crate::engine::{legal_side_actions, sort_legal_actions, StepResult};
use crate::solver::search::{AdvanceOptions, FocusGoal, SessionOptions, SolverSession};
use crate::solver::signatures::{AxisMonoMode, MonotoneAnalyzer};
use crate::state::{BattlePhase, PersistentState, SideAction, SlotAction, TurnScratch};
use rustc_hash::FxHashMap;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, RwLock,
};
use std::time::Instant;

#[derive(Default, Debug)]
pub(super) struct Stats {
    pub boxes: usize,
    pub splits: usize,
    pub hits: usize,
    pub shared_hits: usize,
    pub corners: usize,
    pub loss_splits: usize,
    pub cells: usize,
    pub leaves: usize,
    pub positive: usize,
}

// The cache lifetime and analyzer belong to exactly one static context.
// Publish only immutable pointwise certificates, never incoming weights.
struct Entry {
    owner: usize,
    proof: Arc<Proof>,
}

pub(super) struct Shared<'a> {
    next_job: AtomicUsize,
    ctx: &'a StaticContext,
    analyzer: MonotoneAnalyzer,
    memo: RwLock<FxHashMap<(HpSetBox, u8), Entry>>,
}

impl<'a> Shared<'a> {
    pub fn new(ctx: &'a StaticContext) -> Arc<Self> {
        Arc::new(Self {
            ctx,
            analyzer: MonotoneAnalyzer::new(ctx),
            memo: RwLock::default(),
            next_job: AtomicUsize::new(0),
        })
    }

    pub fn blocker(&self, b: &HpSetBox) -> Option<Axis> {
        b.varying()
            .filter(|&(s, i)| {
                let p = &b.base.sides[s].pokemon[i];
                // Synthetic contexts can lack optimization metadata.
                (p.item_active
                    && self.ctx.sides[s].team[i].item_spec.archetype == ItemArchetype::SitrusBerry)
                    || b.set((s, i)).iter().any(|&hp| {
                        self.analyzer.classify_poke_hp(self.ctx, &b.base, s, i, hp)
                            != AxisMonoMode::Unconditional
                    })
            })
            .max_by_key(|&a| b.set(a).len())
    }
}

pub(super) fn worst_corner(b: &HpSetBox) -> PersistentState {
    let mut state = b.base.clone();
    for (i, p) in state.sides[1].pokemon.iter_mut().enumerate() {
        p.hp = *b.set((1, i)).last().unwrap();
    }
    state
}

// Preserve the top choice and reserve space for spread attacks and
// switches in either slot. Fill remaining seats in native score order.
pub(super) fn candidates(ctx: &StaticContext, b: &HpSetBox, limit: usize) -> Vec<SideAction> {
    let mut rows = legal_side_actions(ctx, &b.base, 0);
    sort_legal_actions(ctx, &b.base, 0, &mut rows);
    if rows.len() <= limit {
        return rows;
    }
    let mut chosen = vec![rows[0].clone()];
    for switch in [false, true] {
        for slot in 0..ctx.active_count {
            if let Some(row) = rows.iter().find(|r| {
                r.iter().any(|act| match *act {
                    SlotAction::Switch { slot: sl, .. } => switch && sl == slot,
                    SlotAction::Move {
                        slot: sl,
                        move_index,
                        ..
                    } if sl == slot && !switch => {
                        let i = b.base.sides[0].active[slot as usize] as usize;
                        get_move_for_action(ctx, 0, i, move_index).target
                            == MoveTargetType::AllAdjacentFoes
                    }
                    _ => false,
                })
            }) {
                if !chosen.contains(row) {
                    chosen.push(row.clone());
                }
            }
        }
    }
    for row in rows {
        if chosen.len() >= limit {
            break;
        }
        if !chosen.contains(&row) {
            chosen.push(row);
        }
    }
    chosen.truncate(limit);
    chosen
}

pub(super) struct Search<'a> {
    job: usize,
    ctx: &'a StaticContext,
    deadline: Instant,
    rows: usize,
    leaf_ms: u64,
    shared: Arc<Shared<'a>>,
    scratch: TurnScratch,
    pub stats: Stats,
    pub recover_all: bool,
}

impl<'a> Search<'a> {
    pub fn new(ctx: &'a StaticContext, deadline: Instant, rows: usize, leaf_ms: u64) -> Self {
        Self::with_shared(Shared::new(ctx), deadline, rows, leaf_ms)
    }

    pub fn with_shared(
        shared: Arc<Shared<'a>>,
        deadline: Instant,
        rows: usize,
        leaf_ms: u64,
    ) -> Self {
        Self {
            ctx: shared.ctx,
            job: shared.next_job.fetch_add(1, Ordering::Relaxed),
            deadline,
            rows,
            leaf_ms,
            shared,
            scratch: TurnScratch::new(),
            stats: Stats::default(),
            recover_all: false,
        }
    }

    // With leaf_ms=0 the horizon is pure unknown. This is also useful for
    // testing the recursive backup independently of the production solver.
    fn leaf(&mut self, state: &PersistentState) -> f64 {
        let ms = self.leaf_ms.min(
            self.deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u64,
        );
        if ms == 0 {
            return 0.;
        }
        self.stats.leaves += 1;
        let mut session = SolverSession::new(
            self.ctx.clone(),
            state.clone(),
            SessionOptions {
                enable_prior: true,
                threads: 1,
                ..Default::default()
            },
        );
        let start = Instant::now();
        let mut result = session.advance(AdvanceOptions {
            focus_goal: Some(FocusGoal::LowerAtLeast(0.98)),
            max_search_ms: ms,
            max_nodes: 60_000,
            max_bytes: 192 << 20,
            ..Default::default()
        });
        // A refuted target says nothing about a weaker attainable lower
        // bound. Use the remaining slice of this same session if needed.
        let left = ms.saturating_sub(start.elapsed().as_millis() as u64);
        if left > 0
            && result.as_ref().is_ok_and(|s| {
                !s.focus_satisfied && !s.root_converged && s.result.upper_bound < 0.98
            })
        {
            result = session.advance(AdvanceOptions {
                max_search_ms: left,
                max_nodes: 60_000,
                max_bytes: 192 << 20,
                ..Default::default()
            });
        }
        session.close_sync();
        let Ok(snapshot) = result else {
            return 0.;
        };
        let r = snapshot.result;
        if !(r.lower_bound <= r.upper_bound && r.upper_bound <= 1.) {
            return 0.;
        }
        self.stats.positive += usize::from(r.lower_bound > -1.);
        gain(r.lower_bound)
    }

    pub fn prove(&mut self, b: HpSetBox, depth: u8) -> Arc<Proof> {
        self.visit(b, depth, 0)
    }

    fn visit(&mut self, b: HpSetBox, depth: u8, refinements: u8) -> Arc<Proof> {
        let key = (b, depth);
        if let Some(p) = self.shared.memo.read().unwrap().get(&key) {
            self.stats.hits += 1;
            self.stats.shared_hits += usize::from(p.owner != self.job);
            return p.proof.clone();
        }
        if Instant::now() >= self.deadline {
            return Arc::new(Proof::Uniform(0.));
        }
        self.stats.boxes += 1;
        let b = &key.0;
        let varying = b.varying().next();
        let asymmetric = matches!(b.alive(), [3, 2] | [2, 3]);
        let handoff = self.leaf_ms > 0
            && (depth == 0
                || matches!(b.base.phase, BattlePhase::Turn) && (asymmetric || varying.is_none()));
        let value = if handoff {
            // A native advance needs at least one whole millisecond.
            // Do not enumerate or cache unserviceable conditional leaves.
            if self
                .deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                == 0
            {
                return Arc::new(Proof::Uniform(0.));
            }
            if let Some(axis) = self.shared.blocker(b) {
                Err(axis)
            } else if varying.is_some() {
                self.stats.corners += 1;
                // Only unconditional axes remain. The singleton key also
                // shares the native solve across different source supports.
                let corner = HpSetBox::new(self.ctx, worst_corner(b)).unwrap();
                Ok(self.prove(corner, 0).floor())
            } else {
                Ok(self.leaf(&b.base))
            }
        } else if depth == 0 {
            Ok(0.)
        } else {
            self.matrix(b, depth, refinements)
        };
        let p = match value {
            Ok(v) => Proof::Uniform(v),
            Err(axis) => {
                // Split the source, not the probability of the unsafe event.
                // Both halves must replay all replies from the turn boundary.
                self.stats.splits += 1;
                let (l, r) = b.split(self.ctx, axis);
                let cut = *l.set(axis).last().unwrap();
                // Scheduling only. Visit higher allied / lower opposing HP
                // first, without extrapolating a bound to the other half.
                let children = if axis.0 == 0 {
                    let right = self.visit(r, depth, refinements + 1);
                    [self.visit(l, depth, refinements + 1), right]
                } else {
                    [
                        self.visit(l, depth, refinements + 1),
                        self.visit(r, depth, refinements + 1),
                    ]
                };
                Proof::Cut(axis, cut, children)
            }
        };
        let p = Arc::new(p);
        if Instant::now() < self.deadline || p.floor() > 0. {
            self.shared
                .memo
                .write()
                .unwrap()
                .entry(key)
                .or_insert_with(|| Entry {
                    owner: self.job,
                    proof: p.clone(),
                });
        }
        p
    }

    fn matrix(&mut self, b: &HpSetBox, depth: u8, refinements: u8) -> Result<f64, Axis> {
        let rows = candidates(self.ctx, b, self.rows);
        // Legal actions depend on faint masks, not positive HP. Every
        // opposing column stays in the LP, including at the deadline.
        let cols = legal_side_actions(self.ctx, &b.base, 1);
        let mut cells = vec![0.; rows.len() * cols.len()];
        let mut steps = Vec::with_capacity(cells.len());
        let mut loss = [[0.; 6]; 2];
        for a in &rows {
            for d in &cols {
                if Instant::now() >= self.deadline {
                    return Ok(0.);
                }
                self.stats.cells += 1;
                let tr = transfer(self.ctx, b, a, d, &mut self.scratch);
                for (s, i) in b.varying() {
                    loss[s][i] += tr.loss[s][i];
                }
                steps.push(tr.step);
            }
        }
        // This mean is only a scheduling hint. In full-support synthetic
        // proofs we can afford to recover even tiny discarded events.
        if let Some(axis) = split_axis(b, &loss, cells.len(), self.recover_all, refinements) {
            self.stats.loss_splits += 1;
            return Err(axis);
        }
        // Visit the highest ranked row first, reserving a slice for
        // alternative answers to columns still at the floor. This order
        // and the material hint below have no role in security().
        let end = self.deadline;
        let now = Instant::now();
        let first_end = if rows.len() > 1 && self.leaf_ms > 0 {
            now + end.saturating_duration_since(now).mul_f64(0.65)
        } else {
            end
        };
        for (i, row) in steps.chunks(cols.len().max(1)).enumerate() {
            let mut order: Vec<_> = (0..row.len()).collect();
            let slice = if i == 0 { first_end } else { end };
            if self.leaf_ms > 0 && i > 0 {
                order.sort_by_key(|&j| cells[j..].iter().step_by(cols.len()).any(|&g| g > 0.));
            }
            for (position, j) in order.into_iter().enumerate() {
                let now = Instant::now();
                if now >= slice {
                    break;
                }
                if self.leaf_ms > 0 {
                    let remaining = if i == 0 {
                        row.len() - position
                    } else {
                        (steps.len() - i * row.len()) - position
                    };
                    self.deadline = now + (slice - now) / remaining as u32;
                }
                cells[i * row.len() + j] = self.backup(b, &row[j], depth - 1);
                self.deadline = end;
            }
        }
        Ok(security(&cells, cols.len()))
    }

    pub fn backup(&mut self, b: &HpSetBox, step: &StepResult, depth: u8) -> f64 {
        let mut values = vec![0.; step.outcomes.len()];
        let mut order: Vec<_> = (0..step.outcomes.len()).collect();
        if self.leaf_ms > 0 {
            let priority = |&index: &usize| {
                let o = &step.outcomes[index];
                let [ours, theirs] = o
                    .state
                    .sides
                    .each_ref()
                    .map(|team| team.pokemon.iter().filter(|p| !p.fainted).count() as i32);
                o.prob * 8_f64.powi(ours - theirs)
            };
            order.sort_by(|a, b| priority(b).total_cmp(&priority(a)));
        }
        for index in order {
            let o = &step.outcomes[index];
            let v = &mut values[index];
            if let Some(t) = o.terminal {
                *v = gain(t);
            } else if Instant::now() < self.deadline {
                if let Ok(child) = image(self.ctx, b, o) {
                    let proof = self.prove(child, depth);
                    *v = conditional(self.ctx, b, &o.state, &proof);
                }
            }
        }
        chance(step, &values)
    }
}

pub(super) fn split_axis(
    b: &HpSetBox,
    loss: &[[f64; 6]; 2],
    n: usize,
    exhaustive: bool,
    refinements: u8,
) -> Option<Axis> {
    let weight = |&(s, i): &Axis| loss[s][i];
    b.varying()
        .max_by(|x, y| weight(x).total_cmp(&weight(y)))
        .filter(|a| {
            if exhaustive {
                weight(a) > 0.
            } else {
                refinements < 4 && weight(a) > 0.12 * n as f64
            }
        })
}
