//! One on-demand reclaimer. Teardown joins it before the addon can unload.
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use super::search::SharedSolver;

// Only producers and drain take WORKER. The worker can finish while its
// joiner holds that lock. None in QUEUE means the worker has exited its loop.
static WORKER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
static QUEUE: Mutex<Option<VecDeque<SharedSolver>>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn run() {
    loop {
        let solver = {
            let mut queue = lock(&QUEUE);
            let Some(solver) = queue.as_mut().and_then(VecDeque::pop_front) else {
                *queue = None;
                return;
            };
            solver
        };
        release(solver);
    }
}

pub(super) fn retire(solver: SharedSolver) {
    let mut worker = lock(&WORKER);
    let mut queue = lock(&QUEUE);
    if let Some(items) = queue.as_mut() {
        if items.is_empty() {
            items.push_back(solver);
            return;
        }
        // Bounded single-slot backpressure: release synchronously when a retired
        // graph is already queued behind the active reclamation job.
        drop(queue);
        drop(worker);
        release(solver);
        return;
    }
    // Empty and idle. Join the previous generation before replacing it.
    if let Some(old) = worker.take() {
        let _ = old.join();
    }
    match thread::Builder::new().name("vgc-reclaim".into()).spawn(run) {
        Ok(handle) => {
            *queue = Some(VecDeque::from([solver]));
            *worker = Some(handle);
        }
        Err(_) => {
            drop(queue);
            drop(worker);
            release(solver);
        }
    }
}

pub(crate) fn drain() {
    let mut worker = lock(&WORKER);
    if let Some(handle) = worker.take() {
        let _ = handle.join();
    }
}

// All search workers have joined. Split ownership across a bounded scope.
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
        let mut helpers = Vec::with_capacity(4);
        for _ in 0..3 {
            if let Ok(h) = thread::Builder::new().spawn_scoped(scope, drain) {
                helpers.push(h);
            }
        }
        if let Ok(h) = thread::Builder::new().spawn_scoped(scope, move || drop(dominance)) {
            helpers.push(h);
        }
        drop((pp_cache, tt));
        drain();
        for helper in helpers {
            let _ = helper.join();
        }
    });
}

#[test]
fn drain_releases_all_queued_graphs_and_can_restart() {
    use crate::solver::search::{tests::deterministic_ko, SolverSession};
    use std::sync::Arc;
    for _ in 0..2 {
        let mut graphs = Vec::new();
        for _ in 0..8 {
            let (ctx, state) = deterministic_ko();
            let mut session = SolverSession::new(ctx, state, Default::default());
            graphs.push(Arc::downgrade(&session.shared().memory));
            session.close();
        }
        drain();
        assert!(graphs.iter().all(|weak| weak.upgrade().is_none()));
    }
}
