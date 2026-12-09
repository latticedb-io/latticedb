//! SPEC-03 §8, DEC-50: a database belongs to the process that opened it.
//!
//! This binary holds ONE test, on purpose. It forks for real; a forked child
//! of a process whose other threads are inside an allocator can wait for a
//! lock that will never be released, so no other test runs beside it. The
//! child builds nothing: what a probe needs is made before the fork, and the
//! child makes one call and leaves.

mod common;

use common::*;
use lattice_core::value::Value;
use lattice_tx::{Command, Kernel, Read, TxError};

unsafe extern "C" {
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn _exit(code: i32) -> !;
}

type Probe<'a> = Box<dyn Fn(&mut Kernel) -> bool + 'a>;

/// A command's refusal: `INTERNAL`, and the detail says who opened it.
fn internal(answer: Result<impl std::fmt::Debug, lattice_tx::KernelError>) -> bool {
    matches!(
        &answer,
        Err(e) if e.code == lattice_tx::codes::INTERNAL && e.detail.contains("opened by process")
    )
}

/// An open-level refusal: the typed error itself.
fn foreign(answer: Result<impl std::fmt::Debug, TxError>) -> bool {
    matches!(&answer, Err(TxError::ForeignProcess { owner, current }) if *current != *owner)
}

/// Run `probe` in a forked child on its copy of `what`, and say whether the
/// child was refused.
fn in_a_child(name: &'static str, run: impl FnOnce() -> bool) -> bool {
    // SAFETY: the child makes one call on a copy of what the parent made,
    // with what the parent made, and leaves at once.
    let child = unsafe { fork() };
    assert!(child >= 0, "{name}: fork failed");
    if child == 0 {
        unsafe { _exit(if run() { 0 } else { 1 }) };
    }
    let mut status = 0;
    // SAFETY: `child` is a child of this process, not waited for before.
    let waited = unsafe { waitpid(child, &mut status, 0) };
    assert_eq!(waited, child, "{name}: the child was waited for");
    assert_eq!(
        status & 0x7F,
        0,
        "{name}: the child exited, it was not signalled"
    );
    (status >> 8) & 0xFF == 0
}

#[test]
fn a_forked_child_is_refused_at_every_entry_and_the_parents_journal_is_unchanged() {
    let dir = test_dir("forked-child");
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema_ops() })
        .expect("install schema");
    let who = subject();
    let node = || Command::CreateNode {
        graph: key("pm"),
        node_type: key("project"),
        parent: None,
        attrs: vec![(key("title"), Value::str("from the child").expect("title"))],
    };
    let command = node();
    let read = Read::Snapshot {
        graph: None,
        subtree: None,
        at_epoch: None,
    };
    let export_to = dir.join("from-the-child");
    let ops = schema_ops();

    let probes: Vec<(&'static str, Probe<'_>)> = vec![
        (
            "execute",
            Box::new(|k| internal(k.execute(0, &who, &command))),
        ),
        ("read", Box::new(|k| internal(k.read(0, &read)))),
        ("begin_txn", Box::new(|k| internal(k.begin_txn(0)))),
        ("rollback_txn", Box::new(|k| internal(k.rollback_txn(0)))),
        ("commit_txn", Box::new(|k| internal(k.commit_txn(0)))),
        (
            "schema_plan_as",
            Box::new(|k| internal(k.schema_plan_as(&who, &ops))),
        ),
        (
            "rebuild_indices",
            Box::new(|k| internal(k.rebuild_indices())),
        ),
        ("checkpoint", Box::new(|k| foreign(k.checkpoint()))),
        ("export", Box::new(|k| foreign(k.export(&export_to)))),
    ];
    let before = kernel.last_lsn();
    for (name, probe) in probes {
        assert!(
            in_a_child(name, || probe(&mut kernel)),
            "{name}: a forked child was not refused — it is not the process that opened the database"
        );
    }
    // `close` takes the kernel by value: in the child, a bitwise copy of
    // the parent's — the parent's own is never moved.
    let copy: *mut Kernel = &mut kernel;
    assert!(
        // SAFETY: `run` is called in the forked child alone, on its copy of
        // the address space; the parent's kernel is not read here.
        in_a_child("close", || foreign(unsafe { copy.read() }.close())),
        "close: a forked child was not refused"
    );

    // The parent's journal is as it was, and goes on from there.
    assert_eq!(kernel.last_lsn(), before, "the children wrote nothing");
    assert!(!export_to.exists(), "the children exported nothing");
    kernel
        .execute(0, &who, &node())
        .expect("the parent still writes");
    let delta = kernel.last_lsn() - before;
    let reference = test_dir("forked-child-reference");
    let mut alone = Kernel::create(&reference, 1, options()).expect("create database");
    alone
        .execute(0, &who, &Command::SchemaTxn { ops: schema_ops() })
        .expect("install schema");
    let at = alone.last_lsn();
    alone.execute(0, &who, &node()).expect("one write");
    assert_eq!(
        delta,
        alone.last_lsn() - at,
        "the parent's journal moved by exactly one command"
    );
    alone.close().expect("close");
    kernel.close().expect("close");

    // What is on disk opens again and holds the parent's write.
    let (again, _) = Kernel::open(&dir, options()).expect("the journal is whole");
    assert!(again.last_lsn() >= before + delta);
    again.close().expect("close");
}
