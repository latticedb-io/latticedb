//! The Host listener (SPEC-02 §1–§6, §9; §12.19–§12.24; §12.26): the UDS
//! and TCP data planes, the handshake, authentication and the session loop,
//! over the assembled kernel. The Host serves one or more databases — one
//! kernel thread each, its journal, its sequencer, its sessions — and every
//! request crosses a bounded queue to its database's thread and comes back
//! on the request's own channel; one thread per connection does framing,
//! credit, keepalive and the handshake. No async runtime is in the
//! workspace: ARCHITECTURE §8's async session tasks are threads until the
//! SQ-65 trigger (SPEC-02 §12.24) — a profile's session target, or QUIC.
//!
//! What this slice carries: HELLO → PARAMS → (RESUME) → AUTH → READY with its
//! `session_secret`, session id, resume token and credit; WINDOW_UPDATE,
//! PING/PONG, BYE, CANCEL (the secret checked); TXN_BEGIN/COMMIT/ROLLBACK;
//! the §7 write commands the provisional value codec covers (ED-18);
//! WATCH_SUB / WATCH_UNSUB with EVENT pushes — each subscriber's queue is
//! the listener's own, bounded by its credit (§12.21), filled by the kernel
//! thread after every committed unit and at subscription, and the kernel
//! wakes the connection's pipe whenever it pushes: an idle connection gets
//! its events at once, inside any keepalive interval. RESUME: a connection
//! that ends without BYE leaves its session resumable by its token for the
//! TTL, a reconnect that offers the token between PARAMS and AUTH gets it
//! back once AUTH admits the connection — the same session id, a fresh
//! token, its watches rewound to what the connection sent. The Host clock
//! calls [`ServeHandle::advance_time`] — journal time moves on the
//! database's own kernel thread (SPEC-03 §9.12).
//! Authentication: `uds_peer` (the kernel's credentials → the host map) and
//! the two-step `scram_sha_256`; `trust` is library mode only and refused on
//! the wire. Refused by name until their own slices: reads over the wire
//! (Arrow payloads, T-406), TLS (T-402), ROW_APPEND and CELLS_APPEND (ED-18).
//!
//! Every tag and code comes from the wire crate's registries, pinned to the
//! spec by `lattice-wire` registry_golden; the read plane's tags are
//! provisional until T-406.

use lattice_admin::{
    AdminAnswer, AdminCall, AdminError, AdminOptions, AdminServer, AdminSource, Caller,
    DatabaseStatus, StandingCheckpoint,
};
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_schema::entities::{ActorClass, Grant, GrantTarget};
use lattice_schema::key::Key;
use lattice_tx::read::Read as ReadOp;
use lattice_tx::read::{Budget, ReadReply};
use lattice_tx::{Command, Kernel, KernelError, Reply, Subject, WatchEvent, codes};
use lattice_validate::RequiredScope;
use lattice_wire::ack;
use lattice_wire::arrow::{self, ArrowFrame, PayloadError};
use lattice_wire::auth::{AuthEngine, PolicyTable, TlsState};
use lattice_wire::commands::tags as wire;
use lattice_wire::control::operator_tags as op;
use lattice_wire::control::tags::{
    AUTH_DATA, AUTH_METHOD, AUTH_STEP, CAPABILITIES, CREDIT, CREDIT_BYTES, DATABASE, EDGE_ID,
    ERROR_CODE, ERROR_DETAIL, ERROR_HINT, FIRST_LSN, LAST_LSN, MAX_FRAME, NODE, NONCE,
    POOLER_TOKEN, PROTOCOL_VERSION, REQUEST_ID, RESUME_TOKEN, RESUME_TTL, SESSION_ID,
    SESSION_SECRET, STATE, TARGET_REQUEST_ID,
};
use lattice_wire::frame::{
    Frame, FrameError, FrameType, HEADER_LEN, check_frame_bound, parse_frame,
};
use lattice_wire::handshake::{
    Capabilities, PROXY_V2_SIGNATURE, WIRE_PROTOCOL_VERSION, process_hello, strip_proxy_v2,
};
use lattice_wire::operator;
use lattice_wire::reads::{self, ArrowMeta, Options, notice_tags};
use lattice_wire::tls::TlsStream;
use lattice_wire::tlv::TlvMap;
use lattice_wire::watches::watch_tags::{
    CURRENT_EPOCH, EVENT_ENABLED, EVENT_EPOCH, EVENT_KIND, EVENT_NODE, EVENT_TRANSITION, KINDS,
    MIN_EPOCH, SUBTREE, WATCH_ID,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::tls;

#[derive(Debug)]
pub enum ServeError {
    Io(String),
    Kernel(String),
    Admin(String),
    /// The Host clock's tick landed behind journal time: an operator's
    /// `ADVANCE_TIME` moved it ahead (SPEC-02 §12.54, DEC-44). `now_us` is
    /// where journal time is — where the clock re-anchors.
    ClockBehind {
        now_us: u64,
    },
}

impl std::fmt::Display for ServeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(reason) => write!(f, "listener i/o: {reason}"),
            Self::Kernel(reason) => write!(f, "kernel: {reason}"),
            Self::Admin(reason) => write!(f, "admin plane: {reason}"),
            Self::ClockBehind { now_us } => {
                write!(f, "journal time is ahead of the clock: {now_us} µs")
            }
        }
    }
}

/// Why the kernel thread did not move time for the Host clock's tick.
#[derive(Debug)]
pub enum TickRefused {
    /// The tick is at or behind journal time: an operator's `ADVANCE_TIME`
    /// moved it ahead (SPEC-02 §12.54, DEC-44). `now_us` is where it is.
    Behind { now_us: u64 },
    /// Any other refusal of the tick.
    Other(KernelError),
}

impl std::error::Error for ServeError {}

/// The source of a session secret — 32 bytes from the host's entropy.
pub type SessionSecretFn = fn() -> Result<[u8; 32], String>;

/// The OS entropy pool as the session-secret source.
pub fn os_session_secret() -> Result<[u8; 32], String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("os entropy: {e}"))?;
    Ok(bytes)
}

/// The listener's parameters — every one a host configuration value
/// (SPEC-02 §10: no hardcoded parameters).
#[derive(Clone)]
pub struct ServeOptions {
    pub uds_path: PathBuf,
    pub tcp: Option<SocketAddr>,
    /// The database [`serve`] serves — the key HELLO names (the policy table
    /// matches on it). [`serve_many`] takes its keys from the databases.
    pub database: String,
    /// The listeners' accept backlog (`network.listen_backlog`).
    pub listen_backlog: u32,
    /// The host's frame clamp; a client asking for less gets less (WPT-10.1).
    pub max_frame_bytes: u64,
    pub credit_frames: u32,
    pub credit_bytes: u64,
    pub keepalive_interval_ms: u64,
    pub keepalive_misses: u32,
    pub resume_ttl_s: u64,
    pub session_cap_per_subject: u32,
    /// Requests waiting for the kernel thread at once.
    pub queue_bound: usize,
    /// The largest page a cursor returns, in rows and in bytes
    /// (`network.cursor_window_rows`, `network.cursor_window_bytes`;
    /// SPEC-02 §12.13 b). A `CURSOR_OPEN` that names a window overrides it.
    pub cursor_window_rows: u32,
    pub cursor_window_bytes: u64,
    /// A microsecond clock for session bookkeeping.
    pub clock: lattice_tx::Clock,
    /// READY's `session_secret` (CANCEL checks it).
    pub secret_fn: SessionSecretFn,
    /// The TCP listener's TLS (§12.25): `None` carries no certificate —
    /// STARTTLS is not granted, and no connection stands above
    /// `TlsState::None`. Built by [`tls::TlsMaterial::server_config`].
    pub tls: Option<Arc<rustls::ServerConfig>>,
    /// The admin plane's listener (SPEC-02 §11): `None` = none. Its TLS is
    /// the data plane's material with a client certificate mandatory, built
    /// by [`tls::TlsMaterial::admin_server_config`].
    pub admin: Option<AdminListen>,
    /// `auth.policy_table_path`, resolved against the Host directory: what
    /// the admin plane's `ReloadPolicyTable` re-reads. `None` = the Host was
    /// not started from a config, and nothing is re-read.
    pub policy_table_path: Option<PathBuf>,
    /// `network.proxy_protocol`: the TCP listener sits behind a sender of
    /// PROXY v2 headers (§12.20), read before HELLO — the address the
    /// header names is the connection's `source`.
    pub proxy_protocol: bool,
}

/// The admin listener's parameters, each a host configuration value.
#[derive(Clone)]
pub struct AdminListen {
    /// `network.listen_admin`.
    pub address: SocketAddr,
    /// `resources.admin_threads`: the admin plane's runtime threads.
    pub threads: usize,
    pub tls: Arc<rustls::ServerConfig>,
}

/// The hot-reloadable class of the listener's parameters (SPEC-02 §10,
/// WPT-10.6): read at every use, so a reload reaches new traffic at once.
/// The keepalive applies to every session at its next tick; the credit is
/// what a new session's READY grants — an open session keeps the credit it
/// holds (the window is the client's to renew, §6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotOptions {
    pub keepalive_interval_ms: u64,
    pub keepalive_misses: u32,
    pub credit_frames: u32,
    pub credit_bytes: u64,
}

impl HotOptions {
    fn of(options: &ServeOptions) -> Self {
        Self {
            keepalive_interval_ms: options.keepalive_interval_ms,
            keepalive_misses: options.keepalive_misses,
            credit_frames: options.credit_frames,
            credit_bytes: options.credit_bytes,
        }
    }

    /// The PING interval.
    pub fn interval(&self) -> Duration {
        Duration::from_millis(self.keepalive_interval_ms.max(1))
    }

    /// What a handshake or a begun frame gets: interval × misses.
    pub fn budget(&self) -> Duration {
        self.interval().saturating_mul(self.keepalive_misses.max(1))
    }
}

/// A running listener: where it listens and a handle to stop it. A Host
/// serves one or more databases — one kernel thread each — and a connection
/// picks one by the key HELLO names.
pub struct ServeHandle {
    pub uds_path: PathBuf,
    pub tcp: Option<SocketAddr>,
    databases: BTreeMap<String, Arc<Db>>,
    /// Where the kernel threads hand their databases back; a receiver is
    /// not `Sync`, and the clock loops share the handle.
    back: Mutex<Receiver<(String, Kernel)>>,
    stopping: Arc<AtomicBool>,
    /// In `serve`'s order: the UDS acceptor, then the TCP one if any.
    acceptors: Vec<JoinHandle<()>>,
    kernel_threads: Vec<JoinHandle<()>>,
    hot: Arc<Mutex<HotOptions>>,
    /// The admin plane's listener, when one is configured.
    admin: Option<AdminServer>,
}

impl ServeHandle {
    /// Apply the hot-reloadable class from `next` (SPEC-02 §10, WPT-10.6):
    /// the keepalive interval and misses — every session, at its next tick —
    /// and the credit a new session's READY grants. Returns the keys that
    /// changed, in the config's order. Everything else in `next` is the
    /// caller's restart-required business and is not read.
    pub fn reload(&self, next: &ServeOptions) -> Vec<&'static str> {
        let mut hot = locked(&self.hot);
        let mut applied = Vec::new();
        if hot.keepalive_interval_ms != next.keepalive_interval_ms {
            hot.keepalive_interval_ms = next.keepalive_interval_ms;
            applied.push("network.keepalive_interval_ms");
        }
        if hot.keepalive_misses != next.keepalive_misses {
            hot.keepalive_misses = next.keepalive_misses;
            applied.push("network.keepalive_misses");
        }
        if hot.credit_frames != next.credit_frames {
            hot.credit_frames = next.credit_frames;
            applied.push("network.credit_frames");
        }
        if hot.credit_bytes != next.credit_bytes {
            hot.credit_bytes = next.credit_bytes;
            applied.push("network.credit_bytes");
        }
        applied
    }

    /// The keys served, in registry order.
    pub fn keys(&self) -> Vec<String> {
        self.databases.keys().cloned().collect()
    }

    /// Where the admin plane listens — `None` when none is configured.
    pub fn admin_address(&self) -> Option<SocketAddr> {
        self.admin.as_ref().map(|admin| admin.address)
    }

    /// `Kernel::advance_time` on a served database, through its kernel
    /// thread — the Host clock loop's call (SPEC-03 §9.12). The subject is
    /// the Host's: time is a global fact, never a session's private view.
    pub fn advance_time(&self, database: &str, to_us: u64) -> Result<Reply, ServeError> {
        let db = self
            .databases
            .get(database)
            .ok_or_else(|| ServeError::Kernel(format!("no database `{database}` is served")))?;
        let (tx, rx) = sync_channel(1);
        db.requests
            .send(Request::AdvanceTime { to_us, reply: tx })
            .map_err(|_| {
                ServeError::Kernel(format!("the kernel thread of `{database}` is gone"))
            })?;
        rx.recv()
            .map_err(|_| ServeError::Kernel("no reply".into()))?
            .map_err(|refused| match refused {
                TickRefused::Behind { now_us } => ServeError::ClockBehind { now_us },
                TickRefused::Other(e) => ServeError::Kernel(e.to_string()),
            })
    }

    /// Stop the listener and give the database back — the one served.
    pub fn shutdown(self) -> Result<Kernel, ServeError> {
        let mut back = self.shutdown_all()?;
        if back.len() != 1 {
            return Err(ServeError::Kernel(format!(
                "{} databases are served; use shutdown_all",
                back.len()
            )));
        }
        back.pop()
            .map(|(_, kernel)| kernel)
            .ok_or_else(|| ServeError::Kernel("no database came back".into()))
    }

    /// Stop the listener and give every database back, by key: the sockets
    /// close, each kernel thread rolls back its open txns and returns its
    /// database, and open connections end — at once when their next request
    /// finds the kernel gone, otherwise at their next keepalive tick.
    pub fn shutdown_all(mut self) -> Result<Vec<(String, Kernel)>, ServeError> {
        // The admin plane goes first: its calls are reads, and none may be
        // waiting on a kernel thread that is about to stop.
        if let Some(admin) = self.admin.take() {
            admin.stop();
        }
        self.stopping.store(true, Ordering::SeqCst);
        // Wake each acceptor with a connection to the listener's own socket:
        // it sees `stopping` and ends without serving the wake-up.
        let tcp_addr = self.tcp;
        let mut woken = vec![UnixStream::connect(&self.uds_path).is_ok()];
        if let Some(addr) = tcp_addr {
            woken.push(TcpStream::connect(addr).is_ok());
        }
        let count = self.databases.len();
        for db in self.databases.values() {
            let _ = db.requests.send(Request::Shutdown);
        }
        for (thread, awake) in self.acceptors.drain(..).zip(woken) {
            if awake {
                let _ = thread.join();
            } else {
                tracing::warn!(
                    target: "latticedb::host",
                    event = "host.acceptor_not_woken",
                    "an acceptor stays blocked in accept; it is left to process exit"
                );
            }
        }
        let _ = std::fs::remove_file(&self.uds_path);
        for thread in self.kernel_threads.drain(..) {
            thread
                .join()
                .map_err(|_| ServeError::Kernel("a kernel thread panicked".into()))?;
        }
        let mut back = Vec::with_capacity(count);
        for _ in 0..count {
            back.push(locked(&self.back).recv().map_err(|_| {
                ServeError::Kernel("a kernel thread did not return its database".into())
            })?);
        }
        back.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(back)
    }
}

/// A read's answer from the kernel thread: the reply, and for a fetch's
/// first frame the allowance it resolved (§12.13 b).
type ReadAnswer = Result<(ReadReply, Option<Budget>), Vec<u8>>;

/// A dry run's answer from the kernel thread: each op's outcome, and the
/// schema epoch the catalog stands at (§12.33).
type PlanAnswer = Result<(Vec<lattice_schema::txn::OpResult>, u64), Vec<u8>>;

/// One served database's line to its kernel thread.
struct Db {
    key: String,
    requests: SyncSender<Request>,
}

enum Request {
    /// A session opened: its subject is recorded, the per-subject cap
    /// enforced (SPEC-02 §10).
    Open {
        subject: Subject,
        /// The session's resume token (empty: the client negotiated no
        /// RESUME, so a disconnect ends the session).
        token: String,
        /// The session's secret — what a CANCEL proves its right with.
        secret: Vec<u8>,
        queue: Arc<Mutex<WatchQueue>>,
        /// The session's id once admitted.
        reply: SyncSender<Result<u64, Vec<u8>>>,
    },
    /// A reconnect offers a token (SPEC-02 §5, §12.23): the session it
    /// names is reattached under a fresh token, or refused.
    Resume {
        offered: String,
        fresh: String,
        /// The reattached session's fresh secret.
        secret: Vec<u8>,
        subject: Subject,
        listener: &'static str,
        queue: Arc<Mutex<WatchQueue>>,
        reply: SyncSender<Result<Resumed, Vec<u8>>>,
    },
    /// The connection ended without BYE: the session stays resumable until
    /// its token's TTL, its watches rewound to what was delivered.
    Release {
        session: u64,
        listener: &'static str,
        delivered: BTreeMap<u64, u64>,
    },
    Write {
        session: u64,
        frame_type: FrameType,
        payload: Vec<u8>,
        reply: SyncSender<Result<Vec<u8>, Vec<u8>>>,
    },
    /// An operator's verb that is no command (SPEC-02 §12.54, DEC-44): the
    /// kernel thread runs it for the session's subject and answers the
    /// ACK's payload, or the refusal's.
    Operator {
        session: u64,
        request_id: u64,
        verb: OperatorVerb,
        reply: SyncSender<Result<Vec<u8>, Vec<u8>>>,
    },
    Txn {
        session: u64,
        begin: Option<bool>,
        reply: SyncSender<Result<TlvMap, Vec<u8>>>,
    },
    Watch {
        session: u64,
        kinds: u64,
        /// `None` = from the current epoch on; `Some(e)` = redeliver from
        /// the resume cache (§9 `min_epoch`).
        min_epoch: Option<u64>,
        subtree: Option<NodeId>,
        reply: SyncSender<Result<TlvMap, Vec<u8>>>,
    },
    Unwatch {
        session: u64,
        watch_id: u64,
    },
    /// Credit renewed: room for that many more held events (§12.21). A
    /// round trip — the connection drains only once the kernel has
    /// released what the subscriber waited for.
    Renew {
        session: u64,
        frames: u32,
        reply: SyncSender<()>,
    },
    /// The session ended by BYE: its watches go, its explicit txn rolls
    /// back, its place under the cap is free.
    Drop {
        session: u64,
    },
    /// The Host clock loop's tick (SPEC-03 §9.12): journal time advances to
    /// `to_us` under the Host's own subject.
    AdvanceTime {
        to_us: u64,
        reply: SyncSender<Result<Reply, TickRefused>>,
    },
    /// A read (SPEC-02 §8): run as the session's subject, answered with the
    /// reply or the refusal. For a `CURSOR_FETCH` whose budget was omitted,
    /// the second element is the cursor's window — the allowance the fetch
    /// runs on from its next frames on.
    Read {
        session: u64,
        read: ReadOp,
        options: Options,
        reply: SyncSender<ReadAnswer>,
    },
    /// A dry run (§12.33): the kernel thread checks `administer` as a schema
    /// txn would and plans the ops; the reply is each op's outcome and the
    /// schema epoch the catalog stands at.
    SchemaPlan {
        session: u64,
        ops: Vec<lattice_schema::txn::SchemaOp>,
        reply: SyncSender<PlanAnswer>,
    },
    /// CANCEL names a request of a session (§5): the session's connection
    /// is flagged and woken; the secret proves the caller may.
    Cancel {
        session: u64,
        secret: Vec<u8>,
        target: u64,
        reply: SyncSender<Result<(), Vec<u8>>>,
    },
    /// An admin-plane call (SPEC-02 §11): a read, answered from the kernel
    /// thread like any other request — the standing, or the counters.
    Admin {
        call: AdminCall,
        reply: SyncSender<Result<AdminAnswer, AdminError>>,
    },
    /// A dry run from the admin plane (§11, §12.33), as `subject`: the
    /// kernel thread checks `administer` as a schema txn would.
    AdminPlan {
        subject: Subject,
        ops: Vec<lattice_schema::txn::SchemaOp>,
        reply: SyncSender<Result<AdminAnswer, AdminError>>,
    },
    /// The explicit checkpoint from the admin plane (SPEC-03 §7).
    AdminCheckpoint {
        reply: SyncSender<Result<AdminAnswer, AdminError>>,
    },
    Shutdown,
}

/// A database the Host serves: the key HELLO names and its open kernel.
pub struct Served {
    pub key: String,
    pub kernel: Kernel,
}

/// Start the listener over one database: the kernel moves to its own thread
/// and comes back with [`ServeHandle::shutdown`].
pub fn serve(
    kernel: Kernel,
    auth: AuthEngine,
    options: ServeOptions,
) -> Result<ServeHandle, ServeError> {
    let key = options.database.clone();
    serve_many(vec![Served { key, kernel }], auth, options)
}

/// Start the listener over several databases: each kernel moves to its own
/// thread — its journal, its sequencer, its sessions — and every one comes
/// back with [`ServeHandle::shutdown_all`]. A connection's HELLO names the
/// database it wants; the policy table and the session cap are the Host's.
pub fn serve_many(
    databases: Vec<Served>,
    auth: AuthEngine,
    options: ServeOptions,
) -> Result<ServeHandle, ServeError> {
    if databases.is_empty() {
        return Err(ServeError::Kernel("no database to serve".into()));
    }
    if let Some(parent) = options.uds_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| ServeError::Io(e.to_string()))?;
    }
    let _ = std::fs::remove_file(&options.uds_path);
    let uds = UnixListener::bind(&options.uds_path).map_err(|e| ServeError::Io(e.to_string()))?;
    let tcp = match options.tcp {
        Some(addr) => Some(TcpListener::bind(addr).map_err(|e| ServeError::Io(e.to_string()))?),
        None => None,
    };
    // The configured backlog, where the platform lets it be set.
    let backlog = i32::try_from(options.listen_backlog).unwrap_or(i32::MAX);
    unsafe {
        libc::listen(uds.as_raw_fd(), backlog);
        if let Some(listener) = &tcp {
            libc::listen(listener.as_raw_fd(), backlog);
        }
    }
    // One bounded queue per database, filled before any thread starts.
    let mut map: BTreeMap<String, Arc<Db>> = BTreeMap::new();
    let mut receivers = Vec::new();
    for served in databases {
        if map.contains_key(&served.key) {
            return Err(ServeError::Kernel(format!(
                "database `{}` is listed twice",
                served.key
            )));
        }
        let (req_tx, req_rx) = sync_channel::<Request>(options.queue_bound.max(1));
        map.insert(
            served.key.clone(),
            Arc::new(Db {
                key: served.key,
                requests: req_tx,
            }),
        );
        receivers.push((req_rx, served.kernel));
    }
    let (back_tx, back_rx) = sync_channel::<(String, Kernel)>(map.len());
    let stopping = Arc::new(AtomicBool::new(false));
    let hot = Arc::new(Mutex::new(HotOptions::of(&options)));
    let shared = Arc::new(Shared {
        auth: Mutex::new(auth),
        hot,
        options,
        next_session: Mutex::new(1),
        sessions_per_subject: Mutex::new(BTreeMap::new()),
        stopping: Arc::clone(&stopping),
        databases: map,
    });
    let uds_path = shared.uds_path.clone();
    // Where the TCP acceptor actually listens (port 0 asks for any).
    let tcp_addr = tcp
        .as_ref()
        .and_then(|l| l.local_addr().ok())
        .or(shared.tcp);
    let mut kernel_threads = Vec::new();
    for ((req_rx, kernel), (key, db)) in receivers.into_iter().zip(shared.databases.iter()) {
        kernel_threads.push(spawn(&format!("latticedb-kernel-{key}"), {
            let db = Arc::clone(db);
            let shared = Arc::clone(&shared);
            let back = back_tx.clone();
            move || kernel_thread(db, kernel, req_rx, back, shared)
        })?);
    }
    drop(back_tx);
    let mut acceptors = vec![spawn("latticedb-listen-uds", {
        let shared = Arc::clone(&shared);
        move || accept_loop(Acceptor::Uds(uds), shared)
    })?];
    if let Some(listener) = tcp {
        acceptors.push(spawn("latticedb-listen-tcp", {
            let shared = Arc::clone(&shared);
            move || accept_loop(Acceptor::Tcp(listener), shared)
        })?);
    }
    let mut handle = ServeHandle {
        uds_path,
        tcp: tcp_addr,
        databases: shared.databases.clone(),
        back: Mutex::new(back_rx),
        stopping,
        acceptors,
        kernel_threads,
        hot: Arc::clone(&shared.hot),
        admin: None,
    };
    if let Some(listen) = &shared.admin {
        if !locked(&shared.auth)
            .policy
            .rules
            .iter()
            .any(|rule| rule.listener == lattice_wire::auth::ADMIN_LISTENER)
        {
            tracing::warn!(
                target: "latticedb::host",
                event = "host.admin_without_rule",
                "network.listen_admin is set but no policy rule names listener `admin`: no client can be admitted"
            );
        }
        let options = AdminOptions {
            address: listen.address,
            tls: Arc::clone(&listen.tls),
            workers: listen.threads,
            call_budget: HotOptions::of(&shared.options).budget(),
            max_frame_bytes: shared.max_frame_bytes,
        };
        match AdminServer::start(
            Arc::new(AdminLine {
                shared: Arc::clone(&shared),
            }),
            options,
        ) {
            Ok(server) => handle.admin = Some(server),
            Err(e) => {
                handle.shutdown_all()?;
                return Err(ServeError::Admin(e.to_string()));
            }
        }
    }
    Ok(handle)
}

/// The admin plane's line to the served databases: the one door through
/// which an admin call reaches a kernel thread.
struct AdminLine {
    shared: Arc<Shared>,
}

impl AdminSource for AdminLine {
    fn authenticate(
        &self,
        certificate: &rustls::pki_types::CertificateDer<'_>,
        source: SocketAddr,
    ) -> Result<Caller, AdminError> {
        let names = match tls::identities(certificate) {
            Ok(names) => names,
            Err(e) => {
                tracing::warn!(
                    target: "latticedb::security",
                    event = "security.client_certificate_unreadable",
                    reason = %e,
                    "a verified client certificate the identity reader cannot walk"
                );
                Vec::new()
            }
        };
        let mut engine = locked(&self.shared.auth);
        let decision = names
            .iter()
            .find_map(|name| {
                engine
                    .authenticate_admin(name, &source.ip().to_string())
                    .ok()
            })
            .ok_or_else(|| AdminError::Denied {
                subject: String::new(),
                reason: "no rule on listener `admin` admits this client certificate".into(),
            });
        match decision {
            Ok(decision) => {
                tracing::info!(
                    target: "latticedb::admin",
                    event = "admin.auth",
                    outcome = "allowed",
                    subject = %decision.subject,
                    source = %source.ip(),
                    "a client certificate admitted on the admin listener"
                );
                Ok(Caller {
                    subject: decision.subject,
                    source,
                    scopes: decision.scope_ceiling,
                })
            }
            Err(e) => {
                tracing::info!(
                    target: "latticedb::admin",
                    event = "admin.auth",
                    outcome = "denied",
                    source = %source.ip(),
                    reason = %e,
                    "a client certificate refused on the admin listener"
                );
                Err(e)
            }
        }
    }

    fn databases(&self) -> Vec<String> {
        self.shared.databases.keys().cloned().collect()
    }

    fn call(
        &self,
        caller: &Caller,
        key: &str,
        call: AdminCall,
        deadline: Instant,
    ) -> Result<AdminAnswer, AdminError> {
        match call {
            AdminCall::Status | AdminCall::Metrics => self.ask(key, call, deadline),
            AdminCall::PlanSchemaTxn { ops } => {
                let db = self.database(key)?;
                // The wire's own decoder (§12.33): one encoding of the ops.
                let ops = lattice_wire::schema::decode_ops(&ops).map_err(|e| {
                    AdminError::InvalidArgument(format!("{}: {}", e.hint, e.detail))
                })?;
                // Grant-checked like a wire session, under the rule's bound:
                // the kernel checks `administer` as a schema txn would, and
                // journals a refusal.
                let subject = Subject::scoped(caller.subject.clone(), ceiling_of(&caller.scopes));
                let (tx, rx) = sync_channel(1);
                queue(
                    &db.requests,
                    Request::AdminPlan {
                        subject,
                        ops,
                        reply: tx,
                    },
                    key,
                )?;
                answer(rx.recv_timeout(left(deadline)), key)
            }
            AdminCall::ReloadPolicyTable => {
                self.require_administer(caller)?;
                let path = self.shared.policy_table_path.clone().ok_or_else(|| {
                    AdminError::Internal(
                        "the Host was started without `auth.policy_table_path`: nothing to re-read"
                            .into(),
                    )
                })?;
                // A table that does not load leaves the one in force.
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| AdminError::InvalidArgument(format!("{}: {e}", path.display())))?;
                let table = PolicyTable::from_toml(&text).map_err(AdminError::InvalidArgument)?;
                let rules = table.rules.len();
                locked(&self.shared.auth).policy = table;
                tracing::info!(
                    target: "latticedb::admin",
                    event = "admin.reload_config",
                    subject = %caller.subject,
                    rules,
                    "the policy table re-read; new connections match against it"
                );
                Ok(AdminAnswer::PolicyRules(rules))
            }
            AdminCall::ListSubjects => {
                // Who the Host can authenticate: by password, by certificate,
                // by peer credentials — the maps' values, each once.
                let engine = locked(&self.shared.auth);
                let mut subjects: BTreeSet<String> =
                    engine.scram_verifiers.keys().cloned().collect();
                subjects.extend(engine.cert_map.values().cloned());
                subjects.extend(engine.uds_map.values().cloned());
                Ok(AdminAnswer::Subjects(subjects.into_iter().collect()))
            }
            AdminCall::TriggerCompaction => {
                self.require_administer(caller)?;
                let db = self.database(key)?;
                let (tx, rx) = sync_channel(1);
                queue(&db.requests, Request::AdminCheckpoint { reply: tx }, key)?;
                let answer = answer(rx.recv_timeout(left(deadline)), key)?;
                if let AdminAnswer::Checkpoint(Some(checkpoint)) = &answer {
                    tracing::info!(
                        target: "latticedb::admin",
                        event = "admin.compact",
                        subject = %caller.subject,
                        database = %key,
                        generation = checkpoint.generation,
                        snapshot_id = checkpoint.snapshot_id,
                        created_lsn = checkpoint.created_lsn,
                        "the explicit checkpoint ran"
                    );
                }
                Ok(answer)
            }
        }
    }
}

impl AdminLine {
    /// A read answered by the kernel thread itself: the standing, or the
    /// counters.
    fn ask(
        &self,
        key: &str,
        call: AdminCall,
        deadline: Instant,
    ) -> Result<AdminAnswer, AdminError> {
        let db = self.database(key)?;
        let (tx, rx) = sync_channel(1);
        queue(&db.requests, Request::Admin { call, reply: tx }, key)?;
        answer(rx.recv_timeout(left(deadline)), key)
    }

    /// The served database `key` names.
    fn database(&self, key: &str) -> Result<Arc<Db>, AdminError> {
        self.shared
            .databases
            .get(key)
            .cloned()
            .ok_or_else(|| AdminError::NotFound(format!("no database `{key}` is served")))
    }

    /// The two control actions need `administer` — the rule's bound, which
    /// traveled with the connection. (The dry run is the kernel's own check,
    /// journaled.)
    fn require_administer(&self, caller: &Caller) -> Result<(), AdminError> {
        if caller.scopes.iter().any(|scope| scope == "administer") {
            return Ok(());
        }
        Err(AdminError::Denied {
            subject: caller.subject.clone(),
            reason: "the `administer` scope is required".into(),
        })
    }
}

/// A request onto a database's bounded queue: full or gone, by name.
fn queue(requests: &SyncSender<Request>, request: Request, key: &str) -> Result<(), AdminError> {
    match requests.try_send(request) {
        Ok(()) => Ok(()),
        Err(std::sync::mpsc::TrySendError::Full(_)) => Err(AdminError::Unavailable(format!(
            "the kernel thread of `{key}` has a full queue"
        ))),
        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => Err(AdminError::Unavailable(
            format!("the kernel thread of `{key}` is gone"),
        )),
    }
}

/// What is left of a call's budget.
fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// A kernel thread's answer, or its silence, by name.
fn answer(
    received: Result<Result<AdminAnswer, AdminError>, std::sync::mpsc::RecvTimeoutError>,
    key: &str,
) -> Result<AdminAnswer, AdminError> {
    match received {
        Ok(answer) => answer,
        Err(_) => Err(AdminError::Unavailable(format!(
            "the kernel thread of `{key}` did not answer in time"
        ))),
    }
}

/// A dry run's op in the admin plane's terms.
fn op_plan_of(result: lattice_schema::txn::OpResult) -> lattice_admin::OpPlan {
    let (rule, path) = result
        .r13
        .map(|violation| (violation.rule.to_owned(), violation.path))
        .unwrap_or_default();
    lattice_admin::OpPlan {
        op_index: result.op_index as u32,
        accepted: result.accepted,
        error: result.error.map(|e| e.to_string()).unwrap_or_default(),
        rule,
        path,
    }
}

/// A kernel refusal in the admin plane's terms: the code's class, the
/// registry's own text.
fn admin_error_of(subject: &str, e: &KernelError) -> AdminError {
    match e.code {
        codes::FORBIDDEN => AdminError::Denied {
            subject: subject.to_owned(),
            reason: e.hint.clone(),
        },
        codes::NOT_FOUND => AdminError::NotFound(e.hint.clone()),
        codes::INTERNAL => AdminError::Internal(e.to_string()),
        _ => AdminError::InvalidArgument(format!("{} ({})", e.hint, codes::name(e.code))),
    }
}

/// The standing in the admin plane's terms.
fn standing_of(standing: lattice_tx::Standing) -> DatabaseStatus {
    DatabaseStatus {
        last_lsn: standing.last_lsn,
        checkpoint: standing.checkpoint.map(|checkpoint| StandingCheckpoint {
            generation: checkpoint.generation,
            snapshot_id: checkpoint.snapshot_id,
            parts: checkpoint.parts,
            created_lsn: checkpoint.created_lsn,
        }),
        journal_bytes_since_checkpoint: standing.journal_bytes_since_checkpoint,
        lsns_since_checkpoint: standing.lsns_since_checkpoint,
        checkpoints_auto: standing.checkpoints_auto,
        checkpoint_failures: standing.checkpoint_failures,
    }
}

struct Shared {
    auth: Mutex<AuthEngine>,
    hot: Arc<Mutex<HotOptions>>,
    options: ServeOptions,
    next_session: Mutex<u64>,
    sessions_per_subject: Mutex<BTreeMap<String, u32>>,
    stopping: Arc<AtomicBool>,
    /// The served databases, by key.
    databases: BTreeMap<String, Arc<Db>>,
}

impl Shared {
    /// The hot-reloadable parameters as they stand.
    fn hot(&self) -> HotOptions {
        *locked(&self.hot)
    }
}

impl std::ops::Deref for Shared {
    type Target = ServeOptions;
    fn deref(&self) -> &ServeOptions {
        &self.options
    }
}

enum Acceptor {
    Uds(UnixListener),
    Tcp(TcpListener),
}

enum Stream {
    Uds(UnixStream),
    Tcp(TcpStream),
    Tls(Box<TlsStream>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Uds(s) => s.read(buf),
            Stream::Tcp(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Uds(s) => s.write(buf),
            Stream::Tcp(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Uds(s) => s.flush(),
            Stream::Tcp(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

impl Stream {
    /// The descriptor `poll(2)` waits on — the socket under the framing.
    fn fd(&self) -> std::os::unix::io::RawFd {
        match self {
            Stream::Uds(s) => s.as_raw_fd(),
            Stream::Tcp(s) => s.as_raw_fd(),
            Stream::Tls(s) => s.fd(),
        }
    }

    /// Whether a `read` can go ahead without the socket: a stream under
    /// TLS holds plaintext, or the peer's close, that `poll(2)` cannot see.
    fn buffered(&self) -> bool {
        match self {
            Stream::Uds(_) | Stream::Tcp(_) => false,
            Stream::Tls(s) => s.buffered(),
        }
    }

    /// The connection's TLS state (§4, §12.25): `None` without TLS;
    /// `Require` under STARTTLS; `VerifyCa` when the client presented a
    /// certificate the host CA verified.
    fn tls_state(&self) -> TlsState {
        match self {
            Stream::Uds(_) | Stream::Tcp(_) => TlsState::None,
            Stream::Tls(s) => match s.peer_certificate() {
                Some(_) => TlsState::VerifyCa,
                None => TlsState::Require,
            },
        }
    }

    /// The binder of the client's certificate (§12.38): SHA-256 of the DER
    /// of a certificate the host CA verified — `None` without one.
    fn tls_binder(&self) -> Option<[u8; 32]> {
        let Stream::Tls(s) = self else {
            return None;
        };
        s.peer_certificate()
            .map(|cert| lattice_wire::pooler::binder_of(&cert))
    }

    /// The identities the client's certificate offers the identity map
    /// (§4: CN or SAN URI) — none without a certificate.
    fn tls_identities(&self) -> Vec<String> {
        let Stream::Tls(s) = self else {
            return Vec::new();
        };
        let Some(cert) = s.peer_certificate() else {
            return Vec::new();
        };
        match tls::identities(&cert) {
            Ok(names) => names,
            Err(e) => {
                tracing::warn!(
                    target: "latticedb::security",
                    event = "security.client_certificate_unreadable",
                    reason = %e,
                    "a verified client certificate the identity reader cannot walk"
                );
                Vec::new()
            }
        }
    }

    /// STARTTLS (§12.25): the TLS handshake follows the frame at once, in
    /// `budget`; a handshake that fails or stalls ends the connection.
    fn start_tls(
        &mut self,
        config: Arc<rustls::ServerConfig>,
        budget: Duration,
    ) -> Result<(), String> {
        let Stream::Tcp(sock) = self else {
            return Ok(());
        };
        // The TLS stream takes a second descriptor of the same socket, and
        // then replaces the plain one in place: the connection thread keeps
        // the stream it started with (a fault close is closed through it).
        let second = sock.try_clone().map_err(|e| e.to_string())?;
        let tls = TlsStream::accept(second, config, budget).map_err(|e| e.to_string())?;
        drop(std::mem::replace(self, Stream::Tls(Box::new(tls))));
        Ok(())
    }

    /// The kernel's credentials for the peer — `SO_PEERCRED`, the
    /// `(pid, uid, gid)` triple SPEC-02 §4 names as SCM_CREDENTIALS, taken
    /// by the kernel at connect time: a client cannot forge it. Returns
    /// `(uid, pid)`. UDS only.
    fn peer_cred(&self) -> std::io::Result<(u32, u32)> {
        let Stream::Uds(s) = self else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "no peer credentials on TCP",
            ));
        };
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as u32;
        // SAFETY: the descriptor is open; `cred` is a zeroed `ucred` and
        // `len` its size — exactly what `getsockopt(SO_PEERCRED)` expects.
        let rc = unsafe {
            libc::getsockopt(
                s.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (len as usize) < std::mem::size_of::<libc::ucred>() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "SO_PEERCRED returned a short ucred",
            ));
        }
        let pid = u32::try_from(cred.pid).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "a negative peer pid")
        })?;
        Ok((cred.uid, pid))
    }
}

/// Whether `fd` is readable within `timeout` — `false` when it is not.
fn wait_readable(fd: std::os::unix::io::RawFd, timeout: Duration) -> Result<bool, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        let mut fds = [libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        }];
        // SAFETY: one initialized pollfd, count 1.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, millis(remaining)) };
        if ready < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.to_string());
        }
        if ready > 0 {
            return Ok(true);
        }
    }
}

/// A named thread of the listener, joined or detached by its handle.
fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>, ServeError> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .map_err(|e| ServeError::Io(e.to_string()))
}

fn accept_loop(acceptor: Acceptor, shared: Arc<Shared>) {
    loop {
        let (mut stream, listener, source) = match &acceptor {
            Acceptor::Uds(l) => match l.accept() {
                Ok((s, _)) => (
                    Stream::Uds(s),
                    "uds",
                    shared.uds_path.to_string_lossy().into_owned(),
                ),
                Err(e) => {
                    if shared.stopping.load(Ordering::SeqCst) {
                        break;
                    }
                    tracing::warn!(target: "latticedb::host", event = "host.accept_failed", listener = "uds", reason = %e);
                    continue;
                }
            },
            Acceptor::Tcp(l) => match l.accept() {
                Ok((s, peer)) => {
                    // A reply and the frames behind it go out back to back
                    // (SPEC-02 §5, DEC-36): Nagle would hold the second
                    // until the client's delayed ACK — 40 ms a pair (ED-69).
                    // The same socket carries STARTTLS.
                    if let Err(e) = s.set_nodelay(true) {
                        tracing::warn!(target: "latticedb::host", event = "host.accept_failed", listener = "tcp", reason = %e);
                        continue;
                    }
                    (Stream::Tcp(s), "tcp", peer.ip().to_string())
                }
                Err(e) => {
                    if shared.stopping.load(Ordering::SeqCst) {
                        break;
                    }
                    tracing::warn!(target: "latticedb::host", event = "host.accept_failed", listener = "tcp", reason = %e);
                    continue;
                }
            },
        };
        if shared.stopping.load(Ordering::SeqCst) {
            break;
        }
        let shared = Arc::clone(&shared);
        if let Err(e) = std::thread::Builder::new()
            .name("latticedb-conn".into())
            .spawn(move || {
                // A fault close is graceful (§4, DEC-51): the budget is the
                // keepalive's, taken before the stream is served.
                let budget = shared.hot().budget();
                if let Err(reason) = serve_connection(&mut stream, listener, source, shared) {
                    tracing::debug!(target: "latticedb::host", event = "host.connection_closed", %reason);
                }
                if LAST_WAS_ERROR.with(|last| last.get()) {
                    close_after_fault(&mut stream, budget);
                }
            })
        {
            tracing::error!(target: "latticedb::host", event = "host.connection_spawn_failed", reason = %e);
        }
    }
}

// The registries live in the wire crate and are pinned to the spec by
// `lattice-wire` registry_golden (SPEC-02 §12.19, §12.22, §12.23).

/// Events read from the kernel per watch per committed unit — a fixed
/// internal batch, not a tunable.
const EVENT_PAGE: usize = 64;

fn error_payload(request_id: u64, code: u16, hint: &str, detail: &str) -> Vec<u8> {
    let mut t = TlvMap::new();
    t.put_u64(REQUEST_ID, request_id);
    t.put(ERROR_CODE, code.to_le_bytes().to_vec());
    t.put_str(ERROR_HINT, hint);
    t.put_str(ERROR_DETAIL, detail);
    t.encode()
}

fn error_from(request_id: u64, e: &KernelError) -> Vec<u8> {
    error_payload(request_id, e.code, &e.hint, &e.detail)
}

/// The kernel error an ERROR payload names.
fn error_of(payload: &[u8]) -> KernelError {
    let t = TlvMap::decode(payload).ok();
    let code = t
        .as_ref()
        .and_then(|t| t.get(ERROR_CODE))
        .and_then(|b| <[u8; 2]>::try_from(b).ok())
        .map(u16::from_le_bytes)
        .unwrap_or(codes::INTERNAL);
    let text = |tag: u16| {
        t.as_ref()
            .and_then(|t| t.get_str(tag))
            .unwrap_or("")
            .to_string()
    };
    KernelError::new(code, text(ERROR_HINT), text(ERROR_DETAIL))
}

fn le_u32(t: &TlvMap, tag: u16) -> Option<u32> {
    let v = t.get(tag)?;
    if v.len() != 4 {
        return None;
    }
    Some(u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
}

/// How a read ended before it had everything.
enum Wait {
    Filled,
    Eof,
    Idle,
    Woken,
    /// A frame had begun and did not complete in its budget.
    Stalled,
}

/// Read `buf` whole — the start of a frame. While nothing has arrived the
/// read waits up to `idle` and then says [`Wait::Idle`] (a keepalive tick),
/// or [`Wait::Woken`] when the session's pipe fires. From its first byte the
/// frame has `budget` to complete: a keepalive tick never cuts it — a
/// partial read is never thrown away, the stream never desyncs — and past
/// the budget it is [`Wait::Stalled`].
fn read_exact_wake(
    stream: &mut Stream,
    wake: Option<&UnixStream>,
    buf: &mut [u8],
    idle: Duration,
    budget: Duration,
) -> Result<Wait, std::io::Error> {
    let started = Instant::now();
    let mut began: Option<Instant> = None;
    let mut filled = 0;
    while filled < buf.len() {
        let deadline = began.map_or(started + idle, |b| b + budget);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(if filled == 0 {
                Wait::Idle
            } else {
                Wait::Stalled
            });
        }
        // Under TLS the rest of a frame may already be decrypted in the
        // connection — `poll(2)` cannot say so; the socket is waited on
        // only when nothing is held.
        let mut readable = stream.buffered();
        if !readable {
            let mut fds = [
                libc::pollfd {
                    fd: stream.fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake.map_or(-1, UnixStream::as_raw_fd),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: `fds` is an array of two initialized pollfd records
            // and the count matches; `poll` only reads and updates them.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, millis(remaining)) };
            if ready < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if ready == 0 {
                continue;
            }
            if let (0, Some(mut pipe), true) = (filled, wake, fds[1].revents & libc::POLLIN != 0) {
                // The kernel pushed events: drain the pipe and say so, at
                // this frame boundary only.
                let mut sink = [0u8; 256];
                while let Ok(n) = pipe.read(&mut sink) {
                    if n < sink.len() {
                        break;
                    }
                }
                return Ok(Wait::Woken);
            }
            readable = fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0;
        }
        if readable {
            match stream.read(&mut buf[filled..]) {
                Ok(0) => return Ok(Wait::Eof),
                Ok(n) => {
                    began.get_or_insert_with(Instant::now);
                    filled += n;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e),
            }
        }
    }
    Ok(Wait::Filled)
}

/// The rest of a frame that has begun: no idle tick, no wake — `deadline`
/// to complete, then [`Wait::Stalled`].
fn read_rest(
    stream: &mut Stream,
    buf: &mut [u8],
    deadline: Instant,
) -> Result<Wait, std::io::Error> {
    let mut filled = 0;
    while filled < buf.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(Wait::Stalled);
        }
        // As above: what the connection already holds needs no socket.
        let mut readable = stream.buffered();
        if !readable {
            let mut fds = [libc::pollfd {
                fd: stream.fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            // SAFETY: one initialized pollfd, count 1.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, millis(remaining)) };
            if ready < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if ready == 0 {
                continue;
            }
            readable = fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0;
        }
        if readable {
            match stream.read(&mut buf[filled..]) {
                Ok(0) => return Ok(Wait::Eof),
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e),
            }
        }
    }
    Ok(Wait::Filled)
}

/// A duration for `poll(2)`'s milliseconds, saturating at its maximum.
fn millis(d: Duration) -> libc::c_int {
    i32::try_from(d.as_millis()).unwrap_or(i32::MAX)
}

/// Read exactly one frame: the 5-byte header decides the length and the
/// bound before any body is read (an over-bound frame is refused without
/// reading its body — the stream is desynced anyway). `idle` is the
/// keepalive interval between frames; `budget` — the keepalive budget,
/// interval × misses — is what a begun frame gets to complete.
fn read_frame(
    stream: &mut Stream,
    wake: Option<&UnixStream>,
    max_frame: u64,
    idle: Duration,
    budget: Duration,
) -> Result<Frame, ReadFault> {
    let mut header = [0u8; HEADER_LEN];
    match read_exact_wake(stream, wake, &mut header, idle, budget) {
        Ok(Wait::Filled) => {}
        Ok(Wait::Eof) => return Err(ReadFault::Closed("the connection ended".into())),
        Ok(Wait::Idle) => return Err(ReadFault::Idle),
        Ok(Wait::Woken) => return Err(ReadFault::Woken),
        Ok(Wait::Stalled) => {
            return Err(ReadFault::Closed(
                "a frame began and did not complete in the keepalive budget".into(),
            ));
        }
        Err(e) => return Err(ReadFault::Closed(e.to_string())),
    }
    // The HTTP/2 client preface on a data-plane listener (WPT-1.2) begins as
    // a wire frame of type 0x50 with an impossible length: refused by name,
    // nothing of it executed.
    if header == HTTP2_PREFACE[..HEADER_LEN] {
        let mut rest = [0u8; HTTP2_PREFACE.len() - 5];
        if matches!(
            read_rest(stream, &mut rest, Instant::now() + budget),
            Ok(Wait::Filled)
        ) && rest == HTTP2_PREFACE[5..]
        {
            return Err(ReadFault::Refused(
                codes::WRONG_PLANE,
                WRONG_PLANE_HINT.into(),
            ));
        }
    }
    let len = check_frame_bound(&header, max_frame)
        .map_err(|e| ReadFault::Refused(frame_code(&e), e.to_string()))?;
    let mut payload = vec![0u8; len as usize];
    match read_rest(stream, &mut payload, Instant::now() + budget) {
        Ok(Wait::Filled) => {}
        Ok(Wait::Eof) => return Err(ReadFault::Closed("the frame was cut short".into())),
        Ok(Wait::Stalled) => {
            return Err(ReadFault::Closed(
                "a frame's body did not arrive in the keepalive budget".into(),
            ));
        }
        Ok(Wait::Idle) | Ok(Wait::Woken) => {
            return Err(ReadFault::Closed("the frame's body did not arrive".into()));
        }
        Err(e) => return Err(ReadFault::Closed(e.to_string())),
    }
    parse_frame(header[0], payload).map_err(|e| ReadFault::Refused(frame_code(&e), e.to_string()))
}

/// A handshake read: no session yet, so no wakeup pipe to watch — a
/// `Woken` cannot occur here and is reported as the fault it would be.
fn read_handshake(
    stream: &mut Stream,
    max_frame: u64,
    timeout: Duration,
) -> Result<Frame, ReadFault> {
    read_frame(stream, None, max_frame, timeout, timeout).map_err(|fault| match fault {
        ReadFault::Woken => ReadFault::Closed("a wake without a wakeup pipe".into()),
        other => other,
    })
}

/// The HTTP/2 client connection preface (RFC 9113 §3.2.1): what a gRPC
/// client sends first to the data plane's listener.
const HTTP2_PREFACE: [u8; 24] = *b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// The registry code's text on a data-plane listener (§12.41).
const WRONG_PLANE_HINT: &str =
    "this is a data-plane listener: the admin plane is gRPC/HTTP2 on its own listener";

fn frame_code(e: &FrameError) -> u16 {
    match e {
        FrameError::FrameTooLarge { .. } => codes::FRAME_TOO_LARGE,
        _ => codes::CAPABILITY_MISMATCH,
    }
}

enum ReadFault {
    Idle,
    /// The kernel pushed events for this session: drain them, then read on.
    Woken,
    Closed(String),
    /// Refused before execution: the registry code and the text.
    Refused(u16, String),
}

impl std::fmt::Display for ReadFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Idle => f.write_str("the read timed out"),
            Self::Woken => f.write_str("a wake without a wakeup pipe"),
            Self::Closed(reason) => f.write_str(reason),
            Self::Refused(_, text) => f.write_str(text),
        }
    }
}

thread_local! {
    /// Whether the last frame this connection sent was an ERROR: the mark of
    /// a fault close (SPEC-02 §4, DEC-51), read once the connection is
    /// served — then the peer is let to read it (`close_after_fault`). One
    /// connection thread, one flag: nothing else writes a connection's
    /// frames.
    static LAST_WAS_ERROR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn send(stream: &mut Stream, frame: &Frame) -> Result<(), String> {
    stream
        .write_all(&frame.encode())
        .map_err(|e| format!("send: {e}"))?;
    LAST_WAS_ERROR.with(|last| last.set(frame.frame_type == FrameType::Error));
    Ok(())
}

/// The buffer a fault close reads into: a scratch area of the socket's own
/// size class — no behaviour depends on it (DEC-51).
const DRAIN_BYTES: usize = 8 * 1024;

/// Close a connection that ended with an ERROR (SPEC-02 §4, DEC-51). The
/// writing side goes first, so the peer reads its ERROR and then the end of
/// the stream; whatever the peer still has in flight is read and discarded,
/// until it closes or `budget` ends — the keepalive's, no parameter added.
/// A socket closed with input unread sends a reset, and the peer loses the
/// ERROR it was owed: a frame refused from its header alone, commands
/// pipelined behind a fault (BACKLOG ED-86).
fn close_after_fault(stream: &mut Stream, budget: Duration) {
    let half = match stream {
        Stream::Tls(tls) => tls.close_write(),
        Stream::Uds(s) => s.shutdown(std::net::Shutdown::Write),
        Stream::Tcp(s) => s.shutdown(std::net::Shutdown::Write),
    };
    if let Err(e) = half {
        tracing::debug!(
            target: "latticedb::host",
            event = "host.fault_close_unsaid",
            reason = %e
        );
        return;
    }
    let began = Instant::now();
    let mut sink = [0u8; DRAIN_BYTES];
    while began.elapsed() < budget {
        match wait_readable(stream.fd(), budget.saturating_sub(began.elapsed())) {
            Ok(true) => {}
            Ok(false) | Err(_) => break,
        }
        // SAFETY: `sink` is a live, writable slice of the length passed.
        let n = unsafe { libc::recv(stream.fd(), sink.as_mut_ptr().cast(), sink.len(), 0) };
        if n > 0 {
            continue;
        }
        if n == 0 {
            break;
        }
        // A signal before anything was read is the only error worth another try.
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            break;
        }
    }
}

/// The outgoing side of one connection: what may go out is bounded by the
/// client's credit; what may not waits in order and is never dropped (§6,
/// §12.21 — replies and events alike).
struct Outbox {
    frames: u32,
    bytes: u64,
    queue: VecDeque<Frame>,
}

impl Outbox {
    fn new(frames: u32, bytes: u64) -> Self {
        Self {
            frames,
            bytes,
            queue: VecDeque::new(),
        }
    }

    /// Queue the frame; the one to send now, if credit allows.
    fn push(&mut self, frame: Frame) -> Option<Frame> {
        self.queue.push_back(frame);
        self.pop_ready()
    }

    fn pop_ready(&mut self) -> Option<Frame> {
        let cost = self.queue.front()?.encode().len() as u64;
        if self.frames == 0 || self.bytes < cost {
            return None;
        }
        self.frames -= 1;
        self.bytes -= cost;
        self.queue.pop_front()
    }

    /// Whether the window can take this frame whole, bytes and all.
    fn accepts(&self, frame: &Frame) -> bool {
        let cost = frame.encode().len() as u64;
        self.frames >= 1 && self.bytes >= cost
    }

    /// The client's grant (§6): the window is the client's to set.
    fn grant(&mut self, frames: u32, bytes: u64) {
        self.frames = self.frames.saturating_add(frames);
        self.bytes = self.bytes.saturating_add(bytes);
    }
}

/// Flush everything credit now allows; the queue keeps the rest.
fn flush(
    stream: &mut Stream,
    outbox: &mut Outbox,
    sent: &mut BTreeMap<u64, u64>,
) -> Result<(), String> {
    while let Some(frame) = outbox.pop_ready() {
        send(stream, &frame)?;
        note_sent(&frame, sent);
    }
    Ok(())
}

/// An EVENT that left the connection is delivered: its epoch is what the
/// watch resumes from.
fn note_sent(frame: &Frame, sent: &mut BTreeMap<u64, u64>) {
    if let Some((watch, epoch)) = event_of(frame) {
        sent.insert(watch, epoch);
    }
}

/// One session's watch queue (§12.21): the listener's own holding area,
/// filled by the kernel thread, bounded by the subscriber's credit. A
/// subscriber whose window is full STALLS — its watch keeps its place and
/// nothing is dropped — until the kernel's cache no longer holds that place;
/// then it is told (`lost`), never truncated.
struct WatchQueue {
    events: VecDeque<(u64, WatchEvent)>,
    /// Events still held for this subscriber before it stalls.
    room: usize,
    /// Watches the cache could no longer continue: the connection is told
    /// `RESUME_EXPIRED` for each, by name.
    lost: Vec<u64>,
    /// Notices for the connection (§6's `WATCH_PAUSED`): the watch, and
    /// what happened to it. Control frames: they go out whatever the credit.
    notices: VecDeque<(u64, u16)>,
    /// The request a CANCEL named (§5), once read by the connection.
    cancel: Option<u64>,
    /// The write end of the connection's wakeup pipe (nonblocking): a byte
    /// whenever events arrive for an idle connection.
    wake: Option<UnixStream>,
}

impl WatchQueue {
    fn new(room: usize, wake: Option<UnixStream>) -> Self {
        Self {
            events: VecDeque::new(),
            room,
            lost: Vec::new(),
            notices: VecDeque::new(),
            cancel: None,
            wake,
        }
    }

    /// Flag a CANCEL for the connection and wake it (§5).
    fn flag_cancel(&mut self, target: u64) {
        self.cancel = Some(target);
        self.wake();
    }

    /// Tell the connection something waits for it.
    fn wake(&mut self) {
        if let Some(pipe) = self.wake.as_mut()
            && let Err(e) = pipe.write(&[1])
            && e.kind() != std::io::ErrorKind::WouldBlock
            && e.kind() != std::io::ErrorKind::BrokenPipe
        {
            tracing::debug!(target: "latticedb::host", event = "host.wake_failed", reason = %e);
        }
    }

    /// Hold one event; `false` = no room (the subscriber stalls).
    fn push(&mut self, watch_id: u64, event: WatchEvent) -> bool {
        if self.room == 0 {
            return false;
        }
        self.room -= 1;
        self.events.push_back((watch_id, event));
        true
    }

    fn renew(&mut self, frames: u32) {
        self.room = self.room.saturating_add(frames as usize);
    }
}

/// The project's one answer to a poisoned lock: the data is recovered, the
/// panic that poisoned it is a sibling thread's, already logged.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

/// The address a PROXY v2 header names, without its port — the form of a
/// direct TCP connection's `source` (`[v6]:port`, `v4:port`, `local`).
fn address_of(peer: &str) -> &str {
    if let Some(v6) = peer.strip_prefix('[') {
        v6.split_once(']').map_or(peer, |(addr, _)| addr)
    } else {
        peer.rsplit_once(':').map_or(peer, |(addr, _)| addr)
    }
}

/// What precedes HELLO on a TCP connection (§12.20, §12.25). Behind a
/// sender of PROXY v2 headers (`network.proxy_protocol`) the header comes
/// first and the address it names is the connection's source. Elsewhere
/// the signature is the footgun (WPT-3.3): the connection closes at once,
/// by name, and no byte of it reaches a frame parser.
fn proxy_head(
    stream: &mut Stream,
    shared: &Shared,
    peer: String,
    budget: Duration,
) -> Result<String, String> {
    // The v2 header: the 12-byte signature, then the version/command byte,
    // the family/protocol byte and the 16-bit length (§12.20).
    let head = PROXY_V2_SIGNATURE.len() + 4;
    if shared.proxy_protocol {
        let mut whole = vec![0u8; head];
        // The waits name themselves: which read, and how it ended.
        let why = |read: &str, wait: Wait| match wait {
            Wait::Idle => format!("no {read} before the keepalive budget ran out"),
            Wait::Stalled => format!("a {read} began and did not complete in the keepalive budget"),
            Wait::Woken => format!("a wake while reading the {read}"),
            Wait::Eof | Wait::Filled => format!("the connection ended before the {read}"),
        };
        match read_exact_wake(stream, None, &mut whole, budget, budget) {
            Ok(Wait::Filled) => {}
            Ok(wait) => return Err(why("PROXY v2 header", wait)),
            Err(e) => return Err(e.to_string()),
        }
        let Some(len) = whole
            .get(14..16)
            .and_then(|b| <[u8; 2]>::try_from(b).ok())
            .map(u16::from_be_bytes)
        else {
            return Err("a PROXY v2 header without its length".into());
        };
        let declared = head + usize::from(len);
        whole.resize(declared, 0);
        match read_rest(stream, &mut whole[head..], Instant::now() + budget) {
            Ok(Wait::Filled) => {}
            Ok(wait) => return Err(why("rest of the PROXY v2 header", wait)),
            Err(e) => return Err(e.to_string()),
        }
        return strip_proxy_v2(&whole)
            .map_err(|e| {
                tracing::warn!(
                    target: "latticedb::host",
                    event = "host.proxy_v2_refused",
                    peer = %peer,
                    reason = %e,
                    "a PROXY v2 header the listener could not read"
                );
                format!("PROXY_V2_REFUSED: {e}")
            })
            .map(|(named, consumed)| {
                debug_assert_eq!(consumed, whole.len());
                address_of(&named).to_string()
            });
    }
    // The footgun guard: the first bytes are peeked, never read — a
    // connection that is not a header proceeds untouched.
    let mut seen = 0usize;
    let mut peeked = [0u8; PROXY_V2_SIGNATURE.len()];
    loop {
        if !wait_readable(stream.fd(), budget)? {
            return Ok(peer);
        }
        // SAFETY: `peeked[seen..]` is a live, writable slice of the buffer
        // and its length is the count passed; MSG_PEEK consumes nothing.
        let n = unsafe {
            libc::recv(
                stream.fd(),
                peeked[seen..].as_mut_ptr().cast(),
                peeked.len() - seen,
                libc::MSG_PEEK,
            )
        };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.to_string());
        }
        let n = usize::try_from(n).map_err(|_| "recv returned a negative count")?;
        if n == 0 {
            return Err("the connection ended before HELLO".into());
        }
        if peeked[..seen + n] != PROXY_V2_SIGNATURE[..seen + n] {
            return Ok(peer);
        }
        seen += n;
        if seen == peeked.len() {
            tracing::warn!(
                target: "latticedb::host",
                event = "host.proxy_v2_unexpected",
                peer = %peer,
                "PROXY_V2_UNEXPECTED: a PROXY v2 header on a listener without network.proxy_protocol"
            );
            return Err("PROXY_V2_UNEXPECTED".into());
        }
    }
}

fn serve_connection(
    stream: &mut Stream,
    listener: &'static str,
    source: String,
    shared: Arc<Shared>,
) -> Result<(), String> {
    let max_frame = shared.max_frame_bytes;
    // The handshake gets the keepalive budget: interval × misses.
    let handshake_timeout = shared.hot().budget();
    // -- PROXY v2 comes before HELLO on a TCP connection (§12.20).
    let source = if listener == "tcp" {
        proxy_head(stream, &shared, source, handshake_timeout)?
    } else {
        source
    };
    // -- HELLO: the version gate, the capabilities, the database.
    let hello = match read_handshake(stream, max_frame, handshake_timeout) {
        Ok(f) => f,
        Err(ReadFault::Idle) => return Err("no HELLO in time".into()),
        Err(e @ (ReadFault::Closed(_) | ReadFault::Woken)) => {
            return Err(e.to_string());
        }
        Err(ReadFault::Refused(code, text)) => {
            if code == codes::WRONG_PLANE {
                tracing::info!(
                    target: "latticedb::host",
                    event = "host.wrong_plane",
                    listener,
                    "HTTP/2 arrived on a data-plane listener: refused WRONG_PLANE"
                );
            }
            let _ = send(
                stream,
                &Frame::new(FrameType::Error, error_payload(0, code, &text, "")),
            );
            return Err(text);
        }
    };
    if hello.frame_type == FrameType::Cancel {
        // A control connection (§5): CANCEL may come on a connection of its
        // own — either transport — proving its right with the session's
        // secret.
        return bare_cancel(stream, &shared, hello);
    }
    if hello.frame_type != FrameType::Hello {
        let _ = send(
            stream,
            &Frame::new(
                FrameType::Error,
                error_payload(0, codes::CAPABILITY_MISMATCH, "expected HELLO", ""),
            ),
        );
        return Err("the first frame is HELLO".into());
    }
    let tlv = match TlvMap::decode_request(&hello.payload) {
        Ok(t) => t,
        Err(e) => {
            let _ = send(
                stream,
                &Frame::new(
                    FrameType::Error,
                    error_payload(0, codes::INVALID_KEY, "HELLO", &e.to_string()),
                ),
            );
            return Err(format!("HELLO: {e}"));
        }
    };
    let request_id = tlv.request_id_value().unwrap_or(0);
    let database = tlv.get_str(DATABASE).unwrap_or("").to_string();
    let Some(db) = shared.databases.get(&database).cloned() else {
        let _ = send(
            stream,
            &Frame::new(
                FrameType::Error,
                error_payload(request_id, codes::NOT_FOUND, "unknown database", &database),
            ),
        );
        return Err("unknown database".into());
    };
    // The host advertises what it carries: pipelining, watches and resume
    // across connections (§12.23), Arrow bulk reads (§12.13), and STARTTLS on a TCP listener that
    // carries a certificate (§12.25); Arrow waits for T-406.
    let server_caps = Capabilities(
        Capabilities::PIPELINE
            | Capabilities::WATCH
            | Capabilities::RESUME
            | Capabilities::ARROW
            | if listener == "tcp" && shared.tls.is_some() {
                Capabilities::STARTTLS
            } else {
                0
            },
    );
    let negotiated = match process_hello(
        le_u32(&tlv, PROTOCOL_VERSION).unwrap_or(0),
        tlv.get_u64(CAPABILITIES).unwrap_or(0),
        server_caps,
        shared.resume_ttl_s,
        max_frame,
    ) {
        Ok(n) => n,
        Err(e) => {
            let code = match e {
                lattice_wire::handshake::HandshakeError::VersionMismatch { .. } => {
                    codes::VERSION_MISMATCH
                }
                _ => codes::CAPABILITY_MISMATCH,
            };
            let text = e.to_string();
            let _ = send(
                stream,
                &Frame::new(FrameType::Error, error_payload(request_id, code, &text, "")),
            );
            return Err(text);
        }
    };
    // WPT-10.1: a client asking for less than the clamp gets less.
    let max_frame = tlv
        .get_u64(MAX_FRAME)
        .filter(|m| *m > 0)
        .map_or(max_frame, |m| m.min(max_frame));
    let mut params = TlvMap::new();
    params.put_u64(REQUEST_ID, request_id);
    params.put(
        PROTOCOL_VERSION,
        WIRE_PROTOCOL_VERSION.to_le_bytes().to_vec(),
    );
    params.put_u64(CAPABILITIES, negotiated.capabilities.0);
    params.put_u64(RESUME_TTL, shared.resume_ttl_s);
    params.put_u64(MAX_FRAME, max_frame);
    // The product's version (SPEC-02 §12.54, DEC-44): what the tool's
    // `status` prints as `version`, said by the host itself.
    params.put_str(op::SERVER_VERSION, env!("CARGO_PKG_VERSION"));
    send(stream, &Frame::new(FrameType::Params, params.encode()))?;

    // -- STARTTLS comes after PARAMS, on a TCP listener that granted the
    // capability, and before AUTH (§12.25): the TLS handshake follows the
    // frame at once and the server answers nothing.
    let mut first = read_handshake_frame(stream, max_frame, handshake_timeout)?;
    if first.frame_type == FrameType::StartTls {
        let why = if listener != "tcp" {
            Some("STARTTLS belongs to a TCP listener")
        } else if !negotiated.capabilities.contains(Capabilities::STARTTLS) {
            Some(
                "STARTTLS without the STARTTLS capability: this listener carries no \
                 certificate, or HELLO did not ask for it",
            )
        } else {
            None
        };
        if let Some(why) = why {
            let _ = send(
                stream,
                &Frame::new(
                    FrameType::Error,
                    error_payload(0, codes::CAPABILITY_MISMATCH, "STARTTLS", why),
                ),
            );
            return Err(format!("STARTTLS: {why}"));
        }
        let Some(config) = shared.tls.clone() else {
            return Err("STARTTLS: the listener's certificate is gone".into());
        };
        if let Err(e) = stream.start_tls(config, handshake_timeout) {
            {
                tracing::warn!(
                    target: "latticedb::security",
                    event = "security.tls_handshake_failed",
                    source,
                    reason = %e,
                    "STARTTLS did not complete"
                );
                return Err(e);
            }
        };
        first = read_handshake_frame(stream, max_frame, handshake_timeout)?;
        if first.frame_type == FrameType::StartTls {
            let why = "the connection already carries TLS";
            let _ = send(
                stream,
                &Frame::new(
                    FrameType::Error,
                    error_payload(0, codes::CAPABILITY_MISMATCH, "STARTTLS", why),
                ),
            );
            return Err(format!("STARTTLS: {why}"));
        }
    }

    // -- A reconnect offers its token between PARAMS and AUTH; it is
    // evaluated once AUTH has admitted the connection (§5, §12.23).
    let mut offered: Option<String> = None;
    if first.frame_type == FrameType::Resume {
        if !negotiated.capabilities.contains(Capabilities::RESUME) {
            let text = "RESUME without the RESUME capability";
            let _ = send(
                stream,
                &Frame::new(
                    FrameType::Error,
                    error_payload(0, codes::CAPABILITY_MISMATCH, "RESUME", text),
                ),
            );
            return Err(text.into());
        }
        let tlv = match TlvMap::decode_request(&first.payload) {
            Ok(t) => t,
            Err(e) => {
                let _ = send(
                    stream,
                    &Frame::new(
                        FrameType::Error,
                        error_payload(0, codes::INVALID_KEY, "RESUME", &e.to_string()),
                    ),
                );
                return Err(format!("RESUME: {e}"));
            }
        };
        match tlv.get(RESUME_TOKEN) {
            Some(token) if token.len() == TOKEN_LEN => {
                offered = Some(hex(token));
                first = read_handshake_frame(stream, max_frame, handshake_timeout)?;
            }
            _ => {
                let _ = send(
                    stream,
                    &Frame::new(
                        FrameType::Error,
                        error_payload(
                            0,
                            codes::INVALID_KEY,
                            "RESUME",
                            "a resume_token of 32 bytes",
                        ),
                    ),
                );
                return Err("RESUME without a token".into());
            }
        }
    }

    // -- AUTH, then the session and READY: the one the token reattaches, or
    // a fresh one after `RESUME_EXPIRED`.
    let (subject, request_id) = authenticate(stream, &shared, listener, &source, first)?;
    // The pooler's resumption credential (§12.38): issued where the policy
    // admits the method and the connection presented a certificate the host
    // CA verified — the host's statement that this subject authenticated.
    let credential = issue_pooler_token(stream, &shared, listener, &subject);
    // The session's secret (§5): READY carries it, CANCEL proves with it.
    let secret = (shared.secret_fn)().map_err(|e| format!("os entropy: {e}"))?;
    let resumable = negotiated.capabilities.contains(Capabilities::RESUME);
    // A token is 32 opaque bytes from the host's entropy; the kernel thread
    // keys resumable sessions by their hex.
    let fresh_token = |shared: &Shared| -> Result<Vec<u8>, String> {
        if resumable {
            Ok((shared.secret_fn)()?.to_vec())
        } else {
            Ok(Vec::new())
        }
    };
    let (queue, wake, resumed, token_bytes) = match &offered {
        Some(token_offered) => {
            let (queue, wake) = new_queue(&shared)?;
            let fresh = fresh_token(&shared)?;
            let (tx, rx) = sync_channel(1);
            db.requests
                .send(Request::Resume {
                    offered: token_offered.clone(),
                    fresh: hex(&fresh),
                    secret: secret.to_vec(),
                    subject: subject.clone(),
                    listener,
                    queue: Arc::clone(&queue),
                    reply: tx,
                })
                .map_err(|_| "the kernel thread is gone")?;
            match rx.recv() {
                Ok(Ok(resumed)) => (queue, wake, Some(resumed), fresh),
                Ok(Err(payload)) => {
                    // The session restarts fresh (§5).
                    let _ = send(stream, &Frame::new(FrameType::Error, payload));
                    let fresh = fresh_token(&shared)?;
                    let (queue, wake) = new_queue(&shared)?;
                    (queue, wake, None, fresh)
                }
                Err(_) => return Err("no reply to the resume".into()),
            }
        }
        None => {
            let fresh = fresh_token(&shared)?;
            let (queue, wake) = new_queue(&shared)?;
            (queue, wake, None, fresh)
        }
    };
    let session = match &resumed {
        Some(resumed) => resumed.session,
        None => {
            let (tx, rx) = sync_channel(1);
            db.requests
                .send(Request::Open {
                    subject,
                    token: hex(&token_bytes),
                    secret: secret.to_vec(),
                    queue: Arc::clone(&queue),
                    reply: tx,
                })
                .map_err(|_| "the kernel thread is gone")?;
            // The kernel thread numbers the session it admits: a refused one
            // takes no id.
            match rx.recv() {
                Ok(Ok(session)) => session,
                Ok(Err(payload)) => {
                    let _ = send(stream, &Frame::new(FrameType::Error, payload));
                    return Err("session refused".into());
                }
                Err(_) => return Err("no reply to the session open".into()),
            }
        }
    };
    let line = Line {
        session,
        queue: Arc::clone(&queue),
        db,
        wake,
        arrow: negotiated.capabilities.contains(Capabilities::ARROW),
    };
    let (delivery, ended) = match session_loop(
        stream,
        &shared,
        &line,
        max_frame,
        request_id,
        &Issued {
            token: token_bytes,
            secret,
            credential,
        },
    ) {
        Ok((delivery, bye)) => (delivery, Ok(bye)),
        Err((delivery, e)) => (delivery, Err(e)),
    };
    // Whatever ended the loop, the kernel thread hears of it: a BYE ends the
    // session; anything else leaves it resumable until its token's TTL.
    let _ = line.db.requests.send(if ended == Ok(true) {
        Request::Drop { session }
    } else {
        Request::Release {
            session,
            listener,
            delivered: delivery.cursor(),
        }
    });
    ended.map(|_| ())
}

/// What READY hands a session on its connection (§5, §12.38).
struct Issued {
    /// The raw resume token (empty: the client negotiated no RESUME).
    token: Vec<u8>,
    /// The session's secret: READY carries it, CANCEL proves with it.
    secret: [u8; 32],
    /// The pooler's resumption credential (empty: none issued).
    credential: Vec<u8>,
}

/// A CANCEL on a connection of its own (§5: "MAY be sent on a dedicated
/// control connection"): it names the session by id and proves its right
/// with the secret, and is acknowledged — or, with another session's
/// secret, ignored and logged, never answered.
fn bare_cancel(stream: &mut Stream, shared: &Arc<Shared>, frame: Frame) -> Result<(), String> {
    let refused = |stream: &mut Stream, what: &str| -> Result<(), String> {
        let _ = send(
            stream,
            &Frame::new(
                FrameType::Error,
                error_payload(0, codes::INVALID_KEY, "CANCEL", what),
            ),
        );
        Err(format!("a bare CANCEL: {what}"))
    };
    let Ok(tlv) = TlvMap::decode_request(&frame.payload) else {
        return refused(stream, "the payload does not decode");
    };
    let request_id = tlv.request_id_value().unwrap_or(0);
    let (Some(session), Some(secret)) = (tlv.get_u64(SESSION_ID), tlv.get(SESSION_SECRET)) else {
        return refused(stream, "session_id and session_secret are required");
    };
    let target = tlv.get_u64(TARGET_REQUEST_ID).unwrap_or(0);
    // The session lives on one of the databases' kernel threads; each
    // answers for the sessions it holds.
    let mut acked = false;
    let mut refused_secret = false;
    for db in shared.databases.values() {
        let (tx, rx) = sync_channel(1);
        if db
            .requests
            .send(Request::Cancel {
                session,
                secret: secret.to_vec(),
                target,
                reply: tx,
            })
            .is_err()
        {
            continue;
        }
        match rx.recv() {
            Ok(Ok(())) => acked = true,
            Ok(Err(payload)) => {
                let code = TlvMap::decode(&payload).ok().and_then(|t| {
                    t.get(ERROR_CODE)
                        .and_then(|b| <[u8; 2]>::try_from(b).ok())
                        .map(u16::from_le_bytes)
                });
                if code == Some(codes::AUTH_FAILED) {
                    refused_secret = true;
                }
            }
            Err(_) => {}
        }
    }
    if acked {
        let mut r = TlvMap::new();
        r.put_u64(REQUEST_ID, request_id);
        send(stream, &Frame::new(FrameType::Ack, r.encode()))
    } else if refused_secret {
        // Logged by the kernel thread that checked it; nothing is answered.
        Ok(())
    } else {
        send(
            stream,
            &Frame::new(
                FrameType::Error,
                error_payload(
                    request_id,
                    codes::NOT_FOUND,
                    "CANCEL",
                    "no session of that id",
                ),
            ),
        )
    }
}

/// A session token: 32 opaque bytes from the host's entropy.
const TOKEN_LEN: usize = 32;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A session's queue with its wakeup pipe: the kernel thread holds the
/// write end and wakes the connection whenever it pushes events.
fn new_queue(shared: &Shared) -> Result<(Arc<Mutex<WatchQueue>>, UnixStream), String> {
    let (wake, tell) = UnixStream::pair().map_err(|e| format!("the session's wakeup pipe: {e}"))?;
    // A full pipe means a wake is already pending: the kernel thread never
    // waits on a connection.
    tell.set_nonblocking(true)
        .map_err(|e| format!("the session's wakeup pipe: {e}"))?;
    let room = shared.hot().credit_frames.max(1) as usize;
    Ok((
        Arc::new(Mutex::new(WatchQueue::new(room, Some(tell)))),
        wake,
    ))
}

/// The operator verbs that are no command (SPEC-02 §12.54, DEC-44).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OperatorVerb {
    /// The database's standing — any authenticated session.
    Status,
    /// One checkpoint — `administer`.
    Checkpoint,
    /// Rebuild the declared indices' views — `administer`.
    Reindex,
}

impl OperatorVerb {
    fn name(self) -> &'static str {
        match self {
            OperatorVerb::Status => "STATUS",
            OperatorVerb::Checkpoint => "CHECKPOINT",
            OperatorVerb::Reindex => "REINDEX",
        }
    }
}

/// STATUS's answer (DEC-44): the database's standing — the fields the
/// embedded tool's `status` prints — with the session's own among them.
fn status_standing(kernel: &Kernel, session: u64) -> TlvMap {
    let manifest = kernel.manifest();
    let (auto_checkpoints, checkpoint_failures) = kernel.auto_checkpoints();
    let stats = kernel.index_stats();
    let txn = if kernel.txn_ended(session).is_some() {
        operator::Txn::Ended
    } else if kernel.in_txn(session) {
        operator::Txn::Open
    } else {
        operator::Txn::None
    };
    let mut t = TlvMap::new();
    operator::put_standing(
        &mut t,
        &operator::Standing {
            database_id: kernel.database_id(),
            generation: manifest.generation,
            snapshot_id: manifest.snapshot_id,
            schema_epoch: kernel.state().schema.catalog.schema_epoch,
            last_lsn: kernel.last_lsn(),
            logical_us: kernel.logical_us(),
            journal_bytes_since_checkpoint: kernel.journal_bytes_since_checkpoint(),
            auto_checkpoints,
            checkpoint_failures,
            cursors_open: u32::try_from(kernel.cursors_of(session)).unwrap_or(u32::MAX),
            index_hits: stats.from_index,
            index_scans: stats.by_scan,
            txn,
        },
    );
    t
}

/// The next handshake frame, refused by name when it does not decode.
fn read_handshake_frame(
    stream: &mut Stream,
    max_frame: u64,
    timeout: Duration,
) -> Result<Frame, String> {
    match read_handshake(stream, max_frame, timeout) {
        Ok(f) => Ok(f),
        Err(ReadFault::Idle) => Err("no AUTH in time".into()),
        Err(e @ (ReadFault::Closed(_) | ReadFault::Woken)) => Err(e.to_string()),
        Err(ReadFault::Refused(code, text)) => {
            let _ = send(
                stream,
                &Frame::new(FrameType::Error, error_payload(0, code, &text, "")),
            );
            Err(text)
        }
    }
}

/// A session's line to the kernel thread: its id and the queue the kernel
/// fills for it.
struct Line {
    session: u64,
    queue: Arc<Mutex<WatchQueue>>,
    /// The database the session belongs to.
    db: Arc<Db>,
    /// The read end of the session's wakeup pipe (the kernel holds the
    /// write end in the queue).
    wake: UnixStream,
    /// Whether the client negotiated ARROW (§3): an Arrow answer needs it.
    arrow: bool,
}

/// What a connection delivered — for the resume it may get (§5): the last
/// epoch it SENT per watch, and the watches with events still unsent when
/// it ended.
#[derive(Default)]
struct Delivery {
    sent: BTreeMap<u64, u64>,
    pending: Vec<u64>,
}

impl Delivery {
    /// The cursor each watch resumes from: what was sent — or the epoch
    /// before the last one sent, when events of that unit were still unsent
    /// (the unit is delivered again rather than cut in two).
    fn cursor(&self) -> BTreeMap<u64, u64> {
        self.sent
            .iter()
            .map(|(watch, epoch)| {
                let from = if self.pending.contains(watch) {
                    epoch.saturating_sub(1)
                } else {
                    *epoch
                };
                (*watch, from)
            })
            .collect()
    }
}

/// READY, then the session loop. Returns what the connection delivered and
/// whether the client ended it with BYE.
fn session_loop(
    stream: &mut Stream,
    shared: &Arc<Shared>,
    line: &Line,
    max_frame: u64,
    request_id: u64,
    // What READY hands the session on its connection.
    issued: &Issued,
) -> Result<(Delivery, bool), (Delivery, String)> {
    let failed = |e: String| (Delivery::default(), e);
    let (token, secret, credential) = (&issued.token, &issued.secret, &issued.credential);
    let mut ready = TlvMap::new();
    ready.put_u64(REQUEST_ID, request_id);
    ready.put_u64(SESSION_ID, line.session);
    ready.put(SESSION_SECRET, secret.to_vec());
    if !token.is_empty() {
        ready.put(RESUME_TOKEN, token.clone());
    }
    if !credential.is_empty() {
        ready.put(POOLER_TOKEN, credential.to_vec());
    }
    let hot = shared.hot();
    ready.put(CREDIT, hot.credit_frames.to_le_bytes().to_vec());
    ready.put_u64(CREDIT_BYTES, hot.credit_bytes);
    send(stream, &Frame::new(FrameType::Ready, ready.encode())).map_err(failed)?;
    let mut outbox = Outbox::new(hot.credit_frames, hot.credit_bytes);
    let mut delivery = Delivery::default();
    // A resumed session's backlog needs no push of its own: the kernel's
    // wake (a byte already in the pipe) delivers it at the first read.
    let outcome = session_body(
        stream,
        shared,
        line,
        &mut outbox,
        max_frame,
        secret,
        &mut delivery.sent,
    );
    // What never left this connection is pending for the resume.
    for frame in &outbox.queue {
        if let Some((watch, _)) = event_of(frame) {
            delivery.pending.push(watch);
        }
    }
    for (watch, _) in locked(&line.queue).events.iter() {
        delivery.pending.push(*watch);
    }
    // What left a connection that ended badly still counts: it is what a
    // resume rewinds to.
    match outcome {
        Ok(bye) => Ok((delivery, bye)),
        Err(e) => Err((delivery, e)),
    }
}

/// The watch and epoch an EVENT frame carries, if it is one.
fn event_of(frame: &Frame) -> Option<(u64, u64)> {
    if frame.frame_type != FrameType::Event {
        return None;
    }
    let t = TlvMap::decode(&frame.payload).ok()?;
    Some((t.get_u64(WATCH_ID)?, t.get_u64(EVENT_EPOCH)?))
}

fn session_body(
    stream: &mut Stream,
    shared: &Arc<Shared>,
    line: &Line,
    outbox: &mut Outbox,
    max_frame: u64,
    secret: &[u8],
    sent: &mut BTreeMap<u64, u64>,
) -> Result<bool, String> {
    let arrow = line.arrow;
    let mut misses = 0u32;
    // The fetches in hand (§12.13 b), served one at a time.
    let mut pulls: VecDeque<Pull> = VecDeque::new();
    loop {
        // Read at every turn: a reload reaches this session at its next tick.
        let hot = shared.hot();
        let frame = match read_frame(
            stream,
            Some(&line.wake),
            max_frame,
            hot.interval(),
            hot.budget(),
        ) {
            Ok(f) => f,
            Err(ReadFault::Idle) => {
                if shared.stopping.load(Ordering::SeqCst) {
                    return Err("the listener is stopping".into());
                }
                misses += 1;
                if misses >= hot.keepalive_misses.max(1) {
                    return Err("keepalive misses exceeded".into());
                }
                // PING is a TLV frame too (§12.19): a nonce the PONG echoes.
                let mut ping = TlvMap::new();
                ping.put_u64(REQUEST_ID, 0);
                ping.put_u64(NONCE, (shared.clock)());
                if let Some(f) = outbox.push(Frame::new(FrameType::Ping, ping.encode())) {
                    send(stream, &f)?;
                }
                drain_events(stream, line, outbox, sent)?;
                continue;
            }
            // Events the kernel pushed while this connection was idle — or
            // a CANCEL from another connection (§5).
            Err(ReadFault::Woken) => {
                if let Some(target) = take_cancel(line) {
                    cancel_pull(stream, &mut pulls, target)?;
                }
                drain_events(stream, line, outbox, sent)?;
                pump_pulls(stream, line, outbox, &mut pulls, max_frame)?;
                flush(stream, outbox, sent)?;
                continue;
            }
            Err(ReadFault::Closed(r)) => return Err(r),
            Err(ReadFault::Refused(code, text)) => {
                let _ = send(
                    stream,
                    &Frame::new(FrameType::Error, error_payload(0, code, &text, "")),
                );
                return Err(text);
            }
        };
        misses = 0;
        let tlv = TlvMap::decode_request(&frame.payload).ok();
        let request_id = tlv.as_ref().and_then(TlvMap::request_id_value).unwrap_or(0);
        if is_read(frame.frame_type) {
            serve_read(
                stream, line, outbox, &mut pulls, max_frame, arrow, &frame, tlv, request_id,
            )?;
            drain_events(stream, line, outbox, sent)?;
            flush(stream, outbox, sent)?;
            continue;
        }
        let reply = match frame.frame_type {
            FrameType::WindowUpdate => {
                let frames = tlv.as_ref().and_then(|t| le_u32(t, CREDIT)).unwrap_or(0);
                let bytes = tlv
                    .as_ref()
                    .and_then(|t| t.get_u64(CREDIT_BYTES))
                    .unwrap_or(0);
                outbox.grant(frames, bytes);
                if frames > 0 {
                    // A round trip: the units the renewal releases are in
                    // the queue before they are drained.
                    let (tx, rx) = sync_channel(1);
                    let _ = line.db.requests.send(Request::Renew {
                        session: line.session,
                        frames,
                        reply: tx,
                    });
                    let _ = rx.recv();
                }
                // Credit is also what a stalled watch waited for: its units
                // are in the queue now — and what a stalled fetch waited
                // for.
                drain_events(stream, line, outbox, sent)?;
                pump_pulls(stream, line, outbox, &mut pulls, max_frame)?;
                flush(stream, outbox, sent)?;
                continue;
            }
            FrameType::Ping => {
                let nonce = tlv.as_ref().and_then(|t| t.get_u64(NONCE)).unwrap_or(0);
                let mut r = TlvMap::new();
                r.put_u64(REQUEST_ID, request_id);
                r.put_u64(NONCE, nonce);
                Frame::new(FrameType::Pong, r.encode())
            }
            // The keepalive's answer (§5: PING/PONG both directions). It asks
            // for nothing and is answered with nothing: any frame from the
            // client already cleared the misses, and a reply to it would be
            // a frame the client never asked for (ED-68).
            FrameType::Pong => continue,
            FrameType::Bye => return Ok(true),
            FrameType::Cancel => {
                // CANCEL carries the session's secret (§5, §12.19): another
                // session's secret is ignored — and logged, without the
                // secret — never answered.
                let offered = tlv
                    .as_ref()
                    .and_then(|t| t.get(SESSION_SECRET))
                    .unwrap_or(&[]);
                if offered != secret {
                    tracing::warn!(
                        target: "latticedb::security",
                        event = "security.cancel_secret_mismatch",
                        session = line.session,
                        "CANCEL with another session's secret ignored"
                    );
                    continue;
                }
                // What the CANCEL names — a fetch in hand — ends here and
                // is answered `CANCELLED` (§5); nothing else of this session
                // is ever in flight beyond the frame being answered.
                let target = tlv
                    .as_ref()
                    .and_then(|t| t.get_u64(TARGET_REQUEST_ID))
                    .unwrap_or(0);
                if target != 0 {
                    cancel_pull(stream, &mut pulls, target)?;
                }
                let mut r = TlvMap::new();
                r.put_u64(REQUEST_ID, request_id);
                Frame::new(FrameType::Ack, r.encode())
            }
            FrameType::Resume => Frame::new(
                FrameType::Error,
                error_payload(
                    request_id,
                    codes::CAPABILITY_MISMATCH,
                    "RESUME",
                    "RESUME belongs to the handshake, between PARAMS and AUTH",
                ),
            ),
            // §12.25: STARTTLS after AUTH is CAPABILITY_MISMATCH.
            FrameType::StartTls => Frame::new(
                FrameType::Error,
                error_payload(
                    request_id,
                    codes::CAPABILITY_MISMATCH,
                    "STARTTLS",
                    "STARTTLS belongs to the handshake, after PARAMS and before AUTH",
                ),
            ),
            FrameType::TxnBegin | FrameType::TxnCommit | FrameType::TxnRollback => {
                let begin = match frame.frame_type {
                    FrameType::TxnBegin => Some(true),
                    FrameType::TxnCommit => Some(false),
                    _ => None,
                };
                match kernel_txn(&line.db, line.session, begin) {
                    // Every reply echoes its request's id (§2, §12.19 (5)):
                    // a client that pipelined pairs the ACK by it.
                    Ok(mut t) => {
                        t.put_u64(REQUEST_ID, request_id);
                        Frame::new(FrameType::Ack, t.encode())
                    }
                    Err(e) => Frame::new(FrameType::Error, error_from(request_id, &e)),
                }
            }
            // The dry run (§12.33): planned on the kernel thread, answered
            // op by op beside the unchanged schema epoch.
            FrameType::SchemaPlan => {
                let ops = match decode_ops(tlv.as_ref()) {
                    Ok(ops) => ops,
                    Err(e) => {
                        let _ = refuse(
                            stream,
                            request_id,
                            &KernelError::new(e.code, &e.hint, &e.detail),
                        );
                        continue;
                    }
                };
                let (tx, rx) = sync_channel(1);
                if line
                    .db
                    .requests
                    .send(Request::SchemaPlan {
                        session: line.session,
                        ops,
                        reply: tx,
                    })
                    .is_err()
                {
                    return Err("the kernel thread is gone".into());
                }
                match rx.recv() {
                    Ok(Ok((results, epoch))) => {
                        let mut t =
                            TlvMap::decode(&lattice_wire::schema::plan_payload(&results, epoch))
                                .map_err(|e| format!("SCHEMA_PLAN's reply: {e}"))?;
                        t.put_u64(REQUEST_ID, request_id);
                        Frame::new(FrameType::Ack, t.encode())
                    }
                    Ok(Err(payload)) => Frame::new(FrameType::Error, payload),
                    Err(_) => return Err("no reply to the dry run".into()),
                }
            }
            FrameType::WatchSub => {
                let kinds = tlv.as_ref().and_then(|t| t.get_u64(KINDS)).unwrap_or(0);
                let min_epoch = tlv
                    .as_ref()
                    .and_then(|t| t.get_u64(MIN_EPOCH))
                    .filter(|e| *e > 0);
                let subtree = tlv.as_ref().and_then(|t| le_u32(t, SUBTREE));
                match kernel_watch(
                    &line.db,
                    line.session,
                    kinds,
                    min_epoch,
                    subtree.map(NodeId),
                ) {
                    Ok(mut t) => {
                        // Every reply carries its request's id (§12.19).
                        t.put_u64(REQUEST_ID, request_id);
                        Frame::new(FrameType::Ack, t.encode())
                    }
                    Err(e) => Frame::new(FrameType::Error, error_from(request_id, &e)),
                }
            }
            FrameType::WatchUnsub => {
                let id = tlv.as_ref().and_then(|t| t.get_u64(WATCH_ID)).unwrap_or(0);
                let _ = line.db.requests.send(Request::Unwatch {
                    session: line.session,
                    watch_id: id,
                });
                let mut r = TlvMap::new();
                r.put_u64(REQUEST_ID, request_id);
                Frame::new(FrameType::Ack, r.encode())
            }
            ft if is_write(ft) => {
                let (tx, rx) = sync_channel(1);
                line.db
                    .requests
                    .send(Request::Write {
                        session: line.session,
                        frame_type: ft,
                        payload: frame.payload.clone(),
                        reply: tx,
                    })
                    .map_err(|_| "the kernel thread is gone")?;
                let payload = rx.recv().map_err(|_| "no reply")?.unwrap_or_else(|e| e);
                let kind = if TlvMap::decode(&payload)
                    .ok()
                    .is_some_and(|t| t.get(ERROR_CODE).is_some())
                {
                    FrameType::Error
                } else {
                    FrameType::Ack
                };
                Frame::new(kind, payload)
            }
            // DEC-44: the operator verbs that are no command. The kernel
            // thread answers them for the session's subject.
            FrameType::Status | FrameType::Checkpoint | FrameType::Reindex => {
                let verb = match frame.frame_type {
                    FrameType::Checkpoint => OperatorVerb::Checkpoint,
                    FrameType::Reindex => OperatorVerb::Reindex,
                    _ => OperatorVerb::Status,
                };
                let payload = kernel_operator(&line.db, line.session, request_id, verb)?
                    .unwrap_or_else(|e| e);
                let kind = if TlvMap::decode(&payload)
                    .ok()
                    .is_some_and(|t| t.get(ERROR_CODE).is_some())
                {
                    FrameType::Error
                } else {
                    FrameType::Ack
                };
                Frame::new(kind, payload)
            }
            // DEC-44: the database lifecycle is the Host's — this listener
            // serves one database and reaches no registry. Said plainly,
            // until the Host's arms exist (TASKS.md T-515).
            FrameType::DatabaseList
            | FrameType::DatabaseStatus
            | FrameType::DatabaseCreate
            | FrameType::DatabaseDrop => Frame::new(
                FrameType::Error,
                error_payload(
                    request_id,
                    codes::INTERNAL,
                    "the database lifecycle",
                    "not served over the wire by this listener yet",
                ),
            ),
            _ => Frame::new(
                FrameType::Error,
                error_payload(
                    request_id,
                    codes::INTERNAL,
                    "unexpected frame",
                    &format!("{:?}", frame.frame_type),
                ),
            ),
        };
        if let Some(f) = outbox.push(reply) {
            send(stream, &f)?;
        }
        // The events of the unit just committed follow its reply.
        drain_events(stream, line, outbox, sent)?;
        flush(stream, outbox, sent)?;
    }
}

fn is_write(ft: FrameType) -> bool {
    matches!(
        ft,
        FrameType::RowAppend
            | FrameType::CellsAppend
            | FrameType::SchemaTxn
            | FrameType::AdvanceTime
            | FrameType::CreateNode
            | FrameType::DeleteNode
            | FrameType::Link
            | FrameType::Unlink
            | FrameType::AttrSet
            | FrameType::Action
            | FrameType::Grant
            | FrameType::Revoke
    )
}

/// Move what the kernel thread holds for this session into the outbox. A
/// watch the cache could no longer continue is told (`RESUME_EXPIRED`, by
/// name) — never a silent gap (§12.21).
fn drain_events(
    stream: &mut Stream,
    line: &Line,
    outbox: &mut Outbox,
    sent: &mut BTreeMap<u64, u64>,
) -> Result<(), String> {
    let (lost, events, notices) = {
        let mut q = locked(&line.queue);
        (
            std::mem::take(&mut q.lost),
            std::mem::take(&mut q.events),
            std::mem::take(&mut q.notices),
        )
    };
    // A notice is control (§6): it goes out whatever the credit — the
    // subscriber it tells has none.
    for (watch, what) in notices {
        send(
            stream,
            &Frame::new(FrameType::Notice, reads::notice_payload(watch, what)),
        )?;
    }
    for (watch_id, ev) in events {
        let mut r = TlvMap::new();
        r.put_u64(REQUEST_ID, 0);
        r.put_u64(WATCH_ID, watch_id);
        r.put_u64(EVENT_EPOCH, ev.lsn);
        r.put(EVENT_KIND, vec![ev.event.kind as u8]);
        r.put(EVENT_NODE, ev.event.node.0.to_le_bytes().to_vec());
        if let Some(t) = &ev.event.transition {
            r.put_str(EVENT_TRANSITION, t.as_str());
        }
        if let Some(e) = ev.event.enabled {
            r.put(EVENT_ENABLED, vec![u8::from(e)]);
        }
        // What the event refers to was pinned where it was emitted (SPEC-02
        // §12.34): written as it stands, absent where it is absent.
        lattice_wire::watches::put_references(&mut r, &ev.event.refs);
        let frame = Frame::new(FrameType::Event, r.encode());
        if let Some(f) = outbox.push(frame) {
            send(stream, &f)?;
            note_sent(&f, sent);
        }
    }
    for watch in lost {
        let mut t = TlvMap::new();
        t.put_u64(REQUEST_ID, 0);
        t.put(ERROR_CODE, codes::RESUME_EXPIRED.to_le_bytes().to_vec());
        t.put_str(ERROR_HINT, "WATCH");
        t.put_str(
            ERROR_DETAIL,
            "the kernel's cache no longer holds this watch's epoch; resubscribe from a retained epoch",
        );
        t.put_u64(WATCH_ID, watch);
        let frame = Frame::new(FrameType::Error, t.encode());
        if let Some(f) = outbox.push(frame) {
            send(stream, &f)?;
        }
    }
    Ok(())
}

/// The subject of a decision as the kernel checks it: the ceiling is the
/// policy rule's `scope_bound`; `all` and `*` mean every scope.
fn ceiling_of(names: &[String]) -> Vec<RequiredScope> {
    if names.iter().any(|n| n == "all" || n == "*") {
        return vec![
            RequiredScope::ReadSubtree,
            RequiredScope::WriteStructure,
            RequiredScope::WriteAttribute,
            RequiredScope::InvokeAction,
            RequiredScope::Administer,
        ];
    }
    let mut out = Vec::new();
    for name in names {
        let scope = match name.as_str() {
            "read_subtree" => RequiredScope::ReadSubtree,
            "write_structure" => RequiredScope::WriteStructure,
            "write_attribute" => RequiredScope::WriteAttribute,
            "invoke_action" => RequiredScope::InvokeAction,
            "administer" => RequiredScope::Administer,
            _ => continue,
        };
        out.push(scope);
    }
    out
}

/// AUTH (SPEC-02 §4, §12.19). The policy table decides the method for the
/// listener, database, source and — for SCRAM — the subject named in the
/// client-first; the connection's own TLS state is part of the match
/// (§12.25), so a rule requiring TLS admits no plaintext TCP connection
/// and one requiring channel binding admits a client without it nowhere.
/// `uds_peer` maps the kernel's credentials through the host map;
/// `scram_sha_256` is the two-step exchange, the server-first and the
/// server-final sent as AUTH frames; `client_cert` reads the subject from
/// the certificate the TLS layer verified, through the identity map; and
/// `trust` is library mode only. A failure is the generic
/// `AUTH_FAILED` — never a user-existence oracle — and counts toward the
/// source's cooldown. Returns the session's subject and the READY's
/// request_id.
fn authenticate(
    stream: &mut Stream,
    shared: &Arc<Shared>,
    listener: &str,
    source: &str,
    frame: Frame,
) -> Result<(Subject, u64), String> {
    let refused = |stream: &mut Stream, request_id: u64, hint: &str| {
        let _ = send(
            stream,
            &Frame::new(
                FrameType::Error,
                error_payload(request_id, codes::AUTH_FAILED, hint, ""),
            ),
        );
        format!("AUTH_FAILED: {hint}")
    };
    // DEC-52 (D3): an exchange bound, or to be bound, that the host will not
    // run is refused apart from a failed password — CAPABILITY_MISMATCH,
    // naming the mechanism, as a STARTTLS not granted is named (§12.31).
    let refused_binding = |stream: &mut Stream, request_id: u64, client_first: &str| {
        let detail = if client_first.starts_with("p=") {
            "the host runs no SCRAM-SHA-256-PLUS on this connection: there is no TLS channel to bind"
        } else {
            "the policy admits SCRAM-SHA-256-PLUS only: bind the exchange to the TLS channel"
        };
        let _ = send(
            stream,
            &Frame::new(
                FrameType::Error,
                error_payload(
                    request_id,
                    codes::CAPABILITY_MISMATCH,
                    "SCRAM-SHA-256-PLUS",
                    detail,
                ),
            ),
        );
        format!("CAPABILITY_MISMATCH: SCRAM-SHA-256-PLUS — {detail}")
    };
    if frame.frame_type != FrameType::Auth {
        return Err(refused(stream, 0, "expected AUTH"));
    }
    let tlv = TlvMap::decode_request(&frame.payload).map_err(|e| e.to_string())?;
    let auth_id = tlv.request_id_value().unwrap_or(0);
    let method = tlv.get_str(AUTH_METHOD).unwrap_or("").to_string();
    let step = tlv
        .get(AUTH_STEP)
        .and_then(|b| b.first())
        .copied()
        .unwrap_or(1);
    let data = tlv.get_str(AUTH_DATA).unwrap_or("").to_string();
    let database = shared.database.clone();
    // The connection's own TLS state (§12.25): part of every policy match.
    let tls = stream.tls_state();
    // The decision, and for SCRAM the server-final still to send — only
    // once the policy admits the connection as it actually is.
    let (decision, server_final) = {
        let mut engine = locked(&shared.auth);
        match method.as_str() {
            "uds_peer" => {
                let (uid, pid) = stream
                    .peer_cred()
                    .map_err(|_| refused(stream, auth_id, ""))?;
                let decision = engine
                    .authenticate_uds(listener, &database, source, uid, pid)
                    .map_err(|_| refused(stream, auth_id, ""))?;
                Ok((decision, None))
            }
            "client_cert" => {
                // §4: the certificate the TLS layer verified names its
                // subject through the identity map — the first of its names
                // the map knows.
                let identities = stream.tls_identities();
                let Some(identity) = identities
                    .iter()
                    .find(|name| engine.cert_map.contains_key(*name))
                    .cloned()
                else {
                    drop(engine);
                    return Err(refused(stream, auth_id, ""));
                };
                let decision = engine
                    .authenticate_cert(listener, &database, source, &identity)
                    .map_err(|_| refused(stream, auth_id, ""))?;
                Ok((decision, None))
            }
            // A pooler's resumption credential (§12.38): one frame, bound to
            // the certificate this connection presented. Every fault of it
            // is the one generic answer.
            "pooler_token" => {
                let Some(binder) = stream.tls_binder() else {
                    drop(engine);
                    return Err(refused(stream, auth_id, ""));
                };
                let Some(credential) = lattice_wire::crypto::base64_decode(&data) else {
                    drop(engine);
                    return Err(refused(stream, auth_id, ""));
                };
                let decision = engine
                    .authenticate_pooler_token(
                        listener,
                        &database,
                        source,
                        tls,
                        &credential,
                        &binder,
                    )
                    .map_err(|_| refused(stream, auth_id, ""))?;
                Ok((decision, None))
            }
            "scram_sha_256" | "scram_sha_256_plus" if step == 1 => {
                let (server_first, server) = engine
                    .authenticate_scram(listener, &database, source, tls, &data, None)
                    .map_err(|e| {
                        if matches!(e, lattice_wire::auth::AuthError::ChannelBinding) {
                            refused_binding(stream, auth_id, &data)
                        } else {
                            refused(stream, auth_id, "")
                        }
                    })?;
                // The engine is released while the client computes: a
                // sibling connection authenticates meanwhile.
                drop(engine);
                let mut r = TlvMap::new();
                r.put_u64(REQUEST_ID, auth_id);
                // DEC-52 (D6): the frames name what runs — the bound variant
                // for an exchange the client bound to the TLS channel.
                let method_run = if server.is_channel_bound() {
                    "scram_sha_256_plus"
                } else {
                    "scram_sha_256"
                };
                r.put_str(AUTH_METHOD, method_run);
                r.put(AUTH_STEP, vec![2]);
                r.put_str(AUTH_DATA, &server_first);
                send(stream, &Frame::new(FrameType::Auth, r.encode()))?;
                let second =
                    match read_handshake(stream, shared.max_frame_bytes, shared.hot().budget()) {
                        Ok(f) => f,
                        Err(ReadFault::Idle) => return Err("no AUTH step 2 in time".into()),
                        Err(e @ (ReadFault::Closed(_) | ReadFault::Woken)) => {
                            return Err(e.to_string());
                        }
                        Err(ReadFault::Refused(code, r)) => {
                            let _ = send(
                                stream,
                                &Frame::new(FrameType::Error, error_payload(0, code, &r, "")),
                            );
                            return Err(r);
                        }
                    };
                let t2 = TlvMap::decode_request(&second.payload).map_err(|e| e.to_string())?;
                let client_final = t2.get_str(AUTH_DATA).unwrap_or("").to_string();
                let mut engine = locked(&shared.auth);
                let (server_final, decision) = engine
                    .complete_scram(listener, &database, source, tls, &server, &client_final)
                    .map_err(|_| refused(stream, auth_id, ""))?;
                Ok((decision, Some(server_final)))
            }
            // `trust` is library mode only (SPEC-02 §4).
            other => Err(lattice_wire::auth::AuthError::UnsupportedMethod {
                method: other.to_string(),
            }),
        }
    }
    .map_err(|_| refused(stream, auth_id, ""))?;
    // The connection's own TLS state gates the session — for `client_cert`
    // it is `verify_full`, which cert auth implies (§4).
    let state = if decision.method == lattice_wire::auth::AuthMethod::ClientCert {
        TlsState::VerifyFull
    } else {
        tls
    };
    let subject = {
        let engine = locked(&shared.auth);
        engine
            .policy
            .resolve_scopes(
                listener,
                &database,
                &decision.subject,
                source,
                state,
                // What the rule admitted (§12.40, DEC-52): either SCRAM variant
                // is asked for whatever ran — a rule naming the plain method
                // alone takes a bound exchange too: binding is optional.
                if matches!(
                    decision.method,
                    lattice_wire::auth::AuthMethod::ScramSha256
                        | lattice_wire::auth::AuthMethod::ScramSha256Plus
                ) {
                    &[
                        lattice_wire::auth::AuthMethod::ScramSha256,
                        lattice_wire::auth::AuthMethod::ScramSha256Plus,
                    ] as &[lattice_wire::auth::AuthMethod]
                } else {
                    std::slice::from_ref(&decision.method)
                },
            )
            .map(|(_, ceiling)| Subject::scoped(decision.subject.clone(), ceiling_of(&ceiling)))
    };
    let Ok(subject) = subject else {
        return Err(refused(stream, auth_id, ""));
    };
    if let Some(server_final) = server_final {
        // The server-final lets the client verify the server (RFC 5802):
        // an AUTH frame, step 3, naming what ran (DEC-52 D6) — the decision
        // says the bound variant for an exchange the client bound.
        let method_run = if decision.method == lattice_wire::auth::AuthMethod::ScramSha256Plus {
            "scram_sha_256_plus"
        } else {
            "scram_sha_256"
        };
        let mut r = TlvMap::new();
        r.put_u64(REQUEST_ID, auth_id);
        r.put_str(AUTH_METHOD, method_run);
        r.put(AUTH_STEP, vec![3]);
        r.put_str(AUTH_DATA, &server_final);
        send(stream, &Frame::new(FrameType::Auth, r.encode()))?;
    }
    Ok((subject, auth_id))
}

/// The pooler's resumption credential for an authenticated session (§12.38):
/// nothing unless the listener's policy admits `pooler_token` and the
/// connection presented a certificate the host CA verified. Its life is
/// the resume TTL — it exists to resume.
fn issue_pooler_token(
    stream: &Stream,
    shared: &Arc<Shared>,
    listener: &str,
    subject: &Subject,
) -> Vec<u8> {
    let Some(binder) = stream.tls_binder() else {
        return Vec::new();
    };
    let ttl_ms = shared.resume_ttl_s.saturating_mul(1000);
    if !locked(&shared.auth).admits_pooler_token(listener) {
        return Vec::new();
    }
    let mut engine = locked(&shared.auth);
    match engine.issue_credential(&subject.id, &binder, ttl_ms) {
        Ok(credential) => credential,
        Err(e) => {
            // A session that cannot hand its proxy a credential still
            // starts: the proxy will not be able to resume it upstream.
            tracing::warn!(
                target: "latticedb::host",
                event = "host.pooler_token_failed",
                reason = %e
            );
            Vec::new()
        }
    }
}

/// TXN_BEGIN / COMMIT / ROLLBACK through the queue; the kernel thread owns
/// the explicit txn (SPEC-02 §5, §12.10).
fn kernel_txn(db: &Db, session: u64, begin: Option<bool>) -> Result<TlvMap, KernelError> {
    let (tx, rx) = sync_channel(1);
    db.requests
        .send(Request::Txn {
            session,
            begin,
            reply: tx,
        })
        .map_err(|_| KernelError::new(codes::INTERNAL, "", "the kernel thread is gone"))?;
    rx.recv()
        .map_err(|_| KernelError::new(codes::INTERNAL, "", "no reply"))?
        .map_err(|p| error_of(&p))
}

/// WATCH_SUB through the queue: the kernel thread holds the watch.
fn kernel_watch(
    db: &Db,
    session: u64,
    kinds: u64,
    min_epoch: Option<u64>,
    subtree: Option<NodeId>,
) -> Result<TlvMap, KernelError> {
    let (tx, rx) = sync_channel(1);
    db.requests
        .send(Request::Watch {
            session,
            kinds,
            min_epoch,
            subtree,
            reply: tx,
        })
        .map_err(|_| KernelError::new(codes::INTERNAL, "", "the kernel thread is gone"))?;
    rx.recv()
        .map_err(|_| KernelError::new(codes::INTERNAL, "", "no reply"))?
        .map_err(|p| error_of(&p))
}

/// An operator's verb through the queue (SPEC-02 §12.54, DEC-44): the
/// kernel thread runs it for the session's subject and answers the ACK's
/// payload, or the refusal's.
fn kernel_operator(
    db: &Db,
    session: u64,
    request_id: u64,
    verb: OperatorVerb,
) -> Result<Result<Vec<u8>, Vec<u8>>, String> {
    let (tx, rx) = sync_channel(1);
    db.requests
        .send(Request::Operator {
            session,
            request_id,
            verb,
            reply: tx,
        })
        .map_err(|_| "the kernel thread is gone".to_string())?;
    rx.recv().map_err(|_| "no reply".to_string())
}

/// A read through the queue: the kernel thread runs it as the session's
/// subject (SPEC-02 §8, §12.18) and answers with the reply, or the refusal.
fn kernel_read(
    db: &Db,
    session: u64,
    read: ReadOp,
    options: Options,
) -> Result<(ReadReply, Option<Budget>), KernelError> {
    let (tx, rx) = sync_channel(1);
    db.requests
        .send(Request::Read {
            session,
            read,
            options,
            reply: tx,
        })
        .map_err(|_| KernelError::new(codes::INTERNAL, "", "the kernel thread is gone"))?;
    rx.recv()
        .map_err(|_| KernelError::new(codes::INTERNAL, "", "no reply"))?
        .map_err(|p| error_of(&p))
}

/// A `DATA_ARROW` frame: the header, then the record batches as IPC streams.
fn data_arrow_frame(header: TlvMap, streams: Vec<Vec<u8>>) -> Frame {
    Frame::new(
        FrameType::DataArrow,
        ArrowFrame { header, streams }.encode(),
    )
}

/// The frame, if it fits the clamp; else `LIMIT_EXCEEDED` naming the size
/// and the way out (the hint law).
fn within_clamp(
    frame: Frame,
    max_frame: u64,
    what: &str,
    way_out: &str,
) -> Result<Frame, KernelError> {
    let size = frame.encode().len() as u64;
    if size <= max_frame {
        return Ok(frame);
    }
    Err(KernelError::new(
        codes::LIMIT_EXCEEDED,
        what,
        format!("{what} is {size} bytes; the frame clamp is {max_frame} — {way_out}"),
    ))
}

/// A refusal goes out as it is, whatever the credit: an ERROR frame is
/// control, not data.
fn refuse(stream: &mut Stream, request_id: u64, e: &KernelError) -> Result<(), String> {
    send(
        stream,
        &Frame::new(FrameType::Error, error_from(request_id, e)),
    )
}

fn payload_fault(what: &'static str, e: PayloadError) -> KernelError {
    KernelError::new(codes::INTERNAL, "", format!("{what}: {e}"))
}

/// A cursor fetch in progress (SPEC-02 §12.13 b): the allowance left, the
/// frame credit could not take yet, and whether the last frame is made.
struct Pull {
    request_id: u64,
    cursor: u64,
    /// The client's budget until the kernel resolved it into `rows_left`
    /// and `bytes_left`.
    start: Option<Options>,
    rows_left: u64,
    bytes_left: u64,
    finished: bool,
    pending: Option<Frame>,
}

/// The ops a `SCHEMA_PLAN` frame carries, or the refusal naming what is
/// wrong with them.
fn decode_ops(tlv: Option<&TlvMap>) -> Result<Vec<lattice_schema::txn::SchemaOp>, KernelError> {
    let bad = |hint: &str, detail: &str| KernelError::new(codes::INVALID_KEY, hint, detail);
    let t = tlv.ok_or_else(|| bad("SCHEMA_PLAN", "the payload does not decode"))?;
    let bytes = t
        .get(lattice_wire::schema::schema_tags::OPS)
        .ok_or_else(|| bad("SCHEMA_PLAN", "an ops list (tag 0x0120)"))?;
    lattice_wire::schema::decode_ops(bytes)
        .map_err(|e| KernelError::new(e.code, &e.hint, &e.detail))
}

/// A read frame: one request, its frames (SPEC-02 §8). `pulls` is where a
/// `CURSOR_FETCH` goes — it is answered frame by frame as credit allows.
#[allow(clippy::too_many_arguments)]
fn serve_read(
    stream: &mut Stream,
    line: &Line,
    outbox: &mut Outbox,
    pulls: &mut VecDeque<Pull>,
    max_frame: u64,
    arrow: bool,
    frame: &Frame,
    tlv: Option<TlvMap>,
    request_id: u64,
) -> Result<(), String> {
    let Some(tlv) = tlv else {
        return refuse(
            stream,
            request_id,
            &KernelError::new(codes::INVALID_KEY, "the payload does not decode", ""),
        );
    };
    // An Arrow answer needs the capability (§3: both sides MUST NOT use an
    // unset one) — said before anything else about the request.
    if !arrow
        && matches!(
            frame.frame_type,
            FrameType::Snapshot | FrameType::SchemaRead | FrameType::CursorFetch
        )
    {
        return refuse(
            stream,
            request_id,
            &KernelError::new(
                codes::CAPABILITY_MISMATCH,
                "the ARROW capability",
                "this answer is an Arrow payload; ask for ARROW in HELLO",
            ),
        );
    }
    let request = match reads::decode_read(frame.frame_type, &tlv) {
        Ok(request) => request,
        Err(e) => {
            return refuse(
                stream,
                request_id,
                &KernelError::new(e.code, &e.hint, &e.detail),
            );
        }
    };
    if let Options::Fetch { .. } = request.options {
        // Fetches are served one at a time, in request order.
        let ReadOp::CursorFetch { cursor, .. } = request.read else {
            return refuse(
                stream,
                request_id,
                &KernelError::new(codes::INTERNAL, "CURSOR_FETCH", "not a fetch"),
            );
        };
        pulls.push_back(Pull {
            request_id,
            cursor,
            start: Some(request.options),
            rows_left: 0,
            bytes_left: 0,
            finished: false,
            pending: None,
        });
        return pump_pulls(stream, line, outbox, pulls, max_frame);
    }
    let (reply, allowance) =
        match kernel_read(&line.db, line.session, request.read, request.options) {
            Ok(answer) => answer,
            Err(e) => return refuse(stream, request_id, &e),
        };
    let frame = read_frame_of(request_id, &reply, allowance, max_frame);
    let frame = match frame {
        Ok(frame) => frame,
        Err(e) => return refuse(stream, request_id, &e),
    };
    if let Some(f) = outbox.push(frame) {
        send(stream, &f)?;
    }
    Ok(())
}

/// The one frame a read answers with, under the frame clamp.
fn read_frame_of(
    request_id: u64,
    reply: &ReadReply,
    allowance: Option<Budget>,
    max_frame: u64,
) -> Result<Frame, KernelError> {
    let ack = |body: Vec<u8>| -> Result<Frame, KernelError> {
        let mut t = TlvMap::decode(&body)
            .map_err(|e| payload_fault("a read's reply", PayloadError::Tlv(e)))?;
        t.put_u64(REQUEST_ID, request_id);
        Ok(Frame::new(FrameType::Ack, t.encode()))
    };
    let frame = match reply {
        ReadReply::Snapshot(view) => {
            let [nodes, edges, scalars, cell_lsns, vector_spans] =
                arrow::snapshot_batches(view).map_err(|e| payload_fault("SNAPSHOT", e))?;
            let streams = [nodes, edges, scalars, cell_lsns, vector_spans]
                .into_iter()
                .map(|batch| arrow::stream(&batch))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| payload_fault("SNAPSHOT", e))?;
            let meta = ArrowMeta {
                epoch: Some(view.epoch),
                ..ArrowMeta::EMPTY
            };
            within_clamp(
                data_arrow_frame(reads::arrow_header(request_id, meta), streams),
                max_frame,
                "this snapshot",
                "scope it by graph or subtree, or raise max_frame",
            )?
        }
        ReadReply::Schema(view) => {
            let streams = arrow::catalog_batches(view)
                .map_err(|e| payload_fault("SCHEMA_READ", e))?
                .iter()
                .map(arrow::stream)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| payload_fault("SCHEMA_READ", e))?;
            let meta = ArrowMeta {
                epoch: Some(view.epoch),
                schema_epoch: Some(view.schema_epoch),
                page: None,
            };
            within_clamp(
                data_arrow_frame(reads::arrow_header(request_id, meta), streams),
                max_frame,
                "this catalog",
                "raise max_frame",
            )?
        }
        ReadReply::Node(view) => {
            let body = reads::node_read_payload(view)
                .map_err(|e| KernelError::new(e.code, &e.hint, &e.detail))?;
            within_clamp(
                ack(body)?,
                max_frame,
                "this node",
                "raise max_frame, or lower engine.node_read_preview_cells",
            )?
        }
        ReadReply::Blockers(entries) => ack(reads::blockers_payload(entries))?,
        ReadReply::History(events) => ack(reads::history_payload(events))?,
        ReadReply::Cursor(cursor) => {
            // The window the cursor pages by, resolved (§12.13 b).
            let window = allowance.ok_or_else(|| {
                KernelError::new(
                    codes::INTERNAL,
                    "CURSOR_OPEN",
                    "the window was not resolved",
                )
            })?;
            within_clamp(
                ack(reads::cursor_open_payload(
                    *cursor,
                    (window.rows as u32, window.bytes as u64),
                ))?,
                max_frame,
                "CURSOR_OPEN",
                "",
            )?
        }
        ReadReply::Closed => ack(Vec::new())?,
        ReadReply::Batch(_) | ReadReply::AlignedBatch(_) => {
            return Err(KernelError::new(
                codes::INTERNAL,
                "a page outside a fetch",
                "",
            ));
        }
    };
    Ok(frame)
}

/// Answer the fetches in order, each as frames as credit allows (§6, §12.13
/// b): a frame is made only when the window can take it, so nothing is
/// buffered beyond the window; the rest waits for the next renewal.
fn pump_pulls(
    stream: &mut Stream,
    line: &Line,
    outbox: &mut Outbox,
    pulls: &mut VecDeque<Pull>,
    max_frame: u64,
) -> Result<(), String> {
    while let Some(pull) = pulls.front_mut() {
        if let Some(frame) = pull.pending.take() {
            if outbox.accepts(&frame) {
                let frame = outbox.push(frame).ok_or("credit changed under a frame")?;
                send(stream, &frame)?;
            } else {
                // The window is full: this one frame waits, nothing more is
                // made until credit comes.
                pull.pending = Some(frame);
                return Ok(());
            }
        }
        if pull.finished {
            pulls.pop_front();
            continue;
        }
        // A page is made only when the window can take it: its byte bound is
        // the smaller of the frame clamp, what the fetch has left and the
        // credit's bytes. The kernel's byte estimate is at least the Arrow
        // encoding's, so a page so bounded always leaves. Nothing is made
        // that cannot go — and a CANCEL drops nothing the client was owed.
        let frame_cap = max_frame.saturating_sub(FRAME_SLACK);
        let mut room = outbox.bytes.saturating_sub(FRAME_SLACK);
        if pull.start.is_none() {
            room = room.min(pull.bytes_left);
        }
        if outbox.frames == 0 || room < MIN_PAGE_BYTES {
            // The window is full: wait for credit; nothing is pending.
            return Ok(());
        }
        let page_bytes = frame_cap.min(room) as usize;
        let (read, options) = match &pull.start {
            Some(options) => (
                ReadOp::CursorFetch {
                    cursor: pull.cursor,
                    budget: Budget {
                        rows: usize::MAX,
                        bytes: page_bytes,
                    },
                },
                options.clone(),
            ),
            None => (
                ReadOp::CursorFetch {
                    cursor: pull.cursor,
                    budget: Budget {
                        rows: pull.rows_left.min(usize::MAX as u64) as usize,
                        bytes: page_bytes,
                    },
                },
                Options::Plain,
            ),
        };
        let (reply, allowance) = match kernel_read(&line.db, line.session, read, options) {
            Ok(answer) => answer,
            Err(e) => {
                refuse(stream, pull.request_id, &e)?;
                pulls.pop_front();
                continue;
            }
        };
        if let Some(allowance) = allowance {
            pull.rows_left = allowance.rows as u64;
            pull.bytes_left = allowance.bytes as u64;
            pull.start = None;
        }
        let page = match reply {
            ReadReply::Batch(page) => arrow::column_batch(&page)
                .and_then(|batch| arrow::stream(&batch))
                .map(|bytes| (page.rows.len(), page.remaining, bytes)),
            ReadReply::AlignedBatch(page) => arrow::aligned_batch(&page)
                .and_then(|batch| arrow::stream(&batch))
                .map(|bytes| (page.rows.len(), page.remaining, bytes)),
            _ => Err(PayloadError::Frame(
                "a fetch was answered with another read's reply",
            )),
        };
        let (rows, remaining, stream_bytes) = match page {
            Ok(page) => page,
            Err(e) => {
                refuse(stream, pull.request_id, &payload_fault("the page", e))?;
                pulls.pop_front();
                continue;
            }
        };
        // This fetch goes on only while the cursor has more and the
        // allowance is not spent.
        let more = remaining && rows > 0 && (rows as u64) < pull.rows_left;
        pull.rows_left = pull.rows_left.saturating_sub(rows as u64);
        pull.bytes_left = pull.bytes_left.saturating_sub(stream_bytes.len() as u64);
        let meta = ArrowMeta {
            epoch: None,
            schema_epoch: None,
            page: Some((pull.cursor, remaining, more)),
        };
        let frame = match within_clamp(
            data_arrow_frame(
                reads::arrow_header(pull.request_id, meta),
                vec![stream_bytes],
            ),
            max_frame,
            "one row of this page",
            "a single row does not fit max_frame: raise max_frame, or read the node by NODE_READ",
        ) {
            Ok(frame) => frame,
            Err(e) => {
                refuse(stream, pull.request_id, &e)?;
                pulls.pop_front();
                continue;
            }
        };
        if !more {
            pull.finished = true;
        }
        pull.pending = Some(frame);
    }
    Ok(())
}

/// The request a CANCEL named, once (§5).
fn take_cancel(line: &Line) -> Option<u64> {
    locked(&line.queue).cancel.take()
}

/// A CANCEL's target: a fetch in progress or waiting ends here, and the
/// target is answered `CANCELLED` (§5). What already left stays sent.
fn cancel_pull(stream: &mut Stream, pulls: &mut VecDeque<Pull>, target: u64) -> Result<(), String> {
    let Some(at) = pulls.iter().position(|pull| pull.request_id == target) else {
        // Nothing of that request is in hand: it was answered, or never
        // came.
        return Ok(());
    };
    pulls.remove(at);
    refuse(
        stream,
        target,
        &KernelError::new(codes::CANCELLED, "cancelled by the client", ""),
    )
}

/// The read frame types (SPEC-02 §8), the schema plane's included.
fn is_read(ft: FrameType) -> bool {
    matches!(
        ft,
        FrameType::Snapshot
            | FrameType::NodeRead
            | FrameType::Blockers
            | FrameType::History
            | FrameType::SchemaRead
            | FrameType::CursorOpen
            | FrameType::CursorClose
            | FrameType::CursorFetch
    )
}

// -- the kernel thread -----------------------------------------------------------

struct Watch {
    /// Bit per `EventKind`; 0 = every kind.
    kinds: u64,
    /// The LSN it was subscribed from: a resume that delivered nothing
    /// rewinds to here.
    from: u64,
    /// The last LSN held for the subscriber; the next unit is strictly
    /// after it.
    cursor: u64,
    /// Only events of nodes under this root.
    subtree: Option<NodeId>,
    /// The window could not hold the next unit: the subscriber was told
    /// `WATCH_PAUSED`, and is told when delivery resumes (§6).
    paused: bool,
}

impl Watch {
    fn matches(&self, kernel: &Kernel, ev: &WatchEvent) -> bool {
        let kind_ok = self.kinds == 0 || (self.kinds >> (ev.event.kind as u64)) & 1 == 1;
        let subtree_ok = self
            .subtree
            .is_none_or(|root| kernel.in_subtree(ev.event.node, root));
        kind_ok && subtree_ok
    }
}

struct SessionState {
    subject: Subject,
    /// The token a reconnect may resume this session by.
    token: String,
    /// The request_id of the command that ended the explicit txn, while the
    /// kernel keeps that txn ended (DEC-53, SPEC-02 §12.30): the wire names
    /// the request in its refusals; the kernel holds the rule.
    txn_aborted: Option<u64>,
    watches: BTreeMap<u64, Watch>,
    next_watch: u64,
    queue: Arc<Mutex<WatchQueue>>,
    /// The session's secret: what a CANCEL from another connection proves
    /// its right with (§5).
    secret: Vec<u8>,
    /// Each open cursor's window, in rows and bytes (§12.13 b).
    cursor_windows: BTreeMap<u64, (u32, u64)>,
}

/// The kernel thread: the only owner of the database while the listener
/// runs. It ends on `Shutdown` — never on a dropped sender, which the
/// connection threads keep alive — rolling back every open txn first.
fn kernel_thread(
    db: Arc<Db>,
    mut kernel: Kernel,
    requests: Receiver<Request>,
    back: SyncSender<(String, Kernel)>,
    shared: Arc<Shared>,
) {
    let mut sessions: BTreeMap<u64, SessionState> = BTreeMap::new();
    let mut resumable: BTreeMap<String, Resumable> = BTreeMap::new();
    while let Ok(req) = requests.recv() {
        match req {
            Request::Shutdown => break,
            Request::Admin { call, reply } => {
                let answer = match call {
                    AdminCall::Status => Ok(AdminAnswer::Status(standing_of(kernel.standing()))),
                    AdminCall::Metrics => Ok(AdminAnswer::Metrics(kernel.metrics().exposition())),
                    // The other calls take another request, with what they need.
                    _ => Err(AdminError::Internal(
                        "an admin call without its request".into(),
                    )),
                };
                let _ = reply.send(answer);
            }
            Request::AdminPlan {
                subject,
                ops,
                reply,
            } => {
                let answer = kernel
                    .schema_plan_as(&subject, &ops)
                    .map(|(results, schema_epoch)| {
                        AdminAnswer::Plan(lattice_admin::Plan {
                            ops: results.into_iter().map(op_plan_of).collect(),
                            schema_epoch,
                        })
                    })
                    .map_err(|e| admin_error_of(&subject.id, &e));
                let _ = reply.send(answer);
            }
            Request::AdminCheckpoint { reply } => {
                let answer = kernel
                    .checkpoint()
                    .map(|_| AdminAnswer::Checkpoint(standing_of(kernel.standing()).checkpoint))
                    .map_err(|e| AdminError::Internal(format!("the checkpoint failed: {e}")));
                let _ = reply.send(answer);
            }
            Request::AdvanceTime { to_us, reply } => {
                let answer = kernel.advance_time(0, &Subject::trusted(TIME_SUBJECT), to_us);
                // A tick that fired deadlines committed a unit like any
                // other: its events reach the watches now.
                if let Ok(Reply::Advanced { fired, .. }) = &answer
                    && !fired.is_empty()
                {
                    fan_out(&kernel, &mut sessions);
                }
                // A tick behind journal time is not a fault: an operator's
                // word moved time ahead (DEC-44). The clock is told where
                // time is, to continue from there.
                let answer = answer.map_err(|e| {
                    if e.code == codes::NOT_MONOTONE {
                        TickRefused::Behind {
                            now_us: kernel.logical_us(),
                        }
                    } else {
                        TickRefused::Other(e)
                    }
                });
                let _ = reply.send(answer);
            }
            Request::Open {
                subject,
                token,
                secret,
                queue,
                reply,
            } => {
                expire_resumable(&mut kernel, &mut resumable, &shared);
                let mut counts = locked(&shared.sessions_per_subject);
                let open = counts.entry(subject.id.clone()).or_insert(0);
                let answer = if *open >= shared.session_cap_per_subject {
                    Err(error_payload(
                        0,
                        codes::LIMIT_EXCEEDED,
                        "session cap",
                        &format!("{} sessions of `{}` are open", *open, subject.id),
                    ))
                } else {
                    *open += 1;
                    let mut next = locked(&shared.next_session);
                    let session = *next;
                    *next += 1;
                    sessions.insert(
                        session,
                        SessionState {
                            subject,
                            token,
                            txn_aborted: None,
                            watches: BTreeMap::new(),
                            next_watch: 1,
                            queue,
                            secret,
                            cursor_windows: BTreeMap::new(),
                        },
                    );
                    Ok(session)
                };
                let _ = reply.send(answer);
            }
            Request::Resume {
                offered,
                fresh,
                secret,
                subject,
                listener,
                queue,
                reply,
            } => {
                expire_resumable(&mut kernel, &mut resumable, &shared);
                let expired = || {
                    error_payload(
                        0,
                        codes::RESUME_EXPIRED,
                        "RESUME",
                        "token unknown or expired",
                    )
                };
                let answer = match resumable.remove(&offered) {
                    None => Err(expired()),
                    // The token belongs to its subject and its transport
                    // class; anyone else gets the generic answer.
                    Some(found)
                        if found.state.subject.id != subject.id || found.listener != listener =>
                    {
                        tracing::warn!(
                            target: "latticedb::security",
                            event = "security.resume_refused",
                            session = found.session,
                            "RESUME with another subject's or transport's token refused"
                        );
                        resumable.insert(offered, found);
                        Err(expired())
                    }
                    Some(mut found) => {
                        let session = found.session;
                        // A reattached session authenticates its CANCELs with
                        // the fresh secret the READY carries.
                        found.state.secret = secret;
                        // The token is single-use: the next one is the READY's.
                        // (A watch the cache can no longer continue is
                        // dropped and named by the fan-out that follows —
                        // §12.21.)
                        found.state.token = fresh;
                        found.state.queue = queue;
                        sessions.insert(session, found.state);
                        fan_out(&kernel, &mut sessions);
                        Ok(Resumed { session })
                    }
                };
                let _ = reply.send(answer);
            }
            Request::Release {
                session,
                listener,
                delivered,
            } => {
                expire_resumable(&mut kernel, &mut resumable, &shared);
                let Some(mut state) = sessions.remove(&session) else {
                    continue;
                };
                if state.token.is_empty() {
                    finalize(&mut kernel, &shared, session, &state);
                    continue;
                }
                // Each watch resumes from what the connection SENT — or from
                // its start, if it sent nothing.
                for (id, watch) in state.watches.iter_mut() {
                    watch.cursor = delivered.get(id).map_or(watch.from, |sent| {
                        let sent = *sent;
                        watch.cursor.min(sent)
                    });
                }
                let released_us = (shared.clock)();
                resumable.insert(
                    state.token.clone(),
                    Resumable {
                        session,
                        state,
                        released_us,
                        listener,
                    },
                );
            }
            Request::Operator {
                session,
                request_id,
                verb,
                reply,
            } => {
                let refused =
                    |code, hint: &str, detail: &str| error_payload(request_id, code, hint, detail);
                let Some(state) = sessions.get(&session) else {
                    let _ = reply.send(Err(refused(codes::AUTH_FAILED, "no session", "")));
                    continue;
                };
                let subject = state.subject.clone();
                // STATUS asks for no scope; CHECKPOINT and REINDEX ask for
                // `administer` in the ceiling AND the catalog's grant, and a
                // refusal is journaled as a denied read's (DEC-44).
                let answer = match verb {
                    OperatorVerb::Status => Ok(status_standing(&kernel, session)),
                    OperatorVerb::Checkpoint => kernel
                        .authorize_admin(&subject, "CHECKPOINT")
                        .and_then(|()| {
                            kernel.checkpoint().map_err(|e| {
                                KernelError::new(
                                    codes::INTERNAL,
                                    "the checkpoint failed",
                                    e.to_string(),
                                )
                            })
                        })
                        .map(|report| {
                            let mut t = TlvMap::new();
                            operator::put_checkpoint(
                                &mut t,
                                &operator::Checkpoint {
                                    generation: report.generation,
                                    snapshot_id: report.snapshot_id,
                                    parts: report.parts as u64,
                                    cells: report.cells,
                                    created_lsn: report.created_lsn,
                                },
                            );
                            t
                        }),
                    OperatorVerb::Reindex => kernel
                        .authorize_admin(&subject, "REINDEX")
                        .and_then(|()| kernel.rebuild_indices())
                        .map(|()| {
                            let indices = kernel.state().indices();
                            let mut t = TlvMap::new();
                            operator::put_reindexed(
                                &mut t,
                                &operator::Reindexed {
                                    views: indices.views().len() as u64,
                                    rebuilds: indices.rebuilds(),
                                },
                            );
                            t
                        }),
                };
                // A refused verb is said in the host's log, not only to the client.
                if let Err(refused) = &answer {
                    tracing::warn!(
                        target: "latticedb::host",
                        event = "host.operator_refused",
                        verb = verb.name(),
                        session,
                        code = refused.code,
                        hint = %refused.hint,
                        "an operator verb was refused"
                    );
                }
                let payload = answer.map_or_else(
                    |e| refused(e.code, &e.hint, &e.detail),
                    |mut t| {
                        t.put_u64(REQUEST_ID, request_id);
                        t.encode()
                    },
                );
                let _ = reply.send(Ok(payload));
            }
            Request::Write {
                session,
                frame_type,
                payload,
                reply,
            } => {
                let request_id = request_id_of(&payload);
                let Some(state) = sessions.get_mut(&session) else {
                    let _ = reply.send(Err(error_payload(
                        request_id,
                        codes::AUTH_FAILED,
                        "no session",
                        "",
                    )));
                    continue;
                };
                let subject = state.subject.clone();
                // The kernel holds the rule (DEC-53): a refusal while the
                // session's txn is open ends it, and it stays ended until
                // the client's TXN_ROLLBACK or TXN_COMMIT. The wire adds one
                // thing — the request's number (SPEC-02 §12.30).
                // Nothing runs behind the failure — not even a frame the
                // host could not read (SPEC-02 §12.30).
                let ended_before = kernel.ended_refusal(session);
                let was_ended = ended_before.is_some();
                let result = match ended_before {
                    Some(refused) => Err(refused),
                    None => decode_command(frame_type, &payload).inspect_err(|_e| {
                        // A command that failed before the kernel read it
                        // ends the txn just the same: through the kernel, so
                        // that the rule is one.
                        let _ = kernel.fail_txn(
                            session,
                            &format!("a {frame_type:?} frame the host could not read"),
                        );
                    }),
                };
                let result = result.and_then(|cmd| kernel.execute(session, &subject, &cmd));
                if !was_ended
                    && result.is_err()
                    && kernel.txn_ended(session).is_some()
                    && let Some(s) = sessions.get_mut(&session)
                {
                    s.txn_aborted = Some(request_id);
                }
                let committed = result.is_ok() && !kernel.in_txn(session);
                let aborted = sessions.get(&session).and_then(|s| s.txn_aborted);
                let answer = result
                    .map(|r| ack_payload(request_id, &r))
                    .map_err(|e| {
                        if e.code == codes::NO_OPEN_TXN && e.hint == lattice_tx::TXN_ABORTED
                            && let Some(failed) = aborted {
                                return error_payload(
                                    request_id,
                                    codes::NO_OPEN_TXN,
                                    lattice_tx::TXN_ABORTED,
                                    &format!(
                                        "request {failed} aborted the txn; TXN_ROLLBACK or TXN_COMMIT ends it — this command was not run"
                                    ),
                                );
                            }
                        error_from(request_id, &e)
                    });
                if committed {
                    fan_out(&kernel, &mut sessions);
                }
                let _ = reply.send(answer);
            }
            Request::Txn {
                session,
                begin,
                reply,
            } => {
                let aborted = sessions.get(&session).and_then(|s| s.txn_aborted);
                let refused = |failed: u64, committed: bool| {
                    KernelError::new(
                        codes::NO_OPEN_TXN,
                        "txn aborted",
                        format!(
                            "request {failed} aborted the txn; {}",
                            if committed {
                                "nothing was committed"
                            } else {
                                "it is rolled back, nothing applied"
                            }
                        ),
                    )
                };
                // The kernel holds the rule (DEC-53): a failed txn stays ended
                // until this frame ends it; the wire names the request.
                let naming = |e: KernelError, committed: bool| {
                    if e.code == codes::NO_OPEN_TXN
                        && e.hint == lattice_tx::TXN_ABORTED
                        && let Some(failed) = aborted
                    {
                        return refused(failed, committed);
                    }
                    e
                };
                let outcome = match begin {
                    Some(true) => kernel
                        .begin_txn(session)
                        .map(|()| TlvMap::new())
                        .map_err(|e| naming(e, false)),
                    Some(false) => kernel.commit_txn(session).map(|lsns| {
                        let mut t = TlvMap::new();
                        t.put_u64(FIRST_LSN, lsns.first);
                        t.put_u64(LAST_LSN, lsns.last);
                        t
                    }),
                    None => kernel.rollback_txn(session).map(|()| TlvMap::new()),
                };
                let outcome = outcome.map_err(|e| naming(e, true));
                // A ROLLBACK, or a COMMIT that had nothing to commit, ended
                // the failed txn: the kernel forgot it, and so does the wire.
                if begin != Some(true)
                    && aborted.is_some()
                    && kernel.txn_ended(session).is_none()
                    && let Some(s) = sessions.get_mut(&session)
                {
                    s.txn_aborted = None;
                }
                if begin == Some(false) && outcome.is_ok() {
                    fan_out(&kernel, &mut sessions);
                }
                let _ =
                    reply.send(outcome.map_err(|e| error_payload(0, e.code, &e.hint, &e.detail)));
            }
            Request::Watch {
                session,
                kinds,
                min_epoch,
                subtree,
                reply,
            } => {
                // A named root is a node the subject names: no grant covering
                // it is `FORBIDDEN` by name — never an empty watch (§12.18 b).
                if let Some(root) = subtree {
                    let Some(state) = sessions.get(&session) else {
                        let _ = reply.send(Err(error_payload(
                            0,
                            codes::NOT_FOUND,
                            "WATCH_SUB",
                            "the session is gone",
                        )));
                        continue;
                    };
                    let subject = state.subject.clone();
                    if let Err(e) = kernel.authorize_watch(&subject, root) {
                        let _ = reply.send(Err(error_payload(0, e.code, &e.hint, &e.detail)));
                        continue;
                    }
                }
                let floor = kernel.watch_cache_floor();
                let answer = 'admit: {
                    let Some(state) = sessions.get_mut(&session) else {
                        break 'admit Err(error_payload(0, codes::AUTH_FAILED, "no session", ""));
                    };
                    match min_epoch {
                        // §12.21: the kernel's buffer is the resume cache —
                        // an epoch it no longer holds is refused, never skipped.
                        Some(e) if e < floor => Err(error_payload(
                            0,
                            codes::RESUME_EXPIRED,
                            "WATCH_SUB",
                            &format!(
                                "the retained events start after `{floor}`; `{e}` is no longer held"
                            ),
                        )),
                        // No `min_epoch` = from the current epoch on.
                        from => {
                            let current = kernel.last_lsn();
                            let watch_id = state.next_watch;
                            state.next_watch += 1;
                            state.watches.insert(
                                watch_id,
                                Watch {
                                    kinds,
                                    from: from.unwrap_or(current),
                                    cursor: from.unwrap_or(current),
                                    subtree,
                                    paused: false,
                                },
                            );
                            let mut t = TlvMap::new();
                            t.put_u64(WATCH_ID, watch_id);
                            t.put_u64(CURRENT_EPOCH, current);
                            Ok(t)
                        }
                    }
                };
                // A watch registered behind the current epoch gets its
                // backlog from the cache now, not at the next commit.
                if answer.is_ok() {
                    fan_out(&kernel, &mut sessions);
                }
                let _ = reply.send(answer);
            }
            Request::Unwatch { session, watch_id } => {
                if let Some(state) = sessions.get_mut(&session) {
                    state.watches.remove(&watch_id);
                }
            }
            Request::Renew {
                session,
                frames,
                reply,
            } => {
                if let Some(state) = sessions.get(&session) {
                    locked(&state.queue).renew(frames);
                    // Credit is what a stalled subscriber waits for.
                    fan_out(&kernel, &mut sessions);
                }
                let _ = reply.send(());
            }
            Request::Drop { session } => {
                if let Some(state) = sessions.remove(&session) {
                    finalize(&mut kernel, &shared, session, &state);
                }
            }
            Request::Read {
                session,
                read,
                options,
                reply,
            } => {
                let answer = match sessions.get(&session) {
                    None => Err(error_payload(
                        0,
                        codes::NOT_FOUND,
                        "session",
                        "the session is gone",
                    )),
                    Some(state) => {
                        let subject = state.subject.clone();
                        match frame_read(
                            &read,
                            &options,
                            state,
                            shared.max_frame_bytes,
                            (shared.cursor_window_rows, shared.cursor_window_bytes),
                        ) {
                            Err(payload) => Err(payload),
                            Ok((read, allowance)) => {
                                let outcome = kernel
                                    .read_as(session, &subject, &read)
                                    .map(|reply| (reply, allowance));
                                if let Some(state) = sessions.get_mut(&session) {
                                    match (&outcome, &options, &read) {
                                        (
                                            Ok((ReadReply::Cursor(id), Some(window))),
                                            Options::Open { .. },
                                            _,
                                        ) => {
                                            state.cursor_windows.insert(
                                                *id,
                                                (window.rows as u32, window.bytes as u64),
                                            );
                                        }
                                        (
                                            Ok((ReadReply::Closed, _)),
                                            _,
                                            ReadOp::CursorClose { cursor },
                                        ) => {
                                            state.cursor_windows.remove(cursor);
                                        }
                                        _ => {}
                                    }
                                }
                                outcome.map_err(|e| error_payload(0, e.code, &e.hint, &e.detail))
                            }
                        }
                    }
                };
                let _ = reply.send(answer);
            }
            Request::SchemaPlan {
                session,
                ops,
                reply,
            } => {
                let answer = match sessions.get(&session) {
                    None => Err(error_payload(
                        0,
                        codes::NOT_FOUND,
                        "SCHEMA_PLAN",
                        "the session is gone",
                    )),
                    Some(state) => {
                        let subject = state.subject.clone();
                        kernel
                            .schema_plan_as(&subject, &ops)
                            .map_err(|e| error_payload(0, e.code, &e.hint, &e.detail))
                    }
                };
                let _ = reply.send(answer);
            }
            Request::Cancel {
                session,
                secret,
                target,
                reply,
            } => {
                let answer = match sessions.get_mut(&session) {
                    None => Err(error_payload(
                        0,
                        codes::NOT_FOUND,
                        "CANCEL",
                        "no session of that id",
                    )),
                    Some(state) if state.secret != secret[..] => {
                        tracing::warn!(
                            target: "latticedb::security",
                            event = "security.cancel_secret_mismatch",
                            session,
                            "CANCEL with another session's secret refused"
                        );
                        Err(error_payload(
                            0,
                            codes::AUTH_FAILED,
                            "CANCEL",
                            "the secret is not this session's",
                        ))
                    }
                    Some(state) => {
                        let mut queue = locked(&state.queue);
                        queue.flag_cancel(target);
                        Ok(())
                    }
                };
                let _ = reply.send(answer);
            }
        }
    }
    // Shutdown: nothing unvalidated survives the listener.
    for session in sessions
        .keys()
        .copied()
        .chain(resumable.values().map(|r| r.session))
    {
        if kernel.in_txn(session) || kernel.txn_ended(session).is_some() {
            let _ = kernel.rollback_txn(session);
        }
    }
    let _ = back.send((db.key.clone(), kernel));
}

/// The subject the Host advances journal time under (SPEC-03 §9.12): time is
/// a global fact the Host owns, never a session's private view.
const TIME_SUBJECT: &str = "host";

/// A read as the kernel runs it, with what a fetch's first frame resolved:
/// the allowance it runs on from its next frames (§12.13 b). `None` for
/// every other read.
fn frame_read(
    read: &ReadOp,
    options: &Options,
    state: &SessionState,
    max_frame: u64,
    default_window: (u32, u64),
) -> Result<(ReadOp, Option<Budget>), Vec<u8>> {
    match (options, read) {
        (Options::Fetch { budget }, ReadOp::CursorFetch { cursor, .. }) => {
            let Some((window_rows, window_bytes)) = state.cursor_windows.get(cursor) else {
                return Err(error_payload(
                    0,
                    codes::NOT_FOUND,
                    "cursor",
                    &format!("cursor {cursor} is not open; open a cursor first (CURSOR_OPEN)"),
                ));
            };
            let rows = budget.rows.unwrap_or(*window_rows);
            let bytes = budget.bytes.unwrap_or(*window_bytes);
            if rows > *window_rows || bytes > *window_bytes {
                return Err(error_payload(
                    0,
                    codes::LIMIT_EXCEEDED,
                    "budget",
                    &format!(
                        "the budget ({rows} rows, {bytes} bytes) is above the cursor's window \
                         ({} rows, {} bytes): the window is the largest page, and a budget is \
                         never clamped — ask for less",
                        *window_rows, *window_bytes
                    ),
                ));
            }
            // The page is bounded by what the connection can send now
            // (the byte bound it sent) and by what a frame can hold.
            let ReadOp::CursorFetch { budget: page, .. } = read else {
                return Err(error_payload(
                    0,
                    codes::INTERNAL,
                    "CURSOR_FETCH",
                    "not a fetch",
                ));
            };
            let frame = max_frame.saturating_sub(FRAME_SLACK).min(page.bytes as u64);
            Ok((
                ReadOp::CursorFetch {
                    cursor: *cursor,
                    budget: Budget {
                        rows: rows as usize,
                        bytes: bytes.min(frame) as usize,
                    },
                },
                Some(Budget {
                    rows: rows as usize,
                    bytes: bytes as usize,
                }),
            ))
        }
        (Options::Open { window }, _) => Ok((
            read.clone(),
            Some(Budget {
                rows: window.rows.unwrap_or(default_window.0) as usize,
                bytes: window.bytes.unwrap_or(default_window.1) as usize,
            }),
        )),
        _ => Ok((read.clone(), None)),
    }
}

/// What a frame's header and the record batch's framing take of
/// `max_frame`: a page's kernel budget leaves it free.
const FRAME_SLACK: u64 = 512;

/// The least credit a page is made for, in bytes: under it the fetch waits
/// for a renewal rather than page one row at a time.
const MIN_PAGE_BYTES: u64 = 256;

/// A session whose connection ended without BYE: resumable by its token
/// until the TTL passes (SPEC-02 §5).
struct Resumable {
    session: u64,
    state: SessionState,
    released_us: u64,
    listener: &'static str,
}

/// What a resumed connection gets: its session.
struct Resumed {
    session: u64,
}

/// A session that will not come back: its explicit txn rolls back and its
/// place under the cap is free.
fn finalize(kernel: &mut Kernel, shared: &Shared, session: u64, state: &SessionState) {
    if kernel.in_txn(session) || kernel.txn_ended(session).is_some() {
        let _ = kernel.rollback_txn(session);
    }
    // The session's cursors go with it (§8: the server owns their life).
    kernel.forget_cursors(session);
    let mut counts = locked(&shared.sessions_per_subject);
    if let Some(c) = counts.get_mut(&state.subject.id) {
        *c = c.saturating_sub(1);
    }
}

/// Resumable sessions past their TTL end for good. Lazy — checked whenever
/// the table is touched, so no timer thread exists for it.
fn expire_resumable(
    kernel: &mut Kernel,
    resumable: &mut BTreeMap<String, Resumable>,
    shared: &Shared,
) {
    let now = (shared.clock)();
    let ttl_us = shared.resume_ttl_s.saturating_mul(1_000_000);
    let stale: Vec<String> = resumable
        .iter()
        .filter(|(_, r)| now.saturating_sub(r.released_us) >= ttl_us)
        .map(|(token, _)| token.clone())
        .collect();
    for token in stale {
        if let Some(found) = resumable.remove(&token) {
            finalize(kernel, shared, found.session, &found.state);
        }
    }
}

/// After a committed unit: every watch of every session gets the unit's
/// events it admits, into that session's own queue (§12.21).
/// After a committed unit, a subscription, a renewal or a resume: every
/// watch of every session gets the units it admits — whole units only, in
/// order — into that session's own queue (§12.21). A unit that does not
/// fit the window waits (the watch keeps its place); a watch whose place
/// the kernel's cache no longer holds is dropped and named.
fn fan_out(kernel: &Kernel, sessions: &mut BTreeMap<u64, SessionState>) {
    let floor = kernel.watch_cache_floor();
    for state in sessions.values_mut() {
        if state.watches.is_empty() {
            continue;
        }
        let mut queue = locked(&state.queue);
        let lost: Vec<u64> = state
            .watches
            .iter()
            .filter(|(_, w)| w.cursor < floor)
            .map(|(id, _)| *id)
            .collect();
        for id in &lost {
            state.watches.remove(id);
            queue.lost.push(*id);
        }
        let ids: Vec<u64> = state.watches.keys().copied().collect();
        let mut pushed = !lost.is_empty();
        for id in ids {
            let Some(watch) = state.watches.get(&id) else {
                continue;
            };
            let mut cursor = watch.cursor;
            let mut paused = watch.paused;
            // A unit is read whole or not at all: a page that ends inside a
            // unit is re-read larger, so the cursor never steps into a unit
            // whose events continue past the page (they would be skipped
            // forever — the next page is strictly after the cursor).
            let mut page_size = EVENT_PAGE;
            'pages: loop {
                let page = kernel.watch_events_since_as(cursor, page_size, &state.subject);
                if page.is_empty() {
                    break;
                }
                let full = page.len() == page_size;
                let mut i = 0;
                while i < page.len() {
                    let lsn = page[i].lsn;
                    let width = page[i..].iter().take_while(|e| e.lsn == lsn).count();
                    if full && i + width == page.len() {
                        page_size = page_size.saturating_mul(4);
                        continue 'pages;
                    }
                    let unit: Vec<WatchEvent> = page[i..]
                        .iter()
                        .take_while(|e| e.lsn == lsn)
                        .filter(|e| watch.matches(kernel, e))
                        .cloned()
                        .collect();
                    if unit.len() > queue.room {
                        // The window cannot hold the unit whole: the watch
                        // keeps its place until credit comes — and the
                        // subscriber is told once per stall (§6).
                        if !paused {
                            paused = true;
                            queue.notices.push_back((id, notice_tags::WATCH_PAUSED));
                            pushed = true;
                        }
                        break 'pages;
                    }
                    if paused {
                        // Credit came: delivery resumes, and the subscriber
                        // is told.
                        paused = false;
                        queue.notices.push_back((id, notice_tags::WATCH_RESUMED));
                    }
                    for ev in unit {
                        queue.push(id, ev);
                        pushed = true;
                    }
                    cursor = lsn;
                    i += width;
                }
                if !full {
                    break;
                }
            }
            if let Some(watch) = state.watches.get_mut(&id) {
                watch.cursor = cursor;
                watch.paused = paused;
            }
        }
        if pushed {
            queue.wake();
        }
    }
}

fn request_id_of(payload: &[u8]) -> u64 {
    TlvMap::decode_request(payload)
        .ok()
        .and_then(|t| t.request_id_value())
        .unwrap_or(0)
}

fn ack_payload(request_id: u64, reply: &Reply) -> Vec<u8> {
    let mut t = TlvMap::new();
    t.put_u64(REQUEST_ID, request_id);
    match reply {
        Reply::Created(node) => t.put(NODE, node.0.to_le_bytes().to_vec()),
        Reply::Edge(id) => t.put_u64(EDGE_ID, *id),
        Reply::Attr { node } => t.put(NODE, node.0.to_le_bytes().to_vec()),
        // DEC-45: the first key written, and how many cells.
        Reply::Rows {
            node,
            first_k,
            count,
        } => {
            t.put(NODE, node.0.to_le_bytes().to_vec());
            ack::put_appended(
                &mut t,
                &ack::Appended {
                    first_k: *first_k,
                    count: *count,
                },
            );
        }
        // DEC-45: the state the node left, what an effect spawned, what was
        // cancelled.
        Reply::Action {
            node,
            from,
            to,
            spawned,
            cancelled,
        } => {
            t.put(NODE, node.0.to_le_bytes().to_vec());
            t.put_str(STATE, to.as_str());
            ack::put_acted(
                &mut t,
                &ack::Acted {
                    from: from.as_str().to_string(),
                    spawned: spawned.iter().map(|node| node.0).collect(),
                    cancelled: cancelled
                        .iter()
                        .map(|(node, transition)| (node.0, transition.as_str().to_string()))
                        .collect(),
                },
            );
        }
        // DEC-44: the time reached, and every deadline that fired.
        Reply::Advanced { to_us, fired } => operator::put_advanced(
            &mut t,
            &operator::Advanced {
                to_us: *to_us,
                fired: fired
                    .iter()
                    .map(|(node, transition)| (node.0, transition.as_str().to_string()))
                    .collect(),
            },
        ),
        // The schema epoch a schema txn brought (§12.33).
        Reply::Schema { epoch } => {
            t.put_u64(lattice_wire::schema::schema_tags::SCHEMA_EPOCH, *epoch);
        }
        _ => {}
    }
    t.encode()
}

/// A §7 write command from its TLV payload (tags per `commands::tags`; the
/// control tags above for the ids). Values cross with the one inline value
/// codec (SPEC-02 §12.22, §12.32).
fn decode_command(frame_type: FrameType, payload: &[u8]) -> Result<Command, KernelError> {
    let t = TlvMap::decode_request(payload).map_err(|e| {
        KernelError::new(
            codes::INVALID_KEY,
            "the payload does not decode",
            e.to_string(),
        )
    })?;
    let invalid = |hint: &str, detail: &str| KernelError::new(codes::INVALID_KEY, hint, detail);
    let key = |tag: u16| -> Result<Key, KernelError> {
        let Some(text) = t.get_str(tag).filter(|s| !s.is_empty()) else {
            return Err(invalid("", "a key"));
        };
        Key::parse(text).map_err(|e| invalid("", &e.to_string()))
    };
    // A node_ref is `u32` LE — the width the wire crate's command layer
    // reads (`commands.rs`), one codec for both.
    let node = |tag: u16| -> Result<NodeId, KernelError> {
        le_u32(&t, tag)
            .map(NodeId)
            .ok_or_else(|| invalid("", "a node id (u32, 4 bytes LE)"))
    };
    let text = |tag: u16| t.get_str(tag).unwrap_or("").to_string();
    let command = match frame_type {
        FrameType::CreateNode => {
            let parent = if t.get(wire::PARENT).is_some() {
                Some(node(wire::PARENT)?)
            } else {
                None
            };
            Command::CreateNode {
                graph: key(wire::GRAPH)?,
                node_type: key(wire::TYPE_KEY)?,
                parent,
                attrs: initial_attrs(&t)?,
            }
        }
        FrameType::DeleteNode => Command::DeleteNode {
            node: node(wire::NODE)?,
            cascade: t
                .get(wire::CASCADE)
                .and_then(|b| b.first())
                .is_some_and(|b| *b != 0),
        },
        FrameType::Link => {
            let kind = t
                .get(wire::KIND)
                .and_then(|b| b.first().copied())
                .ok_or_else(|| invalid("LINK", "a kind (one byte)"))?;
            // `aux` is a `u32` (§12.22) — LINK's params; no tag = none.
            let aux = match t.get(wire::AUX) {
                None => 0,
                Some(bytes) => <[u8; 4]>::try_from(bytes)
                    .map(u32::from_le_bytes)
                    .map_err(|_| invalid("LINK", "aux is a u32 (4 bytes LE)"))?,
            };
            // A GUARD's parameters ride beside `aux` (§12.33); the kernel
            // says what kind may carry them.
            let guard = lattice_wire::commands::decode_guard(&t)
                .map_err(|e| invalid(&e.hint, &e.detail))?;
            Command::Link {
                src: node(wire::SRC)?,
                dst: node(wire::DST)?,
                kind,
                aux,
                guard,
            }
        }
        FrameType::Unlink => Command::Unlink {
            edge: t
                .get_u64(wire::EDGE_ID)
                .ok_or_else(|| invalid("UNLINK", "an edge id (u64)"))?,
        },
        FrameType::AttrSet => {
            let value = decode_inline_value(
                t.get(wire::VALUE)
                    .ok_or_else(|| invalid("ATTR_SET", "a VALUE"))?,
            )?;
            Command::AttrSet {
                node: node(wire::NODE)?,
                attr: key(wire::ATTR)?,
                value,
            }
        }
        // Rows and cells cross as lists of entries with the one inline
        // value codec (§7, §12.32).
        FrameType::RowAppend => {
            let (node, set, rows) = lattice_wire::commands::decode_row_append(&t)
                .map_err(|e| KernelError::new(e.code, &e.hint, &e.detail))?;
            Command::RowAppend {
                node: NodeId(node),
                set,
                rows,
            }
        }
        FrameType::CellsAppend => {
            let (node, attr, cells) = lattice_wire::commands::decode_cells_append(&t)
                .map_err(|e| KernelError::new(e.code, &e.hint, &e.detail))?;
            Command::CellsAppend {
                node: NodeId(node),
                attr,
                cells,
            }
        }
        FrameType::Action => {
            let actor = match text(wire::ACTOR_HINT).as_str() {
                "" | "human" => ActorClass::Human,
                "agent" => ActorClass::Agent,
                other => {
                    return Err(invalid(
                        "ACTION",
                        &format!("actor_hint `{other}` is not a client class (human | agent)"),
                    ));
                }
            };
            Command::Action {
                node: node(wire::NODE)?,
                transition: key(wire::TRANSITION)?,
                actor,
                payload: None,
            }
        }
        // The schema plane (§12.33): the ops as the wire carries them.
        FrameType::SchemaTxn => Command::SchemaTxn {
            ops: lattice_wire::schema::decode_ops(
                t.get(lattice_wire::schema::schema_tags::OPS)
                    .ok_or_else(|| invalid("SCHEMA_TXN", "an ops list (tag 0x0120)"))?,
            )
            .map_err(|e| invalid(&e.hint, &e.detail))?,
        },
        FrameType::Grant | FrameType::Revoke => {
            let subject = text(wire::GRANT_SUBJECT);
            if subject.is_empty() {
                return Err(invalid("GRANT", "a subject"));
            }
            let target = match text(wire::GRANT_TARGET).split_once(':') {
                Some(("graph", k)) => {
                    GrantTarget::Graph(Key::parse(k).map_err(|e| invalid("GRANT", &e.to_string()))?)
                }
                Some(("node", n)) => GrantTarget::Node(
                    n.parse::<u32>()
                        .map(NodeId)
                        .map_err(|e| invalid("GRANT", &e.to_string()))?,
                ),
                Some(("database", "")) | None if text(wire::GRANT_TARGET) == "database" => {
                    GrantTarget::Database
                }
                _ => {
                    return Err(invalid(
                        "GRANT",
                        "a target: `database`, `graph:<key>` or `node:<id>`",
                    ));
                }
            };
            if frame_type == FrameType::Grant {
                Command::Grant {
                    grant: Grant {
                        role: key(wire::GRANT_ROLE)?,
                        subject,
                        target,
                    },
                }
            } else {
                Command::Revoke {
                    role: key(wire::GRANT_ROLE)?,
                    subject,
                    target,
                }
            }
        }
        // DEC-44: the operator's word on journal time — a command like the
        // Host clock's own, authorized as planning authorizes it.
        FrameType::AdvanceTime => Command::AdvanceTime {
            to_us: t
                .get_u64(op::TO_US)
                .ok_or_else(|| invalid("ADVANCE_TIME", "to_us (u64, µs)"))?,
        },
        _ => {
            return Err(KernelError::new(codes::INTERNAL, "not a write command", ""));
        }
    };
    Ok(command)
}

/// `INITIAL_ATTRS`: repeated `[u32 name_len][name][u32 value_len][value]`
/// with the one inline value codec (§12.32).
fn initial_attrs(t: &TlvMap) -> Result<Vec<(Key, Value)>, KernelError> {
    let Some(bytes) = t.get(wire::INITIAL_ATTRS) else {
        return Ok(Vec::new());
    };
    let invalid = |detail: &str| KernelError::new(codes::INVALID_KEY, "INITIAL_ATTRS", detail);
    let prefixed = |pos: usize| -> Result<(&[u8], usize), KernelError> {
        let len = bytes
            .get(pos..pos + 4)
            .and_then(|b| <[u8; 4]>::try_from(b).ok())
            .map(u32::from_le_bytes)
            .ok_or_else(|| invalid("truncated length"))? as usize;
        let value = bytes
            .get(pos + 4..pos + 4 + len)
            .ok_or_else(|| invalid("truncated value"))?;
        Ok((value, pos + 4 + len))
    };
    let mut attrs = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let (name, next) = prefixed(pos)?;
        let (value, next) = prefixed(next)?;
        pos = next;
        let name = std::str::from_utf8(name)
            .map_err(|_| invalid("the name is not utf8"))?
            .to_string();
        let value = decode_inline_value(value)?;
        attrs.push((
            Key::parse(name).map_err(|e| invalid(&e.to_string()))?,
            value,
        ));
    }
    Ok(attrs)
}

/// The wire's one inline value codec (SPEC-02 §12.22); a value that does
/// not decode is `INVALID_KEY` naming why.
fn decode_inline_value(bytes: &[u8]) -> Result<Value, KernelError> {
    lattice_wire::value::decode_inline(bytes)
        .map_err(|e| KernelError::new(codes::INVALID_KEY, "value", e.to_string()))
}

#[cfg(test)]
mod tests {
    //! A fault close on a socket pair (SPEC-02 §4, DEC-51).
    use super::*;

    /// The end of the stream goes out while the peer is still open; what
    /// the peer then sends is read, and the drain returns when it closes —
    /// not at the budget.
    #[test]
    fn a_fault_close_ends_the_stream_first_and_reads_until_the_peer_closes() {
        let (first, mut peer) = UnixStream::pair().expect("a socket pair");
        let mut server = Stream::Uds(first);
        let reader = std::thread::spawn(move || {
            peer.set_read_timeout(Some(Duration::from_secs(2)))
                .expect("the timeout");
            let mut byte = [0u8; 1];
            assert_eq!(Read::read(&mut peer, &mut byte).expect("the end"), 0);
            Write::write_all(&mut peer, b"still in flight").expect("in flight");
        });
        let began = Instant::now();
        close_after_fault(&mut server, Duration::from_secs(2));
        reader.join().expect("the peer thread");
        let took = began.elapsed();
        assert!(
            took < Duration::from_secs(1),
            "returned when the peer closed, after {took:?}"
        );
        // The bytes in flight were read: what is left is the end.
        let mut byte = [0u8; 1];
        assert_eq!(Read::read(&mut server, &mut byte).expect("a read"), 0);
    }

    /// A peer that never closes is held no longer than the budget. The call
    /// runs on its own thread: a drain that forgot the budget would never
    /// return, and the test says so after two and a half seconds instead of
    /// waiting for it.
    #[test]
    fn a_fault_close_of_a_peer_that_never_closes_ends_at_the_budget() {
        let (first, mut peer) = UnixStream::pair().expect("a socket pair");
        first
            .set_read_timeout(Some(Duration::from_secs(1)))
            .expect("the timeout");
        let mut server = Stream::Uds(first);
        Write::write_all(&mut peer, b"never closes").expect("in flight");
        let drain = std::thread::spawn(move || {
            let began = Instant::now();
            close_after_fault(&mut server, Duration::from_millis(300));
            (server, began.elapsed())
        });
        std::thread::sleep(Duration::from_millis(2_500));
        assert!(
            drain.is_finished(),
            "the drain is still running 2.5 s after a 300 ms budget"
        );
        let (mut server, took) = drain.join().expect("the drain returned");
        assert!(
            took >= Duration::from_millis(300),
            "before the budget: {took:?}"
        );
        assert!(took < Duration::from_secs(2), "past the budget: {took:?}");
        // Its bytes were read: nothing is left, and it is still open.
        let mut byte = [0u8; 1];
        match Read::read(&mut server, &mut byte) {
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock) => {}
            other => panic!("the bytes in flight were left unread: {other:?}"),
        }
    }

    /// `send` marks the connection whose last frame was an ERROR, and only
    /// that: the mark is what the connection thread closes gracefully on.
    #[test]
    fn send_marks_a_connection_whose_last_frame_was_an_error() {
        let (first, _peer) = UnixStream::pair().expect("a socket pair");
        let mut stream = Stream::Uds(first);
        assert!(!LAST_WAS_ERROR.with(|last| last.get()));
        send(&mut stream, &Frame::new(FrameType::Error, Vec::new())).expect("the ERROR");
        assert!(LAST_WAS_ERROR.with(|last| last.get()));
        send(&mut stream, &Frame::new(FrameType::Pong, Vec::new())).expect("a PONG");
        assert!(!LAST_WAS_ERROR.with(|last| last.get()));
    }
}
