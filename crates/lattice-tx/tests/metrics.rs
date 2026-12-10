//! T-401, the kernel's half of SPEC-02 §11: the metrics. WPT-11.1 — a known
//! workload gives exact counters, and the LSN rate is what the journal and
//! the clock say — and what the three outcomes mean: every attempted op is
//! committed, refused or rolled back, exactly one of them, counted once.

mod common;

use common::{key, options_with, schema_ops, subject, test_clock, test_dir};
use lattice_storage::journal;
use lattice_tx::read::Read;
use lattice_tx::{Command, Kernel, OpKind, ReadKind, SubtreeLockTable};
use std::sync::Arc;
use std::sync::atomic::Ordering;

type TestClock = Arc<std::sync::atomic::AtomicU64>;

fn counters_of(snapshot: &lattice_tx::MetricsSnapshot, kind: OpKind) -> lattice_tx::OpCounters {
    snapshot
        .ops
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, counters)| *counters)
        .expect("every kind is in the snapshot")
}

fn create(parent: Option<lattice_core::ids::NodeId>) -> Command {
    create_of("project", parent)
}

fn create_of(node_type: &str, parent: Option<lattice_core::ids::NodeId>) -> Command {
    Command::CreateNode {
        graph: key("pm"),
        node_type: key(node_type),
        parent,
        attrs: Vec::new(),
    }
}

/// A kernel over a clock the test moves, the fixture schema installed; and
/// its directory, for the journal's inspection.
fn kernel_with_clock(name: &str, clock: TestClock) -> (latticedb_tests::scratch::Scratch, Kernel) {
    let dir = test_dir(name);
    let mut kernel =
        Kernel::create(&dir, 1, options_with(Arc::clone(&clock))).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema_ops() })
        .expect("fixture schema");
    (dir, kernel)
}

/// The journal's own span — the first frame's LSN, the last frame's, and
/// how many frames lie between them, BEGIN and COMMIT frames included: what
/// journal inspection sees, independent of the kernel's counters.
fn journal_lsns(dir: &std::path::Path) -> (u64, u64, usize) {
    let mut first = u64::MAX;
    let mut last = 0;
    let mut frames = 0;
    journal::recover(&dir.join("journal"), |txn| {
        first = first.min(txn.first_lsn);
        last = last.max(txn.last_lsn);
        frames += (txn.last_lsn - txn.first_lsn + 1) as usize;
    })
    .expect("the journal recovers");
    (first, last, frames)
}

/// WPT-11.1: a hundred writes, each landing as the clock moves seven
/// milliseconds — the op counters are exact, the unit and LSN counts are
/// what the journal holds, and the LSN rate is the journal's own span over
/// the clock's own, to the last bit. The span is 0.7 s on purpose: a rate
/// that ignored the clock would read as a different number.
#[test]
fn wpt_11_1_the_counters_are_exact_and_the_lsn_rate_matches_the_journal() {
    let clock = test_clock();
    let (dir, mut kernel) = kernel_with_clock("metrics-truth", Arc::clone(&clock));
    // The schema is one unit, one op; the workload is measured from here.
    let baseline = kernel.metrics();
    assert_eq!(counters_of(&baseline, OpKind::SchemaTxn).committed, 1);
    assert_eq!(baseline.units_committed, 1, "the schema txn's unit");

    for _ in 0..100 {
        // Seven milliseconds a write: not a round number of seconds, so a
        // rate that ignored the clock could not equal the true one.
        clock.fetch_add(7_000, Ordering::SeqCst);
        kernel
            .execute(0, &subject(), &create(None))
            .expect("a write");
    }
    let snapshot = kernel.metrics();
    let writes = counters_of(&snapshot, OpKind::CreateNode);
    assert_eq!(writes.committed, 100, "a hundred committed");
    assert_eq!(writes.refused, 0);
    assert_eq!(writes.rolled_back, 0);
    assert_eq!(writes.attempted(), 100, "each attempted op counted once");
    assert_eq!(
        snapshot.units_committed - baseline.units_committed,
        100,
        "a unit a write"
    );
    assert_eq!(
        snapshot.records_committed - baseline.records_committed,
        100,
        "a record a write"
    );
    // Nothing else moved: the schema op is still the one.
    assert_eq!(counters_of(&snapshot, OpKind::SchemaTxn).committed, 1);
    for (kind, counters) in &snapshot.ops {
        if !matches!(kind, OpKind::CreateNode | OpKind::SchemaTxn) {
            assert_eq!(counters.attempted(), 0, "{kind:?} was never attempted");
        }
    }
    // The LSN rate: the journal's span over the clock's. The first unit is
    // the schema's (at the clock's start); the hundred writes each moved the
    // clock seven milliseconds before landing.
    let (first, last, frames) = journal_lsns(&dir);
    assert_eq!(snapshot.first_lsn, first, "the first unit's first frame");
    assert_eq!(snapshot.last_lsn, last, "the last unit's last frame");
    assert_eq!(
        (snapshot.last_lsn - snapshot.first_lsn + 1) as usize,
        frames,
        "the span is the journal's frames"
    );
    let micros = snapshot.last_us - snapshot.first_us;
    assert_eq!(
        micros,
        100 * 7_000,
        "a hundred writes, seven milliseconds each"
    );
    let journal_rate = (last - first) as f64 / (micros as f64 / 1_000_000.0);
    assert_eq!(snapshot.lsn_rate_per_second(), Some(journal_rate));
    assert!(journal_rate > 0.0);
    // The work each write's unit made.
    assert!(snapshot.worklist_depth_last >= 1, "{snapshot:?}");
    assert!(snapshot.worklist_depth_max >= snapshot.worklist_depth_last);
    assert!(snapshot.propagation_steps > 0);
    assert_eq!(snapshot.poisoned, 0);
    assert_eq!(snapshot.staging_cells, 0, "creates stage no cells");
    kernel.close().expect("close");
}

/// Three outcomes, each counted once: a refused command at once; a command
/// that joined an explicit txn when the txn commits, rolls back, or is
/// discarded because the state moved under it.
#[test]
fn every_attempted_op_is_committed_refused_or_rolled_back_exactly_once() {
    let (_dir, mut kernel) = kernel_with_clock("metrics-outcomes", test_clock());
    // Refused: a node type the schema does not have.
    let refused = kernel.execute(0, &subject(), &create_of("no_such_type", None));
    assert!(refused.is_err());
    let snapshot = kernel.metrics();
    assert_eq!(counters_of(&snapshot, OpKind::CreateNode).refused, 1);
    assert_eq!(counters_of(&snapshot, OpKind::CreateNode).committed, 0);

    // Committed with the txn.
    kernel.begin_txn(0).expect("begin");
    kernel.execute(0, &subject(), &create(None)).expect("joins");
    kernel.execute(0, &subject(), &create(None)).expect("joins");
    let mid = kernel.metrics();
    assert_eq!(
        counters_of(&mid, OpKind::CreateNode).committed,
        0,
        "not yet"
    );
    assert_eq!(
        counters_of(&mid, OpKind::CreateNode).attempted(),
        1,
        "joined ops are counted when the txn ends, not before"
    );
    kernel.commit_txn(0).expect("commit");
    let committed = kernel.metrics();
    let writes = counters_of(&committed, OpKind::CreateNode);
    assert_eq!(writes.committed, 2);
    assert_eq!(writes.attempted(), 3, "two joined, one refused");
    assert_eq!(counters_of(&committed, OpKind::TxnBegin).committed, 1);
    assert_eq!(counters_of(&committed, OpKind::TxnCommit).committed, 1);

    // Rolled back.
    kernel.begin_txn(0).expect("begin");
    for _ in 0..3 {
        kernel.execute(0, &subject(), &create(None)).expect("joins");
    }
    kernel.rollback_txn(0).expect("rollback");
    let rolled = kernel.metrics();
    assert_eq!(counters_of(&rolled, OpKind::CreateNode).rolled_back, 3);
    assert_eq!(
        counters_of(&rolled, OpKind::CreateNode).attempted(),
        6,
        "two committed, three rolled back, one refused"
    );
    assert_eq!(counters_of(&rolled, OpKind::TxnRollback).committed, 1);
    assert_eq!(counters_of(&rolled, OpKind::TxnRollback).refused, 0);

    // No txn to roll back or commit: the frame itself is refused.
    assert!(kernel.rollback_txn(0).is_err());
    assert!(kernel.commit_txn(0).is_err());
    let none = kernel.metrics();
    assert_eq!(counters_of(&none, OpKind::TxnRollback).refused, 1);
    assert_eq!(counters_of(&none, OpKind::TxnCommit).refused, 1);
    assert!(kernel.begin_txn(7).is_ok());
    assert!(kernel.begin_txn(0).is_err(), "another session holds it");
    assert_eq!(counters_of(&none, OpKind::TxnBegin).refused + 1, {
        kernel.metrics().ops[OpKind::TxnBegin as usize].1.refused
    });
    kernel.close().expect("close");
}

/// A txn the state moved under is discarded: what joined it is rolled back.
#[test]
fn a_txn_discarded_for_a_moving_state_counts_its_ops_as_rolled_back() {
    let (_dir, mut kernel) = kernel_with_clock("metrics-conflict", test_clock());
    kernel.begin_txn(1).expect("begin");
    kernel.execute(1, &subject(), &create(None)).expect("joins");
    kernel
        .execute(0, &subject(), &create(None))
        .expect("another writer");
    let refused = kernel.commit_txn(1).expect_err("the state moved");
    assert_eq!(refused.code, lattice_tx::codes::ORDER_CONFLICT);
    let snapshot = kernel.metrics();
    let writes = counters_of(&snapshot, OpKind::CreateNode);
    assert_eq!(writes.rolled_back, 1);
    assert_eq!(writes.committed, 1, "the other writer's");
    assert_eq!(counters_of(&snapshot, OpKind::TxnCommit).refused, 1);
    assert_eq!(
        snapshot.units_committed, 2,
        "the schema and the other writer"
    );
    kernel.close().expect("close");
}

/// The read counters: served and refused, by kind; and the Prometheus
/// exposition says exactly what the snapshot says, line for line.
#[test]
fn reads_are_counted_and_the_exposition_is_the_snapshot() {
    let clock = test_clock();
    let (_dir, mut kernel) = kernel_with_clock("metrics-exposition", Arc::clone(&clock));
    // The clock moves between the units: a rate exists to expose.
    clock.fetch_add(10_000, Ordering::SeqCst);
    kernel
        .execute(0, &subject(), &create(None))
        .expect("a node");
    kernel
        .read(
            0,
            &Read::Snapshot {
                graph: None,
                subtree: None,
                at_epoch: None,
            },
        )
        .expect("a snapshot");
    let snapshot = kernel.metrics();
    let reads = |snapshot: &lattice_tx::MetricsSnapshot, kind: ReadKind| {
        snapshot
            .reads
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, counters)| *counters)
            .expect("every read kind is in the snapshot")
    };
    assert_eq!(reads(&snapshot, ReadKind::Snapshot).committed, 1);
    // A refused read: a cursor that does not exist.
    let before = kernel.metrics();
    assert!(kernel.read(0, &Read::CursorClose { cursor: 99 }).is_err());
    let after = kernel.metrics();
    assert_eq!(
        reads(&after, ReadKind::CursorClose).refused,
        reads(&before, ReadKind::CursorClose).refused + 1
    );
    // The exposition is the snapshot: every sample is a metric the snapshot
    // holds, at the snapshot's value; the format is Prometheus's.
    let text = after.exposition();
    assert!(text.contains("# TYPE latticedb_ops_committed counter\n"));
    assert!(
        text.contains("latticedb_ops_committed{op=\"create_node\"} 1\n"),
        "{text}"
    );
    assert!(
        text.contains("latticedb_units_committed_total 2\n"),
        "{text}"
    );
    assert!(text.contains("# TYPE latticedb_lsn_rate_per_second gauge\n"));
    let mut in_help = false;
    for line in text.lines() {
        if line.starts_with("# HELP ") {
            in_help = true;
            continue;
        }
        if line.starts_with("# TYPE ") {
            assert!(in_help, "a TYPE follows its HELP: {line}");
            in_help = false;
            continue;
        }
        let (name, value) = line.rsplit_once(' ').expect("name value");
        let value: f64 = value.parse().expect("a number");
        assert!(value.is_finite() && value >= 0.0, "{line}");
        assert!(name.starts_with("latticedb_"), "{line}");
    }
    kernel.close().expect("close");
}

/// §11's lock contention: an acquire that finds a key held waits, and is
/// counted — and whoever holds both the kernel and the pool's table puts the
/// two together.
#[test]
fn a_contended_acquire_is_counted_and_the_snapshot_takes_the_locks() {
    let table = Arc::new(SubtreeLockTable::new());
    let held = table
        .acquire(vec![
            lattice_core::ids::NodeId(1),
            lattice_core::ids::NodeId(2),
        ])
        .expect("acquire");
    let other = Arc::clone(&table);
    let waiting = std::thread::spawn(move || {
        let _held = other
            .acquire(vec![lattice_core::ids::NodeId(2)])
            .expect("acquires after the holder lets go");
    });
    std::thread::sleep(std::time::Duration::from_millis(80));
    let stats = table.stats().expect("stats");
    assert_eq!(stats.acquisitions, 2);
    assert_eq!(stats.max_held_keys, 2);
    drop(held);
    waiting.join().expect("the waiter");
    let stats = table.stats().expect("stats");
    assert_eq!(stats.acquisitions, 3);
    assert_eq!(stats.contentions, 1, "one acquire found a key held");
    let snapshot = {
        // Bound, not a whole tuple: a tuple drops its first field first, a
        // `let` its last binding first — the kernel goes either way.
        let (_dir, kernel) = kernel_with_clock("metrics-locks", test_clock());
        kernel.metrics().with_locks(stats.clone())
    };
    assert_eq!(snapshot.lock, stats);
    assert!(
        snapshot
            .exposition()
            .contains("latticedb_lock_contentions_total 1\n")
    );
}
