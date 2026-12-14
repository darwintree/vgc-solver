//! On-demand accounting of a quiescent solver. Includes reserved capacity,
//! padding, and inline fields once in their containing allocation. Hash tables
//! use public capacity times bucket size, excluding private control bytes and
//! unexposed slots. Allocator overhead, worker scratch, result and report
//! storage are outside this accounting model.
use std::alloc::Layout;
use std::sync::{atomic::AtomicUsize, Arc, RwLock};

use rustc_hash::FxHashSet;
use smallvec::{Array, SmallVec};

use super::arena::{NodeId, NodeMatrix, SearchNode};
use super::search::{solve_and_inspect, BoundedSolveOptions, BoundedSolveResult, SharedSolver};
use super::signatures::{MonotoneBoxData, MultiHpAxis};
use crate::context::StaticContext;
use crate::state::{BattlePhase, PersistentState, PreHashedBucketMap};

#[derive(Debug, Default)]
pub struct MemoryCounts {
    pub total_nodes: usize,
    pub initialized_matrix_nodes: usize,
    pub total_matrix_coords: usize,
    pub total_equiv_groups: usize,
    /// Published BoundedOutcome entries, excluding deferred tail elements.
    pub total_outcomes: usize,
    /// Occupied concrete lazy snapshot slots.
    pub total_lazy_snapshots: usize,
    /// Distinct live box allocations, including tail cursors.
    pub total_boxes: usize,
    /// Box endpoints represented by a child ID or a lazy numeric endpoint.
    pub total_box_corners: usize,
    pub pp_cache_entries: usize,
    pub pp_cache_outcomes: usize,
    pub joint_groups: usize,
    pub joint_lazy_only_groups: usize,
    pub joint_watchers: usize,
    pub exact_watchers: usize,
    pub pp_domains: usize,
}

#[derive(Debug, Default)]
pub struct MemoryReport {
    pub counts: MemoryCounts,
    pub total_accounted_bytes: usize,
    pub solver_and_context: usize,
    pub arena_node_structs: usize,
    pub arena_node_states: usize,
    pub arena_node_signatures: usize,
    pub arena_node_parents: usize,
    pub arena_actions_and_meta: usize,
    /// Coordinate and atomic storage, including sparse directories and allocated pages.
    pub matrix_dense_arrays: usize,
    pub matrix_axes_and_solutions: usize,
    pub matrix_groups_and_outcomes: usize,
    pub lazy_snapshots_and_boxes: usize,
    pub tt_table: usize,
    pub pp_template_cache: usize,
    pub dominance_monotone: usize,
    pub dominance_pp: usize,
    pub dominance_joint: usize,
    pub exact_watchers: usize,
    pub pp_domain_interner: usize,
}

impl MemoryReport {
    pub fn categories(&self) -> [(&'static str, usize); 17] {
        [
            ("solver_and_context", self.solver_and_context),
            ("arena_node_structs", self.arena_node_structs),
            ("arena_node_states", self.arena_node_states),
            ("arena_node_signatures", self.arena_node_signatures),
            ("arena_node_parents", self.arena_node_parents),
            ("arena_actions_and_meta", self.arena_actions_and_meta),
            ("matrix_dense_arrays", self.matrix_dense_arrays),
            ("matrix_axes_and_solutions", self.matrix_axes_and_solutions),
            (
                "matrix_groups_and_outcomes",
                self.matrix_groups_and_outcomes,
            ),
            ("lazy_snapshots_and_boxes", self.lazy_snapshots_and_boxes),
            ("tt_table", self.tt_table),
            ("pp_template_cache", self.pp_template_cache),
            ("dominance_monotone", self.dominance_monotone),
            ("dominance_pp", self.dominance_pp),
            ("dominance_joint", self.dominance_joint),
            ("exact_watchers", self.exact_watchers),
            ("pp_domain_interner", self.pp_domain_interner),
        ]
    }
}

pub(crate) fn vec_bytes<T>(values: &Vec<T>) -> usize {
    values.capacity() * size_of::<T>()
}

pub(crate) fn spill<A: Array>(values: &SmallVec<A>) -> usize {
    if values.spilled() {
        values.capacity() * size_of::<A::Item>()
    } else {
        0
    }
}

pub(crate) fn shard_bytes<K, V>(
    shards: &[RwLock<PreHashedBucketMap<K, V>>],
    mut entry: impl FnMut(&K, &V) -> usize,
) -> usize {
    let mut bytes = size_of_val(shards);
    for shard in shards {
        bytes += shard
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .heap_bytes(&mut entry);
    }
    bytes
}

pub(crate) fn state_bytes(state: &PersistentState) -> usize {
    let mut bytes = 0;
    for side in &state.sides {
        bytes += vec_bytes(&side.pokemon);
        for dist in side.pokemon.iter().filter_map(|p| p.hp_dist.as_deref()) {
            bytes += size_of_val(dist) + spill(dist);
        }
    }
    if let BattlePhase::Switch {
        pending_slots,
        remaining_actions,
        ..
    } = &state.phase
    {
        bytes += vec_bytes(pending_slots) + vec_bytes(remaining_actions);
    }
    bytes
}

// Arc stores the strong and weak counts before the (possibly unsized) value.
pub(crate) fn arc_bytes<T: ?Sized>(value: &Arc<T>) -> usize {
    let header = Layout::new::<[AtomicUsize; 2]>();
    let (layout, _) = header.extend(Layout::for_value(&**value)).unwrap();
    layout.pad_to_align().size()
}

#[derive(Default)]
pub(crate) struct SharedAllocations(FxHashSet<*const ()>);

impl SharedAllocations {
    fn first<T: ?Sized>(&mut self, value: &Arc<T>) -> bool {
        self.0.insert(Arc::as_ptr(value).cast())
    }

    fn distribution_bytes(&mut self, axes: &[MultiHpAxis]) -> usize {
        axes.iter()
            .map(MultiHpAxis::backing)
            .filter(|arc| self.first(arc))
            .map(arc_bytes)
            .sum()
    }

    pub(crate) fn state_bytes(&mut self, state: &Arc<PersistentState>) -> usize {
        if self.first(state) {
            arc_bytes(state) + state_bytes(state)
        } else {
            0
        }
    }

    pub(crate) fn box_bytes(&mut self, data: &Arc<MonotoneBoxData>) -> Option<(usize, usize)> {
        if !self.first(data) {
            return None;
        }
        let mut payload = arc_bytes(data)
            + self.state_bytes(&data.base_state)
            + vec_bytes(&data.axes)
            + self.distribution_bytes(&data.axes);
        let mut items = 0;
        if let Some(tail) = &data.tail {
            let backing = &tail.data;
            if self.first(backing) {
                // A cursor retains the consumed prefix as well.
                items = arc_bytes(backing) + size_of_val(&*backing.items);
                payload += size_of_val(&*backing.axes) + self.distribution_bytes(&backing.axes);
                for item in &backing.items {
                    payload += self.state_bytes(&item.base);
                }
            }
        }
        Some((payload, items))
    }
}

impl MemoryReport {
    fn record_box(&mut self, data: &Arc<MonotoneBoxData>, seen: &mut SharedAllocations) {
        if let Some((payload, items)) = seen.box_bytes(data) {
            self.counts.total_boxes += 1;
            self.lazy_snapshots_and_boxes += payload;
            self.matrix_groups_and_outcomes += items;
        }
    }

    fn record_matrix(&mut self, matrix: &NodeMatrix, seen: &mut SharedAllocations) {
        self.counts.initialized_matrix_nodes += 1;
        self.counts.total_matrix_coords += matrix.m * matrix.n;
        self.counts.total_equiv_groups += matrix.groups.len();
        self.matrix_dense_arrays += matrix.cells.heap_bytes();
        self.matrix_axes_and_solutions += matrix.axis_bytes();
        self.matrix_groups_and_outcomes += vec_bytes(&matrix.groups)
            + vec_bytes(&matrix.populated_coords)
            + vec_bytes(&matrix.dirty_groups);
        for group in &matrix.groups {
            self.matrix_groups_and_outcomes += spill(&group.coords);
            let Some(outcomes) = &group.outcomes else {
                continue;
            };
            self.matrix_groups_and_outcomes += vec_bytes(outcomes);
            self.counts.total_outcomes += outcomes.len();
            for outcome in outcomes {
                if let Some(state) = &outcome.lazy_snapshot {
                    self.counts.total_lazy_snapshots += 1;
                    self.lazy_snapshots_and_boxes += seen.state_bytes(state);
                }
                if let Some(data) = &outcome.box_data {
                    self.counts.total_box_corners += usize::from(outcome.has_corner(true))
                        + usize::from(outcome.has_corner(false));
                    self.record_box(data, seen);
                }
            }
        }
    }

    fn record_node(&mut self, node: &SearchNode, seen: &mut SharedAllocations) {
        self.arena_node_states += state_bytes(&node.state);
        self.arena_node_parents += node
            .parents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .heap_bytes();
        self.arena_node_signatures += signature_bytes(node);
        if let Some(Some(info)) = node.protect_info.get() {
            self.arena_actions_and_meta += state_bytes(&info.base_key);
        }
        for actions in [&node.actions1, &node.actions2]
            .into_iter()
            .filter_map(|a| a.get())
        {
            self.arena_actions_and_meta +=
                vec_bytes(actions) + actions.iter().map(spill).sum::<usize>();
        }
        for flags in [&node.action_flags1, &node.action_flags2]
            .into_iter()
            .filter_map(|f| f.get())
        {
            self.arena_actions_and_meta += vec_bytes(flags);
        }
        if let Some(cells) = node.concurrency.get() {
            self.matrix_dense_arrays += cells.heap_bytes();
        }
        if let Some(lock) = node.matrix.get() {
            self.record_matrix(&lock.read().unwrap_or_else(|e| e.into_inner()), seen);
        }
    }
}

pub(crate) fn signature_bytes(node: &SearchNode) -> usize {
    let mut bytes = 0;
    if let Some(Some(sig)) = node.mono_sig.get() {
        bytes += state_bytes(&sig.group_key) + spill(&sig.vec);
    }
    if let Some(Some(sig)) = node.pp_sig.get() {
        bytes += state_bytes(&sig.group_key);
    }
    if let Some(Some(sig)) = node.joint_sig.get() {
        bytes += state_bytes(&sig.group_key.state)
            + spill(&sig.vec)
            + spill(&sig.sides)
            + spill(&sig.bits)
            + spill(&sig.modes);
    }
    bytes
}
impl SharedSolver {
    /// Call after all workers have joined. This traversal deduplicates shared
    /// allocations across the entire graph. Matrix snapshots take precedence over shared watcher keys.
    pub fn memory_report(&self) -> MemoryReport {
        let mut seen = SharedAllocations::default();
        let mut report = MemoryReport {
            solver_and_context: size_of_val(self)
                + arc_bytes(&self.memory)
                + self.analyzer.heap_bytes()
                + vec_bytes(&self.ctx.struggle_move.secondaries),
            arena_node_structs: self.arena.storage_bytes(),
            tt_table: self.tt.heap_bytes(),
            dominance_monotone: self.dominance.monotone.heap_bytes(),
            dominance_pp: self.dominance.pp.heap_bytes(),
            ..MemoryReport::default()
        };
        for side in &self.ctx.sides {
            report.solver_and_context += vec_bytes(&side.team);
            for mon in &side.team {
                report.solver_and_context += vec_bytes(&mon.alt_formes) + vec_bytes(&mon.moves);
                for action in &mon.moves {
                    report.solver_and_context += vec_bytes(&action.secondaries);
                }
            }
        }
        report.counts.total_nodes = self.arena.len();
        for i in 0..report.counts.total_nodes {
            report.record_node(self.arena.get(NodeId(i as u32)), &mut seen);
        }
        report.exact_watchers = self
            .dominance
            .exact
            .heap_bytes(&mut seen, &mut report.counts.exact_watchers);
        report.dominance_joint = self.dominance.joint.heap_bytes(&mut report.counts);
        report.pp_template_cache = self.pp_cache.heap_bytes(&mut report.counts);
        (report.pp_domain_interner, report.counts.pp_domains) = self.arena.domains.storage();
        report.total_accounted_bytes = report.categories().iter().map(|(_, bytes)| bytes).sum();
        report
    }
}

/// Run the regular bounded solve and inspect it before reclamation.
pub fn solve_bounded_with_memory_report(
    ctx: StaticContext,
    state: PersistentState,
    options: BoundedSolveOptions,
) -> (BoundedSolveResult, MemoryReport) {
    solve_and_inspect(ctx, state, options, SharedSolver::memory_report)
}

#[test]
fn memory_report_charges_shared_tail_and_snapshot_once() {
    use super::signatures::{box_format::lazy_tail_bucket, SolverTransitionOutcome};
    use crate::state::{HpDist, PokemonState};

    let dist = HpDist::with_capacity(32);
    let mut state = PersistentState::default();
    let hp_bytes = size_of_val(&dist) + dist.capacity() * size_of::<crate::state::HpEntry>();
    state.sides[0].pokemon.push(PokemonState {
        hp_dist: Some(Box::new(dist)),
        ..Default::default()
    });
    let heap = state.sides[0].pokemon.capacity() * size_of::<PokemonState>() + hp_bytes;
    let state = Arc::new(state);
    let outcome = SolverTransitionOutcome::Concrete {
        prob: 0.5,
        state: state.clone(),
        faint_mask: 0,
    };
    let SolverTransitionOutcome::MonotoneBox(data) =
        lazy_tail_bucket(vec![outcome.clone(), outcome]).unwrap()
    else {
        unreachable!()
    };
    let mut report = MemoryReport::default();
    let mut seen = SharedAllocations::default();
    report.record_box(&data, &mut seen);
    report.record_box(&data, &mut seen);
    assert_eq!(report.counts.total_boxes, 1);
    assert_eq!(
        report.lazy_snapshots_and_boxes,
        arc_bytes(&data) + arc_bytes(&state) + heap
    );
    assert_eq!(
        report.matrix_groups_and_outcomes,
        arc_bytes(&data.tail.as_ref().unwrap().data)
            + size_of_val(&*data.tail.as_ref().unwrap().data.items)
    );
}

#[test]
fn memory_report_counts_full_distribution_once_across_tail_and_live_subranges() {
    use super::protect::tests_support::{make_ctx, make_state, poke, tackle};
    use super::signatures::{
        box_format::lazy_tail_bucket, box_outcome::make_box_or_singleton, AxisMonoMode,
    };
    use crate::state::HpEntry;
    let mon = poke(vec![tackle()]);
    let ctx = make_ctx(
        crate::context::GameType::Singles,
        vec![mon.clone()],
        vec![mon],
    );
    let base = Arc::new(make_state(&ctx));
    let entries = (0..20)
        .map(|i| HpEntry {
            hp: 50 + i,
            prob: 0.05,
        })
        .collect();
    let axis = MultiHpAxis::new(0, 0, entries, AxisMonoMode::Unconditional, false, false);
    let make = |start| make_box_or_singleton(&ctx, 0, &base, 0.5, vec![axis.subrange(start, 10)]);
    let super::signatures::SolverTransitionOutcome::MonotoneBox(bucket) =
        lazy_tail_bucket(vec![make(0), make(10)]).unwrap()
    else {
        unreachable!()
    };
    let live = bucket.split(&ctx, super::signatures::ViolatedSide::None);
    let mut seen = SharedAllocations::default();
    let mut report = MemoryReport::default();
    report.record_box(&bucket, &mut seen);
    let mut expected = arc_bytes(&bucket)
        + arc_bytes(&base)
        + state_bytes(&base)
        + 2 * size_of::<MultiHpAxis>()
        + arc_bytes(axis.backing());
    for item in live {
        let super::signatures::SolverTransitionOutcome::MonotoneBox(data) = item else {
            unreachable!()
        };
        expected += arc_bytes(&data) + vec_bytes(&data.axes);
        report.record_box(&data, &mut seen);
    }
    assert_eq!(report.lazy_snapshots_and_boxes, expected);
}
