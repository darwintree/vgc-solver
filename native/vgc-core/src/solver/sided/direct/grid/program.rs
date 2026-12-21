//! Compile a turn into minima and rational averages. At each additional
//! turn of lookahead only the continuation array needs to change.
use super::{mask, Cmd, Env, Hits, Hp, ONE, PASS};
use crate::solver::matrix::MatrixScratch;
use rustc_hash::FxHashMap as Map;
use std::sync::Arc;

fn subsets(mask: u8) -> impl Iterator<Item = u8> {
    std::iter::successors(Some(0u8), move |&x| {
        (x != mask).then_some(x.wrapping_sub(mask) & mask)
    })
}

// Only attempts at Protect by an opponent can change a cell when
// the enemy history changes. All HP tuples of a layout share this map.
#[derive(Default)]
struct Changes {
    cells: Vec<usize>,
    columns: Vec<(usize, u8)>,
}

#[derive(Default)]
pub(super) struct Scratch {
    temp: Vec<u32>,
    matrix: Vec<f64>,
    lp: MatrixScratch,
    pub solves: usize,
    pub hits: usize,
    rows: Vec<f64>,
    indices: Vec<usize>,
    costs: Vec<u64>,
}
#[derive(Clone, Copy, Default, Hash, PartialEq, Eq)]
struct Op {
    a: u32,
    b: u32,
    w: u32,
}
// For a Q30 weighted mean and a 16-bit denominator the numerator
// is < 2^46. Rounding the Q63 reciprocal up adds < 2^-17 to the quotient,
// less than one remainder unit (>= 2^-16). This preserves exact floors.
static FACTOR: [u64; 65536] = {
    let mut f = [0; 65536];
    let mut d = 1;
    while d < f.len() {
        f[d] = (1u64 << 63).div_ceil(d as u64);
        d += 1;
    }
    f
};

#[inline]
fn average_floor(num: u64, total: u32) -> u32 {
    debug_assert!(total > 0 && total <= u32::from(u16::MAX));
    debug_assert!(num <= u64::from(ONE) * u64::from(total));
    ((u128::from(num) * u128::from(FACTOR[total as usize])) >> 63) as u32
}

pub(super) struct Graph {
    base: u32,
    ops: Vec<Op>,
    ends: Vec<usize>,
    matrix: Vec<u32>,
    picks: Vec<u8>,
    active: u8,
    n: usize,
    changes: Option<Arc<Changes>>,
}
// Each nonzero bucket points into this Graph's own topologically sorted ops.
// Check all three fields on collision. Only the index is duplicated.
#[derive(Default)]
struct Intern {
    slots: Vec<u32>,
}
impl Intern {
    fn reset(&mut self) {
        if self.slots.is_empty() {
            self.slots.resize(256, 0);
        }
        self.slots.fill(0);
    }

    #[inline(always)]
    fn hash(op: Op) -> usize {
        let x = op.a.wrapping_mul(0x9e3779b1) ^ op.b.wrapping_mul(0x85ebca77) ^ op.w;
        x.wrapping_mul(0x27d4eb2d).rotate_left(16) as usize
    }

    #[cold]
    fn grow(&mut self, ops: &[Op]) {
        let cap = self.slots.len() * 2;
        self.slots.resize(cap, 0);
        self.slots.fill(0);
        for (i, &item) in ops.iter().enumerate() {
            let mut index = Self::hash(item) & (cap - 1);
            while self.slots[index] != 0 {
                index = (index + 1) & (cap - 1);
            }
            self.slots[index] = i as u32 + 1;
        }
    }

    #[inline(always)]
    fn intern(&mut self, t: &mut Graph, item: Op) -> u32 {
        if t.ops.len() * 2 >= self.slots.len() {
            self.grow(&t.ops);
        }
        let mask = self.slots.len() - 1;
        let mut index = Self::hash(item) & mask;
        loop {
            let id = self.slots[index];
            if id == 0 {
                let i = t.ops.len() as u32;
                t.ops.push(item);
                self.slots[index] = i + 1;
                return t.base + i;
            }
            if t.ops[id as usize - 1] == item {
                return t.base + (id - 1);
            }
            index = (index + 1) & mask;
        }
    }
}

#[derive(Default)]
struct Memo {
    keys: Vec<u64>,
    values: Vec<u32>,
}
impl Memo {
    const CAP: usize = 8192;
    fn reset(&mut self) {
        if self.keys.is_empty() {
            self.keys.resize(Self::CAP, 0);
            self.values.resize(Self::CAP, 0);
        }
        self.keys.fill(0);
    }
    #[inline(always)]
    fn slot(key: u64) -> usize {
        ((key ^ key.rotate_left(19)).wrapping_mul(0x9e3779b97f4a7c15)
            >> (64 - Self::CAP.trailing_zeros())) as usize
    }
}

// 0/1 are terminal scores. 2..18 are leaves, addressed relative to hp*16.
// Other indices name the first live, unblocked attack of a particular suffix.
const FIRST: u32 = 18;
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Step {
    table: u8,
    changes: u8,
    next: [u32; 4],
}
struct Cell {
    step: [u32; 4],
    them: u8,
}
#[derive(Default)]
struct Layout {
    picks: Vec<u8>,
    cells: Vec<Cell>,
    cols: usize,
    changes: Arc<Changes>,
}
pub(super) struct Program {
    layout: [Layout; 16],
    steps: Vec<Step>,
}
impl Program {
    pub fn new(e: &Env) -> Self {
        let mut steps = vec![Step::default(); FIRST as usize];
        let mut intern = Map::default();
        let layout = std::array::from_fn(|m| {
            let mut l = Layout::default();
            if m & 3 == 0 || m & 12 == 0 {
                return l;
            }
            let cols = &e.g.reduced[m][1 - e.side];
            l.cols = cols.len();
            let shift = 2 * (1 - e.side);
            for &r in &e.rows[m] {
                let ours = e.guards(r);
                l.picks.push(ours);
                for &c in cols {
                    let mut guards = ours | e.guards(c);
                    let mut cmd = [r[0], r[1], c[0], c[1]];
                    cmd.sort_unstable_by_key(|a| e.g.turns[0].rank[a.index()]);
                    let mut q = 0;
                    for a in cmd {
                        if a != PASS && e.g.moves[a.index()].attack() {
                            q = (q << 8) | (a.0 as u32 + 1);
                        }
                    }
                    if q == 0 {
                        // With no pending attack, the slowest living
                        // member fails to block regardless of streak.
                        // Opposing bits track actual success. Our own
                        // bits track attempts, since the grid skips the
                        // following turn regardless of success.
                        let last = cmd.into_iter().find(|&a| a != PASS).unwrap();
                        if last.user() / 2 != e.side {
                            guards &= !(1 << last.user());
                        }
                    }
                    let them = (guards >> shift) & 3;
                    let mut step = [0; 4];
                    for failed in 0..=them {
                        if failed & !them == 0 {
                            step[failed as usize] = Self::compile(
                                e,
                                m as u8,
                                q,
                                guards ^ (failed << shift),
                                &mut intern,
                                &mut steps,
                            );
                        }
                    }
                    l.cells.push(Cell { step, them });
                }
            }
            let mut bits = vec![0u8; l.cols];
            let mut changes = Changes::default();
            for (k, c) in l.cells.iter().enumerate() {
                if c.them != 0 {
                    changes.cells.push(k);
                    bits[k % l.cols] |= c.them;
                }
            }
            changes.columns = bits
                .into_iter()
                .enumerate()
                .filter(|&(_, mask)| mask != 0)
                .collect();
            l.changes = Arc::new(changes);
            l
        });
        Self { layout, steps }
    }

    // Ranks are static and distinct. Check the live mask before
    // resolving an aim and before selecting a solo damage table.
    fn compile(
        e: &Env,
        m: u8,
        mut queue: u32,
        guard: u8,
        intern: &mut Map<Step, u32>,
        steps: &mut Vec<Step>,
    ) -> u32 {
        while queue != 0 {
            let c = Cmd((queue as u8) - 1);
            queue >>= 8;
            let i = c.user();
            let mut j = c.target();
            if m & (1 << j) == 0 && i / 2 != j / 2 {
                j ^= 1;
            }
            if m & (1 << i) == 0 || m & (1 << j) == 0 || guard & (1 << j) != 0 {
                continue;
            }
            let alone = m & (1 << (i ^ 1)) == 0 && e.g.moves[c.index()].respects;
            let table = c.aim(j).0 + if alone { 64 } else { 0 };
            // Low bit: target KO. High bit: user KO from recoil. The
            // native engine awards a double KO against the final foe
            // to the attacker. A friendly target has no such effect.
            let next = std::array::from_fn(|k| {
                let after = m & !(((k as u8 >> 1) << i) | ((k as u8 & 1) << j));
                if k & 1 != 0 && i / 2 != j / 2 && after & (1 << (j ^ 1)) == 0 {
                    return (i / 2 == e.side) as u32;
                }
                if k & 2 != 0 && after & (1 << (i ^ 1)) == 0 {
                    return (i / 2 != e.side) as u32;
                }
                Self::compile(e, after, queue, guard, intern, steps)
            });
            // A slot can change again through recoil or a redirected
            // attack. Include every possible survivor set. On the last
            // hit we may immediately group rolls by the final grid bin.
            let future = next.iter().fold(0, |m, &id| m | steps[id as usize].changes);
            let changes = Hits::changes(e.g, c.aim(j)) & e.hits.refined;
            let step = Step {
                table: table | (u8::from(future & changes != 0) << 7),
                changes: changes | future,
                next,
            };
            return *intern.entry(step).or_insert_with(|| {
                steps.push(step);
                steps.len() as u32 - 1
            });
        }
        guard as u32 + 2
    }
}

pub(super) struct Builder<'a> {
    env: &'a Env<'a>,
    program: &'a Program,
    t: Graph,
    map: Intern,
    cache: Memo,
    order: Vec<u32>,
}
const GRAPH_LIMIT: usize = 1 << 18;

impl<'a> Builder<'a> {
    pub fn new(env: &'a Env<'a>, program: &'a Program) -> Self {
        Self {
            env,
            program,
            t: Graph::empty(),
            map: Intern::default(),
            cache: Memo::default(),
            order: vec![],
        }
    }
    #[inline(always)]
    fn op(&mut self, a: u32, b: u32, wa: u16, tot: u16) -> u32 {
        if a == b {
            return a;
        }
        if tot == 0 && (a < 2 || b < 2) {
            if a == 0 || b == 0 {
                return 0;
            }
            return if a == 1 { b } else { a };
        }
        let (a, b, w) = if a < b { (a, b, wa) } else { (b, a, tot - wa) };
        let op = Op {
            a,
            b,
            w: ((tot as u32) << 16) | (w as u32),
        };
        self.map.intern(&mut self.t, op)
    }

    #[inline(always)]
    fn rec(&mut self, h: u32, id: u32) -> u32 {
        if id < FIRST {
            return if id < 2 {
                id
            } else {
                self.env.ax.key(self.env.hits.leave(h.to_le_bytes())) as u32 * 16 + id
            };
        }
        let key = (id as u64) << 32 | u64::from(h);
        let slot = Memo::slot(key);
        if self.cache.keys[slot] == key {
            return self.cache.values[slot];
        }
        let v = self.expand(h, id);
        self.cache.keys[slot] = key;
        self.cache.values[slot] = v;
        v
    }

    fn expand(&mut self, h: u32, id: u32) -> u32 {
        if self.t.ops.len() >= GRAPH_LIMIT {
            return 0;
        }
        let step = &self.program.steps[id as usize];
        let c = Cmd(step.table & 63);
        let i = c.user();
        let j = c.target();
        let t = &self.env.hits.tables[step.table as usize];
        let mut val = 0;
        let bytes = h.to_le_bytes();
        for (weight, total, outcomes) in t.outcomes(bytes[i], bytes[j]) {
            // Multiple feasible results of this very same roll are
            // alternatives, even if the unrevealed HPs were correlated.
            let mut a = 1;
            for &(delta, dead) in outcomes {
                let b = self.rec(h - delta, step.next[usize::from(dead)]);
                a = if a == 1 { b } else { self.op(a, b, 0, 0) };
                if a == 0 {
                    break;
                }
            }
            val = if weight == total {
                a
            } else {
                self.op(a, val, weight, total)
            };
        }
        val
    }

    // A positive prior streak implies success probability in [0, 1/3].
    // Price both endpoints, recursively for each simultaneous attempt.
    fn uncertain(&mut self, h: u32, cell: &Cell, failed: u8, maybe: u8) -> u32 {
        if maybe == 0 {
            return self.rec(h, cell.step[failed as usize]);
        }
        let bit = maybe & maybe.wrapping_neg();
        let a = self.uncertain(h, cell, failed | bit, maybe ^ bit);
        if a == 0 {
            return 0;
        }
        let b = self.uncertain(h, cell, failed, maybe ^ bit);
        let c = self.op(b, a, 1, 3);
        self.op(a, c, 0, 0)
    }

    pub fn build(&mut self, h: Hp) -> Graph {
        self.map.reset();
        self.cache.reset();
        let mut graph = self.append(h);
        graph.schedule(&self.t.ops, &mut self.order);
        self.t.ops.clear();
        graph
    }

    // All leaf addresses are absolute, and rec's key includes all four
    // HP bins and the complete compiled suffix. They remain valid until
    // we finish the entire group. No numeric prices are cached here.
    fn append(&mut self, h: Hp) -> Graph {
        let m = mask(h) as usize;
        let h = u32::from_le_bytes(self.env.hits.enter(h));
        let l = &self.program.layout[m];
        self.t.base = (self.env.ax.size * 16 + 2) as u32;
        self.t.active = m as u8;
        self.t.n = l.cols;
        if !l.cells.is_empty() {
            self.t.picks = l.picks.clone();
            self.t.changes = Some(Arc::clone(&l.changes));
            self.t.matrix.reserve_exact(l.cells.len() * 4);
            for cell in &l.cells {
                let them = cell.them;
                let mut out = [0; 4];
                let mut choices = them;
                loop {
                    out[choices as usize] = self.uncertain(h, cell, 0, choices);
                    if choices == 0 {
                        break;
                    }
                    choices = (choices - 1) & them;
                }
                self.t
                    .matrix
                    .extend_from_slice(&std::array::from_fn::<_, 4, _>(|i| out[i & them as usize]));
            }
        }
        let mut graph = std::mem::replace(&mut self.t, Graph::empty());
        // Keep the unscheduled storage for the next board.
        std::mem::swap(&mut self.t.ops, &mut graph.ops);
        graph
    }

    // Probe short lines through the middle of the grid, looking for a
    // dimension where attacks frequently reach identical continuations.
    // This only changes the grouping, never the set of boards or prices.
    pub fn grouping(&mut self, deadline: std::time::Instant) -> (usize, usize) {
        let spans = self.env.ax.spans.each_ref().map(Vec::len);
        let center = spans.map(|n| n / 2);
        let mut best = (usize::MAX, 0, 1);
        for axis in 0..4 {
            let width = spans[axis].min(16);
            if width < 3 {
                continue;
            }
            self.map.reset();
            self.cache.reset();
            for k in 0..width {
                if std::time::Instant::now() >= deadline {
                    self.t.ops.clear();
                    return (best.1, best.2);
                }
                let mut h = center.map(|x| x as u8);
                h[axis] = (k + (spans[axis] - width) / 2) as u8;
                self.append(h);
            }
            let cost = self.t.ops.len() / width;
            self.t.ops.clear();
            if cost < best.0 {
                best = (cost, axis, width);
            }
        }
        (best.1, best.2)
    }

    pub fn build_group(
        &mut self,
        indices: impl Iterator<Item = usize> + Clone,
        out: &mut Vec<Group>,
    ) -> usize {
        self.map.reset();
        self.cache.reset();
        let mut boards = Vec::with_capacity(indices.size_hint().0);
        for ix in indices.clone() {
            let graph = self.append(self.env.ax.decode(ix));
            boards.push((ix, graph));
        }
        let ops = self.t.ops.len();
        // In an uncapped group, each individual DAG is a subgraph.
        // If the shared graph touches the single-board limit, compile
        // separately so the cap has exactly its original meaning.
        if ops >= GRAPH_LIMIT && boards.len() > 1 {
            self.t.ops.clear();
            let mut total = 0;
            for ix in indices {
                let graph = self.build(self.env.ax.decode(ix));
                total += graph.ops.len();
                out.push(Group {
                    boards: vec![(ix, graph)],
                });
            }
            return total;
        }
        let ((_, last), rest) = boards.split_last_mut().unwrap();
        last.schedule(&self.t.ops, &mut self.order);
        self.t.ops.clear();
        for (_, g) in rest {
            g.remap(&self.order);
        }
        out.push(Group { boards });
        ops
    }
}

// The final board owns the shared instruction tape. Only this board
// can be the root, so its standalone prices() also execute the full tape.
pub(super) struct Group {
    boards: Vec<(usize, Graph)>,
}

impl Group {
    pub fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.boards.iter().map(|p| p.0)
    }
    pub fn last(&self) -> (usize, &Graph) {
        let (ix, g) = self.boards.last().unwrap();
        (*ix, g)
    }
    pub fn evaluate(
        &self,
        side: usize,
        prev: &[u32],
        out: &mut [(usize, [u32; 16])],
        s: &mut Scratch,
        mut finish: impl FnMut(usize, u8, &mut [u32; 16]),
    ) -> usize {
        assert!(out.len() >= self.boards.len());
        self.last().1.execute(prev, &mut s.temp);
        for ((ix, g), (_, values)) in self.boards.iter().zip(out) {
            g.quote(side, prev, values, s);
            finish(*ix, g.active, values);
        }
        self.boards.len()
    }
}

impl Graph {
    fn empty() -> Self {
        Self {
            base: 0,
            ops: vec![],
            ends: vec![],
            matrix: vec![],
            picks: vec![],
            active: 0,
            n: 0,
            changes: None,
        }
    }

    // Group instructions by source arrays and arithmetic so we don't branch
    // on either in the hot loop at every depth. Operands are sorted (a < b).
    // Runs 0,1 use only leaves. Repeat groups of four after that:
    // mixed min, local min, mixed average, local average.
    fn schedule(&mut self, ops: &[Op], order: &mut Vec<u32>) {
        if ops.is_empty() {
            return;
        }
        let base = self.base;
        order.clear();
        order.push(0); // All leaves precede every local instruction.
        for op in ops {
            let avg = u32::from(op.w != 0);
            let run = if op.b < base {
                avg
            } else {
                let first = 2 + 2 * avg + u32::from(op.a >= base);
                let dependency = |k: u32| order[k.saturating_sub(base - 1) as usize];
                let earliest = dependency(op.a).max(dependency(op.b));
                // Same-run dependencies are legal because placement is stable.
                first + earliest.saturating_sub(first).div_ceil(4) * 4
            };
            if self.ends.len() <= run as usize {
                self.ends.resize(run as usize + 1, 0);
            }
            self.ends[run as usize] += 1;
            order.push(run);
        }
        let mut start = 0;
        for count in &mut self.ends {
            let len = *count;
            *count = start;
            start += len;
        }
        // Replace each run number by the new output index as we go.
        // Internal operands use local offsets. Matrix entries keep the
        // original leaf / intermediate distinction at the base boundary.
        self.ops.resize(ops.len(), Op::default());
        for (i, op) in ops.iter().enumerate() {
            let pos = &mut self.ends[order[i + 1] as usize];
            let input = |k: u32| {
                if k < base {
                    k
                } else {
                    order[(k - base + 1) as usize]
                }
            };
            self.ops[*pos] = Op {
                a: input(op.a),
                b: input(op.b),
                w: op.w,
            };
            order[i + 1] = *pos as u32;
            *pos += 1;
        }
        self.remap(order);
    }
    fn remap(&mut self, order: &[u32]) {
        let base = self.base;
        for v in &mut self.matrix {
            if *v >= base {
                *v = base + order[(*v - base + 1) as usize];
            }
        }
    }

    #[inline(always)]
    fn run<const LEAF_A: bool, const LEAF_B: bool, const AVG: bool>(
        &self,
        start: usize,
        end: usize,
        prev: &[u32],
        temp: &mut [u32],
    ) {
        for (i, op) in self.ops[start..end].iter().enumerate() {
            let a = if LEAF_A {
                prev[op.a as usize]
            } else {
                temp[op.a as usize]
            };
            let b = if LEAF_B {
                prev[op.b as usize]
            } else {
                temp[op.b as usize]
            };
            temp[start + i] = if AVG {
                let w = op.w & 65535;
                let total = op.w >> 16;
                let num = u64::from(a) * u64::from(w) + u64::from(b) * u64::from(total - w);
                average_floor(num, total)
            } else {
                a.min(b)
            };
        }
    }

    fn execute(&self, prev: &[u32], temp: &mut Vec<u32>) {
        if temp.len() < self.ops.len() {
            temp.resize(self.ops.len(), 0);
        }
        let mut start = 0;
        for (run, &end) in self.ends.iter().enumerate() {
            match run {
                0 => self.run::<true, true, false>(start, end, prev, temp),
                1 => self.run::<true, true, true>(start, end, prev, temp),
                _ => match (run - 2) % 4 {
                    0 => self.run::<true, false, false>(start, end, prev, temp),
                    1 => self.run::<false, false, false>(start, end, prev, temp),
                    2 => self.run::<true, false, true>(start, end, prev, temp),
                    _ => self.run::<false, false, true>(start, end, prev, temp),
                },
            }
            start = end;
        }
    }

    #[inline]
    fn read(&self, temp: &[u32], prev: &[u32], k: u32) -> u32 {
        if k >= self.base {
            temp[(k - self.base) as usize]
        } else {
            prev[k as usize]
        }
    }

    fn fill(&self, side: usize, prev: &[u32], prior: u8, s: &mut Scratch) {
        s.matrix.clear();
        let q = ((prior >> (2 * (1 - side))) & 3) as usize;
        let n = self.n;
        for (i, &guards) in self.picks.iter().enumerate() {
            if prior & guards != 0 {
                continue;
            }
            for cell in self.matrix[i * n * 4..(i + 1) * n * 4].chunks_exact(4) {
                s.matrix
                    .push(f64::from(self.read(&s.temp, prev, cell[q])) / f64::from(ONE))
            }
        }
    }

    fn zero_cap(&self, prev: &[u32], temp: &[u32], q: usize, last: &mut usize) -> bool {
        let capped = |j: usize| {
            self.matrix
                .chunks_exact(4 * self.n)
                .all(|r| self.read(temp, prev, r[4 * j + q]) == 0)
        };
        if capped(*last) {
            return true;
        }
        for j in 0..self.n {
            if self.read(temp, prev, self.matrix[4 * j + q]) == 0 && capped(j) {
                *last = j;
                return true;
            }
        }
        false
    }

    // Compute the current integer floor for every response. Unchanged
    // columns retain exactly these prices for the rest of this evaluation.
    fn price(matrix: &[f64], n: usize, plan: &[(usize, u64)], costs: &mut Vec<u64>) -> u32 {
        costs.resize(n, 0);
        // Cells are exact multiples of 2^-30 in [0,1]. Signed i32
        // conversion keeps all bits and permits packed conversions.
        let units = |cell: f64| (cell * f64::from(ONE)) as i32 as u64;
        let (&(first, w), rest) = plan.split_first().unwrap();
        for (v, &cell) in costs.iter_mut().zip(&matrix[first * n..][..n]) {
            *v = w * units(cell);
        }
        for &(i, w) in rest {
            for (v, &cell) in costs.iter_mut().zip(&matrix[i * n..][..n]) {
                *v += w * units(cell);
            }
        }
        (*costs.iter().min().unwrap() >> 32) as u32
    }

    // Return the floor, the Protect slots required by the witness and
    // a bit set of opposing histories certified by that same witness.
    fn solve_masks(
        &self,
        prev: &[u32],
        s: &mut Scratch,
        own: u8,
        q: u8,
        targets: u8,
    ) -> (u32, u8, u8) {
        let n = self.n;
        let matrix = if own == 0 {
            &s.matrix
        } else {
            s.rows.clear();
            s.indices.clear();
            for (i, (&guard, row)) in self.picks.iter().zip(s.matrix.chunks_exact(n)).enumerate() {
                if own & guard == 0 {
                    s.rows.extend_from_slice(row);
                    s.indices.push(i);
                }
            }
            &s.rows
        };
        let mut covered = 1u8 << q;
        if matrix.is_empty() {
            return (0, 0, covered | targets);
        }
        s.solves += 1;
        let Some((best, floor, mut plan)) = super::super::mixture::grid_plan(matrix, n, &mut s.lp)
        else {
            let v = super::super::mixture::safe(matrix, n, &mut s.lp);
            return ((v * f64::from(ONE)) as u32, u8::MAX, covered);
        };
        let pure = (floor * f64::from(ONE)) as u32;
        // A pure best row has already been priced against every column
        // by grid_plan. No column costs are needed if no other history
        // is being considered.
        if targets == 0 && plan.len() == 1 && plan[0].0 == best {
            let row = if own == 0 { best } else { s.indices[best] };
            return (pure, self.picks[row], covered);
        }
        let mut value = Self::price(matrix, n, &plan, &mut s.costs);
        if value < (floor * f64::from(ONE)) as u32 {
            plan.clear();
            plan.push((best, 1u64 << 32));
            value = Self::price(matrix, n, &plan, &mut s.costs);
        }
        let mut used = 0;
        for (i, _) in &mut plan {
            if own != 0 {
                *i = s.indices[*i];
            }
            used |= self.picks[*i];
        }
        let mut pending = targets;
        while pending != 0 {
            let t = pending.trailing_zeros() as u8;
            pending &= pending - 1;
            let ok = self
                .changes
                .as_ref()
                .unwrap()
                .columns
                .iter()
                .all(|&(j, bits)| {
                    if (t ^ q) & bits == 0 {
                        return true;
                    }
                    // Re-solve near binding replies, including rounding ties.
                    // This affects work selection only. Accept a changed column
                    // only after checking its actual integer payoff below.
                    if (s.costs[j] >> 32) <= u64::from(value) + 8 {
                        return false;
                    }
                    let mut score = 0u64;
                    for &(i, w) in &plan {
                        let k = self.matrix[(i * n + j) * 4 + t as usize];
                        score += w * u64::from(self.read(&s.temp, prev, k));
                    }
                    (score >> 32) >= u64::from(value)
                });
            if ok {
                covered |= 1 << t;
            }
        }
        (value, used, covered)
    }

    #[cfg(test)]
    pub fn evaluate(&self, side: usize, prev: &[u32], out: &mut [u32; 16], s: &mut Scratch) {
        self.execute(prev, &mut s.temp);
        self.quote(side, prev, out, s);
    }

    fn quote(&self, side: usize, prev: &[u32], out: &mut [u32; 16], s: &mut Scratch) {
        if self.picks.is_empty() {
            return;
        }
        let friendly = self.active & (3 << (2 * side));
        let shift = 2 * (1 - side);
        let opposing = (self.active & !friendly) >> shift;
        let mut done = 0u16;
        let mut first = true;
        let mut zero = 0;
        for q in subsets(opposing) {
            let enemy = q << shift;
            if subsets(friendly).all(|own| done & (1 << (own | enemy)) != 0) {
                continue;
            }
            // Nonnegative scores and a zero column imply zero for every
            // restriction on the proving side, regardless of other replies.
            if self.zero_cap(prev, &s.temp, q as usize, &mut zero) {
                for own in subsets(friendly) {
                    let i = own | enemy;
                    if done & (1 << i) == 0 {
                        out[i as usize] = 0;
                        s.hits += 1;
                    }
                }
                continue;
            }
            if first {
                first = false;
                s.matrix.resize(self.matrix.len() / 4, 0.);
                for (v, cell) in s.matrix.iter_mut().zip(self.matrix.chunks_exact(4)) {
                    *v = f64::from(self.read(&s.temp, prev, cell[q as usize])) / f64::from(ONE);
                }
            } else {
                for &i in &self.changes.as_ref().unwrap().cells {
                    s.matrix[i] =
                        f64::from(self.read(&s.temp, prev, self.matrix[4 * i + q as usize]))
                            / f64::from(ONE);
                }
            }
            // Visit less restricted row sets first. A witness stays legal
            // after deleting rows if none of its positive rows is deleted.
            for own in subsets(friendly) {
                if done & (1 << (own | enemy)) != 0 {
                    continue;
                }
                let mut targets = 0;
                for t in subsets(opposing) {
                    if t > q && done & (1 << (own | (t << shift))) == 0 {
                        targets |= 1 << t;
                    }
                }
                let (value, used, mut covered) = self.solve_masks(prev, s, own, q, targets);
                while covered != 0 {
                    let other = (covered.trailing_zeros() as u8) << shift;
                    covered &= covered - 1;
                    let extra = if value == 0 {
                        friendly & !own
                    } else {
                        friendly & !own & !used
                    };
                    for subset in subsets(extra) {
                        let i = other | own | subset;
                        if done & (1 << i) == 0 {
                            out[i as usize] = value;
                            done |= 1 << i;
                            s.hits += usize::from(other != enemy || subset != 0);
                        }
                    }
                }
            }
        }
    }

    pub fn prices(&self, side: usize, prev: &[u32], prior: u8) -> Vec<f64> {
        let mut s = Scratch::default();
        self.execute(prev, &mut s.temp);
        self.fill(side, prev, prior, &mut s);
        s.matrix
    }
}

#[test]
fn rational_averages_round_down_at_both_ends_of_each_denominator() {
    for d in 1..=u16::MAX {
        let denominator = u64::from(d);
        let max = u64::from(ONE) * denominator;
        for num in [
            0,
            denominator - 1,
            denominator,
            max - denominator,
            max - 1,
            max,
        ] {
            assert_eq!(
                u64::from(average_floor(num, u32::from(d))),
                num / denominator
            );
        }
    }
}

#[test]
fn guard_witness_is_repriced_if_a_slack_reply_becomes_binding() {
    // Matching pennies plus a third reply whose price depends on both
    // opponents' Protect streaks. One of the proving rows requires a guard.
    let prev = [0, ONE, ONE * 3 / 4, ONE / 8];
    for side in 0..2 {
        let mut graph = Graph::empty();
        graph.active = 15;
        graph.n = 3;
        graph.base = 4;
        let guard = 1 << (2 * side);
        graph.picks = vec![0, guard];
        graph.matrix = [[1; 4], [0; 4], [2, 3, 0, 2], [0; 4], [1; 4], [2, 3, 0, 2]].concat();
        graph.changes = Some(Arc::new(Changes {
            cells: vec![2, 5],
            columns: vec![(2, 3)],
        }));
        let mut out = [u32::MAX; 16];
        let mut scratch = Scratch::default();
        graph.evaluate(side, &prev, &mut out, &mut scratch);
        for (mask, &v) in out.iter().enumerate() {
            let history = mask >> (2 * (1 - side)) & 3;
            let expected = if mask as u8 & guard == 0 {
                [ONE / 2, ONE / 8, 0, ONE / 2][history]
            } else {
                0
            };
            assert_eq!(v, expected);
        }
    }
}

#[test]
fn scheduled_dag_preserves_each_integer_floor_and_output() {
    let min = |a, b| Op { a, b, w: 0 };
    let average = |a, b| Op {
        a,
        b,
        w: (3 << 16) | 1,
    };
    // An independent late leaf pair, a same-run dependency and repeated
    // switches between minima and averages. Expose every result as a cell.
    let ops = [
        average(2, 3), // 5
        min(2, 5),
        min(3, 6),
        min(3, 4),
        min(5, 7),
        average(0, 8),
        average(5, 10),
        min(4, 11),
        average(2, 12),
        min(11, 13),
        average(9, 14),
    ];
    let mut graph = Graph::empty();
    graph.base = 5;
    graph.matrix = (0..graph.base + ops.len() as u32).collect();
    graph.schedule(&ops, &mut vec![]);
    let mut temp = vec![ONE; ops.len()];
    for prev in [[0, ONE, 11, 20, 17], [0, ONE, ONE - 1, 13, ONE / 2]] {
        graph.execute(&prev, &mut temp);
        let mut expected = prev.to_vec();
        for op in ops {
            let a = expected[op.a as usize];
            let b = expected[op.b as usize];
            expected.push(if op.w == 0 { a.min(b) } else { (a + 2 * b) / 3 });
        }
        for (&cell, value) in graph.matrix.iter().zip(expected) {
            assert_eq!(graph.read(&temp, &prev, cell), value);
        }
    }
}

#[test]
fn last_respects_retargets_after_two_faints_before_orb_cost() {
    use super::{tests::model, Band};
    let mut g = model();
    g.root.hp[0] = Band::point(12);
    g.moves[4].respects = true;
    g.orb[2] = 20;
    for t in &mut g.turns {
        for i in 0..4 {
            t.rank[4 * i] = 400 - 10 * i as i32;
        }
    }
    for (k, d) in g.damage.iter_mut().enumerate() {
        let amount = match (k / 26 % 64, k % 2) {
            (3, _) => 100, // 0 hits 3 for 71 actual damage. 23 recoil KOs 0.
            (18, 1) => 8,  // Solo 1 redirects from 3 to 2.
            (18, 0) => 7,
            (33, _) => 1, // 2 redirects from 0 to 1 and pays 20.
            _ => 0,
        };
        d.normal = [amount; 16];
        d.crit = d.normal;
    }
    let e = Env::new(&g, 1, 6, 2, true).unwrap();
    let r = e.rows[15]
        .iter()
        .position(|a| *a == [Cmd(32), Cmd(49)])
        .unwrap();
    let c = g.legal[0]
        .iter()
        .position(|a| *a == [Cmd(3), Cmd(19)])
        .unwrap();
    let p = Program::new(&e);
    let l = &p.layout[15];
    let cell = &l.cells[r * l.cols + c];
    let start = p.steps[cell.step[0] as usize];
    let solo = p.steps[start.next[3] as usize];
    assert_eq!(solo.table, 18 | 64 | 128);
    assert_eq!(solo.changes, 1 << 2);
    assert_eq!(p.steps[solo.next[0] as usize].table, 33);
    let mut prev = vec![0; 16 * e.ax.size + 2];
    prev[1] = ONE;
    for ix in 0..e.ax.size {
        let h = e.ax.decode(ix);
        if mask(h) == 6 && h[2] == e.ax.id[2][75] {
            prev[16 * ix + 2] = ONE;
        }
    }
    let graph = Builder::new(&e, &p).build(e.ax.decode(e.ax.size - 1));
    assert_eq!(graph.prices(1, &prev, 0)[r * l.cols + c], 1.);
}
