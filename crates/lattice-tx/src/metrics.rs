//! The kernel's metrics (SPEC-02 §11 — "Metrics: op counters, LSN rate,
//! worklist depth, lock contention, part counts, memory arenas"), counted
//! where the kernel thread commits and refuses, and read by the admin plane
//! from another thread while the kernel runs.
//!
//! Every attempted operation ends in exactly one of three counts —
//! committed, refused, rolled back — so the three add up to what was
//! attempted, and a known workload gives exact numbers (WPT-11.1). A command
//! that joins an explicit txn is counted when the txn ends: committed with
//! it, or rolled back with it. Counters are atomics; gauges that need the
//! kernel's own state (parts, staging, cursors) are read by the kernel
//! thread into a [`MetricsSnapshot`], which also writes the Prometheus
//! exposition.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::command::Command;
use crate::lock::LockStats;

/// The kinds an operation has: the commands, and the three txn frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum OpKind {
    CreateNode,
    DeleteNode,
    Link,
    Unlink,
    AttrSet,
    CellsAppend,
    RowAppend,
    Action,
    SchemaTxn,
    Grant,
    Revoke,
    AdvanceTime,
    TxnBegin,
    TxnCommit,
    TxnRollback,
}

impl OpKind {
    /// Every kind, in order.
    pub const ALL: [OpKind; 15] = [
        OpKind::CreateNode,
        OpKind::DeleteNode,
        OpKind::Link,
        OpKind::Unlink,
        OpKind::AttrSet,
        OpKind::CellsAppend,
        OpKind::RowAppend,
        OpKind::Action,
        OpKind::SchemaTxn,
        OpKind::Grant,
        OpKind::Revoke,
        OpKind::AdvanceTime,
        OpKind::TxnBegin,
        OpKind::TxnCommit,
        OpKind::TxnRollback,
    ];

    /// The kind of a command.
    pub fn of(command: &Command) -> Self {
        match command {
            Command::CreateNode { .. } => OpKind::CreateNode,
            Command::DeleteNode { .. } => OpKind::DeleteNode,
            Command::Link { .. } => OpKind::Link,
            Command::Unlink { .. } => OpKind::Unlink,
            Command::AttrSet { .. } => OpKind::AttrSet,
            Command::CellsAppend { .. } => OpKind::CellsAppend,
            Command::RowAppend { .. } => OpKind::RowAppend,
            Command::Action { .. } => OpKind::Action,
            Command::SchemaTxn { .. } => OpKind::SchemaTxn,
            Command::Grant { .. } => OpKind::Grant,
            Command::Revoke { .. } => OpKind::Revoke,
            Command::AdvanceTime { .. } => OpKind::AdvanceTime,
        }
    }

    /// The name the counters carry.
    pub fn name(self) -> &'static str {
        match self {
            OpKind::CreateNode => "create_node",
            OpKind::DeleteNode => "delete_node",
            OpKind::Link => "link",
            OpKind::Unlink => "unlink",
            OpKind::AttrSet => "attr_set",
            OpKind::CellsAppend => "cells_append",
            OpKind::RowAppend => "row_append",
            OpKind::Action => "action",
            OpKind::SchemaTxn => "schema_txn",
            OpKind::Grant => "grant",
            OpKind::Revoke => "revoke",
            OpKind::AdvanceTime => "advance_time",
            OpKind::TxnBegin => "txn_begin",
            OpKind::TxnCommit => "txn_commit",
            OpKind::TxnRollback => "txn_rollback",
        }
    }
}

/// What became of the operations of one kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpCounters {
    pub committed: u64,
    pub refused: u64,
    pub rolled_back: u64,
}

impl OpCounters {
    /// How many were attempted: the three outcomes together.
    pub fn attempted(&self) -> u64 {
        self.committed + self.refused + self.rolled_back
    }

    /// One outcome's count.
    pub fn of(&self, outcome: Outcome) -> u64 {
        match outcome {
            Outcome::Committed => self.committed,
            Outcome::Refused => self.refused,
            Outcome::RolledBack => self.rolled_back,
        }
    }
}

/// How one operation ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Committed,
    Refused,
    RolledBack,
}

/// The read kinds, as the counters name them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadKind {
    Snapshot,
    NodeRead,
    CursorOpen,
    CursorFetch,
    CursorClose,
    Blockers,
    History,
    SchemaRead,
}

impl ReadKind {
    pub fn name(self) -> &'static str {
        match self {
            ReadKind::Snapshot => "snapshot",
            ReadKind::NodeRead => "node_read",
            ReadKind::CursorOpen => "cursor_open",
            ReadKind::CursorFetch => "cursor_fetch",
            ReadKind::CursorClose => "cursor_close",
            ReadKind::Blockers => "blockers",
            ReadKind::History => "history",
            ReadKind::SchemaRead => "schema_read",
        }
    }
}

#[derive(Debug, Default)]
struct Counters {
    committed: AtomicU64,
    refused: AtomicU64,
    rolled_back: AtomicU64,
}

impl Counters {
    fn count(&self, outcome: Outcome) {
        match outcome {
            Outcome::Committed => self.committed.fetch_add(1, Ordering::Relaxed),
            Outcome::Refused => self.refused.fetch_add(1, Ordering::Relaxed),
            Outcome::RolledBack => self.rolled_back.fetch_add(1, Ordering::Relaxed),
        };
    }

    fn read(&self) -> OpCounters {
        OpCounters {
            committed: self.committed.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
            rolled_back: self.rolled_back.load(Ordering::Relaxed),
        }
    }
}

/// The counters, shared between the kernel thread that counts and a reader
/// on another thread. Orderings are relaxed: each counter is read on its
/// own, and a snapshot is a moment, not a consistent freeze — the kernel
/// thread's own snapshot (which the admin plane asks for) is consistent,
/// since nothing moves under it.
#[derive(Debug, Default)]
pub struct Metrics {
    ops: [Counters; OpKind::ALL.len()],
    reads: [Counters; 8],
    /// Units committed to the journal since open.
    units_committed: AtomicU64,
    /// Records in those units, the BEGIN and COMMIT frames aside.
    records_committed: AtomicU64,
    /// Journal bytes appended since open.
    journal_bytes: AtomicU64,
    /// The first committed unit's LSN and the clock's reading when it
    /// landed, then the last one's.
    first_lsn: AtomicU64,
    first_us: AtomicU64,
    last_lsn: AtomicU64,
    last_us: AtomicU64,
    /// The propagation's worklist: its depth when a unit's quiesce began —
    /// the deepest, and the last — and the steps taken in all.
    worklist_depth_max: AtomicU64,
    worklist_depth_last: AtomicU64,
    propagation_steps: AtomicU64,
    /// Units the journal took and the state could not apply: the kernel is
    /// poisoned.
    poisoned: AtomicU64,
}

impl Metrics {
    /// Count one operation's end.
    pub fn count(&self, kind: OpKind, outcome: Outcome) {
        self.ops[kind as usize].count(outcome);
    }

    /// Count one read's end: served is committed, an error is refused.
    pub fn count_read(&self, kind: ReadKind, outcome: Outcome) {
        self.reads[kind as usize].count(outcome);
    }

    /// A unit landed in the journal: what it held, and when.
    pub fn unit_committed(
        &self,
        first_lsn: u64,
        last_lsn: u64,
        records: usize,
        bytes: u64,
        now_us: u64,
    ) {
        self.units_committed.fetch_add(1, Ordering::Relaxed);
        self.records_committed
            .fetch_add(records as u64, Ordering::Relaxed);
        self.journal_bytes.fetch_add(bytes, Ordering::Relaxed);
        if self
            .first_lsn
            .compare_exchange(0, first_lsn, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            self.first_us.store(now_us, Ordering::Relaxed);
        }
        self.last_lsn.store(last_lsn, Ordering::Relaxed);
        self.last_us.store(now_us, Ordering::Relaxed);
    }

    /// A unit's propagation began with `depth` items on the worklist and
    /// took `steps` steps.
    pub fn quiesced(&self, depth: usize, steps: usize) {
        self.worklist_depth_last
            .store(depth as u64, Ordering::Relaxed);
        self.worklist_depth_max
            .fetch_max(depth as u64, Ordering::Relaxed);
        self.propagation_steps
            .fetch_add(steps as u64, Ordering::Relaxed);
    }

    /// The journal took a unit the state could not apply.
    pub fn unit_failed(&self) {
        self.poisoned.fetch_add(1, Ordering::Relaxed);
    }

    /// The counters, as they stand; the gauges are the kernel thread's to
    /// fill ([`Kernel::metrics`]).
    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            ops: OpKind::ALL
                .into_iter()
                .map(|kind| (kind, self.ops[kind as usize].read()))
                .collect(),
            reads: Metrics::load(&self.reads),
            units_committed: self.units_committed.load(Ordering::Relaxed),
            records_committed: self.records_committed.load(Ordering::Relaxed),
            journal_bytes: self.journal_bytes.load(Ordering::Relaxed),
            first_lsn: self.first_lsn.load(Ordering::Relaxed),
            last_lsn: self.last_lsn.load(Ordering::Relaxed),
            first_us: self.first_us.load(Ordering::Relaxed),
            last_us: self.last_us.load(Ordering::Relaxed),
            worklist_depth_max: self.worklist_depth_max.load(Ordering::Relaxed),
            worklist_depth_last: self.worklist_depth_last.load(Ordering::Relaxed),
            propagation_steps: self.propagation_steps.load(Ordering::Relaxed),
            poisoned: self.poisoned.load(Ordering::Relaxed),
            lock: LockStats::default(),
            parts: 0,
            staging_cells: 0,
            cursors_open: 0,
            watch_buffer_events: 0,
            watch_events_dropped: 0,
            journal_bytes_since_checkpoint: 0,
            checkpoints_auto: 0,
            checkpoint_failures: 0,
            reader_seeks: 0,
            reader_resumes: 0,
        }
    }

    fn load(values: &[Counters; 8]) -> Vec<(ReadKind, OpCounters)> {
        [
            ReadKind::Snapshot,
            ReadKind::NodeRead,
            ReadKind::CursorOpen,
            ReadKind::CursorFetch,
            ReadKind::CursorClose,
            ReadKind::Blockers,
            ReadKind::History,
            ReadKind::SchemaRead,
        ]
        .into_iter()
        .zip(values)
        .map(|(kind, counters)| (kind, counters.read()))
        .collect()
    }
}

/// Everything the admin plane exposes, at one moment: the counters, and the
/// gauges the kernel thread read off its own state.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricsSnapshot {
    /// Per operation kind, in [`OpKind::ALL`]'s order.
    pub ops: Vec<(OpKind, OpCounters)>,
    /// Per read kind: served and refused.
    pub reads: Vec<(ReadKind, OpCounters)>,
    pub units_committed: u64,
    pub records_committed: u64,
    pub journal_bytes: u64,
    pub first_lsn: u64,
    pub last_lsn: u64,
    /// The kernel clock's reading (µs) when the first and the last unit
    /// landed.
    pub first_us: u64,
    pub last_us: u64,
    pub worklist_depth_max: u64,
    pub worklist_depth_last: u64,
    pub propagation_steps: u64,
    pub poisoned: u64,
    pub lock: LockStats,
    /// Parts on disk.
    pub parts: usize,
    /// Cells staged since the last checkpoint.
    pub staging_cells: usize,
    pub cursors_open: usize,
    pub watch_buffer_events: usize,
    pub watch_events_dropped: u64,
    pub journal_bytes_since_checkpoint: u64,
    pub checkpoints_auto: u64,
    pub checkpoint_failures: u64,
    pub reader_seeks: u64,
    pub reader_resumes: u64,
}

impl MetricsSnapshot {
    /// With the writer pool's lock stats: the kernel cannot see the pool's
    /// lock table, whoever holds both adds them.
    pub fn with_locks(mut self, stats: LockStats) -> Self {
        self.lock = stats;
        self
    }

    /// Committed LSNs a second, from the first unit's landing to the last's:
    /// the span of LSNs over the span of the clock. `None` until two units
    /// have landed and the clock has moved between them.
    pub fn lsn_rate_per_second(&self) -> Option<f64> {
        let lsns = self.last_lsn.checked_sub(self.first_lsn)?;
        let micros = self
            .last_us
            .checked_sub(self.first_us)
            .filter(|us| *us > 0)?;
        Some(lsns as f64 / (micros as f64 / 1_000_000.0))
    }

    /// The Prometheus exposition (text format 0.0.4): every counter, gauge
    /// and the LSN rate, with the units in their help lines. A reader
    /// scrapes it as it is.
    pub fn exposition(&self) -> String {
        fn family(out: &mut String, name: &str, kind: &str, help: &str) {
            let _ = writeln!(out, "# HELP {name} {help}");
            let _ = writeln!(out, "# TYPE {name} {kind}");
        }
        fn sample(out: &mut String, name: &str, labels: &[(&str, &str)], value: f64) {
            if labels.is_empty() {
                let _ = writeln!(out, "{name} {value}");
            } else {
                let labels: Vec<String> =
                    labels.iter().map(|(k, v)| format!("{k}=\"{v}\"")).collect();
                let _ = writeln!(out, "{name}{{{}}} {value}", labels.join(","));
            }
        }
        fn one(out: &mut String, name: &str, kind: &str, help: &str, value: f64) {
            family(out, name, kind, help);
            sample(out, name, &[], value);
        }
        let mut out = String::new();
        for (name, help, outcome) in [
            (
                "latticedb_ops_committed",
                "Operations committed to the journal, by kind.",
                Outcome::Committed,
            ),
            (
                "latticedb_ops_refused",
                "Operations refused, by kind.",
                Outcome::Refused,
            ),
            (
                "latticedb_ops_rolled_back",
                "Operations rolled back with their explicit txn, by kind.",
                Outcome::RolledBack,
            ),
        ] {
            family(&mut out, name, "counter", help);
            for (kind, counters) in &self.ops {
                sample(
                    &mut out,
                    name,
                    &[("op", kind.name())],
                    counters.of(outcome) as f64,
                );
            }
        }
        for (name, help, outcome) in [
            (
                "latticedb_reads_served",
                "Reads answered, by kind.",
                Outcome::Committed,
            ),
            (
                "latticedb_reads_refused",
                "Reads refused, by kind.",
                Outcome::Refused,
            ),
        ] {
            family(&mut out, name, "counter", help);
            for (kind, counters) in &self.reads {
                sample(
                    &mut out,
                    name,
                    &[("read", kind.name())],
                    counters.of(outcome) as f64,
                );
            }
        }
        one(
            &mut out,
            "latticedb_units_committed_total",
            "counter",
            "Journal units committed since open.",
            self.units_committed as f64,
        );
        one(
            &mut out,
            "latticedb_records_committed_total",
            "counter",
            "Records in the committed units since open.",
            self.records_committed as f64,
        );
        one(
            &mut out,
            "latticedb_journal_bytes_appended_total",
            "counter",
            "Journal bytes appended since open.",
            self.journal_bytes as f64,
        );
        one(
            &mut out,
            "latticedb_lsn_last",
            "gauge",
            "The last committed unit's LSN.",
            self.last_lsn as f64,
        );
        if let Some(rate) = self.lsn_rate_per_second() {
            one(
                &mut out,
                "latticedb_lsn_rate_per_second",
                "gauge",
                "Committed LSNs a second, from the first unit's landing to the last's.",
                rate,
            );
        }
        one(
            &mut out,
            "latticedb_worklist_depth_max",
            "gauge",
            "The deepest the propagation worklist was when a unit's quiesce began.",
            self.worklist_depth_max as f64,
        );
        one(
            &mut out,
            "latticedb_worklist_depth_last",
            "gauge",
            "The worklist's depth when the last unit's quiesce began.",
            self.worklist_depth_last as f64,
        );
        one(
            &mut out,
            "latticedb_propagation_steps_total",
            "counter",
            "Propagation steps taken in all quiesces.",
            self.propagation_steps as f64,
        );
        one(
            &mut out,
            "latticedb_lock_acquisitions_total",
            "counter",
            "Subtree lock keys acquired.",
            self.lock.acquisitions as f64,
        );
        one(
            &mut out,
            "latticedb_lock_contentions_total",
            "counter",
            "Acquires that found a key held and waited.",
            self.lock.contentions as f64,
        );
        one(
            &mut out,
            "latticedb_lock_max_held_keys",
            "gauge",
            "The most lock keys held at once.",
            self.lock.max_held_keys as f64,
        );
        one(
            &mut out,
            "latticedb_parts",
            "gauge",
            "Parts on disk.",
            self.parts as f64,
        );
        one(
            &mut out,
            "latticedb_staging_cells",
            "gauge",
            "Cells staged since the last checkpoint.",
            self.staging_cells as f64,
        );
        one(
            &mut out,
            "latticedb_cursors_open",
            "gauge",
            "Cursors open.",
            self.cursors_open as f64,
        );
        one(
            &mut out,
            "latticedb_watch_buffer_events",
            "gauge",
            "Events held in the watch buffer.",
            self.watch_buffer_events as f64,
        );
        one(
            &mut out,
            "latticedb_watch_events_dropped_total",
            "counter",
            "Events dropped from the watch buffer since open.",
            self.watch_events_dropped as f64,
        );
        one(
            &mut out,
            "latticedb_journal_bytes_since_checkpoint",
            "gauge",
            "Journal bytes appended since the last checkpoint.",
            self.journal_bytes_since_checkpoint as f64,
        );
        family(
            &mut out,
            "latticedb_checkpoints_total",
            "counter",
            "Checkpoints since open, by how they ended.",
        );
        sample(
            &mut out,
            "latticedb_checkpoints_total",
            &[("result", "auto")],
            self.checkpoints_auto as f64,
        );
        sample(
            &mut out,
            "latticedb_checkpoints_total",
            &[("result", "failed")],
            self.checkpoint_failures as f64,
        );
        one(
            &mut out,
            "latticedb_reader_seeks_total",
            "counter",
            "Seeks readers made into parts.",
            self.reader_seeks as f64,
        );
        one(
            &mut out,
            "latticedb_reader_resumes_total",
            "counter",
            "Reads resumed from an interrupted fetch.",
            self.reader_resumes as f64,
        );
        one(
            &mut out,
            "latticedb_poisoned",
            "gauge",
            "Units the journal took and the state could not apply.",
            self.poisoned as f64,
        );
        out
    }
}
