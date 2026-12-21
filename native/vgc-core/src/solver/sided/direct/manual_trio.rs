//! Independent experiment for two reachable 1v2 positions. Hand-picked
//! commands, slot IDs and damage thresholds belong only to this test.
//! No score is injected into the general solver. See docs/vgc-sided-subgames.md.
use super::super::model::{Band, Board, Cmd, Game};
use super::super::{race::Race, safe, MatrixScratch};
use super::{decode_persistent_state, decode_static_context, point};
use crate::{
    abi::encode_persistent_state,
    engine::{legal_side_actions, step_battle},
    solver::sided::{read_pp, upper_and_width, validate_root},
    state::TurnScratch,
};
use rustc_hash::FxHashMap as Map;
use std::{env, fs, path::PathBuf, time::Instant};

#[path = "manual_trio_audit.rs"]
mod audit;
#[path = "manual_trio_edges.rs"]
mod edges;
#[path = "manual_trio_parent.rs"]
mod parent;

const WIN: u32 = 1 << 28;

fn lethal(h: u8, s: u8, a: u8) -> bool {
    (h <= 29 && a > 85) || (h <= 38 && s > 45)
}

#[derive(Clone, Copy)]
struct Rolls {
    parts: [(u8, u16); 32],
    n: usize,
}
impl Rolls {
    fn make(g: &Game, b: Board, k: usize, t: usize) -> Self {
        assert_eq!(g.moves[k].accuracy, 100);
        let cmd = Cmd((k * 4 + t) as u8);
        let d = g.damage(&g.turns[0], &b, cmd);
        let mut r = Self {
            parts: [(0, 0); 32],
            n: 0,
        };
        for (table, w) in [(&d.normal, 23), (&d.crit, 1)] {
            for &x in table {
                let x = u8::try_from(x).unwrap();
                if r.n != 0 && r.parts[r.n - 1].0 == x {
                    r.parts[r.n - 1].1 += w;
                } else {
                    r.parts[r.n] = (x, w);
                    r.n += 1;
                }
            }
        }
        r
    }
    #[inline]
    fn eval(&self, mut f: impl FnMut(u8) -> u32) -> u32 {
        let mut v = 0u64;
        for &(x, w) in &self.parts[..self.n] {
            v += u64::from(f(x)) * u64::from(w);
        }
        (v / 384) as u32
    }
}
#[derive(Clone, Copy, Debug)]
struct Position {
    h: u8,
    s: u8,
    a: u8,
    d: u8,
}
impl Position {
    // The two first-turn families have S <= 73. HP rounding may
    // increase H from 157 to 158, which still fits its byte.
    fn key(&self, t: u32) -> u32 {
        debug_assert!(self.s < 128 && self.d < 16 && t < 32);
        self.h as u32
            | ((self.s as u32) << 8)
            | ((self.a as u32) << 15)
            | ((self.d as u32) << 23)
            | (t << 27)
    }
}
struct Proof<'a> {
    g: &'a Game,
    side: usize,
    root: Board,
    pp: [u8; 16],
    race: Race,
    lp: MatrixScratch,
    lr: [Rolls; 2],
    ss: Rolls,
    ace: Rolls,
    bb: Rolls,
    smart: Rolls,
    full: Map<u32, u32>,
    leaf: Map<u32, u32>,
    post: Map<u32, u32>,
    after: Map<u32, u32>,
    open: Map<u64, u32>,
    depth: u8,
}
impl Proof<'_> {
    fn new(g: &Game, root: Board, pp: [u8; 16], side: usize) -> Proof<'_> {
        let r = |k, t| Rolls::make(g, root, k, t);
        Proof {
            g,
            side,
            root,
            pp,
            race: Race::new(g, side),
            lp: MatrixScratch::new(),
            lr: [r(4, 2), r(4, 3)],
            ss: r(6, 2),
            ace: r(8, 1),
            bb: r(9, 1),
            smart: r(15, 1),
            full: Map::default(),
            leaf: Map::default(),
            post: Map::default(),
            after: Map::default(),
            open: Map::default(),
            depth: if side == 0 { 6 } else { 8 },
        }
    }
    fn next(&mut self, child: Board, d: u8) -> f64 {
        assert!(child.hp.iter().all(|h| h.hi == h.lo));
        let x = Position {
            h: u8::try_from(child.hp[1].hi).unwrap(),
            s: u8::try_from(child.hp[2].hi).unwrap(),
            a: u8::try_from(child.hp[3].hi).unwrap(),
            d,
        };
        f64::from(self.bound(x, mask(child, self.side))) / f64::from(WIN)
    }
    fn won(&self, side: usize) -> u32 {
        if self.side == side {
            WIN
        } else {
            0
        }
    }
    // Every positive endpoint is adverse to the proving player. The
    // intervals never include zero, including after Brave Bird recoil.
    fn bucket_allies(&self, mut x: Position) -> Position {
        let edge = |lo, hi| if self.side == 0 { hi } else { lo };
        x.s = match x.s {
            1..=25 => edge(1, 25),
            26..=30 => edge(26, 30),
            31..=37 => edge(31, 37),
            38..=45 => edge(38, 45),
            46..=60 => edge(46, 60),
            61..=64 => edge(61, 64),
            65..=67 => edge(65, 67),
            69..=72 => edge(69, 72),
            other => other,
        };
        x.a = match x.a {
            1..=48 => edge(1, 48),
            49..=51 => edge(49, 51),
            52..=54 => edge(52, 54),
            55..=57 => edge(55, 57),
            58..=72 => edge(58, 72),
            73..=78 => edge(73, 78),
            79..=82 => edge(79, 82),
            83..=85 => edge(83, 85),
            86..=96 => edge(86, 96),
            97..=106 => edge(97, 106),
            107..=114 => edge(107, 114),
            115..=134 => edge(115, 134),
            other => other,
        };
        x
    }
    fn bound(&mut self, x: Position, m: u8) -> u32 {
        if x.h == 0 {
            return self.won(1);
        }
        if x.s == 0 && x.a == 0 {
            return self.won(0);
        }
        if x.s == 0 || x.a == 0 {
            let key = x.key(m as u32);
            if let Some(&v) = self.leaf.get(&key) {
                return v;
            }
            let mut b = self.root;
            b.hp = [0, x.h, x.s, x.a].map(|h| Band::point(h.into()));
            b.guard = [0, m & 1, (m >> 1) & 1, (m >> 2) & 1];
            let mut pp = self.pp;
            for i in 4..16 {
                if i / 8 == self.side {
                    pp[i] = pp[i].saturating_sub(x.d);
                }
            }
            // The defender has at least 16 ordinary PP left on every
            // possible history. Its original Guard count is an upper bound.
            let v = (self.race.checkpoint(self.g, b, &pp) * WIN as f64) as u32;
            self.leaf.insert(key, v);
            return v;
        }
        if x.d >= self.depth {
            return 0;
        }
        // Endpoints are selected against the prover. See the order
        // argument in docs/vgc-sided-subgames.md. Never cross zero.
        let mut x = x;
        x = self.bucket_allies(x);
        // Preserve each H roll at the lower-S checkpoint. The higher-S
        // checkpoint can afford two-point H bands on both sides.
        if self.root.guard[1] != 0 {
            x.h = if self.side == 0 {
                (x.h / 2 * 2).max(1)
            } else {
                x.h.next_multiple_of(2)
            };
        }
        if lethal(x.h, x.s, x.a) {
            // H cannot preempt both lethal attacks. A has at least 11
            // initial PP for Smart Strike and S at least 15 for Brave Bird.
            // Four consecutive blocks have probability <= 1/(1*3*9*27).
            // At d <= 2 we can attack once more than all eight blocks.
            if self.side == 0 {
                return 0;
            }
            return if x.d <= 2 {
                WIN
            } else {
                WIN - WIN.div_ceil(729)
            };
        }

        let key = x.key(m as u32);
        if let Some(&v) = self.full.get(&key) {
            return v;
        }
        // Orient the matrix towards the proving player. Our restricted
        // moves spend at most one PP per elapsed turn. The opponent
        // retains every representative even after its actual PP runs out.
        // An opposing repeat Protect has success probability in
        // [0,1/3]. Add both endpoints as distinct columns. The actual
        // mixture is independent of the selected row, even on a turn
        // when every actor attempts Protect.
        let mut mat = [0.; 4 * 12];
        let mut n = 0;
        if self.side == 0 {
            for h in 0..if m & 1 == 0 && x.d < 3 && x.d < self.pp[7] {
                4
            } else {
                3
            } {
                for s in 0..3 + u8::from(m & 2 != 0) {
                    for a in 0..2 + u8::from(m & 4 != 0) {
                        mat[n] = self.cell(x, m, h, s, a) as f64 / WIN as f64;
                        n += 1;
                    }
                }
            }
        } else {
            for s in 0..3 {
                if s == 2 && (x.d >= self.pp[10] || m & 8 != 0) {
                    continue;
                }
                // In the focus family A can block while S attacks.
                // A never repeats a successful block.
                let block = self.root.guard[1] == 0 && s != 2 && m & 4 == 0 && x.d < self.pp[12];
                for a in 0..=u8::from(block) {
                    for h in 0..4 + u8::from(m & 1 != 0) {
                        mat[n] = self.cell(x, m, h, s, a) as f64 / WIN as f64;
                        n += 1;
                    }
                }
            }
        }
        let cols = if self.side == 0 {
            (3 + usize::from(m & 2 != 0)) * (2 + usize::from(m & 4 != 0))
        } else {
            4 + usize::from(m & 1 != 0)
        };
        let v = (safe(&mat[..n], cols, &mut self.lp) * WIN as f64) as u32;

        self.full.insert(key, v);
        v
    }
    // H commands 0..3 are Last Respects into S or A, Shadow
    // Sneak into S, and Protect. S commands are Brave Bird, Aerial
    // Ace and Protect. A uses Smart Strike or Protect. On triple
    // Protect the last actor A always fails. Bit i denotes a prior
    // success; two additional flags record a second success by S/A.
    fn cell(&mut self, x: Position, m: u8, h: u8, s: u8, a: u8) -> u32 {
        let mut outcomes = 1;
        let mut sum = 0u64;
        // H=4, S=3, A=2 are guaranteed failures, still counted
        // as attempts when deciding whether Aggron acts last.
        let a = if h >= 3 && s >= 2 && a >= 1 { 2 } else { a };
        let guard = (h == 3) as u8 | ((s == 2) as u8) << 1 | ((a == 1) as u8) << 2;
        for i in 0..3 {
            if m & guard & (1 << i) != 0 {
                outcomes *= 3;
            }
        }
        let mut f = m & guard;
        loop {
            let mut mask = guard ^ f;
            if self.side == 1 {
                mask |= ((mask & m) & 6) << 2;
            }
            let v = if mask & 1 != 0 {
                self.bound(Position { d: x.d + 1, ..x }, mask)
            } else {
                self.open(
                    x,
                    h.min(3),
                    if f & 2 != 0 {
                        3
                    } else if mask & 8 != 0 {
                        4
                    } else {
                        s
                    },
                    if f & 4 != 0 {
                        2
                    } else if mask & 16 != 0 {
                        3
                    } else {
                        a
                    },
                )
            };
            sum += u64::from(v) * (1 << f.count_ones());
            if f == 0 {
                break;
            }
            f = (f - 1) & (m & guard);
        }
        (sum / outcomes) as u32
    }
    // The priority move targets S. LR acts after S and before A.
    // After resolving Protect, S=3 and A=2 mean idle. S=4
    // and A=3 indicate a second consecutive successful block.
    fn open(&mut self, x: Position, h: u8, s: u8, a: u8) -> u32 {
        let key = x.key(0) as u64 | (((s * 4 + a + 20 * h) as u64) << 32);
        if let Some(&v) = self.open.get(&key) {
            return v;
        }
        let v = if h == 2 && s != 2 && s != 4 {
            let r = self.ss;
            r.eval(|q| {
                self.skarmory(
                    Position {
                        s: x.s.saturating_sub(q),
                        ..x
                    },
                    3,
                    s,
                    a,
                )
            })
        } else {
            self.skarmory(x, h, s, a)
        };
        self.open.insert(key, v);
        v
    }
    fn skarmory(&mut self, x: Position, h: u8, s: u8, a: u8) -> u32 {
        if x.s == 0 || s >= 2 {
            return self.houndstone(
                x,
                h,
                if s == 2 {
                    2
                } else if s == 4 {
                    10
                } else {
                    0
                },
                a,
            );
        }
        let r = if s == 0 { self.bb } else { self.ace };
        r.eval(|q| {
            if q >= x.h {
                return self.won(1);
            }
            let cost = if s == 0 {
                ((33 * q as u16 + 50) / 100).max(1) as u8
            } else {
                0
            };
            self.houndstone(
                Position {
                    h: x.h - q,
                    s: x.s.saturating_sub(cost),
                    ..x
                },
                h,
                0,
                a,
            )
        })
    }
    fn houndstone(&mut self, x: Position, h: u8, sg: u8, a: u8) -> u32 {
        if h >= 2 || (h == 0 && sg != 0) || ((h == 1 || x.s == 0) && (a == 1 || a == 3)) {
            return self.aggron(x, sg, a);
        }
        let aim = usize::from(h == 1 || x.s == 0);
        let streak = match sg {
            0 => 0,
            2 => 1,
            10 => 2,
            _ => unreachable!(),
        };
        let key = x.key((aim as u32) * 12 + streak * 4 + a as u32);
        if let Some(&v) = self.after.get(&key) {
            return v;
        }
        let r = self.lr[aim];
        let v = r.eval(|q| {
            let child = if aim == 0 {
                Position {
                    s: x.s.saturating_sub(q),
                    ..x
                }
            } else {
                Position {
                    a: x.a.saturating_sub(q),
                    ..x
                }
            };
            self.aggron(child, sg, a)
        });
        self.after.insert(key, v);
        v
    }
    fn aggron(&mut self, x: Position, sg: u8, a: u8) -> u32 {
        let m = sg
            | if a == 1 {
                4
            } else if a == 3 {
                20
            } else {
                0
            };
        let y = Position { d: x.d + 1, ..x };
        if x.a == 0 || a != 0 {
            return self.bound(y, m);
        }
        // Only H can take damage during this last attack. Nonterminal
        // continuations with both allies alive use the same endpoints.
        if x.h <= 29 {
            return self.won(1);
        }
        let key = if x.s == 0 { x } else { self.bucket_allies(x) }.key(m as u32);
        if let Some(&v) = self.post.get(&key) {
            return v;
        }
        let r = self.smart;
        let v = r.eval(|q| {
            self.bound(
                Position {
                    h: x.h.saturating_sub(q),
                    ..y
                },
                m,
            )
        });
        self.post.insert(key, v);
        v
    }
}

// Map every native root command, including attacks into the empty slot.
// The direct evaluator redirects only when that command is executed.
fn commands(side: usize, row: &[crate::state::SlotAction]) -> [Cmd; 2] {
    use crate::state::SlotAction;
    let mut result = [super::super::model::PASS; 2];
    for &action in row {
        match action {
            SlotAction::Move {
                slot,
                move_index,
                target_side,
                target_slot,
                mega: false,
            } => {
                let user = side * 2 + slot as usize;
                let target = target_side
                    .zip(target_slot)
                    .map_or(user, |(s, p)| usize::from(2 * s + p));
                result[slot as usize] = Cmd((user * 16 + 4 * move_index as usize + target) as u8);
            }
            SlotAction::Pass { .. } => {}
            _ => panic!("unsupported action"),
        }
    }
    result
}

fn root_actions(b: Board) -> [Vec<[Cmd; 2]>; 2] {
    use super::super::model::PASS;
    let mut solo = vec![[PASS, Cmd(18)], [PASS, Cmd(19)]];
    let mut pair = [33, 37, 42].map(|s| [Cmd(s), Cmd(61)]).to_vec();
    if b.guard[1] == 0 {
        // Shadow Sneak can remove S before Brave Bird. A can block
        // the alternative Last Respects target on this opening turn.
        solo.extend([26, 29].map(|h| [PASS, Cmd(h)]));
        pair.extend([33, 37, 42].map(|s| [Cmd(s), Cmd(51)]));
    }
    [solo, pair]
}

fn mask(b: Board, side: usize) -> u8 {
    let mut result = 0;
    for slot in 1..4 {
        if b.guard[slot] > 0 {
            result |= 1 << (slot - 1);
        }
        if side == 1 && slot > 1 && b.guard[slot] >= 2 {
            result |= 1 << (slot + 1);
        }
    }
    result
}

fn check_game(g: &Game, b: Board, pp: [u8; 16]) {
    assert_eq!(b.mask(), 14);
    assert_eq!(b.attack, [0; 4]);
    assert_eq!(g.orb, [0; 4]);
    let t = &g.turns[0];
    assert!(g
        .turns
        .iter()
        .all(|u| u.rank == t.rank && u.heal == [0; 4] && u.grassy == 0));
    assert_eq!(
        &t.rank[4..16],
        &[100, 100, 65636, 262244, 101, 101, 262245, 101, 262216, 72, 72, 72]
    );
    for i in 4..16 {
        let m = g.moves[i];
        assert!(!m.fake && !m.conditional && m.boost == 0);
        assert_eq!(m.guard, matches!(i, 7 | 10 | 12));
        assert_eq!(m.respects, i == 4);
        assert_eq!(m.recoil, matches!(i, 5 | 9));
        if m.recoil {
            assert_eq!((m.num, m.den), (33, 100));
        } else {
            assert_eq!(m.num, 0);
        }
        if !m.guard && i != 13 {
            assert_eq!(m.accuracy, 100);
        }
        assert!(pp[i] <= m.initial_pp);
    }
    for k in [4, 6, 8, 9, 15] {
        assert!(pp[k] >= 8);
    }
    for i in 1..4 {
        assert!(
            (4 * i..4 * i + 4)
                .filter(|&k| g.moves[k].attack())
                .map(|k| pp[k] as usize)
                .sum::<usize>()
                >= 24
        );
    }
    assert!(pp[9] >= 15 && pp[15] >= 11 && pp[7] <= 8);
    let hit = |k: u8, aim: u8| g.damage(t, &b, Cmd(4 * k + aim));
    let dominates = |k, m, aim| {
        let a = hit(k, aim);
        let b = hit(m, aim);
        for (x, y) in a
            .normal
            .iter()
            .chain(&a.crit)
            .zip(b.normal.iter().chain(&b.crit))
        {
            assert!(x >= y);
        }
    };
    for aim in [2, 3] {
        dominates(4, 5, aim);
        dominates(4, 6, aim);
    }
    dominates(8, 11, 1);
    for k in [13, 14] {
        assert_eq!(hit(k, 1).normal, [0; 16]);
        assert_eq!(hit(k, 1).crit, [0; 16]);
    }
    assert!(hit(9, 1).normal[0] >= 38 && hit(15, 1).normal[0] >= 29);
    assert!(hit(6, 2).crit[15] <= 45 && hit(4, 3).crit[15] <= 85);
}

fn prove(
    g: &Game,
    b: Board,
    pp: [u8; 16],
    side: usize,
    legal: &[Vec<[Cmd; 2]>; 2],
) -> super::super::Certificate {
    let mut proof = Proof::new(g, b, pp, side);
    let cert = price(&mut proof, b, legal, &root_actions(b)[side]);
    eprintln!(
        "side={side} states={} duels={}",
        proof.full.len(),
        proof.leaf.len()
    );
    cert
}

fn price(
    proof: &mut Proof,
    b: Board,
    legal: &[Vec<[Cmd; 2]>; 2],
    candidates: &[[Cmd; 2]],
) -> super::super::Certificate {
    let side = proof.side;
    let g = proof.g;
    let mut scores = Vec::new();
    let mut rows = Vec::new();
    for a in candidates {
        let i = legal[side]
            .iter()
            .position(|c| c == a)
            .expect("missing proposed command");
        rows.push(i);
        let mut row = Vec::new();
        for &reply in &legal[1 - side] {
            let pair = if side == 0 { [*a, reply] } else { [reply, *a] };
            let price = g.evaluate(side, b, 1, pair, 0, |child, p| {
                let score = proof.next(child, 1);
                (p * score).next_down().max(0.)
            });
            row.push(price);
        }
        scores.push(row);
    }
    super::super::Certificate {
        rows,
        scores,
        stats: Default::default(),
    }
}

#[test]
#[ignore = "uses two exported checkpoints and an independent hand-selected policy"]
fn certify_subgames() {
    use crate::solver::sided::verify_pair;
    let root_dir = env::var_os("VGC_SUBGAMES_ROOT").map_or_else(
        || PathBuf::from("/tmp/pokemon-13bulk-inputs/dev/13-bulk"),
        PathBuf::from,
    );
    let dir = env::var_os("VGC_SUBGAMES_DIR").map_or_else(
        || PathBuf::from("/tmp/pokemon-13bulk-subgames/dev"),
        PathBuf::from,
    );
    let bytes = fs::read(root_dir.join("ctx.bin")).unwrap();
    let initial = fs::read(root_dir.join("state.bin")).unwrap();
    for (name, first, hp, streak) in [("13-1v2-focus", 40, 35, 0), ("13-1v2-protect", 49, 68, 1)] {
        let path = dir.join(name);
        assert_eq!(bytes, fs::read(path.join("ctx.bin")).unwrap());
        let target = fs::read(path.join("state.bin")).unwrap();
        let start = Instant::now();
        let ctx = decode_static_context(&bytes).unwrap();
        let root = decode_persistent_state(&initial).unwrap();
        validate_root(&ctx, &root, 16).unwrap();
        assert!(read_pp(&root).into_iter().eq(ctx
            .sides
            .iter()
            .flat_map(|s| &s.team)
            .flat_map(|p| &p.moves)
            .map(|m| m.max_pp)));
        let depth = super::super::horizon(&ctx, &root, 16).unwrap();
        assert_eq!(depth, 16);
        let g = Game::compile(&ctx, &root, depth);
        let step = step_battle(
            &ctx,
            &root,
            &legal_side_actions(&ctx, &root, 0)[first],
            &legal_side_actions(&ctx, &root, 1)[37],
            &mut TurnScratch::new(),
        );
        assert_eq!(step.remaining_mass, 0.);
        assert!(step.outcomes.iter().any(|o| o.prob > 0.
            && o.terminal.is_none()
            && encode_persistent_state(&o.state) == target));
        let state = decode_persistent_state(&target).unwrap();
        let b = point(&state);
        let pp = read_pp(&state);
        assert_eq!(b.hp.map(|h| h.hi), [0, 157, hp, 135]);
        assert_eq!(b.guard, [0, streak, 0, 0]);
        check_game(&g, b, pp);
        let actions = [0, 1].map(|s| legal_side_actions(&ctx, &state, s));
        let legal = [0, 1].map(|s| {
            actions[s]
                .iter()
                .map(|a| commands(s, a))
                .collect::<Vec<_>>()
        });
        let counts = legal.each_ref().map(Vec::len);
        assert_eq!(counts, [10, 100]);
        if env::var_os("VGC_SUBGAMES_PARENT").is_some() {
            parent::backup(&ctx, &g, &step, b, pp, first, start);
            continue;
        }
        let search = Instant::now();
        let mut certs = std::thread::scope(|scope| {
            let task = scope.spawn(|| prove(&g, b, pp, 0, &legal));
            let right = prove(&g, b, pp, 1, &legal);
            [task.join().unwrap(), right]
        });
        let witnesses = verify_pair(&mut certs, counts).unwrap();
        let lower = witnesses[0].guarantee;
        let (upper, width) = upper_and_width(lower, witnesses[1].guarantee).unwrap();
        let end = Instant::now();
        if env::var_os("VGC_SUBGAMES_AUDIT").is_some() {
            audit::check(&ctx, &state, &g, &actions, &legal, &certs);
            if first == 40 {
                edges::check(&ctx, &state, &g);
            }
        }
        if let Some(out) = env::var_os("VGC_SUBGAMES_REPORTS") {
            use crate::abi::encode_side_action_list;
            let action_bytes = actions.each_ref().map(|a| encode_side_action_list(a));
            let sides=[0,1].map(|side|{
                let c=&certs[side];
                format!(r#"{{"side":{side},"actionBytes":{action_bytes:?},"rows":{:?},"scores":{:?}}}"#,c.rows,c.scores)
            }).join(",");
            let proof = witnesses
                .each_ref()
                .map(|w| {
                    format!(
                        r#"{{"weightUnits":{:?},"replyScores":{:?},"guarantee":{}}}"#,
                        w.weights, w.reply_scores, w.guarantee
                    )
                })
                .join(",");
            let report = format!(
                r#"{{"solver":"manual-trio","input":{{"context":{bytes:?},"state":{target:?}}},"weightScale":{},"sides":[{sides}],"witnesses":[{proof}],"root":{{"lower":{lower},"upper":{upper},"width":{width},"widthPp":{},"under10pp":{}}}}}"#,
                crate::solver::sided::WEIGHT_SCALE,
                100. * width,
                width < 0.1
            );
            let path = PathBuf::from(out).join(format!("{name}.json"));
            fs::write(path, report).unwrap();
        }
        assert!(width <= 0.10, "{name}: {width}");
        for (s, w) in witnesses.iter().enumerate() {
            eprintln!(
                "{name} side={s} rows={:?} weights={:?} replies={} guarantee={}",
                certs[s].rows,
                w.weights,
                w.reply_scores.len(),
                w.guarantee
            );
        }
        eprintln!("{name} manual p1_score=[{lower},{upper}] width={width} converged_0.10={} prepare_ms={:.3} search_ms={:.3} total_ms={:.3}",
            width<=0.10,(search-start).as_secs_f64()*1000.,(end-search).as_secs_f64()*1000.,(end-start).as_secs_f64()*1000.);
    }
}
