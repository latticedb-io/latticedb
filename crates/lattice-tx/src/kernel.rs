//! The kernel: one database's engine state under its durable journal.
//!
//! Owns the lifecycle — create / open / recover / checkpoint / close — the
//! write path, explicit transactions and the watch emission point. All
//! methods take `&mut self`: the kernel is single-threaded by construction;
//! sessions reach it through [`crate::handle::KernelHandle`] (one sequencer
//! thread, bounded queue — ARCHITECTURE §8).
//!
//! **Write path (ARCHITECTURE §5.1):** plan → journal (`BEGIN` + records +
//! `COMMIT` in one call) → apply each record with its own LSN → quiesce →
//! publish events → sync. A failure after the journal write poisons the
//! kernel ([`TxError::Invariant`]): memory may differ from the journal, so
//! it refuses every later command until reopened.
//!
//! **Recovery (ARCHITECTURE §5.3):** MANIFEST → snapshot (structure +
//! catalog) → parts (cells) → journal replay from the checkpoint LSN through
//! the very [`EngineState::apply`] live execution uses.
//!
//! **Explicit transactions (SPEC-02 §5):** `begin_txn` clones the engine
//! state into a session-private scratch; the session's commands are planned
//! and applied on the scratch (read-your-writes, ids visible) and their
//! records buffered — nothing is journaled until `commit_txn`. A failing
//! command aborts with an error naming it: nothing applied, no LSN consumed
//! (WPT-5.2). `commit_txn` journals and applies the buffered records on the
//! live state; if any other unit reached the live state since `begin_txn`,
//! the commit is refused `ORDER_CONFLICT` instead of guessing. One explicit
//! txn per database; other sessions keep writing to the live state.
//!
//! **Indices (SPEC-01 §12):** the views of declared IndexDefs are derived
//! with the state — rebuilt in full at open, refreshed per unit, rebuilt
//! again after every schema txn ([`crate::index`]). A selector is served
//! from a view when one is declared for it; the kernel counts how often each
//! path answered ([`Kernel::index_stats`]).

use crate::command::{Command, Reply};
use crate::error::{KernelError, TxError, codes, invariant};
use crate::index::IndexStats;
use crate::metrics::{Metrics, MetricsSnapshot, OpKind, Outcome, ReadKind};
use crate::read::{
    AggFn, AlignedBatch, AlignedCell, AlignedFilter, AlignedRow, AlignedSchema, Batch, Budget,
    CellRow, ColumnReader, ColumnSchema, CursorFilter, Direction, HistoryEvent,
    Kernel as CursorKernel, KeyScope, Read, ReadReply, Selection, Selector, StreamPosition,
    StreamSpec, blockers_of, column_schema, graph_view, history_events, node_view,
    select_nodes_from, value_bytes,
};
use crate::records::{Record, RecordData};
use crate::state::{EngineState, Event, Subject, Verdict};
use lattice_core::arrays::GraphArrays;
use lattice_core::ids::{AttrId, EdgeId, GraphId, NodeId};
use lattice_core::value::Value;
use lattice_engine::algebra::GuardParams;
use lattice_schema::catalog::Catalog;
use lattice_schema::entities::{AttrType, ElemType, NodeType, ScalarType};
use lattice_schema::key::Key;
use lattice_schema::opslog;
use lattice_schema::txn::{OpResult, SchemaOp, SchemaState};
use lattice_storage::backup::{self, ExportReport};
use lattice_storage::codecs::{
    CodecChain, ColumnKind, FramePolicy, codec_by_name, default_chain, default_has_frame,
};
use lattice_storage::journal::{self, JournalTxn, JournalWriter, RecordKind, TxnLsns};
use lattice_storage::machine::{self, MachineFacts};
use lattice_storage::manifest::{self, Manifest};
use lattice_storage::part::{Part, PartBuilder, PartCell, PartImage, PartValueType};
use lattice_storage::snapshot::{self, SnapshotData};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Kernel tunables. Every value comes from host configuration — SPEC-02 §10
/// law: no module carries a business-relevant literal. Library callers pass
/// them explicitly; the Host derives them from its config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernelLimits {
    /// Journal rotation threshold (`journal.max_segment_bytes`).
    pub journal_max_segment_bytes: u64,
    /// Retained watch events; the oldest are dropped first and counted.
    pub watch_buffer_events: usize,
    /// Reader-grace window for unlinking superseded snapshots and parts.
    pub reader_grace_secs: u64,
    /// NODE_READ head / tail cells per vector (SPEC-04 §4: 16 by default).
    pub node_read_preview_cells: usize,
    /// Largest journal record the kernel admits (`storage.max_record_bytes`);
    /// never above the format constant `MAX_RECORD_BYTES`.
    pub journal_max_record_bytes: u64,
    /// Journal bytes appended since the last checkpoint that trigger the
    /// next one (`storage.checkpoint_journal_bytes`); 0 = explicit only
    /// (SPEC-03 §9.13).
    pub checkpoint_journal_bytes: u64,
    /// The zstd level of a part's frame stage (`storage.zstd_level`) — a
    /// codec parameter (SPEC-03 §9.14, D3).
    pub zstd_level: u32,
    /// Value-stage bytes above which a part gets its frame
    /// (`storage.zstd_min_part_bytes`); 0 = always (SPEC-03 §9.14).
    pub zstd_min_part_bytes: u64,
}

/// A microsecond clock the Host injects — for EPHEMERAL session state only
/// (cursor idle expiry). P8: wall-clock never enters a predicate or a stored
/// byte; journal time is a different thing (BACKLOG SQ-09).
pub type Clock = std::sync::Arc<dyn Fn() -> u64 + Send + Sync>;

/// Everything the kernel takes from its host — all of it configuration.
#[derive(Clone)]
pub struct KernelOptions {
    pub limits: KernelLimits,
    /// A cursor idle longer than this is gone; its next fetch is `NOT_FOUND`
    /// with an "expired" hint (SPEC-02 §8: default 60 s).
    pub cursor_idle_ttl_us: u64,
    pub clock: Clock,
}

/// A watch event at the journal append point. `lsn` is the COMMIT LSN of the
/// unit that produced it — the event's position in journal order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEvent {
    pub lsn: u64,
    pub event: Event,
}

/// What one checkpoint wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointReport {
    pub generation: u64,
    pub snapshot_id: u64,
    pub parts: usize,
    pub cells: u64,
    pub created_lsn: u64,
}

/// What a checkpoint left, as the MANIFEST holds it: the standing that
/// survives a reopen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandingCheckpoint {
    pub generation: u64,
    pub snapshot_id: u64,
    pub parts: u64,
    /// The last LSN the checkpoint folded in.
    pub created_lsn: u64,
}

/// The database's standing for the admin plane (SPEC-02 §11): its last
/// LSN, and the compaction's — the checkpoint and the journal beyond it,
/// the journal lag a recovery would replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    pub last_lsn: u64,
    /// `None` until a checkpoint stands — this open's or an earlier one's.
    pub checkpoint: Option<StandingCheckpoint>,
    pub journal_bytes_since_checkpoint: u64,
    pub lsns_since_checkpoint: u64,
    /// The automatic checkpoints that ran, and failed to run, since open.
    pub checkpoints_auto: u64,
    pub checkpoint_failures: u64,
}

/// What one open recovered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenReport {
    pub generation: u64,
    pub txns_replayed: usize,
    pub last_lsn: u64,
    /// Bytes of a torn tail dropped from the active segment.
    pub torn_tail_dropped: u64,
    /// Parts whose bytes did not verify and were rebuilt from the journal
    /// (SPEC-03 §8) — empty when nothing was damaged.
    pub parts_rebuilt: Vec<u64>,
    /// Where the MANIFEST was read from: not `Current` when it was damaged
    /// and a fallback was used (SPEC-03 §8).
    pub manifest_source: Option<manifest::ManifestSource>,
}

/// What [`Kernel::open_rebuild_from_snapshot`] did (SPEC-03 §8): the operator's
/// override when the journal is corrupt — the state is the last good
/// snapshot's, everything after it is lost, and nothing is deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebuildReport {
    pub snapshot_id: u64,
    /// The last LSN the snapshot holds: nothing at or before it is lost.
    pub kept_through_lsn: u64,
    /// The first LSN lost.
    pub lost_from_lsn: u64,
    /// The last intact LSN found after the checkpoint — the loss runs at
    /// least to here; `None` when nothing intact followed it.
    pub lost_through_lsn: Option<u64>,
    /// The damaged frame the journal refused to start on.
    pub corruption: Option<String>,
    /// The journal segments moved to `journal/quarantine/`, intact.
    pub quarantined: Vec<std::path::PathBuf>,
}

/// Does a sealed segment — before the rotation's — fail to verify? The
/// journal prefix before the last snapshot; the operator's rebuild refuses
/// when it is damaged (ED-15, ED-16).
fn journal_prefix_damaged(dir: &Path, rotation: u32) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return true;
    };
    let mut sealed: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "log")
                && p.file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.parse::<u32>().ok())
                    .is_some_and(|n| n < rotation)
        })
        .collect();
    sealed.sort();
    // Replay only the sealed segments: copy them aside, as it were, by
    // asking `recover` over a directory of hard links.
    let scratch = std::env::temp_dir().join(format!(
        "latticedb-prefix-check-{}-{}",
        std::process::id(),
        rotation
    ));
    let _ = std::fs::remove_dir_all(&scratch);
    if std::fs::create_dir_all(&scratch).is_err() {
        return true;
    }
    let mut linked = true;
    for path in &sealed {
        linked &=
            std::fs::hard_link(path, scratch.join(path.file_name().unwrap_or_default())).is_ok();
    }
    // `recover` treats the last segment as active: a torn tail there is not
    // damage. Damage is a refusal.
    let verdict = if linked {
        journal::recover(&scratch, |_| {}).is_err()
    } else {
        true
    };
    let _ = std::fs::remove_dir_all(&scratch);
    verdict
}

struct OpenTxn {
    session: u64,
    scratch: EngineState,
    records: Vec<Record>,
    /// `write_seq` of the live state when the txn began.
    base_seq: u64,
    /// What joined the txn, in order: counted when the txn ends (§11).
    joined: Vec<OpKind>,
}

/// The hint of every refusal made under DEC-53: a session's txn that a
/// failing command ended stays ended until the session ends it by name.
pub const TXN_ABORTED: &str = "txn aborted";

const ENDS_BEFORE_ANOTHER_COMMAND: &str = "aborted this session's txn; nothing of it was applied — TXN_ROLLBACK or TXN_COMMIT ends it before any other command";
const NOTHING_WAS_COMMITTED: &str = "aborted this session's txn; nothing was committed";

fn ended_refusal(what: &str, then: &str) -> KernelError {
    KernelError::new(codes::NO_OPEN_TXN, TXN_ABORTED, format!("{what} {then}"))
}

/// One page of a cursor, by the cursor's kind.
enum Fetched {
    Column(Batch),
    Aligned(AlignedBatch),
}

/// One open cursor: what it pages, and where the last fetched batch stopped.
struct Cursor {
    session: u64,
    body: CursorBody,
    last_touch_us: u64,
}

/// What a fetch returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// One attribute's cells — `CURSOR_OPEN {attr, index, filter}`.
    Column,
    /// Key-aligned rows — `CURSOR_OPEN {index: shared_key}` (SPEC-02 §12.12).
    Aligned,
}

/// Every cursor is a set of aligned columns over a node set: a column cursor
/// is the one-column case, the `shared_key` cursor the general one. Either
/// way ONE lazy reader per (column, graph) lives in the cursor — its state
/// does — and the rows come out as ONE ascending `(node_id, k)` sequence
/// over every graph.
struct CursorBody {
    shape: Shape,
    /// The key the columns share (`shared_key` cursors).
    key_type: Option<Key>,
    /// One per column, in the cursor's column order.
    columns: Vec<ColumnSchema>,
    /// Attribute id per column.
    attrs: Vec<AttrId>,
    /// Element type per column (re-typing of part cells).
    elems: Vec<Option<ElemType>>,
    /// The nodes in scope; `None` = every live node. A `shared_key` cursor
    /// always holds a concrete set: the key type's nodes, narrowed by the
    /// scope — the key type selects, nothing widens it.
    nodes: Option<BTreeSet<u32>>,
    filter: AlignedFilter,
    /// What each column's readers push down: the `k` range plus this
    /// column's own value range.
    column_filters: Vec<CursorFilter>,
    /// The streams still being read.
    streams: Vec<Stream>,
    /// The node being paged.
    buffer: Option<AlignedBuffer>,
    /// The last node fully drained — a stream without a usable position
    /// seeks to the node after it.
    done_through: Option<u32>,
    /// The per-node fold over the cells (SPEC-02 §12.14); a column cursor
    /// only. One node is paged at a time, whole, and its RESULT rows are what
    /// the pages carry.
    kernel: Option<CursorKernel>,
}

/// One column of one graph: what it reads, and where its reader stopped.
struct Stream {
    col: usize,
    graph: u16,
    /// The reader's state at the end of the last fetch; `None` until the
    /// stream is first opened.
    position: Option<StreamPosition>,
}

/// One node's cells of every column, decoded once and drained across
/// fetches whatever the page size.
struct AlignedBuffer {
    node: u32,
    /// Per column, the node's merged cells — `None` where it has none.
    cols: Vec<Option<crate::read::RunCells>>,
    /// Every `k` at which some column has a cell, ascending.
    ks: Vec<u64>,
    pos: usize,
}

/// One open database.
pub struct Kernel {
    dir: PathBuf,
    database_id: u32,
    options: KernelOptions,
    state: EngineState,
    journal: JournalWriter,
    manifest: Manifest,
    events: VecDeque<WatchEvent>,
    events_dropped: u64,
    /// The last LSN when the watch buffer was (re)started empty: nothing
    /// before it was ever held.
    events_open_lsn: u64,
    txn: Option<OpenTxn>,
    /// A session's explicit txn that a failing command ended, and what
    /// ended it (DEC-53): it stays ended until that session's rollback or
    /// commit — a command of the session, and a `begin_txn`, are refused
    /// meanwhile. Keyed by session: another's is untouched.
    txns_ended: BTreeMap<u64, String>,
    poisoned: Option<String>,
    /// Parsed parts by id — loaded on first read, dropped at checkpoint.
    parts: BTreeMap<u64, Part>,
    /// `(graph, attr id)` → the part that holds the column.
    columns: BTreeMap<(u16, u16), u64>,
    cursors: BTreeMap<u64, Cursor>,
    next_cursor_id: u64,
    /// How index-kind selectors were answered since open.
    index_stats: IndexStats,
    /// Column readers opened since open: seeks (first read, or after a part
    /// was replaced) and resumes (a stream continued where it stopped).
    reader_seeks: u64,
    reader_resumes: u64,
    /// The single-writer lock (ARCHITECTURE §4): an exclusive advisory lock
    /// on `<dir>/LOCK`, held as long as this kernel lives.
    writer_lock: File,
    /// The process that opened this database (SPEC-03 §8, DEC-50): every
    /// other — a forked child with a copy of this kernel — is refused.
    owner: crate::process::Process,
    /// Journal bytes appended since the last checkpoint — the automatic
    /// checkpoint's measure (SPEC-03 §9.13).
    journal_since_checkpoint: u64,
    /// Checkpoints the trigger ran since open, and the ones it failed to.
    auto_checkpoints: u64,
    checkpoint_failures: u64,
    /// Every `ADVANCE_TIME` as `(lsn, to_us)` since the database was made —
    /// the sidecar's table (SPEC-03 §9.12b).
    advance_times: Vec<(u64, u64)>,
    /// The counters (SPEC-02 §11), shared with the admin plane that reads
    /// them while the kernel runs.
    metrics: Arc<Metrics>,
    /// The propagation steps already reported to the metrics: the state's
    /// counter is cumulative, the metrics take each unit's own.
    propagation_steps_counted: u64,
}

fn journal_dir(dir: &Path) -> PathBuf {
    dir.join("journal")
}

fn parts_dir(dir: &Path) -> PathBuf {
    dir.join("parts")
}

fn snapshot_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("snapshot.v{id}"))
}

fn part_path(dir: &Path, id: u64) -> PathBuf {
    parts_dir(dir).join(format!("{id:012}.lpart"))
}

/// Take the single-writer lock of a database directory (ARCHITECTURE §4):
/// an exclusive advisory lock on `<dir>/LOCK`, held by the returned file for
/// as long as the kernel lives. Two writers on one journal would interleave
/// frames with duplicate LSNs — damage recovery refuses rather than heals
/// (SPEC-03 §8) — so a second open fails here instead (BACKLOG ED-37). A
/// crashed writer's lock dies with its file descriptor.
fn lock_writer(dir: &Path) -> Result<(File, crate::process::Process), TxError> {
    let path = dir.join("LOCK");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| {
            storage(format!(
                "cannot open the writer lock {}: {e}",
                path.display()
            ))
        })?;
    match file.try_lock() {
        Ok(()) => {
            // DEC-50: the holder names itself, so that a refused open can
            // say which process last took the lock.
            let holder = format!("{}\n", std::process::id());
            let recorded = file
                .set_len(0)
                .and_then(|()| std::io::Seek::rewind(&mut file))
                .and_then(|()| std::io::Write::write_all(&mut file, holder.as_bytes()));
            if let Err(e) = recorded {
                return Err(storage(format!(
                    "cannot name the holder in {}: {e}",
                    path.display()
                )));
            }
            let owner =
                crate::process::Process::current().map_err(|reason| TxError::Process { reason })?;
            Ok((file, owner))
        }
        Err(TryLockError::WouldBlock) => Err(TxError::DatabaseLocked {
            dir: dir.to_path_buf(),
            held_by: holder_of(dir),
        }),
        Err(TryLockError::Error(e)) => Err(storage(format!("cannot lock {}: {e}", path.display()))),
    }
}

/// Which process `LOCK` names as the last that took it (DEC-50) — "last
/// taken by": after a crash the pid may be another process's by now.
/// `None` when the file is not there, or says nothing a pid can be read from.
pub fn holder_of(dir: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(dir.join("LOCK")).ok()?;
    text.trim().parse::<u32>().ok()
}

fn storage(reason: impl std::fmt::Display) -> TxError {
    TxError::Storage {
        reason: reason.to_string(),
    }
}

/// Apply a unit's records in order, quiesce, and close the enabled-action
/// diff. `lsns[i]` is the LSN stamped on `records[i]` (a placeholder for
/// scratch applies — the scratch is never published). Returns how many
/// timer-wheel entries elapsed during any `ADVANCE_TIME` record in the unit.
fn apply_unit(state: &mut EngineState, records: &[Record], lsns: &[u64]) -> Result<usize, TxError> {
    let mut due_timers = 0usize;
    for (rec, lsn) in records.iter().zip(lsns) {
        due_timers += state.apply(rec, *lsn)?;
    }
    state.quiesce()?;
    state.end_unit()?;
    Ok(due_timers)
}

/// Does a committed unit change database state for the conflict clock
/// (`write_seq`, compared at `TXN_COMMIT`)?
///
/// - DEC-55 (SPEC-02 §12.57, SPEC-03 §9.12a): a unit made of `AUTHZ` decision
///   records alone changes no state.
/// - DEC-56 (SPEC-02 §12.58, SPEC-03 §9.12): a quiet `ADVANCE_TIME` unit —
///   carrying only `ADVANCE_TIME` (and optional `AUTHZ`) and popping zero
///   timers from the wheel (`due_timers == 0`) — advances only journal time
///   and is not a writer. Any other fact record or any elapsed timer advances
///   the conflict clock, live execution and replay alike.
fn unit_changes_state<'a>(
    records: impl IntoIterator<Item = &'a Record>,
    due_timers: usize,
) -> bool {
    if due_timers > 0 {
        return true;
    }
    records.into_iter().any(|rec| {
        !matches!(
            rec.data,
            RecordData::Authz { .. } | RecordData::AdvanceTime { .. }
        )
    })
}

/// What [`load`] rebuilt from a database directory.
struct Loaded {
    state: EngineState,
    manifest: Manifest,
    database_id: u32,
    /// Parsed parts of the MANIFEST, to seed the read cache.
    parts: Vec<(u64, Part)>,
    /// The COMMIT LSN of the last txn replay applied (0 = none).
    epoch: u64,
    txns_replayed: usize,
    torn_tail_dropped: u64,
    /// IndexDef view rebuilds while loading: at open, plus one for every
    /// replayed schema txn before the checkpoint.
    index_rebuilds: u64,
    /// Which file the MANIFEST came from (SPEC-03 §8's fallback).
    manifest_source: manifest::ManifestSource,
    /// Parts whose bytes did not verify. The writer heals them (SPEC-03
    /// §8: a part is derived, the journal is the authority); a reader
    /// refuses instead — `load` only collects them for the writer.
    damaged_parts: Vec<u64>,
    /// Every `ADVANCE_TIME` as `(lsn, to_us)` — the table the next
    /// checkpoint's sidecar carries (SPEC-03 §9.12b).
    times: Vec<(u64, u64)>,
    /// The snapshot had a sidecar: the journal was read from the rotation on.
    times_from_sidecar: bool,
}

/// MANIFEST → snapshot → parts → journal replay (ARCHITECTURE §5.3). With
/// `upto_lsn` the replay stops at that LSN — a time-travel view. Read-only:
/// no writer is opened and nothing on disk is changed.
fn load(dir: &Path, upto_lsn: Option<u64>) -> Result<Loaded, TxError> {
    let (manifest, manifest_source) = manifest::read_manifest_from(dir)?;
    let snap = snapshot::read_snapshot(&snapshot_path(dir, manifest.snapshot_id))?;
    if snap.schema_epoch != manifest.schema_epoch {
        return Err(invariant(format!(
            "MANIFEST schema epoch {} ≠ snapshot header {}",
            manifest.schema_epoch, snap.schema_epoch
        )));
    }
    let schema = schema_from_snapshot(&snap)?;
    let arrays = GraphArrays::from_raw(&snap.arrays)
        .map_err(|e| storage(format!("snapshot structure: {e}")))?;
    arrays.assert_invariants();
    let mut state = EngineState::restore(schema, arrays)?;
    let (parts, damaged_parts) = load_parts(dir, &manifest, &mut state, upto_lsn.is_some())?;
    // Every cell is loaded: the IndexDef views are rebuilt from it, never
    // trusted from anywhere (SPEC-01 §12 — rebuild source = journal).
    state.rebuild_indices()?;
    // The machine-local facts (SPEC-03 §9.12b): from the snapshot's sidecar
    // when it has one — the journal is then read only from the checkpoint's
    // rotation on — else from a scan of the whole journal from LSN 1.
    let sidecar = machine::read_machine(dir, manifest.snapshot_id)
        .map_err(|e| storage(format!("machine.v{}: {e}", manifest.snapshot_id)))?;
    let mut recovery = Recovery {
        created_lsn: manifest.created_lsn,
        guards: BTreeMap::new(),
        txns_replayed: 0,
        epoch: 0,
        times: Vec::new(),
    };
    let mut failure: Option<TxError> = None;
    let mut on_txn =
        |txn: &journal::JournalTxn, recovery: &mut Recovery, state: &mut EngineState| {
            if failure.is_none()
                && let Err(e) = recovery.on_txn(txn, state, upto_lsn)
            {
                failure = Some(e);
            }
        };
    let info = match &sidecar {
        Some(facts) => {
            recovery.times = facts.times.clone();
            // Post-checkpoint txns only: the prefix is not read, damaged or not.
            journal::recover_from(
                &journal_dir(dir),
                Some(manifest.journal_segment),
                Some(manifest.created_lsn + 1),
                |txn| on_txn(txn, &mut recovery, &mut state),
            )?
        }
        None => journal::recover(&journal_dir(dir), |txn| {
            on_txn(txn, &mut recovery, &mut state)
        })?,
    };
    if let Some(e) = failure {
        return Err(e);
    }
    let index_rebuilds = state.indices().rebuilds();
    match &sidecar {
        Some(facts) => {
            restore_machine_facts(&mut state, facts, upto_lsn.is_some())?;
        }
        None => {
            // GUARD params are outside the snapshot format: the pre-checkpoint
            // journal rebuilds them for every edge still alive (BACKLOG ED-15's
            // fallback, for a snapshot written before §9.12b).
            for (edge, params) in std::mem::take(&mut recovery.guards) {
                if let Some((eid, aux)) = live_edge_aux(&state, edge) {
                    state.restore_guard_param(eid, aux, params);
                }
            }
            // Journal time and every cell's place on it are journal facts
            // (SPEC-03 §9.12): the last `ADVANCE_TIME` is now, and a cell's
            // `written_us` is the time of the last `ADVANCE_TIME` before its
            // LSN.
            if let Some(&(_, to_us)) = recovery.times.last() {
                state.restore_logical_us(to_us);
            }
            let times = &recovery.times;
            state.restore_written_us(&|lsn| {
                let at = times.partition_point(|(record_lsn, _)| *record_lsn < lsn);
                at.checked_sub(1).map_or(0, |i| times[i].1)
            });
            // A restored GUARD edge with a lag counts it from now (the
            // fallback's rule — never early).
            state.settle_restored_guards()?;
        }
    }
    // The enabled-action index is derived state too: filled for every live
    // node at open, so the first unit announces only real flips.
    state.warm_enabled_index()?;
    Ok(Loaded {
        state,
        manifest,
        database_id: snap.database_id,
        parts,
        epoch: recovery.epoch,
        txns_replayed: recovery.txns_replayed,
        torn_tail_dropped: info.torn_tail_dropped,
        index_rebuilds,
        manifest_source,
        damaged_parts,
        times: match &sidecar {
            Some(facts) => facts.times.clone(),
            None => recovery.times.clone(),
        },
        times_from_sidecar: sidecar.is_some(),
    })
}

/// Put a snapshot's machine-local facts back (SPEC-03 §9.12b): journal time,
/// every cell's place on it, every GUARD edge's params and arming moment,
/// the timer wheel. A fact that names nothing alive is skipped — the edge
/// is gone; a fact that does not decode is an invariant.
fn restore_machine_facts(
    state: &mut EngineState,
    facts: &machine::MachineFacts,
    _readonly: bool,
) -> Result<(), TxError> {
    state.restore_logical_us(facts.logical_us);
    let times = &facts.times;
    state.restore_written_us(&|lsn| {
        let at = times.partition_point(|(record_lsn, _)| *record_lsn < lsn);
        at.checked_sub(1).map_or(0, |i| times[i].1)
    });
    for g in &facts.guards {
        let Some((eid, aux)) = live_edge_aux(state, g.edge) else {
            continue;
        };
        if aux != g.aux {
            return Err(invariant(format!(
                "machine facts: edge {} has aux {aux}, the sidecar says {}",
                g.edge, g.aux
            )));
        }
        let params = decode_guard_params(&g.params)?;
        state.restore_guard_param(eid, aux, params);
        if let Some(armed) = g.armed_us {
            state.arm_guard(aux, armed)?;
        }
    }
    let wheel: Vec<lattice_engine::timer::TimerFact> = facts
        .wheel
        .iter()
        .map(|t| {
            let transition = std::str::from_utf8(&t.transition)
                .ok()
                .and_then(|s| Key::parse(s).ok())
                .ok_or_else(|| invariant("machine facts: a timer's transition does not decode"))?;
            Ok((
                t.node,
                transition,
                t.kind,
                t.extra.clone(),
                t.armed_us,
                t.ms,
            ))
        })
        .collect::<Result<_, TxError>>()?;
    state.restore_timers(&wheel)?;
    Ok(())
}

/// A `GuardParams` as the sidecar carries it: sigma, tau, an optional lag
/// (u64, `u64::MAX` = none), an optional predicate.
fn encode_guard_params(p: &lattice_engine::algebra::GuardParams) -> Vec<u8> {
    fn put(out: &mut Vec<u8>, text: &str) {
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        out.extend_from_slice(text.as_bytes());
    }
    let mut out = Vec::new();
    put(&mut out, p.sigma.as_str());
    put(&mut out, p.tau.as_str());
    out.extend_from_slice(&p.lag_ms.unwrap_or(u64::MAX).to_le_bytes());
    match &p.predicate {
        Some(rule) => {
            out.push(1);
            put(&mut out, rule.as_str());
        }
        None => out.push(0),
    }
    out
}

fn decode_guard_params(bytes: &[u8]) -> Result<lattice_engine::algebra::GuardParams, TxError> {
    let bad = || invariant("machine facts: a GUARD's params do not decode");
    let mut at = 0usize;
    let text = |bytes: &[u8], at: &mut usize| -> Result<Key, TxError> {
        let end = *at + 4;
        if end > bytes.len() {
            return Err(bad());
        }
        let n = u32::from_le_bytes(bytes[*at..end].try_into().map_err(|_| bad())?) as usize;
        *at = end;
        let stop = at
            .checked_add(n)
            .filter(|s| *s <= bytes.len())
            .ok_or_else(bad)?;
        let s = std::str::from_utf8(&bytes[*at..stop]).map_err(|_| bad())?;
        *at = stop;
        Key::parse(s).map_err(|_| bad())
    };
    let sigma = text(bytes, &mut at)?;
    let tau = text(bytes, &mut at)?;
    let lag = {
        let end = at + 8;
        if end > bytes.len() {
            return Err(bad());
        }
        let v = u64::from_le_bytes(bytes[at..end].try_into().map_err(|_| bad())?);
        at = end;
        v
    };
    let predicate = match bytes.get(at) {
        Some(1) => {
            at += 1;
            Some(text(bytes, &mut at)?)
        }
        Some(0) => {
            at += 1;
            None
        }
        _ => return Err(bad()),
    };
    if at != bytes.len() {
        return Err(bad());
    }
    Ok(lattice_engine::algebra::GuardParams {
        sigma,
        tau,
        lag_ms: (lag != u64::MAX).then_some(lag),
        predicate,
    })
}

/// Rebuild the whole state from the journal alone — a fresh state and every
/// committed txn from LSN 1 through the live apply. SPEC-03 §8: a part (and
/// the snapshot) are derived; the journal is the authority. Possible while
/// the journal is complete from its first LSN (BACKLOG ED-16).
fn rebuild_from_journal(dir: &Path) -> Result<EngineState, TxError> {
    let mut state = EngineState::fresh(SchemaState::new(Catalog::fresh()))?;
    let mut recovery = Recovery {
        created_lsn: 0,
        guards: BTreeMap::new(),
        txns_replayed: 0,
        epoch: 0,
        times: Vec::new(),
    };
    let mut failure: Option<TxError> = None;
    journal::recover(&journal_dir(dir), |txn| {
        if failure.is_none()
            && let Err(e) = recovery.on_txn(txn, &mut state, None)
        {
            failure = Some(e);
        }
    })?;
    if let Some(e) = failure {
        return Err(e);
    }
    // Everything was applied, GUARD params and journal time included; only
    // the derived views are rebuilt.
    state.rebuild_indices()?;
    state.warm_enabled_index()?;
    Ok(state)
}

impl Kernel {
    // -- lifecycle -------------------------------------------------------------

    /// Create an empty database at `dir` (SPEC-01 §17: built-in scalars, empty
    /// catalog, zero graphs, epoch 0). `database_id` is assigned by the Host
    /// (ARCHITECTURE §4); an initial snapshot persists it from the start.
    pub fn create(dir: &Path, database_id: u32, options: KernelOptions) -> Result<Self, TxError> {
        if dir.exists() {
            let mut entries = std::fs::read_dir(dir).map_err(storage)?;
            let occupied = entries.next().transpose().map_err(storage)?.is_some();
            if occupied {
                return Err(storage(format!(
                    "cannot create a database in non-empty directory {}",
                    dir.display()
                )));
            }
        }
        // The writer lock comes first: nothing in this directory is touched
        // before this process owns it.
        std::fs::create_dir_all(dir).map_err(storage)?;
        let (writer_lock, owner) = lock_writer(dir)?;
        std::fs::create_dir_all(parts_dir(dir)).map_err(storage)?;
        let state = EngineState::fresh(SchemaState::new(Catalog::fresh()))?;
        let max_record = options.limits.journal_max_record_bytes;
        let mut journal =
            JournalWriter::create(&journal_dir(dir), options.limits.journal_max_segment_bytes)?;
        journal.limit_record_bytes(max_record)?;
        let mut kernel = Self {
            dir: dir.to_path_buf(),
            database_id,
            options,
            state,
            journal,
            manifest: Manifest::fresh(),
            events: VecDeque::new(),
            events_dropped: 0,
            events_open_lsn: 0,
            txn: None,
            txns_ended: BTreeMap::new(),
            poisoned: None,
            parts: BTreeMap::new(),
            columns: BTreeMap::new(),
            cursors: BTreeMap::new(),
            next_cursor_id: 1,
            index_stats: IndexStats::default(),
            reader_seeks: 0,
            reader_resumes: 0,
            writer_lock,
            owner,
            journal_since_checkpoint: 0,
            auto_checkpoints: 0,
            checkpoint_failures: 0,
            advance_times: Vec::new(),
            metrics: Arc::new(Metrics::default()),
            propagation_steps_counted: 0,
        };
        kernel.manifest.snapshot_id = 1;
        kernel.write_snapshot(1)?;
        kernel.swap_manifest()?;
        tracing::info!(
            target: "latticedb::kernel",
            event = "kernel.created",
            database_id,
            path = %dir.display()
        );
        Ok(kernel)
    }

    /// Open an existing database: MANIFEST → snapshot → parts → journal replay.
    pub fn open(dir: &Path, options: KernelOptions) -> Result<(Self, OpenReport), TxError> {
        // Before anything is read for writing or truncated: the writer lock
        // (a torn tail is cut by the one process that owns the journal).
        let (writer_lock, owner) = lock_writer(dir)?;
        let mut loaded = load(dir, None)?;
        // SPEC-03 §8: a part is derived and the journal is the authority — a
        // part whose bytes did not verify is rebuilt from the journal,
        // transparently, and the heal is logged per part.
        let parts_rebuilt = std::mem::take(&mut loaded.damaged_parts);
        let manifest_source = (loaded.manifest_source != manifest::ManifestSource::Current)
            .then_some(loaded.manifest_source);
        if !parts_rebuilt.is_empty() {
            loaded.state = rebuild_from_journal(dir)?;
            // Nothing of the damaged generation seeds the read cache: the
            // checkpoint below writes every part afresh.
            loaded.parts.clear();
            for id in &parts_rebuilt {
                tracing::warn!(
                    target: "latticedb::storage",
                    event = "storage.part_rebuilt",
                    part = id,
                    database_id = loaded.database_id
                );
            }
        }
        if let Some(source) = manifest_source {
            tracing::warn!(
                target: "latticedb::storage",
                event = "storage.manifest_fallback",
                source = ?source,
                database_id = loaded.database_id
            );
        }
        // The writer truncates a torn tail before anyone appends (SFT-6.4);
        // superseded files go here, once, by the one writer.
        let max_record = options.limits.journal_max_record_bytes;
        let (mut journal, _info) = if loaded.times_from_sidecar {
            // The sidecar carries the machine facts: the journal is read from
            // the checkpoint's rotation on, its earlier segments never.
            JournalWriter::open_from(
                &journal_dir(dir),
                options.limits.journal_max_segment_bytes,
                Some(loaded.manifest.journal_segment),
                Some(loaded.manifest.created_lsn + 1),
            )?
        } else {
            JournalWriter::open(&journal_dir(dir), options.limits.journal_max_segment_bytes)?
        };
        journal.limit_record_bytes(max_record)?;
        manifest::gc_snapshots(
            dir,
            loaded.manifest.snapshot_id,
            options.limits.reader_grace_secs,
        )?;
        manifest::open_db_dir(dir, options.limits.reader_grace_secs)?;
        let report = OpenReport {
            generation: loaded.manifest.generation,
            txns_replayed: loaded.txns_replayed,
            last_lsn: journal.next_lsn() - 1,
            torn_tail_dropped: loaded.torn_tail_dropped,
            parts_rebuilt: parts_rebuilt.clone(),
            manifest_source,
        };
        let mut kernel = Self {
            dir: dir.to_path_buf(),
            database_id: loaded.database_id,
            options,
            state: loaded.state,
            journal,
            manifest: loaded.manifest,
            events: VecDeque::new(),
            events_dropped: 0,
            events_open_lsn: 0,
            txn: None,
            txns_ended: BTreeMap::new(),
            poisoned: None,
            parts: BTreeMap::new(),
            columns: BTreeMap::new(),
            cursors: BTreeMap::new(),
            next_cursor_id: 1,
            index_stats: IndexStats::default(),
            reader_seeks: 0,
            reader_resumes: 0,
            writer_lock,
            owner,
            journal_since_checkpoint: 0,
            auto_checkpoints: 0,
            checkpoint_failures: 0,
            advance_times: loaded.times,
            metrics: Arc::new(Metrics::default()),
            propagation_steps_counted: 0,
        };
        // The watch buffer starts here: nothing replayed from the journal
        // is in it, and no event at or before this LSN ever will be.
        kernel.events_open_lsn = kernel.last_lsn();
        kernel.seed_columns(loaded.parts)?;
        // A healed database gets a fresh generation at once: the damaged
        // parts are gone from disk before the first command.
        if !parts_rebuilt.is_empty() {
            kernel.checkpoint()?;
        }
        // The journal a previous checkpoint left behind is the trigger's
        // starting measure: everything from its segment on.
        kernel.journal_since_checkpoint =
            journal::bytes_since(&journal_dir(dir), kernel.manifest.journal_segment)?;
        // SPEC-03 §6: a torn tail is "dropped with warning".
        if report.torn_tail_dropped > 0 {
            tracing::warn!(
                target: "latticedb::storage",
                event = "storage.torn_tail_dropped",
                database_id = loaded.database_id,
                bytes = report.torn_tail_dropped
            );
        }
        tracing::info!(
            target: "latticedb::kernel",
            event = "kernel.opened",
            database_id = loaded.database_id,
            generation = report.generation,
            last_lsn = report.last_lsn,
            txns_replayed = report.txns_replayed,
            torn_tail_dropped = report.torn_tail_dropped,
            index_rebuilds = loaded.index_rebuilds
        );
        Ok((kernel, report))
    }

    /// The operator's override when the journal is corrupt (SPEC-03 §8,
    /// SFT-8.2): refuse to start is the rule; this is the explicit, logged
    /// exception. The state is the last good snapshot's with its parts —
    /// everything committed after the checkpoint is LOST. Nothing is
    /// deleted: the journal segments from the checkpoint's rotation on are
    /// moved intact to `journal/quarantine/`, an empty segment takes the
    /// rotation's place, and the database opens again. The report names the
    /// lost LSN range.
    ///
    /// Two things are refused rather than guessed: a snapshot whose own
    /// parts are damaged (nothing is left to rebuild from), and damage
    /// BEFORE the snapshot — the prefix carries the machine-local facts
    /// (BACKLOG ED-15) and the journal cannot start above LSN 1 (ED-16);
    /// that case is the owner's to decide (BACKLOG SQ-63).
    pub fn open_rebuild_from_snapshot(
        dir: &Path,
        options: KernelOptions,
    ) -> Result<(Self, RebuildReport), TxError> {
        // Before anything is read or moved: the writer lock.
        let (writer_lock, _owner) = lock_writer(dir)?;
        let (manifest, manifest_source) = manifest::read_manifest_from(dir)?;
        if let Some(source) =
            (manifest_source != manifest::ManifestSource::Current).then_some(manifest_source)
        {
            tracing::warn!(
                target: "latticedb::storage",
                event = "storage.manifest_fallback",
                source = ?source
            );
        }
        // The snapshot and its parts must be whole: they are all there is.
        snapshot::read_snapshot(&snapshot_path(dir, manifest.snapshot_id))?;
        for id in &manifest.parts {
            let bytes = std::fs::read(part_path(dir, *id))
                .map_err(|e| storage(format!("part {id}: {e}")))?;
            Part::from_bytes(&bytes).map_err(|e| {
                storage(format!(
                    "the snapshot's own part {id} is damaged ({e}): the database cannot be rebuilt from it"
                ))
            })?;
        }
        // What the journal holds after the checkpoint — how far the loss runs
        // — and where it was refused.
        let mut last_intact: Option<u64> = None;
        let refused = journal::recover(&journal_dir(dir), |txn| last_intact = Some(txn.last_lsn))
            .err()
            .map(|e| e.to_string());
        // A snapshot with its sidecar (SPEC-03 §9.12b) carries the
        // machine-local facts itself: the prefix is never read, so its damage
        // is not this override's to refuse. Without one, the prefix is all
        // there is for those facts — refused, not guessed (SQ-63's first form).
        let facts_on_disk = machine::read_machine(dir, manifest.snapshot_id)
            .map_err(|e| storage(format!("machine.v{}: {e}", manifest.snapshot_id)))?;
        if facts_on_disk.is_none()
            && let Some(error) = &refused
            && journal_prefix_damaged(&journal_dir(dir), manifest.journal_segment)
        {
            return Err(storage(format!(
                "{error}: the damage is BEFORE the last snapshot — it carries no machine facts, \
                 the prefix does (ED-15), and the journal cannot start above LSN 1 (ED-16); \
                 checkpoint once with this build to give it a sidecar (BACKLOG SQ-63)"
            )));
        }
        let quarantined = journal::quarantine_from(&journal_dir(dir), manifest.journal_segment)?;
        drop(writer_lock);
        let (kernel, _) = Self::open(dir, options)?;
        let report = RebuildReport {
            snapshot_id: manifest.snapshot_id,
            kept_through_lsn: manifest.created_lsn,
            lost_from_lsn: manifest.created_lsn + 1,
            lost_through_lsn: last_intact.filter(|lsn| *lsn > manifest.created_lsn),
            corruption: refused,
            quarantined,
        };
        tracing::warn!(
            target: "latticedb::storage",
            event = "storage.rebuild_from_snapshot",
            snapshot_id = report.snapshot_id,
            kept_through_lsn = report.kept_through_lsn,
            lost_from_lsn = report.lost_from_lsn,
            lost_through_lsn = report.lost_through_lsn.map(Some),
            quarantined = report.quarantined.len()
        );
        Ok((kernel, report))
    }

    /// The database belongs to the process that opened it (SPEC-03 §8,
    /// DEC-50): any other process — a forked child holding a copy of this
    /// kernel — is refused, by name. Checked first, before a lock, the
    /// journal or a file is touched.
    fn check_owner(&self) -> Result<(), TxError> {
        let now =
            crate::process::Process::current().map_err(|reason| TxError::Process { reason })?;
        if now == self.owner {
            Ok(())
        } else {
            Err(TxError::ForeignProcess {
                owner: self.owner.pid,
                current: now.pid,
            })
        }
    }

    /// The same at a command: `INTERNAL`, with both processes named.
    fn owner_or_internal(&self) -> Result<(), KernelError> {
        self.check_owner()
            .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))
    }

    /// Sync the journal and release the database. An open explicit txn is
    /// rolled back (nothing of it was ever journaled). The writer lock is
    /// released AFTER the last sync: another writer never sees an unsynced tail.
    pub fn close(mut self) -> Result<(), TxError> {
        self.check_owner()?;
        self.txn = None;
        self.journal.sync()?;
        drop(self.writer_lock);
        Ok(())
    }

    /// Checkpoint (SPEC-03 §7): merge-all → `snapshot.v<N+1>` → journal
    /// rotation → MANIFEST swap. One part per `(graph, attribute)` carries
    /// every live cell; the snapshot carries structure + catalog. This is the
    /// explicit one; the automatic one is [`Kernel::checkpoint_if_due`].
    pub fn checkpoint(&mut self) -> Result<CheckpointReport, TxError> {
        self.check_owner()?;
        let report = self.run_checkpoint("explicit")?;
        self.journal_since_checkpoint = 0;
        Ok(report)
    }

    /// Journal bytes appended since the last checkpoint (SPEC-03 §9.13).
    pub fn journal_bytes_since_checkpoint(&self) -> u64 {
        self.journal_since_checkpoint
    }

    /// Checkpoints the trigger ran, and failed to run, since open.
    pub fn auto_checkpoints(&self) -> (u64, u64) {
        (self.auto_checkpoints, self.checkpoint_failures)
    }

    /// Export the database into `to` (SPEC-02 §12.28, §12.42 — DEC-42):
    /// one checkpoint, then a copy of the live file set — the MANIFEST, the
    /// snapshot with its sidecar, every part, every journal segment — and
    /// `EXPORT`, their lengths and CRC32Cs. This kernel is the database's
    /// one writer, so nothing is appended while the copy runs; the journal
    /// is synced before it starts. A destination that holds anything is
    /// refused before the checkpoint — a refused export changes nothing —
    /// and never overwritten.
    pub fn export(&mut self, to: &Path) -> Result<ExportReport, TxError> {
        self.check_owner()?;
        backup::check_destination(to)
            .map_err(|e| storage(format!("export to {}: {e}", to.display())))?;
        self.run_checkpoint("export")?;
        self.journal_since_checkpoint = 0;
        self.journal.sync()?;
        backup::export_dir(&self.dir, to)
            .map_err(|e| storage(format!("export to {}: {e}", to.display())))
    }

    /// The automatic checkpoint (SPEC-03 §9.13): after a committed unit, when
    /// the journal has grown past `checkpoint_journal_bytes` since the last
    /// one, synchronous, before the next unit is admitted. The unit that
    /// triggered it stays committed whatever happens here — a failure is
    /// logged and counted, never reported as the command's, and the next
    /// unit retries (the measure still exceeds the trigger).
    fn checkpoint_if_due(&mut self) {
        let trigger = self.options.limits.checkpoint_journal_bytes;
        if trigger == 0 || self.journal_since_checkpoint <= trigger {
            return;
        }
        match self.run_checkpoint("journal_bytes") {
            Ok(_) => {
                self.journal_since_checkpoint = 0;
                self.auto_checkpoints += 1;
            }
            Err(e) => {
                self.checkpoint_failures += 1;
                tracing::error!(
                    target: "latticedb::kernel",
                    event = "kernel.checkpoint_failed",
                    database_id = self.database_id,
                    reason = "journal_bytes",
                    since_bytes = self.journal_since_checkpoint,
                    error = %e
                );
            }
        }
    }

    fn run_checkpoint(&mut self, reason: &'static str) -> Result<CheckpointReport, TxError> {
        if let Some(reason) = &self.poisoned {
            return Err(invariant(format!("kernel is poisoned ({reason})")));
        }
        let last_lsn = self.last_lsn();
        let columns = self.collect_columns();
        let first_part = self.manifest.parts.iter().max().map_or(1, |m| m + 1);
        let mut cells = 0u64;
        let mut new_parts = Vec::with_capacity(columns.len());
        let mut column_index: BTreeMap<(u16, u16), u64> = BTreeMap::new();
        for (offset, ((graph, attr), column)) in columns.iter().enumerate() {
            let id = first_part + offset as u64;
            build_part(
                *graph,
                *attr,
                id,
                column,
                &self.state,
                frame_policy(&self.options.limits),
            )?
            .write(&part_path(&self.dir, id))?;
            cells += column.len() as u64;
            new_parts.push(id);
            column_index.insert((*graph, *attr), id);
        }
        let snapshot_id = self.manifest.snapshot_id + 1;
        self.write_snapshot(snapshot_id)?;
        // The machine-local facts beside it (SPEC-03 §9.12b), before the
        // MANIFEST names the snapshot: a manifest never points at a snapshot
        // without its sidecar.
        machine::write_machine(&self.dir, snapshot_id, &self.machine_facts())
            .map_err(|e| storage(format!("machine.v{snapshot_id}: {e}")))?;
        self.journal.rotate()?;
        let generation = self.manifest.generation + 1;
        self.manifest = Manifest {
            generation,
            snapshot_id,
            parts: new_parts,
            journal_segment: self.journal.segment(),
            journal_offset: last_lsn,
            schema_epoch: self.state.schema.catalog.schema_epoch,
            created_lsn: last_lsn,
        };
        self.swap_manifest()?;
        tracing::info!(
            target: "latticedb::kernel",
            event = "kernel.checkpoint",
            database_id = self.database_id,
            reason,
            generation,
            snapshot_id,
            parts = self.manifest.parts.len(),
            cells,
            created_lsn = last_lsn
        );
        // Every staged cell now lives in a part; the old parts are superseded.
        self.state.clear_staging();
        self.parts.clear();
        self.columns = column_index;
        // Superseded snapshots and parts go once no reader can hold them.
        let grace = self.options.limits.reader_grace_secs;
        manifest::gc_snapshots(&self.dir, snapshot_id, grace)?;
        machine::gc_machine(&self.dir, snapshot_id)
            .map_err(|e| storage(format!("machine facts gc: {e}")))?;
        manifest::open_db_dir(&self.dir, grace)?;
        Ok(CheckpointReport {
            generation,
            snapshot_id,
            parts: self.manifest.parts.len(),
            cells,
            created_lsn: last_lsn,
        })
    }

    /// The machine-local facts as they stand (SPEC-03 §9.12b): journal time,
    /// the `ADVANCE_TIME` table the cells' places are read from, every GUARD
    /// edge with its params and arming moment, the timer wheel.
    fn machine_facts(&self) -> MachineFacts {
        let machine = self.state.machine();
        let times: Vec<(u64, u64)> = self.advance_times.clone();
        let arming: BTreeMap<u64, Option<u64>> = machine.guard_arming().into_iter().collect();
        let mut guards = Vec::new();
        for index in 0..self.state.arrays().edge_slots() {
            let Some(index) = u32::try_from(index).ok() else {
                continue;
            };
            let Some(rec) = self.state.arrays().edge(EdgeId(index)) else {
                continue;
            };
            if !rec.alive || rec.kind != lattice_engine::dispatch::kinds::GUARD {
                continue;
            }
            let aux = u64::from(rec.aux);
            let Some(state) = machine.guard_state(aux) else {
                continue;
            };
            guards.push(machine::GuardFact {
                edge: u64::from(index),
                aux: rec.aux,
                params: encode_guard_params(&state.params),
                armed_us: arming.get(&aux).copied().flatten(),
            });
        }
        let wheel = machine
            .timer_facts()
            .into_iter()
            .map(
                |(node, transition, kind, extra, armed_us, ms)| machine::WheelFact {
                    node,
                    transition: transition.as_str().as_bytes().to_vec(),
                    kind,
                    extra,
                    armed_us,
                    ms,
                },
            )
            .collect();
        MachineFacts {
            logical_us: machine.logical_us(),
            times,
            guards,
            wheel,
        }
    }

    fn write_snapshot(&self, id: u64) -> Result<(), TxError> {
        let payload = snapshot::encode_snapshot(
            self.database_id,
            self.state.schema.catalog.schema_epoch,
            self.last_lsn(),
            self.state.arrays(),
            &opslog::encode_ops(&self.state.schema.ops_log.concat()),
            &opslog::encode_deprecations(&self.state.schema.deprecations),
        );
        snapshot::write_snapshot(&snapshot_path(&self.dir, id), &payload)?;
        Ok(())
    }

    fn swap_manifest(&self) -> Result<(), TxError> {
        manifest::swap_manifest(&self.dir, &self.manifest, false)?;
        Ok(())
    }

    /// Live cells grouped by `(graph, attr id)` in `(node, k)` order.
    fn collect_columns(&self) -> BTreeMap<(u16, u16), Vec<PartCell>> {
        let mut columns: BTreeMap<(u16, u16), Vec<PartCell>> = BTreeMap::new();
        let machine = self.state.machine();
        for ((node, attr, k), cell) in machine.cells() {
            if !machine.arrays.is_alive(node) {
                continue;
            }
            columns
                .entry((machine.arrays.graph_of(node).0, attr.0))
                .or_default()
                .push(PartCell {
                    node,
                    k,
                    lsn: cell.lsn,
                    value: Some(cell.value.clone()),
                });
        }
        columns
    }

    // -- state access ----------------------------------------------------------

    pub fn state(&self) -> &EngineState {
        &self.state
    }

    /// The state a session reads: its own scratch while it holds the
    /// explicit txn (read-your-writes), the live state otherwise.
    pub fn read_state(&self, session: u64) -> &EngineState {
        match &self.txn {
            Some(open) if open.session == session => &open.scratch,
            _ => &self.state,
        }
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn database_id(&self) -> u32 {
        self.database_id
    }

    /// LSN of the last journaled frame (0 = empty journal).
    /// Everything the admin plane exposes (SPEC-02 §11), at one moment:
    /// the counters, and the gauges read off the kernel's own state. The lock
    /// table's are the writer pool's to add
    /// ([`MetricsSnapshot::with_locks`]).
    pub fn metrics(&self) -> MetricsSnapshot {
        let mut snapshot = self.metrics.snapshot();
        snapshot.parts = self.parts.len();
        snapshot.staging_cells = self.state.staging().values().map(BTreeMap::len).sum();
        snapshot.cursors_open = self.cursors.len();
        snapshot.watch_buffer_events = self.events.len();
        snapshot.watch_events_dropped = self.events_dropped;
        snapshot.journal_bytes_since_checkpoint = self.journal_since_checkpoint;
        snapshot.checkpoints_auto = self.auto_checkpoints;
        snapshot.checkpoint_failures = self.checkpoint_failures;
        snapshot.reader_seeks = self.reader_seeks;
        snapshot.reader_resumes = self.reader_resumes;
        snapshot
    }

    /// The counters' handle: for a reader on another thread that wants them
    /// without asking the kernel thread.
    pub fn metrics_handle(&self) -> Arc<Metrics> {
        Arc::clone(&self.metrics)
    }

    pub fn last_lsn(&self) -> u64 {
        self.journal.next_lsn() - 1
    }

    /// The database's standing as the admin plane reports it (SPEC-02
    /// §11): [`Standing`], read from the journal, the MANIFEST and the
    /// checkpoint counters. Writes nothing.
    pub fn standing(&self) -> Standing {
        let last_lsn = self.last_lsn();
        let created_lsn = self.manifest.created_lsn;
        Standing {
            last_lsn,
            checkpoint: (self.manifest.snapshot_id > 0).then_some(StandingCheckpoint {
                generation: self.manifest.generation,
                snapshot_id: self.manifest.snapshot_id,
                parts: self.manifest.parts.len() as u64,
                created_lsn,
            }),
            journal_bytes_since_checkpoint: self.journal_since_checkpoint,
            lsns_since_checkpoint: last_lsn.saturating_sub(created_lsn),
            checkpoints_auto: self.auto_checkpoints,
            checkpoint_failures: self.checkpoint_failures,
        }
    }

    pub fn in_txn(&self, session: u64) -> bool {
        self.txn
            .as_ref()
            .is_some_and(|open| open.session == session)
    }

    /// What ended the explicit txn of `session`, while it stays ended
    /// (DEC-53): `None` when the session holds no failed txn. Until the
    /// session's `rollback_txn` or `commit_txn`, its commands and a
    /// `begin_txn` are refused `NO_OPEN_TXN`.
    pub fn txn_ended(&self, session: u64) -> Option<&str> {
        self.txns_ended.get(&session).map(String::as_str)
    }

    /// The refusal a command of `session` gets while its failed txn stays
    /// ended (DEC-53) — for a host that answers before it reads the
    /// command. `None` when the session holds no failed txn.
    pub fn ended_refusal(&self, session: u64) -> Option<KernelError> {
        let failed = self.txns_ended.get(&session)?;
        Some(ended_refusal(failed, ENDS_BEFORE_ANOTHER_COMMAND))
    }

    /// Dry-run a schema txn (SPEC-01 §16): per-op verdicts, nothing committed.
    pub fn schema_plan(&self, ops: &[SchemaOp]) -> Vec<OpResult> {
        let mut results = self.state.schema.plan(ops);
        self.state.fold_kernel_refusals(ops, &mut results);
        results
    }

    /// A dry run as `subject` (SPEC-02 §8, §12.33): `administer` is checked
    /// where a schema txn would check it — a refusal is `FORBIDDEN` by name
    /// and journaled like a denied read; nothing else is written. The reply
    /// is each op's outcome and the schema epoch the catalog stands at.
    pub fn schema_plan_as(
        &mut self,
        subject: &Subject,
        ops: &[SchemaOp],
    ) -> Result<(Vec<OpResult>, u64), KernelError> {
        self.owner_or_internal()?;
        use crate::state::Verdict;
        self.check_healthy()?;
        if let Verdict::Deny(err, record) = self
            .state
            .authorize(subject, &Command::SchemaTxn { ops: ops.to_vec() })
        {
            self.commit_unit(vec![record])
                .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))?;
            return Err(err);
        }
        let epoch = self.state.schema.catalog.schema_epoch;
        Ok((self.schema_plan(ops), epoch))
    }

    /// SPEC-03 §9.12: move journal time — the only clock — to `to_us`
    /// (absolute, µs; monotone, `NOT_MONOTONE` otherwise). One unit holds
    /// the `ADVANCE_TIME` record and every deadline it fired, as
    /// timer-authored `ACTION` records; the reply lists what fired. The
    /// Host drives it from its monotonic clock on a configured interval;
    /// it never joins an explicit txn.
    pub fn advance_time(
        &mut self,
        session: u64,
        subject: &Subject,
        to_us: u64,
    ) -> Result<Reply, KernelError> {
        self.execute(session, subject, &Command::AdvanceTime { to_us })
    }

    /// Journal time now (µs): 0 until the first `ADVANCE_TIME`; after a
    /// reopen, the last `ADVANCE_TIME` the journal holds.
    pub fn logical_us(&self) -> u64 {
        self.state.machine().logical_us()
    }

    // -- write path ------------------------------------------------------------

    /// Execute one command. Auto-commit, unless `session` holds the explicit
    /// txn — then the command joins it (SPEC-02 §5).
    /// Execute one command, counted (SPEC-02 §11): a refusal at once; a
    /// command that joined an explicit txn when the txn ends.
    pub fn execute(
        &mut self,
        session: u64,
        subject: &Subject,
        cmd: &Command,
    ) -> Result<Reply, KernelError> {
        self.owner_or_internal()?;
        let kind = OpKind::of(cmd);
        if let Some(failed) = self.txns_ended.get(&session) {
            self.metrics.count(kind, Outcome::Refused);
            return Err(ended_refusal(failed, ENDS_BEFORE_ANOTHER_COMMAND));
        }
        let in_txn = self.in_txn(session);
        let reply = self.execute_inner(session, subject, cmd);
        // DEC-53: any refusal while the session's explicit txn is open ends
        // it — a denial, a failed plan, the record limit, a command that
        // never joins one — and it stays ended until the session ends it by
        // name. At every reach distance the same sequence means the same.
        if in_txn && reply.is_err() {
            self.end_failed_txn(session, format!("a failed {}", kind.name()));
        }
        match &reply {
            Ok(_) => {
                if let Some(open) = self.txn.as_mut().filter(|open| open.session == session) {
                    open.joined.push(kind);
                } else {
                    self.metrics.count(kind, Outcome::Committed);
                }
            }
            Err(_) => self.metrics.count(kind, Outcome::Refused),
        }
        reply
    }

    fn execute_inner(
        &mut self,
        session: u64,
        subject: &Subject,
        cmd: &Command,
    ) -> Result<Reply, KernelError> {
        self.check_healthy()?;
        let in_txn = self.in_txn(session);
        if in_txn {
            let never_joins = match cmd {
                Command::SchemaTxn { .. } => {
                    Some("SCHEMA_TXN is a read/meta frame and never joins an explicit txn")
                }
                Command::AdvanceTime { .. } => {
                    Some("ADVANCE_TIME is a global fact and never joins an explicit txn")
                }
                _ => None,
            };
            if let Some(reason) = never_joins {
                return Err(KernelError::new(codes::INVALID_KEY, "", reason));
            }
        }
        // Authorization comes first (SPEC-02 §12.18): a trusted subject is
        // never checked; a deny is journaled as a unit of its own (DEC-55:
        // it does not advance the conflict clock) and `execute` ends only
        // the refusing session's own txn (DEC-53, ED-95); an allow rides
        // with the command's records.
        let allow = match self.state.authorize(subject, cmd) {
            Verdict::Trusted | Verdict::Unchecked => None,
            Verdict::Allow(record) => Some(record),
            Verdict::Deny(err, record) => {
                self.commit_unit(vec![record])
                    .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))?;
                return Err(err);
            }
        };
        if !in_txn {
            let planned = self.state.plan(cmd, subject)?;
            // The allow record closes the unit: the facts keep the LSNs they
            // would have had under a trusted subject, so the state digest is
            // the same either way.
            let mut records = planned.records;
            records.extend(allow);
            self.check_record_sizes(&records)?;
            self.commit_unit(records)
                .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))?;
            return Ok(planned.reply);
        }
        // The scratch is this session's private view until commit.
        let planned = {
            let Some(open) = self.txn.as_mut() else {
                return Err(KernelError::new(
                    codes::INTERNAL,
                    "",
                    "explicit txn vanished",
                ));
            };
            open.scratch.plan(cmd, subject)
        };
        let planned = match planned {
            Ok(planned) => match self.check_record_sizes(&planned.records) {
                Ok(()) => planned,
                Err(err) => {
                    self.txn = None;
                    return Err(err);
                }
            },
            Err(err) => {
                // A failing command aborts the txn (SPEC-02 §5, WPT-5.2):
                // nothing applied, nothing journaled, the scratch is dropped.
                self.txn = None;
                return Err(err);
            }
        };
        let (applied, reply) = {
            let Some(open) = self.txn.as_mut() else {
                return Err(KernelError::new(
                    codes::INTERNAL,
                    "",
                    "explicit txn vanished",
                ));
            };
            let zeros = vec![0u64; planned.records.len()];
            let applied = apply_unit(&mut open.scratch, &planned.records, &zeros).map(|_| ());
            open.records.extend(planned.records);
            // The allow record closes the unit: the facts keep the LSNs they
            // would have had under a trusted subject.
            open.records.extend(allow);
            open.scratch.write_seq += 1;
            let _ = open.scratch.take_events();
            (applied, planned.reply)
        };
        self.propagate_fatal(applied)?;
        Ok(reply)
    }

    pub fn begin_txn(&mut self, session: u64) -> Result<(), KernelError> {
        self.owner_or_internal()?;
        let begun = self.begin_txn_inner(session);
        if begun.is_err() {
            self.metrics.count(OpKind::TxnBegin, Outcome::Refused);
        }
        begun
    }

    fn begin_txn_inner(&mut self, session: u64) -> Result<(), KernelError> {
        self.check_healthy()?;
        if let Some(failed) = self.txns_ended.get(&session) {
            return Err(ended_refusal(failed, ENDS_BEFORE_ANOTHER_COMMAND));
        }
        match &self.txn {
            Some(open) if open.session == session => {
                return Err(KernelError::new(codes::TXN_NESTED, "", "txn already open"));
            }
            Some(_) => {
                return Err(KernelError::new(
                    codes::LIMIT_EXCEEDED,
                    "",
                    "another session holds the explicit txn of this database",
                ));
            }
            None => {}
        }
        let scratch = self.state.clone();
        let base_seq = self.state.write_seq;
        self.txn = Some(OpenTxn {
            session,
            scratch,
            records: Vec::new(),
            base_seq,
            joined: Vec::new(),
        });
        self.metrics.count(OpKind::TxnBegin, Outcome::Committed);
        Ok(())
    }

    /// Commit the explicit txn: one journal txn, one LSN range (SPEC-02 §5).
    pub fn commit_txn(&mut self, session: u64) -> Result<TxnLsns, KernelError> {
        self.owner_or_internal()?;
        let committed = self.commit_txn_inner(session);
        self.metrics.count(
            OpKind::TxnCommit,
            if committed.is_ok() {
                Outcome::Committed
            } else {
                Outcome::Refused
            },
        );
        committed
    }

    fn commit_txn_inner(&mut self, session: u64) -> Result<TxnLsns, KernelError> {
        self.check_healthy()?;
        // A failed txn stays ended until it is ended by name (DEC-53): a
        // commit of it commits nothing, and ends it.
        if let Some(failed) = self.txns_ended.remove(&session) {
            return Err(ended_refusal(&failed, NOTHING_WAS_COMMITTED));
        }
        let open = self.take_txn(session)?;
        if self.state.write_seq != open.base_seq {
            // Nothing applied, nothing journaled: what joined it is rolled back.
            for kind in open.joined {
                self.metrics.count(kind, Outcome::RolledBack);
            }
            return Err(KernelError::new(
                codes::ORDER_CONFLICT,
                "retry the txn — another writer changed the database since BEGIN",
                "the live state moved under the explicit txn; nothing applied",
            ));
        }
        let joined = open.joined;
        self.commit_unit(open.records)
            .inspect(|_: &TxnLsns| {
                for kind in joined {
                    self.metrics.count(kind, Outcome::Committed);
                }
            })
            .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))
    }

    /// Roll back: drop the scratch. Nothing was journaled, nothing applied —
    /// and what joined the txn is counted as rolled back.
    pub fn rollback_txn(&mut self, session: u64) -> Result<(), KernelError> {
        self.owner_or_internal()?;
        self.check_healthy()?;
        // A failed txn stays ended until it is ended by name (DEC-53): the
        // rollback is acknowledged — nothing was applied — and ends it.
        if self.txns_ended.remove(&session).is_some() {
            self.metrics.count(OpKind::TxnRollback, Outcome::Committed);
            return Ok(());
        }
        match self.take_txn(session).map(|open| open.joined) {
            Ok(joined) => {
                for kind in joined {
                    self.metrics.count(kind, Outcome::RolledBack);
                }
                self.metrics.count(OpKind::TxnRollback, Outcome::Committed);
                Ok(())
            }
            Err(err) => {
                self.metrics.count(OpKind::TxnRollback, Outcome::Refused);
                Err(err)
            }
        }
    }

    /// Refuse a unit holding a record the journal cannot admit — BEFORE any
    /// byte is written, so nothing partial reaches the journal.
    fn check_record_sizes(&self, records: &[Record]) -> Result<(), KernelError> {
        let max = self.journal.max_record_bytes();
        for rec in records {
            let len = lattice_storage::journal::RECORD_OVERHEAD_BYTES + rec.encode().len() as u64;
            if len > max {
                return Err(KernelError::new(
                    codes::LIMIT_EXCEEDED,
                    "split the batch into smaller commands",
                    format!("a record of {len} bytes exceeds the journal record limit {max}"),
                ));
            }
        }
        Ok(())
    }

    /// A command of `session` failed before the kernel read it — a frame
    /// the host could not decode. If the session's explicit txn is open, it
    /// ends and stays ended exactly as after a refusal the kernel made
    /// itself (DEC-53); nothing when no txn of that session is open.
    pub fn fail_txn(&mut self, session: u64, what: &str) -> Result<(), KernelError> {
        self.owner_or_internal()?;
        if self.in_txn(session) {
            self.end_failed_txn(session, what.to_string());
        }
        Ok(())
    }

    /// End the open txn of `session` and keep it ended (DEC-53). A command
    /// that never joins a txn is refused with its scratch still in place:
    /// that scratch goes here, counted as rolled back; every other refusal
    /// dropped it already.
    fn end_failed_txn(&mut self, session: u64, what: String) {
        if self.in_txn(session)
            && let Some(open) = self.txn.take()
        {
            for kind in open.joined {
                self.metrics.count(kind, Outcome::RolledBack);
            }
        }
        self.txns_ended.insert(session, what);
    }

    fn take_txn(&mut self, session: u64) -> Result<OpenTxn, KernelError> {
        match self.txn.take() {
            Some(open) if open.session == session => Ok(open),
            Some(other) => {
                let err = KernelError::new(
                    codes::LIMIT_EXCEEDED,
                    "",
                    "another session holds the explicit txn of this database",
                );
                self.txn = Some(other);
                Err(err)
            }
            None => Err(KernelError::new(codes::NO_OPEN_TXN, "", "no open txn")),
        }
    }

    /// Journal → apply → quiesce → publish → sync. The sequencing point.
    fn commit_unit(&mut self, records: Vec<Record>) -> Result<TxnLsns, TxError> {
        let encoded: Vec<(RecordKind, Vec<u8>)> =
            records.iter().map(|r| (r.kind(), r.encode())).collect();
        let frames: Vec<(RecordKind, &[u8])> = encoded
            .iter()
            .map(|(kind, payload)| (*kind, payload.as_slice()))
            .collect();
        self.state.begin_unit(&records);
        // The txn id is the LSN of its BEGIN frame: unique, monotone,
        // deterministic — no separate id space to persist.
        let txn_id = self.journal.next_lsn();
        let appended_before = self.journal.appended_bytes();
        let lsns = self.journal.write_txn(txn_id, &frames)?;
        let appended = self.journal.appended_bytes() - appended_before;
        self.journal_since_checkpoint += appended;
        self.metrics.unit_committed(
            lsns.first,
            lsns.last,
            records.len(),
            appended,
            (self.options.clock)(),
        );
        let rebuilds = self.state.indices().rebuilds();
        let applied = apply_unit(&mut self.state, &records, &lsns.records);
        // The unit's own propagation: the state's steps are cumulative, the
        // metrics take what this unit added.
        let workload = self.state.workload();
        self.metrics.quiesced(
            workload.depth_last,
            workload
                .steps
                .saturating_sub(self.propagation_steps_counted) as usize,
        );
        self.propagation_steps_counted = workload.steps;
        let due_timers = match applied {
            Ok(due_timers) => due_timers,
            Err(e) => return Err(self.poison(e)),
        };
        let mut advanced_to = None;
        for (rec, lsn) in records.iter().zip(&lsns.records) {
            if let RecordData::AdvanceTime { to_us } = &rec.data {
                self.advance_times.push((*lsn, *to_us));
                advanced_to = Some(*to_us);
            }
        }
        if self.state.indices().rebuilds() > rebuilds {
            self.log_index_rebuild("schema_txn");
        }
        if let Err(e) = self.publish(lsns.last) {
            return Err(self.poison(e));
        }
        if unit_changes_state(&records, due_timers) {
            self.state.write_seq += 1;
        } else if let Some(to_us) = advanced_to
            && let Some(open) = self.txn.as_mut()
            && open.records.is_empty()
        {
            open.scratch.restore_logical_us(to_us);
        }
        self.checkpoint_if_due();
        Ok(lsns)
    }

    /// Every rebuild of the live views is one event (SGT-12.2): an IndexDef
    /// is derived state, and a consumer can see it being re-derived — at
    /// open the count rides on `kernel.opened`.
    fn log_index_rebuild(&self, reason: &'static str) {
        tracing::info!(
            target: "latticedb::kernel",
            event = "kernel.index_rebuilt",
            database_id = self.database_id,
            reason,
            views = self.state.indices().views().len(),
            entries = self.state.indices().entries()
        );
    }

    fn publish(&mut self, lsn: u64) -> Result<(), TxError> {
        for event in self.state.take_events() {
            if self.events.len() >= self.options.limits.watch_buffer_events {
                self.events.pop_front();
                self.events_dropped += 1;
            }
            self.events.push_back(WatchEvent { lsn, event });
        }
        Ok(self.journal.sync()?)
    }

    fn check_healthy(&self) -> Result<(), KernelError> {
        match &self.poisoned {
            None => Ok(()),
            Some(reason) => Err(KernelError::new(
                codes::INTERNAL,
                "the kernel stopped to protect the journal — reopen the database",
                reason.clone(),
            )),
        }
    }

    /// A storage fault during a read: the database may be damaged — record
    /// it (the kernel stops serving) and surface it.
    fn fatal(&mut self, e: TxError) -> KernelError {
        let e = self.poison(e);
        KernelError::new(codes::INTERNAL, "", e.to_string())
    }

    /// A post-sequencing failure: record it and hand it back.
    fn poison(&mut self, e: TxError) -> TxError {
        self.metrics.unit_failed();
        if self.poisoned.is_none() {
            tracing::error!(
                target: "latticedb::kernel",
                event = "kernel.poisoned",
                database_id = self.database_id,
                reason = %e
            );
            self.poisoned = Some(e.to_string());
        }
        e
    }

    fn propagate_fatal(&mut self, result: Result<(), TxError>) -> Result<(), KernelError> {
        match result {
            Ok(()) => Ok(()),
            Err(e) => {
                let e = self.poison(e);
                Err(KernelError::new(codes::INTERNAL, "", e.to_string()))
            }
        }
    }

    // -- read path -------------------------------------------------------------

    /// Column index from the MANIFEST's parts (one part per column).
    fn seed_columns(&mut self, parts: Vec<(u64, Part)>) -> Result<(), TxError> {
        for (id, part) in parts {
            let column = (part.graph.0, part.attr.0);
            if self.columns.contains_key(&column) {
                return Err(invariant(format!(
                    "column ({}, {}) has two live parts",
                    column.0, column.1
                )));
            }
            self.columns.insert(column, id);
            self.parts.insert(id, part);
        }
        Ok(())
    }

    /// Make sure the column's part is parsed and cached.
    fn ensure_column(&mut self, graph: u16, attr: AttrId) -> Result<(), TxError> {
        let Some(id) = self.columns.get(&(graph, attr.0)).copied() else {
            return Ok(());
        };
        if !self.parts.contains_key(&id) {
            let bytes = std::fs::read(part_path(&self.dir, id))
                .map_err(|e| storage(format!("part {id}: {e}")))?;
            let part = Part::from_bytes(&bytes)?;
            self.parts.insert(id, part);
        }
        Ok(())
    }

    /// The engine state as of `epoch` (a COMMIT LSN), rebuilt read-only from
    /// the retained snapshot + parts + journal prefix. WPT-8.2: the live
    /// state is untouched.
    fn state_at(&mut self, epoch: u64) -> Result<(EngineState, u64), KernelError> {
        let current = self.last_lsn();
        if epoch > current {
            return Err(KernelError::new(
                codes::INVALID_KEY,
                format!("at_epoch must be ≤ {current}"),
                format!("epoch {epoch} is beyond the current epoch"),
            ));
        }
        let oldest = self.manifest.created_lsn;
        if epoch < oldest {
            return Err(KernelError::new(
                codes::NOT_FOUND,
                format!("oldest readable epoch is {oldest} (the retained snapshot)"),
                format!("epoch {epoch} predates the retained snapshot"),
            ));
        }
        match load(&self.dir, Some(epoch)) {
            // The marker is the last COMMIT at or below `epoch` — the state
            // as of the checkpoint when no txn lies in between.
            Ok(loaded) => Ok((loaded.state, loaded.epoch.max(oldest))),
            Err(e) => Err(self.fatal(e)),
        }
    }

    /// Execute one read. It sees exactly one committed epoch.
    /// The library-mode host reads as a trusted subject.
    pub fn read(&mut self, session: u64, read: &Read) -> Result<ReadReply, KernelError> {
        self.read_as(session, &Subject::trusted("host"), read)
    }

    /// A read as `subject` (SPEC-02 §12.18): a node the subject may not
    /// read is `FORBIDDEN` by name — never an empty answer; cursors,
    /// snapshots and watches are filtered to what it may read. A denied
    /// read is journaled like a denied command.
    pub fn read_as(
        &mut self,
        session: u64,
        subject: &Subject,
        read: &Read,
    ) -> Result<ReadReply, KernelError> {
        self.owner_or_internal()?;
        let kind = match read {
            Read::Snapshot { .. } => ReadKind::Snapshot,
            Read::NodeRead { .. } => ReadKind::NodeRead,
            Read::CursorOpen { .. } | Read::SharedCursorOpen { .. } => ReadKind::CursorOpen,
            Read::CursorFetch { .. } => ReadKind::CursorFetch,
            Read::CursorClose { .. } => ReadKind::CursorClose,
            Read::Blockers { .. } => ReadKind::Blockers,
            Read::History { .. } => ReadKind::History,
            Read::SchemaRead { .. } => ReadKind::SchemaRead,
        };
        let reply = self.read_as_inner(session, subject, read);
        self.metrics.count_read(
            kind,
            if reply.is_ok() {
                Outcome::Committed
            } else {
                Outcome::Refused
            },
        );
        reply
    }

    fn read_as_inner(
        &mut self,
        session: u64,
        subject: &Subject,
        read: &Read,
    ) -> Result<ReadReply, KernelError> {
        self.check_healthy()?;
        let readable = self.authorize_read(subject, read)?;
        let filtered = readable.as_ref().filter(|_| subject.grant_checked).cloned();
        let graphs = self.authorize_schema_read(subject, read)?;
        let graphs = graphs.filter(|_| subject.grant_checked);
        self.read_inner(session, read, filtered, graphs)
    }

    /// The graphs a `SCHEMA_READ` shows (SPEC-02 §12.27, §12.32): `None`
    /// for every graph, else the ones the subject holds a grant for.
    fn authorize_schema_read(
        &self,
        subject: &Subject,
        read: &Read,
    ) -> Result<Option<BTreeSet<Key>>, KernelError> {
        if !matches!(read, Read::SchemaRead { .. }) {
            return Ok(None);
        }
        let auth = crate::authz::Authorizer::new(&self.state);
        let graphs = auth.readable_graphs(subject);
        if graphs.as_ref().is_some_and(BTreeSet::is_empty) {
            return Err(KernelError::new(
                codes::FORBIDDEN,
                "the catalog is read by a subject with a grant",
                format!(
                    "subject `{}` holds no grant: an authenticated subject with no grant \
                     sees nothing of the catalog",
                    subject.id
                ),
            ));
        }
        Ok(graphs)
    }

    /// The read's authorization: what the subject may read (`None`: every
    /// node), or the refusal — journaled.
    fn authorize_read(
        &mut self,
        subject: &Subject,
        read: &Read,
    ) -> Result<Option<BTreeSet<u32>>, KernelError> {
        use crate::authz::{Authorizer, Resource};
        let (name, named): (&str, Vec<Resource>) = match read {
            Read::NodeRead { node } => ("NODE_READ", vec![Resource::Node(*node)]),
            Read::Blockers { node } => ("BLOCKERS", vec![Resource::Node(*node)]),
            Read::History { node, .. } => ("HISTORY", vec![Resource::Node(*node)]),
            Read::Snapshot { graph, subtree, .. } => (
                "SNAPSHOT",
                graph
                    .as_ref()
                    .map(|g| Resource::Graph(g.clone()))
                    .into_iter()
                    .chain(subtree.map(Resource::Node))
                    .collect(),
            ),
            Read::CursorOpen { selector, .. } => ("CURSOR_OPEN", named_of(selector)),
            Read::SharedCursorOpen { scope, .. } => ("SHARED_CURSOR_OPEN", {
                match scope {
                    KeyScope::Node(n) => vec![Resource::Node(*n)],
                    KeyScope::Subtree(n) => vec![Resource::Node(*n)],
                    KeyScope::KeyType => Vec::new(),
                }
            }),
            // The cursor belongs to the session that opened it, as checked.
            Read::CursorFetch { .. } | Read::CursorClose { .. } => return Ok(None),
            // The catalog names no node: what it shows is decided by the
            // subject's grants (`authorize_schema_read`).
            Read::SchemaRead { .. } => return Ok(None),
        };
        for resource in &named {
            self.require_readable(subject, name, resource)?;
        }
        let auth = Authorizer::new(&self.state);
        // The key-aligned cursor reads by key type across graphs; without a
        // named scope it cannot be filtered node by node.
        if matches!(
            read,
            Read::SharedCursorOpen {
                scope: KeyScope::KeyType,
                ..
            }
        ) && auth.readable_nodes(subject).is_some()
        {
            let err = KernelError::new(
                codes::FORBIDDEN,
                "the key-aligned cursor reads every node of the key type",
                format!(
                    "subject `{}` holds no graph or database grant to read; name a node or a subtree with --scope",
                    subject.id
                ),
            );
            let record = crate::authz::record(
                subject,
                false,
                &crate::authz::Checked {
                    command: "SHARED_CURSOR_OPEN",
                    scopes: vec!["read_subtree"],
                    targets: vec![String::from("the key type")],
                },
                Some("read_subtree"),
            );
            self.commit_unit(vec![record])
                .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))?;
            return Err(err);
        }
        Ok(auth.readable_nodes(subject))
    }

    /// One named resource a read needs: `FORBIDDEN` — by name, and
    /// journaled like every denied decision — unless a grant covers it.
    fn require_readable(
        &mut self,
        subject: &Subject,
        name: &'static str,
        resource: &crate::authz::Resource,
    ) -> Result<(), KernelError> {
        use crate::authz::Authorizer;
        use lattice_validate::RequiredScope;
        let auth = Authorizer::new(&self.state);
        if let Err(err) = auth.require(subject, RequiredScope::ReadSubtree, resource) {
            let record = crate::authz::record(
                subject,
                false,
                &crate::authz::Checked {
                    command: name,
                    scopes: vec!["read_subtree"],
                    targets: vec![resource.describe()],
                },
                Some("read_subtree"),
            );
            self.commit_unit(vec![record])
                .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))?;
            return Err(err);
        }
        Ok(())
    }

    /// May `subject` run an operator's verb on this database — `checkpoint`
    /// or `reindex` (SPEC-02 §12.54, DEC-44)? `administer` in the session's
    /// ceiling AND the catalog's grant at the database: the ceiling is not
    /// the right. A refusal is `FORBIDDEN`, naming the scope, and — as a
    /// denied read is — it is journaled: an `AUTHZ` record, a unit of its
    /// own. An allow writes nothing.
    pub fn authorize_admin(
        &mut self,
        subject: &Subject,
        verb: &'static str,
    ) -> Result<(), KernelError> {
        self.owner_or_internal()?;
        self.check_healthy()?;
        use crate::authz::Authorizer;
        use lattice_validate::RequiredScope;
        let auth = Authorizer::new(&self.state);
        if let Err(err) = auth.require(
            subject,
            RequiredScope::Administer,
            &crate::authz::Resource::Database,
        ) {
            let record = crate::authz::record(
                subject,
                false,
                &crate::authz::Checked {
                    command: verb,
                    scopes: vec!["administer"],
                    targets: vec![crate::authz::Resource::Database.describe()],
                },
                Some("administer"),
            );
            self.commit_unit(vec![record])
                .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))?;
            return Err(err);
        }
        Ok(())
    }

    /// How many open cursors are `session`'s — what STATUS reports for it.
    pub fn cursors_of(&self, session: u64) -> usize {
        self.cursors
            .values()
            .filter(|cursor| cursor.session == session)
            .count()
    }

    /// May `subject` watch the subtree rooted at `root` (SPEC-02 §12.18 b)?
    /// A root no grant covers is `FORBIDDEN`, naming the node and the
    /// scope — never an empty answer.
    pub fn authorize_watch(&mut self, subject: &Subject, root: NodeId) -> Result<(), KernelError> {
        self.owner_or_internal()?;
        self.check_healthy()?;
        self.require_readable(subject, "WATCH_SUB", &crate::authz::Resource::Node(root))
    }

    fn read_inner(
        &mut self,
        session: u64,
        read: &Read,
        readable: Option<BTreeSet<u32>>,
        readable_graphs: Option<BTreeSet<Key>>,
    ) -> Result<ReadReply, KernelError> {
        match read {
            Read::Snapshot {
                graph,
                subtree,
                at_epoch,
            } => {
                let mut view = match at_epoch {
                    Some(epoch) => {
                        let (state, marker) = self.state_at(*epoch)?;
                        graph_view(&state, marker, graph.as_ref(), *subtree)?
                    }
                    None => graph_view(
                        self.read_state(session),
                        self.last_lsn(),
                        graph.as_ref(),
                        *subtree,
                    )?,
                };
                if let Some(readable) = &readable {
                    view.nodes.retain(|row| readable.contains(&row.node));
                    view.edges
                        .retain(|row| readable.contains(&row.src) && readable.contains(&row.dst));
                    view.scalars.retain(|row| readable.contains(&row.node));
                    // The cell counts are the nodes' as much as their rows.
                    view.vectors.retain(|(node, _), _| readable.contains(node));
                    let shown: BTreeSet<u16> = view.nodes.iter().map(|row| row.graph).collect();
                    view.graphs.retain(|id, _| shown.contains(id));
                }
                Ok(ReadReply::Snapshot(view))
            }
            Read::NodeRead { node } => Ok(ReadReply::Node(node_view(
                self.read_state(session),
                *node,
                self.options.limits.node_read_preview_cells,
            )?)),
            Read::CursorOpen {
                attr,
                selector,
                filter,
                kernel,
            } => self
                .cursor_open_scoped(session, attr, selector, filter, *kernel, readable.clone())
                .map(ReadReply::Cursor),
            Read::SharedCursorOpen {
                key_type,
                attrs,
                scope,
                filter,
            } => self
                .shared_cursor_open(session, key_type, attrs, *scope, filter)
                .map(ReadReply::Cursor),
            Read::CursorFetch { cursor, budget } => {
                Ok(match self.cursor_fetch(session, *cursor, *budget)? {
                    Fetched::Column(batch) => ReadReply::Batch(batch),
                    Fetched::Aligned(batch) => ReadReply::AlignedBatch(batch),
                })
            }
            Read::CursorClose { cursor } => self
                .cursor_close(session, *cursor)
                .map(|()| ReadReply::Closed),
            Read::Blockers { node } => Ok(ReadReply::Blockers(blockers_of(
                self.read_state(session),
                *node,
            )?)),
            Read::History { node, range } => match self.history(*node, *range) {
                Ok(events) => Ok(ReadReply::History(events)),
                Err(e) => Err(self.fatal(e)),
            },
            Read::SchemaRead { at_epoch } => {
                // As of one epoch — the live one, or the one `at_epoch`
                // names; the tables are narrowed to the readable graphs.
                if let Some(epoch) = at_epoch {
                    let (state, marker) = self.state_at(*epoch)?;
                    return schema_view(&state, marker, readable_graphs.as_ref());
                }
                let epoch = self.last_lsn();
                let state = self.read_state(session);
                schema_view(state, epoch, readable_graphs.as_ref())
            }
        }
    }

    /// The cursors a session leaves open go with it (§8: the server owns
    /// their life). How many went.
    pub fn forget_cursors(&mut self, session: u64) -> usize {
        let before = self.cursors.len();
        self.cursors.retain(|_, cursor| cursor.session != session);
        before - self.cursors.len()
    }

    /// Sweep every cursor idle past its TTL, whatever session opened it
    /// (§8: "idle cursor TTL 60 s, server-side GC"). How many went.
    pub fn gc_cursors(&mut self) -> usize {
        let now = (self.options.clock)();
        let before = self.cursors.len();
        self.cursors.retain(|_, cursor| {
            now.saturating_sub(cursor.last_touch_us) <= self.options.cursor_idle_ttl_us
        });
        before - self.cursors.len()
    }

    /// [`Kernel::cursor_open`] for a grant-checked subject: the cursor's
    /// node set is the selector's ∩ what the subject may read.
    fn cursor_open_scoped(
        &mut self,
        session: u64,
        attr: &Key,
        selector: &Selector,
        filter: &CursorFilter,
        kernel: Option<CursorKernel>,
        readable: Option<BTreeSet<u32>>,
    ) -> Result<u64, KernelError> {
        let Some(readable) = readable else {
            return self.cursor_open(session, attr, selector, filter, kernel);
        };
        match selector {
            Selector::Subtree(root) => {
                if !readable.contains(&root.0) {
                    return Err(KernelError::new(
                        codes::FORBIDDEN,
                        format!("subject may not read subtree {root}"),
                        "not covered by any read grant",
                    ));
                }
            }
            Selector::Graph(_) => {}
            _ => {}
        }
        let id = self.cursor_open(session, attr, selector, filter, kernel)?;
        if let Some(cursor) = self.cursors.get_mut(&id) {
            cursor.body.nodes = match cursor.body.nodes.take() {
                Some(nodes) => Some(nodes.intersection(&readable).cloned().collect()),
                None => Some(readable),
            };
        }
        Ok(id)
    }

    fn cursor_open(
        &mut self,
        session: u64,
        attr: &Key,
        selector: &Selector,
        filter: &CursorFilter,
        kernel: Option<CursorKernel>,
    ) -> Result<u64, KernelError> {
        self.gc_cursors();
        let (attr_id, mut schema) = column_schema(&self.state, attr)?;
        if let Some(kernel) = &kernel {
            check_kernel(&self.state, attr, kernel)?;
            schema.cell = schema.cell.folded(*kernel);
        }
        let elem = self
            .state
            .catalog()
            .attributes
            .get(attr)
            .and_then(|def| column_elem(&def.attr_type).ok());
        check_filter(&self.state, attr, filter)?;
        let nodes = self.select(selector)?;
        // Every graph that holds this column — in a part or in the tail.
        let mut graphs: BTreeSet<u16> = self
            .columns
            .keys()
            .filter(|(_, a)| *a == attr_id.0)
            .map(|(g, _)| *g)
            .collect();
        for (node, staged_attr) in self.state.staging().keys() {
            if *staged_attr == attr_id.0 {
                graphs.insert(self.state.arrays().graph_of(NodeId(*node)).0);
            }
        }
        let id = self.next_cursor_id;
        self.next_cursor_id += 1;
        let now = (self.options.clock)();
        self.cursors.insert(
            id,
            Cursor {
                session,
                body: CursorBody {
                    shape: Shape::Column,
                    kernel,
                    key_type: None,
                    columns: vec![schema],
                    attrs: vec![attr_id],
                    elems: vec![elem],
                    nodes,
                    filter: AlignedFilter {
                        k: filter.k,
                        values: filter.value.clone().map_or_else(BTreeMap::new, |range| {
                            BTreeMap::from([(attr.clone(), range)])
                        }),
                    },
                    column_filters: vec![filter.clone()],
                    streams: graphs
                        .into_iter()
                        .map(|graph| Stream {
                            col: 0,
                            graph,
                            position: None,
                        })
                        .collect(),
                    buffer: None,
                    done_through: None,
                },
                last_touch_us: now,
            },
        );
        Ok(id)
    }

    /// A selector's node set, counting how an index-kind selector was
    /// answered — from a declared IndexDef view, or by scan for want of one.
    fn select(&mut self, selector: &Selector) -> Result<Option<BTreeSet<u32>>, KernelError> {
        let indexed = matches!(
            selector,
            Selector::ByState { .. } | Selector::AttrPresence { .. } | Selector::SetPresence { .. }
        );
        match select_nodes_from(&self.state, selector)? {
            Selection::EveryLive => Ok(None),
            Selection::Index(set) => {
                if indexed {
                    self.index_stats.from_index += 1;
                }
                Ok(Some(set))
            }
            Selection::Scan(set) => {
                if indexed {
                    self.index_stats.by_scan += 1;
                }
                Ok(Some(set))
            }
        }
    }

    /// The cursor if `session` may use it and it is not idle-expired; it is
    /// taken out of the table for the duration of the call.
    fn take_cursor(&mut self, session: u64, id: u64) -> Result<Cursor, KernelError> {
        let now = (self.options.clock)();
        let Some(cursor) = self.cursors.remove(&id) else {
            return Err(KernelError::new(
                codes::NOT_FOUND,
                format!(
                    "open cursors: {:?}",
                    self.cursors.keys().collect::<Vec<_>>()
                ),
                format!("cursor {id} is not open"),
            ));
        };
        if cursor.session != session {
            self.cursors.insert(id, cursor);
            return Err(KernelError::new(
                codes::NOT_FOUND,
                "",
                format!("cursor {id} belongs to another session"),
            ));
        }
        let idle = now.saturating_sub(cursor.last_touch_us);
        if idle > self.options.cursor_idle_ttl_us {
            // Expired: it stays gone.
            return Err(KernelError::new(
                codes::NOT_FOUND,
                "cursors expire after their idle ttl — reopen and page again",
                format!(
                    "cursor {id} expired after {idle} µs idle (ttl {} µs)",
                    self.options.cursor_idle_ttl_us
                ),
            ));
        }
        Ok(cursor)
    }

    fn cursor_fetch(
        &mut self,
        session: u64,
        id: u64,
        budget: Budget,
    ) -> Result<Fetched, KernelError> {
        if budget.rows == 0 {
            return Err(KernelError::new(
                codes::INVALID_KEY,
                "budget.rows must be at least 1",
                "CURSOR_FETCH without a row budget",
            ));
        }
        let mut cursor = self.take_cursor(session, id)?;
        // A kernel cursor's fold may refuse (a sum that does not fit): that
        // is not a storage fault — the cursor stays usable and the kernel
        // stays healthy.
        let outcome: Result<Fetched, CursorFault> = match cursor.body.kernel {
            Some(kernel) => self
                .stream_kernel(&mut cursor.body, kernel, budget)
                .map(Fetched::Column),
            None => self
                .stream_aligned(&mut cursor.body, budget)
                .and_then(|(rows, remaining)| match cursor.body.shape {
                    Shape::Column => {
                        column_batch(&cursor.body, rows, remaining).map(Fetched::Column)
                    }
                    Shape::Aligned => {
                        aligned_batch(&cursor.body, rows, remaining).map(Fetched::Aligned)
                    }
                })
                .map_err(CursorFault::Storage),
        };
        let outcome = match outcome {
            Ok(fetched) => Ok(fetched),
            Err(CursorFault::Refused(e)) => {
                cursor.last_touch_us = (self.options.clock)();
                self.cursors.insert(id, cursor);
                return Err(e);
            }
            Err(CursorFault::Storage(e)) => Err(e),
        };
        cursor.last_touch_us = (self.options.clock)();
        self.cursors.insert(id, cursor);
        match outcome {
            Ok(fetched) => Ok(fetched),
            Err(e) => Err(self.fatal(e)),
        }
    }

    /// Open the key-aligned cursor (SPEC-02 §12.12; `docs/MODEL.md` §5): the
    /// cells of several vector attributes that share a node key, per node
    /// aligned on `k`. One reader per (column, graph); merged per node.
    fn shared_cursor_open(
        &mut self,
        session: u64,
        key_type: &Key,
        attrs: &Option<Vec<Key>>,
        scope: KeyScope,
        filter: &AlignedFilter,
    ) -> Result<u64, KernelError> {
        let plan = plan_shared(&self.state, key_type, attrs, scope, filter)?;
        let mut columns = Vec::with_capacity(plan.columns.len());
        let mut attrs = Vec::with_capacity(plan.columns.len());
        let mut elems = Vec::with_capacity(plan.columns.len());
        let mut streams = Vec::new();
        for attr in &plan.columns {
            let (id, schema) = column_schema(&self.state, attr)?;
            let elem = self
                .state
                .catalog()
                .attributes
                .get(attr)
                .and_then(|def| column_elem(&def.attr_type).ok());
            // Every graph that holds this column — in a part or in the tail.
            let mut graphs: BTreeSet<u16> = self
                .columns
                .keys()
                .filter(|(_, a)| *a == id.0)
                .map(|(g, _)| *g)
                .collect();
            for (node, staged_attr) in self.state.staging().keys() {
                if *staged_attr == id.0 {
                    graphs.insert(self.state.arrays().graph_of(NodeId(*node)).0);
                }
            }
            for graph in graphs {
                streams.push(Stream {
                    col: attrs.len(),
                    graph,
                    position: None,
                });
            }
            columns.push(schema);
            attrs.push(id);
            elems.push(elem);
        }
        let id = self.next_cursor_id;
        self.next_cursor_id += 1;
        let now = (self.options.clock)();
        self.cursors.insert(
            id,
            Cursor {
                session,
                body: CursorBody {
                    shape: Shape::Aligned,
                    key_type: Some(key_type.clone()),
                    columns,
                    attrs,
                    elems,
                    nodes: Some(plan.nodes),
                    filter: filter.clone(),
                    column_filters: plan.column_filters,
                    streams,
                    buffer: None,
                    done_through: None,
                    kernel: None,
                },
                last_touch_us: now,
            },
        );
        Ok(id)
    }

    /// Advance a cursor to the next node that yields rows and buffer that
    /// node's cells of every column — each run decoded ONCE per cursor,
    /// whatever the page size.
    ///
    /// ONE LAZY READER PER STREAM. Every reader CONTINUES from the position
    /// the last fetch left: it is re-attached to the live part and the
    /// staging tail in O(1) + O(log n) and never re-reads the column from
    /// its start. Only a stream without a usable position seeks — a fresh
    /// one, or one whose part a checkpoint replaced — and it seeks by binary
    /// search on the run directory and by key on the staging map. When this
    /// returns, each stream's position is back in the cursor.
    fn next_aligned_node(&mut self, cursor: &mut CursorBody) -> Result<bool, TxError> {
        for stream in &cursor.streams {
            self.ensure_column(stream.graph, cursor.attrs[stream.col])?;
        }
        let after = cursor.done_through.map(|node| node.saturating_add(1));
        let staging = self.state.staging();
        let arrays = self.state.arrays();
        let (mut seeks, mut resumes) = (0u64, 0u64);
        let mut readers: Vec<ColumnReader<'_>> = cursor
            .streams
            .iter()
            .map(|stream| {
                let attr = cursor.attrs[stream.col];
                let part = self
                    .columns
                    .get(&(stream.graph, attr.0))
                    .and_then(|id| self.parts.get(id).map(|part| (*id, part)));
                if stream
                    .position
                    .is_some_and(|position| position.continues_in(part.map(|(id, _)| id)))
                {
                    resumes += 1;
                } else {
                    seeks += 1;
                }
                ColumnReader::open(
                    StreamSpec {
                        attr,
                        graph: stream.graph,
                        elem: cursor.elems[stream.col].clone(),
                    },
                    part,
                    staging,
                    arrays,
                    stream.position,
                    after,
                )
            })
            .collect();
        let found = Self::advance_aligned(arrays, cursor, &mut readers)?;
        drop(readers);
        self.reader_seeks += seeks;
        self.reader_resumes += resumes;
        Ok(found)
    }

    /// The walk of [`Kernel::next_aligned_node`]: pull the least node among
    /// the readers — every reader is node-ascending, so it is the next in
    /// ONE `(node_id, k)` sequence across every graph — and buffer its cells.
    /// The value-filtered columns are read first: a node where one of them
    /// has no matching cell has no row, and the other columns' runs are left
    /// undecoded. `Ok(false)`: every stream is exhausted.
    fn advance_aligned(
        arrays: &GraphArrays,
        cursor: &mut CursorBody,
        readers: &mut Vec<ColumnReader<'_>>,
    ) -> Result<bool, TxError> {
        loop {
            let next = readers.iter().filter_map(ColumnReader::peek_node).min();
            let Some(node) = next else {
                break;
            };
            // Staged cells arrive even when a part run was skipped: liveness
            // and selection hold for them too.
            let admit = arrays.is_alive(NodeId(node))
                && cursor.nodes.as_ref().is_none_or(|set| set.contains(&node));
            let mut cols: Vec<Option<crate::read::RunCells>> = vec![None; cursor.attrs.len()];
            // Phase 1 — the value-filtered columns decide whether the node
            // has a row at all.
            let mut has_row = admit;
            for (i, reader) in readers.iter_mut().enumerate() {
                let (col, _) = (cursor.streams[i].col, cursor.streams[i].graph);
                let Some(range) = cursor.column_filters[col].value.clone() else {
                    continue;
                };
                if reader.peek_node() != Some(node) {
                    continue;
                }
                let column_filter = CursorFilter {
                    k: cursor.filter.k,
                    value: Some(range),
                };
                let decode = has_row;
                let (_, cells) = reader
                    .next_run(|part, idx| !decode || run_excluded(part, idx, &column_filter))?
                    .ok_or_else(|| invariant("a peeked run vanished"))?;
                if decode {
                    if cells.iter().any(|(k, _, v)| admits(&column_filter, *k, v)) {
                        cols[col] = Some(cells);
                    } else {
                        has_row = false;
                    }
                }
            }
            // Phase 2 — the remaining columns, only for a node that has a
            // row; runs outside the key range are left undecoded.
            for (i, reader) in readers.iter_mut().enumerate() {
                let col = cursor.streams[i].col;
                if cursor.column_filters[col].value.is_some() {
                    continue;
                }
                if reader.peek_node() != Some(node) {
                    continue;
                }
                let column_filter = cursor.column_filters[col].clone();
                let (_, cells) = reader
                    .next_run(|part, idx| !has_row || run_excluded(part, idx, &column_filter))?
                    .ok_or_else(|| invariant("a peeked run vanished"))?;
                if has_row {
                    cols[col] = Some(cells);
                }
            }
            // Streams that ran dry leave the cursor.
            let mut i = 0;
            while i < readers.len() {
                if readers[i].peek_node().is_none() {
                    readers.remove(i);
                    cursor.streams.remove(i);
                } else {
                    i += 1;
                }
            }
            if !has_row {
                continue;
            }
            let mut ks: BTreeSet<u64> = BTreeSet::new();
            for cells in cols.iter().flatten() {
                ks.extend(cells.iter().map(|(k, _, _)| *k));
            }
            if ks.is_empty() {
                continue;
            }
            for (stream, reader) in cursor.streams.iter_mut().zip(readers.iter()) {
                stream.position = Some(reader.position());
            }
            cursor.buffer = Some(AlignedBuffer {
                node,
                cols,
                ks: ks.into_iter().collect(),
                pos: 0,
            });
            return Ok(true);
        }
        cursor.streams.clear();
        Ok(false)
    }

    /// Pull the next rows out of a cursor: ONE `(node_id, k)` sequence over
    /// every node in scope — `(rows, more are waiting)`.
    /// A kernel cursor's page (SPEC-02 §12.14): whole nodes, one at a time,
    /// each folded to its result rows — never more than one node's cells in
    /// memory, whatever the vector. Stops when the row budget is reached, and
    /// says `remaining` exactly: only when a further node is really there.
    fn stream_kernel(
        &mut self,
        cursor: &mut CursorBody,
        kernel: CursorKernel,
        budget: Budget,
    ) -> Result<Batch, CursorFault> {
        let attr = cursor.attrs[0];
        let mut rows: Vec<CellRow> = Vec::new();
        let mut remaining = false;
        loop {
            // The next node, loaded before the budget is judged — so the
            // answer about "more" is the reader's, not a guess.
            if cursor.buffer.is_none() && !self.next_aligned_node(cursor)? {
                break;
            }
            if rows.len() >= budget.rows {
                remaining = true;
                break;
            }
            let (node_rows, _) = self.stream_aligned(
                cursor,
                Budget {
                    rows: usize::MAX,
                    bytes: usize::MAX,
                },
            )?;
            rows.extend(fold_kernel(kernel, attr, node_rows)?);
        }
        Ok(Batch {
            schema: cursor.columns[0].clone(),
            rows,
            remaining,
        })
    }

    fn stream_aligned(
        &mut self,
        cursor: &mut CursorBody,
        budget: Budget,
    ) -> Result<(Vec<AlignedRow>, bool), TxError> {
        let mut rows: Vec<AlignedRow> = Vec::new();
        let mut bytes = 0usize;
        let mut remaining = false;
        'fill: loop {
            if cursor.buffer.is_none() && !self.next_aligned_node(cursor)? {
                break;
            }
            let mut drained: Option<u32> = None;
            if let Some(buffer) = cursor.buffer.as_mut() {
                let node = buffer.node;
                while let Some(&k) = buffer.ks.get(buffer.pos) {
                    let Some(cells) = aligned_row(buffer, k, &cursor.filter, &cursor.columns)
                    else {
                        buffer.pos += 1;
                        continue;
                    };
                    let size = aligned_row_bytes(&cells);
                    let over = rows.len() >= budget.rows
                        || (!rows.is_empty() && bytes + size > budget.bytes);
                    if over {
                        remaining = true;
                        break 'fill;
                    }
                    buffer.pos += 1;
                    bytes += size;
                    rows.push(AlignedRow { node, k, cells });
                }
                if buffer.pos >= buffer.ks.len() {
                    drained = Some(node);
                }
            }
            if let Some(node) = drained {
                cursor.done_through = Some(node);
                cursor.buffer = None;
                // A kernel folds one whole node at a time: stop at its end.
                if cursor.kernel.is_some() {
                    break 'fill;
                }
            }
        }
        Ok((rows, remaining))
    }

    /// How many column readers were opened since open: `(seeks, resumes)`. A
    /// seek is a stream's first read, or its re-read after a checkpoint
    /// replaced its part; a resume continues a stream where its previous
    /// reader stopped — the only kind a paged drain should produce.
    pub fn cursor_reader_stats(&self) -> (u64, u64) {
        (self.reader_seeks, self.reader_resumes)
    }

    /// How index-kind selectors (`by_state`, `attr_presence`,
    /// `set_presence`) were answered since open: from a declared IndexDef
    /// view, or by scan for want of one.
    pub fn index_stats(&self) -> IndexStats {
        self.index_stats
    }

    /// Full IndexDef rebuilds since this state was built: at open, after
    /// every schema txn, and on request.
    pub fn index_rebuilds(&self) -> u64 {
        self.state.indices().rebuilds()
    }

    /// Rebuild every declared IndexDef view from the state — the operator's
    /// re-index. No selector's answer changes: a view is only ever a
    /// materialization of the scan.
    pub fn rebuild_indices(&mut self) -> Result<(), KernelError> {
        self.owner_or_internal()?;
        self.check_healthy()?;
        match self.state.rebuild_indices() {
            Ok(()) => {
                self.log_index_rebuild("explicit");
                Ok(())
            }
            Err(e) => Err(self.fatal(e)),
        }
    }

    fn cursor_close(&mut self, session: u64, id: u64) -> Result<(), KernelError> {
        self.take_cursor(session, id)?;
        Ok(())
    }

    /// The node's journal-derived history: every decoded record that names
    /// it, ascending by LSN, optionally inside an LSN range.
    fn history(
        &self,
        node: NodeId,
        range: Option<(u64, u64)>,
    ) -> Result<Vec<HistoryEvent>, TxError> {
        let mut decoded: Vec<(u64, Record)> = Vec::new();
        let mut failure: Option<TxError> = None;
        journal::recover(&journal_dir(&self.dir), |txn| {
            if failure.is_some() {
                return;
            }
            for rec in &txn.records {
                if rec.kind == RecordKind::Commit {
                    continue;
                }
                match Record::decode(rec.kind, &rec.payload) {
                    Ok(record) => decoded.push((rec.lsn, record)),
                    Err(e) => {
                        failure = Some(invariant(format!(
                            "journal record lsn {} ({:?}) does not decode: {e}",
                            rec.lsn, rec.kind
                        )))
                    }
                }
            }
        })?;
        if let Some(e) = failure {
            return Err(e);
        }
        if let Some((from, to)) = range {
            decoded.retain(|(lsn, _)| *lsn >= from && *lsn <= to);
        }
        Ok(history_events(node, &decoded, &|edge| {
            u32::try_from(edge)
                .ok()
                .and_then(|id| self.state.arrays().edge_slot(EdgeId(id)))
                .map(|r| (r.src.0, r.dst.0))
        }))
    }

    /// Runs decoded by the cached parts since open / last checkpoint — the
    /// zone-pushdown counter (SPEC-03 §4, SFT-4.3).
    pub fn parts_decoded_runs(&self) -> u64 {
        self.parts.values().map(Part::decoded_runs).sum()
    }

    /// `(graph, attr id) → part id` columns that currently live in a part.
    pub fn part_columns(&self) -> Vec<((u16, u16), u64)> {
        self.columns.iter().map(|(k, id)| (*k, *id)).collect()
    }

    /// Open cursor ids (tests, diagnostics).
    pub fn open_cursors(&self) -> Vec<u64> {
        self.cursors.keys().copied().collect()
    }

    // -- watches ---------------------------------------------------------------

    /// Events strictly after `after_lsn` (the caller pages by advancing its
    /// cursor to the last event's LSN), at most `max`, journal-ordered. Only
    /// the retained buffer is served.
    pub fn watch_events_since(&self, after_lsn: u64, max: usize) -> Vec<WatchEvent> {
        self.watch_events_since_as(after_lsn, max, &Subject::trusted("host"))
    }

    /// The watch feed as `subject` (SPEC-02 §9: filters are server-side):
    /// events of nodes it may not read are never delivered.
    pub fn watch_events_since_as(
        &self,
        after_lsn: u64,
        max: usize,
        subject: &Subject,
    ) -> Vec<WatchEvent> {
        let readable = crate::authz::Authorizer::new(&self.state).readable_nodes(subject);
        self.events
            .iter()
            .filter(|e| e.lsn > after_lsn)
            .filter(|e| {
                readable
                    .as_ref()
                    .is_none_or(|set| set.contains(&e.event.node.0))
            })
            .take(max)
            .cloned()
            .collect()
    }

    /// Events dropped from the buffer since open.
    pub fn watch_events_dropped(&self) -> u64 {
        self.events_dropped
    }

    /// The lowest LSN from which the watch buffer still holds EVERY event
    /// after it (§12.21's resume cache): the buffer starts empty at open —
    /// nothing at or before that LSN was ever held — and drops its oldest
    /// event when full, after which only the oldest held one's predecessor
    /// is a complete starting point. LSN gaps between units are not losses.
    pub fn watch_cache_floor(&self) -> u64 {
        if self.events_dropped > 0 {
            self.events
                .front()
                .map_or(self.events_open_lsn, |e| e.lsn.saturating_sub(1))
        } else {
            self.events_open_lsn
        }
    }

    /// Is `node` inside the composition subtree rooted at `root`?
    pub fn in_subtree(&self, node: NodeId, root: NodeId) -> bool {
        let arrays = self.state.arrays();
        let mut cur = node;
        while let Some(parent) = arrays.parent_of(cur) {
            if cur == root {
                return true;
            }
            cur = parent;
        }
        cur == root
    }
}

// -- recovery -------------------------------------------------------------------

struct Recovery {
    created_lsn: u64,
    /// GUARD params by edge id from `ADD_EDGE` records, minus `DEL_EDGE`ed ones.
    guards: BTreeMap<u64, GuardParams>,
    txns_replayed: usize,
    /// COMMIT LSN of the last txn applied.
    epoch: u64,
    /// Every `ADVANCE_TIME` at or before the read epoch as `(record lsn,
    /// to_us)` — before the checkpoint too: journal time lives in the
    /// journal, not in the snapshot (SPEC-03 §9.12, BACKLOG ED-15).
    times: Vec<(u64, u64)>,
}

impl Recovery {
    /// One committed journal txn. Before the checkpoint the snapshot already
    /// holds the effects — only GUARD params need remembering; from the
    /// checkpoint on, every record replays through the live apply.
    fn on_txn(
        &mut self,
        txn: &JournalTxn,
        state: &mut EngineState,
        upto_lsn: Option<u64>,
    ) -> Result<(), TxError> {
        let decoded = decode_txn(txn)?;
        // Past the read epoch a time-travel reader sees nothing.
        let beyond = upto_lsn.is_some_and(|upto| txn.last_lsn > upto);
        if !beyond {
            for (rec, lsn) in &decoded {
                if let RecordData::AdvanceTime { to_us } = &rec.data {
                    self.times.push((*lsn, *to_us));
                }
            }
        }
        for (rec, _) in &decoded {
            match &rec.data {
                RecordData::AddEdge {
                    edge,
                    guard: Some(guard),
                    ..
                } => {
                    self.guards.insert(*edge, guard.clone());
                }
                RecordData::DelEdge { edge } => {
                    self.guards.remove(edge);
                }
                _ => {}
            }
        }
        // A time-travel view stops at its epoch.
        if txn.last_lsn <= self.created_lsn || upto_lsn.is_some_and(|upto| txn.last_lsn > upto) {
            return Ok(());
        }
        let mut due_timers = 0usize;
        for (rec, lsn) in &decoded {
            due_timers += state.apply(rec, *lsn)?;
        }
        self.epoch = txn.last_lsn;
        state.quiesce()?;
        state.end_unit()?;
        // Recovery recomputes what live execution already published.
        let _ = state.take_events();
        if unit_changes_state(decoded.iter().map(|(rec, _)| rec), due_timers) {
            state.write_seq += 1;
        }
        self.txns_replayed += 1;
        Ok(())
    }
}

fn decode_txn(txn: &JournalTxn) -> Result<Vec<(Record, u64)>, TxError> {
    let mut out = Vec::with_capacity(txn.records.len());
    for rec in &txn.records {
        if rec.kind == RecordKind::Commit {
            continue;
        }
        let decoded = Record::decode(rec.kind, &rec.payload).map_err(|e| {
            invariant(format!(
                "journal record lsn {} ({:?}) does not decode: {e}",
                rec.lsn, rec.kind
            ))
        })?;
        out.push((decoded, rec.lsn));
    }
    Ok(out)
}

/// A live edge by its journal id: the id and its `aux` (GUARD param id).
fn live_edge_aux(state: &EngineState, edge: u64) -> Option<(EdgeId, u32)> {
    let index = u32::try_from(edge).ok()?;
    state
        .arrays()
        .edge(EdgeId(index))
        .filter(|r| r.alive)
        .map(|r| (EdgeId(index), r.aux))
}

/// Catalog + deprecation registries from the snapshot blob (op-log replay).
fn schema_from_snapshot(snap: &SnapshotData) -> Result<SchemaState, TxError> {
    let ops = opslog::decode_ops(&snap.catalog_ops)?;
    let mut state = opslog::replay_ops(&ops)?.0;
    state.catalog.schema_epoch = snap.schema_epoch;
    state.deprecations = opslog::decode_deprecations(&snap.catalog_deprecations)?;
    Ok(state)
}

/// Parts → cells. Parts store Timestamp / Duration / NodeRef columns as
/// `I64`: the attribute definition restores the logical type.
/// The MANIFEST's parts, parsed, and — for the writer — the ids of those
/// whose bytes did not verify (SPEC-03 §8: the writer rebuilds them from the
/// journal; a reader, `strict`, refuses).
#[allow(clippy::type_complexity)]
fn load_parts(
    dir: &Path,
    manifest: &Manifest,
    state: &mut EngineState,
    strict: bool,
) -> Result<(Vec<(u64, Part)>, Vec<u64>), TxError> {
    let mut parsed = Vec::with_capacity(manifest.parts.len());
    let mut damaged = Vec::new();
    for id in &manifest.parts {
        let bytes = match std::fs::read(part_path(dir, *id)) {
            Ok(bytes) => bytes,
            Err(e) if !strict => {
                tracing::warn!(
                    target: "latticedb::storage",
                    event = "storage.part_damaged",
                    part = id,
                    reason = %e
                );
                damaged.push(*id);
                continue;
            }
            Err(e) => return Err(storage(format!("part {id}: {e}"))),
        };
        let part = match Part::from_bytes(&bytes) {
            Ok(part) => part,
            Err(e) if !strict => {
                tracing::warn!(
                    target: "latticedb::storage",
                    event = "storage.part_damaged",
                    part = id,
                    reason = %e
                );
                damaged.push(*id);
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let attr_key = attr_key_of(state, part.attr).ok_or_else(|| {
            invariant(format!(
                "part {id} names attr id {}, not in this epoch",
                part.attr.0
            ))
        })?;
        let def = state
            .catalog()
            .attributes
            .get(&attr_key)
            .ok_or_else(|| invariant(format!("attribute `{attr_key}` is not declared")))?;
        // Record cells decode whole (a Bytes column of core-codec bytes);
        // every other column is re-typed from its element type.
        let elem = if matches!(def.attr_type, AttrType::Record(_)) {
            None
        } else {
            Some(column_elem(&def.attr_type).map_err(|_| {
                invariant(format!(
                    "part {id}: attribute `{attr_key}` has no column type"
                ))
            })?)
        };
        for cell in part.all_cells()? {
            let Some(value) = cell.value else {
                continue;
            };
            let value = match elem.as_ref() {
                Some(elem) => {
                    retype(elem, value).map_err(|e| invariant(format!("part {id}: {e}")))?
                }
                None => value,
            };
            state.load_cell(cell.node, part.attr, cell.k.0, value, cell.lsn.0)?;
        }
        parsed.push((*id, part));
    }
    Ok((parsed, damaged))
}

fn attr_key_of(state: &EngineState, attr: AttrId) -> Option<Key> {
    state
        .machine()
        .compiled_ref()
        .attr_ids
        .iter()
        .find(|(_, id)| **id == attr)
        .map(|(k, _)| k.clone())
}

/// Restore the logical type of an `I64`-column cell.
/// Restore the logical type of an `I64`-column cell (SPEC-03 §4: parts store
/// Timestamp / Duration / NodeRef as I64; the attribute declares which).
pub(crate) fn retype(elem: &ElemType, value: Value) -> Result<Value, TxError> {
    match (elem, value) {
        (ElemType::Scalar(ScalarType::Timestamp), Value::I64(x)) => Ok(Value::Timestamp(x)),
        (ElemType::Scalar(ScalarType::Duration), Value::I64(x)) => Ok(Value::Duration(x)),
        (ElemType::Scalar(ScalarType::NodeRef), Value::I64(x)) => match u32::try_from(x) {
            Ok(id) => Ok(Value::NodeRef(NodeId(id))),
            Err(_) => Err(invariant(format!(
                "node_ref value {x} does not fit a node id"
            ))),
        },
        (_, other) => Ok(other),
    }
}

/// The column's element type (vector element, or the scalar/enum itself).
/// Records have no column element: they ride a Bytes column of core-codec
/// bytes.
pub(crate) fn column_elem(ty: &AttrType) -> Result<ElemType, ()> {
    match ty {
        AttrType::Vector { elem } => Ok(elem.clone()),
        AttrType::Scalar(t) => Ok(ElemType::Scalar(*t)),
        AttrType::Enum(e) => Ok(ElemType::Enum(e.clone())),
        AttrType::Record(_) => Err(()),
    }
}

/// `(precision, scale)` of a decimal attribute, scalar or vector element.
fn decimal_params_of(ty: &AttrType) -> Option<(u8, u8)> {
    match column_elem(ty).ok()? {
        ElemType::Scalar(ScalarType::Decimal { precision, scale }) => Some((precision, scale)),
        _ => None,
    }
}

/// Holes in a node's key axis (row `k_skip`) force the explicit-k form:
/// dense encoding would renumber them.
fn sparse_of(cells: &[PartCell]) -> bool {
    cells
        .windows(2)
        .any(|w| w[0].node == w[1].node && w[1].k.0 != w[0].k.0 + 1)
}

/// The frame stage of the parts a checkpoint writes (SPEC-03 §9.14).
fn frame_policy(limits: &crate::KernelLimits) -> FramePolicy {
    FramePolicy::Zstd {
        min_bytes: limits.zstd_min_part_bytes,
        level: limits.zstd_level,
    }
}

/// One part per `(graph, attribute)`: every live cell of that column.
///
/// The chain (SPEC-03 §5, §9.14): an `AttributeDef` codec override pins the
/// whole chain — the named value codec and no frame; otherwise the default
/// value codec of the attribute's kind, and the frame stage from the host's
/// policy for every kind that has one (bool → bit-pack has none).
fn build_part(
    graph: u16,
    attr: u16,
    generation: u64,
    cells: &[PartCell],
    state: &EngineState,
    frame: FramePolicy,
) -> Result<PartImage, TxError> {
    let attr_key = attr_key_of(state, AttrId(attr))
        .ok_or_else(|| invariant(format!("attr id {attr} is not in this epoch")))?;
    let def = state
        .catalog()
        .attributes
        .get(&attr_key)
        .ok_or_else(|| invariant(format!("attribute `{attr_key}` is not declared")))?;
    let kind = column_kind(&def.attr_type)
        .ok_or_else(|| invariant(format!("attribute `{attr_key}` has no column kind")))?;
    let mode = if kind == ColumnKind::Record {
        PartValueType::Record
    } else {
        PartValueType::Typed(kind.column_type())
    };
    let (chain, frame) = match &def.codec_override {
        Some(name) => {
            let value = codec_by_name(name).ok_or_else(|| {
                storage(format!(
                    "attribute `{attr_key}` pins codec `{name}`, which the registry does not \
                     define (SPEC-03 §5)"
                ))
            })?;
            (CodecChain::pure(value), FramePolicy::None)
        }
        None => {
            let frame = if default_has_frame(kind) {
                frame
            } else {
                FramePolicy::None
            };
            (default_chain(kind), frame)
        }
    };
    let mut builder = PartBuilder::new(
        GraphId(graph),
        AttrId(attr),
        generation,
        mode,
        sparse_of(cells),
        chain,
    );
    builder.frame(frame);
    if let Some((precision, scale)) = decimal_params_of(&def.attr_type) {
        builder.decimal_params(precision, scale);
    }
    for cell in cells {
        builder.add(cell.clone());
    }
    Ok(builder.finish()?)
}

/// The column KIND of an attribute — what its default chain is chosen from
/// (SPEC-03 §5, §9.14). A Timestamp and a Duration are distinct kinds in one
/// storage column; a `node_ref` is a plain integer to the codec.
fn column_kind(ty: &AttrType) -> Option<ColumnKind> {
    Some(match ty {
        AttrType::Record(_) => ColumnKind::Record,
        _ => match column_elem(ty).ok()? {
            ElemType::Enum(_) => ColumnKind::Enum,
            ElemType::Scalar(t) => match t {
                ScalarType::Bool => ColumnKind::Bool,
                ScalarType::I64 | ScalarType::NodeRef => ColumnKind::Int,
                ScalarType::Timestamp => ColumnKind::Timestamp,
                ScalarType::Duration => ColumnKind::Duration,
                ScalarType::F64 => ColumnKind::F64,
                ScalarType::String => ColumnKind::Str,
                ScalarType::Bytes => ColumnKind::Bytes,
                ScalarType::Decimal { .. } => ColumnKind::Decimal,
            },
        },
    })
}

/// Can the part run be left UNdecoded? By key span (a dense run covers
/// `first_k ..< first_k + count`; a sparse run only bounds from below) and by
/// the zone maps. The node's staged cells are merged in regardless.
fn run_excluded(part: &Part, idx: usize, filter: &CursorFilter) -> bool {
    if let Some((lo, hi)) = filter.k
        && let Some((first_k, count)) = part.run_span(idx)
    {
        let last_k = first_k + u64::from(count.saturating_sub(1));
        if first_k > hi || (!part.sparse && last_k < lo) {
            return true;
        }
    }
    if let Some((lo, hi)) = &filter.value {
        return !part.run_admits_range(idx, lo, hi);
    }
    false
}

/// Order over comparable values (same variant); `None` when the two cannot
/// be compared.
fn value_cmp(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    Some(match (a, b) {
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::I64(x), Value::I64(y))
        | (Value::Timestamp(x), Value::Timestamp(y))
        | (Value::Duration(x), Value::Duration(y)) => x.cmp(y),
        (Value::F64(x), Value::F64(y)) => x.partial_cmp(y)?,
        (Value::Str(x), Value::Str(y)) => x.cmp(y),
        (Value::Bytes(x), Value::Bytes(y)) => x.cmp(y),
        (Value::Decimal(x), Value::Decimal(y)) => x.unscaled.cmp(&y.unscaled),
        (Value::Enum(x), Value::Enum(y)) => x.cmp(y),
        (Value::NodeRef(x), Value::NodeRef(y)) => x.cmp(y),
        _ => return None,
    })
}

/// Is `value` inside the inclusive range `[lo, hi]`?
fn value_in_range(value: &Value, lo: &Value, hi: &Value) -> bool {
    // Inclusive on both ends: `lo ≤ value` and `value ≤ hi`.
    let at_or_above_lo = value_cmp(lo, value).is_some_and(|o| o != std::cmp::Ordering::Greater);
    let at_or_below_hi = value_cmp(value, hi).is_some_and(|o| o != std::cmp::Ordering::Greater);
    at_or_above_lo && at_or_below_hi
}

/// Does a decoded cell pass the cursor's filters?
fn admits(filter: &CursorFilter, k: u64, value: &Value) -> bool {
    if let Some((lo, hi)) = filter.k
        && !(lo..=hi).contains(&k)
    {
        return false;
    }
    filter
        .value
        .as_ref()
        .is_none_or(|(lo, hi)| value_in_range(value, lo, hi))
}

/// What a key-aligned cursor reads, once its request is validated.
struct SharedPlan {
    /// The attributes, in the cursor's column order.
    columns: Vec<Key>,
    /// The nodes in scope.
    nodes: BTreeSet<u32>,
    /// Per column, what its readers push down.
    column_filters: Vec<CursorFilter>,
}

/// Validate a `shared_key` request against the state and resolve it
/// (SPEC-02 §12.12). Every refusal names what it found.
fn plan_shared(
    state: &EngineState,
    key_type: &Key,
    attrs: &Option<Vec<Key>>,
    scope: KeyScope,
    filter: &AlignedFilter,
) -> Result<SharedPlan, KernelError> {
    let catalog = state.catalog();
    let arrays = state.arrays();
    let machine = state.machine();
    let compiled = machine.compiled_ref();
    fn bad_key(hint: impl Into<String>, detail: String) -> KernelError {
        KernelError::new(codes::INVALID_KEY, hint, detail)
    }

    if !catalog.key_types.contains_key(key_type) {
        return Err(KernelError::new(
            codes::NOT_FOUND,
            KernelError::name_hint(
                "key type",
                catalog.key_types.keys().map(|k| k.as_str().to_string()),
            ),
            format!("key type `{key_type}` is not declared"),
        ));
    }
    // The type of a live node, by key.
    let type_of = |node: u32| {
        machine
            .node_type_key(arrays.type_of(NodeId(node)))
            .and_then(|type_key| catalog.node_types.get(type_key))
    };
    let declares = |node: u32| type_of(node).is_some_and(|nt| &nt.key_type == key_type);

    // `key_type` selects; the scope only narrows.
    let nodes: BTreeSet<u32> = match scope {
        KeyScope::KeyType => (0..arrays.len() as u32)
            .filter(|n| arrays.is_alive(NodeId(*n)) && declares(*n))
            .collect(),
        KeyScope::Subtree(root) => {
            if !arrays.is_alive(root) {
                return Err(KernelError::new(
                    codes::NOT_FOUND,
                    "node must exist",
                    format!("subtree root {root} not found"),
                ));
            }
            let mut set = BTreeSet::new();
            let mut stack = vec![root];
            while let Some(n) = stack.pop() {
                if declares(n.0) {
                    set.insert(n.0);
                }
                stack.extend(arrays.children_of(n));
            }
            set
        }
        KeyScope::Node(node) => {
            if !arrays.is_alive(node) {
                return Err(KernelError::new(
                    codes::NOT_FOUND,
                    "node must exist",
                    format!("node {node} not found"),
                ));
            }
            let node_type = type_of(node.0).ok_or_else(|| {
                KernelError::new(
                    codes::INTERNAL,
                    "",
                    format!("node {node} carries an unknown type code"),
                )
            })?;
            if &node_type.key_type != key_type {
                return Err(bad_key(
                    format!(
                        "node {} is of type `{}`, which declares key type `{}`",
                        node.0, node_type.key, node_type.key_type
                    ),
                    format!("the `node` scope names a node that is not keyed by `{key_type}`"),
                ));
            }
            BTreeSet::from([node.0])
        }
    };

    // The columns: the caller's list, or every vector attribute effective for
    // a node type that declares the key type — attribute-key order.
    let is_vector = |attr: &Key| {
        matches!(
            catalog.attributes.get(attr).map(|d| &d.attr_type),
            Some(AttrType::Vector { .. })
        )
    };
    let columns: Vec<Key> = match attrs {
        Some(list) => {
            if list.is_empty() {
                return Err(bad_key(
                    "name at least one vector attribute — or none, for every effective one",
                    "shared_key cursor without columns".to_string(),
                ));
            }
            let mut seen = BTreeSet::new();
            let mut columns = Vec::with_capacity(list.len());
            for attr in list {
                let Some(def) = catalog.attributes.get(attr) else {
                    return Err(KernelError::new(
                        codes::SCHEMA,
                        KernelError::name_hint(
                            "attribute",
                            catalog.attributes.keys().map(|k| k.as_str().to_string()),
                        ),
                        format!("attribute `{attr}` is not declared in the catalog (R6)"),
                    ));
                };
                if !matches!(def.attr_type, AttrType::Vector { .. }) {
                    return Err(KernelError::new(
                        codes::SCHEMA,
                        "shared_key aligns vectors on the node key; scalar, enum and record attributes have one cell at k = 0",
                        format!("`{attr}` is not a vector attribute"),
                    ));
                }
                if !seen.insert(attr) {
                    return Err(bad_key(
                        String::new(),
                        format!("attribute `{attr}` is listed twice"),
                    ));
                }
                columns.push(attr.clone());
            }
            columns
        }
        None => {
            let types: Vec<&NodeType> = catalog
                .node_types
                .values()
                .filter(|nt| &nt.key_type == key_type)
                .collect();
            compiled
                .attr_ids
                .iter()
                .filter(|(attr, id)| {
                    is_vector(attr)
                        && types.iter().any(|nt| {
                            compiled
                                .effective_attrs
                                .get(&nt.key)
                                .is_some_and(|mask| mask.test(usize::from(id.0)))
                        })
                })
                .map(|(attr, _)| attr.clone())
                .collect()
        }
    };
    if columns.is_empty() {
        return Err(bad_key(
            format!(
                "no vector attribute is effective for a node type that declares key type `{key_type}`"
            ),
            "shared_key cursor without columns".to_string(),
        ));
    }

    // The filter: a well-formed key range, and value ranges on this cursor's
    // own columns only.
    if let Some((lo, hi)) = filter.k
        && lo > hi
    {
        return Err(bad_key(
            String::new(),
            format!("k range {lo}..{hi} is empty"),
        ));
    }
    let mut column_filters = Vec::with_capacity(columns.len());
    for attr in &columns {
        let value = filter.values.get(attr).cloned();
        if let Some(range) = &value {
            check_filter(
                state,
                attr,
                &CursorFilter {
                    k: None,
                    value: Some(range.clone()),
                },
            )?;
        }
        column_filters.push(CursorFilter { k: filter.k, value });
    }
    for attr in filter.values.keys() {
        if !columns.contains(attr) {
            return Err(bad_key(
                format!(
                    "columns: {}",
                    columns
                        .iter()
                        .map(Key::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                format!(
                    "the filter names attribute `{attr}`, which is not a column of this cursor"
                ),
            ));
        }
    }
    Ok(SharedPlan {
        columns,
        nodes,
        column_filters,
    })
}

/// The aligned row at `k`, or `None` when it does not pass the filter: a
/// filtered attribute must have a cell in range there; any other may be
/// absent.
fn aligned_row(
    buffer: &AlignedBuffer,
    k: u64,
    filter: &AlignedFilter,
    columns: &[ColumnSchema],
) -> Option<Vec<Option<AlignedCell>>> {
    if filter.k.is_some_and(|(lo, hi)| !(lo..=hi).contains(&k)) {
        return None;
    }
    let mut cells = Vec::with_capacity(buffer.cols.len());
    for (col, runs) in buffer.cols.iter().enumerate() {
        let found = runs.as_ref().and_then(|runs| {
            runs.binary_search_by_key(&k, |(run_k, _, _)| *run_k)
                .ok()
                .map(|i| &runs[i])
        });
        let range = filter.values.get(&columns[col].attr);
        match found {
            Some((_, lsn, value)) => {
                if range.is_some_and(|(lo, hi)| !value_in_range(value, lo, hi)) {
                    return None;
                }
                cells.push(Some(AlignedCell {
                    lsn: *lsn,
                    value: value.clone(),
                }));
            }
            None if range.is_some() => return None,
            None => cells.push(None),
        }
    }
    Some(cells)
}

/// A one-column cursor's page: the cells of its single column. A row of a
/// one-column cursor has exactly one cell — its `k` exists because the
/// column has a cell there — so anything else is an invariant.
/// Why a kernel cursor's fetch failed: the store's fault (the kernel stops
/// serving), or the fold's refusal (it does not).
enum CursorFault {
    Storage(TxError),
    Refused(KernelError),
}

impl From<TxError> for CursorFault {
    fn from(e: TxError) -> Self {
        CursorFault::Storage(e)
    }
}

/// May this kernel fold this attribute's cells? Refused at open, naming the
/// attribute's type and the functions that apply to it.
fn check_kernel(state: &EngineState, attr: &Key, kernel: &CursorKernel) -> Result<(), KernelError> {
    let def = state.catalog().attributes.get(attr).ok_or_else(|| {
        KernelError::new(
            codes::INTERNAL,
            "",
            format!("kernel over `{attr}`: the attribute has no definition in this epoch"),
        )
    })?;
    match kernel {
        CursorKernel::TopK { k, .. } if *k == 0 => Err(KernelError::new(
            codes::INVALID_KIND_PARAMS,
            "top_k takes k >= 1",
            format!("top_k over `{attr}` with k = 0"),
        )),
        CursorKernel::Aggregate { f } => {
            let scalar = match &def.attr_type {
                AttrType::Scalar(s) => Some(*s),
                AttrType::Vector {
                    elem: ElemType::Scalar(s),
                } => Some(*s),
                _ => None,
            };
            if scalar.is_some_and(|s| f.applies_to(s)) {
                Ok(())
            } else {
                let applicable: Vec<&str> = [AggFn::Count, AggFn::First, AggFn::Latest]
                    .iter()
                    .map(|f| f.name())
                    .collect();
                Err(KernelError::new(
                    codes::INVALID_KIND_PARAMS,
                    format!(
                        "`{}` does not fold cells of `{}` of type {:?}",
                        f.name(),
                        attr,
                        def.attr_type
                    ),
                    format!(
                        "aggregate over `{attr}`: for this type the functions are {}",
                        applicable.join(" | ")
                    ),
                ))
            }
        }
        CursorKernel::LatestPerNode | CursorKernel::TopK { .. } => Ok(()),
    }
}

/// One node's cells through a kernel (SPEC-02 §12.14). The rows arrive in
/// ascending `k`. An aggregate row carries the node's greatest `k` and `lsn`
/// — what it was computed over — except `first` and `latest`, which ARE cells.
fn fold_kernel(
    kernel: CursorKernel,
    attr: AttrId,
    rows: Vec<AlignedRow>,
) -> Result<Vec<CellRow>, CursorFault> {
    let cell = |row: &AlignedRow| -> Result<CellRow, CursorFault> {
        let Some(cell) = row.cells[0].as_ref() else {
            return Err(TxError::Invariant {
                detail: format!(
                    "a one-column cursor row at ({}, {}) without a cell",
                    row.node, row.k
                ),
            }
            .into());
        };
        Ok(CellRow {
            node: row.node,
            attr,
            k: row.k,
            lsn: cell.lsn,
            value: cell.value.clone(),
        })
    };
    match kernel {
        CursorKernel::LatestPerNode => Ok(rows.last().map(cell).transpose()?.into_iter().collect()),
        CursorKernel::TopK { k, direction } => {
            let k = k as usize;
            let kept: Vec<AlignedRow> = match direction {
                Direction::Greatest => {
                    let skip = rows.len().saturating_sub(k);
                    rows.into_iter().skip(skip).collect()
                }
                Direction::Least => rows.into_iter().take(k).collect(),
            };
            kept.iter().map(cell).collect()
        }
        CursorKernel::Aggregate { f } if matches!(f, AggFn::First | AggFn::Latest) => {
            // They ARE cells: the first, or the last.
            let picked = if f == AggFn::First {
                rows.first()
            } else {
                rows.last()
            };
            Ok(picked.map(cell).transpose()?.into_iter().collect())
        }
        CursorKernel::Aggregate { f } => {
            let Some(&AlignedRow { node, k, .. }) = rows.last() else {
                return Ok(Vec::new());
            };
            let lsn = rows
                .iter()
                .filter_map(|r| r.cells[0].as_ref().map(|c| c.lsn))
                .max()
                .unwrap_or(0);
            let mut values = Vec::with_capacity(rows.len());
            for row in &rows {
                if let Some(cell) = row.cells[0].as_ref() {
                    values.push(cell.value.clone());
                }
            }
            let value = aggregate(f, node, &values)?;
            Ok(vec![CellRow {
                node,
                attr,
                k,
                lsn,
                value,
            }])
        }
    }
}

/// Fold one node's values with one function. A sum that does not fit its type
/// is refused, never wrapped.
fn aggregate(f: AggFn, node: u32, values: &[Value]) -> Result<Value, CursorFault> {
    use Value::*;
    match f {
        AggFn::Count => Ok(I64(i64::try_from(values.len()).map_err(|_| {
            TxError::Invariant {
                detail: format!("node {node} holds more cells than i64"),
            }
        })?)),
        // `first` and `latest` are cells — handled by the caller.
        AggFn::First | AggFn::Latest => Err(TxError::Invariant {
            detail: format!("node {node}: first/latest are cells, not folds"),
        }
        .into()),
        AggFn::Min | AggFn::Max => {
            let want_greater = f == AggFn::Max;
            let mut best = values[0].clone();
            for v in &values[1..] {
                // `best > v`: `v` is the smaller — the min wants it. `best < v`:
                // the max does. Equal and incomparable keep the earlier cell.
                let take = match order(&best, v) {
                    Some(std::cmp::Ordering::Greater) => !want_greater,
                    Some(std::cmp::Ordering::Less) => want_greater,
                    _ => false,
                };
                if take {
                    best = v.clone();
                }
            }
            Ok(best)
        }
        AggFn::Sum | AggFn::Avg => {
            let n = values.len();
            let sum = match &values[0] {
                I64(_) => {
                    let total = values.iter().try_fold(0i128, |acc, v| match v {
                        I64(x) => Ok(acc + i128::from(*x)),
                        _ => Err(()),
                    });
                    match total {
                        Ok(total) => Folded::Int(total),
                        Err(()) => return Err(mixed(node)),
                    }
                }
                F64(_) => {
                    let total = values.iter().try_fold(0.0f64, |acc, v| match v {
                        F64(x) => Ok(acc + *x),
                        _ => Err(()),
                    });
                    match total {
                        Ok(total) => Folded::Float(total),
                        Err(()) => return Err(mixed(node)),
                    }
                }
                Decimal(d) => {
                    let scale = d.scale;
                    let total = values.iter().try_fold(0i128, |acc, v| match v {
                        Decimal(x) if x.scale == scale => Ok(acc + x.unscaled),
                        _ => Err(()),
                    });
                    match total {
                        Ok(total) => Folded::Decimal(total, *d),
                        Err(()) => return Err(mixed(node)),
                    }
                }
                _ => return Err(mixed(node)),
            };
            match sum {
                Folded::Float(total) => Ok(F64(if f == AggFn::Avg {
                    total / n as f64
                } else {
                    total
                })),
                Folded::Decimal(total, d) => {
                    if f == AggFn::Avg {
                        return Err(TxError::Invariant {
                            detail: format!("avg of a decimal on node {node}: refused at open"),
                        }
                        .into());
                    }
                    let fits = -(10i128.pow(u32::from(d.precision))) < total
                        && total < 10i128.pow(u32::from(d.precision));
                    if !fits {
                        return Err(overflow(node, "decimal"));
                    }
                    Ok(Decimal(lattice_core::value::Decimal {
                        unscaled: total,
                        scale: d.scale,
                        precision: d.precision,
                    }))
                }
                Folded::Int(total) => {
                    let total = i64::try_from(total).map_err(|_| overflow(node, "i64"))?;
                    Ok(if f == AggFn::Avg {
                        F64(total as f64 / n as f64)
                    } else {
                        I64(total)
                    })
                }
            }
        }
    }
}

enum Folded {
    Int(i128),
    Float(f64),
    Decimal(i128, lattice_core::value::Decimal),
}

fn mixed(node: u32) -> CursorFault {
    TxError::Invariant {
        detail: format!("node {node}: cells of more than one type under one attribute"),
    }
    .into()
}

fn overflow(node: u32, ty: &str) -> CursorFault {
    CursorFault::Refused(KernelError::new(
        codes::LIMIT_EXCEEDED,
        format!("the sum of node {node}'s cells does not fit {ty}"),
        "aggregate sum overflows",
    ))
}

/// The order of two values of one scalar type; `None` across types.
fn order(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    use Value::*;
    Some(match (a, b) {
        (I64(x), I64(y)) => x.cmp(y),
        (F64(x), F64(y)) => x.partial_cmp(y)?,
        (Decimal(x), Decimal(y)) if x.scale == y.scale => x.unscaled.cmp(&y.unscaled),
        (Str(x), Str(y)) => x.cmp(y),
        (Timestamp(x), Timestamp(y)) | (Duration(x), Duration(y)) => x.cmp(y),
        (Bool(x), Bool(y)) => x.cmp(y),
        _ => return None,
    })
}

fn column_batch(
    body: &CursorBody,
    rows: Vec<AlignedRow>,
    remaining: bool,
) -> Result<Batch, TxError> {
    let attr = body.attrs[0];
    let mut cells = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(cell) = row.cells[0].as_ref() else {
            return Err(invariant(format!(
                "a one-column cursor row at ({}, {}) without a cell",
                row.node, row.k
            )));
        };
        cells.push(CellRow {
            node: row.node,
            attr,
            k: row.k,
            lsn: cell.lsn,
            value: cell.value.clone(),
        });
    }
    Ok(Batch {
        schema: body.columns[0].clone(),
        rows: cells,
        remaining,
    })
}

/// A `shared_key` cursor's page.
fn aligned_batch(
    body: &CursorBody,
    rows: Vec<AlignedRow>,
    remaining: bool,
) -> Result<AlignedBatch, TxError> {
    let key_type = body
        .key_type
        .clone()
        .ok_or_else(|| invariant("a shared_key cursor names its key type"))?;
    Ok(AlignedBatch {
        schema: AlignedSchema {
            key_type,
            columns: body.columns.clone(),
        },
        rows,
        remaining,
    })
}

/// A conservative in-memory size of an aligned row — the `bytes` half of a
/// budget.
fn aligned_row_bytes(cells: &[Option<AlignedCell>]) -> usize {
    std::mem::size_of::<u32>()
        + std::mem::size_of::<u64>()
        + cells
            .iter()
            .map(|cell| match cell {
                Some(cell) => value_bytes(&cell.value),
                None => std::mem::size_of::<Option<AlignedCell>>(),
            })
            .sum::<usize>()
}

/// A filter must be well-formed: closed ranges over the column's own type.
fn check_filter(state: &EngineState, attr: &Key, filter: &CursorFilter) -> Result<(), KernelError> {
    let bad = |detail: String| KernelError::new(codes::INVALID_KEY, "", detail);
    if let Some((lo, hi)) = filter.k
        && lo > hi
    {
        return Err(bad(format!("k range {lo}..{hi} is empty")));
    }
    if let Some((lo, hi)) = &filter.value {
        if value_cmp(lo, hi).is_none_or(|o| o == std::cmp::Ordering::Greater) {
            return Err(bad(format!(
                "value range {lo:?}..{hi:?} is empty or not ordered"
            )));
        }
        let def = state.catalog().attributes.get(attr).ok_or_else(|| {
            KernelError::new(
                codes::SCHEMA,
                "",
                format!("attribute `{attr}` is not declared"),
            )
        })?;
        let enums = &state.catalog().enums;
        let check = |v: &Value| match &def.attr_type {
            lattice_schema::entities::AttrType::Vector { elem } => {
                lattice_validate::Validators::r6_elem_type(elem, v, enums).err()
            }
            _ => {
                lattice_validate::Validators::r6_attr_type(def, v, enums, &state.catalog().records)
                    .err()
            }
        };
        for v in [lo, hi] {
            if let Some(violation) = check(v) {
                return Err(KernelError::new(codes::SCHEMA, "", violation.reason));
            }
        }
    }
    Ok(())
}

/// The resources a cursor selector NAMES — what must be covered by a grant
/// before the cursor is filtered; selectors that name nothing (every node,
/// a type, a state, a presence) are only filtered.
fn named_of(selector: &Selector) -> Vec<crate::authz::Resource> {
    match selector {
        Selector::Subtree(root) => vec![crate::authz::Resource::Node(*root)],
        Selector::Graph(key) => vec![crate::authz::Resource::Graph(key.clone())],
        _ => Vec::new(),
    }
}

/// The catalog as `SCHEMA_READ` shows it: the graphs the subject holds a
/// grant for, and the grants on them (SPEC-02 §12.27).
fn schema_view(
    state: &EngineState,
    epoch: u64,
    readable_graphs: Option<&BTreeSet<Key>>,
) -> Result<ReadReply, KernelError> {
    use lattice_schema::entities::GrantTarget;
    let mut catalog = state.schema.catalog.clone();
    if let Some(readable) = readable_graphs {
        let ids = state.schema.graph_ids();
        let graph_key_of = |node: NodeId| -> Option<&Key> {
            let id = state.arrays().graph_of(node);
            ids.iter().find_map(|(key, g)| (*g == id.0).then_some(key))
        };
        catalog.graphs.retain(|key, _| readable.contains(key));
        catalog.grants.retain(|grant| match &grant.target {
            GrantTarget::Graph(key) => readable.contains(key),
            GrantTarget::Node(root) => {
                state.arrays().is_alive(*root)
                    && graph_key_of(*root).is_some_and(|key| readable.contains(key))
            }
            GrantTarget::Database => false,
        });
    }
    Ok(ReadReply::Schema(Box::new(crate::read::SchemaView {
        epoch,
        schema_epoch: catalog.schema_epoch,
        catalog,
        deprecations: state.schema.deprecations.clone(),
    })))
}
