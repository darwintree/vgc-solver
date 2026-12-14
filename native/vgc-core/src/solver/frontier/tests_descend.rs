//! Unit tests for per-descendant Auto policy selection, root proof-direction
//! initialization under Joint roots, and direction-aware Joint box splitting.

use std::sync::Arc;

use smallvec::SmallVec;

use crate::solver::arena::{BoundedOutcome, ChunkedArena, NodeId, NodeMatrix};
use crate::solver::matrix::MatrixSolution;
use crate::solver::signatures::{AxisMonoMode, MonotoneBoxData, MultiHpAxis, SplitTarget};
use crate::state::{HpEntry, PersistentState, PokemonState, SideAction};

use super::*;

fn state(tag: u16) -> PersistentState {
    let mut st = PersistentState::default();
    for s in 0..2 {
        st.sides[s].pokemon = vec![PokemonState {
            hp: tag,
            ..PokemonState::default()
        }];
        st.sides[s].active = [0, -1];
        st.sides[s].active_len = 1;
    }
    st
}

pub(super) fn node_with_matrix(arena: &ChunkedArena, m: usize, n: usize, tag: u16) -> NodeId {
    let id = arena.alloc(state(tag), None).expect("alloc");
    let node = arena.get(id);
    let _ = node
        .actions1
        .set((0..m).map(|_| SideAction::new()).collect());
    let _ = node
        .actions2
        .set((0..n).map(|_| SideAction::new()).collect());
    node.publish_initialized();
    let _ = node
        .matrix
        .set(std::sync::RwLock::new(NodeMatrix::new(m, n)));
    id
}

fn set_cell(matrix: &mut NodeMatrix, i: usize, j: usize, lo: f64, hi: f64) {
    let idx = matrix.idx(i, j);
    matrix.set_test_bounds(idx, [lo, hi]);
}

#[test]
fn small_pure_descendant_under_mixed_auto_root_uses_security_with_root_direction() {
    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 2, 2, 100);
    let child = node_with_matrix(&arena, 2, 2, 70);

    // Root is one-sided positive [0.4, 1.0] and mixed (lower_val 0.4 > best_pure_row_floor 0.0).
    arena.get(root).bound.update_lower(0.4, 1, 0, false);
    {
        let mut m = arena.get(root).matrix.get().unwrap().write().unwrap();
        set_cell(&mut m, 0, 0, 0.8, 1.0);
        set_cell(&mut m, 0, 1, 0.0, 1.0);
        set_cell(&mut m, 1, 0, 0.0, 1.0);
        set_cell(&mut m, 1, 1, 0.8, 1.0);
        policy::refresh_axis_stats(&mut m);
        m.lower_solution = Some(MatrixSolution {
            value: 0.4,
            p1: vec![0.5, 0.5],
            p2: vec![0.5, 0.5],
        });
        m.upper_solution = Some(MatrixSolution {
            value: 1.0,
            p1: vec![0.5, 0.5],
            p2: vec![0.5, 0.5],
        });
        for i in 0..2 {
            for j in 0..2 {
                let gid = m.get_or_create_group(i, j).0;
                m.group_mut(gid).outcomes =
                    Some(vec![BoundedOutcome::concrete_interned(1.0, child, 0)]);
            }
        }
    }

    // Small child is PURE on row 0 (lower_val == best_pure_row_floor = 0.2), with
    // upper_solution placing weight on garbage row 1 because upper_val < 1.0.
    // Under Security + Lower proof (inherited from root), it must expand (0, 1)
    // (row 0's weakest response), NOT (1, 1) from upper_solution.p1.
    arena.get(child).bound.update_lower(0.2, 1, 0, false);
    arena.get(child).bound.update_upper(0.95, 1, 0, false);
    {
        let mut m = arena.get(child).matrix.get().unwrap().write().unwrap();
        set_cell(&mut m, 0, 0, 0.9, 0.95);
        set_cell(&mut m, 0, 1, 0.2, 1.0);
        set_cell(&mut m, 1, 0, -1.0, 0.95);
        set_cell(&mut m, 1, 1, -1.0, 1.0);
        policy::refresh_axis_stats(&mut m);
        m.lower_solution = Some(MatrixSolution {
            value: 0.2,
            p1: vec![1.0, 0.0],
            p2: vec![0.0, 1.0],
        });
        m.upper_solution = Some(MatrixSolution {
            value: 0.95,
            p1: vec![0.0, 1.0],
            p2: vec![1.0, 0.0],
        });
        // Mark (0, 0) populated so (0, 1) is the unexpanded cell on row 0.
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![BoundedOutcome::terminal(1.0, 0.9, 0)]);
    }

    let cfg = FrontierConfig {
        focus: FocusTarget::Root,
        focus_goal: None,
        max_nodes: usize::MAX,
        scheduler_width: DEFAULT_SCHEDULER_WIDTH,
        min_gap: min_gap(DEFAULT_SCHEDULER_WIDTH),
        selection_policy: SelectionPolicy::Auto,
        root_is_large_matrix: false,
        virtual_loss: false,
        worker_id: 0,
    };
    let mut scratch = FrontierScratch::new();
    let action = select_frontier(&arena, root, &cfg, &mut scratch);
    assert!(scratch.auto_joint, "root should have selected Joint");
    assert_eq!(
        action,
        Some(FrontierAction::ExpandCell {
            node: child,
            i: 0,
            j: 1,
            group_id: Some(1),
        })
    );
}

#[test]
fn joint_split_emits_directional_target_for_one_sided_survive_self_box() {
    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 2, 2, 100);
    // One-sided positive root [0.5, 1.0]: Joint should prefer Lower and split with SplitTarget::Lower.
    arena.get(root).bound.update_lower(0.5, 1, 0, false);
    let entries: SmallVec<[HpEntry; 16]> = (0..4)
        .map(|i| HpEntry {
            hp: 50 + i,
            prob: 0.25,
        })
        .collect();
    let opaque_box = Arc::new(MonotoneBoxData {
        prob: 1.0,
        faint_mask: 0,
        lower_req_no_faint_mask: 0,
        lower_req_no_drain: false,
        upper_req_no_faint_mask: 0,
        upper_req_no_drain: false,
        base_state: Arc::new(state(50)),
        parent_fainted_mask: 0,
        axes: vec![
            MultiHpAxis::new(
                0,
                0,
                entries.clone(),
                AxisMonoMode::SurviveSelf,
                false,
                false,
            ),
            MultiHpAxis::new(1, 0, entries, AxisMonoMode::SurviveSelf, false, false),
        ],
        can_lower: false,
        can_upper: false,
        tail: None,
    });
    {
        let mut m = arena.get(root).matrix.get().unwrap().write().unwrap();
        for i in 0..2 {
            for j in 0..2 {
                set_cell(&mut m, i, j, if i == j { 0.5 } else { 0.8 }, 1.0);
                let gid = m.get_or_create_group(i, j).0;
                m.group_mut(gid).outcomes =
                    Some(vec![BoundedOutcome::monotone_box(opaque_box.clone())]);
            }
        }
        policy::refresh_axis_stats(&mut m);
        m.lower_solution = Some(MatrixSolution {
            value: 0.65,
            p1: vec![0.5, 0.5],
            p2: vec![0.5, 0.5],
        });
        m.upper_solution = Some(MatrixSolution {
            value: 1.0,
            p1: vec![0.5, 0.5],
            p2: vec![0.5, 0.5],
        });
    }

    let cfg = FrontierConfig {
        focus: FocusTarget::Root,
        focus_goal: None,
        max_nodes: usize::MAX,
        scheduler_width: DEFAULT_SCHEDULER_WIDTH,
        min_gap: min_gap(DEFAULT_SCHEDULER_WIDTH),
        selection_policy: SelectionPolicy::Joint,
        root_is_large_matrix: false,
        virtual_loss: false,
        worker_id: 0,
    };
    let mut scratch = FrontierScratch::new();
    // On turn 0 (at_upper && !at_lower -> turn & 3 != 0 is false on 0, true on 1..=3):
    let mut lowers = 0;
    let mut uppers = 0;
    for _ in 0..4 {
        match select_frontier(&arena, root, &cfg, &mut scratch) {
            Some(FrontierAction::SplitOutcome { target, .. }) => match target {
                SplitTarget::Lower => lowers += 1,
                SplitTarget::Upper => uppers += 1,
                SplitTarget::Any => panic!("Joint split must pass directional SplitTarget"),
            },
            other => panic!("expected SplitOutcome, got {other:?}"),
        }
    }
    assert_eq!((lowers, uppers), (3, 1));
}

#[test]
fn cycle_cell_is_skipped_in_favor_of_non_cycle_sibling() {
    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 1, 1, 100);
    let child = node_with_matrix(&arena, 1, 2, 90);
    {
        let mut m = arena.get(root).matrix.get().unwrap().write().unwrap();
        set_cell(&mut m, 0, 0, -1.0, 1.0);
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![BoundedOutcome::concrete_interned(1.0, child, 0)]);
        policy::refresh_axis_stats(&mut m);
    }
    {
        let mut m = arena.get(child).matrix.get().unwrap().write().unwrap();
        // (0, 0) has wider gap but cycles back to root; (0, 1) is unexpanded.
        set_cell(&mut m, 0, 0, -1.0, 1.0);
        set_cell(&mut m, 0, 1, -0.5, 0.5);
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![BoundedOutcome::concrete_interned(1.0, root, 0)]);
        policy::refresh_axis_stats(&mut m);
    }
    let cfg = FrontierConfig {
        selection_policy: SelectionPolicy::Joint,
        ..FrontierConfig::default()
    };
    let mut scratch = FrontierScratch::new();
    assert_eq!(
        select_frontier(&arena, root, &cfg, &mut scratch),
        Some(FrontierAction::ExpandCell {
            node: child,
            i: 0,
            j: 1,
            group_id: Some(0),
        })
    );
}

#[test]
fn find_any_frontier_descends_unresolved_box_corner_before_splitting() {
    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 1, 1, 100);
    let corner = arena.alloc(state(80), None).expect("alloc");
    let entries: SmallVec<[HpEntry; 16]> = (0..4)
        .map(|i| HpEntry {
            hp: 80 + i,
            prob: 0.25,
        })
        .collect();
    let box_data = Arc::new(MonotoneBoxData {
        prob: 1.0,
        faint_mask: 0,
        lower_req_no_faint_mask: 0,
        lower_req_no_drain: false,
        upper_req_no_faint_mask: 0,
        upper_req_no_drain: false,
        base_state: Arc::new(state(80)),
        parent_fainted_mask: 0,
        axes: vec![MultiHpAxis::new(
            0,
            0,
            entries,
            AxisMonoMode::Unconditional,
            false,
            false,
        )],
        can_lower: true,
        can_upper: true,
        tail: None,
    });
    let mut outcome = BoundedOutcome::monotone_box(box_data);
    outcome.child = Some(corner);
    outcome.upper_child = Some(corner);
    {
        let mut m = arena.get(root).matrix.get().unwrap().write().unwrap();
        set_cell(&mut m, 0, 0, -1.0, 1.0);
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![outcome]);
    }
    let mut path = Vec::new();
    assert_eq!(
        scan_with_path(&arena, root, &FrontierConfig::default(), &mut path),
        Some(FrontierAction::Initialize { node: corner })
    );
}

#[test]
fn stale_solved_child_emits_refresh_instead_of_none() {
    let arena = ChunkedArena::new();
    let root = node_with_matrix(&arena, 1, 1, 100);
    let child = node_with_matrix(&arena, 1, 1, 90);
    // Child was already solved concurrently, while root's cell still looks wide.
    arena.get(child).bound.update_lower(1.0, 1, 0, false);
    arena.get(root).take_dirty();
    {
        let mut m = arena.get(root).matrix.get().unwrap().write().unwrap();
        set_cell(&mut m, 0, 0, -1.0, 1.0);
        let gid = m.get_or_create_group(0, 0).0;
        m.group_mut(gid).outcomes = Some(vec![BoundedOutcome::concrete_interned(1.0, child, 0)]);
        policy::refresh_axis_stats(&mut m);
    }
    let cfg = FrontierConfig {
        selection_policy: SelectionPolicy::Joint,
        ..FrontierConfig::default()
    };
    let mut scratch = FrontierScratch::new();
    let mut path = Vec::new();
    assert_eq!(
        select_frontier_with_path(&arena, root, &cfg, &mut scratch, &mut path),
        Some(FrontierAction::RefreshOnly { node: root })
    );
    assert!(arena.get(root).is_dirty());
}
