use super::{
    codec::*,
    graph::derive,
    store::{scratch, Store, MODEL},
    *,
};
use std::{fs::File, path::Path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Audit {
    pub bounds: Interval,
    pub proofs_checked: u64,
    pub strategy_trees: u64,
    /// Verification stops with an explicit error on the first anomaly.
    pub anomalies: u64,
}

struct Claim {
    owner: NodeId,
    generation: Generation,
    witness: WitnessId,
    bounds: Interval,
}

impl Claim {
    fn read(d: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self {
            owner: NodeId(d.u64()?),
            generation: Generation(d.u64()?),
            witness: WitnessId(d.u64()?),
            bounds: d.bounds()?,
        })
    }
}

/// Each work unit emits at most one certificate. Use a sparse disk array
/// keyed by generation to deduplicate shared descendants and a disk FIFO
/// to avoid either recursion or an unbounded in-memory frontier.
struct Pending {
    seen: File,
    queue: File,
    front: u64,
    back: u64,
}

impl Pending {
    fn new() -> Result<Self> {
        Ok(Self {
            seen: scratch()?,
            queue: scratch()?,
            front: 0,
            back: 0,
        })
    }

    fn add(&mut self, id: ProofId, generation: Generation) -> Result<()> {
        let at = generation
            .0
            .checked_mul(8)
            .ok_or(Error::Corrupt("generation"))?;
        if at < self.seen.metadata()?.len() {
            let mut buf = [0; 8];
            read_at(&mut self.seen, at, &mut buf)?;
            match ProofId(u64::from_le_bytes(buf)) {
                ProofId(0) => (),
                known if known == id => return Ok(()),
                _ => return Err(Error::Corrupt("duplicate generation")),
            }
        }
        write_at(&mut self.seen, at, &id.0.to_le_bytes())?;
        write_at(&mut self.queue, self.back, &id.0.to_le_bytes())?;
        self.back += 8;
        Ok(())
    }

    fn pop(&mut self) -> Result<Option<ProofId>> {
        if self.front == self.back {
            return Ok(None);
        }
        let mut buf = [0; 8];
        read_at(&mut self.queue, self.front, &mut buf)?;
        self.front += 8;
        Ok(Some(ProofId(u64::from_le_bytes(buf))))
    }
}

/// Audit the last committed snapshot with the writer closed. Only referenced
/// proofs are read. Historical children must match their cited versions,
/// even when the child now has a stronger published summary.
pub fn verify_root_proof(
    path: impl AsRef<Path>,
    root: NodeId,
    cache_bytes: usize,
) -> Result<Audit> {
    let path = path.as_ref();
    let mut store = Store::snapshot(path, cache_bytes)?;
    audit_store(&mut store, root)
}

/// Anchor the proof to independently supplied input and regenerate the
/// native facts cited by every reachable historical certificate.
pub(super) fn verify_native(path: &Path, bytes: usize, ctx: &[u8], state: &[u8]) -> Result<Audit> {
    verify_native_observed(path, bytes, ctx, state, |_, _, _, _| Ok(()))
}

/// Regenerate every cited action pair and optionally cross-check its
/// probability law. The observer can reject a fact but cannot supply one.
pub fn verify_native_observed(
    path: &Path,
    bytes: usize,
    ctx: &[u8],
    state: &[u8],
    observe: impl Fn(&NativeGame, &Region, usize, usize) -> Result<()>,
) -> Result<Audit> {
    struct Observed<F>(NativeGame, F);
    impl<F: Fn(&NativeGame, &Region, usize, usize) -> Result<()>> Game for Observed<F> {
        fn expand(&self, region: &Region) -> Result<Expansion> {
            self.0.expand(region)
        }
        fn open_cell(&self, region: &Region, row: usize, col: usize) -> Result<Chance> {
            let law = self.0.open_cell(region, row, col)?;
            self.1(&self.0, region, row, col)?;
            Ok(law)
        }
        fn materialize(
            &self,
            region: &Region,
            data: &[u8],
            start: u64,
            count: usize,
        ) -> Result<Vec<Outcome>> {
            self.0.materialize(region, data, start, count)
        }
    }
    if std::fs::read(path.join("ctx.bin"))? != ctx {
        return Err(Error::Invalid("input context mismatch"));
    }
    let mut store = Store::snapshot(path, bytes)?;
    let game = NativeGame::new(
        crate::abi::decode_static_context(ctx).map_err(|_| Error::Invalid("context ABI"))?,
    )?;
    let root = PersistentGraph::ROOT;
    check_root(&game, &store.region(root)?, state)?;
    let summary = store.summary(root)?;
    replay(
        &mut store,
        root,
        summary.proof,
        Some(summary.bounds),
        Some(&Observed(game, observe)),
    )
}

pub(super) fn check_root(game: &NativeGame, region: &Region, state: &[u8]) -> Result<()> {
    let st = crate::abi::decode_persistent_state(state).map_err(|_| Error::Invalid("state ABI"))?;
    if game.region(st)? != *region {
        return Err(Error::Invalid("input state mismatch"));
    }
    Ok(())
}

pub(super) fn audit_store(store: &mut Store, root: NodeId) -> Result<Audit> {
    let summary = store.summary(root)?;
    store.region(root)?;
    replay(store, root, summary.proof, Some(summary.bounds), None)
}

/// Replay a particular historical publication, even after the owner's
/// current strategies, open groups and cursor positions have changed.
pub fn verify_proof(
    path: impl AsRef<Path>,
    root: NodeId,
    proof: ProofId,
    cache_bytes: usize,
) -> Result<Audit> {
    let mut store = Store::snapshot(path.as_ref(), cache_bytes)?;
    store.region(root)?;
    replay(&mut store, root, proof, None, None)
}

fn replay(
    store: &mut Store,
    root: NodeId,
    proof: ProofId,
    expected: Option<Interval>,
    native: Option<&dyn Game>,
) -> Result<Audit> {
    let mut audit = Audit {
        bounds: Interval::UNKNOWN,
        proofs_checked: 0,
        strategy_trees: 0,
        anomalies: 0,
    };
    if proof.0 == 0 {
        if expected.is_some_and(|b| b != Interval::UNKNOWN) {
            return Err(Error::Corrupt("missing root proof"));
        }
        return Ok(audit);
    }

    let mut pending = Pending::new()?;
    let bytes = store.proof_bytes(proof)?;
    let claim = Claim::read(&mut Decoder(&bytes))?;
    if claim.owner != root
        || expected.is_some_and(|b| b != claim.bounds)
        || claim.generation > store.generation()
    {
        return Err(Error::Corrupt("root claim"));
    }
    audit.bounds = claim.bounds;
    pending.add(proof, claim.generation)?;
    while let Some(id) = pending.pop()? {
        let data = store.proof_bytes(id)?;
        let mut d = Decoder(&data);
        let claim = Claim::read(&mut d)?;
        let mut node = store.summary(claim.owner)?;
        if claim.generation.0 == 0 || (node.n_rows == 0 && node.witness() != Some(claim.witness)) {
            return Err(Error::Corrupt("proof binding"));
        }
        let region = store.region(claim.owner)?;
        // Resolve the immutable head at publication, even if the live
        // chain has since been extended, compacted or reweighted.
        node.model = store.reference_by_id(MODEL, claim.witness.0)?;
        let prior_id = if node.n_rows != 0 {
            ProofId(d.u64()?)
        } else {
            ProofId(0)
        };
        let mut dependency = |store: &mut Store, child: NodeId, prior: ProofId| {
            if prior.0 == 0 {
                store.summary(child)?;
                return Ok(Interval::UNKNOWN);
            }
            if prior >= id {
                return Err(Error::CircularProof(prior));
            }
            let bytes = store.proof_bytes(prior)?;
            let dep = Claim::read(&mut Decoder(&bytes))?;
            if dep.generation >= claim.generation {
                return Err(Error::CircularProof(prior));
            }
            if dep.owner != child {
                return Err(Error::Corrupt("wrong successor"));
            }
            pending.add(prior, dep.generation)?;
            Ok(dep.bounds)
        };
        let prior = if prior_id.0 != 0 {
            dependency(store, claim.owner, prior_id)?
        } else {
            Interval::UNKNOWN
        };
        if node.n_rows != 0 && d.0.starts_with(&tactics::TREE.to_le_bytes()) {
            if tactics::verify(d, node, native.map(|game| (game, &region)))?.intersect(prior)?
                != claim.bounds
            {
                return Err(Error::Corrupt("tactical bound"));
            }
            audit.proofs_checked += 1;
            audit.strategy_trees += 1;
            continue;
        }
        let mut refs = evidence::Reader::new(d, node.n_rows != 0)?;
        if let Some(game) = native {
            match game.expand(&region)? {
                Expansion::Terminal(value)
                    if node.n_rows == 0 && claim.bounds == Interval::new(value, value)? => {}
                Expansion::Sparse { n_rows, n_cols }
                    if n_rows == node.n_rows as usize && n_cols == node.n_cols as usize =>
                {
                    sparse::Revision::load(store, node)?
                        .replay_transitions(store, game, &region, refs.scope)?;
                }
                _ => return Err(Error::Corrupt("native model mismatch")),
            }
        }
        let derived = derive(store, node, refs.scope, |store, child| {
            let proof = refs.next(store)?;
            dependency(store, child, proof)
        })?
        .intersect(prior)?;
        refs.end()?;
        if derived != claim.bounds {
            return Err(Error::Corrupt("unjustified bound"));
        }
        audit.proofs_checked += 1;
    }
    Ok(audit)
}
