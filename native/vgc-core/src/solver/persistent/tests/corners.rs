use super::*;
use crate::{
    context::{
        ability_flag, feature_bit, fnv1a_id, GameType, ItemArchetype, MoveTargetType,
        StaticContext, TerrainId,
    },
    engine::{legal_side_actions, step_battle, step_battle_dist, terminal_utility},
    solver::{
        search::tests::{deterministic_ko, make_state},
        signatures::{AxisMonoMode, MonotoneAnalyzer},
    },
    state::{PersistentState, TurnScratch},
};
use schedule::Class;

// A single box and an exact sibling. Each corner leads through its own
// ordinary single-child batch to a different, exactly known payoff.
struct Boxes;
impl Game for Boxes {
    fn expand(&self, r: &Region) -> Result<Expansion> {
        Ok(match number(r) {
            0..=2 => Expansion::Sparse {
                n_rows: 1,
                n_cols: 1,
            },
            3 => Expansion::Terminal(half()),
            4 => Expansion::Terminal(Score::ratio_down(1, 4)?),
            5 => Expansion::Terminal(Score::ratio_down(3, 4)?),
            _ => unreachable!(),
        })
    }
    fn open_cell(&self, r: &Region, _: usize, _: usize) -> Result<Chance> {
        Ok(Chance {
            rows: vec![0],
            cols: vec![0],
            data: vec![],
            total: if number(r) == 0 { 2 } else { 1 },
        })
    }
    fn materialize(&self, r: &Region, _: &[u8], start: u64, count: usize) -> Result<Vec<Outcome>> {
        if number(r) != 0 {
            return Ok(vec![edge(number(r) + 3, Score::ONE)]);
        }
        let mut pair = edge(1, Score::ratio_down(3, 4)?);
        pair.upper_successor = Some(state(2));
        Ok(vec![pair, edge(3, Score::ratio_down(1, 4)?)]
            .into_iter()
            .skip(start as usize)
            .take(count)
            .collect())
    }
}

#[test]
fn directional_paths_single_mass_and_legacy_batches_resume_identically() -> Result<()> {
    let full = Temp::new();
    let split = Temp::new();
    for (dir, restart) in [(&full, false), (&split, true)] {
        let mut g = dir.open();
        g.advance(&Boxes, 1)?;
        let info = g.open_cell(&Boxes, ROOT, 0, 0, 2)?;
        assert_eq!(
            (info.mass, info.materialized, g.node_count()),
            (Score::ONE, 2, 4)
        );
        let mut served = [false; 2];
        for _ in 0..60 {
            let account = g.obligation(0, 0)?;
            let before = [g.summary(NodeId(2))?, g.summary(NodeId(3))?];
            if g.advance(&Boxes, 1)? == 0 {
                break;
            }
            let after = g.obligation(0, 0)?;
            let lane = after
                .by_class
                .iter()
                .zip(account.by_class)
                .position(|(&a, b)| a > b)
                .unwrap();
            for (i, old) in before.iter().enumerate() {
                if g.summary(old.id)?.visits != old.visits && lane != Class::Fair as usize {
                    assert_eq!(lane == Class::Upper as usize, i == 1);
                    served[i] = true;
                }
            }
            if restart {
                g.checkpoint()?;
                drop(g);
                g = dir.open();
            }
        }
        assert_eq!(served, [true, true]);
        let s = g.summary(ROOT)?;
        assert_eq!(
            s.bounds,
            Interval::new(Score::ratio_down(5, 16)?, Score::ratio_down(11, 16)?)?
        );
        let proof = g.store.proof_bytes(s.proof)?;
        // Two corner dependencies plus the ordinary sibling exactly once.
        assert_eq!(codec::Decoder(&proof[48..]).u64()? & !1, 3 * 8);
        g.checkpoint()?;
        drop(g);
        let mut sizes = vec![];
        revisions::facts(dir, |tag, b| {
            if tag == store::BATCH {
                sizes.push(b.len())
            }
        })?;
        assert_eq!(sizes, [36 + 24 + 16, 36 + 16, 36 + 16]);
        let audit = dir.audit()?;
        assert_eq!(audit.bounds, s.bounds);
        assert_eq!(audit.anomalies, 0);
    }
    for file in ["summary.pages", "facts.seg", "proofs.seg", "queue"] {
        assert!(full.image(file)? == split.image(file)?, "{file}");
    }
    Ok(())
}

// A single legal pair on every turn. The fast attacker rolls independent
// spread damage. The partner and both foes use deterministic damage, and
// either surviving foe can finish both attackers on turn two.
fn spread(hp: u16) -> StaticContext {
    let (mut ctx, _) = deterministic_ko();
    ctx.game_type = GameType::Doubles;
    ctx.active_count = 2;
    for (side, team) in ctx.sides.iter_mut().enumerate() {
        let mon = &mut team.team[0];
        mon.max_hp = if side == 0 { 165 } else { hp };
        let mv = &mut mon.moves[0];
        mv.target = MoveTargetType::AllAdjacentFoes;
        mv.crit_ratio = 0;
        if side == 1 {
            mv.fixed_damage_kind = 2;
            mv.fixed_damage_value = 60;
        }
        let mut partner = mon.clone();
        partner.stats.spe += 1;
        if side == 0 {
            partner.moves[0].fixed_damage_kind = 2;
            partner.moves[0].fixed_damage_value = 1;
        }
        team.team.push(partner);
    }
    ctx
}

fn exact(ctx: &StaticContext, st: &PersistentState, turns: u8, scratch: &mut TurnScratch) -> f64 {
    if let Some(v) = terminal_utility(st) {
        return (1. + v) * 0.5;
    }
    assert!(turns > 0, "fixture must finish within two turns");
    let [a, b] = [0, 1].map(|s| legal_side_actions(ctx, st, s));
    assert_eq!((a.len(), b.len()), (1, 1));
    let step = step_battle(ctx, st, &a[0], &b[0], scratch);
    assert_eq!(step.remaining_mass, 0.);
    step.outcomes
        .iter()
        .map(|o| o.prob * exact(ctx, &o.state, turns - 1, scratch))
        .sum()
}

fn compare(ctx: &StaticContext, st: &PersistentState) -> Result<(Vec<Outcome>, Interval)> {
    let game = NativeGame::new(ctx.clone())?;
    let root = game.region(st.clone())?;
    let chance = game.open_cell(&root, 0, 0)?;
    let events = game.materialize(&root, &chance.data, 0, chance.total as usize)?;
    let dir = Temp::new();
    let mut g = PersistentGraph::open(&dir.0, root, CACHE)?;
    g.advance(&game, 2000)?;
    let info = g.cell_info(ROOT, 0, 0)?.unwrap();
    assert_eq!(info.materialized, info.total);
    assert!(info.mass.ticks() <= S && S - info.mass.ticks() < 1_000_000);
    g.checkpoint()?;
    drop(g);
    let audit = dir.audit()?;
    assert_eq!(audit.anomalies, 0);
    let bounds = audit.bounds;
    let value = exact(ctx, st, 2, &mut TurnScratch::new());
    // All fixture rolls are dyadic and use no truncation.
    let ticks = Score::new((value * S as f64) as u64)?;
    assert!(
        bounds.lower <= ticks && ticks <= bounds.upper,
        "{bounds:?}, exact={value}"
    );
    assert_ne!(bounds, Interval::UNKNOWN);
    Ok((events, bounds))
}

#[test]
fn spread_rolls_fold_jointly_and_enclose_concrete_two_turn_value() -> Result<()> {
    let mut ctx = spread(460);
    for side in [1, 0] {
        let st = make_state(&ctx);
        let [a, b] = [0, 1].map(|s| legal_side_actions(&ctx, &st, s));
        let raw = step_battle(&ctx, &st, &a[0], &b[0], &mut TurnScratch::new());
        assert_eq!(raw.outcomes.len(), 256);
        let (events, bounds) = compare(&ctx, &st)?;
        assert_eq!(events.len(), 1);
        assert!(bounds.lower < bounds.upper);
        let gain = if side == 1 {
            bounds.lower.ticks()
        } else {
            S - bounds.upper.ticks()
        };
        // At the unfavorable corner only two maximum rolls suffice.
        assert!(gain <= S / 256 && S / 256 - gain < 100_000);
        let game = NativeGame::new(ctx.clone())?;
        let lo = game.decode(&events[0].successor)?;
        let hi = game.decode(events[0].upper_successor.as_ref().unwrap())?;
        for i in 0..2 {
            let hps = raw
                .outcomes
                .iter()
                .map(|o| o.state.sides[side].pokemon[i].hp);
            let min = hps.clone().min().unwrap();
            let max = hps.max().unwrap();
            assert_eq!(
                (lo.sides[side].pokemon[i].hp, hi.sides[side].pokemon[i].hp),
                if side == 0 { (min, max) } else { (max, min) }
            );
        }
        ctx.sides.swap(0, 1);
    }
    Ok(())
}

#[test]
fn partners_and_recoil_preserve_the_concrete_damage_pairs() -> Result<()> {
    let mut ctx = spread(545);
    // Keep the spread move unchanged and put the recoil risk on a partner.
    let partner = &mut ctx.sides[0].team[1].moves[0];
    partner.recoil_num = 1;
    partner.recoil_den = 3;
    let state = make_state(&ctx);
    let game = NativeGame::new(ctx)?;
    let region = game.region(state)?;
    let chance = game.open_cell(&region, 0, 0)?;
    let events = game.materialize(&region, &chance.data, 0, chance.total as usize)?;
    let mut pairs = std::collections::HashSet::new();
    for event in events {
        let after = game.decode(&event.successor)?;
        let pair = &after.sides[1].pokemon;
        pairs.insert((pair[0].hp, pair[1].hp));
    }
    assert_eq!(pairs.len(), 256);
    Ok(())
}

fn ability(ctx: &mut StaticContext, side: usize, i: usize, flag: usize, name: &[u8]) {
    let ab = &mut ctx.sides[side].team[i].ability_spec;
    ab.id_hash = fnv1a_id(name);
    ab.flags[flag / 64] |= 1 << (flag % 64);
}

fn sitrus(ctx: &mut StaticContext) {
    let item = &mut ctx.sides[1].team[0].item_spec;
    item.id_hash = fnv1a_id(b"sitrusberry");
    item.archetype = ItemArchetype::SitrusBerry;
    item.opt_flags = 1;
    item.is_berry = true;
    ctx.feature_mask |= feature_bit::SITRUS_BERRY;
}

fn distribution(ctx: &StaticContext, st: &PersistentState) -> crate::engine::StepResult {
    let [a, b] = [0, 1].map(|s| legal_side_actions(ctx, st, s));
    step_battle_dist(ctx, st, &a[0], &b[0], &mut TurnScratch::new())
}

#[test]
fn survive_self_stays_concrete_next_to_an_unconditional_axis() -> Result<()> {
    let mut ctx = spread(460);
    ability(&mut ctx, 1, 1, ability_flag::MOXIE, b"moxie");
    let mut st = make_state(&ctx);
    st.sides[1].pokemon[1].ability_active = true;
    let step = distribution(&ctx, &st);
    assert_eq!(step.outcomes.len(), 1);
    let intact = &step.outcomes[0].state;
    let analyzer = MonotoneAnalyzer::new(&ctx);
    for (i, mode) in [AxisMonoMode::SurviveSelf, AxisMonoMode::Unconditional]
        .into_iter()
        .enumerate()
    {
        let entries = intact.sides[1].pokemon[i].hp_dist.as_ref().unwrap();
        assert_eq!(entries.len(), 16);
        for e in entries.iter() {
            assert_eq!(analyzer.classify_poke_hp(&ctx, intact, 1, i, e.hp), mode);
        }
    }
    let (events, _) = compare(&ctx, &st)?;
    assert_eq!(events.len(), 16);
    let game = NativeGame::new(ctx)?;
    let mut hps = std::collections::BTreeSet::new();
    for event in events {
        let l = game.decode(&event.successor)?;
        let u = game.decode(event.upper_successor.as_ref().unwrap())?;
        let (a, b) = (&l.sides[1].pokemon, &u.sides[1].pokemon);
        assert_eq!(a[0].hp, b[0].hp);
        assert!(a[1].hp > b[1].hp);
        hps.insert(a[0].hp);
    }
    assert_eq!(hps.len(), 16);
    Ok(())
}

#[test]
fn life_orb_grassy_and_unnerve_keep_the_active_sitrus_axis_exact() -> Result<()> {
    let mut ctx = spread(545);
    sitrus(&mut ctx);
    ability(&mut ctx, 0, 0, ability_flag::UNNERVE, b"unnerve");
    ctx.feature_mask |= feature_bit::LIFE_ORB | (1 << 31);
    let orb = &mut ctx.sides[0].team[0].item_spec;
    orb.id_hash = fnv1a_id(b"lifeorb");
    orb.archetype = ItemArchetype::LifeOrb;
    orb.opt_flags = 1 << 5;
    let mut st = make_state(&ctx);
    st.sides[0].pokemon[0].ability_active = true;
    st.sides[0].pokemon[0].item_active = true;
    st.sides[1].pokemon[0].item_active = true;
    st.field.terrain = TerrainId::Grassy;
    st.field.terrain_turns = 4;
    let step = distribution(&ctx, &st);
    let analyzer = MonotoneAnalyzer::new(&ctx);
    let mut below = false;
    for o in &step.outcomes {
        let holder = &o.state.sides[1].pokemon[0];
        assert!(holder.item_active);
        assert_eq!(o.state.sides[0].pokemon[0].hp, 165 - 120 - 16 + 10);
        for e in holder.hp_dist.as_ref().unwrap().iter() {
            below |= e.hp <= 545 / 2;
            assert_eq!(
                analyzer.classify_poke_hp(&ctx, &o.state, 1, 0, e.hp),
                AxisMonoMode::Opaque
            );
        }
    }
    assert!(below);
    let (events, _) = compare(&ctx, &st)?;
    let game = NativeGame::new(ctx.clone())?;
    assert_eq!(events.len(), 16);
    for event in events {
        let l = game.decode(&event.successor)?;
        let u = game.decode(event.upper_successor.as_ref().unwrap())?;
        assert_eq!(l.sides[1].pokemon[0].hp, u.sides[1].pokemon[0].hp);
    }
    // Without suppression the engine consumes the berry at its threshold.
    st.sides[0].pokemon[0].ability_active = false;
    assert!(distribution(&ctx, &st)
        .outcomes
        .iter()
        .any(|o| !o.state.sides[1].pokemon[0].item_active));
    compare(&ctx, &st)?;
    Ok(())
}

#[test]
fn spread_faint_boundaries_preserve_exact_ko_mass() -> Result<()> {
    let ctx = spread(230);
    let st = make_state(&ctx);
    let [a, b] = [0, 1].map(|s| legal_side_actions(&ctx, &st, s));
    let raw = step_battle(&ctx, &st, &a[0], &b[0], &mut TurnScratch::new());
    let wins: f64 = raw
        .outcomes
        .iter()
        .filter(|o| o.terminal == Some(1.))
        .map(|o| o.prob)
        .sum();
    assert!(wins > 0. && wins < 1.);
    let (events, bounds) = compare(&ctx, &st)?;
    let game = NativeGame::new(ctx)?;
    let mut credited = 0;
    for e in events {
        let l = game.decode(&e.successor)?;
        if terminal_utility(&l) == Some(1.) {
            credited += e.probability_lower.ticks();
            assert!(e.upper_successor.is_none());
        } else if let Some(r) = e.upper_successor {
            let u = game.decode(&r)?;
            for (a, b) in l.sides[1].pokemon.iter().zip(&u.sides[1].pokemon) {
                assert_eq!(a.fainted, b.fainted);
                assert_eq!(a.hp == 0, b.hp == 0);
            }
        }
    }
    let expected = (wins * S as f64) as u64;
    assert!(credited <= expected && expected - credited < 1_000_000);
    assert!(bounds.upper == Score::ONE && S - bounds.lower.ticks() < 1_000_000);
    Ok(())
}

#[test]
fn directional_rank_and_fairness_use_live_corner_visits() -> Result<()> {
    let dir = Temp::new();
    let mut g = dir.open();
    g.advance(&Boxes, 1)?;
    g.open_cell(&Boxes, ROOT, 0, 0, 2)?;
    let root = g.summary(ROOT)?;
    let rev = sparse::Revision::load(&mut g.store, root)?;
    let inspect = |g: &mut PersistentGraph| -> Result<_> {
        let group = rev.inspect_group(&mut g.store, 0, |_| true)?;
        Ok((
            group.best.map(|x| x.unwrap().0),
            group.overdue[2].unwrap().0,
        ))
    };
    let (lo, hi, exact) = (NodeId(2), NodeId(3), NodeId(4));
    assert_eq!(inspect(&mut g)?, ([lo, hi], lo));
    let visit = |g: &mut PersistentGraph, id| -> Result<()> {
        let s = g.summary(id)?;
        g.store.visit(s)
    };
    visit(&mut g, lo)?;
    // The upper corner has fewer visits, but cannot win the lower ranking.
    assert_eq!(inspect(&mut g)?, ([lo, hi], hi));
    visit(&mut g, hi)?;
    assert_eq!(inspect(&mut g)?, ([lo, hi], exact));
    for _ in 0..2 {
        visit(&mut g, lo)?;
    }
    // 3/4 divided by four visits (including the prior) now loses to 1/4.
    assert_eq!(inspect(&mut g)?, ([exact, hi], exact));
    Ok(())
}

#[test]
fn native_partial_boxes_rebuild_the_same_prefix_and_reject_other_engine_keys() -> Result<()> {
    use crate::abi::{encode_persistent_state, encode_static_context};
    let mut ctx = spread(460);
    ability(&mut ctx, 1, 1, ability_flag::MOXIE, b"moxie");
    let mut st = make_state(&ctx);
    st.sides[1].pokemon[1].ability_active = true;
    let full = Temp::new();
    let split = Temp::new();
    for (dir, restart) in [(&full, false), (&split, true)] {
        let (mut game, mut g) = NativeGame::start(
            &dir.0,
            &encode_static_context(&ctx),
            &encode_persistent_state(&st),
            CACHE,
        )?;
        g.advance(&game, 1)?;
        let first = g.open_cell(&game, ROOT, 0, 0, 2)?;
        assert_eq!(
            (first.materialized, first.total, g.node_count()),
            (2, 16, 5)
        );
        let mut foreign = g.region(ROOT)?;
        foreign.canonical[3] = b'1';
        assert!(matches!(
            game.decode(&foreign),
            Err(Error::Invalid("context or engine mismatch"))
        ));
        if restart {
            g.checkpoint()?;
            drop(g);
            (game, g) = NativeGame::resume(&dir.0, CACHE)?;
        }
        let next = g.open_cell(&game, ROOT, 0, 0, 4)?;
        assert_eq!(next.materialized, 6);
        assert!(next.mass > first.mass);
        g.advance(&game, 2000)?;
        g.checkpoint()?;
        drop(g);
        assert_eq!(dir.audit()?.anomalies, 0);
    }
    assert_eq!(full.audit()?, split.audit()?);
    for name in ["facts.seg", "proofs.seg", "queue", "summary.pages"] {
        assert!(full.image(name)? == split.image(name)?, "{name}");
    }
    Ok(())
}
