//! Map each roll to a set of possible (attacker, target) HP bins. Use the
//! actual capped damage for recoil. An immunity or miss costs no recoil.
use super::{Axes, Band, Cmd, Game, Hp};

// A selected friendly slot keeps an integer lower endpoint between
// hits. The upper endpoint stays at its initial HP. Board indices,
// including the zero bin, are unchanged outside the turn.
struct Axis {
    spans: Vec<Band>,
    ours: bool,
    // Absolute HP -> within-turn index, with and without another hit.
    delayed: Vec<u8>,
    rounded: Vec<u8>,
}

impl Axis {
    fn image(&self, lo: u16, hi: u16, delay: bool) -> impl Iterator<Item = u8> {
        let zero = (lo == 0).then_some(0);
        let live = (hi > 0).then(|| {
            let hp = if self.ours { lo.max(1) } else { hi };
            let ids = if delay { &self.delayed } else { &self.rounded };
            ids[hp as usize]
        });
        zero.into_iter().chain(live)
    }
}

pub(super) struct Hits {
    pub tables: Vec<Table>,
    pub refined: u8,
    entry: [Vec<u8>; 4],
    exit: [Vec<u8>; 4],
}

impl Hits {
    pub fn new(g: &Game, ax: &Axes, side: usize, level: u8) -> Self {
        // Recoil can add a third HP change in the same turn. Leave
        // the more expensive lanes for the larger budgets. A transient
        // index must fit one byte, as for the original grid.
        let mut refined = 0;
        for i in side * 2..side * 2 + 2 {
            let recoil = g.orb[i] != 0
                || g.moves[4 * i..4 * i + 4]
                    .iter()
                    .any(|m| m.initial_pp != 0 && m.recoil);
            let hp = g.root.hp[i].hi;
            if hp <= 255 && (level > 1 || !recoil) && usize::from(hp) + 1 > ax.spans[i].len() {
                refined |= 1 << i;
            }
        }
        Self::compile(g, ax, side, refined)
    }

    pub(super) fn compile(g: &Game, ax: &Axes, side: usize, refined: u8) -> Self {
        let identity = |n: usize| (0..n).map(|j| j as u8).collect::<Vec<_>>();
        let entry: [Vec<u8>; 4] = std::array::from_fn(|i| {
            if refined & (1 << i) != 0 {
                ax.spans[i].iter().map(|b| b.lo as u8).collect()
            } else {
                identity(ax.spans[i].len())
            }
        });
        let exit = std::array::from_fn(|i| {
            if refined & (1 << i) != 0 {
                ax.id[i].clone()
            } else {
                identity(ax.spans[i].len())
            }
        });
        let axes = std::array::from_fn(|i| {
            let hp = g.root.hp[i].hi;
            let fine = refined & (1 << i) != 0;
            let spans = if fine {
                std::iter::once(Band::default())
                    .chain((1..=hp).map(|lo| Band { lo, hi: hp }))
                    .collect()
            } else {
                ax.spans[i].clone()
            };
            let rounded: Vec<_> = ax.id[i].iter().map(|&id| entry[i][id as usize]).collect();
            let delayed = if fine {
                identity(rounded.len())
            } else {
                rounded.clone()
            };
            Axis {
                spans,
                ours: i / 2 == side,
                delayed,
                rounded,
            }
        });
        let tables = (0..256u16)
            .map(|k| {
                let a = Cmd((k & 63) as u8);
                let later = k & 128 != 0;
                // The proving side proposes only attacks aimed at enemies.
                // Avoid allocating a dense product of two friendly HP axes.
                if (refined & (1 << a.user()) != 0 && refined & (1 << a.target()) != 0)
                    || (later && Self::changes(g, a) & refined == 0)
                {
                    return Table::default();
                }
                Table::new(g, &axes, a, k & 64 != 0, later)
            })
            .collect();
        Self {
            tables,
            refined,
            entry,
            exit,
        }
    }
    pub fn changes(g: &Game, a: Cmd) -> u8 {
        let user = if g.moves[a.index()].recoil || g.orb[a.user()] > 0 {
            1 << a.user()
        } else {
            0
        };
        user | (1 << a.target())
    }
    #[inline]
    pub fn enter(&self, h: Hp) -> Hp {
        std::array::from_fn(|i| self.entry[i][h[i] as usize])
    }
    #[inline]
    pub fn leave(&self, h: Hp) -> Hp {
        std::array::from_fn(|i| self.exit[i][h[i] as usize])
    }
}

struct Hit {
    weight: u16,
    next: Vec<[u8; 2]>,
}
#[derive(Default)]
pub(super) struct Table {
    width: usize,
    // Two sentinel offsets let the evaluator walk contiguous slices.
    rows: Vec<u32>,
    rolls: Vec<(u32, u16, u16)>,
    next: Vec<(u32, u8)>,
}

impl Table {
    fn new(g: &Game, axes: &[Axis; 4], a: Cmd, alone: bool, delay: bool) -> Self {
        let i = a.user();
        let j = a.target();
        let mv = g.moves[a.index()];
        if i == j || !mv.attack() || (alone && (!mv.respects || i / 2 == j / 2)) {
            return Self::default();
        }
        let mut b = g.root;
        if alone {
            b.hp[i ^ 1] = Default::default();
        }
        let d = g.damage(&g.turns[0], &b, a);
        let n = axes[j].spans.len();
        let mut table = Self {
            width: n,
            ..Self::default()
        };
        let cost = |x: u16| -> u16 {
            if x == 0 {
                return 0;
            }
            let r = if mv.recoil {
                let den = u32::from(mv.den);
                ((u32::from(x) * u32::from(mv.num) + den / 2) / den).max(1) as u16
            } else {
                0
            };
            r + g.orb[i]
        };
        for (ci, c) in axes[i].spans.iter().enumerate() {
            for (ti, t) in axes[j].spans.iter().enumerate() {
                let mut hits: Vec<Hit> = vec![];
                if ci != 0 && ti != 0 {
                    let acc = u16::from(mv.accuracy);
                    if acc < 100 {
                        hits.push(Hit {
                            weight: (100 - acc) * 384,
                            next: vec![[ci as u8, ti as u8]],
                        });
                    }
                    let mut last = None;
                    for (arr, weight) in [(&d.normal, 23), (&d.crit, 1)] {
                        for &damage in arr {
                            if let Some((z, k)) = last {
                                if z == damage {
                                    let hit: &mut Hit = &mut hits[k];
                                    hit.weight += weight * acc;
                                    continue;
                                }
                            }
                            let mut next = vec![];
                            for q in axes[j].image(
                                t.lo.saturating_sub(damage),
                                t.hi.saturating_sub(damage),
                                delay || damage == 0,
                            ) {
                                // For every survivor we know the exact damage.
                                // At a KO the target's original HP caps the cost.
                                let rlo = if q == 0 { cost(t.lo) } else { cost(damage) };
                                let rhi = if q == 0 {
                                    cost(t.hi.min(damage))
                                } else {
                                    cost(damage)
                                };
                                for p in axes[i].image(
                                    c.lo.saturating_sub(rhi),
                                    c.hi.saturating_sub(rlo),
                                    delay || rhi == 0,
                                ) {
                                    next.push([p, q]);
                                }
                            }
                            let k = if let Some(k) = hits.iter().position(|h| h.next == next) {
                                hits[k].weight += weight * acc;
                                k
                            } else {
                                hits.push(Hit {
                                    weight: weight * acc,
                                    next,
                                });
                                hits.len() - 1
                            };
                            last = Some((damage, k));
                        }
                    }
                }
                table.rows.push(table.rolls.len() as u32);
                let mut total = 0u16;
                for hit in hits {
                    let at = table.next.len() as u32;
                    assert!(!hit.next.is_empty());
                    for [p, q] in hit.next {
                        // Store the two changes as a single subtraction.
                        // Each byte can decrease independently; the absence
                        // of healing guarantees no borrow across HP lanes.
                        assert!(usize::from(p) <= ci && usize::from(q) <= ti);
                        let delta = ((ci as u32 - u32::from(p)) << (8 * i))
                            | ((ti as u32 - u32::from(q)) << (8 * j));
                        table
                            .next
                            .push((delta, u8::from(p == 0) * 2 + u8::from(q == 0)));
                    }
                    total += hit.weight;
                    table.rolls.push((at, hit.weight, total));
                }
                assert!(ci == 0 || ti == 0 || total == 38400);
            }
        }
        table.rows.push(table.rolls.len() as u32);
        table.rolls.push((table.next.len() as u32, 0, 0));
        table
    }

    #[inline]
    pub fn outcomes(&self, from: u8, to: u8) -> impl Iterator<Item = (u16, u16, &[(u32, u8)])> {
        let row = usize::from(from) * self.width + usize::from(to);
        self.rolls[self.rows[row] as usize..=self.rows[row + 1] as usize]
            .windows(2)
            .map(|pair| {
                let (at, weight, total) = pair[0];
                (weight, total, &self.next[at as usize..pair[1].0 as usize])
            })
    }
}
