//! Single cold measurement per requested cell. Only this harness knows the
//! fixture coordinates. All scheduling is by material and incoming mass.
use super::backup::{chance, conditional, utility, Proof};
use super::search::{Search, Shared, Stats};
use super::tests::{compare, point};
use super::transfer::{draws, image, transfer};
use super::*;
use crate::abi::{decode_persistent_state, decode_static_context, encode_side_action};
use crate::engine::{branch::expand_state_hp_dists, legal_side_actions, StepOutcome};
use crate::solver::search::SolverSession;
use crate::state::{SideAction, TurnScratch};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const WORKERS: usize = 7;
const BUDGET: f64 = 56.;

struct Job {
    b: HpSetBox,
    priority: f64,
    result: OnceLock<(Arc<Proof>, Stats)>,
}

enum Plan {
    Work(usize),
    Split(Axis, u16, Box<[Plan; 2]>),
}

impl Plan {
    // Shard expensive asymmetric leaves. Partial or unscheduled jobs
    // remain in the tree, with their full probability and zero gain.
    fn build(
        shared: &Shared,
        ctx: &StaticContext,
        b: HpSetBox,
        o: &StepOutcome,
        jobs: &mut Vec<Job>,
    ) -> Self {
        let counts = b.alive();
        if counts == [3, 2] {
            // A forced replacement can empty the bench. Check the
            // resulting Turn before sharding; this probe only chooses
            // cuts. Search still certifies the actual switch transition.
            let axis = if matches!(b.base.phase, crate::state::BattlePhase::Switch { .. }) {
                let rows = legal_side_actions(ctx, &b.base, 0);
                let cols = legal_side_actions(ctx, &b.base, 1);
                if rows.len() == 1 && cols.len() == 1 {
                    let tr = transfer(ctx, &b, &rows[0], &cols[0], &mut TurnScratch::new());
                    tr.step
                        .outcomes
                        .first()
                        .filter(|o| o.terminal.is_none())
                        .and_then(|o| image(ctx, &b, o).ok())
                        .and_then(|child| shared.blocker(&child))
                        .filter(|&axis| b.set(axis).len() > 1)
                } else {
                    None
                }
            } else {
                shared.blocker(&b)
            };
            if let Some(a) = axis {
                let (l, r) = b.split(ctx, a);
                let cut = *l.set(a).last().unwrap();
                return Self::Split(
                    a,
                    cut,
                    Box::new([l, r].map(|half| Self::build(shared, ctx, half, o, jobs))),
                );
            }
        }
        let mass = axes(&b.base).fold(o.prob, |p, a| {
            p * draws(&o.state, a)
                .filter(|(hp, _)| b.set(a).contains(hp))
                .map(|(_, w)| w)
                .sum::<f64>()
        });
        let priority = mass.sqrt()
            * match counts {
                [3, 2] => 1.,
                [3, 3] => 0.35,
                _ => 0.15,
            };
        let id = jobs.len();
        jobs.push(Job {
            b,
            priority,
            result: OnceLock::new(),
        });
        Self::Work(id)
    }

    fn collect(&self, jobs: &[Job], total: &mut Stats) -> Arc<Proof> {
        match self {
            Self::Split(a, cut, children) => {
                total.boxes += 1;
                total.splits += 1;
                Arc::new(Proof::Cut(
                    *a,
                    *cut,
                    children.each_ref().map(|p| p.collect(jobs, total)),
                ))
            }
            Self::Work(id) => {
                let Some((proof, stats)) = jobs[*id].result.get() else {
                    return Arc::new(Proof::Uniform(0.));
                };
                total.boxes += stats.boxes;
                total.splits += stats.splits;
                total.hits += stats.hits;
                total.shared_hits += stats.shared_hits;
                total.leaves += stats.leaves;
                total.cells += stats.cells;
                total.corners += stats.corners;
                total.loss_splits += stats.loss_splits;
                total.positive += stats.positive;
                proof.clone()
            }
        }
    }
}

fn run_jobs(shared: Arc<Shared>, jobs: &[Job], deadline: Instant) {
    let mut order: Vec<_> = jobs.iter().collect();
    order.sort_by(|a, b| a.priority.total_cmp(&b.priority));
    let sum = order.iter().map(|j| j.priority).sum::<f64>();
    let queue = Mutex::new(order);
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| {
                while Instant::now() < deadline {
                    let Some(job) = queue.lock().unwrap().pop() else {
                        break;
                    };
                    let seconds = (BUDGET * WORKERS as f64 * job.priority / sum).clamp(0.02, 42.);
                    let end = deadline.min(Instant::now() + Duration::from_secs_f64(seconds));
                    let leaf_ms = match job.b.alive() {
                        [3, 2] => 12_000,
                        [3, 3] => 400,
                        _ => 50,
                    };
                    let mut search = Search::with_shared(shared.clone(), end, 6, leaf_ms);
                    let proof = search.prove(job.b.clone(), 2);
                    assert!(job.result.set((proof, search.stats)).is_ok());
                }
            });
        }
    });
}

fn prepare(
    name: &str,
    row: usize,
    col: usize,
) -> (StaticContext, HpSetBox, SideAction, SideAction) {
    let dir =
        std::path::PathBuf::from(std::env::var_os("HP_SET_FIXTURES").expect("set HP_SET_FIXTURES"));
    let read = |name: &str| std::fs::read(dir.join(name)).unwrap();
    let ctx = decode_static_context(&read("ctx.bin")).unwrap();
    let state = decode_persistent_state(&read(&format!("{name}.bin"))).unwrap();
    let meta = String::from_utf8(read("meta.json")).unwrap();
    let b = HpSetBox::new(&ctx, state).unwrap();
    let mut session = SolverSession::new(ctx.clone(), b.base.clone(), Default::default());
    let r = session.snapshot().result;
    session.close_sync();
    assert_eq!((r.root_actions1.len(), r.root_actions2.len()), (62, 80));
    let a = r.root_actions1[row].clone();
    let d = r.root_actions2[col].clone();
    for action in [&a, &d] {
        let hex: String = encode_side_action(action)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(meta.contains(&hex), "{name}: {hex}");
    }
    (ctx, b, a, d)
}

fn spot(ctx: &StaticContext, b: &HpSetBox) -> usize {
    // Check a second turn at the low, middle and high input tuples. Seek
    // a transition that can be coupled over the whole incoming box.
    let mut scratch = TurnScratch::new();
    let rows = legal_side_actions(ctx, &b.base, 0);
    let cols = legal_side_actions(ctx, &b.base, 1);
    for a in &rows {
        for d in &cols {
            let step = transfer(ctx, b, a, d, &mut scratch).step;
            if step.remaining_mass == 0. {
                for rank in 0..3 {
                    let mut s = b.base.clone();
                    for (i, j) in b.varying() {
                        let hp = b.set((i, j));
                        s.sides[i].pokemon[j].hp = hp[rank * (hp.len() - 1) / 2];
                    }
                    compare(ctx, b, &s, a, d, &step);
                }
                return 3;
            }
        }
    }
    0
}

#[test]
#[ignore = "requires exported ctx/state and meta.json"]
fn validate_cells() {
    for (name, i, j) in [("t6_36_39", 18, 9), ("root", 0, 42)] {
        let start = Instant::now();
        let (ctx, b, a, d) = prepare(name, i, j);
        let shared = Shared::new(&ctx);
        let ready = Instant::now();
        let step = transfer(&ctx, &b, &a, &d, &mut TurnScratch::new()).step;
        compare(&ctx, &b, &b.base, &a, &d, &step);
        let mut jobs = Vec::new();
        let mut spots = 0;
        let plans: Vec<_> = step
            .outcomes
            .iter()
            .map(|o| {
                assert!(o.terminal.is_none());
                let child = image(&ctx, &b, o).unwrap();
                if spots == 0 && child.alive() == [3, 3] && child.varying().next().is_some() {
                    spots = spot(&ctx, &child);
                }
                Plan::build(&shared, &ctx, child, o, &mut jobs)
            })
            .collect();
        assert_eq!(spots, 3);
        run_jobs(shared, &jobs, start + Duration::from_secs_f64(BUDGET));
        let mut stats = Stats::default();
        let mut material = Vec::new();
        let mut tuples = 0;
        let gains: Vec<_> = step
            .outcomes
            .iter()
            .zip(&plans)
            .map(|(o, plan)| {
                let proof = plan.collect(&jobs, &mut stats);
                let g = conditional(&ctx, &b, &o.state, &proof);
                let discrete = expand_state_hp_dists(o.state.clone(), 1.);
                tuples += discrete.len();
                material.push(image(&ctx, &b, o).unwrap().alive());
                let check = discrete
                    .iter()
                    .map(|(s, w)| point(&proof, s) * w)
                    .sum::<f64>();
                assert!((g - check).abs() < 1e-10);
                g
            })
            .collect();
        let lower = utility(chance(&step, &gains));
        for (counts, score) in contributions(&step, &material, &gains) {
            println!("{counts:?} score={score:.15}%");
        }
        let total = start.elapsed();
        println!("{name} ({i},{j}) lower={lower:.17} score={:.15}% clouds={} {stats:?} tuples={tuples} next_spots={spots} prepare={:?} search={:?} total={total:?}",
            (lower+1.)*50.,step.outcomes.len(),ready-start,total-(ready-start));
        assert!(total < Duration::from_secs(60));
    }
}

// Group by the population immediately after the fixed action pair, before
// forced switches and later KOs. Use the full denominator for every group.
fn contributions(
    step: &crate::engine::StepResult,
    material: &[[usize; 2]],
    gains: &[f64],
) -> Vec<([usize; 2], f64)> {
    assert_eq!(material.len(), gains.len());
    let mut groups = material.to_vec();
    groups.sort_unstable();
    groups.dedup();
    let mut scores = Vec::new();
    for counts in groups {
        let values: Vec<_> = material
            .iter()
            .zip(gains)
            .map(|(&m, &g)| if m == counts { g } else { 0. })
            .collect();
        scores.push((counts, chance(step, &values) * 50.));
    }
    let sum = scores.iter().map(|(_, s)| s).sum::<f64>();
    assert!((sum - chance(step, gains) * 50.).abs() < 1e-10);
    scores
}

#[test]
fn material_contributions_include_double_kos_and_use_absolute_mass() {
    use crate::engine::{ActionObservation, StepResult};
    let step = StepResult {
        outcomes: [0.5, 0.375, 0.125]
            .map(|prob| StepOutcome {
                state: PersistentState::default(),
                prob,
                terminal: None,
            })
            .to_vec(),
        remaining_mass: 0.,
        branches_evaluated: 3,
        obs: ActionObservation::all_observed(),
    };
    let scores = contributions(&step, &[[3, 3], [3, 2], [3, 1]], &[0., 1., 2.]);
    for ((counts, score), (expected, points)) in
        scores
            .into_iter()
            .zip([([3, 1], 12.5), ([3, 2], 18.75), ([3, 3], 0.)])
    {
        assert_eq!(counts, expected);
        assert!((score - points).abs() < 1e-10);
    }
}
