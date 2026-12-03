//! One client connection, start to end (SPEC-02 §12.28, §12.38 — DEC-28,
//! DEC-38).
//!
//! The pooler binds each client to one upstream connection and forwards
//! every frame verbatim, with four edits the contract asks of a proxy that
//! terminates TLS:
//!
//! - PARAMS, upstream → client: the `STARTTLS` capability is dropped — the
//!   pooler's TLS listener is the TLS path; a STARTTLS to the pooler cannot
//!   be forwarded.
//! - AUTH, client → upstream: `scram_sha_256` crosses; `uds_peer` (the peer
//!   would be the pooler), `client_cert` and `scram_sha_256_plus` (both bind
//!   to the pooler's TLS, not the server's), `pooler_token` and `trust` are
//!   refused by name.
//! - READY, upstream → client: the pooler's resumption credential is kept,
//!   never forwarded; the token and the secret are remembered.
//! - RESUME and CANCEL, client → upstream: after the pooler has replaced a
//!   lost upstream connection, the upstream holds a newer token and secret
//!   than the client does; both frames are rewritten to the upstream's.
//!
//! One thread runs a connection and polls both sockets. An upstream
//! connection lost after READY is replaced at once — HELLO, RESUME by the
//! upstream's token, AUTH by the credential — and the client never learns.
//! A client that stopped answering the server's keepalives is not resumed:
//! the server closed the upstream because of it, and the client's connection
//! ends. A resume the server refuses, or an upstream that stays unreachable,
//! ends the client's connection too: it reconnects and resumes, or starts
//! fresh, by its own AUTH.

use std::collections::HashMap;
use std::io::Write;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lattice_wire::commands::codes;
use lattice_wire::control::tags::{
    AUTH_DATA, AUTH_METHOD, AUTH_STEP, CAPABILITIES, ERROR_CODE, ERROR_DETAIL, ERROR_HINT,
    POOLER_TOKEN, REQUEST_ID, RESUME_TOKEN, RESUME_TTL, SESSION_ID, SESSION_SECRET,
};
use lattice_wire::frame::{Frame, FrameType};
use lattice_wire::handshake::Capabilities;
use lattice_wire::tls::TlsStream;
use lattice_wire::tlv::TlvMap;

use crate::config::Config;
use crate::link::{Link, Pulled, Reader};
use crate::{PoolerError, PoolerHandle};

/// A server keepalive the client left unanswered twice over is a client
/// that is gone: the server's own misses closed the upstream.
const SILENT_PINGS: u32 = 2;

/// What a client that went away may come back with: the token it holds, and
/// what the upstream holds for that session now.
#[derive(Clone)]
struct Mapped {
    upstream_token: Vec<u8>,
    upstream_secret: Vec<u8>,
    credential: Option<Vec<u8>>,
    expires: Instant,
}

/// What the threads share.
pub(crate) struct Inner {
    pub(crate) config: Config,
    pub(crate) upstream_tls: Arc<rustls::ClientConfig>,
    pub(crate) listen_tls: Option<Arc<rustls::ServerConfig>>,
    stopping: AtomicBool,
    clients: AtomicUsize,
    /// Upstream connections replaced since the pooler started.
    replacements: AtomicU64,
    /// The live connections' sockets, by connection: shut down from outside
    /// when the pooler stops — and by a test, to make the churn it measures.
    live: Mutex<HashMap<u64, (RawFd, RawFd)>>,
    /// Sessions a client left resumable, by the client's token.
    tokens: Mutex<HashMap<Vec<u8>, Mapped>>,
}

impl Inner {
    /// A token the client may offer again; `None` past its TTL.
    fn mapped(&self, token: &[u8]) -> Option<Mapped> {
        let mut tokens = self.tokens.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        tokens.retain(|_, mapped| mapped.expires > now);
        tokens.get(token).cloned()
    }

    fn remember(&self, token: Vec<u8>, mapped: Mapped) {
        let mut tokens = self.tokens.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        tokens.retain(|_, mapped| mapped.expires > now);
        tokens.insert(token, mapped);
    }

    fn forget(&self, token: &[u8]) {
        self.tokens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(token);
    }
}

/// Start the pooler: its listeners, and a thread per connection. The
/// handle stops it, and lets a test make the churn it measures.
pub fn start(config: Config) -> Result<PoolerHandle, PoolerError> {
    let listen_tls = match &config.listen_tls {
        None => None,
        Some(material) => Some(
            material
                .server_config(&[])
                .map_err(|e| PoolerError::Config(format!("listen.tls: {e}")))?,
        ),
    };
    let upstream_tls = config
        .upstream_tls
        .client_config()
        .map_err(|e| PoolerError::Config(format!("upstream: {e}")))?;
    let inner = Arc::new(Inner {
        config,
        upstream_tls,
        listen_tls,
        stopping: AtomicBool::new(false),
        clients: AtomicUsize::new(0),
        replacements: AtomicU64::new(0),
        live: Mutex::new(HashMap::new()),
        tokens: Mutex::new(HashMap::new()),
    });
    let mut threads = Vec::new();
    let mut uds_path = None;
    let mut tcp_address = None;
    if let Some(path) = &inner.config.listen_uds {
        // A socket file left by a pooler that died is replaced; a live one is
        // refused by the bind.
        if path.exists() {
            let stale = UnixListener::bind(path).is_err();
            if stale {
                std::fs::remove_file(path)
                    .map_err(|e| PoolerError::Io(format!("{}: {e}", path.display())))?;
            }
        }
        let listener = UnixListener::bind(path)
            .map_err(|e| PoolerError::Io(format!("{}: {e}", path.display())))?;
        tracing::info!(target: "latticedb::pooler", event = "pooler.listening", listener = "uds", path = %path.display());
        uds_path = Some(path.clone());
        let serving = Arc::clone(&inner);
        threads.push(
            spawn("lattice-pooler-accept", move || {
                accept_uds(listener, serving)
            })
            .map_err(|e| PoolerError::Io(format!("the pooler's accept thread: {e}")))?,
        );
    }
    if let Some(address) = inner.config.listen_tcp {
        let listener = std::net::TcpListener::bind(address)
            .map_err(|e| PoolerError::Io(format!("{address}: {e}")))?;
        let address = listener
            .local_addr()
            .map_err(|e| PoolerError::Io(format!("the TCP listener's address: {e}")))?;
        tracing::info!(target: "latticedb::pooler", event = "pooler.listening", listener = "tcp", %address, tls = inner.listen_tls.is_some());
        tcp_address = Some(address);
        let serving = Arc::clone(&inner);
        threads.push(
            spawn("lattice-pooler-accept", move || {
                accept_tcp(listener, serving)
            })
            .map_err(|e| PoolerError::Io(format!("the pooler's accept thread: {e}")))?,
        );
    }
    Ok(PoolerHandle {
        inner,
        threads: Mutex::new(threads),
        uds_path,
        tcp_address,
    })
}

fn spawn(name: &str, body: impl FnOnce() + Send + 'static) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name(name.into()).spawn(body)
}

/// The listener is non-blocking and polled with a timeout, so `stopping`
/// is seen without a connection arriving.
fn accepting(listener: &impl AsRawFd, inner: &Inner) -> bool {
    if inner.stopping.load(Ordering::SeqCst) {
        return false;
    }
    match wait_readable(listener.as_raw_fd(), Duration::from_millis(100)) {
        Ok(true) => !inner.stopping.load(Ordering::SeqCst),
        Ok(false) => true,
        Err(e) => {
            tracing::warn!(target: "latticedb::pooler", event = "pooler.accept_failed", reason = %e);
            false
        }
    }
}

fn accept_uds(listener: UnixListener, inner: Arc<Inner>) {
    if listener.set_nonblocking(true).is_err() {
        tracing::error!(target: "latticedb::pooler", event = "pooler.accept_failed", listener = "uds", reason = "the listener cannot be made non-blocking");
        return;
    }
    loop {
        if !accepting(&listener, &inner) {
            return;
        }
        match listener.accept() {
            Ok((stream, _)) => admit(&inner, Link::Uds(stream)),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => {
                tracing::warn!(target: "latticedb::pooler", event = "pooler.accept_failed", listener = "uds", reason = %e)
            }
        }
    }
}

fn accept_tcp(listener: std::net::TcpListener, inner: Arc<Inner>) {
    if listener.set_nonblocking(true).is_err() {
        tracing::error!(target: "latticedb::pooler", event = "pooler.accept_failed", listener = "tcp", reason = "the listener cannot be made non-blocking");
        return;
    }
    loop {
        if !accepting(&listener, &inner) {
            return;
        }
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => {
                tracing::warn!(target: "latticedb::pooler", event = "pooler.accept_failed", listener = "tcp", reason = %e);
                continue;
            }
        };
        let link = match &inner.listen_tls {
            None => Link::Tcp(stream),
            Some(config) => {
                match TlsStream::accept(stream, Arc::clone(config), inner.config.handshake_budget) {
                    Ok(tls) => Link::Tls(Box::new(tls)),
                    Err(e) => {
                        tracing::debug!(target: "latticedb::pooler", event = "pooler.tls_handshake_failed", reason = %e);
                        continue;
                    }
                }
            }
        };
        admit(&inner, link);
    }
}
/// Serve one client connection on its own thread, within the client cap.
fn admit(inner: &Arc<Inner>, mut client: Link) {
    if inner.clients.fetch_add(1, Ordering::SeqCst) >= inner.config.max_clients {
        inner.clients.fetch_sub(1, Ordering::SeqCst);
        tracing::warn!(target: "latticedb::pooler", event = "pooler.client_refused", reason = "the client cap is full");
        client.close();
        return;
    }
    let inner = Arc::clone(inner);
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let serving = Arc::clone(&inner);
    let started = spawn("lattice-pooler-conn", move || {
        // The upstream first: a client the pooler cannot serve is told at
        // once, before it says HELLO.
        let upstream = match connect_upstream(&serving, false) {
            Ok(upstream) => upstream,
            Err(why) => {
                tracing::warn!(target: "latticedb::pooler", event = "pooler.upstream_unreachable", connection = id, reason = %why);
                let _ = client.write_all(
                    &refusal(
                        codes::INTERNAL,
                        "POOLER",
                        "the upstream is unreachable; try again",
                    )
                    .encode(),
                );
                client.close();
                serving.clients.fetch_sub(1, Ordering::SeqCst);
                return;
            }
        };
        let mut connection = Connection::new(Arc::clone(&serving), id, client, upstream);
        connection.register();
        let outcome = connection.pump();
        connection.finish(&outcome);
        if let Err(e) = outcome {
            tracing::debug!(target: "latticedb::pooler", event = "pooler.connection_closed", connection = id, reason = %e);
        }
        serving.clients.fetch_sub(1, Ordering::SeqCst);
        serving
            .live
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&id);
    });
    if started.is_err() {
        inner.clients.fetch_sub(1, Ordering::SeqCst);
        tracing::error!(target: "latticedb::pooler", event = "pooler.connection_spawn_failed");
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

enum Phase {
    /// Until the upstream's READY.
    Handshake,
    /// After it.
    Stream,
}

struct Session {
    phase: Phase,
    /// The client's HELLO as it sent it, to say again on a fresh upstream.
    hello: Vec<u8>,
    resume_ttl: Duration,
    /// What the client holds — its READY, and a READY it got since.
    client_token: Vec<u8>,
    client_secret: Vec<u8>,
    /// What the upstream holds; the client's, until an upstream connection
    /// is replaced.
    upstream_token: Vec<u8>,
    upstream_secret: Vec<u8>,
    credential: Option<Vec<u8>>,
    /// The client offered a RESUME on this connection, by a mapped token.
    resuming: bool,
    /// Server keepalives forwarded since the client's last frame.
    unanswered_pings: u32,
    /// Upstream connections replaced for this session.
    resumes: u32,
}

/// How a connection ended.
enum Close {
    /// The client's connection ended, without BYE.
    ClientGone,
    ClientFault(String),
    /// The client sent BYE.
    Bye,
    /// The pooler refused the client, and told it why.
    Refused,
    /// The upstream ended before READY, or was lost and could not be
    /// replaced: the client's connection ends, and it reconnects.
    Upstream(String),
}

impl std::fmt::Display for Close {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Close::ClientGone => write!(f, "the client ended its connection"),
            Close::ClientFault(why) => write!(f, "the client's connection failed: {why}"),
            Close::Bye => write!(f, "the client said BYE"),
            Close::Refused => write!(f, "the pooler refused the client"),
            Close::Upstream(why) => write!(f, "the upstream was lost: {why}"),
        }
    }
}

struct Connection {
    inner: Arc<Inner>,
    id: u64,
    client: Link,
    upstream: Link,
    client_reader: Reader,
    upstream_reader: Reader,
    session: Session,
}

impl Connection {
    fn new(inner: Arc<Inner>, id: u64, client: Link, upstream: Link) -> Self {
        Self {
            inner,
            id,
            client,
            upstream,
            client_reader: Reader::new(),
            upstream_reader: Reader::new(),
            session: Session {
                phase: Phase::Handshake,
                hello: Vec::new(),
                resume_ttl: Duration::from_secs(300),
                client_token: Vec::new(),
                client_secret: Vec::new(),
                upstream_token: Vec::new(),
                upstream_secret: Vec::new(),
                credential: None,
                resuming: false,
                unanswered_pings: 0,
                resumes: 0,
            },
        }
    }

    /// Both sockets, polled — a turn each time one has bytes. A side that
    /// already holds bytes (a frame begun, plaintext a TLS record carried)
    /// is read without waiting; the other is touched only when `poll(2)`
    /// says it has bytes, for its read is a blocking one.
    fn pump(&mut self) -> Result<(), Close> {
        loop {
            let client_ready = self.client_reader.pending() || self.client.buffered();
            let upstream_ready = self.upstream_reader.pending() || self.upstream.buffered();
            let (client_up, upstream_up) = if client_ready || upstream_ready {
                (client_ready, upstream_ready)
            } else {
                match poll(
                    self.client.fd(),
                    self.upstream.fd(),
                    self.inner.stopping.load(Ordering::SeqCst),
                ) {
                    Ok(ready) => ready,
                    Err(e) => return Err(Close::ClientFault(format!("poll: {e}"))),
                }
            };
            if client_up {
                self.client_side()?;
            }
            if upstream_up {
                self.upstream_side()?;
            }
        }
    }

    fn client_side(&mut self) -> Result<(), Close> {
        // A frame already in hand goes first; the socket is read only for
        // what is not.
        if let Some(frame) = self.client_reader.take() {
            return self.client_frame(frame);
        }
        match self
            .client_reader
            .pull(&mut self.client, self.inner.config.max_frame_bytes)
        {
            Pulled::Frame(frame) => self.client_frame(frame),
            Pulled::Waiting => Ok(()),
            Pulled::Ended => Err(Close::ClientGone),
            Pulled::Fault(e) => Err(Close::ClientFault(e)),
        }
    }

    fn upstream_side(&mut self) -> Result<(), Close> {
        if let Some(frame) = self.upstream_reader.take() {
            return self.upstream_frame(frame);
        }
        match self
            .upstream_reader
            .pull(&mut self.upstream, self.inner.config.max_frame_bytes)
        {
            Pulled::Frame(frame) => self.upstream_frame(frame),
            Pulled::Waiting => Ok(()),
            // Lost: replaced, or the client's connection ends with it.
            Pulled::Ended | Pulled::Fault(_) => self.upstream_lost(),
        }
    }

    fn client_frame(&mut self, frame: Frame) -> Result<(), Close> {
        match self.session.phase {
            Phase::Handshake => match frame.frame_type {
                FrameType::Hello => {
                    self.session.hello = frame.encode();
                    self.send_upstream(&frame)
                }
                FrameType::StartTls => self.refuse(
                    codes::CAPABILITY_MISMATCH,
                    "STARTTLS",
                    "the pooler terminates TLS itself: no STARTTLS crosses it; connect to its TLS listener",
                ),
                FrameType::Resume => {
                    let token =
                        decode(&frame).ok().and_then(|t| t.get(RESUME_TOKEN).map(<[u8]>::to_vec));
                    if let Some(token) = token
                        && let Some(mapped) = self.inner.mapped(&token)
                    {
                        // The client offers what it holds; the upstream holds
                        // what the pooler's last resume left it. What it holds
                        // is remembered as its own, until the READY that
                        // makes the two one again.
                        self.session.client_token = token.clone();
                        self.session.upstream_token = mapped.upstream_token.clone();
                        self.session.upstream_secret = mapped.upstream_secret;
                        self.session.credential = mapped.credential;
                        self.session.resuming = true;
                        let rewritten = decode(&frame).map(|mut t| {
                            t.put(RESUME_TOKEN, self.session.upstream_token.clone());
                            Frame::new(FrameType::Resume, t.encode())
                        });
                        let rewritten = rewritten.map_err(Close::ClientFault)?;
                        return self.send_upstream(&rewritten);
                    }
                    self.send_upstream(&frame)
                }
                FrameType::Auth => {
                    let method = decode(&frame)
                        .ok()
                        .and_then(|t| t.get_str(AUTH_METHOD).map(str::to_string));
                    match method.as_deref() {
                        Some("scram_sha_256") => self.send_upstream(&frame),
                        Some(other) => {
                            let why = match other {
                                "uds_peer" => "the peer would be the pooler, not the client",
                                "client_cert" | "scram_sha_256_plus" => {
                                    "it binds to the pooler's certificate, not the server's: scram_sha_256 over the pooler's TLS"
                                }
                                "pooler_token" => "a pooler's credential is its own; one pooler does not chain another",
                                _ => "the method is not carried across a pooler",
                            };
                            self.refuse(codes::AUTH_FAILED, "AUTH", &format!("`{other}` cannot cross a pooler: {why}"))
                        }
                        None => self.refuse(codes::INVALID_KEY, "AUTH", "an AUTH frame names its method"),
                    }
                }
                _ => self.send_upstream(&frame),
            },
            Phase::Stream => {
                self.session.unanswered_pings = 0;
                if frame.frame_type == FrameType::Cancel
                    && self.session.upstream_secret != self.session.client_secret
                {
                    // The client proves with the secret it holds; the upstream
                    // expects the one it issued since.
                    let rewritten = decode(&frame)
                        .map(|mut t| {
                            t.put(SESSION_SECRET, self.session.upstream_secret.clone());
                            Frame::new(FrameType::Cancel, t.encode())
                        })
                        .map_err(Close::ClientFault)?;
                    return self.send_upstream(&rewritten);
                }
                if frame.frame_type == FrameType::Bye {
                    self.write_upstream(&frame).map_err(Close::Upstream)?;
                    return Err(Close::Bye);
                }
                self.send_upstream(&frame)
            }
        }
    }

    fn upstream_frame(&mut self, frame: Frame) -> Result<(), Close> {
        match frame.frame_type {
            FrameType::Params if matches!(self.session.phase, Phase::Handshake) => {
                // The upstream's PARAMS to the pooler, as to any client: the
                // STARTTLS it grants is taken here, not passed on.
                let params = decode(&frame).map_err(Close::Upstream)?;
                let caps = params.get_u64(CAPABILITIES).unwrap_or(0);
                if let Some(ttl) = params.get_u64(RESUME_TTL) {
                    self.session.resume_ttl = Duration::from_secs(ttl);
                }
                let mut forward = params.clone();
                forward.put_u64(CAPABILITIES, caps & !Capabilities::STARTTLS);
                self.write_client(&Frame::new(FrameType::Params, forward.encode()))?;
                self.upgrade_upstream(caps)
            }
            FrameType::Ready if matches!(self.session.phase, Phase::Handshake) => {
                let ready = decode(&frame).map_err(Close::Upstream)?;
                let token = ready.get(RESUME_TOKEN).unwrap_or(&[]).to_vec();
                let secret = ready.get(SESSION_SECRET).unwrap_or(&[]).to_vec();
                if let Some(credential) = ready.get(POOLER_TOKEN) {
                    self.session.credential = Some(credential.to_vec());
                }
                if self.session.resuming {
                    // The client resumed by what it held: from here it holds
                    // what the upstream does.
                    self.inner.forget(&self.session.client_token);
                }
                self.session.client_token = token.clone();
                self.session.client_secret = secret.clone();
                self.session.upstream_token = token;
                self.session.upstream_secret = secret;
                let session_id = ready.get_u64(SESSION_ID);
                let resumed = self.session.resuming;
                let forward = strip_credential(&ready).map_err(Close::Upstream)?;
                self.session.phase = Phase::Stream;
                tracing::info!(target: "latticedb::pooler", event = "pooler.session_ready", connection = self.id, session = session_id.unwrap_or(0), resumed, credential = self.session.credential.is_some());
                self.write_client(&forward)
            }
            FrameType::Ping if matches!(self.session.phase, Phase::Stream) => {
                self.session.unanswered_pings += 1;
                self.write_client(&frame)
            }
            _ => self.write_client(&frame),
        }
    }

    /// STARTTLS on the upstream, once its PARAMS said it grants it: the
    /// client's next frames — RESUME, AUTH — cross under the pooler's TLS.
    /// An upstream that grants none stays plaintext: nothing can be resumed
    /// on it, and a client is told so by its READY carrying no credential.
    fn upgrade_upstream(&mut self, caps: u64) -> Result<(), Close> {
        if caps & Capabilities::STARTTLS == 0 {
            tracing::info!(target: "latticedb::pooler", event = "pooler.upstream_plaintext", connection = self.id, reason = "the upstream grants no STARTTLS: no session on it can be resumed");
            return Ok(());
        }
        let link = std::mem::replace(&mut self.upstream, placeholder().map_err(Close::Upstream)?);
        match starttls(link, &self.inner, &self.inner.config.upstream_server_name) {
            Ok(tls) => {
                self.upstream = tls;
                self.register();
                Ok(())
            }
            Err(e) => Err(Close::Upstream(format!("STARTTLS: {e}"))),
        }
    }

    /// An upstream connection is gone. Before READY there is nothing to
    /// resume by; after it, a client that is still answering the server is
    /// served by a fresh connection — and one that stopped answering is the
    /// reason the server closed, so its connection ends here.
    fn upstream_lost(&mut self) -> Result<(), Close> {
        if !matches!(self.session.phase, Phase::Stream)
            || self.session.upstream_token.is_empty()
            || self.session.credential.is_none()
        {
            return Err(Close::Upstream(
                "the upstream ended before the session could be resumed".into(),
            ));
        }
        if self.session.unanswered_pings >= SILENT_PINGS {
            return Err(Close::Upstream(
                "the client stopped answering the server's keepalive: the server ended the session's connection".into(),
            ));
        }
        let why = match self.resume_upstream() {
            Ok(()) => {
                self.session.resumes += 1;
                self.inner.replacements.fetch_add(1, Ordering::SeqCst);
                tracing::info!(target: "latticedb::pooler", event = "pooler.upstream_resumed", connection = self.id, resumes = self.session.resumes);
                return Ok(());
            }
            Err(e) => e,
        };
        Err(Close::Upstream(why))
    }

    /// A fresh upstream connection, and the session back on it. An upstream
    /// that cannot be reached is retried until the session's own resume TTL
    /// is spent; an answer that refuses ends here.
    fn resume_upstream(&mut self) -> Result<(), String> {
        let credential = self.session.credential.clone().ok_or_else(|| {
            "the policy admits no pooler on the upstream: no credential was issued".to_string()
        })?;
        let deadline = Instant::now()
            + self
                .inner
                .config
                .resume_wait
                .unwrap_or(self.session.resume_ttl);
        let (link, ready) = loop {
            // From the pooler's own address: the Host's policy admits
            // `pooler_token` there, and the clients' method elsewhere.
            let link = match connect_upstream(&self.inner, true) {
                Ok(link) => link,
                Err(e) => {
                    if Instant::now() >= deadline {
                        return Err(format!("the upstream stayed unreachable: {e}"));
                    }
                    std::thread::sleep(self.inner.config.reconnect_interval);
                    continue;
                }
            };
            break self.resume_on(link, &credential)?;
        };
        let session_id = ready.get_u64(SESSION_ID).unwrap_or(0);
        self.session.upstream_token = ready.get(RESUME_TOKEN).unwrap_or(&[]).to_vec();
        self.session.upstream_secret = ready.get(SESSION_SECRET).unwrap_or(&[]).to_vec();
        if let Some(fresh) = ready.get(POOLER_TOKEN).filter(|c| !c.is_empty()) {
            self.session.credential = Some(fresh.to_vec());
        }
        self.upstream = link;
        self.upstream_reader = Reader::new();
        self.register();
        tracing::info!(target: "latticedb::pooler", event = "pooler.upstream_replaced", connection = self.id, session = session_id, token_moved = self.session.upstream_token != self.session.client_token);
        Ok(())
    }

    /// The resume on a fresh connection, as a client does it: the client's
    /// HELLO in plaintext; PARAMS; STARTTLS; then RESUME by the upstream's
    /// token and AUTH by the credential under the pooler's TLS.
    fn resume_on(&self, mut link: Link, credential: &[u8]) -> Result<(Link, TlvMap), String> {
        // A fresh upstream that answers wrong is closed, whoever asks next.
        match self.resume_dance(&mut link, credential) {
            Ok(ready) => Ok((link, ready)),
            Err(e) => {
                link.close();
                Err(e)
            }
        }
    }

    fn resume_dance(&self, link: &mut Link, credential: &[u8]) -> Result<TlvMap, String> {
        let budget = self.inner.config.handshake_budget;
        let max_frame = self.inner.config.max_frame_bytes;
        if self.session.hello.is_empty() {
            return Err("the client's HELLO was not seen".into());
        }
        link.write_all(&self.session.hello)
            .map_err(|e| format!("the fresh upstream: {e}"))?;
        let mut reader = Reader::new();
        let params = read_one(link, &mut reader, budget, max_frame)?;
        if params.frame_type != FrameType::Params {
            return Err(format!(
                "the upstream answered HELLO with {:?}",
                params.frame_type
            ));
        }
        let caps = decode(&params)?.get_u64(CAPABILITIES).unwrap_or(0);
        if caps & Capabilities::STARTTLS == 0 {
            return Err(
                "the upstream grants no STARTTLS: a credential cannot be presented on it".into(),
            );
        }
        let plain = std::mem::replace(link, placeholder()?);
        *link = starttls(plain, &self.inner, &self.inner.config.upstream_server_name)?;
        let mut reader = Reader::new();
        let mut resume = TlvMap::new();
        resume.put_u64(REQUEST_ID, 0);
        resume.put(RESUME_TOKEN, self.session.upstream_token.clone());
        link.write_all(&Frame::new(FrameType::Resume, resume.encode()).encode())
            .map_err(|e| format!("the fresh upstream: {e}"))?;
        let mut auth = TlvMap::new();
        auth.put_u64(REQUEST_ID, 0);
        auth.put_str(AUTH_METHOD, "pooler_token");
        auth.put(AUTH_STEP, vec![1]);
        auth.put_str(AUTH_DATA, &lattice_wire::crypto::base64_encode(credential));
        link.write_all(&Frame::new(FrameType::Auth, auth.encode()).encode())
            .map_err(|e| format!("the fresh upstream: {e}"))?;
        loop {
            // What the upstream answers ends the exchange; anything else (a
            // keepalive) is read past.
            let frame = read_one(link, &mut reader, budget, max_frame)?;
            break match frame.frame_type {
                FrameType::Ready => decode(&frame),
                FrameType::Error => {
                    let t = decode(&frame)?;
                    Err(format!(
                        "the upstream refused the resume: {}",
                        t.get_str(ERROR_HINT).unwrap_or("")
                    ))
                }
                _ => continue,
            };
        }
    }

    fn send_upstream(&mut self, frame: &Frame) -> Result<(), Close> {
        match self.write_upstream(frame) {
            Ok(()) => Ok(()),
            Err(why) => {
                // The frame never reached the upstream: after a replacement
                // it is sent again, whole.
                tracing::debug!(target: "latticedb::pooler", event = "pooler.upstream_write_failed", connection = self.id, reason = %why);
                self.upstream_lost()?;
                self.write_upstream(frame)
                    .map_err(|e| Close::Upstream(format!("the fresh upstream: {e}")))
            }
        }
    }

    fn write_upstream(&mut self, frame: &Frame) -> Result<(), String> {
        self.upstream
            .write_all(&frame.encode())
            .map_err(|e| e.to_string())
    }

    fn write_client(&mut self, frame: &Frame) -> Result<(), Close> {
        self.client
            .write_all(&frame.encode())
            .map_err(|e| Close::ClientFault(e.to_string()))
    }

    /// Tell the client why, and end its connection.
    fn refuse(&mut self, code: u16, hint: &str, detail: &str) -> Result<(), Close> {
        tracing::info!(target: "latticedb::pooler", event = "pooler.client_refused", connection = self.id, hint, reason = detail);
        let _ = self.client.write_all(&refusal(code, hint, detail).encode());
        Err(Close::Refused)
    }

    fn register(&mut self) {
        self.inner
            .live
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(self.id, (self.client.fd(), self.upstream.fd()));
    }

    /// What each ending leaves behind.
    fn finish(&self, outcome: &Result<(), Close>) {
        self.upstream.close();
        self.client.close();
        match outcome {
            Err(Close::ClientGone) | Err(Close::ClientFault(_)) => {
                // The client left its session resumable, and the upstream
                // holds a newer token and secret than it does: remember the
                // two, for the resume it may offer.
                if matches!(self.session.phase, Phase::Stream)
                    && !self.session.client_token.is_empty()
                    && self.session.upstream_token != self.session.client_token
                {
                    self.inner.remember(
                        self.session.client_token.clone(),
                        Mapped {
                            upstream_token: self.session.upstream_token.clone(),
                            upstream_secret: self.session.upstream_secret.clone(),
                            credential: self.session.credential.clone(),
                            expires: Instant::now() + self.session.resume_ttl,
                        },
                    );
                }
            }
            Err(Close::Upstream(why)) => {
                tracing::warn!(target: "latticedb::pooler", event = "pooler.upstream_lost", connection = self.id, reason = %why);
            }
            _ => {}
        }
    }
}

/// An ERROR frame to a client, in the wire's shape.
fn refusal(code: u16, hint: &str, detail: &str) -> Frame {
    let mut t = TlvMap::new();
    t.put_u64(REQUEST_ID, 0);
    t.put(ERROR_CODE, code.to_le_bytes().to_vec());
    t.put_str(ERROR_HINT, hint);
    t.put_str(ERROR_DETAIL, detail);
    Frame::new(FrameType::Error, t.encode())
}

/// A frame's TLV, or why it has none.
fn decode(frame: &Frame) -> Result<TlvMap, String> {
    TlvMap::decode(&frame.payload).map_err(|e| format!("{:?}: {e}", frame.frame_type))
}

/// READY without the pooler's credential: it is the pooler's, and a client
/// never sees it.
fn strip_credential(ready: &TlvMap) -> Result<Frame, String> {
    let mut clean = TlvMap::new();
    for tag in ready.keys() {
        if tag == POOLER_TOKEN {
            continue;
        }
        let value = ready
            .get(tag)
            .ok_or_else(|| format!("READY: tag {tag:#06x} vanished while reading"))?;
        clean.put(tag, value.to_vec());
    }
    Ok(Frame::new(FrameType::Ready, clean.encode()))
}

/// One frame, within `budget`: the socket is waited on only when the link
/// holds nothing — never a blocking read for bytes that may not come — and
/// read once it does.
fn read_one(
    link: &mut Link,
    reader: &mut Reader,
    budget: Duration,
    max_frame: u64,
) -> Result<Frame, String> {
    let deadline = Instant::now() + budget;
    // Whether the socket said it has bytes not yet taken.
    let mut readable = false;
    loop {
        if reader.pending() || link.buffered() || readable {
            readable = false;
            if let Some(frame) = reader.take() {
                return Ok(frame);
            }
            match reader.pull(link, max_frame) {
                Pulled::Frame(frame) => return Ok(frame),
                Pulled::Waiting => continue,
                Pulled::Ended => return Err("the upstream ended".into()),
                Pulled::Fault(e) => return Err(e),
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("no answer in the handshake budget".into());
        }
        readable = wait_readable(link.fd(), remaining).map_err(|e| format!("poll: {e}"))?;
        if !readable {
            return Err("no answer in the handshake budget".into());
        }
    }
}

/// Whether `fd` has bytes within `timeout`.
fn wait_readable(fd: RawFd, timeout: Duration) -> std::io::Result<bool> {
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
        // SAFETY: one initialized pollfd, and the count says so.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, millis(remaining)) };
        if ready < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if ready > 0 {
            return Ok(true);
        }
    }
}

/// A duration for `poll(2)`'s milliseconds, at its maximum beyond it.
fn millis(d: Duration) -> libc::c_int {
    i32::try_from(d.as_millis()).unwrap_or(i32::MAX)
}

/// Whether each of two sockets has bytes, waiting up to the caller's
/// patience; with `stopping` set, a short wait so the loop sees it.
fn poll(first: RawFd, second: RawFd, stopping: bool) -> std::io::Result<(bool, bool)> {
    let mut fds = [
        libc::pollfd {
            fd: first,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: second,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let timeout: libc::c_int = if stopping { 50 } else { -1 };
    // SAFETY: two initialized pollfd records, and the count says so.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
    if ready < 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::Interrupted {
            return Ok((false, false));
        }
        return Err(e);
    }
    Ok((
        fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0,
        fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0,
    ))
}

/// A connection to the upstream, in plaintext: the Host's listener speaks
/// the wire before it speaks TLS — STARTTLS comes after PARAMS (§3,
/// §12.31) — so the upgrade is [`Connection::upgrade_upstream`]'s, once the
/// upstream has said it grants it.
fn connect_upstream(inner: &Arc<Inner>, resume: bool) -> Result<Link, String> {
    let config = &inner.config;
    // Absent, the pooler's own connections come from where everyone's do.
    let from = if resume {
        config
            .upstream_resume_local_address
            .or(config.upstream_local_address)
    } else {
        config.upstream_local_address
    };
    let sock = match from {
        None => TcpStream::connect(config.upstream_address)
            .map_err(|e| format!("{}: {e}", config.upstream_address))?,
        Some(IpAddr::V4(local)) => connect_from(local, config.upstream_address)?,
        Some(IpAddr::V6(_)) => {
            return Err("an IPv6 `upstream.local_address` is not carried".into());
        }
    };
    // A reply and the frames behind it go out back to back (DEC-36).
    sock.set_nodelay(true)
        .map_err(|e| format!("TCP_NODELAY on the upstream: {e}"))?;
    Ok(Link::Tcp(sock))
}

/// STARTTLS on `link`, and the handshake, inside the budget: the frame goes
/// first and the server answers nothing (§12.31).
fn starttls(link: Link, inner: &Arc<Inner>, name: &str) -> Result<Link, String> {
    let Link::Tcp(mut sock) = link else {
        return Err(format!(
            "{name}: the upstream is not on TCP, so it cannot start TLS"
        ));
    };
    let mut wire = Vec::new();
    wire.push(FrameType::StartTls.byte());
    wire.extend_from_slice(&0u32.to_le_bytes());
    sock.write_all(&wire)
        .map_err(|e| format!("{name}: STARTTLS: {e}"))?;
    let tls = TlsStream::connect(
        sock,
        Arc::clone(&inner.upstream_tls),
        &inner.config.upstream_server_name,
        inner.config.handshake_budget,
    )
    .map_err(|e| format!("{name}: {e}"))?;
    Ok(Link::Tls(Box::new(tls)))
}

/// A TCP connection made from `local` (IPv4): std has no bind-then-connect.
/// A link to stand in while the real one is moved out: a socket pair no
/// one reads, replaced before anything touches it.
fn placeholder() -> Result<Link, String> {
    let (mine, theirs) = UnixStream::pair().map_err(|e| format!("a socket pair: {e}"))?;
    drop(theirs);
    Ok(Link::Uds(mine))
}

fn connect_from(local: std::net::Ipv4Addr, peer: SocketAddr) -> Result<TcpStream, String> {
    use std::os::unix::io::FromRawFd;
    // SAFETY: a fresh socket; on any failure below it is closed before the error returns.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(format!("a socket: {}", std::io::Error::last_os_error()));
    }
    let SocketAddr::V4(peer) = peer else {
        // SAFETY: `fd` is open and nothing else owns it.
        unsafe { libc::close(fd) };
        return Err("the upstream address is IPv6 and the local address IPv4".into());
    };
    let address = |ip: std::net::Ipv4Addr, port: u16| libc::sockaddr_in {
        sin_family: libc::AF_INET as u16,
        sin_port: port.to_be(),
        sin_addr: libc::in_addr {
            s_addr: u32::from(ip).to_be(),
        },
        sin_zero: [0; 8],
    };
    let mine = address(local, 0);
    let theirs = address(*peer.ip(), peer.port());
    // SAFETY: both are live `sockaddr_in`s of their own size.
    let bound = unsafe {
        libc::bind(
            fd,
            &mine as *const _ as *const libc::sockaddr,
            size_of::<libc::sockaddr_in>() as u32,
        )
    };
    let connected = if bound == 0 {
        // SAFETY: as above.
        unsafe {
            libc::connect(
                fd,
                &theirs as *const _ as *const libc::sockaddr,
                size_of::<libc::sockaddr_in>() as u32,
            )
        }
    } else {
        -1
    };
    if bound != 0 || connected != 0 {
        let e = std::io::Error::last_os_error();
        // SAFETY: `fd` is open and nothing else owns it.
        unsafe { libc::close(fd) };
        return Err(format!("from {local} to {peer}: {e}"));
    }
    // SAFETY: the descriptor is open and connected, and nothing else owns it;
    // the stream closes it when it drops.
    Ok(unsafe { TcpStream::from_raw_fd(fd) })
}

impl PoolerHandle {
    /// Where clients connect over UDS, when the pooler listens there.
    pub fn uds_path(&self) -> Option<&std::path::Path> {
        self.uds_path.as_deref()
    }

    /// Where clients connect over TCP, when the pooler listens there.
    pub fn tcp_address(&self) -> Option<SocketAddr> {
        self.tcp_address
    }

    /// Connections being served now.
    pub fn connections(&self) -> usize {
        self.inner.clients.load(Ordering::SeqCst)
    }

    /// Upstream connections replaced by a resume since the pooler started.
    pub fn upstream_replacements(&self) -> u64 {
        self.inner.replacements.load(Ordering::SeqCst)
    }

    /// Sessions a client left resumable and may come back for.
    pub fn remembered_sessions(&self) -> usize {
        self.inner
            .tokens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }

    /// Make the churn a test measures: every live connection's upstream
    /// socket is shut down at once, as a Host that restarts would. How many
    /// were, is the answer.
    pub fn drop_upstreams(&self) -> usize {
        let live = self.inner.live.lock().unwrap_or_else(|p| p.into_inner());
        for (_, upstream) in live.values() {
            // SAFETY: a descriptor the connection owns for as long as it is
            // live; `shutdown` only acts on the socket.
            unsafe { libc::shutdown(*upstream, libc::SHUT_RDWR) };
        }
        live.len()
    }

    /// Stop: no connection is accepted, every connection ends without a
    /// resume, and the socket file goes.
    pub fn shutdown(self) -> Result<(), PoolerError> {
        self.inner.stopping.store(true, Ordering::SeqCst);
        {
            let live = self.inner.live.lock().unwrap_or_else(|p| p.into_inner());
            for (client, upstream) in live.values() {
                // SAFETY: as above, for both of a connection's sockets.
                unsafe {
                    libc::shutdown(*client, libc::SHUT_RDWR);
                    libc::shutdown(*upstream, libc::SHUT_RDWR);
                }
            }
        }
        let threads = self.threads.into_inner().unwrap_or_else(|p| p.into_inner());
        for thread in threads {
            let _ = thread.join();
        }
        if let Some(path) = &self.uds_path {
            let _ = std::fs::remove_file(path);
        }
        Ok(())
    }
}
