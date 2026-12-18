//! Only materialize successors for one requested action pair. Preserve the
//! native joint outcome, including PP, field timers and move restrictions.
use super::*;
use crate::engine::{compute_equivalent_actions, step_battle_dist};

const MAX_PARTS: usize = 2048;
const MAX_CHILDREN: usize = 4096;
fn mul(a: f64, b: f64) -> f64 {
    (a * b).next_down().max(0.)
}
fn add(a: f64, b: f64) -> f64 {
    (a + b).next_down().max(0.)
}

impl Proof<'_> {
    pub(super) fn transition(
        &mut self,
        s: &State,
        own: &SideAction,
        a: &Plan,
        j: usize,
        pass: Stage,
    ) -> (f64, Vec<usize>) {
        let reply = &a.replies[j];
        let (l, r) = if self.side == 0 {
            (own, reply)
        } else {
            (reply, own)
        };
        let step = step_battle_dist(self.ctx, s, l, r, &mut self.scratch);
        self.stats.transitions += 1;
        let equiv = if self.fixed_slots {
            compute_equivalent_actions(self.ctx, s, 1 - self.side, reply, &a.replies, &step.obs)
                .to_vec()
        } else {
            Vec::new()
        };
        // Include all native probability, even branches we subsequently drop.
        let total = step
            .outcomes
            .iter()
            .fold(step.remaining_mass, |t, e| (t + e.prob).next_up())
            .max(1.);
        let mut score = 0.;
        let mut children = FxHashMap::<State, f64>::default();
        for o in step.outcomes {
            let p = (o.prob / total).next_down().max(0.);
            if let Some(u) = o.terminal {
                if u == 0. {
                    score = add(score, mul(p, 0.5))
                } else if (u > 0.) == (self.side == 0) {
                    score = add(score, p)
                }
            } else if pass.horizon > 1
                && (pass.mode == Mode::General || {
                    let team = &o.state.sides[1 - self.side];
                    team.pokemon.iter().any(|p| p.fainted)
                        && (pass.mode == Mode::Capture
                            || team
                                .pokemon
                                .iter()
                                .any(|p| !p.fainted && p.protect_streak > 0))
                })
                && p >= pass.cutoff * 0.0001
                && children.len() < MAX_CHILDREN
                && matches!(o.state.phase, BattlePhase::Turn)
            {
                self.collect(o.state, p, pass, &mut children);
            }
        }
        let mut items = children
            .into_iter()
            .filter(|x| x.1 >= pass.cutoff)
            .collect::<Vec<_>>();
        items.sort_unstable_by(|x, y| y.1.total_cmp(&x.1));
        for (s, p) in items {
            let child = Stage {
                horizon: pass.horizon - 1,
                cutoff: pass.cutoff / p,
                ..pass
            };
            score = add(score, mul(p, self.child(s, child)));
            if self.stats.stop.is_some() {
                break;
            }
        }
        ((score - 1e-10).clamp(0., 1.), equiv)
    }

    fn collect(
        &mut self,
        mut s: State,
        mut p: f64,
        pass: Stage,
        children: &mut FxHashMap<State, f64>,
    ) {
        if s.sides.iter().any(|side| {
            side.pokemon
                .iter()
                .enumerate()
                .any(|(i, mon)| !mon.fainted && side.active[i] != i as i8)
        }) {
            return;
        }
        // Native PP has already been debited. Only in a one-debit, PP-independent
        // template can counts covering the entire remaining horizon be identified.
        if self.stats.factored {
            for (i, mon) in s.sides.iter_mut().flat_map(|t| &mut t.pokemon).enumerate() {
                if !mon.fainted {
                    for (j, v) in mon.pp.iter_mut().enumerate() {
                        if *v >= pass.horizon - 1 {
                            *v = self.initial[4 * i + j];
                        }
                    }
                }
            }
        }
        // A forced second turn can still execute at zero PP. Do not rely
        // on HP analysis that filters exhausted move slots in that case.
        let project = !s.sides.iter().flat_map(|t| &t.pokemon).any(|mon| {
            mon.charging_move_idx >= 0
                && mon
                    .pp
                    .get(mon.charging_move_idx as usize)
                    .copied()
                    .unwrap_or(0)
                    == 0
        });
        // Collapse a whole axis only when the upper endpoint certifies the
        // complete positive interval. All conditional axes stay explicit.
        for i in 0..4 {
            let (side, slot) = (i / 2, i % 2);
            let Some(d) = s.sides[side].pokemon[slot].hp_dist.as_ref() else {
                continue;
            };
            let low = d.iter().map(|x| x.hp).min().unwrap_or(0);
            let high = d.iter().map(|x| x.hp).max().unwrap_or(0);
            if low > 0
                && (low == high
                    || project
                        && self
                            .analyzer
                            .is_poke_hp_range_monotone(self.ctx, &s, side, slot, low, high))
            {
                p = mul(p, d.iter().fold(0., |a, b| add(a, b.prob)).min(1.));
                let pk = &mut s.sides[side].pokemon[slot];
                pk.hp_dist = None;
                pk.hp = if side == self.side { low } else { high };
                self.stats.projections += 1;
            }
        }
        let mut parts = vec![(s, p)];
        for i in 0..4 {
            let (side, slot) = (i / 2, i % 2);
            if parts.is_empty() || parts[0].0.sides[side].pokemon[slot].hp_dist.is_none() {
                continue;
            }
            let mut next = Vec::new();
            for (mut st, v) in parts {
                let d = st.sides[side].pokemon[slot].hp_dist.take().unwrap();
                let scale = d.iter().fold(0., |a, b| (a + b.prob).next_up()).max(1.);
                for e in &*d {
                    let mass = mul(v, (e.prob / scale).next_down());
                    if mass < pass.cutoff * 0.002 || e.hp == 0 || next.len() >= MAX_PARTS {
                        continue;
                    }
                    let mut q = st.clone();
                    q.sides[side].pokemon[slot].hp = e.hp;
                    next.push((q, mass))
                }
            }
            parts = next;
        }
        for (mut s, p) in parts {
            if children.len() >= MAX_CHILDREN {
                break;
            }
            if project {
                self.project(&mut s);
            }
            s.canonicalize_in_place(self.ctx);
            let z = children.entry(s).or_default();
            *z = add(*z, p);
        }
    }

    fn project(&mut self, s: &mut State) {
        // Use the adverse end of four-HP bins. Keep full HP separate and
        // recheck monotonicity after each projection of a different axis.
        for i in 0..4 {
            let (side, slot) = (i / 2, i % 2);
            let hp = s.sides[side].pokemon[slot].hp;
            let max = self.ctx.sides[side].team[slot].max_hp;
            if hp == 0 || hp >= max {
                continue;
            }
            let dst = if side == self.side {
                (hp / 4 * 4).max(1)
            } else {
                hp.div_ceil(4).saturating_mul(4).min(max - 1)
            };
            if hp != dst
                && self.analyzer.is_poke_hp_range_monotone(
                    self.ctx,
                    s,
                    side,
                    slot,
                    hp.min(dst),
                    hp.max(dst),
                )
            {
                s.sides[side].pokemon[slot].hp = dst;
                self.stats.projections += 1;
            }
        }
    }
}
