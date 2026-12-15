//! Test-only, one-sided HP abstraction. An axis is a set, never a prior.
//! Chance weights live exclusively on native outcomes and their conditional
//! draws. No result here is installed in the solver graph.
#![forbid(unsafe_code)]

mod admission;
mod backup;
mod search;
mod tests;
mod transfer;
mod validation;

use crate::context::StaticContext;
use crate::state::{PersistentState, PokemonState};

type Axis = (usize, usize);

/// The base stores all non-HP fields, with HP pinned to the minimum of each
/// set so that it is also a valid concrete input to the engine.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct HpSetBox {
    base: PersistentState,
    sets: [Vec<Vec<u16>>; 2],
}

fn axes(state: &PersistentState) -> impl Iterator<Item = Axis> + '_ {
    state
        .sides
        .iter()
        .enumerate()
        .flat_map(|(s, side)| (0..side.pokemon.len()).map(move |i| (s, i)))
}

fn mon(state: &PersistentState, (s, i): Axis) -> &PokemonState {
    &state.sides[s].pokemon[i]
}

impl HpSetBox {
    fn new(ctx: &StaticContext, mut base: PersistentState) -> Result<Self, &'static str> {
        admission::check(ctx, &base)?;
        base.canonicalize_in_place(ctx);
        let sets =
            std::array::from_fn(|s| base.sides[s].pokemon.iter().map(|p| vec![p.hp]).collect());
        Ok(Self { base, sets })
    }

    fn set(&self, (s, i): Axis) -> &[u16] {
        &self.sets[s][i]
    }

    fn replace(
        &mut self,
        ctx: &StaticContext,
        (s, i): Axis,
        mut hp: Vec<u16>,
    ) -> Result<(), &'static str> {
        hp.sort_unstable();
        hp.dedup();
        let p = &mut self.base.sides[s].pokemon[i];
        if hp.is_empty()
            || *hp.last().unwrap() > ctx.sides[s].team[i].max_hp
            || (p.fainted && hp != [0])
            || (!p.fainted && hp[0] == 0)
        {
            return Err("invalid HP set");
        }
        p.hp = hp[0];
        self.sets[s][i] = hp;
        Ok(())
    }

    fn varying(&self) -> impl Iterator<Item = Axis> + '_ {
        axes(&self.base).filter(|&a| self.set(a).len() > 1)
    }

    fn split(&self, ctx: &StaticContext, axis: Axis) -> (Self, Self) {
        let set = self.set(axis);
        let (s, i) = axis;
        let half = ctx.sides[s].team[i].max_hp / 2;
        let boundary = set.partition_point(|&hp| hp <= half);
        let cut = if boundary > 0 && boundary < set.len() {
            boundary
        } else {
            set.len() / 2
        };
        let mut left = self.clone();
        let mut right = self.clone();
        left.replace(ctx, axis, set[..cut].to_vec()).unwrap();
        right.replace(ctx, axis, set[cut..].to_vec()).unwrap();
        (left, right)
    }

    fn alive(&self) -> [usize; 2] {
        self.base
            .sides
            .each_ref()
            .map(|side| side.pokemon.iter().filter(|p| !p.fainted).count())
    }
}
