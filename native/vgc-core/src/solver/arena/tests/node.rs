use super::support::*;
#[test]
fn arena_allocates_in_order_and_exposes_nodes() {
    let arena = ChunkedArena::new();
    assert!(arena.is_empty());
    let a = arena
        .alloc(make_state([16, 16, 16, 16]), None)
        .expect("alloc");
    let b = arena
        .alloc(make_state([15, 16, 16, 16]), Some(1.0))
        .expect("alloc");
    assert_eq!(a, NodeId(0));
    assert_eq!(b, NodeId(1));
    assert_eq!(arena.len(), 2);
    assert_eq!(arena.get(a).id, a);
    assert!(arena.get(b).is_terminal());
    assert!(arena.try_get(NodeId(9)).is_none());
    assert!(arena.get(b).link_parent(a, 0));
    assert!(!arena.get(b).link_parent(a, 0));
    assert_eq!(arena.get(b).snapshot_parents().len(), 1);
}

#[test]
fn arena_enforces_max_nodes() {
    let arena = ChunkedArena::new();
    let tt = ShardedTT::new();
    let known = make_state([16, 16, 16, 16]);
    let (first, inserted) = tt
        .get_or_intern(known.clone(), None, &arena, 3)
        .expect("intern");
    assert!(inserted);
    for _ in 0..2 {
        assert!(arena.alloc(make_state([16, 16, 16, 16]), None).is_some());
    }
    assert!(tt
        .get_or_intern(make_state([1, 1, 1, 1]), None, &arena, 3)
        .is_none());
    let (id, inserted) = tt
        .get_or_intern(known, None, &arena, 3)
        .expect("existing state stays reachable");
    assert!(!inserted && id == first);
}

#[test]
fn tt_dedups_single_threaded() {
    let arena = ChunkedArena::new();
    let tt = ShardedTT::new();
    let state = make_state([16, 16, 16, 16]);
    let (first, inserted) = tt
        .get_or_intern(state.clone(), None, &arena, 100)
        .expect("intern");
    assert!(inserted);
    let (second, inserted_again) = tt
        .get_or_intern(state.clone(), None, &arena, 100)
        .expect("intern");
    assert!(!inserted_again);
    assert_eq!(first, second);
    assert_eq!(tt.len(), 1);
    assert_eq!(tt.get(&state), Some(first));
}

#[test]
fn tt_eight_threads_dedup_to_one_node() {
    let arena = Arc::new(ChunkedArena::new());
    let tt = Arc::new(ShardedTT::new());
    let state = make_state([16, 16, 16, 16]);
    let inserted = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..THREADS {
        let arena = Arc::clone(&arena);
        let tt = Arc::clone(&tt);
        let state = state.clone();
        let inserted = Arc::clone(&inserted);
        handles.push(thread::spawn(move || {
            for _ in 0..2_000 {
                let (_, fresh) = tt
                    .get_or_intern(state.clone(), None, &arena, 4096)
                    .expect("intern");
                if fresh {
                    inserted.fetch_add(1, Ordering::AcqRel);
                }
            }
        }));
    }
    for handle in handles {
        handle.join().expect("thread panicked");
    }
    assert_eq!(inserted.load(Ordering::Acquire), 1);
    assert_eq!(tt.len(), 1);
    assert_eq!(arena.len(), 1);
}

#[test]
fn tt_eight_threads_respect_max_nodes() {
    let arena = Arc::new(ChunkedArena::new());
    let tt = Arc::new(ShardedTT::new());
    let mut handles = Vec::new();
    for t in 0..THREADS {
        let arena = Arc::clone(&arena);
        let tt = Arc::clone(&tt);
        handles.push(thread::spawn(move || {
            let mut hp = 100 + t as u16 * 8;
            for _ in 0..64 {
                hp += 1;
                let _ = tt.get_or_intern(state_with_hp(hp), None, &arena, 16);
            }
        }));
    }
    for handle in handles {
        handle.join().expect("thread panicked");
    }
    assert!(arena.len() <= 16);
    assert_eq!(tt.len(), arena.len());
}
