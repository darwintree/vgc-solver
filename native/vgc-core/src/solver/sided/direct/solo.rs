//! Finite-horizon lower proof for one attacker against two opponents.
//!
//! Compare an easier and a harder position for the solo player. In the
//! harder one the solo has no more HP, and the foes have a superset of
//! survivors with at least as much HP and no longer Protect streaks.
//! Our move is always a cost-free attack. Use the same move in the easier
//! position, redirecting a missing target. Each easier reply has a harder
//! representative independent of our row. Replace ally aims (even empty
//! ones) and fill extra live slots with cost-free attacks at us.
//!
//! Couple common order ties by deleting actors from a random permutation.
//! Protect precedes our attack, hence cannot be last. A hit redirected in
//! the easier position can damage another foe there, but cannot cost us
//! HP. A common foe which acts only in the harder position was already
//! lost in the easier one. A common recoil hit costs the same if we survive
//! both, and killing the solo ends play in the attacker's favour. No foe
//! benefits from losing its partner. This preserves the order step by step,
//! including a self-KO before our attack. Induct on turns, using the SAME
//! attack restriction in 1v1. For unequal streaks use the mixture described
//! in Search::value. The order is on the comparison game's value,
//! not on the quality of the numerical bounds found at different points.

use super::model::{Action, Band, Board, Cmd, Game, PASS};
use super::race::Race;
use super::{safe, MatrixScratch};
use rustc_hash::FxHashMap;
use std::time::Instant;

const MAX_STATES: usize = 1 << 17;
const GRID: u16 = 8;
const DUEL_SLOTS: usize = 1 << 14;

struct Plan {
    rows: Vec<Action>,
    replies: Vec<Action>,
}

// Every representative attacks the lone target or guards. Coupling the
// accuracy draws and both damage tables preserves the solo HP order.
// A recoil attack cannot represent a cost-free attack.
fn covers(g: &Game, a: Cmd, b: Cmd) -> bool {
    if a == b {
        return true;
    }
    let (m, n) = (g.moves[a.index()], g.moves[b.index()]);
    if !m.attack() || m.recoil || !n.attack() {
        return false;
    }
    if b.target() / 2 == b.user() / 2 {
        return true;
    }
    let t = &g.turns[0];
    let y = g.damage(t, &g.root, b);
    if y.normal[0] == 0 {
        return true;
    }
    let x = g.damage(t, &g.root, a);
    !n.recoil
        && t.rank[a.index()] == t.rank[b.index()]
        && m.accuracy >= n.accuracy
        && x.normal.iter().zip(y.normal).all(|(&u, v)| u >= v)
        && x.crit.iter().zip(y.crit).all(|(&u, v)| u >= v)
}

fn representatives(g: &Game, solo: usize, foe: usize) -> Option<Vec<Cmd>> {
    let mut kept = Vec::new();
    for k in 4 * foe..4 * foe + 4 {
        let m = g.moves[k];
        if m.initial_pp == 0 {
            continue;
        }
        let c = Cmd((4 * k + if m.guard { foe } else { solo }) as u8);
        if kept.iter().any(|&a| covers(g, a, c)) {
            continue;
        }
        kept.retain(|&a| !covers(g, c, a));
        kept.push(c);
    }
    kept.iter()
        .any(|c| {
            let m = g.moves[c.index()];
            m.attack() && !m.recoil
        })
        .then_some(kept)
}

// Compile all three masks together. Check the actual reduced command
// lists, including the empty ally aims in the two possible duels.
fn plans(g: &Game, solo: usize) -> Option<[Plan; 3]> {
    let side = solo / 2;
    let f = (side ^ 1) * 2;
    let depth = g.turns.len();
    for i in [solo, f, f + 1] {
        let moves = &g.moves[i * 4..i * 4 + 4];
        if g.orb[i] != 0
            || !moves
                .iter()
                .any(|m| m.attack() && usize::from(m.initial_pp) >= depth)
            || moves.iter().any(|m| {
                m.initial_pp > 0
                    && (m.boost != 0
                        || m.fake
                        || m.conditional
                        || (!m.recoil && m.num != 0)
                        || (i != solo && m.respects)
                        || m.guard == m.attack())
            })
        {
            return None;
        }
    }
    let options = [
        representatives(g, solo, f)?,
        representatives(g, solo, f + 1)?,
    ];
    let mut plans = std::array::from_fn(|_| Plan {
        rows: Vec::new(),
        replies: Vec::new(),
    });
    for (index, plan) in plans.iter_mut().enumerate() {
        let live = index + 1;
        let mask = (1 << solo) | (live << f);
        let legal = &g.reduced[mask];
        for k in 4 * solo..4 * solo + 4 {
            let m = g.moves[k];
            if m.initial_pp == 0 || !m.attack() || m.recoil {
                continue;
            }
            for j in 0..2 {
                if live & (1 << j) != 0 {
                    let mut row = [PASS; 2];
                    row[solo % 2] = Cmd((k * 4 + f + j) as u8);
                    if !legal[side].contains(&row) {
                        return None;
                    }
                    plan.rows.push(row);
                }
            }
        }
        let choices = |j: usize| -> &[Cmd] {
            if live & (1 << j) == 0 {
                &[PASS]
            } else {
                &options[j]
            }
        };
        for &a in choices(0) {
            for &b in choices(1) {
                if !legal[side ^ 1].contains(&[a, b]) {
                    return None;
                }
                plan.replies.push([a, b]);
            }
        }
        // Test the heaviest immediate pressure first. A column of zero
        // guarantees already fixes the lower matrix value at zero.
        plan.replies.sort_by_cached_key(|pair| {
            std::cmp::Reverse(
                pair.iter()
                    .filter(|c| g.moves[c.index()].attack())
                    .map(|&c| u32::from(g.damage(&g.turns[0], &g.root, c).normal[0]))
                    .sum::<u32>(),
            )
        });
        if plan.rows.is_empty()
            || legal[side ^ 1].iter().any(|reply| {
                !plan
                    .replies
                    .iter()
                    .any(|pair| covers(g, pair[0], reply[0]) && covers(g, pair[1], reply[1]))
            })
        {
            return None;
        }
    }
    Some(plans)
}

// One cache per immutable direct game and orientation. The solo's previous
// streak is never read. The fixed stages and turn tables belong to the game.
pub(super) struct Solo {
    side: usize,
    books: [Option<[Plan; 3]>; 2],
    duel: Option<Race>,
    memo: FxHashMap<u64, f64>,
    leaves: Vec<(u64, f64)>,
}

impl Solo {
    pub(super) fn new(g: &Game, side: usize) -> Self {
        let supported = side < 2
            && (1..=16).contains(&g.turns.len())
            && g.max.iter().all(|&max| max <= 512)
            && g.turns
                .iter()
                .all(|t| t.grassy == 0 && t.heal == [0; 4] && t.rank == g.turns[0].rank);
        let books: [_; 2] = std::array::from_fn(|i| {
            if supported {
                plans(g, 2 * side + i)
            } else {
                None
            }
        });
        let duel = books.iter().any(Option::is_some).then(|| {
            // Compile only the attack-only duels we can actually enter.
            // Race must grant the relaxed opponent Protect at every ply,
            // even when its original PP would imply an earlier open turn.
            let mut restricted = g.clone();
            for actions in &mut restricted.reduced {
                actions[side].clear();
            }
            for (slot, book) in books.iter().enumerate() {
                if let Some(book) = book {
                    for (k, plan) in book[..2].iter().enumerate() {
                        let mask = (1 << (2 * side + slot)) | (1 << (2 * (side ^ 1) + k));
                        restricted.reduced[mask][side].clone_from(&plan.rows);
                    }
                }
            }
            for m in &mut restricted.moves {
                if m.guard && m.initial_pp != 0 {
                    m.initial_pp = g.turns.len() as u8;
                }
            }
            Race::new(&restricted, side)
        });
        Self {
            side,
            books,
            duel,
            memo: FxHashMap::default(),
            leaves: Vec::new(),
        }
    }

    pub(super) fn score(
        &mut self,
        g: &Game,
        b: Board,
        ply: usize,
        lp: &mut MatrixScratch,
        deadline: Instant,
    ) -> f64 {
        if self.side > 1 || ply == 0 || ply >= g.turns.len() || Instant::now() >= deadline {
            return 0.;
        }
        let own = b.mask() & (3 << (2 * self.side));
        if !own.is_power_of_two() || b.mask().count_ones() != 3 {
            return 0.;
        }
        let solo = own.trailing_zeros() as usize;
        let (Some(book), Some(duel)) = (&self.books[solo % 2], &self.duel) else {
            return 0.;
        };
        for (i, h) in b.hp.iter().enumerate() {
            if h.lo > h.hi
                || h.hi > g.max[i]
                || (h.hi > 0 && (h.lo == 0 || b.attack[i] != g.root.attack[i] || b.guard[i] > 6))
            {
                return 0.;
            }
        }
        if let Some(k) = b.critical_index(solo) {
            if k / 4 != solo
                || usize::from(b.critical_pp[solo]) + ply < usize::from(g.moves[k].initial_pp)
            {
                return 0.;
            }
        }
        if self.leaves.is_empty() {
            self.leaves.resize(DUEL_SLOTS, (0, 0.));
        }
        let mut search = Search {
            g,
            solo,
            foe: 2 * (self.side ^ 1),
            plan: &book[2],
            duel,
            leaves: &mut self.leaves,
            remaining: MAX_STATES - self.memo.len(),
            memo: &mut self.memo,
            lp,
            deadline,
            stopped: false,
            visits: 0,
        };
        search.value(b, ply)
    }
}

struct Search<'a> {
    g: &'a Game,
    solo: usize,
    foe: usize,
    plan: &'a Plan,
    duel: &'a Race,
    leaves: &'a mut [(u64, f64)],
    remaining: usize,
    memo: &'a mut FxHashMap<u64, f64>,
    lp: &'a mut MatrixScratch,
    deadline: Instant,
    stopped: bool,
    visits: usize,
}

impl Search<'_> {
    // Race reads just these adverse endpoints, survivor identities, the
    // foe's exact streak and the absolute ply. Compare the entire packed
    // key on collisions. A live solo gives a nonzero key.
    fn leaf(&mut self, b: Board, ply: usize, foe: usize) -> f64 {
        let key = u64::from(b.hp[self.solo].lo)
            | (u64::from(b.hp[foe].hi) << 16)
            | (u64::from(b.guard[foe]) << 32)
            | ((self.solo as u64) << 35)
            | ((foe as u64) << 37)
            | ((ply as u64) << 39);
        let slot = (key.wrapping_mul(0x9e3779b97f4a7c15) >> (64 - DUEL_SLOTS.ilog2())) as usize;
        let entry = &mut self.leaves[slot];
        if entry.0 != key {
            *entry = (key, self.duel.score(b, ply));
        }
        entry.1
    }

    fn value(&mut self, mut b: Board, ply: usize) -> f64 {
        if self.stopped || ply >= self.g.turns.len() {
            return 0.;
        }
        let g = self.g;
        self.visits += 1;
        if self.visits % 256 == 0 && Instant::now() >= self.deadline {
            self.stopped = true;
            return 0.;
        }
        let (i, j) = (self.solo, self.foe);
        if b.hp[j].hi == 0 || b.hp[j + 1].hi == 0 {
            return self.leaf(b, ply, j + usize::from(b.hp[j].hi == 0));
        }
        // Both can attack without recoil. One remaining turn cannot win.
        if ply + 1 == g.turns.len() {
            return 0.;
        }
        // Keep zero separate. Round only after the full turn, so the
        // engine still resolves all same-turn KO and recoil alternatives.
        let hp = b.hp[i].lo;
        b.hp[i] = Band::point((hp / GRID * GRID).max(1));
        for k in [j, j + 1] {
            let h = b.hp[k].hi;
            b.hp[k] = Band::point(h.next_multiple_of(GRID).min(g.max[k]));
            // A longer streak s is covered by mixing Protect at the cap
            // with weight 3^(cap-s) and a free attack otherwise. Success
            // has the same mass, and an attack covers a failed attempt
            // (both clear the streak). Mix independently in the two slots.
            b.guard[k] = b.guard[k].min(1);
        }
        let key = u64::from(b.hp[i].lo)
            | (u64::from(b.hp[j].hi) << 16)
            | (u64::from(b.hp[j + 1].hi) << 32)
            | (u64::from(b.guard[j]) << 48)
            | (u64::from(b.guard[j + 1]) << 51)
            | ((i as u64) << 54)
            | ((ply as u64) << 56);
        if let Some(&v) = self.memo.get(&key) {
            return v;
        }
        // Reserve capacity before descending. Even the ancestors still
        // under evaluation count towards the per-solver space limit.
        if self.remaining == 0 {
            self.stopped = true;
            return 0.;
        }
        self.remaining -= 1;
        let plan = self.plan;
        let n = plan.replies.len();
        let mut matrix = [0.; 8 * 16];
        let mut rows = [0; 8];
        let mut count = 0;
        for (r, row) in plan.rows.iter().enumerate() {
            // At most one debit per turn, even if this command has been
            // used at every earlier ply. Replies keep all initial PP.
            if usize::from(g.moves[row[i % 2].index()].initial_pp) <= ply {
                continue;
            }
            rows[count] = r;
            count += 1;
        }
        if count == 0 {
            return 0.;
        }
        for (col, &reply) in plan.replies.iter().enumerate() {
            let mut zero = true;
            for (r, &index) in rows[..count].iter().enumerate() {
                let row = plan.rows[index];
                let pair = if i < 2 { [row, reply] } else { [reply, row] };
                let value = g.evaluate(i / 2, b, ply, pair, u16::MAX, |child, p| {
                    (p * self.value(child, ply + 1)).next_down().max(0.)
                });
                if self.stopped {
                    return 0.;
                }
                matrix[r * n + col] = value;
                zero &= value == 0.;
            }
            if zero {
                self.memo.insert(key, 0.);
                return 0.;
            }
        }
        let value = safe(&matrix[..count * n], n, self.lp);
        self.memo.insert(key, value);
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        context::{move_flag, GameType, MoveSpec, MoveSpecialKind, StaticContext},
        engine::{legal_side_actions, step_battle},
        solver::{
            matrix::solve_zero_sum_matrix,
            protect::tests_support::{make_ctx, make_state, poke, protect, tackle},
        },
        state::{PersistentState, TurnScratch},
    };
    use std::time::Duration;

    fn hit(power: u16) -> MoveSpec {
        MoveSpec {
            flags: move_flag::PROTECTABLE,
            base_power: power,
            ..tackle()
        }
    }

    fn guard() -> MoveSpec {
        MoveSpec {
            target: crate::context::MoveTargetType::SelfTarget,
            priority: 4,
            pp: 8,
            max_pp: 8,
            ..protect()
        }
    }

    fn recoil() -> MoveSpec {
        MoveSpec {
            recoil_num: 1,
            recoil_den: 3,
            ..hit(60)
        }
    }

    fn fixture(side: usize, slot: usize, both_guard: bool) -> (StaticContext, PersistentState) {
        let mut ours = vec![poke(vec![hit(20)]), poke(vec![hit(20)])];
        ours[slot] = poke(vec![
            MoveSpec {
                special_kind: MoveSpecialKind::LastRespects,
                ..hit(50)
            },
            MoveSpec {
                priority: 1,
                ..hit(25)
            },
            recoil(),
            guard(),
        ]);
        let mut b = vec![hit(8), hit(12), hit(18)];
        if both_guard {
            b.push(guard());
        }
        let mut theirs = vec![poke(vec![hit(12), hit(18), recoil(), guard()]), poke(b)];
        theirs[0].stats.spe = 101;
        if side == 1 {
            std::mem::swap(&mut ours, &mut theirs);
        }
        let ctx = make_ctx(GameType::Doubles, ours, theirs);
        let s = make_state(&ctx);
        (ctx, s)
    }

    fn board(g: &Game, side: usize, slot: usize) -> Board {
        let mut b = g.root;
        b.hp.fill(Band::point(8));
        b.hp[2 * side + slot] = Band::point(200);
        b.hp[2 * side + (slot ^ 1)] = Band::default();
        b
    }

    fn score(s: &mut Solo, g: &Game, b: Board, ply: usize) -> f64 {
        s.score(
            g,
            b,
            ply,
            &mut MatrixScratch::new(),
            Instant::now() + Duration::from_secs(5),
        )
    }

    // Independent two-turn price: regenerate native commands (including
    // empty aims), debit actual PP, enumerate exact events and solve the
    // unrestricted matrix at both levels. Only terminal events score.
    fn native(ctx: &StaticContext, s: &PersistentState, left: usize, side: usize) -> f64 {
        let [rows, cols] = [side, side ^ 1].map(|i| legal_side_actions(ctx, s, i));
        let mut scratch = TurnScratch::new();
        let mut cells = Vec::new();
        for a in &rows {
            for b in &cols {
                let (x, y) = if side == 0 { (a, b) } else { (b, a) };
                let step = step_battle(ctx, s, x, y, &mut scratch);
                assert_eq!(step.remaining_mass, 0.);
                let mut v = 0.;
                for o in step.outcomes {
                    v += o.prob
                        * match o.terminal {
                            Some(u) => (1. + if side == 0 { u } else { -u }) / 2.,
                            None if left > 1 => native(ctx, &o.state, left - 1, side),
                            None => 0.,
                        };
                }
                cells.push(v);
            }
        }
        solve_zero_sum_matrix(&cells, rows.len(), cols.len(), &mut MatrixScratch::new())
            .unwrap()
            .value
    }

    #[test]
    fn mixed_targets_match_full_native_two_turn_game() {
        for side in 0..2 {
            let slot = side ^ 1;
            let (mut ctx, _) = fixture(side, slot, false);
            ctx.sides[side].team[slot].moves = vec![MoveSpec {
                priority: 1,
                ..hit(60)
            }];
            ctx.sides[side ^ 1].team[0].moves = vec![hit(10), guard()];
            ctx.sides[side ^ 1].team[1].moves = vec![hit(10)];
            let mut state = make_state(&ctx);
            let g = Game::compile(&ctx, &state, 3);
            let b = board(&g, side, slot);
            for (i, p) in state
                .sides
                .iter_mut()
                .flat_map(|s| &mut s.pokemon)
                .enumerate()
            {
                p.hp = b.hp[i].lo;
                p.fainted = p.hp == 0;
                p.active_turns = 1;
            }
            let actual = score(&mut Solo::new(&g, side), &g, b, 1);
            let exact = native(&ctx, &state, 2, side);
            // Attack the guard slot with probability 2/5. The other
            // target wins with probability 2/3 against first-turn Protect.
            assert!((exact - 0.4).abs() < 1e-9, "{exact}");
            assert!((actual - exact).abs() < 1e-8, "{actual} vs {exact}");
        }
    }

    // Point HP, every reply, exact streaks, no candidate pruning or Race.
    fn reference(g: &Game, b: Board, ply: usize, memo: &mut FxHashMap<(Board, usize), f64>) -> f64 {
        if ply >= g.turns.len() {
            return 0.;
        }
        if let Some(&v) = memo.get(&(b, ply)) {
            return v;
        }
        let [ours, foes] = &g.reduced[b.mask() as usize];
        let mut cells = Vec::new();
        for &row in ours {
            let c = row[1];
            let m = g.moves[c.index()];
            if m.recoil || !m.attack() || c.target() < 2 || usize::from(m.initial_pp) <= ply {
                continue;
            }
            for &reply in foes {
                cells.push(g.evaluate(0, b, ply, [row, reply], 0, |n, p| {
                    p * reference(g, n, ply + 1, memo)
                }));
            }
        }
        let n = foes.len();
        let v = solve_zero_sum_matrix(&cells, cells.len() / n, n, &mut MatrixScratch::new())
            .unwrap()
            .value;
        memo.insert((b, ply), v);
        v
    }

    #[test]
    fn four_by_six_covers_all_forty_nine_replies_and_hp_boxes() {
        let (ctx, state) = fixture(0, 1, true);
        let g = Game::compile(&ctx, &state, 4);
        let mut s = Solo::new(&g, 0);
        let mut b = board(&g, 0, 1);
        let plan = &s.books[1].as_ref().unwrap()[2];
        assert_eq!((plan.rows.len(), plan.replies.len()), (4, 6));
        assert_eq!(g.reduced[b.mask() as usize][1].len(), 49);
        b.guard[2] = 4;
        b.guard[3] = 2;
        b.hp[1] = Band { lo: 93, hi: 97 };
        b.hp[2] = Band { lo: 2, hi: 8 };
        b.hp[3] = Band { lo: 4, hi: 8 };
        let floor = score(&mut s, &g, b, 1);
        assert!(floor > 0. && floor < 1., "{floor}");
        let mut memo = FxHashMap::default();
        for (hp, a, c) in [(93, 2, 4), (97, 8, 8), (95, 5, 7)] {
            let p = Board {
                hp: [0, hp, a, c].map(Band::point),
                ..b
            };
            let exact = reference(&g, p, 1, &mut memo);
            assert!(floor <= exact + 1e-9, "{floor} > {exact}");
        }
    }

    #[test]
    fn each_reply_has_one_representative_against_every_target_and_priority() {
        let (ctx, state) = fixture(0, 1, true);
        let g = Game::compile(&ctx, &state, 4);
        let mut b = board(&g, 0, 1);
        b.hp[1] = Band::point(95);
        b.guard[2] = 3;
        b.guard[3] = 1;
        let book = plans(&g, 1).unwrap();
        let plan = &book[2];
        let mut memo = FxHashMap::default();
        let mut column = |reply| {
            plan.rows
                .iter()
                .map(|&row| {
                    g.evaluate(0, b, 1, [row, reply], 0, |child, p| {
                        p * reference(&g, child, 2, &mut memo)
                    })
                })
                .collect::<Vec<_>>()
        };
        let representatives = plan
            .replies
            .iter()
            .copied()
            .map(&mut column)
            .collect::<Vec<_>>();
        for &reply in &g.reduced[b.mask() as usize][1] {
            let values = column(reply);
            assert!(
                representatives
                    .iter()
                    .any(|rep| { rep.iter().zip(&values).all(|(x, y)| *x <= y + 1e-9) }),
                "uncovered {reply:?}: {values:?}"
            );
        }
    }

    #[test]
    fn pp_deadline_and_admission_are_conservative() {
        let (ctx, state) = fixture(0, 1, false);
        let mut g = Game::compile(&ctx, &state, 5);
        let b = board(&g, 0, 1);
        let mut s = Solo::new(&g, 0);
        assert_eq!(
            s.score(&g, b, 1, &mut MatrixScratch::new(), Instant::now()),
            0.
        );
        assert!(s.memo.is_empty());
        assert!(score(&mut s, &g, b, 1) > 0.);
        assert_eq!(score(&mut s, &g, b, 4), 0.);
        let mut mixed = b;
        mixed.hp[2].lo = 0;
        assert_eq!(score(&mut s, &g, mixed, 1), 0.);
        let mut exhausted = b;
        exhausted.critical_move[1] = 5;
        exhausted.critical_pp[1] = 0;
        assert_eq!(score(&mut s, &g, exhausted, 1), 0.);
        for change in 0..5 {
            let mut bad = g.clone();
            match change {
                0 => bad.moves[8].respects = true,
                1 => bad.orb[1] = 1,
                2 => bad.turns[2].heal[2] = 1,
                3 => bad.moves[9].conditional = true,
                _ => bad.moves[12].boost = 1,
            }
            assert_eq!(score(&mut Solo::new(&bad, 0), &bad, b, 1), 0.);
        }
        g.moves[4].initial_pp = 2;
        g.moves[5].initial_pp = 2;
        let mut short = Solo::new(&g, 0);
        assert_eq!(score(&mut short, &g, b, 2), 0.);
        assert_eq!(score(&mut short, &g, b, 1), 0.);
    }
}
