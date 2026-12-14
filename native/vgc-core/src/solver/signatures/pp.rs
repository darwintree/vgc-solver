//! PP witness keys preserve exactly the zero mask. The transition cache
//! and Protect self-loop inspection retain their independent >=3 key.
use super::canonical_masked_state_into;
use crate::context::StaticContext;
use crate::solver::pp_domain::{PpVector, Roster};
use crate::state::PersistentState;

pub(crate) fn pp_nonzero_key(
    ctx: &StaticContext,
    state: &PersistentState,
    dst: &mut PersistentState,
    hp: u16,
) -> Option<PpVector> {
    let roster = Roster::read(state)?;
    canonical_masked_state_into(ctx, state, dst, false, hp, 0, false, false);
    for side in &mut dst.sides {
        for p in &mut side.pokemon {
            if p.fainted {
                continue;
            }
            if p.hp_dist.is_some() {
                return None;
            }
            for v in &mut p.pp[..p.pp_len as usize] {
                if *v != 0 {
                    *v = 255;
                }
            }
        }
    }
    Some(roster.pp)
}
