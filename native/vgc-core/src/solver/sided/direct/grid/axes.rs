//! Nested sets of positive HP, plus a separate KO state. Each value is
//! proved on the whole product of the sets, never just at an endpoint.
use super::{Band, Cmd, Game, Hp};

pub(super) struct Axes {
    pub spans: [Vec<Band>; 4],
    pub id: [Vec<u8>; 4],
    side: usize,
    mul: [usize; 4],
    pub size: usize,
}

impl Axes {
    pub fn new(g: &Game, side: usize, horizon: u8, level: u8) -> Option<Self> {
        let mut cuts = std::array::from_fn(|i| {
            let hp = g.root.hp[i].hi;
            let mut cuts = thresholds(g, i, side, horizon, level);
            cuts.retain(|&x| x > 0 && x < hp);
            cuts.sort_unstable();
            cuts.dedup();
            cuts.push(hp);
            cuts
        });
        fit(&mut cuts, level);
        let mut size = 1usize;
        let mut mul = [0; 4];
        let mut spans = std::array::from_fn(|i| {
            let mut bands = vec![Band::default()];
            for &hi in &cuts[i] {
                let lo = bands.last().unwrap().hi + 1;
                bands.push(Band { lo, hi });
            }
            mul[i] = size;
            size = size.saturating_mul(bands.len());
            bands
        });
        // Guards occupy four further bits in a continuation index.
        if size > 1 << 17 || spans.iter().any(|a| a.len() > 64) {
            return None;
        }
        let id = std::array::from_fn(|i| {
            spans[i]
                .iter()
                .enumerate()
                .flat_map(|(j, b)| (b.lo..=b.hi).map(move |_| j as u8))
                .collect()
        });
        // id[h] selects the tightest containing band. Extend *after*
        // indexing the cuts so every positive image fits one band.
        for (i, axis) in spans.iter_mut().enumerate() {
            for band in &mut axis[1..] {
                if i / 2 == side {
                    band.hi = g.root.hp[i].hi;
                } else {
                    band.lo = 1;
                }
            }
        }
        Some(Self {
            side,
            spans,
            id,
            mul,
            size,
        })
    }

    #[inline]
    pub fn cover(&self, i: usize, b: Band) -> u8 {
        debug_assert!(b.lo <= b.hi && (b.lo > 0 || b.hi == 0));
        let h = if i / 2 == self.side { b.lo } else { b.hi };
        self.id[i][h as usize]
    }

    #[inline]
    pub fn key(&self, h: Hp) -> usize {
        (0..4).map(|i| h[i] as usize * self.mul[i]).sum()
    }

    pub fn decode(&self, k: usize) -> Hp {
        std::array::from_fn(|i| (k / self.mul[i] % self.spans[i].len()) as u8)
    }
}

// Removing a cut only enlarges the sets we have to prove. Thin the
// densest axis first, keeping the first cut and the initial HP. Include
// each separate KO index in the Cartesian product and per-axis limits.
fn fit(cuts: &mut [Vec<u16>; 4], level: u8) {
    let limit = match level {
        1 => 1 << 14,
        2 => 1 << 16,
        _ => 1 << 17,
    };
    loop {
        let size = cuts
            .iter()
            .map(|a| a.len() + 1)
            .fold(1usize, usize::saturating_mul);
        let a = cuts.iter_mut().max_by_key(|a| a.len()).unwrap();
        let n = a.len();
        if n < 64 && size <= limit {
            return;
        }
        let keep = (limit / (size / (n + 1))).clamp(3, 64) - 1;
        debug_assert!(keep < n);
        *a = (0..keep).map(|k| a[k * (n - 1) / (keep - 1)]).collect();
    }
}

#[test]
fn dense_cuts_keep_endpoints_and_leave_room_for_knockouts() {
    for (level, limit) in [(1, 1 << 14), (2, 1 << 16), (3, 1 << 17)] {
        let mut cuts = [6, 22, 19, 83].map(|n| (1..=n).collect::<Vec<u16>>());
        fit(&mut cuts, level);
        for (axis, last) in cuts.iter().zip([6, 22, 19, 83]) {
            assert_eq!(axis[0], 1);
            assert_eq!(*axis.last().unwrap(), last);
            assert!(axis.len() < 64 && axis.windows(2).all(|p| p[0] < p[1]));
        }
        assert!(cuts.iter().map(|a| a.len() + 1).product::<usize>() <= limit);
    }
}

// A mixed sequence of received hits and recoil can have a different
// survival threshold than equal subdivisions of a hit. Use the high
// normal recoil of a repeatable attack into each target, including the
// cap at its initial HP. This only proposes cuts. The hit table still
// applies the actual cap separately to every roll and feasible target HP.
fn recoil_step(g: &Game, i: usize, horizon: u8, hit: u16) -> Option<u16> {
    let mut best = None;
    for k in 4 * i..4 * i + 4 {
        let m = g.moves[k];
        if !m.recoil || m.initial_pp < horizon {
            continue;
        }
        for j in [i ^ 2, i ^ 3] {
            let d = g.damage(&g.turns[0], &g.root, Cmd((4 * k + j) as u8));
            let damage = d.normal[15].min(g.root.hp[j].hi);
            if damage == 0 {
                continue;
            }
            let den = u32::from(m.den);
            let cost = ((u32::from(damage) * u32::from(m.num) + den / 2) / den).max(1)
                + u32::from(g.orb[i]);
            let error = (2 * cost).abs_diff(u32::from(hit));
            if error <= u32::from(hit) / 8 {
                best = Some(best.map_or((error, cost), |b| (error, cost).min(b)));
            }
        }
    }
    best.map(|(_, cost)| cost as u16)
}

// Profile the strongest initially repeatable attack from each opposing
// member. The fastest threat is also useful for setting a KO boundary.
fn thresholds(g: &Game, i: usize, side: usize, horizon: u8, level: u8) -> Vec<u16> {
    let hp = g.root.hp[i].hi;
    let ours = i / 2 == side;
    let t = &g.turns[0];
    let mut normal = Vec::new();
    let mut quickest = u16::MAX;
    for j in [i ^ 2, i ^ 3] {
        let mut best = None;
        let mut fast = None;
        for k in 4 * j..4 * j + 4 {
            let m = g.moves[k];
            if !m.attack() || m.initial_pp < horizon {
                continue;
            }
            let d = g.damage(t, &g.root, Cmd((4 * k + i) as u8));
            let strength = u32::from(d.normal[0]) * u32::from(m.accuracy);
            if strength == 0 {
                continue;
            }
            if best.is_none_or(|(w, _)| strength > w) {
                best = Some((strength, d.normal));
            }
            fast = fast.max(Some((t.rank[k], d.normal[0])));
        }
        if let Some((_, v)) = best {
            normal.push(v);
        }
        if let (Some((_, v)), Some((_, best))) = (fast, best) {
            if u32::from(v) * 4 < u32::from(best[0]) * 3 {
                continue;
            }
            quickest = quickest.min(v);
        }
    }
    if normal.is_empty() {
        return vec![hp / 2];
    }
    if ours {
        // Start at full health. A hit near an integral number of bands
        // loses little to the repeated pessimistic projections.
        let low = normal.iter().map(|d| d[15]).min().unwrap();
        let peak = normal.iter().max_by_key(|d| d[15]).unwrap();
        let hit = if low < peak[15] / 2 { peak[7] } else { low };
        // Alternate the two half steps of an odd hit. Rounding every
        // half step up drifts across a kill threshold after two attacks.
        // Wider searches subdivide the lanes also affected by self-costs.
        let recoil = g.moves[4 * i..4 * i + 4]
            .iter()
            .any(|m| m.recoil && m.initial_pp > 0);
        // If two turns of concentrated fire nearly match full HP,
        // align both attacks so their cumulative costs land at a cut
        // in either order. Include single and repeated attacks as well.
        let half = (hp - 1) / 2;
        if normal.len() == 2
            && half >= low.saturating_mul(2)
            && half - low <= peak[15]
            && half - low >= peak[0]
        {
            let mut cuts = vec![];
            for a in 0..=2 {
                // Prioritize prefixes that use both attacks. At the
                // first resolution keep only one solo two-hit cut.
                for b in 0..=if a == 0 && level == 1 { 1 } else { 2 } {
                    cuts.push(hp - 1 - a * low - b * (half - low));
                }
            }
            return cuts;
        }
        // Cover all interleavings of up to three hits and two recoil
        // charges. The boundary immediately below the surviving HP
        // keeps the next projected hit on the same sequence.
        if recoil && hit < hp / 2 {
            if let Some(cost) = recoil_step(g, i, horizon, hit) {
                let mut cuts = vec![];
                for a in 0..=3 {
                    for b in 0..=2 {
                        if let Some(x) = (hp - 1).checked_sub(a * hit + b * cost) {
                            cuts.push(x);
                        }
                    }
                }
                return cuts;
            }
        }
        let parts = if hit >= hp / 2 {
            u32::from(level)
        } else if recoil {
            u32::from(level) * 2
        } else {
            2
        };
        let mut cuts = vec![];
        // With one dominant incoming attack, keep the half steps
        // and allow one (then two) high rolls in a sequence of median
        // rolls. Stop at the first prefix that cannot survive.
        if !recoil && low < peak[15] / 2 {
            for high in 1..u32::from(level.max(2)) {
                let mut cost = high * u32::from(peak[15]);
                while cost < u32::from(hp) {
                    cuts.push(hp - 1 - cost as u16);
                    cost += u32::from(hit);
                }
            }
        }
        for step in 0.. {
            let cost = (step * u32::from(hit)).div_ceil(parts);
            if cost >= u32::from(hp) {
                break;
            }
            cuts.push(hp - 1 - cost as u16);
        }
        cuts
    } else {
        // Count hits from zero upwards. If two similar attacks threaten
        // this slot, also include a single substitution into each prefix.
        let mut hits: Vec<u16> = normal.iter().map(|d| d[0]).collect();
        hits.sort_unstable();
        let weak = hits[0].min(quickest);
        let strong = *hits.last().unwrap();
        // Self-damage contributes to a KO just like an incoming
        // attack. Prefer its lower normal cost when two such costs
        // are close to one opposing hit.
        let mut unit = weak.max(1);
        for k in 4 * i..4 * i + 4 {
            let m = g.moves[k];
            if !m.recoil || m.initial_pp < horizon {
                continue;
            }
            for j in [i ^ 2, i ^ 3] {
                let damage = g.damage(t, &g.root, Cmd((4 * k + j) as u8)).normal[0];
                let cost = (u32::from(damage) * u32::from(m.num) + u32::from(m.den) / 2)
                    / u32::from(m.den);
                if cost > 0 && (2 * cost).abs_diff(u32::from(weak)) <= u32::from(weak) / 8 {
                    unit = unit.min(cost as u16);
                }
            }
        }
        if weak < hp && strong >= hp - weak {
            return vec![weak, hp - weak];
        }
        if strong >= weak.saturating_mul(2) && strong < hp {
            let mut cuts = vec![];
            for v in (0..hp).step_by(usize::from(strong)) {
                cuts.extend([
                    v,
                    v.saturating_add(weak),
                    v.saturating_add(weak)
                        .saturating_add(1)
                        .saturating_add(weak),
                ]);
            }
            return cuts;
        }
        let mut cuts: Vec<_> = (unit..hp).step_by(usize::from(unit)).collect();
        // When a recoil cut passes a priority KO by one HP, the two
        // sides of that boundary may have different surviving actors.
        if unit < weak && quickest == weak {
            if level == 1 {
                cuts.retain(|x| x.abs_diff(weak) > 1);
            }
            cuts.push(weak);
        }
        if weak.saturating_add(strong) < hp && weak == hits[0] && strong < weak.saturating_mul(2) {
            cuts.extend((strong..hp).step_by(usize::from(unit)));
        }
        // A pair of strong hits can replace two weaker ones.
        let comparable = unit == weak
            && weak == hits[0]
            && weak.saturating_add(strong) < hp
            && strong < weak.saturating_mul(2);
        if (level > 1 || comparable) && strong < weak.saturating_mul(2) {
            cuts.extend((strong.saturating_mul(2)..hp).step_by(usize::from(unit)));
        }
        // For comparable hits keep the largest possible remainder
        // after the weaker one. Larger partial sums cannot be reached
        // after any hit in the profiled sequence. Other moves and rolls
        // still use the complete partition, including its top band.
        if comparable {
            let remaining = hp - weak;
            cuts.retain(|&x| x < remaining);
            // When the stronger attacker leaves, preserve the HP
            // remaining after its first hit and the follow-up attacks
            // of the weaker partner. Keep the two-hit solo case too.
            // Stop after reaching the one-hit KO region.
            cuts.push(remaining - weak);
            let mut left = hp - strong;
            for _ in 1..horizon {
                if left <= weak {
                    break;
                }
                left -= weak;
                if left > weak {
                    cuts.push(left);
                }
            }
            // Include both first-hit remainders. Longer sweeps also
            // preserve the HP reached after mixed prefixes. Without
            // these, rounding up on each hit can add an entire turn.
            let depth = match level {
                1 => 1,
                2 => 3,
                _ => horizon,
            };
            for n in 1..=u32::from(depth) {
                for a in 0..=n {
                    let cost = a * u32::from(weak) + (n - a) * u32::from(strong);
                    if cost < u32::from(hp) {
                        cuts.push(hp - cost as u16);
                    }
                }
            }
        }
        cuts
    }
}
