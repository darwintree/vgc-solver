//! Finite-horizon lower game for sustained direct damage. Positive HP
//! intervals are independent. After each attack we cover all successor HP
//! for each possible survivor set, then minimize over those sets per roll.
//! Thus no multiplayer HP order assumption enters the result.
mod axes;
mod focus;
mod hit;
mod pressure;
mod program;
mod reprice;

use super::{
    model::{Action, Band, Cmd, Game, PASS},
    race::Race,
    Certificate, Stats,
};
use axes::Axes;
use hit::Hits;
use program::{Builder, Group, Program, Scratch};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

const ONE: u32 = 1 << 30;
type Hp = [u8; 4];

fn mask(h: Hp) -> u8 {
    h.iter()
        .enumerate()
        .fold(0, |m, (i, &x)| m | ((x != 0) as u8) << i)
}

struct Env<'a> {
    g: &'a Game,
    horizon: usize,
    ax: Axes,
    hits: Hits,
    pressure: pressure::Pressure,
    side: usize,
    rows: [Vec<Action>; 16],
}

fn supported(g: &Game) -> bool {
    let Some(t) = g.turns.first() else {
        return false;
    };
    if g.root.mask() != 15
        || g.reduced[15] != g.legal
        || g.max.iter().any(|&h| h > 512)
        || g.turns
            .iter()
            .any(|u| u.heal != [0; 4] || u.grassy != t.grassy || u.rank != t.rank)
    {
        return false;
    }
    // Admission of the enclosing direct model already checked occupancy,
    // one PP per turn, no recurrent effects and the supported move kinds.
    for (i, m) in g.moves.iter().enumerate().take(16) {
        if m.initial_pp == 0 {
            continue;
        }
        if (!m.guard && !m.attack())
            || m.fake
            || m.conditional
            || m.boost != 0
            || (!m.recoil && m.num != 0)
            || m.accuracy > 100
        {
            return false;
        }
        if m.attack() && t.rank[i] >= 4 * 65536 {
            return false;
        }
        if m.guard && t.rank[i] < 4 * 65536 {
            return false;
        }
        if (0..i).any(|j| i / 4 != j / 4 && g.moves[j].initial_pp > 0 && t.rank[i] == t.rank[j]) {
            return false;
        }
    }
    true
}

// A recoil-free attack can keep the user alive under focused fire.
// This estimate selects extra rows only. All prices use the actual rolls.
fn exposed(g: &Game, i: usize) -> bool {
    let mut hp = g.root.hp[i].hi;
    for j in [i ^ 2, i ^ 3] {
        let hit = (4 * j..4 * j + 4)
            .filter(|&k| g.moves[k].attack() && g.moves[k].initial_pp > 0)
            .map(|k| {
                g.damage(&g.turns[0], &g.root, Cmd((4 * k + i) as u8))
                    .normal[15]
            })
            .max()
            .unwrap_or_default();
        hp = hp.saturating_sub(hit);
    }
    hp == 0
}

// If we all Protect, the slowest of our users can fail even with a fresh
// streak. No other fresh attempt can fail in this direct model.
fn last_guard(g: &Game, row: Action) -> Option<Cmd> {
    let last = row
        .into_iter()
        .filter(|&a| a != PASS)
        .min_by_key(|a| g.turns[0].rank[a.index()])?;
    g.moves[last.index()].guard.then_some(last)
}

pub(super) fn candidates(g: &Game, side: usize, m: usize, horizon: u8, wide: bool) -> Vec<Action> {
    select(g, side, m, horizon, wide, horizon)
}

fn select(g: &Game, side: usize, m: usize, horizon: u8, wide: bool, attack_pp: u8) -> Vec<Action> {
    let mut b = g.root;
    for i in 0..4 {
        if m & (1 << i) == 0 {
            b.hp[i] = Band::default()
        }
    }
    let mut best = [[None; 4]; 4];
    let mut alternative = best;
    let spare =
        std::array::from_fn::<_, 4, _>(|i| wide || m != 15 || (i / 2 == side && exposed(g, i)));
    // A faster finisher can beat a stronger attack if an opponent
    // would otherwise KO our last attacker before it can act.
    let mut first = [[None; 4]; 4];
    let solo = (m & (3 << (side * 2))).is_power_of_two();
    let rank = &g.turns[0].rank;
    let pairs = &g.reduced[m][side];
    for a in pairs.iter().flatten().copied() {
        if a == PASS {
            continue;
        }
        let mv = g.moves[a.index()];
        if !mv.attack() || a.target() / 2 == side || mv.initial_pp < attack_pp {
            continue;
        }
        let v = u32::from(g.damage(&g.turns[0], &b, a).normal[0]) * u32::from(mv.accuracy);
        let x = &mut best[a.user()][a.target()];
        if x.is_none_or(|(old, _)| old < v) {
            *x = Some((v, a))
        }
        if solo && v > 0 {
            let z = &mut first[a.user()][a.target()];
            let key = (rank[a.index()], v);
            if z.is_none_or(|(previous, _)| previous < key) {
                *z = Some((key, a));
            }
        }
        if spare[a.user()] && !mv.recoil {
            let y = &mut alternative[a.user()][a.target()];
            if y.is_none_or(|(old, _)| old < v) {
                *y = Some((v, a))
            }
        }
    }
    pairs
        .iter()
        .copied()
        .filter(|p| {
            let legal = p.iter().all(|&a| {
                if a == PASS {
                    return true;
                }
                let mv = g.moves[a.index()];
                // The grid skips a turn after each attempt, even on failure.
                if mv.guard {
                    return mv.initial_pp >= horizon.div_ceil(2);
                }
                best[a.user()][a.target()].is_some_and(|(_, w)| a == w)
                    || first[a.user()][a.target()].is_some_and(|(_, w)| a == w)
                    || alternative[a.user()][a.target()].is_some_and(|(_, w)| a == w)
            });
            if !legal || m != 15 {
                return legal;
            }
            // Root rows are shared with the concrete prefix. A failed
            // attempt there can be followed by a fresh one immediately.
            let Some(last) = last_guard(g, *p) else {
                return true;
            };
            g.moves[last.index()].initial_pp >= 1 + horizon / 2
                || g.reduced[m][side ^ 1].iter().all(|reply| {
                    reply
                        .iter()
                        .any(|&a| a != PASS && rank[a.index()] < rank[last.index()])
                })
        })
        .collect()
}

impl<'a> Env<'a> {
    fn new(g: &'a Game, side: usize, horizon: u8, level: u8, wide: bool) -> Option<Self> {
        if !supported(g) || !(1..=3).contains(&level) {
            return None;
        }
        let ax = Axes::new(g, side, horizon, level)?;
        let hits = Hits::new(g, &ax, side, level);
        let rows = std::array::from_fn(|m| candidates(g, side, m, horizon, wide));
        Some(Self {
            g,
            horizon: usize::from(horizon),
            ax,
            hits,
            pressure: pressure::Pressure::new(g, side),
            side,
            rows,
        })
    }

    // Extend only the concrete search, after all reusable layers are built.
    // The layers never spend these short attacks. The prefix may use each
    // until the elapsed turns could have exhausted it. Guard reservations
    // still need to cover the entire suffix.
    fn extend_prefix(&mut self) {
        let moves = &self.g.moves[8 * self.side..8 * self.side + 8];
        if moves
            .iter()
            .any(|m| m.attack() && usize::from(m.initial_pp) < self.horizon)
        {
            for row in select(self.g, self.side, 15, self.horizon as u8, true, 1) {
                if !self.rows[15].contains(&row) {
                    self.rows[15].push(row);
                }
            }
        }
    }

    // The concrete prefix tracks successes. Reserve PP for alternate
    // turns after any potentially failing attempt, even if we spent
    // one PP on every turn up to and including this one. Apply this
    // argument at the last such attempt of each move along a path.
    fn allowed(&self, row: Action, prior: u8, ply: usize) -> bool {
        if ply >= self.horizon
            || row.iter().any(|a| {
                let m = self.g.moves[a.index()];
                m.attack() && usize::from(m.initial_pp) <= ply
            })
        {
            return false;
        }
        let guards = self.guards(row);
        if ply == 0 || guards == 0 {
            return guards & prior == 0;
        }
        let risk = prior | last_guard(self.g, row).map_or(0, |a| 1 << a.user());
        let spent = ply + 1;
        let required = spent + (self.horizon - spent).div_ceil(2);
        row.into_iter().all(|a| {
            let m = self.g.moves[a.index()];
            !m.guard || risk & (1 << a.user()) == 0 || usize::from(m.initial_pp) >= required
        })
    }

    fn guards(&self, a: Action) -> u8 {
        a.iter().fold(0, |m, &a| {
            if self.g.moves[a.index()].guard {
                m | (1 << a.user())
            } else {
                m
            }
        })
    }

    // A repeated attack proof can continue beyond the coarser layer's
    // remaining turns, up to the original PP-safe direct horizon.
    fn race_floor(&self, race: &Race, k: usize, active: u8, elapsed: usize, out: &mut [u32; 16]) {
        let friendly = 3 << (2 * self.side);
        let bit = active & !friendly;
        let lone = (active & friendly).is_power_of_two() && bit.count_ones() == 2;
        if !lone && (!bit.is_power_of_two() || active & friendly == 0) {
            return;
        }
        let h = self.ax.decode(k);
        let mut b = self.g.root;
        b.hp = std::array::from_fn(|i| self.ax.spans[i][h[i] as usize]);
        b.guard = [0; 4];
        if lone {
            let prices = self.pressure.prices(b, elapsed);
            for (prior, x) in out.iter_mut().enumerate() {
                *x = (*x).max(prices.get(prior as u8));
            }
            return;
        }
        let mut val = [0; 2];
        // Any positive initial streak allows at most the initial run of
        // blocks starting at one, coupled on the same Protect tape.
        for (j, x) in val.iter_mut().enumerate() {
            b.guard[bit.trailing_zeros() as usize] = j as u8;
            *x = (race.score(b, elapsed) * f64::from(ONE)) as u32;
        }
        for (j, x) in out.iter_mut().enumerate() {
            *x = (*x).max(val[usize::from((j as u8 & bit) > 0)]);
        }
    }
}

struct Partition {
    groups: Vec<Group>,
    prices: Vec<(usize, [u32; 16])>,
    scratch: Scratch,
}

// Use the caller as worker zero.
fn parallel<T: Send, F: Fn(usize, &mut T) + Sync>(slices: &mut [T], job: F) {
    let (first, others) = slices.split_first_mut().unwrap();
    std::thread::scope(|scope| {
        let run = &job;
        for (i, s) in others.iter_mut().enumerate() {
            scope.spawn(move || run(i + 1, s));
        }
        run(0, first);
    });
}

// Both solvers price the same original fixed opening pairs. Index rows
// by their original legal IDs, even when the supports are disjoint.
pub(super) fn merge(best: &mut Certificate, rows: Vec<usize>, scores: Vec<Vec<f64>>) {
    assert_eq!(rows.len(), scores.len());
    for (row, cells) in rows.into_iter().zip(scores) {
        assert_eq!(cells.len(), best.scores[0].len());
        if let Some(i) = best.rows.iter().position(|&r| r == row) {
            for (x, y) in best.scores[i].iter_mut().zip(cells) {
                *x = x.max(y);
            }
        } else {
            best.rows.push(row);
            best.scores.push(cells);
        }
    }
}

// Keep the same teardown and verification margin if a quick grid hands
// the remaining time back to the ordinary direct solver.
pub(super) fn search_end(started: Instant, deadline: Instant) -> Instant {
    let reserve = (deadline.saturating_duration_since(started) / 20)
        .min(std::time::Duration::from_millis(40));
    deadline - reserve
}

pub(super) fn run(
    g: &Game,
    side: usize,
    workers: usize,
    level: u8,
    deadline: Instant,
    started: Instant,
) -> Option<Certificate> {
    if !(1..=3).contains(&level) {
        return None;
    }
    // A quick grid leaves the budget to the ordinary direct solver.
    let focus_after = started + deadline.saturating_duration_since(started) / 8;
    let deadline = search_end(started, deadline);
    let mut best = sweep(
        g,
        side,
        workers,
        1,
        deadline,
        (level == 1).then_some(focus_after),
    )?;
    for refinement in 2..=level {
        if best.stats.stop.is_some() || Instant::now() >= deadline {
            break;
        }
        let Some(next) = sweep(
            g,
            side,
            workers,
            refinement,
            deadline,
            (level == refinement).then_some(focus_after),
        ) else {
            break;
        };
        merge(&mut best, next.rows, next.scores);
        best.stats.stop = next.stats.stop;
        best.stats.states += next.stats.states;
        best.stats.values += next.stats.values;
        best.stats.solves += next.stats.solves;
        best.stats.transitions += next.stats.transitions;
        best.stats.projections += next.stats.projections;
        best.stats.hits += next.stats.hits;
        best.stats.refinements += usize::from(next.stats.finished_depth > 0);
    }
    best.stats.search_time = started.elapsed();
    Some(best)
}

fn sweep(
    g: &Game,
    side: usize,
    workers: usize,
    level: u8,
    deadline: Instant,
    focus_after: Option<Instant>,
) -> Option<Certificate> {
    let horizon = g
        .root
        .critical_pp
        .iter()
        .copied()
        .filter(|&x| x > 0)
        .fold(g.turns.len().min(12) as u8, u8::min);
    if horizon < 4 {
        return None;
    }
    let mut env = Env::new(g, side, horizon, level, level > 1)?;
    let prior = g
        .root
        .guard
        .iter()
        .enumerate()
        .fold(0, |m, (i, &s)| m | (u8::from(s != 0) << i));
    let mut rows = env.rows[15]
        .iter()
        .filter(|&&r| env.guards(r) & prior == 0)
        .map(|r| g.legal[side].iter().position(|p| p == r).unwrap())
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return None;
    }
    let cols = g.legal[1 - side].len();
    let mut scores = vec![vec![0.; cols]; rows.len()];
    let race = Race::new(g, side);
    let mut partitions = (0..workers)
        .map(|_| Partition {
            groups: vec![],
            prices: vec![],
            scratch: Scratch::default(),
        })
        .collect::<Vec<_>>();
    let ax = &env.ax;
    let program = Program::new(&env);
    let mut stats = Stats {
        direct: true,
        grid: true,
        direct_pool: workers - 1,
        compact: true,
        factored: true,
        relaxed_reply_pp: true,
        horizon: g.turns.len() as u8,
        ..Default::default()
    };
    // No move increases HP. Mixed-radix indices of all successors are
    // therefore <= the initial index. Keep each depth of the small value
    // array, but discard the much larger graphs one batch at a time.
    let mut layers = vec![vec![0u32; 16 * ax.size + 2]; horizon as usize];
    for layer in &mut layers {
        layer[1] = ONE;
    }
    let batch = match level {
        1 => ax.size,
        2 => 896,
        _ => 512,
    };
    // In the single batch we may put any axis first for grouping.
    // Keep original layer addresses and the root as the last index.
    let (axis, block) = if level == 1 && ax.size >= 1024 {
        Builder::new(&env, &program).grouping(deadline)
    } else {
        (0, 7)
    };
    let width = ax.spans[axis].len();
    let stride: usize = ax.spans[..axis].iter().map(Vec::len).product();
    // Move that digit to the fastest-varying position in the walk.
    // Axis 0 gives the identity in the multi-batch case.
    let permute = |ix: usize| {
        let k = ix / width;
        (k / stride * width + ix % width) * stride + k % stride
    };
    'sweep: for lo in (0..ax.size).step_by(batch) {
        let hi = ax.size.min(lo + batch);
        let ops = AtomicUsize::new(0);
        const LIMIT: usize = 1 << 26;
        let cursor = AtomicUsize::new(lo);
        parallel(&mut partitions, |_, part| {
            part.groups.clear();
            let mut compiler = Builder::new(&env, &program);
            while Instant::now() < deadline && ops.load(Ordering::Relaxed) <= LIMIT {
                let start = cursor.fetch_add(block, Ordering::Relaxed);
                if start >= hi {
                    break;
                }
                let keys = (start..hi.min(start + block)).map(permute);
                let n = compiler.build_group(keys, &mut part.groups);
                ops.fetch_add(n, Ordering::Relaxed);
            }
            part.prices.clear();
            part.prices.extend(
                part.groups
                    .iter()
                    .flat_map(Group::indices)
                    .map(|ix| (ix, [0; 16])),
            );
        });
        stats.values += ops.load(Ordering::Relaxed);
        stats.states += partitions.iter().map(|p| p.prices.len()).sum::<usize>();
        if stats.states < hi {
            stats.stop = Some(if ops.load(Ordering::Relaxed) > LIMIT {
                "capacity"
            } else {
                "time"
            });
            break;
        }
        for d in 1..=horizon {
            let prev = &layers[d as usize - 1];
            // The final batch contains the root. It may also publish
            // shorter horizons, since the game starts with at least as
            // much PP and has constant ranks and rules.
            if hi == ax.size {
                let (_, root) = partitions
                    .iter()
                    .filter_map(|p| p.groups.last().map(Group::last))
                    .find(|&(ix, _)| ix + 1 == hi)?;
                let current = root.prices(side, prev, prior);
                debug_assert_eq!(current.len(), rows.len() * cols);
                for (cell, v) in scores.iter_mut().flatten().zip(current) {
                    *cell = f64::max(*cell, v);
                }
                stats.finished_depth = d;
            }
            if d == horizon {
                break;
            }
            if Instant::now() >= deadline {
                stats.stop = Some("time");
                break 'sweep;
            }
            let elapsed = usize::from(horizon - d);
            let done = AtomicUsize::new(0);
            parallel(&mut partitions, |_, part| {
                let mut completed = 0;
                for group in &part.groups {
                    if Instant::now() >= deadline {
                        break;
                    }
                    completed += group.evaluate(
                        side,
                        prev,
                        &mut part.prices[completed..],
                        &mut part.scratch,
                        |ix, active, out| env.race_floor(&race, ix, active, elapsed, out),
                    );
                }
                done.fetch_add(completed, Ordering::Relaxed);
            });
            if done.load(Ordering::Relaxed) != hi - lo {
                stats.stop = Some("time");
                break 'sweep;
            }
            let next = &mut layers[d as usize];
            for p in &partitions {
                for (ix, v) in &p.prices {
                    next[16 * ix + 2..16 * ix + 18].copy_from_slice(v);
                }
            }
        }
    }
    for p in &partitions {
        stats.solves += p.scratch.solves;
        stats.hits += p.scratch.hits;
    }
    drop(partitions);
    if stats.finished_depth == horizon {
        let first = env.rows[15].len();
        env.extend_prefix();
        for &row in &env.rows[15][first..] {
            if env.allowed(row, prior, 0) {
                rows.push(g.legal[side].iter().position(|&r| r == row).unwrap());
                scores.push(vec![0.; cols]);
            }
        }
        reprice::refine(
            &env,
            &rows,
            &mut scores,
            &layers[layers.len() - 1],
            &layers[layers.len() - 2],
            &mut stats,
            deadline,
        );
        if focus_after.is_some_and(|t| Instant::now() >= t) && Instant::now() < deadline {
            focus::deepen(&env, &race, &mut scores, &layers, &mut stats, deadline);
        }
        if Instant::now() >= deadline {
            stats.stop = Some("time");
        }
    }

    Some(Certificate {
        rows,
        scores,
        stats,
    })
}

#[cfg(test)]
mod tests;
