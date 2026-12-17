//! Opaque IDs never contain addresses. Each environment receives a disjoint
//! increasing range, so issued-but-closed IDs need no tombstones.
use crate::solver::search::SolverSession;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, LazyLock, Mutex, TryLockError};

type Slot = Arc<Mutex<Option<SolverSession>>>;
type HandleResult<T> = Result<T, &'static str>;

#[derive(Default)]
struct Registry {
    generation: u32,
    tables: HashMap<usize, Table>,
}
struct Table {
    generation: u32,
    issued: u32,
    live: HashMap<u64, Slot>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);
const INVALID: &str = "Invalid native session handle";
const CLOSED: &str = "Native session handle is closed";

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn register(env: usize) -> HandleResult<()> {
    let mut registry = registry();
    if registry.tables.contains_key(&env) {
        return Ok(());
    }
    let generation = registry
        .generation
        .checked_add(1)
        .ok_or("Environment IDs exhausted")?;
    registry.generation = generation;
    registry.tables.insert(
        env,
        Table {
            generation,
            issued: 0,
            live: HashMap::new(),
        },
    );
    Ok(())
}

pub(super) fn cleanup(env: usize) {
    let table = registry().tables.remove(&env);
    // No callbacks can enter this environment during teardown. Never hold
    // the registry across a session lock or graph destruction.
    if let Some(table) = table {
        for slot in table.live.into_values() {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut session) = guard.take() {
                session.close_sync();
            }
        }
    }
}

pub(super) fn live_count() -> usize {
    registry()
        .tables
        .values()
        .map(|table| table.live.len())
        .sum()
}

pub(super) fn insert(env: usize, session: SolverSession) -> HandleResult<u64> {
    let slot = Arc::new(Mutex::new(Some(session)));
    let mut registry = registry();
    let table = registry.tables.get_mut(&env).ok_or(INVALID)?;
    table.issued = table.issued.checked_add(1).ok_or("Session IDs exhausted")?;
    let id = (u64::from(table.generation) << 32) | u64::from(table.issued);
    table.live.insert(id, slot);
    Ok(id)
}

fn lookup(env: usize, id: u64) -> HandleResult<Option<Slot>> {
    let registry = registry();
    let table = registry.tables.get(&env).ok_or(INVALID)?;
    if id >> 32 != u64::from(table.generation) || !(1..=table.issued).contains(&(id as u32)) {
        return Err(INVALID);
    }
    Ok(table.live.get(&id).cloned())
}

fn remove(env: usize, id: u64) {
    if let Some(table) = registry().tables.get_mut(&env) {
        table.live.remove(&id);
    }
}

fn acquire(slot: &Slot) -> HandleResult<std::sync::MutexGuard<'_, Option<SolverSession>>> {
    slot.try_lock().map_err(|err| match err {
        TryLockError::WouldBlock => "Native session is busy",
        TryLockError::Poisoned(_) => INVALID,
    })
}

pub(super) fn with_session<T>(
    env: usize,
    id: u64,
    f: impl FnOnce(&mut SolverSession) -> HandleResult<T>,
) -> HandleResult<T> {
    let slot = lookup(env, id)?.ok_or(CLOSED)?;
    let mut guard = acquire(&slot)?;
    let session = guard.as_mut().ok_or(CLOSED)?;
    match catch_unwind(AssertUnwindSafe(|| f(session))) {
        Ok(result) => result,
        Err(_) => {
            remove(env, id);
            guard.take();
            Err("Native session panicked and was closed")
        }
    }
}

fn take_session(env: usize, id: u64) -> HandleResult<Option<SolverSession>> {
    let Some(slot) = lookup(env, id)? else {
        return Ok(None);
    };
    let session = acquire(&slot)?.take();
    remove(env, id);
    Ok(session)
}

pub(super) fn close(env: usize, id: u64) -> HandleResult<bool> {
    Ok(take_session(env, id)?.is_some())
}

pub(super) fn close_sync(env: usize, id: u64) -> HandleResult<bool> {
    let Some(mut session) = take_session(env, id)? else {
        return Ok(false);
    };
    session.close_sync();
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solver::search::tests::deterministic_ko;

    #[test]
    fn close_sync_releases_graph_before_return_and_is_idempotent() {
        let env = 3;
        register(env).unwrap();
        let (ctx, state) = deterministic_ko();
        let session = SolverSession::new(ctx, state, Default::default());
        let memory = Arc::downgrade(&session.shared().memory);
        let id = insert(env, session).unwrap();

        assert_eq!(close_sync(env, id), Ok(true));
        assert!(memory.upgrade().is_none());
        assert_eq!(with_session(env, id, |_| Ok(())), Err(CLOSED));
        assert_eq!(close_sync(env, id), Ok(false));
        assert_eq!(close(env, id), Ok(false));
        cleanup(env);
    }

    #[test]
    fn isolation_busy_panic_and_environment_reuse() {
        let env = 1;
        register(env).unwrap();
        register(2).unwrap();
        let create = || {
            let (ctx, state) = deterministic_ko();
            insert(env, SolverSession::new(ctx, state, Default::default())).unwrap()
        };
        let a = create();
        let b = create();
        assert!(b > a);
        assert_eq!(close(2, a), Err(INVALID));
        with_session(env, a, |_| {
            assert_eq!(close(env, a), Err("Native session is busy"));
            assert_eq!(close(env, b), Ok(true));
            Ok(())
        })
        .unwrap();
        assert!(with_session::<()>(env, a, |_| panic!("test panic")).is_err());
        assert_eq!(with_session(env, a, |_| Ok(())), Err(CLOSED));
        let c = create();
        let held = lookup(env, c).unwrap().unwrap();
        let memory = with_session(env, c, |s| Ok(Arc::downgrade(&s.shared().memory))).unwrap();
        cleanup(env);
        assert!(held.lock().unwrap().is_none());
        assert!(memory.upgrade().is_none());
        register(env).unwrap();
        assert_eq!(close(env, c), Err(INVALID));
        cleanup(env);
        cleanup(2);
    }
}
