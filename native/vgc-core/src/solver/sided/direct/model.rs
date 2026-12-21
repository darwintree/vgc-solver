//! Compile fixed-slot, direct moves once. The reply set may grant extra
//! Protect attempts. Admission excludes selectable charges, switches and
//! speed changes other than the two known timers.
use crate::context::{
    ItemArchetype, MoveCategory, MoveSpecialKind as Kind, StaticContext, TerrainId,
};
use crate::engine::{
    damage::{compute_damage_rolls, is_grounded, is_item_effect_active, DamageRollOptions},
    legal_side_actions,
    speed::{effective_poke_speed, effective_priority},
};
use crate::state::{PersistentState as State, SlotAction};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Band {
    pub lo: u16,
    pub hi: u16,
}
impl Band {
    pub fn point(x: u16) -> Self {
        Self { lo: x, hi: x }
    }
    #[inline]
    pub fn heal(self, amount: Band, max: u16) -> Self {
        Self {
            lo: self.lo.saturating_add(amount.lo).min(max),
            hi: self.hi.saturating_add(amount.hi).min(max),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Board {
    pub hp: [Band; 4],
    pub guard: [u8; 4],
    pub attack: [i8; 4],
    /// A move with finite PP which is the only positive-damage option against
    /// at least one live opposing target. Zero means this slot has no
    /// resource bottleneck. The value is move index + 1 so move 0 remains
    /// representable.
    pub critical_move: [u8; 4],
    /// Remaining PP for `critical_move`. This is populated only for the
    /// sound resource-bottleneck submode.
    pub critical_pp: [u8; 4],
}
impl Board {
    pub fn read(s: &State) -> Self {
        let p = |i: usize| &s.sides[i / 2].pokemon[i % 2];
        Self {
            hp: std::array::from_fn(|i| Band::point(p(i).hp)),
            guard: std::array::from_fn(|i| p(i).protect_streak),
            attack: std::array::from_fn(|i| p(i).boosts[0]),
            critical_move: [0; 4],
            critical_pp: [0; 4],
        }
    }

    #[inline]
    pub fn critical_index(&self, slot: usize) -> Option<usize> {
        if slot >= self.critical_move.len() {
            return None;
        }
        self.critical_move[slot].checked_sub(1).map(usize::from)
    }
    #[inline]
    pub fn mask(&self) -> u8 {
        let [a, b, c, d] = self.hp;
        (a.hi > 0) as u8
            | (((b.hi > 0) as u8) << 1)
            | (((c.hi > 0) as u8) << 2)
            | (((d.hi > 0) as u8) << 3)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Damage {
    pub normal: [u16; 16],
    pub crit: [u16; 16],
}

// One byte per command. Low two bits denote the requested target.
// The high four bits index the user and its move. PASS has no user.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) struct Cmd(pub u8);
pub(super) const PASS: Cmd = Cmd(64);
impl Cmd {
    #[inline]
    pub fn user(self) -> usize {
        self.0 as usize / 16
    }
    #[inline]
    pub fn target(self) -> usize {
        self.0 as usize % 4
    }
    #[inline]
    pub fn index(self) -> usize {
        self.0 as usize / 4
    }
    #[inline]
    pub fn aim(self, j: usize) -> Self {
        Self((self.0 & !3) | j as u8)
    }
}
pub(super) type Action = [Cmd; 2];

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Move {
    pub guard: bool,
    pub initial_pp: u8,
    pub boost: i8,
    pub fake: bool,
    pub conditional: bool,
    pub respects: bool,
    pub accuracy: u8,
    pub recoil: bool,
    pub num: u8,
    pub den: u8,
}
impl Move {
    #[inline]
    pub fn attack(self) -> bool {
        self.accuracy != 0
    }
}

#[derive(Clone)]
pub(super) struct Turn {
    pub rank: [i32; 17],
    pub heal: [u16; 4],
    pub grassy: usize,
}

#[derive(Clone)]
pub(super) struct Game {
    pub root: Board,
    pub max: [u16; 4],
    pub orb: [u16; 4],
    pub moves: [Move; 17],
    pub turns: Vec<Turn>,
    pub legal: [Vec<Action>; 2],
    pub reduced: [[Vec<Action>; 2]; 16],
    pub damage: Vec<Damage>,
}

impl Game {
    fn address(grassy: usize, cmd: Cmd, stage: i8, alone: bool) -> usize {
        ((grassy * 64 + cmd.0 as usize) * 13 + (stage + 6) as usize) * 2 + usize::from(alone)
    }

    #[inline]
    pub fn damage(&self, t: &Turn, b: &Board, a: Cmd) -> &Damage {
        let i = a.user();
        let alone = self.moves[a.index()].respects && b.hp[i ^ 1].hi == 0;
        &self.damage[Self::address(t.grassy, a, b.attack[i], alone)]
    }

    #[inline]
    pub fn resolved_target(&self, b: &Board, a: Cmd) -> Option<usize> {
        let mut target = a.target();
        if b.hp[target].hi == 0 {
            if target / 2 == a.user() / 2 {
                return None;
            }
            target ^= 1;
        }
        (b.hp[target].hi > 0).then_some(target)
    }

    /// A move is a bottleneck only for the target against which every other
    /// initially usable attack by the same slot is immune. This target-local
    /// condition avoids charging PP when the move is aimed at a different
    /// target where another attack remains effective.
    pub fn is_tracked_critical(&self, b: &Board, a: Cmd) -> bool {
        a.user() < 4
            && b.critical_index(a.user()) == Some(a.index())
            && self.moves[a.index()].attack()
    }

    pub fn is_critical_use(&self, b: &Board, a: Cmd, ply: usize) -> bool {
        if !self.is_tracked_critical(b, a) {
            return false;
        }
        let critical = a.index();
        let Some(target) = self.resolved_target(b, a) else {
            return false;
        };
        if target / 2 == a.user() / 2 {
            return false;
        }
        let t = self.turns.get(ply).unwrap_or(&self.turns[0]);
        let positive = (0..4)
            .filter(|&move_index| {
                let move_slot = 4 * a.user() + move_index;
                let m = self.moves[move_slot];
                m.initial_pp > 0
                    && m.attack()
                    && self
                        .damage(t, b, Cmd((move_slot * 4 + target) as u8))
                        .normal[0]
                        > 0
            })
            .collect::<Vec<_>>();
        positive.len() == 1 && positive[0] == critical - 4 * a.user()
    }

    /// Remove an exhausted bottleneck move from the proving side's
    /// continuation action set. Reply actions stay relaxed until Struggle is
    /// represented explicitly, because deleting an opponent action alone
    /// could raise a lower bound.
    pub fn action_available(&self, b: &Board, action: Action, ply: usize) -> bool {
        action.iter().all(|&a| {
            a.user() >= 4 || !(b.critical_pp[a.user()] == 0 && self.is_critical_use(b, a, ply))
        })
    }

    /// Build a local conservative game after an audited critical move is
    /// exhausted. Only the proving side is filtered. The opponent keeps the
    /// relaxed action set until Struggle is represented explicitly. This path
    /// is used only at a two-survivor leaf.
    pub fn without_exhausted_critical(
        &self,
        b: &Board,
        ply: usize,
        proving_side: usize,
    ) -> Option<Self> {
        if !(2 * proving_side..2 * proving_side + 2)
            .any(|i| b.critical_move[i] != 0 && b.critical_pp[i] == 0)
        {
            return None;
        }
        let mut game = self.clone();
        let mut changed = false;
        for mask in 0..16 {
            let before = game.reduced[mask][proving_side].len();
            game.reduced[mask][proving_side]
                .retain(|&action| self.action_available(b, action, ply));
            changed |= game.reduced[mask][proving_side].len() != before;
        }
        changed.then_some(game)
    }

    pub fn compile(ctx: &StaticContext, state: &State, depth: u8) -> Self {
        Self::compile_impl(ctx, state, depth, false)
    }

    /// Compile the direct model with the target-local finite-PP submode
    /// enabled. Keeping the legacy constructor unchanged preserves the
    /// small-model audit fixtures and lets callers opt into the optimization
    /// only after the direct admission checks have selected it.
    pub fn compile_with_resources(ctx: &StaticContext, state: &State, depth: u8) -> Self {
        Self::compile_impl(ctx, state, depth, true)
    }

    fn compile_impl(ctx: &StaticContext, state: &State, depth: u8, track_resources: bool) -> Self {
        let mut root = Board::read(state);
        let mon = |i: usize| &ctx.sides[i / 2].team[i % 2];
        let poke = |i: usize| &state.sides[i / 2].pokemon[i % 2];
        let max = std::array::from_fn(|i| mon(i).max_hp);
        let orb = std::array::from_fn(|i| {
            if is_item_effect_active(state, mon(i), poke(i))
                && mon(i).item_spec.archetype == ItemArchetype::LifeOrb
            {
                (max[i] / 10).max(1)
            } else {
                0
            }
        });
        let mut moves = [Move::default(); 17];
        let mut damage = vec![Damage::default(); 2 * 64 * 13 * 2];
        let mut s = state.clone();
        for i in 0..4 {
            let can_boost = mon(i).moves.iter().any(|m| m.self_boosts[0] > 0);
            for (m, spec) in mon(i).moves.iter().enumerate() {
                let a = 4 * i + m;
                let kind = spec.special_kind;
                let mut mv = Move {
                    guard: kind == Kind::Protect,
                    initial_pp: poke(i).pp[m],
                    boost: spec.self_boosts[0],
                    fake: kind == Kind::FakeOut,
                    conditional: kind == Kind::SuckerPunch,
                    respects: kind == Kind::LastRespects,
                    accuracy: if spec.category == MoveCategory::Status {
                        0
                    } else if spec.accuracy == 0 {
                        100
                    } else {
                        spec.accuracy
                    },
                    ..Default::default()
                };
                mv.recoil = spec.recoil_num != 0;
                (mv.num, mv.den) = if mv.recoil {
                    (spec.recoil_num, spec.recoil_den)
                } else {
                    (spec.drain_num, spec.drain_den)
                };
                moves[a] = mv;
                if !mv.attack() {
                    continue;
                }
                for grassy in 0..=usize::from(state.field.terrain == TerrainId::Grassy) {
                    s.field.terrain = if grassy == 0 {
                        TerrainId::None
                    } else {
                        TerrainId::Grassy
                    };
                    for j in 0..4 {
                        if i == j {
                            continue;
                        }
                        let cmd = Cmd((a * 4 + j) as u8);
                        for attack in root.attack[i]..=if can_boost { 6 } else { root.attack[i] } {
                            s.sides[i / 2].pokemon[i % 2].boosts[0] = attack;
                            for alone in [false, true] {
                                if alone && (!mv.respects || i / 2 == j / 2) {
                                    continue;
                                }
                                s.sides[i / 2].pokemon[1 - i % 2].fainted = alone;
                                let rolls = |is_crit| {
                                    let d = compute_damage_rolls(
                                        ctx,
                                        &s,
                                        &Default::default(),
                                        i / 2,
                                        i % 2,
                                        j / 2,
                                        j % 2,
                                        spec,
                                        DamageRollOptions {
                                            is_crit,
                                            ..Default::default()
                                        },
                                    );
                                    if d.immune {
                                        return [0; 16];
                                    }
                                    assert_eq!(d.rolls_len, 16);
                                    let mut v = d.rolls;
                                    v.sort_unstable();
                                    v
                                };
                                damage[Self::address(grassy, cmd, attack, alone)] = Damage {
                                    normal: rolls(false),
                                    crit: rolls(true),
                                };
                            }
                            s.sides[i / 2].pokemon[1 - i % 2].fainted = false;
                        }
                    }
                }
                s.sides[i / 2].pokemon[i % 2].boosts[0] = root.attack[i];
            }
        }
        let turns = (0..depth)
            .map(|elapsed| {
                for (side, base) in s.sides.iter_mut().zip(&state.sides) {
                    side.tailwind_turns = base.tailwind_turns.saturating_sub(elapsed);
                }
                let grassy = state.field.terrain == TerrainId::Grassy
                    && (state.field.terrain_turns == 0 || state.field.terrain_turns > elapsed);
                s.field.terrain = if grassy {
                    TerrainId::Grassy
                } else {
                    TerrainId::None
                };
                let mut rank = [i32::MIN; 17];
                let heal = std::array::from_fn(|i| {
                    for (k, spec) in mon(i).moves.iter().enumerate() {
                        let speed = effective_poke_speed(ctx, &s, i / 2, i % 2);
                        let priority = effective_priority(ctx, &s, i / 2, i % 2, spec);
                        rank[i * 4 + k] = i32::from(priority) * 65536 + speed;
                    }
                    if grassy && is_grounded(mon(i), poke(i), false, &s) {
                        (max[i] / 16).max(1)
                    } else {
                        0
                    }
                });
                Turn {
                    rank,
                    heal,
                    grassy: usize::from(grassy),
                }
            })
            .collect();
        // Detect the resource-bottleneck template from the compiled damage
        // table. It is target-local and applies to any admitted battle with
        // the same structural property, without case-name checks.
        let grassy = usize::from(state.field.terrain == TerrainId::Grassy);
        for user in 0..4 {
            if !track_resources {
                break;
            }
            let mut best = None::<(u8, usize)>;
            for target in 0..4 {
                if target / 2 == user / 2 || root.hp[target].hi == 0 {
                    continue;
                }
                let positive = (0..4)
                    .filter_map(|move_index| {
                        let move_slot = 4 * user + move_index;
                        let mv = moves[move_slot];
                        let d = damage[Self::address(
                            grassy,
                            Cmd((move_slot * 4 + target) as u8),
                            root.attack[user],
                            false,
                        )];
                        (mv.initial_pp > 0 && mv.attack() && d.normal[0] > 0)
                            .then_some((mv.initial_pp, move_slot))
                    })
                    .collect::<Vec<_>>();
                if positive.len() == 1 {
                    let candidate = positive[0];
                    if best.is_none_or(|old| candidate.0 < old.0) {
                        best = Some(candidate);
                    }
                }
            }
            if let Some((pp, move_slot)) = best {
                root.critical_move[user] = (move_slot + 1) as u8;
                root.critical_pp[user] = pp;
            }
        }
        let legal: [Vec<Action>; 2] = std::array::from_fn(|side| {
            legal_side_actions(ctx, state, side)
                .iter()
                .map(|actions| {
                    let mut a = [PASS; 2];
                    for &x in actions {
                        let SlotAction::Move {
                            slot,
                            move_index,
                            target_side,
                            target_slot,
                            ..
                        } = x
                        else {
                            unreachable!()
                        };
                        let user = 2 * side + slot as usize;
                        let target = target_side
                            .zip(target_slot)
                            .map_or(user, |(s, p)| (s * 2 + p) as usize);
                        a[slot as usize] = Cmd((16 * user + 4 * move_index as usize + target) as u8)
                    }
                    a
                })
                .collect()
        });
        // Outside the root Fake Out is disabled. Redirect an empty enemy
        // position immediately. For an empty ally, keep the attempted attack
        // (including priority and category) until execution.
        let reduced = std::array::from_fn(|mask| {
            std::array::from_fn(|side| {
                let mut list = Vec::new();
                'outer: for &pair in &legal[side] {
                    let mut pair = pair;
                    for a in &mut pair {
                        if mask & (1 << a.user()) == 0 {
                            *a = PASS;
                            continue;
                        }
                        if moves[a.index()].fake {
                            continue 'outer;
                        }
                        let j = a.target();
                        if j / 2 != side && mask & (1 << j) == 0 {
                            *a = a.aim(j ^ 1)
                        }
                    }
                    if !list.contains(&pair) {
                        list.push(pair)
                    }
                }
                list
            })
        });
        Self {
            root,
            max,
            orb,
            moves,
            turns,
            legal,
            reduced,
            damage,
        }
    }
}
