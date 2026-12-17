//! Candidate generation and work limits. None of these rankings imply dominance.
//! A declined subgame contributes zero to the side seeking a guarantee.
use crate::{
    context::{MoveCategory, MoveSpecialKind as Kind, StaticContext, StatusId},
    engine::{
        damage::compute_damage_rolls,
        speed::{effective_poke_speed, effective_priority},
    },
    state::{PersistentState as State, SideAction, SlotAction},
};

#[derive(Default, Copy, Clone)]
struct Attacks {
    normal: Option<usize>,
    quick: Option<usize>,
    charge: Option<usize>,
    guard: Option<usize>,
    damage: u16,
    high: u16,
    priority_damage: u16,
}

fn attacks(c: &StaticContext, s: &State, side: usize, slot: usize, enemy: usize) -> Attacks {
    let mut best = Attacks::default();
    let mut rank = [(0i64, 0i64, 0i64); 2];
    let hp = s.sides[1 - side].pokemon[enemy].hp.max(1) as i64;
    for (index, m) in c.sides[side].team[slot].moves.iter().enumerate() {
        if s.sides[side].pokemon[slot].pp[index] == 0 {
            continue;
        }
        if matches!(
            m.special_kind,
            Kind::Protect | Kind::SpikyShield | Kind::KingsShield | Kind::BanefulBunker
        ) {
            best.guard = Some(index);
            continue;
        }
        if m.category == MoveCategory::Status {
            continue;
        }
        if matches!(
            m.special_kind,
            Kind::ElectroShot | Kind::SolarBeam | Kind::TwoTurnInvuln
        ) {
            best.charge = Some(index);
            continue;
        }
        let d = compute_damage_rolls(
            c,
            s,
            &Default::default(),
            side,
            slot,
            1 - side,
            enemy,
            m,
            Default::default(),
        );
        let low = d.rolls[..d.rolls_len as usize]
            .iter()
            .copied()
            .min()
            .unwrap_or_default();
        let quick = usize::from(effective_priority(c, s, side, slot, m) > 0);
        let accuracy = if m.accuracy == 0 {
            100
        } else {
            m.accuracy as i64
        };
        // Prefer reliable damage up to the KO threshold, then recovery and power.
        let r = (
            accuracy * hp.min(low as i64),
            i64::from(m.drain_num > 0),
            m.base_power as i64,
        );
        if r > rank[quick] {
            rank[quick] = r;
            if quick == 0 {
                best.normal = Some(index);
                best.damage = low;
                best.high = d.rolls[..d.rolls_len as usize]
                    .iter()
                    .copied()
                    .max()
                    .unwrap_or_default();
            } else {
                best.quick = Some(index);
                best.priority_damage = low;
            }
        }
    }
    best
}

#[derive(Copy, Clone)]
struct Race {
    side: usize,
    priority: usize,
    exposed: usize,
}
pub(super) struct Policy {
    initial: [[u16; 2]; 2],
    moves: [[[Attacks; 2]; 2]; 2],
    race: Option<Race>,
    compact: bool,
    short_priority: bool,
    max_hp: [[u16; 2]; 2],
    guard_mask: u16,
    priority_mask: u16,
    pub(super) side: usize,
}

fn hit(a: &SlotAction, index: Option<usize>, foe: usize, target: usize) -> bool {
    matches!(*a,SlotAction::Move{move_index,target_side,target_slot,..} if Some(move_index as usize)==index && (target_side.is_none() || (target_side==Some(foe as u8)&&target_slot==Some(target as u8))))
}
fn guard(a: &SlotAction, index: Option<usize>) -> bool {
    matches!(*a,SlotAction::Move{move_index,..} if Some(move_index as usize)==index)
}

impl Policy {
    pub(super) fn new(c: &StaticContext, s: &State, side: usize) -> Self {
        let initial = std::array::from_fn(|a| std::array::from_fn(|i| s.sides[a].pokemon[i].hp));
        let moves = std::array::from_fn(|a| {
            std::array::from_fn(|i| std::array::from_fn(|j| attacks(c, s, a, i, j)))
        });
        let mut race = None;
        for a in 0..2 {
            for i in 0..2 {
                for j in 0..2 {
                    // A slower player can cover one fast attacker with priority while
                    // their partner threatens the other. The latter resists the priority hit.
                    let opp = 1 - a;
                    if moves[a][i][j].priority_damage >= initial[opp][j]
                        && moves[a][i][1 - j].priority_damage < initial[opp][1 - j]
                        && moves[a][1 - i][1 - j].damage >= initial[opp][1 - j]
                        && moves[opp][j][i].damage >= initial[a][i]
                        && moves[opp][1 - j][1 - i].damage >= initial[a][1 - i]
                        && effective_poke_speed(c, s, opp, j) > effective_poke_speed(c, s, a, i)
                        && effective_poke_speed(c, s, opp, 1 - j)
                            > effective_poke_speed(c, s, a, 1 - i)
                    {
                        race = Some(Race {
                            side: a,
                            priority: i,
                            exposed: j,
                        });
                    }
                }
            }
        }
        Self {
            initial,
            compact: false,
            short_priority: false,
            max_hp: std::array::from_fn(|a| std::array::from_fn(|i| c.sides[a].team[i].max_hp)),
            guard_mask: 0,
            priority_mask: 0,
            moves,
            race,
            side,
        }
    }
    // This is a choice of smaller proof tree. A missing continuation
    // always has score zero, regardless of why it was skipped.
    pub(super) fn compact(&mut self, s: &State, depth: u8) {
        let r = self.race.unwrap();
        let a = r.side;
        self.compact = true;
        if self.side == a {
            return;
        }
        for k in 0..2 {
            if let Some(m) = self.moves[self.side][k][0].guard {
                self.guard_mask |= 1 << (8 * self.side + 4 * k + m);
            }
        }
        if let Some(m) = self.moves[a][r.priority][r.exposed].quick {
            self.priority_mask = 1 << (8 * a + 4 * r.priority + m);
            self.short_priority = s.sides[a].pokemon[r.priority].pp[m] < depth.div_ceil(2);
        }
    }

    pub(super) fn reply_mask(&self) -> u16 {
        if self.compact {
            self.priority_mask
        } else if self.track_reply_pp() {
            u16::MAX
        } else {
            0
        }
    }

    pub(super) fn guard_slots(&self) -> u16 {
        self.guard_mask
    }
    pub(super) fn guard_budget(&self, h: u8) -> u8 {
        if self.short_priority {
            1 + h / 3
        } else {
            h.div_ceil(2)
        }
    }

    // A single bucket for the survivor once either primary hit brings
    // it into priority range. The kernel checks each subsequent hit.
    pub(super) fn chip(&self) -> Option<(usize, u16)> {
        let r = self.race?;
        let a = 1 - r.side;
        let j = 1 - r.exposed;
        let attack = self.moves[r.side][r.priority][j];
        let hp = self.initial[a][j];
        let cap = hp
            .saturating_sub(attack.damage.min(attack.priority_damage))
            .min(attack.priority_damage);
        (cap > 1 && cap < hp).then_some((2 * a + j, cap))
    }
    pub(super) fn is_race(&self) -> bool {
        self.race.is_some()
    }
    fn track_reply_pp(&self) -> bool {
        self.race.is_none_or(|r| self.side != r.side)
    }
    pub(super) fn limit_depth(&self, s: &State, h: u8) -> u8 {
        let Some(r) = self.race else { return h };
        let a = r.side;
        if self.side != a {
            if self.compact {
                if s.sides[a].pokemon[r.priority].fainted {
                    return h.min(4);
                }
                if s.sides[1 - a].pokemon[r.exposed].fainted {
                    return h.min(7);
                }
            }
            return h;
        }
        let enemy = &s.sides[1 - a].pokemon;
        if enemy[1 - r.exposed].fainted {
            h.min(6)
        } else if enemy[r.exposed].fainted {
            h.min(8)
        } else if s.sides[a].pokemon[1 - r.priority].fainted {
            h.min(6)
        } else {
            h
        }
    }

    pub(super) fn keep(&self, s: &State, after_root: bool) -> bool {
        let Some(r) = self.race else { return true };
        let (a, i, j) = (r.side, r.priority, r.exposed);
        let (p, q) = (&s.sides[a].pokemon[i], &s.sides[a].pokemon[1 - i]);
        let (x, y) = (&s.sides[1 - a].pokemon[j], &s.sides[1 - a].pokemon[1 - j]);
        let incoming = self.moves[1 - a][1 - j][i];
        let typical = incoming.damage.midpoint(incoming.high);
        let fresh = self.initial[a][i];
        let armor = self.initial[1 - a][1 - j];
        if self.compact {
            if x.boosts[2] < 0
                || p.boosts[3] < 0
                || y.boosts[2] > 3
                || [p, q, x, y].iter().any(|z| z.protect_streak > 3)
            {
                return false;
            }
            if a == self.side {
                if !x.fainted && x.hp != self.initial[1 - a][j] {
                    return false;
                }
                if !q.fainted
                    && !x.fainted
                    && !y.fainted
                    && y.boosts[2] > 1
                    && y.charging_move_idx < 0
                {
                    return false;
                }
            } else if q.fainted && !x.fainted && !y.fainted {
                if p.hp < fresh && (y.boosts[2] > 2 || y.boosts[2] > 1 && y.hp == armor) {
                    return false;
                }
                if x.protect_streak >= 2 && p.protect_streak >= 2 {
                    return false;
                }
            }
        }
        if a == self.side {
            if p.fainted
                || p.status != StatusId::None
                || x.protect_streak > 3
                || y.protect_streak > 3
            {
                return false;
            }
            if !x.fainted && !y.fainted {
                if p.hp < typical {
                    return false;
                }
                if q.fainted {
                    return p.hp >= fresh || y.hp <= self.moves[a][i][1 - j].priority_damage;
                }
                if q.hp < self.initial[a][1 - i]
                    || y.boosts[2] > 2
                    || s.sides
                        .iter()
                        .flat_map(|t| &t.pokemon)
                        .any(|z| z.protect_streak >= 3)
                {
                    return false;
                }
                if y.hp < armor && p.hp < fresh {
                    return false;
                }
            }
        } else {
            if !p.fainted && (y.fainted || (!q.fainted && x.fainted)) {
                return false;
            }
            if !p.fainted
                && (p.status != StatusId::None
                    && !(p.status == StatusId::Frz && !q.fainted && !x.fainted)
                    || p.boosts[3] < 0)
            {
                return false;
            }
            // Double protection can leave the opponent damaged by its own
            // partner. An unknown continuation here can bind the whole mix.
            let both_guarded = x.protect_streak > 0 && y.protect_streak > 0;
            if !q.fainted && q.hp < self.initial[a][1 - i] && !(after_root && both_guarded) {
                return false;
            }
            if q.protect_streak >= 4 || p.protect_streak >= 4 {
                return false;
            }
        }
        true
    }

    pub(super) fn hp_target(&self, s: &State, a: usize, i: usize) -> u16 {
        let hp = s.sides[a].pokemon[i].hp;
        let anchor = self.initial[a][i];
        let Some(r) = self.race else { return hp };
        if a != r.side {
            return hp;
        }
        if a == self.side {
            if s.sides[1 - a].pokemon[1 - r.exposed].fainted {
                return 1;
            }
            if i == r.priority {
                // Keep survival thresholds against the other fast attacker.
                let hit = self.moves[1 - a][1 - r.exposed][i];
                let typical = hit.damage.midpoint(hit.high);
                return [
                    anchor,
                    anchor.saturating_sub(typical),
                    hit.high.saturating_add(1),
                    typical,
                    1,
                ]
                .into_iter()
                .filter(|&v| v <= hp)
                .max()
                .unwrap();
            }
            if hp >= anchor {
                anchor
            } else {
                if self.compact {
                    return 1;
                }
                let step = (anchor / 8).max(1);
                (hp / step * step).max(1)
            }
        } else if i == r.priority {
            if hp >= anchor {
                if self.compact && hp > anchor {
                    let max = self.max_hp[a][i];
                    return hp.checked_next_multiple_of(12).unwrap_or(max).min(max);
                }
                return hp;
            }
            if s.sides[a].pokemon[1 - i].fainted {
                if self.compact {
                    // Preserve one-hit thresholds; the fast side must prove
                    // its guarantee against at least as much HP as observed.
                    let y = &s.sides[1 - a].pokemon[1 - r.exposed];
                    let hit = self.moves[1 - a][1 - r.exposed][i];
                    if self.short_priority {
                        let scale = 2 + y.boosts[2].max(0) as u16;
                        let low = hit.damage.saturating_mul(scale) / 3;
                        let high = hit.high.saturating_mul(scale) / 3;
                        if hp <= low {
                            return low.min(anchor);
                        }
                        if hp > high && hp <= low.saturating_mul(2) {
                            if y.boosts[2] > 1 || y.hp < self.initial[1 - a][1 - r.exposed] {
                                return low.saturating_mul(2).min(anchor);
                            }
                            if hp <= anchor.saturating_sub(hit.damage) {
                                return anchor - hit.damage;
                            }
                        }
                    }
                    if hp <= hit.damage {
                        return hit.damage.min(anchor);
                    }
                    if hp > hit.high.saturating_mul(2) {
                        return anchor;
                    }
                    return hp.checked_next_multiple_of(6).unwrap_or(anchor).min(anchor);
                }
                return hp.checked_next_multiple_of(4).unwrap_or(anchor).min(anchor);
            }
            [(u32::from(anchor) * 2 / 3) as u16, anchor]
                .into_iter()
                .find(|&v| v >= hp)
                .unwrap()
        } else {
            hp.max(anchor)
        }
    }

    fn propose(&self, s: &State, act: &SideAction) -> bool {
        let Some(r) = self.race else { return false };
        let (a, i, j) = (r.side, r.priority, r.exposed);
        let (p, q) = (&s.sides[a].pokemon[i], &s.sides[a].pokemon[1 - i]);
        let (x, y) = (&s.sides[1 - a].pokemon[j], &s.sides[1 - a].pokemon[1 - j]);
        let me = self.side;
        let opp = 1 - me;
        let normal = |u: usize, v: usize| hit(&act[u], self.moves[me][u][v].normal, opp, v);
        let quick = |u: usize, v: usize| hit(&act[u], self.moves[me][u][v].quick, opp, v);
        let shield = |u: usize| guard(&act[u], self.moves[me][u][0].guard);
        let chipped = y.hp <= self.moves[a][i][1 - j].priority_damage;
        if a == me {
            if x.fainted || y.fainted {
                let target = if x.fainted { 1 - j } else { j };
                return (q.fainted || normal(1 - i, target))
                    && (normal(i, target)
                        || q.fainted
                            && (quick(i, target)
                                || shield(i)
                                    && s.sides[opp].pokemon[target].charging_move_idx >= 0));
            }
            if q.fainted {
                return quick(i, j)
                    || normal(i, j)
                    || normal(i, 1 - j) && (chipped || x.protect_streak == 0)
                    || quick(i, 1 - j) && chipped
                    || !self.compact
                        && shield(i)
                        && chipped
                        && p.hp >= self.initial[a][i]
                        && p.protect_streak == 0;
            }
            let partner_guards = shield(1 - i);
            if self.compact && (shield(i) || quick(i, 1 - j) && partner_guards) {
                return false;
            }
            if quick(i, j) || quick(i, 1 - j) {
                return partner_guards || normal(1 - i, 1 - j);
            }
            return partner_guards
                && (shield(i)
                    || y.hp == self.initial[opp][1 - j]
                        && (normal(i, j) && x.protect_streak > 0
                            || normal(i, 1 - j) && q.protect_streak == 0));
        }
        let focus = if q.fainted { i } else { 1 - i };
        let answer = y.fainted || y.charging_move_idx >= 0 || normal(1 - j, focus);
        let attack = x.fainted || normal(j, if p.fainted { 1 - i } else { i });
        if p.fainted || p.status == StatusId::Frz {
            return attack && answer;
        }
        let defend = x.fainted || shield(j);
        let fresh = x.protect_streak == 0 && y.protect_streak == 0;
        if self.compact
            && !self.short_priority
            && q.fainted
            && y.charging_move_idx < 0
            && p.hp < self.initial[a][i]
            && p.hp > self.moves[me][1 - j][i].damage
            && y.boosts[2] <= 1
            && hit(&act[1 - j], self.moves[me][1 - j][i].charge, opp, i)
        {
            return attack || defend;
        }
        let charge = q.fainted
            && y.boosts[2] <= 2
            && (x.fainted || p.hp >= self.initial[a][i])
            && hit(&act[1 - j], self.moves[me][1 - j][i].charge, opp, i);
        (attack || defend) && (answer || charge)
            || defend && shield(1 - j) && (fresh || x.fainted)
            || defend && !q.fainted && normal(1 - j, i)
            || !q.fainted && chipped && y.protect_streak == 0 && shield(1 - j) && attack
    }

    /// Skipping a cell here leaves its full adverse score, even if its row is retained.
    pub(super) fn defer(
        &self,
        s: &State,
        act: &SideAction,
        reply: &SideAction,
        root: bool,
    ) -> bool {
        let Some(r) = self.race else { return false };
        if r.side == self.side {
            return false;
        }
        let (i, j) = (r.priority, r.exposed);
        let partner = 1 - i;
        if !s.sides[r.side].pokemon[partner].fainted
            && guard(&act[1 - j], self.moves[self.side][1 - j][0].guard)
            && hit(&act[j], self.moves[self.side][j][i].normal, r.side, i)
        {
            return !hit(
                &reply[i],
                self.moves[r.side][i][1 - j].quick,
                self.side,
                1 - j,
            );
        }
        let attacks_own_side = matches!(reply[partner], SlotAction::Move { target_side:Some(t),.. } if t as usize==r.side);
        !s.sides[r.side].pokemon[partner].fainted
            && !s.sides[r.side].pokemon[i].fainted
            && hit(
                &act[1 - j],
                self.moves[self.side][1 - j][i].normal,
                r.side,
                i,
            )
            && !guard(&reply[partner], self.moves[r.side][partner][0].guard)
            && !(root && attacks_own_side)
    }

    pub(super) fn candidates(&self, s: &State, actions: &[SideAction], root: bool) -> Vec<usize> {
        if self.race.is_some() {
            return (0..actions.len())
                .filter(|&i| self.propose(s, &actions[i]))
                .collect();
        }
        let me = self.side;
        let mut ranking = vec![];
        for (k, a) in actions.iter().enumerate() {
            let mut merit = 0u32;
            let mut targets = 0u8;
            for (i, slot) in a.iter().enumerate() {
                let opt = self.moves[me][i];
                if guard(slot, opt[0].guard) && s.sides[me].pokemon[i].protect_streak == 0 {
                    merit += 70;
                }
                for (j, mv) in opt.iter().enumerate() {
                    let foe = &s.sides[1 - me].pokemon[j];
                    if foe.fainted {
                        continue;
                    }
                    for (idx, damage, extra) in [
                        (mv.normal, mv.damage, 0),
                        (mv.quick, mv.priority_damage, 20),
                    ] {
                        if hit(slot, idx, 1 - me, j) {
                            merit += 100 * damage.min(foe.hp) as u32 / foe.hp.max(1) as u32 + extra;
                            targets |= 1 << j;
                        }
                    }
                }
            }
            if targets == 3 {
                merit += 40
            }
            ranking.push((std::cmp::Reverse(merit), k));
        }
        ranking.sort_unstable();
        ranking
            .into_iter()
            .take(if root { 8 } else { 3 })
            .map(|(_, k)| k)
            .collect()
    }
}
