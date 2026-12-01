//! The Host listener (SPEC-02 §1–§6; §12.19–12.21): the UDS and TCP data
//! planes, the handshake, authentication and the session loop, over the
//! assembled kernel. One kernel thread owns the database while the listener
//! runs — every request crosses a bounded queue to it and every reply comes
//! back on the request's own channel; one thread per connection does framing,
//! credit, keepalive and the handshake. No async runtime is in the workspace
//! yet: ARCHITECTURE §8's async session tasks are threads here (recorded in
//! TASKS T-319 — whether they stay threads is the owner's call).
//!
//! What this slice carries: HELLO → PARAMS → AUTH → READY with its
//! `session_secret`, session id and credit; WINDOW_UPDATE, PING/PONG, BYE,
//! CANCEL (the secret checked); TXN_BEGIN/COMMIT/ROLLBACK; the §7 write
//! commands the provisional value codec covers (ED-18); WATCH_SUB /
//! WATCH_UNSUB with EVENT pushes — each subscriber's queue is the listener's
//! own, bounded by its credit (§12.21), filled by the kernel thread after
//! every committed unit and drained by its connection after every reply and
//! at every keepalive tick. Authentication: `uds_peer` (SCM_CREDENTIALS →
//! the host map) and the two-step `scram_sha_256`; `trust` is library mode
//! only and refused on the wire. Refused by name until their own slices:
//! reads over the wire (Arrow payloads, T-406), TLS (T-402), RESUME across
//! connections (its place in the handshake is SQ-64), ROW_APPEND and
//! CELLS_APPEND (ED-18).
//!
//! Tags the DECs pin (§12.19) are used as written; the rest of the control
//! TLVs here are code-owned until SQ-64 is decided, like the §7–§8 tags.

use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_schema::entities::{ActorClass, Grant, GrantTarget};
use lattice_schema::key::Key;
use lattice_tx::{Command, Kernel, KernelError, Reply, Subject, WatchEvent, codes};
use lattice_validate::RequiredScope;
use lattice_wire::auth::{AuthEngine, TlsState};
use lattice_wire::commands::tags as wire;
use lattice_wire::frame::{
    Frame, FrameError, FrameType, HEADER_LEN, check_frame_bound, parse_frame,
};
use lattice_wire::handshake::{Capabilities, WIRE_PROTOCOL_VERSION, process_hello};
use lattice_wire::tlv::TlvMap;
use std::collections::{BTreeMap, VecDeque};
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
use std::time::Duration;

#[derive(Debug)]
pub enum ServeError {
    Io(String),
    Kernel(String),
}

impl std::fmt::Display for ServeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(reason) => write!(f, "listener i/o: {reason}"),
            Self::Kernel(reason) => write!(f, "kernel: {reason}"),
        }
    }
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
    /// The database this Host serves (the policy table matches on it).
    pub database: String,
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
    /// A microsecond clock for session bookkeeping.
    pub clock: lattice_tx::Clock,
    /// READY's `session_secret` (CANCEL checks it).
    pub secret_fn: SessionSecretFn,
}

/// A running listener: where it listens and a handle to stop it.
pub struct ServeHandle {
    pub uds_path: PathBuf,
    pub tcp: Option<SocketAddr>,
    requests: SyncSender<Request>,
    kernel_rx: Receiver<Kernel>,
    stopping: Arc<AtomicBool>,
    /// In `serve`'s order: the UDS acceptor, then the TCP one if any.
    acceptors: Vec<JoinHandle<()>>,
    kernel_thread: JoinHandle<()>,
}

impl ServeHandle {
    /// Stop the listener and give the kernel back: the sockets close, the
    /// kernel thread rolls back every open txn and returns the database, and
    /// open connections end — at once when their next request finds the
    /// kernel gone, otherwise at their next keepalive tick.
    pub fn shutdown(mut self) -> Result<Kernel, ServeError> {
        self.stopping.store(true, Ordering::SeqCst);
        // Wake each acceptor with a connection to the listener's own socket:
        // it sees `stopping` and ends without serving the wake-up.
        let tcp_addr = self.tcp;
        let mut woken = vec![UnixStream::connect(&self.uds_path).is_ok()];
        if let Some(addr) = tcp_addr {
            woken.push(TcpStream::connect(addr).is_ok());
        }
        let _ = self.requests.send(Request::Shutdown);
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
        self.kernel_thread
            .join()
            .map_err(|_| ServeError::Kernel("the kernel thread panicked".into()))?;
        self.kernel_rx
            .recv()
            .map_err(|_| ServeError::Kernel("the kernel thread did not return the kernel".into()))
    }
}

enum Request {
    /// A session opened: its subject is recorded, the per-subject cap
    /// enforced (SPEC-02 §10).
    Open {
        subject: Subject,
        queue: Arc<Mutex<WatchQueue>>,
        /// The session's id once admitted.
        reply: SyncSender<Result<u64, Vec<u8>>>,
    },
    Write {
        session: u64,
        frame_type: FrameType,
        payload: Vec<u8>,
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
    UnwatchAll {
        session: u64,
    },
    /// Credit renewed: room for that many more held events (§12.21).
    Renew {
        session: u64,
        frames: u32,
    },
    /// The session ended: its watches go, its explicit txn rolls back.
    Drop {
        session: u64,
    },
    Shutdown,
}

/// Start the listener: the kernel moves to its own thread and comes back
/// with [`ServeHandle::shutdown`].
pub fn serve(
    kernel: Kernel,
    auth: AuthEngine,
    options: ServeOptions,
) -> Result<ServeHandle, ServeError> {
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
    let (req_tx, req_rx) = sync_channel::<Request>(options.queue_bound.max(1));
    let (kernel_tx, kernel_rx) = sync_channel::<Kernel>(1);
    let stopping = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(Shared {
        auth: Mutex::new(auth),
        requests: req_tx.clone(),
        options,
        next_session: Mutex::new(1),
        sessions_per_subject: Mutex::new(BTreeMap::new()),
        stopping: Arc::clone(&stopping),
    });
    let uds_path = shared.uds_path.clone();
    // Where the TCP acceptor actually listens (port 0 asks for any).
    let tcp_addr = tcp
        .as_ref()
        .and_then(|l| l.local_addr().ok())
        .or(shared.tcp);
    let kernel_thread = spawn("latticedb-kernel", {
        let shared = Arc::clone(&shared);
        move || kernel_thread(kernel, req_rx, kernel_tx, shared)
    })?;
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
    Ok(ServeHandle {
        uds_path,
        tcp: tcp_addr,
        requests: req_tx,
        kernel_rx,
        stopping,
        acceptors,
        kernel_thread,
    })
}

struct Shared {
    auth: Mutex<AuthEngine>,
    requests: SyncSender<Request>,
    options: ServeOptions,
    next_session: Mutex<u64>,
    sessions_per_subject: Mutex<BTreeMap<String, u32>>,
    stopping: Arc<AtomicBool>,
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
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Uds(s) => s.read(buf),
            Stream::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Uds(s) => s.write(buf),
            Stream::Tcp(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Uds(s) => s.flush(),
            Stream::Tcp(s) => s.flush(),
        }
    }
}

impl Stream {
    fn set_read_timeout(&self, d: Option<Duration>) -> std::io::Result<()> {
        match self {
            Stream::Uds(s) => s.set_read_timeout(d),
            Stream::Tcp(s) => s.set_read_timeout(d),
        }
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

/// A named thread of the listener, joined or detached by its handle.
fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>, ServeError> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .map_err(|e| ServeError::Io(e.to_string()))
}

fn accept_loop(acceptor: Acceptor, shared: Arc<Shared>) {
    loop {
        let (stream, listener, source) = match &acceptor {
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
                Ok((s, peer)) => (Stream::Tcp(s), "tcp", peer.ip().to_string()),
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
                if let Err(reason) = serve_connection(stream, listener, source, shared) {
                    tracing::debug!(target: "latticedb::host", event = "host.connection_closed", %reason);
                }
            })
        {
            tracing::error!(target: "latticedb::host", event = "host.connection_spawn_failed", reason = %e);
        }
    }
}

// -- control-plane TLV tags (SPEC-02 §12.19 pins the first nine) ----------------

const REQUEST_ID: u16 = 0x0001;
const DATABASE: u16 = 0x0002;
const PROTOCOL_VERSION: u16 = 0x0010;
const CAPABILITIES: u16 = 0x0011;
const MAX_FRAME: u16 = 0x0012;
const CREDIT: u16 = 0x0020;
const SESSION_SECRET: u16 = 0x0021;
const NONCE: u16 = 0x0030;
// Code-owned until SQ-64 is decided.
const ERROR_CODE: u16 = 0x0003;
const ERROR_HINT: u16 = 0x0004;
const ERROR_DETAIL: u16 = 0x0005;
const RESUME_TTL: u16 = 0x0013;
const CREDIT_BYTES: u16 = 0x0023;
const SESSION_ID: u16 = 0x0024;
const AUTH_METHOD: u16 = 0x0040;
const AUTH_STEP: u16 = 0x0041;
const AUTH_DATA: u16 = 0x0042;
const NODE: u16 = 0x0050;
const EDGE_ID: u16 = 0x0051;
const FIRST_LSN: u16 = 0x0052;
const LAST_LSN: u16 = 0x0053;
const WATCH_ID: u16 = 0x0054;
const EPOCH: u16 = 0x0055;
const KINDS: u16 = 0x0056;
const SUBTREE: u16 = 0x0057;
const TRANSITION: u16 = 0x0058;
const ENABLED: u16 = 0x0059;
const ROLE: u16 = 0x0060;
const GRANT_SUBJECT: u16 = 0x0061;
const GRANT_TARGET: u16 = 0x0062;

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

/// Read exactly one frame: the 5-byte header decides the length and the
/// bound before any body is read (an over-bound frame is refused without
/// reading its body — the stream is desynced anyway).
fn read_frame(stream: &mut Stream, max_frame: u64) -> Result<Frame, ReadFault> {
    let mut header = [0u8; HEADER_LEN];
    stream.read_exact(&mut header).map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => ReadFault::Idle,
        _ => ReadFault::Closed(e.to_string()),
    })?;
    let len = check_frame_bound(&header, max_frame)
        .map_err(|e| ReadFault::Refused(frame_code(&e), e.to_string()))?;
    let mut payload = vec![0u8; len as usize];
    stream
        .read_exact(&mut payload)
        .map_err(|e| ReadFault::Closed(e.to_string()))?;
    parse_frame(header[0], payload).map_err(|e| ReadFault::Refused(frame_code(&e), e.to_string()))
}

fn frame_code(e: &FrameError) -> u16 {
    match e {
        FrameError::FrameTooLarge { .. } => codes::FRAME_TOO_LARGE,
        _ => codes::CAPABILITY_MISMATCH,
    }
}

enum ReadFault {
    Idle,
    Closed(String),
    /// Refused before execution: the registry code and the text.
    Refused(u16, String),
}

fn send(stream: &mut Stream, frame: &Frame) -> Result<(), String> {
    stream
        .write_all(&frame.encode())
        .map_err(|e| format!("send: {e}"))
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

    fn grant(&mut self, frames: u32, bytes: u64) {
        self.frames = self.frames.saturating_add(frames);
        self.bytes = self.bytes.saturating_add(bytes);
    }
}

/// Flush everything credit now allows; the queue keeps the rest.
fn flush(stream: &mut Stream, outbox: &mut Outbox) -> Result<(), String> {
    while let Some(frame) = outbox.pop_ready() {
        send(stream, &frame)?;
    }
    Ok(())
}

/// One session's watch queue (§12.21): the listener's own holding area,
/// filled by the kernel thread, bounded by the subscriber's credit.
struct WatchQueue {
    events: VecDeque<(u64, WatchEvent)>,
    /// Events still held for this subscriber before it has fallen behind.
    room: usize,
    fallen_behind: bool,
}

impl WatchQueue {
    fn new(room: usize) -> Self {
        Self {
            events: VecDeque::new(),
            room,
            fallen_behind: false,
        }
    }

    /// Hold one event; `false` = no room, the subscriber fell behind.
    fn push(&mut self, watch_id: u64, event: WatchEvent) -> bool {
        if self.room == 0 {
            self.fallen_behind = true;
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

fn serve_connection(
    mut stream: Stream,
    listener: &'static str,
    source: String,
    shared: Arc<Shared>,
) -> Result<(), String> {
    let max_frame = shared.max_frame_bytes;
    // The handshake gets the keepalive budget: interval × misses.
    let handshake_timeout = Duration::from_millis(
        shared
            .keepalive_interval_ms
            .max(1)
            .saturating_mul(u64::from(shared.keepalive_misses.max(1))),
    );
    stream
        .set_read_timeout(Some(handshake_timeout))
        .map_err(|e| e.to_string())?;
    // -- HELLO: the version gate, the capabilities, the database.
    let hello = match read_frame(&mut stream, max_frame) {
        Ok(f) => f,
        Err(ReadFault::Idle) => return Err("no HELLO in time".into()),
        Err(ReadFault::Closed(r)) => return Err(r),
        Err(ReadFault::Refused(code, text)) => {
            let _ = send(
                &mut stream,
                &Frame::new(FrameType::Error, error_payload(0, code, &text, "")),
            );
            return Err(text);
        }
    };
    if hello.frame_type != FrameType::Hello {
        let _ = send(
            &mut stream,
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
                &mut stream,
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
    if database != shared.database {
        let _ = send(
            &mut stream,
            &Frame::new(
                FrameType::Error,
                error_payload(request_id, codes::NOT_FOUND, "unknown database", &database),
            ),
        );
        return Err("unknown database".into());
    }
    // The host advertises what it carries: pipelining and watches (resume
    // across connections waits for SQ-64; Arrow for T-406).
    let server_caps = Capabilities(Capabilities::PIPELINE | Capabilities::WATCH);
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
                &mut stream,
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
    send(&mut stream, &Frame::new(FrameType::Params, params.encode()))?;

    // -- AUTH, the session, READY.
    let (subject, request_id) = authenticate(&mut stream, &shared, listener, &source)?;
    let queue = Arc::new(Mutex::new(WatchQueue::new(
        shared.credit_frames.max(1) as usize
    )));
    let (tx, rx) = sync_channel(1);
    shared
        .requests
        .send(Request::Open {
            subject,
            queue: Arc::clone(&queue),
            reply: tx,
        })
        .map_err(|_| "the kernel thread is gone")?;
    // The kernel thread numbers the session it admits: a refused one takes
    // no id.
    let session = match rx.recv() {
        Ok(Ok(session)) => session,
        Ok(Err(payload)) => {
            let _ = send(&mut stream, &Frame::new(FrameType::Error, payload));
            return Err("session refused".into());
        }
        Err(_) => return Err("no reply to the session open".into()),
    };
    let outcome = session_loop(&mut stream, &shared, session, &queue, max_frame, request_id);
    // Whatever ended the loop, the kernel thread hears of it.
    let _ = shared.requests.send(Request::Drop { session });
    outcome
}

fn session_loop(
    stream: &mut Stream,
    shared: &Arc<Shared>,
    session: u64,
    queue: &Arc<Mutex<WatchQueue>>,
    max_frame: u64,
    request_id: u64,
) -> Result<(), String> {
    let secret = (shared.secret_fn)()?;
    let mut ready = TlvMap::new();
    ready.put_u64(REQUEST_ID, request_id);
    ready.put_u64(SESSION_ID, session);
    ready.put(SESSION_SECRET, secret.to_vec());
    ready.put(CREDIT, shared.credit_frames.to_le_bytes().to_vec());
    ready.put_u64(CREDIT_BYTES, shared.credit_bytes);
    send(stream, &Frame::new(FrameType::Ready, ready.encode()))?;
    let mut outbox = Outbox::new(shared.credit_frames, shared.credit_bytes);
    let mut misses = 0u32;
    let interval = Duration::from_millis(shared.keepalive_interval_ms.max(1));
    stream
        .set_read_timeout(Some(interval))
        .map_err(|e| e.to_string())?;
    loop {
        let frame = match read_frame(stream, max_frame) {
            Ok(f) => f,
            Err(ReadFault::Idle) => {
                if shared.stopping.load(Ordering::SeqCst) {
                    return Err("the listener is stopping".into());
                }
                misses += 1;
                if misses >= shared.keepalive_misses.max(1) {
                    return Err("keepalive misses exceeded".into());
                }
                // PING is a TLV frame too (§12.19): a nonce the PONG echoes.
                let mut ping = TlvMap::new();
                ping.put_u64(REQUEST_ID, 0);
                ping.put_u64(NONCE, (shared.clock)());
                if let Some(f) = outbox.push(Frame::new(FrameType::Ping, ping.encode())) {
                    send(stream, &f)?;
                }
                drain_events(stream, shared, session, queue, &mut outbox)?;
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
        let reply = match frame.frame_type {
            FrameType::WindowUpdate => {
                let frames = tlv.as_ref().and_then(|t| le_u32(t, CREDIT)).unwrap_or(0);
                let bytes = tlv
                    .as_ref()
                    .and_then(|t| t.get_u64(CREDIT_BYTES))
                    .unwrap_or(0);
                outbox.grant(frames, bytes);
                if frames > 0 {
                    // Blocking: a renewal the kernel thread never heard of
                    // would read as "fell behind" on its side.
                    let _ = shared.requests.send(Request::Renew { session, frames });
                }
                flush(stream, &mut outbox)?;
                continue;
            }
            FrameType::Ping => {
                let nonce = tlv.as_ref().and_then(|t| t.get_u64(NONCE)).unwrap_or(0);
                let mut r = TlvMap::new();
                r.put_u64(REQUEST_ID, request_id);
                r.put_u64(NONCE, nonce);
                Frame::new(FrameType::Pong, r.encode())
            }
            FrameType::Bye => return Ok(()),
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
                        session,
                        "CANCEL with another session's secret ignored"
                    );
                    continue;
                }
                // Nothing of this session is in flight beyond the frame
                // being answered: the CANCEL is accepted.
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
                    "resume across connections is not carried by this host",
                ),
            ),
            FrameType::TxnBegin | FrameType::TxnCommit | FrameType::TxnRollback => {
                let begin = match frame.frame_type {
                    FrameType::TxnBegin => Some(true),
                    FrameType::TxnCommit => Some(false),
                    _ => None,
                };
                match kernel_txn(shared, session, begin) {
                    Ok(t) => Frame::new(FrameType::Ack, t.encode()),
                    Err(e) => Frame::new(FrameType::Error, error_from(request_id, &e)),
                }
            }
            FrameType::WatchSub => {
                let kinds = tlv.as_ref().and_then(|t| t.get_u64(KINDS)).unwrap_or(0);
                let min_epoch = tlv
                    .as_ref()
                    .and_then(|t| t.get_u64(EPOCH))
                    .filter(|e| *e > 0);
                let subtree = tlv.as_ref().and_then(|t| le_u32(t, SUBTREE));
                match kernel_watch(shared, session, kinds, min_epoch, subtree.map(NodeId)) {
                    Ok(t) => Frame::new(FrameType::Ack, t.encode()),
                    Err(e) => Frame::new(FrameType::Error, error_from(request_id, &e)),
                }
            }
            FrameType::WatchUnsub => {
                let id = tlv.as_ref().and_then(|t| t.get_u64(WATCH_ID)).unwrap_or(0);
                let _ = shared.requests.send(Request::Unwatch {
                    session,
                    watch_id: id,
                });
                let mut r = TlvMap::new();
                r.put_u64(REQUEST_ID, request_id);
                Frame::new(FrameType::Ack, r.encode())
            }
            ft if is_write(ft) => {
                let (tx, rx) = sync_channel(1);
                shared
                    .requests
                    .send(Request::Write {
                        session,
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
            FrameType::Snapshot
            | FrameType::NodeRead
            | FrameType::CursorOpen
            | FrameType::CursorFetch
            | FrameType::CursorClose
            | FrameType::Blockers
            | FrameType::History
            | FrameType::SchemaPlan
            | FrameType::SchemaTxn => Frame::new(
                FrameType::Error,
                error_payload(
                    request_id,
                    codes::CAPABILITY_MISMATCH,
                    "reads over the wire",
                    "Arrow payloads arrive with T-406; until then reads are library-mode only",
                ),
            ),
            FrameType::RowAppend | FrameType::CellsAppend => Frame::new(
                FrameType::Error,
                error_payload(
                    request_id,
                    codes::CAPABILITY_MISMATCH,
                    "ROW_APPEND and CELLS_APPEND",
                    "the column value codec over the wire waits for ED-18's decision",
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
        drain_events(stream, shared, session, queue, &mut outbox)?;
        flush(stream, &mut outbox)?;
    }
}

fn is_write(ft: FrameType) -> bool {
    matches!(
        ft,
        FrameType::CreateNode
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
/// subscriber that fell behind its credit is told (`RESUME_EXPIRED`) and
/// loses its watches — never a silent gap (§12.21).
fn drain_events(
    stream: &mut Stream,
    shared: &Arc<Shared>,
    session: u64,
    queue: &Arc<Mutex<WatchQueue>>,
    outbox: &mut Outbox,
) -> Result<(), String> {
    let (fallen, events) = {
        let mut q = locked(queue);
        let held = std::mem::take(&mut q.events);
        if q.fallen_behind {
            q.fallen_behind = false;
            (true, held)
        } else {
            (false, held)
        }
    };
    if fallen {
        let _ = shared.requests.send(Request::UnwatchAll { session });
        let frame = Frame::new(
            FrameType::Error,
            error_payload(
                0,
                codes::RESUME_EXPIRED,
                "WATCH",
                "the subscriber fell behind its credit; resubscribe from a retained epoch",
            ),
        );
        if let Some(f) = outbox.push(frame) {
            send(stream, &f)?;
        }
        return Ok(());
    }
    for (watch_id, ev) in events {
        let mut r = TlvMap::new();
        r.put_u64(REQUEST_ID, 0);
        r.put_u64(WATCH_ID, watch_id);
        r.put_u64(EPOCH, ev.lsn);
        r.put(KINDS, vec![ev.event.kind as u8]);
        r.put(NODE, ev.event.node.0.to_le_bytes().to_vec());
        if let Some(t) = &ev.event.transition {
            r.put_str(TRANSITION, t.as_str());
        }
        if let Some(e) = ev.event.enabled {
            r.put(ENABLED, vec![u8::from(e)]);
        }
        if let Some(f) = outbox.push(Frame::new(FrameType::Event, r.encode())) {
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
/// client-first; the connection's own TLS state is part of the match, so a
/// rule requiring TLS admits no plaintext TCP connection (TLS itself is
/// T-402: every connection here is `TlsState::None`). `uds_peer` maps the
/// kernel's credentials through the host map; `scram_sha_256` is the
/// two-step exchange, the server-first and the server-final sent as AUTH
/// frames; `trust` is library mode only. A failure is the generic
/// `AUTH_FAILED` — never a user-existence oracle — and counts toward the
/// source's cooldown. Returns the session's subject and the READY's
/// request_id.
fn authenticate(
    stream: &mut Stream,
    shared: &Arc<Shared>,
    listener: &str,
    source: &str,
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
    let frame = match read_frame(stream, shared.max_frame_bytes) {
        Ok(f) => f,
        Err(ReadFault::Idle) => return Err("no AUTH in time".into()),
        Err(ReadFault::Closed(r)) => return Err(r),
        Err(ReadFault::Refused(code, text)) => {
            let _ = send(
                stream,
                &Frame::new(FrameType::Error, error_payload(0, code, &text, "")),
            );
            return Err(text);
        }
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
            "scram_sha_256" if step == 1 => {
                let (server_first, server) = engine
                    .authenticate_scram(listener, &database, source, TlsState::None, &data, None)
                    .map_err(|_| refused(stream, auth_id, ""))?;
                // The engine is released while the client computes: a
                // sibling connection authenticates meanwhile.
                drop(engine);
                let mut r = TlvMap::new();
                r.put_u64(REQUEST_ID, auth_id);
                r.put_str(AUTH_METHOD, "scram_sha_256");
                r.put(AUTH_STEP, vec![2]);
                r.put_str(AUTH_DATA, &server_first);
                send(stream, &Frame::new(FrameType::Auth, r.encode()))?;
                let second = match read_frame(stream, shared.max_frame_bytes) {
                    Ok(f) => f,
                    Err(ReadFault::Idle) => return Err("no AUTH step 2 in time".into()),
                    Err(ReadFault::Closed(r)) => return Err(r),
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
                    .complete_scram(
                        listener,
                        &database,
                        source,
                        TlsState::None,
                        &server,
                        &client_final,
                    )
                    .map_err(|_| refused(stream, auth_id, ""))?;
                Ok((decision, Some(server_final)))
            }
            // `trust` is library mode only (SPEC-02 §4); the TLS-bound
            // methods arrive with T-402.
            other => Err(lattice_wire::auth::AuthError::UnsupportedMethod {
                method: other.to_string(),
            }),
        }
    }
    .map_err(|_| refused(stream, auth_id, ""))?;
    // The connection's own TLS state gates the session.
    let subject = {
        let engine = locked(&shared.auth);
        engine
            .policy
            .resolve_scopes(
                listener,
                &database,
                &decision.subject,
                source,
                TlsState::None,
            )
            .map(|(_, ceiling)| Subject::scoped(decision.subject.clone(), ceiling_of(&ceiling)))
    };
    let Some(subject) = subject else {
        return Err(refused(stream, auth_id, ""));
    };
    if let Some(server_final) = server_final {
        // The server-final lets the client verify the server (RFC 5802):
        // an AUTH frame, step 3.
        let mut r = TlvMap::new();
        r.put_u64(REQUEST_ID, auth_id);
        r.put_str(AUTH_METHOD, "scram_sha_256");
        r.put(AUTH_STEP, vec![3]);
        r.put_str(AUTH_DATA, &server_final);
        send(stream, &Frame::new(FrameType::Auth, r.encode()))?;
    }
    Ok((subject, auth_id))
}

/// TXN_BEGIN / COMMIT / ROLLBACK through the queue; the kernel thread owns
/// the explicit txn (SPEC-02 §5, §12.10).
fn kernel_txn(
    shared: &Arc<Shared>,
    session: u64,
    begin: Option<bool>,
) -> Result<TlvMap, KernelError> {
    let (tx, rx) = sync_channel(1);
    shared
        .requests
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
    shared: &Arc<Shared>,
    session: u64,
    kinds: u64,
    min_epoch: Option<u64>,
    subtree: Option<NodeId>,
) -> Result<TlvMap, KernelError> {
    let (tx, rx) = sync_channel(1);
    shared
        .requests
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

// -- the kernel thread -----------------------------------------------------------

struct Watch {
    /// Bit per `EventKind`; 0 = every kind.
    kinds: u64,
    /// The last LSN served; the next event is strictly after it.
    cursor: u64,
    /// Only events of nodes under this root.
    subtree: Option<NodeId>,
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
    watches: BTreeMap<u64, Watch>,
    next_watch: u64,
    queue: Arc<Mutex<WatchQueue>>,
}

/// The kernel thread: the only owner of the database while the listener
/// runs. It ends on `Shutdown` — never on a dropped sender, which the
/// connection threads keep alive — rolling back every open txn first.
fn kernel_thread(
    mut kernel: Kernel,
    requests: Receiver<Request>,
    back: SyncSender<Kernel>,
    shared: Arc<Shared>,
) {
    let mut sessions: BTreeMap<u64, SessionState> = BTreeMap::new();
    while let Ok(req) = requests.recv() {
        match req {
            Request::Shutdown => break,
            Request::Open {
                subject,
                queue,
                reply,
            } => {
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
                            watches: BTreeMap::new(),
                            next_watch: 1,
                            queue,
                        },
                    );
                    Ok(session)
                };
                let _ = reply.send(answer);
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
                let result = decode_command(frame_type, &payload)
                    .and_then(|cmd| kernel.execute(session, &subject, &cmd));
                let committed = result.is_ok() && !kernel.in_txn(session);
                let answer = result
                    .map(|r| ack_payload(request_id, &r))
                    .map_err(|e| error_from(request_id, &e));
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
                let outcome = match begin {
                    Some(true) => kernel.begin_txn(session).map(|()| TlvMap::new()),
                    Some(false) => kernel.commit_txn(session).map(|lsns| {
                        let mut t = TlvMap::new();
                        t.put_u64(FIRST_LSN, lsns.first);
                        t.put_u64(LAST_LSN, lsns.last);
                        t
                    }),
                    None => kernel.rollback_txn(session).map(|()| TlvMap::new()),
                };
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
                let horizon = kernel.watch_events_since(0, 1).first().map_or(0, |e| e.lsn);
                let answer = 'admit: {
                    let Some(state) = sessions.get_mut(&session) else {
                        break 'admit Err(error_payload(0, codes::AUTH_FAILED, "no session", ""));
                    };
                    match min_epoch {
                        // §12.21: the kernel's buffer is the resume cache —
                        // an epoch it no longer holds is refused, never skipped.
                        Some(e) if e + 1 < horizon => Err(error_payload(
                            0,
                            codes::RESUME_EXPIRED,
                            "WATCH_SUB",
                            &format!(
                                "the retained events begin at {horizon}; `{e}` is no longer held"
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
                                    cursor: from.unwrap_or(current),
                                    subtree,
                                },
                            );
                            let mut t = TlvMap::new();
                            t.put_u64(WATCH_ID, watch_id);
                            t.put_u64(EPOCH, current);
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
            Request::UnwatchAll { session } => {
                if let Some(state) = sessions.get_mut(&session) {
                    state.watches.clear();
                }
            }
            Request::Renew { session, frames } => {
                if let Some(state) = sessions.get(&session) {
                    locked(&state.queue).renew(frames);
                }
            }
            Request::Drop { session } => {
                if let Some(state) = sessions.remove(&session) {
                    if kernel.in_txn(session) {
                        let _ = kernel.rollback_txn(session);
                    }
                    let mut counts = locked(&shared.sessions_per_subject);
                    if let Some(c) = counts.get_mut(&state.subject.id) {
                        *c = c.saturating_sub(1);
                    }
                }
            }
        }
    }
    // Shutdown: nothing unvalidated survives the listener.
    for session in sessions.keys().copied().collect::<Vec<_>>() {
        if kernel.in_txn(session) {
            let _ = kernel.rollback_txn(session);
        }
    }
    let _ = back.send(kernel);
}

/// After a committed unit: every watch of every session gets the unit's
/// events it admits, into that session's own queue (§12.21).
fn fan_out(kernel: &Kernel, sessions: &mut BTreeMap<u64, SessionState>) {
    for state in sessions.values_mut() {
        if state.watches.is_empty() {
            continue;
        }
        let mut queue = locked(&state.queue);
        let ids: Vec<u64> = state.watches.keys().copied().collect();
        for id in ids {
            let Some(watch) = state.watches.get(&id) else {
                continue;
            };
            let mut cursor = watch.cursor;
            while !queue.fallen_behind {
                let page = kernel.watch_events_since_as(cursor, EVENT_PAGE, &state.subject);
                if page.is_empty() {
                    break;
                }
                let more = page.len() == EVENT_PAGE;
                for ev in &page {
                    cursor = ev.lsn;
                    if watch.matches(kernel, ev) && !queue.push(id, ev.clone()) {
                        break;
                    }
                }
                if !more {
                    break;
                }
            }
            if let Some(watch) = state.watches.get_mut(&id) {
                watch.cursor = cursor;
            }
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
        Reply::Attr { node } | Reply::Rows { node, .. } => {
            t.put(NODE, node.0.to_le_bytes().to_vec());
        }
        Reply::Action { node, to, .. } => {
            t.put(NODE, node.0.to_le_bytes().to_vec());
            t.put_str(TRANSITION, to.as_str());
        }
        Reply::Advanced { to_us, fired } => {
            t.put_u64(EPOCH, *to_us);
            t.put_u64(LAST_LSN, fired.len() as u64);
        }
        _ => {}
    }
    t.encode()
}

/// A §7 write command from its TLV payload (tags per `commands::tags`; the
/// control tags above for the ids). The value codec is the provisional one
/// (ED-18): `[type][bytes]`, 1 bool, 2 i64, 3 f64, 5 string.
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
            // No `aux` tag = no params.
            let aux = match t.get_u64(wire::AUX) {
                None => 0,
                Some(v) => u32::try_from(v).map_err(|_| invalid("LINK", "aux is a u32"))?,
            };
            Command::Link {
                src: node(wire::SRC)?,
                dst: node(wire::DST)?,
                kind,
                aux,
                guard: None,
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
        FrameType::Grant | FrameType::Revoke => {
            let subject = text(GRANT_SUBJECT);
            if subject.is_empty() {
                return Err(invalid("GRANT", "a subject"));
            }
            let target = match text(GRANT_TARGET).split_once(':') {
                Some(("graph", k)) => {
                    GrantTarget::Graph(Key::parse(k).map_err(|e| invalid("GRANT", &e.to_string()))?)
                }
                Some(("node", n)) => GrantTarget::Node(
                    n.parse::<u32>()
                        .map(NodeId)
                        .map_err(|e| invalid("GRANT", &e.to_string()))?,
                ),
                Some(("database", "")) | None if text(GRANT_TARGET) == "database" => {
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
                        role: key(ROLE)?,
                        subject,
                        target,
                    },
                }
            } else {
                Command::Revoke {
                    role: key(ROLE)?,
                    subject,
                    target,
                }
            }
        }
        _ => {
            return Err(KernelError::new(codes::INTERNAL, "not a write command", ""));
        }
    };
    Ok(command)
}

/// `INITIAL_ATTRS`: repeated `[u32 name_len][name][u32 value_len][value]`
/// with the provisional inline value codec (ED-18).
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

fn decode_inline_value(bytes: &[u8]) -> Result<Value, KernelError> {
    let bad = |detail: &str| KernelError::new(codes::INVALID_KEY, "value", detail);
    let Some((&ty, body)) = bytes.split_first() else {
        return Err(bad("empty: a type byte, then the bytes"));
    };
    match ty {
        1 => body
            .first()
            .map(|b| Value::Bool(*b != 0))
            .ok_or_else(|| bad("bool: one byte")),
        2 => <[u8; 8]>::try_from(body)
            .map(|b| Value::I64(i64::from_le_bytes(b)))
            .map_err(|_| bad("i64: eight bytes")),
        3 => <[u8; 8]>::try_from(body)
            .map(|b| Value::F64(f64::from_le_bytes(b)))
            .map_err(|_| bad("f64: eight bytes")),
        5 => std::str::from_utf8(body)
            .map_err(|_| bad("string: utf8"))
            .and_then(|s| Value::str(s).map_err(|e| bad(&e.to_string()))),
        _ => Err(bad("type byte: 1 bool, 2 i64, 3 f64, 5 string")),
    }
}
