use super::backup::{chance, conditional, security, utility, Proof};
use super::search::Search;
use super::transfer::{image, shifted, transfer};
use super::*;
use crate::context::{
    ability_flag, fnv1a_id, GameType, ItemArchetype, MoveSpecialKind, MoveTargetType,
    StaticFormeData, TerrainId, TypeId,
};
use crate::engine::{
    branch::expand_state_hp_dists, legal_side_actions, step_battle, terminal_utility, StepResult,
};
use crate::solver::matrix::solve_zero_sum_matrix;
use crate::solver::search::tests::{deterministic_ko, make_state};
use crate::state::{BattlePhase, SideAction, SlotAction, TurnScratch};
use rustc_hash::FxHashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn battle(teams: [usize; 2], slots: u8) -> StaticContext {
    let (mut ctx, _) = deterministic_ko();
    ctx.active_count = slots;
    if slots == 2 {
        ctx.game_type = GameType::Doubles;
    }
    ctx.feature_mask |= 1 << 31;
    for (side, count) in ctx.sides.iter_mut().zip(teams) {
        let mut p = side.team[0].clone();
        p.max_hp = 170;
        p.stats.atk = 100;
        let m = &mut p.moves[0];
        m.fixed_damage_kind = 2;
        m.fixed_damage_value = 50;
        m.base_power = 1;
        m.target = MoveTargetType::AllAdjacentFoes;
        side.team = vec![p; count];
    }
    ctx
}

fn start(ctx: &StaticContext, sets: &[(Axis, &[u16])]) -> HpSetBox {
    let mut state = make_state(ctx);
    for (side, t) in state.sides.iter_mut().zip(&ctx.sides) {
        for (p, sp) in side.pokemon.iter_mut().zip(&t.team) {
            p.ability_active = sp.ability_spec.id_hash != 0;
            p.item_active = sp.item_spec.id_hash != 0;
        }
    }
    let mut b = HpSetBox::new(ctx, state).unwrap();
    for &(a, set) in sets {
        b.replace(ctx, a, set.to_vec()).unwrap();
    }
    b
}

fn concrete(b: &HpSetBox) -> Vec<PersistentState> {
    let mut states = vec![b.base.clone()];
    for (s, i) in b.varying() {
        states = states
            .iter()
            .flat_map(|st| {
                b.set((s, i)).iter().map(move |&hp| {
                    let mut x = st.clone();
                    x.sides[s].pokemon[i].hp = hp;
                    x
                })
            })
            .collect();
    }
    states
}

type Distribution = FxHashMap<PersistentState, f64>;
fn add(ctx: &StaticContext, dist: &mut Distribution, mut state: PersistentState, p: f64) {
    state.canonicalize_in_place(ctx);
    *dist.entry(state).or_default() += p;
}

/// Compare even the weights of individual joint tuples, stronger than
/// checking separate supports. The reference uses native discrete output.
pub(super) fn compare(
    ctx: &StaticContext,
    b: &HpSetBox,
    st: &PersistentState,
    a: &SideAction,
    d: &SideAction,
    step: &StepResult,
) {
    let mut actual = Distribution::default();
    let mut expected = Distribution::default();
    let reference = step_battle(ctx, st, a, d, &mut TurnScratch::new());
    for o in reference.outcomes {
        add(ctx, &mut expected, o.state, o.prob);
    }
    for o in &step.outcomes {
        if o.terminal.is_some() {
            add(ctx, &mut actual, o.state.clone(), o.prob);
            continue;
        }
        let child = image(ctx, b, o).unwrap();
        for (mut out, w) in expand_state_hp_dists(o.state.clone(), o.prob) {
            for (s, i) in axes(st) {
                let axis = (s, i);
                let p = &mut out.sides[s].pokemon[i];
                p.hp = shifted(ctx, b, axis, p.hp, mon(st, axis).hp);
                assert!(child.set(axis).contains(&p.hp));
            }
            add(ctx, &mut actual, out, w);
        }
    }
    assert!((step.remaining_mass + actual.values().sum::<f64>() - 1.).abs() < 1e-11);
    // A partial transfer must embed into every source law, including
    // the individual joint tuple weights. Missing mass buys no credit.
    if step.remaining_mass > 0. {
        for (st, p) in actual {
            assert!(p <= expected.get(&st).copied().unwrap_or(0.) + 1e-11);
        }
        return;
    }
    assert_eq!(reference.remaining_mass, 0.);
    assert_eq!(expected.len(), actual.len());
    for (st, p) in expected {
        assert!((actual[&st] - p).abs() < 1e-11);
    }
}

fn check_pair(ctx: &StaticContext, b: &HpSetBox, a: &SideAction, d: &SideAction) {
    let tr = transfer(ctx, b, a, d, &mut TurnScratch::new());
    for st in concrete(b) {
        compare(ctx, b, &st, a, d, &tr.step);
    }
    if let Some(axis) = search::split_axis(b, &tr.loss, 1, true, 0) {
        let (l, r) = b.split(ctx, axis);
        check_pair(ctx, &l, a, d);
        check_pair(ctx, &r, a, d);
    }
}

/// Full Bellman recursion to terminal states. The depth assertion is a
/// fixture invariant, never a cutoff evaluator.
fn exact(ctx: &StaticContext, st: &PersistentState, depth: u8, memo: &mut Distribution) -> f64 {
    if let Some(v) = terminal_utility(st) {
        return v;
    }
    if let Some(&v) = memo.get(st) {
        return v;
    }
    assert!(depth > 0, "synthetic game did not terminate");
    let rows = legal_side_actions(ctx, st, 0);
    let cols = legal_side_actions(ctx, st, 1);
    let mut cells = Vec::new();
    for a in &rows {
        for d in &cols {
            let step = step_battle(ctx, st, a, d, &mut TurnScratch::new());
            assert_eq!(step.remaining_mass, 0.);
            assert!((step.outcomes.iter().map(|o| o.prob).sum::<f64>() - 1.).abs() < 1e-11);
            let q = step
                .outcomes
                .iter()
                .map(|o| o.prob * exact(ctx, &o.state, depth - 1, memo))
                .sum::<f64>();
            cells.push(q.clamp(-1., 1.));
        }
    }
    let v = solve_zero_sum_matrix(&cells, rows.len(), cols.len(), &mut Default::default())
        .unwrap()
        .value;
    memo.insert(st.clone(), v);
    v
}

pub(super) fn point(proof: &Proof, st: &PersistentState) -> f64 {
    match proof {
        Proof::Uniform(v) => *v,
        Proof::Cut(axis, cut, children) => {
            point(&children[usize::from(mon(st, *axis).hp > *cut)], st)
        }
    }
}

fn exhaustive(ctx: &StaticContext, b: &HpSetBox, depth: u8) -> Vec<f64> {
    for a in legal_side_actions(ctx, &b.base, 0) {
        for d in legal_side_actions(ctx, &b.base, 1) {
            check_pair(ctx, b, &a, &d);
        }
    }
    let mut memo = Distribution::default();
    let mut search = Search::new(ctx, Instant::now() + Duration::from_secs(20), usize::MAX, 0);
    search.recover_all = true;
    let proof = search.prove(b.clone(), depth);
    let mut values = vec![];
    for st in concrete(b) {
        let v = exact(ctx, &st, depth, &mut memo);
        let lower = utility(point(&proof, &st));
        assert!(lower <= v, "{lower} > {v}");
        assert!(v - lower < 1e-10, "lost tightness: {lower} vs {v}");
        values.push(v);
    }
    let min = values.iter().copied().fold(1., f64::min);
    assert!(utility(proof.floor()) <= min);
    assert!(Arc::ptr_eq(&proof, &search.prove(b.clone(), depth)));
    assert!(search.stats.hits > 0);
    // Prevent a vacuous unknown-only implementation passing the inequalities.
    assert!(
        values.iter().all(|&v| v < -0.999999) || concrete(b).iter().any(|s| point(&proof, s) > 0.)
    );
    values
}

fn berry_game() -> StaticContext {
    let mut ctx = battle([2, 1], 1);
    let team = &mut ctx.sides[0].team;
    team[0].stats.spe = 5;
    let a = &mut team[0].ability_spec;
    a.id_hash = fnv1a_id(b"unnerve");
    let bit = ability_flag::UNNERVE;
    a.flags[bit / 64] = 1 << (bit % 64);
    team[1].species_id_hash = fnv1a_id(b"rillaboom");
    team[1].moves[0].fixed_damage_value = 110;
    team[1].ability_spec.id_hash = fnv1a_id(b"grassysurge");
    team[1].ability_spec.sets_terrain = TerrainId::Grassy;
    let item = &mut ctx.sides[1].team[0].item_spec;
    item.id_hash = fnv1a_id(b"sitrusberry");
    item.is_berry = true;
    item.archetype = ItemArchetype::SitrusBerry;
    ctx
}

#[test]
fn unnerve_removal_then_forced_grassy_switch_has_opposite_values() {
    let ctx = berry_game();
    let mut b = start(
        &ctx,
        &[((0, 0), &[1]), ((0, 1), &[28, 30]), ((1, 0), &[84, 85, 87])],
    );
    b.base.field.terrain = TerrainId::Grassy;
    b.base.field.terrain_turns = 1;
    let a = legal_side_actions(&ctx, &b.base, 0).remove(0);
    let d = legal_side_actions(&ctx, &b.base, 1).remove(0);
    let tr = transfer(&ctx, &b, &a, &d, &mut TurnScratch::new());
    assert_eq!(tr.loss[1][0], 1.);
    let values = exhaustive(&ctx, &b, 4);
    for (st, v) in concrete(&b).iter().zip(values) {
        let low = mon(st, (1, 0)).hp <= 85;
        let step = step_battle(&ctx, st, &a, &d, &mut TurnScratch::new());
        let next = &step.outcomes[0].state;
        assert!(matches!(next.phase, BattlePhase::Switch { .. }));
        let milo = mon(next, (1, 0));
        assert_eq!(milo.hp, mon(st, (1, 0)).hp + 10 + if low { 42 } else { 0 });
        assert_eq!(milo.item_active, !low);
        assert_eq!(v, if low { -1. } else { 1. });
        let sw = HpSetBox::new(&ctx, next.clone()).unwrap();
        let x = legal_side_actions(&ctx, next, 0).remove(0);
        let y = legal_side_actions(&ctx, next, 1).remove(0);
        check_pair(&ctx, &sw, &x, &y);
        let out = step_battle(&ctx, next, &x, &y, &mut TurnScratch::new());
        assert_eq!(out.outcomes[0].state.field.terrain, TerrainId::Grassy);
    }
}

#[test]
fn dual_wingbeat_life_orb_and_grassy_cap() {
    let mut ctx = battle([1, 1], 1);
    let p = &mut ctx.sides[0].team[0];
    p.item_spec.archetype = ItemArchetype::LifeOrb;
    p.item_spec.id_hash = fnv1a_id(b"lifeorb");
    let m = &mut p.moves[0];
    m.id_hash = fnv1a_id(b"dualwingbeat");
    m.move_type = TypeId::Flying;
    m.base_power = 40;
    m.fixed_damage_kind = 0;
    m.multihit_min = 2;
    m.multihit_max = 2;
    m.accuracy = 90;
    let b = start(&ctx, &[((0, 0), &[16, 18, 70]), ((1, 0), &[18, 49, 63])]);
    let values = exhaustive(&ctx, &b, 2);
    assert!(values.iter().any(|&v| v > -0.99 && v < 0.99));
    let mut cap = start(&ctx, &[((0, 0), &[162, 166, 170]), ((1, 0), &[160, 165])]);
    cap.base.field.terrain = TerrainId::Grassy;
    cap.base.field.terrain_turns = 3;
    let a = legal_side_actions(&ctx, &cap.base, 0).remove(0);
    let d = legal_side_actions(&ctx, &cap.base, 1).remove(0);
    let step = transfer(&ctx, &cap, &a, &d, &mut TurnScratch::new()).step;
    for s in concrete(&cap) {
        compare(&ctx, &cap, &s, &a, &d, &step);
    }
    assert!(step
        .outcomes
        .iter()
        .any(|o| image(&ctx, &cap, o).unwrap().set((1, 0)) == [170]));
}

#[test]
fn brave_bird_ally_and_foe_recoil_spread_and_multiple_replies() {
    let mut ctx = battle([2, 2], 2);
    let p = &mut ctx.sides[0].team[0];
    p.stats.spe = 220;
    let m = &mut p.moves[0];
    m.id_hash = fnv1a_id(b"bravebird");
    m.move_type = TypeId::Flying;
    m.base_power = 120;
    m.fixed_damage_kind = 0;
    m.recoil_num = 33;
    m.recoil_den = 100;
    m.target = MoveTargetType::Any;
    ctx.sides[1].team[1].stats.spe = 11;
    let mut stronger = ctx.sides[1].team[0].moves[0].clone();
    stronger.fixed_damage_value = 80;
    ctx.sides[1].team[0].moves.push(stronger);
    let b = start(
        &ctx,
        &[
            ((0, 0), &[10, 21]),
            ((0, 1), &[27, 65]),
            ((1, 0), &[25, 130]),
            ((1, 1), &[32]),
        ],
    );
    let values = exhaustive(&ctx, &b, 2);
    assert!(values.contains(&1.));
    assert!(values.iter().any(|v| (v - (2. / 192. - 1.)).abs() < 1e-12));
    let a = legal_side_actions(&ctx, &b.base, 0)
        .into_iter()
        .find(|a| {
            matches!(
                a[0],
                SlotAction::Move {
                    target_side: Some(0),
                    ..
                }
            )
        })
        .unwrap();
    let d = legal_side_actions(&ctx, &b.base, 1).remove(0);
    let step = step_battle(&ctx, &b.base, &a, &d, &mut TurnScratch::new());
    assert!(step.outcomes.iter().all(|o| mon(&o.state, (0, 1)).fainted));
    // Surviving ally: joint recoil varies with the damage roll, but is
    // shared across all 4 source tuples. Both sides have a spread attack.
    for p in &mut ctx.sides[1].team {
        p.moves[0].fixed_damage_value = 10;
    }
    let live = start(&ctx, &[((0, 0), &[145, 160]), ((0, 1), &[152, 170])]);
    let step = transfer(&ctx, &live, &a, &d, &mut TurnScratch::new()).step;
    assert!(step.outcomes.len() > 1);
    for st in concrete(&live) {
        compare(&ctx, &live, &st, &a, &d, &step);
    }
}

#[test]
fn admission_and_set_invariants_fail_closed() {
    let ctx = berry_game();
    let mut b = start(&ctx, &[((0, 1), &[5, 3, 3])]);
    assert_eq!(b.set((0, 1)), [3, 5]);
    for invalid in [vec![], vec![0, 3], vec![171]] {
        assert!(b.replace(&ctx, (0, 1), invalid).is_err());
    }
    let mut bad = ctx.clone();
    bad.sides[0].team[1].moves[0].special_kind = MoveSpecialKind::Brine;
    assert!(HpSetBox::new(&bad, b.base.clone()).is_err());
    let mut bad = ctx.clone();
    bad.sides[0].team[1].moves[0].id_hash = crate::context::id_hash::DIRE_CLAW;
    assert!(HpSetBox::new(&bad, b.base.clone()).is_err());
    let mut bad = ctx.clone();
    bad.sides[0].team[1].item_spec.archetype = ItemArchetype::FocusSash;
    assert!(HpSetBox::new(&bad, b.base.clone()).is_err());
    let mut bad = ctx.clone();
    let p = &mut bad.sides[0].team[1];
    let mut form = StaticFormeData {
        species_id_hash: 1,
        types: p.base_types,
        weight_hg: 1,
        stats: p.stats,
        ability_spec: p.ability_spec,
    };
    form.ability_spec.flags[0] |= 1 << ability_flag::MULTISCALE;
    p.mega_forme = Some(form.clone());
    assert!(HpSetBox::new(&bad, b.base.clone()).is_err());
    let mut bad = ctx.clone();
    bad.sides[0].team[1].alt_formes.push(form);
    assert!(HpSetBox::new(&bad, b.base.clone()).is_err());
    b.base.sides[0].pokemon[1].ability_override_hash = 7;
    assert!(HpSetBox::new(&ctx, b.base).is_err());
}

#[test]
fn weighted_cuts_and_unseen_columns() {
    use crate::state::HpEntry;
    let ctx = battle([1, 1], 1);
    let mut b = start(&ctx, &[]);
    let mut out = b.base.clone();
    out.sides[0].pokemon[0].hp_dist = Some(Box::new(smallvec::smallvec![
        HpEntry {
            hp: 80,
            prob: 0.875
        },
        HpEntry {
            hp: 87,
            prob: 0.125
        }
    ]));
    let cut = Proof::Cut(
        (0, 0),
        85,
        [Arc::new(Proof::Uniform(2.)), Arc::new(Proof::Uniform(0.))],
    );
    let val = utility(conditional(&ctx, &b, &out, &cut));
    assert!(val <= 0.75 && val > 0.74999999999);
    b.replace(&ctx, (0, 0), vec![160, 170]).unwrap();
    assert_eq!(conditional(&ctx, &b, &out, &cut), 0.);
    assert_eq!(security(&[2., 0., 1., 0.], 2), 0.);
    assert!(security(&[2., 0., 0., 2.], 2) > 0.99999999999);
    let mut step = step_battle(
        &ctx,
        &b.base,
        &legal_side_actions(&ctx, &b.base, 0)[0],
        &legal_side_actions(&ctx, &b.base, 1)[0],
        &mut TurnScratch::new(),
    );
    step.outcomes.truncate(1);
    step.outcomes[0].prob = 0.25;
    step.remaining_mass = 0.75;
    assert!(utility(chance(&step, &[2.])) <= -0.5);
}

#[test]
fn two_turn_capped_heal_preserves_the_roll_law() {
    let mut ctx = battle([1, 1], 1);
    for side in &mut ctx.sides {
        side.team[0].moves[0].fixed_damage_value = 100;
    }
    ctx.sides[0].team[0].moves[0].accuracy = 50;
    let mut b = start(&ctx, &[((0, 0), &[140, 160]), ((1, 0), &[155, 160, 169])]);
    b.base.field.terrain = TerrainId::Grassy;
    b.base.field.terrain_turns = 2;
    // Two hits are required, the opponent always KOs on its second attack.
    let values = exhaustive(&ctx, &b, 2);
    assert!(values.iter().all(|v| (*v + 0.5).abs() < 1e-12));
}

#[test]
fn restricted_row_still_faces_the_last_lethal_reply() {
    let mut ctx = battle([1, 1], 1);
    let mut lethal = ctx.sides[1].team[0].moves[0].clone();
    lethal.fixed_damage_value = 150;
    ctx.sides[1].team[0].moves.push(lethal);
    let mut alternative = ctx.sides[0].team[0].moves[0].clone();
    alternative.fixed_damage_value = 45;
    ctx.sides[0].team[0].moves.push(alternative);
    let b = start(&ctx, &[((0, 0), &[60, 80]), ((1, 0), &[70, 85])]);
    let mut search = Search::new(&ctx, Instant::now() + Duration::from_secs(2), 1, 0);
    let proof = search.prove(b.clone(), 2);
    for st in concrete(&b) {
        assert_eq!(exact(&ctx, &st, 2, &mut Distribution::default()), -1.);
        assert_eq!(point(&proof, &st), 0.);
    }
    assert!(search.stats.cells >= 2);
}

#[test]
fn concrete_asymmetric_handoff_and_deadline() {
    for teams in [[3, 2], [2, 3]] {
        let mut ctx = battle(teams, 2);
        for (side, t) in ctx.sides.iter_mut().enumerate() {
            for (i, p) in t.team.iter_mut().enumerate() {
                p.stats.spe += i as u16;
                p.moves[0].fixed_damage_value = if side == 0 { 200 } else { 1 };
            }
        }
        let b = start(&ctx, &[]);
        let mut search = Search::new(&ctx, Instant::now() + Duration::from_secs(3), 1, 500);
        let proof = search.prove(b.clone(), 2);
        assert_eq!(search.stats.leaves, 1);
        assert!(utility(proof.floor()) > 0.99);
        let mut expired = Search::new(&ctx, Instant::now(), 1, 500);
        assert_eq!(utility(expired.prove(b, 2).floor()), -1.);
    }
}

#[path = "bellman.rs"]
mod bellman;
