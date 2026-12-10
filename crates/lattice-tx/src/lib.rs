//! LatticeDB transactions: the kernel (ARCHITECTURE §5.1, §5.3, §8) — the
//! write path over the durable journal, recovery, explicit transactions, the
//! sequencer thread and the subtree U-locks.
//!
//! - [`state::EngineState`] — the authoritative in-memory state and the ONE
//!   mutation primitive (`apply`) that live execution and journal replay share.
//! - [`records`] — the durable form of every fact (SPEC-03 §6 payloads).
//! - [`command`] — the typed write commands every surface builds (SPEC-02 §7).
//! - [`kernel::Kernel`] — lifecycle (create / open / checkpoint / close), the
//!   write path, explicit txns, the watch emission point.
//! - [`read`] — the read path (snapshot, node read, column cursors, the
//!   key-aligned `shared_key` cursor, blockers, history).
//! - [`index`] — the views of declared IndexDefs (secondary indices).
//! - [`handle`] — the kernel on its sequencer thread; the writer pool.
//! - [`lock`] — subtree U-locks (conflict domain = target node + parent).
//!
//! Kernel crates are async-free and blocking (SPEC-02 §12.8): sessions hand
//! commands to the sequencer through the bounded queue.

/// Authorization: grants over the containment tree (SPEC-01 §14, §19 DEC-16–18).
pub mod authz;
pub mod command;
pub mod error;
pub mod handle;
pub mod index;
pub mod kernel;
pub mod lock;
pub mod metrics;
pub mod process;
pub mod read;
pub mod records;
pub mod state;

pub use command::{Command, Reply};
pub use error::{KernelError, TxError, codes};
pub use handle::{KernelHandle, WriterPool, conflict_domain, shutdown_shared};
pub use index::{IndexStats, IndexStore, IndexView};
pub use kernel::TXN_ABORTED;
pub use kernel::holder_of;
pub use kernel::{
    CheckpointReport, Clock, Kernel, KernelLimits, KernelOptions, OpenReport, Standing,
    StandingCheckpoint, WatchEvent,
};
pub use lattice_storage::backup::{ExportFile, ExportManifest, ExportReport};
pub use lattice_storage::journal::TxnLsns;
pub use lock::SubtreeLockTable;
pub use metrics::{Metrics, MetricsSnapshot, OpCounters, OpKind, Outcome, ReadKind};
pub use read::{
    AlignedBatch, AlignedCell, AlignedFilter, AlignedRow, AlignedSchema, Batch, BlockerEntry,
    Budget, CellRow, ColumnSchema, CursorFilter, EdgeRow, GraphView, HistoryEvent, KeyScope,
    NodeRow, NodeView, Read, ReadReply, Selection, Selector, StreamPosition, StreamSpec,
    VectorPreview, VectorSpan, blockers_of, graph_view, node_view, select_nodes, select_nodes_from,
};
pub use records::{Record, RecordData, RecordError, Row};
pub use state::{Cause, EngineState, Event, EventKind, Planned, References, StructKind, Subject};

/// Sort a conflict domain ascending — the ordered-acquisition discipline
/// that makes concurrent multi-key locking deadlock-free (ARCHITECTURE §8).
pub fn ordered_domain(
    mut domain: Vec<lattice_core::ids::NodeId>,
) -> Vec<lattice_core::ids::NodeId> {
    domain.sort_unstable();
    domain.dedup();
    domain
}
