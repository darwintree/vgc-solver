//! Native action numbers are indices in legal_side_actions, before any
//! heuristic sorting. The versioned context key is part of every exact state.
mod cursor;
mod folding;
use super::*;
use crate::solver::signatures::MonotoneAnalyzer;
use crate::{
    abi::{
        decode_persistent_state, decode_static_context, encode_persistent_state,
        encode_static_context, ABI_VERSION,
    },
    context::StaticContext,
    engine::{
        check_admission, compute_equivalent_actions, legal_side_actions, step_battle_dist,
        terminal_utility,
    },
    state::{BattlePhase, PersistentState, TurnScratch},
};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    sync::OnceLock,
};

fn engine_key() -> u64 {
    static KEY: OnceLock<u64> = OnceLock::new();
    *KEY.get_or_init(|| {
        // Fail closed across changes to the ABI, turn implementation, legal
        // action order or cursor semantics, even at the same package version.
        macro_rules! sources {
            ($($path:literal),*) => {{
                let mut bytes=b"vgc-proof-native-v2".to_vec();
                bytes.extend(ABI_VERSION.to_le_bytes());
                $(bytes.extend(include_bytes!(concat!("../../../",$path,".rs")));)*
                Region::exact(bytes).fingerprint()
            }}
        }
        sources!(
            "abi",
            "context",
            "state",
            "state/turn",
            "state/copy",
            "state/hash",
            "state/prehash",
            "engine/mod",
            "engine/actions",
            "engine/berries",
            "engine/branch",
            "engine/damage",
            "engine/effects",
            "engine/hit",
            "engine/hit/pipeline",
            "engine/hit/triggers",
            "engine/invariance",
            "engine/move_exec",
            "engine/residual",
            "engine/speed",
            "engine/status_moves",
            "engine/switch",
            "engine/turn",
            "solver/persistent/native/mod",
            "solver/persistent/native/cursor",
            "solver/persistent/native/folding",
            "solver/signatures/analyzer",
            "solver/signatures/analyzer_hp"
        )
    })
}

pub struct NativeGame {
    analyzer: MonotoneAnalyzer,
    ctx: StaticContext,
    key: [u8; 20],
}

impl NativeGame {
    pub fn new(ctx: StaticContext) -> Result<Self> {
        if !check_admission(&ctx).supported {
            return Err(Error::Invalid("unsupported native context"));
        }
        let mut key = [0; 20];
        key[..4].copy_from_slice(b"VGC2");
        key[4..12].copy_from_slice(&engine_key().to_le_bytes());
        key[12..].copy_from_slice(
            &Region::exact(encode_static_context(&ctx))
                .fingerprint()
                .to_le_bytes(),
        );
        Ok(Self {
            analyzer: MonotoneAnalyzer::new(&ctx),
            ctx,
            key,
        })
    }

    pub fn start(
        path: impl AsRef<Path>,
        context: &[u8],
        input: &[u8],
        budget: usize,
    ) -> Result<(Self, PersistentGraph)> {
        let path = path.as_ref();
        let game = Self::from_bytes(context)?;
        let state = decode_persistent_state(input).map_err(|_| Error::Invalid("state ABI"))?;
        let root = game.region(state)?;
        fs::create_dir_all(path)?;
        let mut f = File::options()
            .create_new(true)
            .write(true)
            .open(path.join("ctx.bin"))?;
        f.write_all(context)?;
        f.sync_all()?;
        let graph = PersistentGraph::open(path, root, budget)?;
        Ok((game, graph))
    }

    pub fn resume(path: impl AsRef<Path>, budget: usize) -> Result<(Self, PersistentGraph)> {
        let path = path.as_ref();
        let game = Self::from_bytes(&fs::read(path.join("ctx.bin"))?)?;
        let mut graph = PersistentGraph::resume(path, budget)?;
        game.decode(&graph.region(PersistentGraph::ROOT)?)?;
        Ok((game, graph))
    }

    fn from_bytes(data: &[u8]) -> Result<Self> {
        let ctx = decode_static_context(data).map_err(|_| Error::Invalid("context ABI"))?;
        if encode_static_context(&ctx) != data {
            return Err(Error::Invalid("noncanonical context ABI"));
        }
        Self::new(ctx)
    }

    pub fn region(&self, mut state: PersistentState) -> Result<Region> {
        let mut data = self.key.to_vec();
        if let BattlePhase::Ended { winner } = state.phase {
            // The canonical terminal's empty teams have no ABI active slots.
            data.push(winner);
        } else {
            for (s, side) in state.sides.iter().enumerate() {
                let team = &self.ctx.sides[s].team;
                if side.active_len != self.ctx.active_count
                    || side.pokemon.len() != team.len()
                    || side.active[..side.active_len as usize]
                        .iter()
                        .any(|&i| i < -1 || i >= team.len() as i8)
                    || side.pokemon.iter().zip(team).any(|(p, sp)| {
                        p.hp_dist.is_some() || (!p.fainted && p.pp_len as usize != sp.moves.len())
                    })
                {
                    return Err(Error::Invalid("state/context mismatch or non-concrete HP"));
                }
            }
            state.canonicalize_in_place(&self.ctx);
            data.extend(encode_persistent_state(&state));
        }
        Ok(Region::exact(data))
    }

    pub fn decode(&self, region: &Region) -> Result<PersistentState> {
        let data = region
            .canonical
            .strip_prefix(&self.key)
            .ok_or(Error::Invalid("context or engine mismatch"))?;
        if let [winner] = data {
            return Ok(PersistentState {
                field: Default::default(),
                sides: Default::default(),
                phase: BattlePhase::Ended { winner: *winner },
            });
        }
        decode_persistent_state(data).map_err(|_| Error::Corrupt("native state"))
    }
}

impl Game for NativeGame {
    fn action_order(&self, region: &Region, side: usize, count: usize) -> Result<Vec<usize>> {
        let state = self.decode(region)?;
        let legal = legal_side_actions(&self.ctx, &state, side);
        if legal.len() != count {
            return Err(Error::Corrupt("action dimensions"));
        }
        let mut ranked = legal.clone();
        crate::engine::sort_legal_actions(&self.ctx, &state, side, &mut ranked);
        let mut used = vec![false; count];
        ranked
            .iter()
            .map(|a| {
                let i = legal
                    .iter()
                    .enumerate()
                    .position(|(i, b)| !used[i] && a == b)
                    .ok_or(Error::Corrupt("action permutation"))?;
                used[i] = true;
                Ok(i)
            })
            .collect()
    }

    fn expand(&self, region: &Region) -> Result<Expansion> {
        let st = self.decode(region)?;
        if let Some(value) = terminal_utility(&st) {
            return Ok(Expansion::Terminal(if value > 0.0 {
                Score::ONE
            } else if value < 0.0 {
                Score::ZERO
            } else {
                Score::new(S / 2)?
            }));
        }
        Ok(Expansion::Sparse {
            n_rows: legal_side_actions(&self.ctx, &st, 0).len(),
            n_cols: legal_side_actions(&self.ctx, &st, 1).len(),
        })
    }

    fn open_cell(&self, region: &Region, row: usize, col: usize) -> Result<Chance> {
        let st = self.decode(region)?;
        let ctx = &self.ctx;
        let rows = legal_side_actions(ctx, &st, 0);
        let cols = legal_side_actions(ctx, &st, 1);
        let a = rows.get(row).ok_or(Error::Invalid("row"))?;
        let b = cols.get(col).ok_or(Error::Invalid("column"))?;
        let mut scratch = TurnScratch::new();
        let step = step_battle_dist(ctx, &st, a, b, &mut scratch);
        let mut eq_rows = compute_equivalent_actions(ctx, &st, 0, a, &rows, &step.obs).into_vec();
        let mut eq_cols = compute_equivalent_actions(ctx, &st, 1, b, &cols, &step.obs).into_vec();
        if eq_rows.is_empty() {
            eq_rows.push(row);
        }
        if eq_cols.is_empty() {
            eq_cols.push(col);
        }
        let (total, data) = cursor::build(self, step, &mut scratch)?;
        Ok(Chance {
            rows: eq_rows,
            cols: eq_cols,
            total,
            data,
        })
    }

    fn materialize(
        &self,
        region: &Region,
        data: &[u8],
        start: u64,
        count: usize,
    ) -> Result<Vec<Outcome>> {
        self.decode(region)?;
        cursor::materialize(self, data, start, count)
    }
}
