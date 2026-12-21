// Research-only paired assay. The unaided control guides the search.
// The alternative is diagnostic only. Even with TRIAL enabled the direct
// solver exports only the proved mass of the boards it actually visited.
// One create_new lease per process in a shared immutable experiment ledger,
// charged before any samples. A crash or restart consumes a complete lease.
// 256 launches * 2048 attempts * 2^-60 = 2^-41. Draws are fresh within
// every attempt. The claim assumes independent uniform /dev/urandom words.
//
// Conditional on prior history, Q is the fixed true cell score. At a point
// root, group=0 visits disjoint nonterminal atoms. Merge identical boards
// within this action pair. Terminal wins and cheap deterministic floors b_i
// are integrated first. All calls to value, including partial answers, MUST
// bound the corresponding true continuation V_i against all legal responses.
// No statistical result can feed that oracle. Missing score contributes zero.
//
// Before draw t let D be the deterministic integral so far, including b_i
// on every unpriced board. Draw i without replacement with probability c_i/C,
// c_i <= p_i(1-b_i) in exact integer tickets, C = sum of remaining c_i.
// Observe G = C (max(b_i,L_i)-b_i)/(1-b_i), then add p_i(max(b_i,L_i)-b_i)
// to D. Even an adaptive L_i is bounded pointwise by V_i. Consequently
// E[G | past] <= sum_remaining p_i(V_i-b_i) <= Q-D.
//
// For each fixed a >= 0, the product of (G+aC)/(Q-D+aC) is a nonnegative
// supermartingale starting at 1 (define 0/0 as 1). So is their average.
// The probability of ever reaching 2^60 is <= 2^-60 by Ville's inequality.
// Invert this decreasing test in a trial q > final D. If the returned lower
// endpoint exceeds Q, the test crossed at Q. This covers every cutoff,
// including a cutoff depending on the sampled board or its proof cost.
// No CLT, independent child-policy assumptions, or floating log/pow needed.

use super::{Board, FxHashMap, Solver};
use std::fs::File;
use std::io::{self, BufReader, Read};

const UNIT: u64 = 1 << 52;

#[derive(Debug, Default)]
pub struct ChanceTrial {
    pub candidate: f64,     // joint-confidence lower endpoint, >= deterministic
    pub deterministic: f64, // same visits, all unproved gains zero
    pub baseline: f64,      // before the first random draw
    pub estimate: f64,      // descriptive mean of D + G, never a certificate
    pub radius: f64,        // max(estimate - candidate, 0) rounded up
    pub states: usize,      // distinct nonterminal boards
    pub head: usize,        // high-mass boards priced deterministically
    pub samples: usize,     // actual random draws, all distinct
    pub terminal_win: f64,
    pub covered_mass: f64,  // terminals + cheap/reused + head + sampled, raw p
    pub sampled_mass: f64,  // raw p of random draws only
    pub residual_mass: f64, // C at the start of sampling, not a raw probability
    pub cutoff: bool,
    pub audit: Vec<u8>,
    pub population: Vec<(usize, u64)>, // ordered (index, tickets) before sampling
    pub draws: Vec<ChanceDraw>,
}

#[allow(dead_code)]
#[derive(Debug)]
pub struct ChanceDraw {
    pub index: usize, // first-seen unique board index in evaluate order
    pub probability: f64,
    pub floor: f64,
    pub value: f64,
    pub before: f64,    // D
    pub remaining: f64, // C
    pub gain: f64,      // G
}

struct Child {
    board: Board,
    index: usize,
    p: f64,
    floor: f64,
    tickets: u64,
}

// Directed nonnegative operations. In particular a tiny addend cannot
// decrement a previously certified D. All ticket totals fit exactly in f64.
fn add(x: f64, y: f64) -> f64 {
    (x + y).next_down().max(x).max(y)
}

fn mul(x: f64, y: f64) -> f64 {
    if x == 1. || y == 1. {
        x * y
    } else {
        (x * y).next_down().max(0.)
    }
}

fn mass(tickets: u64) -> f64 {
    tickets as f64 / UNIT as f64
}

fn score(x: f64) -> io::Result<f64> {
    if (0.0..=1.0).contains(&x) {
        Ok(x)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid chance proof score",
        ))
    }
}

// Rejection sampling avoids modulo bias. Only consumed bytes enter the audit.
fn ticket(rng: &mut impl Read, total: u64, audit: &mut Vec<u8>) -> io::Result<u64> {
    let reject = total.wrapping_neg() % total;
    loop {
        let mut bytes = [0; 8];
        rng.read_exact(&mut bytes)?;
        audit.extend_from_slice(&bytes);
        let word = u64::from_le_bytes(bytes);
        if word >= reject {
            return Ok(word % total);
        }
    }
}

// Binary tree of exact ticket totals. Removing a board costs O(log states).
struct Pool(Vec<u64>);

impl Pool {
    fn new(population: &[(usize, u64)]) -> Self {
        let n = population.len().next_power_of_two();
        let mut sums = vec![0; n * 2];
        for (dst, &(_, weight)) in sums[n..].iter_mut().zip(population) {
            *dst = weight;
        }
        for i in (1..n).rev() {
            sums[i] = sums[2 * i] + sums[2 * i + 1];
        }
        Self(sums)
    }

    fn pop(&mut self, mut rank: u64) -> usize {
        let n = self.0.len() / 2;
        let mut i = 1;
        while i < n {
            i *= 2;
            if rank >= self.0[i] {
                rank -= self.0[i];
                i += 1;
            }
        }
        let leaf = i;
        let weight = self.0[leaf];
        while i > 0 {
            self.0[i] -= weight;
            i /= 2;
        }
        leaf - n
    }
}

fn crosses(draws: &[ChanceDraw], q: f64) -> bool {
    // Fixed mixture, one joint test. Powers of two make a*C exact.
    const OFFSETS: [f64; 8] = [0., 1. / 1024., 1. / 64., 1. / 16., 0.25, 1., 4., 16.];
    const THRESHOLD: f64 = (1u64 << 60) as f64 * OFFSETS.len() as f64;
    let mut wealth = [1.; OFFSETS.len()];
    for draw in draws {
        let gap = (q - draw.before).next_up();
        let mut total = 0.;
        for (w, a) in wealth.iter_mut().zip(OFFSETS) {
            let offset = a * draw.remaining;
            let ratio = (add(draw.gain, offset) / (gap + offset).next_up()).next_down();
            *w = mul(*w, ratio.max(0.));
            total = add(total, *w);
        }
        if total >= THRESHOLD {
            return true;
        }
    }
    false
}

impl ChanceTrial {
    fn finish(mut self) -> Self {
        self.samples = self.draws.len();
        self.candidate = self.deterministic;
        if self.samples == 0 {
            self.baseline = self.deterministic;
            self.estimate = self.deterministic;
            return self;
        }
        // Small trials often add nothing beyond the matched control. Probe
        // one score tick above it first. Only adopt tested, rejected q's.
        let probe = self.deterministic + 1. / (1u64 << 32) as f64;
        if probe < 1. && crosses(&self.draws, probe) {
            self.candidate = probe;
            let mut hi = 1.;
            for _ in 0..32 {
                let mid = self.candidate + (hi - self.candidate) * 0.5;
                if mid <= self.candidate || mid >= hi {
                    break;
                }
                if crosses(&self.draws, mid) {
                    self.candidate = mid;
                } else {
                    hi = mid;
                }
            }
        }
        self.estimate =
            self.draws.iter().map(|d| d.before + d.gain).sum::<f64>() / self.samples as f64;
        if self.estimate > self.candidate {
            self.radius = (self.estimate - self.candidate).next_up();
        }
        self
    }
}

impl Solver<'_> {
    // samples caps distinct expensive evaluations (head + draws). Use the
    // given reach directly for each, so rare draws survive local cutoffs.
    // Terminal, cache/finish probes and cheap 1v1s do not consume this cap.
    pub fn chance_trial(
        &mut self,
        own: usize,
        reply: usize,
        samples: usize,
        reach: f64,
    ) -> io::Result<ChanceTrial> {
        let g = self.g;
        let s = self.side;
        if s > 1
            || g.turns.is_empty()
            || self.depth > g.turns.len()
            || own >= g.legal[s].len()
            || reply >= g.legal[s ^ 1].len()
            || !reach.is_finite()
            || reach < 0.
            || g.root.hp.iter().any(|h| h.lo != h.hi)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid chance trial root",
            ));
        }
        let mut out = self.run_chance_trial(own, reply, samples, reach)?;
        out.cutoff |= self.chance_cutoff();
        Ok(out)
    }

    fn chance_cutoff(&self) -> bool {
        self.ended || std::time::Instant::now() >= self.deadline
    }

    fn run_chance_trial(
        &mut self,
        own: usize,
        reply: usize,
        samples: usize,
        reach: f64,
    ) -> io::Result<ChanceTrial> {
        let mut out = ChanceTrial::default();
        if self.chance_cutoff() {
            out.cutoff = true;
            return Ok(out.finish());
        }
        let g = self.g;
        let s = self.side;
        let mut pair = [g.legal[s][own], g.legal[s ^ 1][reply]];
        if s == 1 {
            pair.swap(0, 1);
        }
        let mut ids = FxHashMap::<Board, usize>::default();
        let mut children = Vec::<Child>::new();
        let mut valid = true;
        let (terminal, ambiguous) = g.evaluate_with_ambiguity(s, g.root, 0, pair, 0, |board, p| {
            if !(p > 0. && p <= 1.) || board.hp.iter().any(|h| h.lo != h.hi) {
                valid = false;
                return 0.;
            }
            let i = *ids.entry(board).or_insert_with(|| {
                let index = children.len();
                children.push(Child {
                    board,
                    index,
                    p: 0.,
                    floor: 0.,
                    tickets: 0,
                });
                index
            });
            children[i].p = add(children[i].p, p);
            0.
        });
        out.terminal_win = score(terminal)?;
        if ambiguous || !valid {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ambiguous chance atom",
            ));
        }
        drop(ids);
        out.states = children.len();
        out.deterministic = out.terminal_win;
        out.covered_mass = out.terminal_win;
        let mut total = 0u64;
        for c in &mut children {
            if self.chance_cutoff() {
                out.cutoff = true;
                return Ok(out.finish());
            }
            let p = score(c.p)?;
            let mask = c.board.mask();
            let duo = mask.count_ones() == 3 && mask & (3 << (2 * s)) == 3 << (2 * s);
            let old = self.memo.get(&(c.board, 1)).copied();
            c.floor = score(self.value(c.board, 1, 0.))?;
            out.deterministic = add(out.deterministic, mul(p, c.floor));
            let fixed = match old {
                Some((v, r)) => v >= 0.9999 || self.reusable(r, reach),
                None => duo && c.floor >= 0.95,
            };
            if mask.count_ones() == 2 || fixed || c.floor == 1. {
                out.covered_mass = add(out.covered_mass, p);
                continue;
            }
            let capacity = if c.floor == 0. {
                p
            } else {
                mul(p, (1. - c.floor).next_down())
            };
            c.tickets = (capacity * UNIT as f64) as u64;
            total += c.tickets;
            if total > UNIT {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "excess chance mass",
                ));
            }
        }
        // Below one ticket keep the integrated floor and leave the gain zero.
        children.retain(|c| c.tickets > 0);
        children.sort_unstable_by_key(|c| (std::cmp::Reverse(c.tickets), c.index));
        let mut left = if reach == 0. {
            0
        } else {
            samples.min(children.len())
        };
        // Price certainty units first. If the whole population fits, this
        // becomes a deterministic census and never opens the random device.
        while left > 0 && !self.chance_cutoff() {
            let c = &children[out.head];
            if u128::from(c.tickets) * (left as u128) < u128::from(total) {
                break;
            }
            let v = score(self.value(c.board, 1, reach))?;
            let delta = (v - c.floor).next_down().max(0.);
            out.deterministic = add(out.deterministic, mul(c.p, delta));
            out.covered_mass = add(out.covered_mass, c.p);
            total -= c.tickets;
            out.head += 1;
            left -= 1;
        }
        out.baseline = out.deterministic;
        out.residual_mass = mass(total);
        if left > 0 && !self.chance_cutoff() {
            let tail = &children[out.head..];
            out.population = tail.iter().map(|c| (c.index, c.tickets)).collect();
            let mut pool = Pool::new(&out.population);
            let mut rng = BufReader::with_capacity(8 * left.min(512), File::open("/dev/urandom")?);
            while left > 0 && !self.chance_cutoff() {
                let rank = ticket(&mut rng, total, &mut out.audit)?;
                let c = &tail[pool.pop(rank)];
                let v = score(self.value(c.board, 1, reach))?.max(c.floor);
                let delta = (v - c.floor).next_down().max(0.);
                let x = (delta / (1. - c.floor).next_up()).next_down().max(0.);
                out.draws.push(ChanceDraw {
                    index: c.index,
                    probability: c.p,
                    floor: c.floor,
                    value: v,
                    before: out.deterministic,
                    remaining: mass(total),
                    gain: mul(mass(total), x),
                });
                out.deterministic = add(out.deterministic, mul(c.p, delta));
                out.covered_mass = add(out.covered_mass, c.p);
                out.sampled_mass = add(out.sampled_mass, c.p);
                total -= c.tickets;
                left -= 1;
            }
        }
        Ok(out.finish())
    }
}

const PER_RUN: usize = 2048;
const MAX_TRIAL_START: usize = 5;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};
static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
static LEASE: std::sync::Once = std::sync::Once::new();

fn reserve() {
    let dir = std::path::PathBuf::from(std::env::var_os("LEDGER").expect("missing LEDGER"));
    for slot in 0..256 {
        let path = dir.join(format!("run-{slot}"));
        match File::create_new(path) {
            Ok(file) => {
                file.sync_all().unwrap();
                eprintln!("reserved {slot}");
                return;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("{e}"),
        }
    }
    panic!("confidence budget exhausted");
}

pub(super) struct Probe {
    min: usize,
    sample: usize,
    audit: Option<String>,
    trials: Mutex<Vec<(usize, usize, ChanceTrial)>>,
}
impl Probe {
    pub(super) fn new() -> Self {
        let env = |name, default: usize| {
            std::env::var(name)
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(default)
        };
        let min = env("TRIAL", 99);
        if min <= MAX_TRIAL_START {
            LEASE.call_once(reserve);
        }
        Self {
            min,
            sample: env("DRAWS", 256),
            audit: std::env::var("AUDIT").ok(),
            trials: Default::default(),
        }
    }
    pub(super) fn enabled(&self, level: usize) -> bool {
        self.min <= MAX_TRIAL_START
            && level >= self.min
            && ATTEMPTS.fetch_add(1, Ordering::Relaxed) < PER_RUN
    }

    fn record(&self, row: usize, col: usize, trial: ChanceTrial) -> f64 {
        let proved = trial.deterministic;
        self.trials.lock().unwrap().push((row, col, trial));
        proved
    }

    pub(super) fn report(&self, side: usize, rows: &[usize], scores: &[Vec<f64>]) {
        if self.min > MAX_TRIAL_START || scores.is_empty() {
            return;
        }
        let n = scores[0].len();
        let mut control = scores.concat();
        let mut candidate = control.clone();
        let mut lp = crate::solver::matrix::MatrixScratch::default();
        let t = self.trials.lock().unwrap();
        let mut random = 0;
        let mut samples = 0;
        let mut gain = 0.;
        let mut paid = 0;
        for (i, j, y) in t.iter() {
            random += usize::from(y.samples > 0);
            samples += y.samples;
            paid += y.samples + y.head;
            if let Some(k) = rows.iter().position(|r| r == i) {
                let z = k * n + j;
                control[z] = control[z].max(y.deterministic);
                candidate[z] = candidate[z].max(y.candidate);
                gain = f64::max(gain, candidate[z] - control[z]);
            }
        }
        let det = super::super::guarantee(&control, n, &mut lp);
        let conf = super::super::guarantee(&candidate, n, &mut lp);
        let improved = t
            .iter()
            .filter(|(_, _, y)| y.candidate > y.deterministic)
            .count();
        let zero = t
            .iter()
            .flat_map(|(_, _, y)| &y.draws)
            .filter(|d| d.gain == 0.)
            .count();
        let atoms: usize = t.iter().map(|(_, _, y)| y.states).sum();
        eprintln!("extra {side} {atoms} {zero} {improved}");
        eprintln!(
            "probe {side} {} {paid} {random} {samples} {gain:.12} {det:.12} {conf:.12}",
            t.len()
        );
        if let Some(out) = &self.audit {
            std::fs::write(format!("{out}.{side}.log"), format!("{t:?}\n")).unwrap();
        }
    }
}
impl Solver<'_> {
    pub(super) fn trial_cell(&mut self, row: usize, col: usize, k: usize) -> f64 {
        let effort = if self.broad {
            0.25 * 4f64.powi(k as i32 - 2)
        } else {
            0.5 * 2f64.powi(k as i32 - 2)
        };
        self.reply_group = if !self.broad || k >= 3 { 3 } else { u16::MAX };
        let y = self
            .chance_trial(
                row,
                col,
                self.probe.sample,
                f64::max(1. / 64., effort * (1. / 16.)),
            )
            .unwrap();
        self.probe.record(row, col, y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trial_credit_is_the_proved_mass_even_with_a_stronger_candidate() {
        let probe = Probe {
            min: 1,
            sample: 1,
            audit: None,
            trials: Default::default(),
        };
        let trial = ChanceTrial {
            deterministic: 0.25,
            candidate: 0.75,
            ..Default::default()
        };
        let scores = [vec![probe.record(7, 0, trial)]];
        probe.report(0, &[7], &scores);
        assert_eq!(scores[0][0], 0.25);
    }

    #[test]
    fn levels_outside_the_ledger_budget_stay_disabled_at_any_depth() {
        let probe = Probe {
            min: MAX_TRIAL_START + 1,
            sample: 1,
            audit: None,
            trials: Default::default(),
        };
        assert!(!probe.enabled(16));
    }
}
