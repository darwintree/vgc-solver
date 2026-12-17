use std::{cell::Cell, env, fs, path::PathBuf};
use vgc_core::{self as core, solver::persistent::verify_native_observed};
use vgc_rounding::{self as sh, probability::COLLISIONS};

struct Check {
    orig: core::context::StaticContext,
    twin: sh::context::StaticContext,
    turns: Cell<u64>,
}
impl Check {
    fn step(
        &self,
        st: &core::state::PersistentState,
        alt: &sh::state::PersistentState,
        i: usize,
        j: usize,
        depth: u32,
    ) -> u128 {
        assert!(depth <= 32);
        self.turns.set(self.turns.get() + 1);
        let a = core::engine::legal_side_actions(&self.orig, st, 0);
        let b = core::engine::legal_side_actions(&self.orig, st, 1);
        let x = sh::engine::legal_side_actions(&self.twin, alt, 0);
        let y = sh::engine::legal_side_actions(&self.twin, alt, 1);
        assert_eq!((a.len(), b.len()), (x.len(), y.len()));
        assert_eq!(
            core::abi::encode_side_action(&a[i]),
            sh::abi::encode_side_action(&x[i])
        );
        assert_eq!(
            core::abi::encode_side_action(&b[j]),
            sh::abi::encode_side_action(&y[j])
        );
        let one = core::engine::step_battle_dist(
            &self.orig,
            st,
            &a[i],
            &b[j],
            &mut core::state::TurnScratch::new(),
        );
        let two = sh::engine::step_battle_dist(
            &self.twin,
            alt,
            &x[i],
            &y[j],
            &mut sh::state::TurnScratch::new(),
        );
        assert_eq!(one.outcomes.len(), two.outcomes.len());
        assert_eq!(one.remaining_mass.to_bits(), two.remaining_mass.to_bits());
        let mut worst = 0;
        for (original, shadow) in one.outcomes.iter().zip(&two.outcomes) {
            assert_eq!(original.prob.to_bits(), shadow.prob.to_bits());
            let mut loss = shadow.prob.deficit();
            let u = &original.state;
            let v = &shadow.state;
            assert_eq!(
                core::abi::encode_persistent_state(u),
                sh::abi::encode_persistent_state(v)
            );
            let mut axes = 0;
            for side in &v.sides {
                for mon in &side.pokemon {
                    if let Some(dist) = &mon.hp_dist {
                        axes += 1;
                        loss += dist.iter().map(|e| e.prob.deficit()).max().unwrap();
                    }
                }
            }
            assert!(axes <= 12);
            if matches!(u.phase, core::state::BattlePhase::Switch { .. })
                && (0..2)
                    .all(|side| core::engine::legal_side_actions(&self.orig, u, side).len() == 1)
            {
                loss += self.step(u, v, 0, 0, depth + 1);
            }
            worst = worst.max(loss);
        }
        worst
    }
}
fn main() {
    let dir = PathBuf::from(env::args_os().nth(1).expect("expected proof base"));
    let ctx = fs::read(dir.join("input/ctx.bin")).unwrap();
    let st = fs::read(dir.join("input/state.bin")).unwrap();
    let check = Check {
        orig: core::abi::decode_static_context(&ctx).unwrap(),
        twin: sh::abi::decode_static_context(&ctx).unwrap(),
        turns: Cell::new(0),
    };
    let total = Cell::new(0u128);
    let largest = Cell::new(0u128);
    let cells = Cell::new(0u64);
    let audit = verify_native_observed(
        &dir.join("store"),
        96 << 20,
        &ctx,
        &st,
        |game, region, row, col| {
            let state = game.decode(region)?;
            let twin =
                sh::abi::decode_persistent_state(&core::abi::encode_persistent_state(&state))
                    .unwrap();
            let loss = check.step(&state, &twin, row, col, 0);
            largest.set(largest.get().max(loss));
            total.set(total.get() + loss);
            cells.set(cells.get() + 1);
            if cells.get() % 100000 == 0 {
                eprintln!(
                    "cells={} turns={} collision_ticks={}",
                    cells.get(),
                    check.turns.get(),
                    COLLISIONS.get()
                );
            }
            Ok(())
        },
    )
    .unwrap();
    // Each possible proof path visits a historical claim at most once.
    // A normal claim uses at most one transition on that path. An inline
    // strategy tree uses up to five. Sum all checked cell errors as well,
    // and use the tighter of the two independent overestimates.
    let steps = u128::from(audit.proofs_checked) + 4 * u128::from(audit.strategy_trees);
    println!(
        "model_lower={} model_upper={}",
        audit.bounds.lower.ticks(),
        audit.bounds.upper.ticks()
    );
    println!(
        "max_cell_loss={} sum_cell_losses={}",
        largest.get(),
        total.get()
    );
    let margin = (steps * largest.get()).min(total.get()) + COLLISIONS.get();
    let lower = u128::from(audit.bounds.lower.ticks()).saturating_sub(margin);
    let upper = (u128::from(audit.bounds.upper.ticks()) + margin).min(1u128 << 63);
    println!("cells={} turns={} proofs={} strategy_trees={} collision_ticks={} margin={} lower={} upper={} scale={} width_lt_20pct={}",cells.get(),check.turns.get(),audit.proofs_checked,audit.strategy_trees,COLLISIONS.get(),margin,lower,upper,1u128<<63,5*(upper-lower)<1u128<<63);
}
