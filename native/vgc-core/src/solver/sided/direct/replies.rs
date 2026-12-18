//! Reuse the price of equivalent replies in one continuation matrix.
//!
//! In the relaxed PP game a move which cannot affect this turn can
//! still trigger Sucker Punch and take part in speed ties. Keep the
//! attacker, priority/speed rank and attack category in the queue.
//! This equivalence is per proposing row. Never remove an entire column
//! because it looks harmless against one action.
use super::model::{Action, Board, Cmd, Game, Turn};
use rustc_hash::FxHashMap;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Effect {
    Command(Cmd),
    InertAttack(i32),
}

// A solver keeps one table set for a single compiled game. The keys ignore
// HP and boosts only after checking immunity at every possible attack stage.
// The tables contain column numbers, never scores from other boards.
#[derive(Default)]
pub(super) struct Tables {
    entries: FxHashMap<(usize, usize, u8, u8, bool), Rc<[u8]>>,
}

impl Tables {
    pub(super) fn get(
        &mut self,
        game: &Game,
        b: Board,
        ply: usize,
        side: usize,
        group: u16,
    ) -> Rc<[u8]> {
        debug_assert!(ply > 0);
        let t = &game.turns[ply];
        let phase = game.turns[..=ply]
            .iter()
            .position(|u| u.rank == t.rank && u.grassy == t.grassy)
            .unwrap();
        let mask = b.mask();
        let fresh = (0..4).fold(0u8, |w, i| w | (u8::from(b.guard[i] == 0) << i));
        let adaptive = group != 0 && group != u16::MAX;
        self.entries
            .entry((phase, side, mask, fresh, adaptive))
            .or_insert_with(|| compile(game, t, b, side, adaptive))
            .clone()
    }
}

fn compile(g: &Game, t: &Turn, b: Board, side: usize, adaptive: bool) -> Rc<[u8]> {
    let mask = b.mask();
    let [own, replies] = [side, side ^ 1].map(|s| &g.reduced[mask as usize][s]);
    // At most four moves times three targets on each of two active slots.
    assert!(replies.len() <= 144);
    let mut table = Vec::with_capacity(own.len() * replies.len());
    // Adaptive roll partitioning can inspect a pending hit even though
    // it will be immune or the target will have moved by execution time.
    // Preserve the full command in those cases.
    let immune: [bool; 64] = std::array::from_fn(|k| {
        let a = Cmd(k as u8);
        let m = g.moves[a.index()];
        !adaptive
            && m.attack()
            && !m.respects
            && m.initial_pp > 0
            && a.user() != a.target()
            && (-6..=6).all(|stage| {
                let mut point = b;
                point.attack[a.user()] = stage;
                g.damage(t, &point, a).normal[0] == 0
            })
    });
    let mut seen = FxHashMap::default();
    for &row in own {
        seen.clear();
        for (j, &reply) in replies.iter().enumerate() {
            let [p1, p2]: [Action; 2] = if side == 0 {
                [row, reply]
            } else {
                [reply, row]
            };
            let orders = [p1[0], p1[1], p2[0], p2[1]];
            let guarded = |x: usize| g.moves[orders[x].index()].guard && b.guard[x] == 0;
            let effects = reply.map(|a| {
                let m = g.moves[a.index()];
                if !m.attack() {
                    return Effect::Command(a);
                }
                let i = a.user();
                let target = a.target();
                let rank = t.rank[a.index()];
                let inert = |x: usize| {
                    let other = orders[x].index();
                    mask & (1 << x) == 0
                        || guarded(x)
                        || (m.conditional
                            && (!g.moves[other].attack() || (!adaptive && t.rank[other] > rank)))
                        || immune[a.aim(x).0 as usize]
                };
                // A fresh guard precedes this attack and cannot be last.
                // Any other foe could disappear before the attack. Require
                // an inert hit even on redirection. Ally aims never redirect.
                if guarded(target) || (inert(target) && (i / 2 == target / 2 || inert(target ^ 1)))
                {
                    Effect::InertAttack(rank)
                } else {
                    Effect::Command(a)
                }
            });
            table.push(*seen.entry(effects).or_insert(j as u8));
        }
    }
    Rc::from(table)
}
