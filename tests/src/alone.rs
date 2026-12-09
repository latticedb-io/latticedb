//! One test at a time where a lock meets a launch (found on T-513's gate,
//! 2026-12-09; BACKLOG ED-85).
//!
//! A test binary runs its tests in parallel threads. A thread that launches
//! a process forks: between the fork and the exec the child holds a copy of
//! every descriptor open anywhere in this process — a database's writer lock
//! (`<database>/LOCK`) included. The thread that just closed a database and
//! opens it again is then refused as "open in another writer" until that
//! child execs; a std-only probe reproduces it in seconds
//! (`open → try_lock → drop → open → try_lock` against three spawning
//! threads). The product is not exposed — `latticedb serve` and the tool
//! fork nothing while a database is open — but a test binary that both
//! opens databases in-process and launches binaries is.
//!
//! Every test of such a binary takes this guard, so a lock holder and a
//! launch never overlap. The guard is one per binary: each integration test
//! file is its own process. A test that needs no database and launches
//! nothing may skip it; a test about the lock across processes
//! (`lattice-tx`'s `single_writer`) manages its own children and does.

/// Hold this for the whole test: the tests of this binary run one at a time.
pub fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    // A test that panicked while holding it must not fail the rest.
    ALONE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
