//! One process-wide drop worker. A slot covers both queueing and destruction.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::OnceLock;
use std::thread;

use super::search::SharedSolver;

static WORKER: OnceLock<Option<SyncSender<SharedSolver>>> = OnceLock::new();
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

fn start_worker() -> Option<SyncSender<SharedSolver>> {
    fn assert_send_static<T: Send + 'static>() {}
    assert_send_static::<SharedSolver>();

    let (tx, rx) = sync_channel::<SharedSolver>(1);
    thread::Builder::new()
        .name("vgc-reclaim".into())
        .spawn(move || {
            for solver in rx {
                release(solver);
                IN_FLIGHT.store(0, Ordering::Release);
            }
        })
        .ok()?;
    Some(tx)
}

// All search workers have joined. Split ownership across a bounded scope,
// keeping the single slot until every chunk and index is gone.
fn release(solver: SharedSolver) {
    if solver.arena.len() < 2048 {
        return;
    }
    let SharedSolver {
        arena,
        dominance,
        pp_cache,
        tt,
        ..
    } = solver;
    let chunks = std::sync::Mutex::new(arena.into_chunks());
    thread::scope(|scope| {
        let drain = || loop {
            let next = chunks.lock().unwrap_or_else(|e| e.into_inner()).next();
            let Some(chunk) = next else { break };
            drop(chunk);
        };
        for _ in 0..3 {
            let _ = thread::Builder::new().spawn_scoped(scope, drain);
        }
        let _ = thread::Builder::new().spawn_scoped(scope, move || drop(dominance));
        drop((pp_cache, tt));
        drain();
    });
}

pub(super) fn retire(solver: SharedSolver) {
    let Some(tx) = WORKER.get_or_init(start_worker) else {
        return; // Worker creation failed. Drop the owned solver here.
    };
    if IN_FLIGHT
        .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        release(solver);
        return; // Synchronous backpressure while a graph is still being freed.
    }
    if let Err(err) = tx.send(solver) {
        drop(err.0);
        IN_FLIGHT.store(0, Ordering::Release);
    }
}
