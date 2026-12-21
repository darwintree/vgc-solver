//! Replay the full-PP dev/13-bulk input from VGC_SUBGAMES_ROOT. All commands
//! use zero-based native action indices, as in the exported checkpoint routes.
use super::super::{horizon, race::Race};
use super::{
    decode_persistent_state, decode_static_context, legal_side_actions, point, step_battle, Game,
    State, StaticContext, StepOutcome, TurnScratch, EPS,
};
use crate::solver::sided::{read_pp, validate_root};
use std::{env, fs, path::PathBuf};

fn root() -> (StaticContext, State, Game) {
    let dir = env::var_os("VGC_SUBGAMES_ROOT").map_or_else(
        || PathBuf::from("/tmp/pokemon-13bulk-inputs/dev/13-bulk"),
        PathBuf::from,
    );
    let ctx = decode_static_context(&fs::read(dir.join("ctx.bin")).unwrap()).unwrap();
    let s = decode_persistent_state(&fs::read(dir.join("state.bin")).unwrap()).unwrap();
    validate_root(&ctx, &s, 16).unwrap();
    assert_eq!(point(&s).hp.map(|h| h.lo), [154, 157, 132, 135]);
    assert!(read_pp(&s).into_iter().eq(ctx
        .sides
        .iter()
        .flat_map(|side| &side.team)
        .flat_map(|p| &p.moves)
        .map(|m| m.max_pp)));
    assert_eq!(horizon(&ctx, &s, 16), Some(16));
    let g = Game::compile_with_resources(&ctx, &s, 16);
    (ctx, s, g)
}

fn turn(ctx: &StaticContext, s: &State, cell: [usize; 2]) -> Vec<StepOutcome> {
    let [a, b] = [0, 1].map(|i| legal_side_actions(ctx, s, i)[cell[i]].clone());
    let step = step_battle(ctx, s, &a, &b, &mut TurnScratch::new());
    assert_eq!(step.remaining_mass, 0.);
    assert!((step.outcomes.iter().map(|o| o.prob).sum::<f64>() - 1.).abs() < EPS);
    step.outcomes
}

fn branch(ctx: &StaticContext, s: &State, cell: [usize; 2], hp: [u16; 4]) -> State {
    let mut matches = turn(ctx, s, cell)
        .into_iter()
        .filter(|o| o.terminal.is_none() && o.prob > 0. && point(&o.state).hp.map(|h| h.lo) == hp);
    let next = matches.next().expect("unreachable checkpoint").state;
    assert!(matches.next().is_none(), "ambiguous checkpoint {hp:?}");
    next
}

const DUEL: [u16; 4] = [0, 80, 0, 135];
const HOUND_GUARDS: [usize; 2] = [9, 8]; // Protect vs Smart Strike
const AGGRON_GUARDS: [usize; 2] = [1, 0]; // Last Respects vs Protect
const EMPTY_RESPECTS: [usize; 2] = [2, 5]; // Empty ally vs immune Low Kick
const EMPTY_SNEAK: [usize; 2] = [8, 5]; // Empty ally vs immune Low Kick

fn trade(ctx: &StaticContext, s: &State) -> State {
    let protected = branch(ctx, s, [49, 37], [0, 157, 68, 135]);
    let trade = branch(ctx, &protected, [0, 48], DUEL);
    assert_eq!(point(&trade).guard, [0; 4]);
    assert_eq!(trade.sides[0].pokemon[1].pp, [11, 16, 20, 7]);
    assert_eq!(trade.sides[1].pokemon[1].pp, [8, 8, 20, 10]);
    trade
}

fn unchanged_hp(ctx: &StaticContext, s: &State, cell: [usize; 2]) -> State {
    let mut outcomes = turn(ctx, s, cell);
    assert_eq!(outcomes.len(), 1, "cell {cell:?}");
    let o = outcomes.pop().unwrap();
    assert!(o.terminal.is_none());
    assert_eq!(point(&o.state).hp.map(|h| h.lo), DUEL);
    o.state
}

fn alternate(ctx: &StaticContext, mut s: State, rounds: usize) -> State {
    for _ in 0..rounds {
        s = unchanged_hp(ctx, &s, HOUND_GUARDS);
        assert_eq!(point(&s).guard, [0, 1, 0, 0]);
        s = unchanged_hp(ctx, &s, AGGRON_GUARDS);
        assert_eq!(point(&s).guard, [0, 0, 0, 1]);
    }
    s
}

// Each first-turn damage pair leaves both alive. Draw twice from that native
// joint law. Last Respects acts first and always KOs by the third open turn.
fn open_wins(ctx: &StaticContext, trade: &State) -> (f64, f64) {
    let rolls: Vec<_> = turn(ctx, trade, [1, 8])
        .into_iter()
        .map(|o| {
            assert!(o.terminal.is_none());
            let [_, h, _, a] = point(&o.state).hp.map(|x| x.lo);
            assert!(3 * (135 - a) >= 135);
            (80 - h, 135 - a, o.prob)
        })
        .collect();
    let (mut two, mut three) = (0., 0.);
    for &(h1, a1, p) in &rolls {
        for &(h2, a2, q) in &rolls {
            if a1 + a2 >= 135 {
                two += p * q;
            }
            if a1 + a2 >= 135 || h1 + h2 < 80 {
                three += p * q;
            }
        }
    }
    (two, three)
}

fn check_bound(actual: f64, expected: f64) {
    // Allow the downward 2^-30 quantization at successive convolutions.
    assert!(
        actual <= expected + EPS && expected - actual < 1e-8,
        "checkpoint {actual}, expected {expected}"
    );
}

// The two fastest full-power hits either finish the duel or put the
// slower attacker in range of the priority move. This is an independent
// reference for the threshold benchmark, including the PP handoff.
#[test]
#[ignore = "requires VGC_SUBGAMES_ROOT pointing to dev/13-bulk"]
fn threshold_duel_prices_two_open_turns_and_a_priority_finisher() {
    use super::super::model::Cmd;
    let (ctx, start, g) = root();
    let split = branch(&ctx, &start, [41, 37], [0, 157, 66, 107]);
    let duel = branch(&ctx, &split, [0, 48], [0, 62, 0, 107]);
    let b = point(&duel);
    let pp = read_pp(&duel);
    assert_eq!(b.guard, [0; 4]);
    assert_eq!((pp[4], pp[6], pp[7], pp[12], pp[15]), (10, 20, 8, 8, 10));
    assert!(pp[4] >= pp[12] + 2 && pp[15] >= pp[7] + 2 && pp[6] > pp[12]);
    let t = &g.turns[0];
    let damage = |cmd| g.damage(t, &b, Cmd(cmd));
    let (respects, sneak, strike) = (damage(19), damage(27), damage(61));
    assert_eq!((g.orb[1], g.orb[3]), (0, 0));
    for k in [4, 6, 15] {
        assert_eq!(g.moves[k].accuracy, 100);
        assert!(!g.moves[k].recoil);
    }
    assert!(t.rank[4] > t.rank[15] && t.rank[6] > t.rank[15]);
    assert!(2 * respects.normal[0] + sneak.normal[0] >= 107);
    // Couple each alternative with the same crit bit and roll. Houndstone's
    // alternative attacks never beat Last Respects. Aggron's other attacks
    // cannot damage Houndstone at all.
    for k in 0..16 {
        for other in [damage(23), sneak] {
            assert!(other.normal[k] <= respects.normal[k] && other.crit[k] <= respects.crit[k]);
        }
        for other in [damage(53), damage(57)] {
            assert_eq!((other.normal[k], other.crit[k]), (0, 0));
        }
    }
    assert!(respects.crit[15] < 107 && strike.crit[15] < 62);
    // Restore integer joint masses from the native 23:1, 16-roll law.
    // Neither combatant can faint on the first open turn.
    const DEN: u64 = 384 * 384;
    let rolls = turn(&ctx, &duel, [1, 8])
        .into_iter()
        .map(|o| {
            assert!(o.terminal.is_none());
            let [_, h, _, a] = point(&o.state).hp.map(|x| x.lo);
            let mass = (o.prob * DEN as f64).round() as u64;
            assert!((o.prob - mass as f64 / DEN as f64).abs() < EPS);
            (62 - h, 107 - a, mass)
        })
        .collect::<Vec<_>>();
    assert_eq!(rolls.iter().map(|r| r.2).sum::<u64>(), DEN);
    let mut wins = 0;
    for &(h, a, p) in &rolls {
        for &(k, z, q) in &rolls {
            if a + z >= 107 || h + k < 62 {
                wins += p * q;
            }
        }
    }
    assert_eq!((wins, DEN * DEN), (8_756_284_906, 21_743_271_936));
}

#[test]
#[ignore = "requires VGC_SUBGAMES_ROOT pointing to dev/13-bulk"]
fn aggron_protect_leaves_enough_pp_for_three_unblocked_attacks() {
    let (ctx, root, g) = root();
    let focus = branch(&ctx, &root, [40, 37], [0, 157, 35, 135]);
    let duel = branch(&ctx, &focus, [0, 40], [0, 118, 0, 135]);
    let pp = read_pp(&duel);
    assert_eq!((pp[4], pp[12]), (10, 7));
    assert_eq!(point(&duel).guard, [0, 0, 0, 1]);
    // Houndstone moves first and survives even two maximum Smart Strikes.
    assert_eq!(Race::new(&g, 0).checkpoint(&g, point(&duel), &pp), 1.);
}

#[test]
#[ignore = "requires VGC_SUBGAMES_ROOT pointing to dev/13-bulk"]
fn last_respects_pp_crosses_the_three_open_turn_boundary() {
    let (ctx, root, g) = root();
    let race = Race::new(&g, 0);
    let score = |s: &State| race.checkpoint(&g, point(s), &read_pp(s));
    let trade = trade(&ctx, &root);
    let (two, three) = open_wins(&ctx, &trade);
    check_bound(score(&trade), three);

    let low = alternate(&ctx, trade, 7);
    assert_eq!(low.sides[0].pokemon[1].pp, [4, 16, 20, 0]);
    assert_eq!(low.sides[1].pokemon[1].pp, [1, 8, 20, 3]);
    check_bound(score(&low), three);
    check_bound(
        Race::new(&g, 1).checkpoint(&g, point(&low), &read_pp(&low)),
        1. - three,
    );

    // The empty ally aim spends the fourth PP. Aggron can now block one
    // of the three remaining attempts with a fresh Protect.
    let spent = unchanged_hp(&ctx, &low, EMPTY_RESPECTS);
    assert_eq!(spent.sides[0].pokemon[1].pp, [3, 16, 20, 0]);
    assert_eq!(spent.sides[1].pokemon[1].pp, [1, 8, 19, 3]);
    assert_eq!(point(&spent).guard, [0; 4]);
    check_bound(score(&spent), two);
}

#[test]
#[ignore = "requires VGC_SUBGAMES_ROOT pointing to dev/13-bulk"]
fn identical_hp_and_pp_with_different_protect_histories() {
    let (ctx, root, g) = root();
    let trade = trade(&ctx, &root);
    let (two, three) = open_wins(&ctx, &trade);
    let start = unchanged_hp(&ctx, &trade, EMPTY_RESPECTS);
    let repeat = alternate(&ctx, unchanged_hp(&ctx, &start, EMPTY_SNEAK), 5);
    let fresh = unchanged_hp(&ctx, &alternate(&ctx, start, 5), EMPTY_SNEAK);
    assert_eq!(read_pp(&repeat), read_pp(&fresh));
    assert_eq!(repeat.sides[0].pokemon[1].pp, [5, 16, 19, 2]);
    assert_eq!(repeat.sides[1].pokemon[1].pp, [3, 8, 18, 5]);
    assert_eq!(point(&repeat).guard, [0, 0, 0, 1]);
    assert_eq!(point(&fresh).guard, [0; 4]);

    // Five attempts and three Protect PP guarantee two open turns. On
    // the pessimistic Protect clock, a third needs failures on 1, 3, 5
    // when starting at streak one. A fresh streak can block all three.
    let race = Race::new(&g, 0);
    let score = |s: &State| race.checkpoint(&g, point(s), &read_pp(s));
    check_bound(score(&fresh), two);
    check_bound(score(&repeat), two + (three - two) * (8. / 27.));
}

#[test]
#[ignore = "requires VGC_SUBGAMES_ROOT pointing to dev/13-bulk"]
fn every_protect_attempt_spends_pp_and_only_success_extends_the_streak() {
    let (ctx, root, g) = root();
    let mut s = trade(&ctx, &root);
    let (_, three) = open_wins(&ctx, &s);
    for attempt in 1u8..=8 {
        let mut success = 0.;
        let mut next = None;
        for o in turn(&ctx, &s, AGGRON_GUARDS) {
            assert!(o.terminal.is_none());
            let a = &o.state.sides[1].pokemon[1];
            assert_eq!(a.pp[0], 8 - attempt);
            assert_eq!(o.state.sides[0].pokemon[1].pp[0], 11 - attempt);
            if a.hp == 135 {
                assert_eq!(a.protect_streak, attempt.min(6));
                success += o.prob;
                next = Some(o.state);
            } else {
                assert_eq!(a.protect_streak, 0);
            }
        }
        let denominator = 3u32.pow(u32::from((attempt - 1).min(6)));
        assert!((success - 1. / f64::from(denominator)).abs() < EPS);
        s = next.expect("missing successful Protect");
    }
    // The streak is still capped at six, but the last Protect PP is spent.
    check_bound(
        Race::new(&g, 0).checkpoint(&g, point(&s), &read_pp(&s)),
        three,
    );
}

#[test]
#[ignore = "requires VGC_SUBGAMES_ROOT pointing to dev/13-bulk"]
fn bulk_preserves_the_four_open_turn_guarantee() {
    let (ctx, root, g) = root();
    let bulk = branch(&ctx, &root, [19, 1], [0, 157, 132, 131]);
    let pp = read_pp(&bulk);
    assert_eq!(point(&bulk).guard, [0, 1, 0, 0]);
    assert_eq!((pp[9], pp[15], pp[7]), (16, 12, 7));
    // Brave Bird + Smart Strike guarantee at least five open turns.
    // The four-turn union bound over 16 target sequences already gives
    // 0.96073299. Later opportunities preserve that same plan's wins.
    let race = Race::new(&g, 1);
    let lower = race.checkpoint(&g, point(&bulk), &pp);
    assert!((0.96073298..=1.).contains(&lower), "bulk P2 {lower}");

    // The parent allows eight blocks in eleven remaining attempts. Its
    // fourth open turn is probabilistic, but still clears the 0.95 cutoff.
    let parent = race.score(point(&bulk), 1);
    assert!((0.95..=lower).contains(&parent), "parent P2 {parent}");
}

#[test]
#[ignore = "requires VGC_SUBGAMES_ROOT pointing to dev/13-bulk"]
fn protected_first_turn_keeps_native_history_and_the_actual_resource_vector() {
    let (ctx, initial, _) = root();
    for (row, count) in [(36, 10), (30, 12), (31, 10)] {
        let outcomes = turn(&ctx, &initial, [row, 37]);
        assert_eq!(outcomes.len(), count);
        for o in outcomes {
            let st = o.state;
            assert_eq!(point(&st).guard, [1, 0, 0, 0]);
            assert_eq!(st.sides[0].pokemon[0].pp[1], 7);
            assert!(st.sides[1].pokemon[0].last_move_failed);
            assert_ne!(st.field.last_move_id_hash, 0);
            let depth = horizon(&ctx, &st, 16).expect("unobserved battle history");
            let g = Game::compile(&ctx, &st, depth);
            assert_eq!(g.root, point(&st));
            for (m, pp) in g.moves.iter().zip(read_pp(&st)) {
                assert_eq!(m.initial_pp, pp);
            }
            let mut r = super::Replay {
                ctx: ctx.clone(),
                game: g,
                actions: [0, 1].map(|s| legal_side_actions(&ctx, &st, s)),
                scratch: TurnScratch::new(),
            };
            // Consecutive Protect, direct targeting, immunity, recoil
            // and Last Respects when a KO can change its power.
            for pair in [[36, 37], [40, 37], [49, 37], [41, 1], [30, 60]] {
                r.check(&st, 0, pair);
            }
        }
    }
}

// Solve a replayed one-against-two checkpoint by two fixed conditional
// policies. Native transitions verify all unilateral replies at each step.
// The unrestricted search does not read these commands or weights.
#[test]
#[ignore = "requires VGC_SUBGAMES_ROOT pointing to dev/13-bulk"]
fn priority_and_heavy_attack_mix_against_all_replies() {
    let (ctx, root, g) = root();
    let focus = branch(&ctx, &root, [40, 37], [0, 157, 35, 135]);
    let second = branch(&ctx, &focus, [1, 48], [0, 87, 22, 87]);
    let start = branch(&ctx, &second, [1, 18], [0, 37, 22, 36]);
    let b = point(&start);
    let pp = read_pp(&start);
    assert_eq!([pp[4], pp[6], pp[10], pp[12]], [9, 20, 8, 8]);
    assert_eq!(b.guard, [0; 4]);
    let picks = super::super::grid::candidates(&g, 0, b.mask() as usize, 12, false);
    for i in [1, 6] {
        assert!(picks.contains(&g.reduced[b.mask() as usize][0][i]));
    }

    let timer = std::time::Instant::now();
    let race = [0, 1].map(|side| Race::new(&g, side));
    let prep = timer.elapsed();
    let proof = Priority {
        ctx: &ctx,
        g: &g,
        race,
    };
    let lower = proof.value(&start, 0, 0);
    let upper = UNIT - proof.value(&start, 1, 0);
    let elapsed = timer.elapsed();
    eprintln!(
        "priority units [{lower},{upper}] / {UNIT}, prepare={prep:?} search={:?} total={elapsed:?}",
        elapsed - prep
    );
    assert!(lower <= upper && upper - lower < UNIT / 1_000_000);
    assert!(lower * 5569 <= UNIT * 3243 && UNIT * 3243 <= upper * 5569);
}

// Keep both 1/384 and 1/512 exactly representable.
const UNIT: u64 = 3 << 40;
struct Priority<'a> {
    ctx: &'a StaticContext,
    g: &'a Game,
    race: [Race; 2],
}

impl Priority<'_> {
    fn value(&self, s: &State, side: usize, depth: usize) -> u64 {
        let board = point(s);
        if board.mask() != 14 || depth > 2 {
            return (self.race[side].checkpoint(self.g, board, &read_pp(s)) * UNIT as f64) as u64;
        }
        let skarmory_guarded = board.guard[2] > 0;
        let moves: &[(usize, u64)] = match (side, depth) {
            // Shadow Sneak into the faster foe or Protect. On the
            // continuation mix Sneak with Last Respects into the slow foe.
            (0, 0) => &[(6, 1104), (9, 4465)],
            (0, 1) if board.guard[1] > 0 && skarmory_guarded => &[(6, 72), (1, 23)],
            (0, 1) if board.guard[1] > 0 => &[(6, 24), (1, 23)],
            (0, 2) if skarmory_guarded && board.guard[3] > 0 => &[(6, 1)],
            // Concentrated attacks or guard our faster attacker.
            (1, 0) => &[(48, 3384), (68, 2185)],
            (1, 1) if board.guard[1] > 0 && skarmory_guarded => &[(48, 26), (68, 69)],
            (1, 1) if board.guard[1] > 0 => &[(48, 24), (68, 23)],
            _ => {
                return (self.race[side].checkpoint(self.g, board, &read_pp(s)) * UNIT as f64)
                    as u64
            }
        };
        self.security(s, side, moves, |child| self.value(child, side, depth + 1))
    }

    // Fix our distribution before enumerating the opponent's legal replies.
    // Price a whole mixture against one reply before taking the minimum.
    fn security(
        &self,
        s: &State,
        side: usize,
        moves: &[(usize, u64)],
        child: impl Fn(&State) -> u64,
    ) -> u64 {
        let n = legal_side_actions(self.ctx, s, 1 - side).len();
        // H can spend all eight Protect PP before the ninth double attack.
        let rows = 9 + usize::from(read_pp(s)[7] > 0);
        assert_eq!(n, [100, rows][side]);
        let weights = moves.iter().map(|m| m.1).sum::<u64>();
        // Three distinct speeds, up to three 1/384 rolls and one 3/4
        // accuracy check (Mega Kick). The first three turns have at most
        // two past Protect successes per slot. Later only H can Protect,
        // with the denominator capped at 3^6. Recover integer masses and
        // round down once per reply, after combining both actions.
        const SCALE: u128 = 384u128.pow(3) * 4 * 3u128.pow(6);
        let mut low = UNIT;
        for j in 0..n {
            let mut mix = 0u128;
            for &(i, w) in moves {
                let mut total = 0;
                for o in turn(self.ctx, s, if side == 0 { [i, j] } else { [j, i] }) {
                    let mass = o.prob * SCALE as f64;
                    assert!((mass - mass.round()).abs() < 0.01);
                    let p = mass.round() as u128;
                    total += p;
                    let value = if let Some(u) = o.terminal {
                        (0.5 * (1. + if side == 0 { u } else { -u }) * UNIT as f64) as u64
                    } else {
                        child(&o.state)
                    };
                    mix += u128::from(w) * p * u128::from(value);
                }
                assert_eq!(total, SCALE);
            }
            low = low.min((mix / (SCALE * u128::from(weights))) as u64);
        }
        low
    }

    // H = Houndstone, S = Skarmory, A = Aggron. In a duel only credit a
    // guaranteed win. Sneak outspeeds S and Last Respects outspeeds A.
    // Actual remaining PP must cover every block and one open turn.
    fn finish(&self, s: &State) -> u64 {
        let b = point(s);
        let pp = read_pp(s);
        let enough = match b.mask() {
            6 => pp[6] > pp[10],
            10 => pp[4] > pp[12],
            _ => false,
        };
        if enough && self.race[0].checkpoint(self.g, b, &pp) == 1. {
            UNIT
        } else {
            0
        }
    }

    // Mix Sneak into S with Last Respects into A. Only a successful
    // double Protect gets another mixed turn. All other unresolved
    // three-survivor branches, including a second double block, get zero.
    fn attacks(&self, s: &State, sneak: u64, respects: u64, repeat: bool) -> u64 {
        self.security(s, 0, &[(6, sneak), (1, respects)], |next| {
            let b = point(next);
            if repeat && b.mask() == 14 && b.guard[2] > 0 && b.guard[3] > 0 {
                self.attacks(next, sneak, respects, false)
            } else {
                self.finish(next)
            }
        })
    }

    // Both foes target H. Optionally replace Brave Bird with S's Protect
    // on the first turn and after H blocks it. Then always double attack.
    // Credit P2 nothing for duels or any survival after nine attacks.
    fn pressure(&self, s: &State, hits: u64, depth: usize) -> u64 {
        let b = point(s);
        if b.mask() != 14 || depth == 9 {
            return 0;
        }
        let moves = if hits > 0 && depth == 0 {
            let guard = hits * (3 * 384 + hits);
            vec![(48, edge_den(hits) - guard), (68, guard)]
        } else if hits > 0 && depth == 1 && b.guard[1] > 0 {
            let q = if b.guard[2] > 0 { 3 } else { 1 };
            vec![(48, q * 384 + hits - q * hits), (68, q * hits)]
        } else {
            vec![(48, 1)]
        };
        self.security(s, 1, &moves, |next| self.pressure(next, hits, depth + 1))
    }
}

// Write p = hits/384 for surviving Smart Strike after Sneak KOs S.
// H survives damage 29 at 30 HP and also the four rolls of 30 at 31 HP.
// After H protects, S can protect with probability 1/q. Against double
// attack or S protecting, the two attacking rows suggest [[p,p(1-1/q)],
// [0,1]]. This gives the candidate continuation p/(1+p/q). At the
// checkpoint mix Sneak and Protect using [[p,0],[p/(1+p),p/(1+p/3)]].
// These small matrices only propose weights. All prices above come from
// native transitions and one-sided guarantees against every legal reply.
fn edge_den(hits: u64) -> u64 {
    3 * 384 * 384 + 6 * 384 * hits + hits * hits
}

#[test]
#[ignore = "requires VGC_SUBGAMES_ROOT pointing to dev/13-bulk"]
fn adjacent_hp_changes_the_priority_security_score() {
    let (ctx, start, g) = root();
    let focus = branch(&ctx, &start, [40, 37], [0, 157, 35, 135]);
    let second = branch(&ctx, &focus, [1, 48], [0, 87, 22, 87]);
    let [lo, hi] = [30, 31].map(|h| branch(&ctx, &second, [1, 18], [0, h, 22, 36]));
    let mut same = lo.clone();
    same.sides[0].pokemon[1].hp += 1;
    assert_eq!(same, hi);
    assert_eq!(point(&lo).guard, [0; 4]);
    assert_eq!(
        &read_pp(&lo)[4..],
        &[9, 16, 20, 8, 19, 14, 8, 16, 8, 8, 20, 9]
    );

    let proof = Priority {
        ctx: &ctx,
        g: &g,
        race: [0, 1].map(|i| Race::new(&g, i)),
    };
    // Reproduce the simple witnesses first, in P1 win-plus-half-draw units.
    assert_eq!(UNIT - proof.pressure(&lo, 0, 0), 23 * UNIT / 384);
    assert_eq!(proof.attacks(&hi, 3, 1, true), 115 * UNIT / 512);

    let bounds = [&lo, &hi].map(|s| {
        let hits = turn(&ctx, s, [6, 48])
            .iter()
            .filter(|o| o.terminal.is_none())
            .map(|o| {
                let b = point(&o.state);
                assert_eq!(b.mask(), 10);
                assert_eq!(b.hp[3].lo, 36);
                let mass = o.prob * 384.;
                assert!((mass - mass.round()).abs() < EPS);
                mass.round() as u64
            })
            .sum::<u64>();
        let hp = point(s).hp[1].lo;
        assert_eq!(hits, if hp == 30 { 23 } else { 115 });
        let sneak = 2 * hits * 384;
        let lower = proof.security(s, 0, &[(6, sneak), (9, edge_den(hits) - sneak)], |next| {
            let b = point(next);
            if b.mask() == 14 && b.guard[1] > 0 {
                let q = if b.guard[2] > 0 { 3 } else { 1 };
                proof.attacks(next, q * 384, hits, true)
            } else {
                proof.finish(next)
            }
        });
        let upper = UNIT - proof.pressure(s, hits, 0);
        eprintln!("H={hp} HP, survival={hits}/384, P1 score [{lower},{upper}] / {UNIT}");
        assert!(lower <= upper && upper - lower < UNIT / 1_000_000_000);
        (lower, upper)
    });
    assert!(100 * bounds[1].0 > 100 * bounds[0].1 + 18 * UNIT);
}
