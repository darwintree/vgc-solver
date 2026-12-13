//! Eight-thread dominance stress test: no panics, no deadlocks, sound bounds.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use super::support::*;
use crate::solver::arena::{ChunkedArena, NodeId, ShardedTT, DEFAULT_LOWER, DEFAULT_UPPER};
use crate::solver::dominance::{apply_lazy_wakes, DominanceIndex, PropagationOutput};
use crate::solver::signatures::MonotoneAnalyzer;

const THREADS: usize = 8;

#[test]
fn eight_thread_register_propagate_query_is_deadlock_free() {
    let ctx = test_ctx();
    let analyzer = Arc::new(MonotoneAnalyzer::new(&ctx));
    let ctx = Arc::new(ctx);
    let arena = Arc::new(ChunkedArena::new());
    let tt = Arc::new(ShardedTT::new());
    let index = Arc::new(DominanceIndex::new());
    let barrier = Arc::new(Barrier::new(THREADS + 1));

    for hp in (40..200).step_by(10) {
        let st = state(hp, [16, 16, 16, 16]);
        arena.alloc(st, None).expect("alloc");
    }
    for i in 0..arena.len() {
        tt.get_or_intern(
            arena.get(NodeId(i as u32)).state.clone(),
            None,
            &arena,
            1 << 20,
        );
    }

    let done = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    for t in 0..THREADS {
        let (ctx, analyzer, arena, tt, index, barrier, done) = (
            Arc::clone(&ctx),
            Arc::clone(&analyzer),
            Arc::clone(&arena),
            Arc::clone(&tt),
            Arc::clone(&index),
            Arc::clone(&barrier),
            Arc::clone(&done),
        );
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let count = arena.len() as u32;
            for k in 0..2000u32 {
                let id = NodeId((k + t as u32) % count);
                let mut out = PropagationOutput::default();
                index.register_node(&ctx, &analyzer, &arena, id, None, &mut out);
                let node = arena.get(id);
                let improve = 0.001 * (k as f64);
                node.bound
                    .update_lower(DEFAULT_LOWER + improve, 1 + (k as u16 % 8), 0, false);
                let _ =
                    node.bound
                        .update_upper(DEFAULT_UPPER - improve, 1 + (k as u16 % 8), 0, false);
                index.propagate(&arena, id, None, &mut out);
                let st = node.state.clone();
                let _ = index
                    .query_lazy_snapshot(&ctx, &analyzer, &arena, &tt, &st, 0, false, 0, false);
                let mut dirty = Vec::new();
                let _ = apply_lazy_wakes(&arena, &out.lazy_wakes, &mut dirty);
            }
            done.store(true, Ordering::Release);
        }));
    }
    barrier.wait();

    let deadline = Instant::now() + Duration::from_secs(60);
    while !done.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        done.load(Ordering::Acquire),
        "stress threads did not finish (deadlock?)"
    );
    for handle in handles {
        handle.join().expect("thread panicked");
    }
    for i in 0..arena.len() {
        let snap = arena.get(NodeId(i as u32)).bound.read();
        assert!(snap.lower <= snap.upper + 1e-9);
        assert!(snap.lower >= DEFAULT_LOWER - 1e-9);
        assert!(snap.upper <= DEFAULT_UPPER + 1e-9);
    }
}
