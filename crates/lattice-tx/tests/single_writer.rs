//! T-322 acceptance, kernel half — ONE writer per database (ARCHITECTURE §4,
//! BACKLOG ED-37). The kernel holds an exclusive advisory lock on
//! `<db_dir>/LOCK` from create / open to close:
//!
//! - a second open of the same directory is refused `DatabaseLocked`, touches
//!   nothing (no torn-tail cut, no file changed), and the first writer keeps
//!   writing;
//! - the lock dies with its file descriptor — `drop` without `close`, and a
//!   writer killed by a signal — and the next open sees everything the first
//!   one committed;
//! - two kernels in ONE process conflict exactly like two processes (flock is
//!   per open file description).

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_tx::{Command, Kernel, Read, ReadReply, Reply, TxError};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};

fn fresh(dir: &Path) -> Kernel {
    let mut kernel = Kernel::create(dir, 1, options()).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema_ops() })
        .expect("install schema");
    kernel
}

fn project(kernel: &mut Kernel, title: &str) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key("project"),
                parent: None,
                attrs: vec![(key("title"), Value::str(title).expect("title"))],
            },
        )
        .expect("create project")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    }
}

fn titles(kernel: &mut Kernel) -> Vec<String> {
    match kernel
        .read(
            0,
            &Read::Snapshot {
                graph: None,
                subtree: None,
                at_epoch: None,
            },
        )
        .expect("snapshot")
    {
        ReadReply::Snapshot(view) => view
            .scalars
            .iter()
            .filter(|cell| cell.attr.0 == attr_id(kernel, "title"))
            .map(|cell| match &cell.value {
                Value::Str(s) => s.to_string(),
                other => panic!("title is a string, got {other:?}"),
            })
            .collect(),
        other => panic!("expected a snapshot, got {other:?}"),
    }
}

/// The catalog id of one attribute key (lineage: SPEC-03 §9.11).
fn attr_id(kernel: &mut Kernel, attr: &str) -> u16 {
    kernel
        .state()
        .schema
        .attr_id_lineage()
        .get(&key(attr))
        .unwrap_or_else(|| panic!("attribute `{attr}` is in the fixture"))
        .0
}

/// Every file under `dir` with its length — what a refused open must not change.
fn inventory(dir: &Path) -> Vec<(PathBuf, u64)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64)>) {
        for entry in std::fs::read_dir(dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.push((path.clone(), std::fs::metadata(&path).expect("meta").len()));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out.sort();
    out
}

/// T-322: the second writer is refused by name, changes nothing on disk, and
/// the first one goes on writing through its own journal — then, once it
/// closes, the next open sees every write.
#[test]
fn a_second_writer_is_refused_and_the_first_keeps_writing() {
    let dir = test_dir("single-writer-refused");
    let mut first = fresh(&dir);
    project(&mut first, "before");
    let before = inventory(&dir);

    let refused = Kernel::open(&dir, options());
    assert_eq!(
        refused.err(),
        Some(TxError::DatabaseLocked { dir: dir.clone() }),
        "a second writer is refused, naming the directory"
    );
    assert_eq!(
        inventory(&dir),
        before,
        "the refused open touched nothing — no torn-tail cut, no file rewritten"
    );

    project(&mut first, "after the refusal");
    let lsn = first.last_lsn();
    assert!(lsn > 0);
    assert_eq!(
        Kernel::open(&dir, options()).err(),
        Some(TxError::DatabaseLocked { dir: dir.clone() }),
        "still locked while the first writer lives"
    );
    first.close().expect("close");

    let (mut second, report) = Kernel::open(&dir, options()).expect("open after close");
    assert_eq!(
        report.last_lsn, lsn,
        "the next writer continues from the first one's LSN"
    );
    let mut seen = titles(&mut second);
    seen.sort();
    assert_eq!(
        seen,
        ["after the refusal", "before"],
        "every write of the first writer survived"
    );
}

/// T-322: the lock is a file descriptor, not a flag — a kernel dropped without
/// `close` (the in-process analogue of a crash) takes it away.
#[test]
fn dropping_the_kernel_without_close_releases_the_lock() {
    let dir = test_dir("single-writer-dropped");
    let mut first = fresh(&dir);
    project(&mut first, "written, never closed");
    drop(first);

    let mut second = Kernel::open(&dir, options()).expect("open after drop").0;
    assert_eq!(titles(&mut second), ["written, never closed"]);
}

/// T-322: a writer killed by a signal (SIGABRT — no destructors run) leaves no
/// lock behind, and its committed write is still there: the lock died with the
/// process, the journal did not.
///
/// The child is this test binary itself, re-executed with
/// `LATTICEDB_CRASHING_WRITER=<dir>`: it creates a database, writes one node
/// and aborts.
#[test]
fn a_crashed_writer_releases_the_lock() {
    const CHILD: &str = "LATTICEDB_CRASHING_WRITER";
    if let Ok(dir) = std::env::var(CHILD) {
        let mut kernel = fresh(Path::new(&dir));
        project(&mut kernel, "from the crashed writer");
        std::process::abort();
    }

    let dir = test_dir("single-writer-crashed");
    let dir = dir.to_str().expect("utf8 temp path").to_string();
    let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "a_crashed_writer_releases_the_lock",
            "--nocapture",
        ])
        .env(CHILD, &dir)
        .output()
        .expect("the crashing writer spawns");
    assert!(
        out.status.signal().is_some(),
        "the child died by a signal (abort), not by returning: {} / {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let mut reopened = Kernel::open(Path::new(&dir), options())
        .expect("the crashed writer's lock died with it")
        .0;
    assert_eq!(
        titles(&mut reopened),
        ["from the crashed writer"],
        "the write the crashed writer committed is replayed"
    );
}

/// T-322: `create` on a directory that already holds a database is refused —
/// by the non-empty rule, before any lock is taken — and never replaces a
/// live one: the open writer goes on writing into its own journal.
#[test]
fn create_on_a_live_database_is_refused() {
    let dir = test_dir("single-writer-create");
    let mut live = fresh(&dir);
    project(&mut live, "live");
    let err = Kernel::create(&dir, 2, options())
        .err()
        .unwrap_or_else(|| panic!("create over an open database must be refused"));
    assert!(
        matches!(
            err,
            TxError::Storage { .. } | TxError::DatabaseLocked { .. }
        ),
        "refused, got {err:?}"
    );
    project(&mut live, "still live");
    assert_eq!(titles(&mut live), ["live", "still live"]);
}
