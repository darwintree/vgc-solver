//! Candidate generation only. This binary has no proof writer or bound API.
#![allow(dead_code, unused_imports)]
mod abi;
mod context;
mod engine;
mod state;

use context::StaticContext;
use engine::{
    action_order::greedy_action, legal_side_actions, terminal_utility, turn::sample_phase,
};
use rustc_hash::FxHashMap;
use state::{BattlePhase, PersistentState as State, SideAction, SplitMix64, TurnScratch};
use std::{env, fs, path::Path, time::Instant};

type Actions = [Vec<SideAction>; 2];

// Training abstraction. Pool nearby draws and histories, never two different
// legal action lists. Neither player's policy sees the current joint action.
#[derive(Hash, PartialEq, Eq)]
struct Public {
    layer: u8,
    active: [[i8; 2]; 2],
    wind: [u8; 2],
    flags: Vec<(bool, u8, u8)>,
    actions: Actions,
}

impl Public {
    fn new(state: &State, layer: u8, actions: Actions) -> Self {
        Self {
            layer,
            active: state.sides.each_ref().map(|s| s.active),
            wind: state.sides.each_ref().map(|s| s.tailwind_turns),
            flags: state
                .sides
                .iter()
                .flat_map(|s| s.pokemon.iter())
                .map(|p| (p.fainted, p.protect_streak, p.status as u8))
                .collect(),
            actions,
        }
    }
}

struct Policy {
    regret: Vec<f64>,
    sum: Vec<f64>,
    samples: usize,
}

fn normalize(v: &[f64]) -> Vec<f64> {
    let total: f64 = v.iter().map(|x| x.max(0.)).sum();
    if total > 0. {
        v.iter().map(|x| x.max(0.) / total).collect()
    } else {
        vec![1. / v.len() as f64; v.len()]
    }
}

fn draw(probs: &[f64], mut q: f64) -> usize {
    for (i, p) in probs.iter().enumerate() {
        q -= p;
        if q < 0. {
            return i;
        }
    }
    probs.iter().rposition(|&p| p > 0.).unwrap()
}

struct Run {
    ctx: StaticContext,
    scratch: TurnScratch,
    stream: SplitMix64,
    nodes: FxHashMap<Public, usize>,
    policy: Vec<[Policy; 2]>,
    updates: Vec<(usize, Vec<f64>)>,
    phases: usize,
    depth: u8,
    rollout: usize,
}

impl Run {
    fn actions(&self, state: &State) -> Actions {
        std::array::from_fn(|s| legal_side_actions(&self.ctx, state, s))
    }

    fn step(&mut self, state: &State, pair: [&SideAction; 2]) -> State {
        let seed = (self.stream.unit() * (1u64 << 53) as f64) as u64;
        self.phases += 1;
        sample_phase(&self.ctx, state, pair, &mut self.scratch, seed).expect("empty sample")
    }

    fn leaf(&mut self, mut state: State) -> f64 {
        for _ in 0..self.rollout {
            if let Some(score) = terminal_utility(&state) {
                return score;
            }
            let a = greedy_action(&self.ctx, &state, 0).unwrap();
            let b = greedy_action(&self.ctx, &state, 1).unwrap();
            state = self.step(&state, [&a, &b]);
        }
        terminal_utility(&state).unwrap_or_else(|| {
            let [a, b] = std::array::from_fn(|s| {
                state.sides[s]
                    .pokemon
                    .iter()
                    .zip(&self.ctx.sides[s].team)
                    .filter(|(p, _)| !p.fainted)
                    .map(|(p, sp)| 0.45 + 0.55 * p.hp as f64 / sp.max_hp.max(1) as f64)
                    .sum::<f64>()
            });
            (a - b) / (a + b).max(0.01)
        })
    }

    fn forced(&mut self, mut state: State) -> State {
        while matches!(state.phase, BattlePhase::Switch { .. }) {
            let [a, b] = self.actions(&state);
            if (a.len(), b.len()) != (1, 1) {
                break;
            }
            state = self.step(&state, [&a[0], &b[0]]);
        }
        state
    }

    // One external-sampling traversal. Utilities are always in P1 space.
    fn visit(&mut self, state: State, layer: u8, player: usize) -> f64 {
        if let Some(score) = terminal_utility(&state) {
            return score;
        }
        if layer == self.depth {
            return self.leaf(state);
        }
        let actions = self.actions(&state);
        let key = Public::new(&state, layer, actions.clone());
        let id = *self.nodes.entry(key).or_insert_with(|| {
            let id = self.policy.len();
            self.policy.push(actions.each_ref().map(|a| Policy {
                regret: vec![0.; a.len()],
                sum: vec![0.; a.len()],
                samples: 0,
            }));
            id
        });
        let own = normalize(&self.policy[id][player].regret);
        let opp = &mut self.policy[id][1 - player];
        let sigma = normalize(&opp.regret);
        for (s, p) in opp.sum.iter_mut().zip(&sigma) {
            *s += p;
        }
        opp.samples += 1;
        let fixed = draw(&sigma, self.stream.unit());
        let mut values = Vec::with_capacity(own.len());
        for i in 0..own.len() {
            let pair = if player == 0 {
                [&actions[0][i], &actions[1][fixed]]
            } else {
                [&actions[0][fixed], &actions[1][i]]
            };
            let child = self.step(&state, pair);
            let child = self.forced(child);
            values.push(self.visit(child, layer + 1, player));
        }
        let value: f64 = values.iter().zip(own).map(|(x, p)| x * p).sum();
        for x in &mut values {
            *x = if player == 0 { *x - value } else { value - *x };
        }
        self.updates.push((id, values));
        value
    }

    fn train(&mut self, state: &State) {
        for side in 0..2 {
            self.visit(state.clone(), 0, side);
            // Each occurrence of a merged public state used the same
            // pre-traversal policy, independent of sibling evaluation order.
            for (id, delta) in self.updates.drain(..) {
                for (r, x) in self.policy[id][side].regret.iter_mut().zip(delta) {
                    *r += x;
                }
            }
        }
    }

    fn report(&self) {
        let mut groups: Vec<_> = self.nodes.iter().collect();
        groups.sort_by_key(|(k, id)| {
            (
                k.layer,
                std::cmp::Reverse(self.policy[**id].iter().map(|p| p.samples).sum::<usize>()),
                **id,
            )
        });
        for (k, &id) in groups {
            for (side, policy) in self.policy[id].iter().enumerate() {
                if policy.samples == 0 {
                    continue;
                }
                let avg = normalize(&policy.sum);
                let mut order: Vec<_> = (0..avg.len()).collect();
                order.sort_by(|&a, &b| avg[b].total_cmp(&avg[a]));
                print!(
                    "candidate {} {} {} {} {} {} ",
                    k.layer,
                    id,
                    side,
                    k.actions[0].len(),
                    k.actions[1].len(),
                    policy.samples
                );
                for i in order {
                    print!(" {i}={:.8}", avg[i]);
                }
                println!(
                    " active={:?} wind={:?} flags={:?}",
                    k.active, k.wind, k.flags
                );
            }
        }
    }
}

fn main() {
    let start = Instant::now();
    let args: Vec<_> = env::args().collect();
    assert_eq!(
        args.len(),
        11,
        "INPUT ROW COL ROWS COLS PAIRS SEED DEPTH ROLLOUT SECONDS"
    );
    let [r, c, m, n, count, seed, depth, rollout, seconds]: [usize; 9] =
        std::array::from_fn(|i| args[i + 2].parse().unwrap());
    assert!((1..=2).contains(&depth) && rollout <= 6 && (1..=60).contains(&seconds));
    let dir = Path::new(&args[1]);
    let ctx = abi::decode_static_context(&fs::read(dir.join("ctx.bin")).unwrap()).unwrap();
    let root = abi::decode_persistent_state(&fs::read(dir.join("state.bin")).unwrap()).unwrap();
    let mut run = Run {
        ctx,
        scratch: TurnScratch::new(),
        stream: SplitMix64(seed as u64),
        nodes: Default::default(),
        policy: vec![],
        updates: vec![],
        phases: 0,
        depth: depth as u8,
        rollout,
    };
    let [a, b] = run.actions(&root);
    let ready = start.elapsed();
    let mut pairs = 0;
    let mut trials = 0;
    while pairs < count && trials < 100 * count && start.elapsed().as_secs() < seconds as u64 {
        trials += 1;
        let state = run.step(&root, [&a[r], &b[c]]);
        let state = run.forced(state);
        if terminal_utility(&state).is_some()
            || run.actions(&state).each_ref().map(|a| a.len()) != [m, n]
        {
            continue;
        }
        run.train(&state);
        pairs += 1;
        if run.nodes.len() > 8192 {
            break;
        }
    }
    let elapsed = start.elapsed();
    println!("training root={r},{c} shape={m},{n} pairs={pairs} trials={trials} phases={} infosets={} seed={seed} depth={depth} rollout={rollout} prepare_s={:.6} train_s={:.6} total_s={:.6}",
        run.phases,run.nodes.len(),ready.as_secs_f64(),(elapsed-ready).as_secs_f64(),elapsed.as_secs_f64());
    assert!(pairs > 0, "no sample at requested dimensions");
    run.report();
}
