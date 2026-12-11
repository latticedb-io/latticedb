use common::{key, options, subject, test_dir};

use lattice_core::ids::NodeId;

use lattice_core::value::Value;
use lattice_schema::entities::*;


use lattice_schema::txn::SchemaOp;


use lattice_tx::records::{Record, RecordData};
use lattice_tx::{Command, Kernel, codes};

use lattice_wire::auth::{AuthEngine, AuthMethod, PolicyRule, PolicyTable, TlsState};

use lattice_wire::commands::tags as w;

use lattice_wire::frame::{Frame, FrameType};

use lattice_wire::handshake::WIRE_PROTOCOL_VERSION;
use latticedb::tls::TlsMaterial;

use lattice_wire::tlv::TlvMap;

use latticedb::serve::{AdminListen, ServeHandle, ServeOptions, serve};

use std::collections::BTreeMap;

use std::io::{ErrorKind, Read, Write};

use std::net::{SocketAddr, TcpStream};

use std::os::unix::net::UnixStream;

use std::path::{Path, PathBuf};

use std::sync::Arc;

use arrow::array::AsArray;
use arrow::datatypes::DataType;
use arrow::record_batch::RecordBatch;
use std::time::Duration;

// -- the wire contract, as the specs number it ----------------------------------

const REQUEST_ID: u16 = c::REQUEST_ID;

const DATABASE: u16 = c::DATABASE;

const PROTOCOL_VERSION: u16 = c::PROTOCOL_VERSION;

const CAPABILITIES: u16 = c::CAPABILITIES;

const MAX_FRAME: u16 = c::MAX_FRAME;

const CREDIT: u16 = c::CREDIT;
const CREDIT_BYTES: u16 = c::CREDIT_BYTES;

const SESSION_SECRET: u16 = c::SESSION_SECRET;

const NONCE: u16 = c::NONCE;

const ERROR_CODE: u16 = c::ERROR_CODE;

const ERROR_HINT: u16 = c::ERROR_HINT;

const ERROR_DETAIL: u16 = c::ERROR_DETAIL;

const SESSION_ID: u16 = c::SESSION_ID;

const AUTH_METHOD: u16 = c::AUTH_METHOD;

const AUTH_STEP: u16 = c::AUTH_STEP;

const AUTH_DATA: u16 = c::AUTH_DATA;

const NODE: u16 = c::NODE;

const FIRST_LSN: u16 = c::FIRST_LSN;

const LAST_LSN: u16 = c::LAST_LSN;

const WATCH_ID: u16 = wt::WATCH_ID;

const CURRENT_EPOCH: u16 = wt::CURRENT_EPOCH;

/// The registries the tags below are named from (§12.22): a harness tag is
/// the wire crate's own number, never a copy of it.
use lattice_wire::control::tags as c;
use lattice_wire::reads::arrow_tags as at;
use lattice_wire::reads::cursor_tags as ct;
use lattice_wire::reads::node_tags as nt;
use lattice_wire::reads::read_tags as rt;
use lattice_wire::reads::result_tags as xt;
use lattice_wire::schema::schema_tags as st;
use lattice_wire::watches::watch_tags as wt;

/// WATCH_SUB: the epoch the client has seen.
const MIN_EPOCH: u16 = wt::MIN_EPOCH;

const EVENT_EPOCH: u16 = wt::EVENT_EPOCH;

const EVENT_KIND: u16 = wt::EVENT_KIND;

const EVENT_NODE: u16 = wt::EVENT_NODE;

const EVENT_TRANSITION: u16 = wt::EVENT_TRANSITION;

const KINDS: u16 = wt::KINDS;

const RESUME_TOKEN: u16 = c::RESUME_TOKEN;

const ROLE: u16 = w::GRANT_ROLE;

const GRANT_SUBJECT: u16 = w::GRANT_SUBJECT;

const GRANT_TARGET: u16 = w::GRANT_TARGET;

const PIPELINE: u64 = 1 << 6;

const WATCH: u64 = 1 << 3;

const KIND_STATE: u8 = 0;

const KIND_ATTR: u8 = 1;

const KIND_STRUCT: u8 = 2;

const KIND_ACTION: u8 = 3;

/// Every secret and token the test host issues is unique: a counter in the
/// first eight bytes, the marker elsewhere.
const SECRET_FILL: u8 = 0xA5;

static ENTROPY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn test_secret() -> Result<[u8; 32], String> {
    let n = ENTROPY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut bytes = [SECRET_FILL; 32];
    bytes[..8].copy_from_slice(&n.to_le_bytes());
    Ok(bytes)
}

fn is_ours(bytes: &[u8]) -> bool {
    bytes.len() == 32 && bytes[8..] == [SECRET_FILL; 24]
}

const RESUME_CAP: u64 = 1 << 2;
/// `Capabilities::STARTTLS` (§12.25).
const STARTTLS_CAP: u64 = 1 << 7;
/// `Capabilities::ARROW` (§3): the bulk reads' answers (§12.13).
const ARROW_CAP: u64 = 1 << 0;

const RESUME_TTL: u16 = c::RESUME_TTL;

/// The listener's parameters a test may tune; the rest are fixed here.
#[derive(Clone)]
struct Tune {
    session_cap: u32,
    credit_frames: u32,
    keepalive_ms: u64,
    keepalive_misses: u32,
    max_frame: u64,
    resume_ttl_s: u64,
    /// Requests waiting for one database's kernel thread.
    queue_bound: usize,
    /// The listener's microsecond clock — a test moves it by hand.
    clock: Arc<std::sync::atomic::AtomicU64>,
    /// The TCP listener's TLS (§12.25); `None` carries no certificate.
    tls: Option<Arc<rustls::ServerConfig>>,
    /// `network.proxy_protocol`: the TCP listener reads a PROXY v2 header first.
    proxy: bool,
    /// The largest page a cursor returns (SPEC-02 §12.13 b).
    cursor_window_rows: u32,
    cursor_window_bytes: u64,
    /// The admin plane's listener (SPEC-02 §11) and its mandatory-mTLS
    /// configuration; `None` = none.
    admin: Option<SocketAddr>,
    admin_tls: Option<Arc<rustls::ServerConfig>>,
    /// `auth.policy_table_path`: the file the admin plane's
    /// `ReloadPolicyTable` re-reads; `None` = nothing to re-read.
    policy_table: Option<PathBuf>,
}

impl Default for Tune {
    fn default() -> Self {
        Self {
            session_cap: 8,
            credit_frames: 64,
            keepalive_ms: 500,
            keepalive_misses: 3,
            max_frame: 64 * 1024,
            resume_ttl_s: 300,
            queue_bound: 64,
            clock: Arc::new(std::sync::atomic::AtomicU64::new(1_000)),
            tls: None,
            proxy: false,
            cursor_window_rows: 1024,
            cursor_window_bytes: 1 << 20,
            admin: None,
            admin_tls: None,
            policy_table: None,
        }
    }
}

#[derive(Clone)]
struct Fixture {
    /// The database's directory (TASKS.md T-525): never a name that exists,
    /// removed when the test that owns it passes and kept when it fails.
    dir: latticedb_tests::scratch::Scratch,
    /// The listener's socket — in a directory of its own, for the same reason.
    sock: PathBuf,
    sock_dir: latticedb_tests::scratch::Scratch,
    options: lattice_tx::KernelOptions,
}

/// A database with the fixture catalog, three roles and — for `alice`, the
/// subject the UDS map resolves to — every scope at the database.
fn database(name: &str) -> Fixture {
    database_with(name, options())
}

/// The same, over explicit kernel options.
fn database_with(name: &str, options: lattice_tx::KernelOptions) -> Fixture {
    let dir = test_dir(name);
    let sock_dir = test_dir(&format!("{name}-sock"));
    let mut kernel = Kernel::create(&dir, 1, options.clone()).expect("create database");
    install_fixture(&mut kernel);
    Fixture {
        dir,
        sock: sock_dir.join("host.sock"),
        sock_dir,
        options,
    }
}

fn grant(kernel: &mut Kernel, role: &str, who: &str) {
    kernel
        .execute(
            0,
            &subject(),
            &Command::Grant {
                grant: Grant {
                    role: key(role),
                    subject: who.into(),
                    target: GrantTarget::Database,
                },
            },
        )
        .expect("grant");
}

/// The fixture catalog, the three roles, and — for `alice`, the subject
/// the UDS map resolves to — every scope at the database.
fn install_fixture(kernel: &mut Kernel) {
    kernel
        .execute(
            0,
            &subject(),
            &Command::SchemaTxn {
                ops: common::schema_ops(),
            },
        )
        .expect("fixture catalog");
    let role = |k: &str, scopes: &[Scope]| {
        SchemaOp::CreateRole(Role {
            key: key(k),
            scopes: scopes.to_vec(),
        })
    };
    let ops = vec![
        role(
            "all_scopes",
            &[
                Scope::ReadSubtree,
                Scope::WriteStructure,
                Scope::WriteAttribute,
                Scope::InvokeAction,
                Scope::Administer,
            ],
        ),
        role(
            "writer",
            &[
                Scope::WriteStructure,
                Scope::WriteAttribute,
                Scope::ReadSubtree,
            ],
        ),
        role("reader", &[Scope::ReadSubtree]),
    ];
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops })
        .expect("roles");
    grant(kernel, "all_scopes", "alice");
}

fn rule(listener: &str, method: AuthMethod, tls: TlsState) -> PolicyRule {
    PolicyRule {
        listener: listener.into(),
        database: "db".into(),
        subject_pattern: "*".into(),
        source: "any".into(),
        tls_state: tls,
        methods: vec![method],
        scope_bound: vec!["all".into()],
    }
}

fn uds_peer_engine() -> AuthEngine {
    let mut engine = AuthEngine::new(PolicyTable {
        rules: vec![rule("uds", AuthMethod::UdsPeer, TlsState::Any)],
    });
    engine.uds_map.insert(
        format!("{}:{}", my_uid(), std::process::id()),
        "alice".into(),
    );
    engine
}

fn scram_engine(verifiers: &[(&str, &str)], tcp_tls: TlsState) -> AuthEngine {
    let mut engine = AuthEngine::new(PolicyTable {
        rules: vec![
            rule("uds", AuthMethod::ScramSha256, TlsState::Any),
            rule("tcp", AuthMethod::ScramSha256, tcp_tls),
        ],
    });
    for (user, password) in verifiers {
        engine.set_verifier(user, password);
    }
    engine.nonce_fn = test_nonce;
    engine
}

/// The test process's own uid: the owner of a file it just created.
fn my_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    let probe = test_dir("uid").with_extension("probe");
    std::fs::write(&probe, b"").expect("probe file");
    let uid = std::fs::metadata(&probe).expect("probe metadata").uid();
    let _ = std::fs::remove_file(&probe);
    uid
}

/// The listener over the fixture's database; the kernel comes back from
/// `ServeHandle::shutdown` and is what assertions run on.
fn start(fx: &Fixture, tune: Tune, auth: AuthEngine, tcp: bool) -> ServeHandle {
    try_start(fx, tune, auth, tcp).expect("listener")
}

/// The same, with the listener's own refusal as a value.
fn try_start(
    fx: &Fixture,
    tune: Tune,
    auth: AuthEngine,
    tcp: bool,
) -> Result<ServeHandle, latticedb::serve::ServeError> {
    let kernel = Kernel::open(&fx.dir, fx.options.clone())
        .expect("open the fixture database")
        .0;
    serve(
        kernel,
        auth,
        ServeOptions {
            uds_path: fx.sock.clone(),
            tcp: tcp.then(|| "127.0.0.1:0".parse().expect("loopback")),
            database: "db".into(),
            listen_backlog: 64,
            max_frame_bytes: tune.max_frame,
            credit_frames: tune.credit_frames,
            credit_bytes: 1 << 20,
            keepalive_interval_ms: tune.keepalive_ms,
            keepalive_misses: tune.keepalive_misses,
            resume_ttl_s: tune.resume_ttl_s,
            session_cap_per_subject: tune.session_cap,
            queue_bound: tune.queue_bound,
            clock: ({
                let clock = Arc::clone(&tune.clock);
                Arc::new(move || clock.load(std::sync::atomic::Ordering::Relaxed))
            }),
            secret_fn: test_secret,
            tls: tune.tls.clone(),
            proxy_protocol: tune.proxy,
            policy_table_path: tune.policy_table.clone(),
            admin: tune.admin.map(|address| AdminListen {
                address,
                threads: 1,
                tls: tune
                    .admin_tls
                    .clone()
                    .expect("Tune.admin_tls with Tune.admin"),
            }),
            cursor_window_rows: tune.cursor_window_rows,
            cursor_window_bytes: tune.cursor_window_bytes,
            lifecycle: None,
        },
    )
}

// -- a wire client ---------------------------------------------------------------
//
// The client half of the harness is the product's (`lattice-client`, T-514):
// the handshake, the exchanges, a session's requests, replies and credit run
// through the crate, on the harness's connection. What stays here is what a
// test needs beside a client: raw reads and writes to probe the host, and a
// record of what the crate read.

/// The name the test PKI's server certificate carries (§12.25).
const SERVER_NAME: &str = "localhost";

/// The budget of every call the client crate makes on a harness connection.
const BUDGET: Duration = Duration::from_secs(10);

/// A connection that said no HELLO negotiated no clamp.
const UNBOUNDED: u64 = u64::MAX;

/// What the socket is: a Unix socket, TCP, or TCP under TLS — the test
/// client's side (§12.25).
enum Wire {
    Uds(UnixStream),
    Tcp(TcpStream),
    Tls(Box<TlsClient>),
}

/// The client's TLS connection over a socket that remembers every byte it
/// wrote: what the wire carried, ciphertext and all.
struct TlsClient {
    stream: rustls::StreamOwned<rustls::ClientConnection, Tap>,
}

struct Tap {
    sock: TcpStream,
    written: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
}

impl TlsClient {
    /// Write a frame: what the connection encrypts is written out at once
    /// — and nothing more. (rustls's own blocking flush also waits for the
    /// server to speak; a test client must not.)
    fn write_frame(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.stream.conn.writer().write_all(bytes)?;
        while self.stream.conn.wants_write() {
            self.stream.conn.write_tls(&mut self.stream.sock)?;
        }
        self.stream.sock.flush()
    }
}

impl Read for Tap {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.sock.read(buf)
    }
}

impl Write for Tap {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.sock.write(buf)?;
        match self.written.lock() {
            Ok(mut out) => out.extend_from_slice(&buf[..n]),
            Err(_) => return Err(std::io::Error::other("the tap is poisoned")),
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.sock.flush()
    }
}

/// A connection: its socket, and what the client crate read through it.
/// The crate speaks on it — it is the crate's `Transport` — and a test
/// reads and writes raw on it. What a test reads raw is its own; what the
/// crate read is kept whole, for a test that inspects what the host sent
/// (the method an AUTH step names).
struct Conn {
    wire: Wire,
    /// What PARAMS said of the frame clamp: the crate refuses above it.
    max_frame: u64,
    /// What PARAMS said of the host — kept for the session the crate makes
    /// of this connection once READY came.
    params: Option<lattice_client::Params>,
    /// The frames the crate read, in order.
    read: Vec<Frame>,
    /// The bytes of a frame the crate began.
    begun: Vec<u8>,
}

enum ReadOutcome {
    Filled,
    Eof,
    Idle,
}

/// What the client crate needs for a TLS handshake: the test's
/// configuration, and the name the test PKI's certificate carries.
fn client_tls(config: Arc<rustls::ClientConfig>) -> lattice_client::transport::Tls {
    lattice_client::transport::Tls {
        config,
        server_name: SERVER_NAME.to_string(),
    }
}

impl Conn {
    fn plain(wire: Wire) -> Self {
        Self {
            wire,
            max_frame: UNBOUNDED,
            params: None,
            read: Vec::new(),
            begun: Vec::new(),
        }
    }

    fn uds(path: &Path) -> Self {
        Self::plain(Wire::Uds(
            UnixStream::connect(path).expect("connect uds"),
        ))
    }

    /// The same, from a given local address — a pooler's connection comes
    /// from the pooler's own (§12.38: its policy rule is keyed on source).
    fn tcp_from(local: Option<std::net::IpAddr>, addr: SocketAddr) -> Self {
        let stream = match local {
            None => TcpStream::connect(addr).expect("connect tcp"),
            // A client bound to a local address first: std has no bind-then-
            // connect, so the socket is made by hand (IPv4, as the tests use).
            Some(std::net::IpAddr::V4(local)) => {
                use std::os::unix::io::FromRawFd;
                // SAFETY: a fresh TCP socket; on any failure below it is
                // closed before the panic.
                let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
                assert!(fd >= 0, "a socket");
                let sa = |ip: std::net::Ipv4Addr, port: u16| libc::sockaddr_in {
                    sin_family: libc::AF_INET as u16,
                    sin_port: port.to_be(),
                    sin_addr: libc::in_addr { s_addr: u32::from(ip).to_be() },
                    sin_zero: [0; 8],
                };
                let mine = sa(local, 0);
                let theirs = match addr {
                    SocketAddr::V4(peer) => sa(*peer.ip(), peer.port()),
                    SocketAddr::V6(_) => unreachable!("the tests speak IPv4"),
                };
                // SAFETY: both addresses are live `sockaddr_in`s of their own size.
                let bound = unsafe {
                    libc::bind(fd, &mine as *const _ as *const libc::sockaddr, size_of::<libc::sockaddr_in>() as u32)
                };
                let connected = if bound == 0 {
                    // SAFETY: as above.
                    unsafe {
                        libc::connect(fd, &theirs as *const _ as *const libc::sockaddr, size_of::<libc::sockaddr_in>() as u32)
                    }
                } else {
                    -1
                };
                if bound != 0 || connected != 0 {
                    let e = std::io::Error::last_os_error();
                    // SAFETY: the descriptor is open and nothing else owns it.
                    unsafe { libc::close(fd) };
                    panic!("connect tcp from {local}: {e}");
                }
                // SAFETY: the descriptor is open, connected, and nothing
                // else owns it; the stream closes it when it drops.
                unsafe { TcpStream::from_raw_fd(fd) }
            }
            Some(std::net::IpAddr::V6(_)) => panic!("the tests bind IPv4 loopback addresses"),
        };
        stream.set_nodelay(true).expect("TCP_NODELAY");
        Self::plain(Wire::Tcp(stream))
    }

    /// A TCP client as §5 asks every client to be (DEC-36): no Nagle — a
    /// request and the frame behind it are not held apart.
    fn tcp(addr: SocketAddr) -> Self {
        let stream = TcpStream::connect(addr).expect("connect tcp");
        stream.set_nodelay(true).expect("TCP_NODELAY");
        Self::plain(Wire::Tcp(stream))
    }

    fn timeout(&self, d: Option<Duration>) {
        match &self.wire {
            Wire::Uds(s) => s.set_read_timeout(d).expect("timeout"),
            Wire::Tcp(s) => s.set_read_timeout(d).expect("timeout"),
            Wire::Tls(s) => s.stream.sock.sock.set_read_timeout(d).expect("timeout"),
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        let written = match &mut self.wire {
            Wire::Uds(s) => s.write_all(bytes),
            Wire::Tcp(s) => s.write_all(bytes),
            Wire::Tls(s) => s.write_frame(bytes),
        };
        written.expect("write");
    }

    /// The TLS handshake of STARTTLS on this connection (§12.25): the
    /// client crate's step, trusting `config`'s roots and presenting what
    /// it carries. The STARTTLS frame itself was sent before.
    fn start_tls(self, config: Arc<rustls::ClientConfig>) -> Self {
        self.try_start_tls(config).expect("the TLS handshake")
    }

    /// The same, refusing a handshake the server does not complete: the
    /// error, and the connection is gone.
    fn try_start_tls(mut self, config: Arc<rustls::ClientConfig>) -> Result<Self, String> {
        lattice_client::Transport::upgrade_tls(&mut self, &client_tls(config), BUDGET)
            .map_err(|e| e.to_string())?;
        Ok(self)
    }

    /// The negotiated TLS version of a connection under TLS.
    fn tls_version(&self) -> rustls::ProtocolVersion {
        let Wire::Tls(s) = &self.wire else {
            panic!("not a TLS connection");
        };
        s.stream.conn.protocol_version().expect("a negotiated version")
    }

    /// The plain socket under a TCP connection — for a test that reads
    /// what is not a frame (a TLS alert).
    fn tcp_socket(&mut self) -> Option<&mut TcpStream> {
        match &mut self.wire {
            Wire::Tcp(sock) => Some(sock),
            _ => None,
        }
    }

    /// Whether a TLS connection ended with the peer's close_notify: `None`
    /// on a connection that is not under TLS or has not ended.
    fn ends_with_close_notify(&mut self) -> Option<bool> {
        let Wire::Tls(s) = &mut self.wire else {
            return None;
        };
        let mut byte = [0u8; 1];
        match s.stream.read(&mut byte) {
            Ok(0) => Some(true),
            Ok(_) => None,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => None,
            Err(_) => Some(false),
        }
    }

    /// Every byte that left the socket of a TLS connection — ciphertext,
    /// as the wire carried it.
    fn written(&self) -> Vec<u8> {
        let Wire::Tls(s) = &self.wire else {
            panic!("not a TLS connection");
        };
        s.stream.sock.written.lock().map(|w| w.clone()).expect("the tap")
    }

    fn read(&mut self, buf: &mut [u8]) -> ReadOutcome {
        let mut filled = 0;
        while filled < buf.len() {
            let got = match &mut self.wire {
                Wire::Uds(s) => s.read(&mut buf[filled..]),
                Wire::Tcp(s) => s.read(&mut buf[filled..]),
                // A TLS connection that errored — the server's fatal
                // alert, a missing close_notify — is over.
                Wire::Tls(s) => s.stream.read(&mut buf[filled..]).map_err(|e| {
                    if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
                        e
                    } else {
                        ErrorKind::ConnectionAborted.into()
                    }
                }),
            };
            match got {
                Ok(0) => return ReadOutcome::Eof,
                Ok(n) => filled += n,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    return ReadOutcome::Idle;
                }
                // The peer closed with data of ours still unread: TCP says
                // so with a reset — the connection ended all the same.
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                    ) =>
                {
                    return ReadOutcome::Eof;
                }
                Err(e) => panic!("read: {e}"),
            }
        }
        ReadOutcome::Filled
    }

    fn send(&mut self, ft: FrameType, tlv: &TlvMap) {
        self.write(&Frame::new(ft, tlv.encode()).encode());
    }

    fn read_frame(&mut self) -> Got {
        let mut header = [0u8; 5];
        match self.read(&mut header) {
            ReadOutcome::Filled => {}
            ReadOutcome::Eof => return Got::Eof,
            ReadOutcome::Idle => return Got::Idle,
        }
        let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
        let mut payload = vec![0u8; len];
        match self.read(&mut payload) {
            ReadOutcome::Filled => {}
            ReadOutcome::Eof => return Got::Eof,
            ReadOutcome::Idle => return Got::Idle,
        }
        Got::Frame(Frame::new(
            FrameType::from_byte(header[0]).expect("a known frame type"),
            payload,
        ))
    }

    /// Read one frame; `None` on EOF. Panics if nothing arrives for 10 s.
    fn recv(&mut self) -> Option<Frame> {
        self.timeout(Some(Duration::from_secs(10)));
        match self.read_frame() {
            Got::Frame(f) => Some(f),
            Got::Eof => {
                None
            }
            Got::Idle => panic!("no frame within 10 s"),
        }
    }

    /// Read one frame if one arrives within `within`.
    fn recv_within(&mut self, within: Duration) -> Option<Frame> {
        self.timeout(Some(within));
        match self.read_frame() {
            Got::Frame(f) => Some(f),
            Got::Eof | Got::Idle => None,
        }
    }

    /// Does the stream end of itself within `within` — the end of the
    /// stream, not a reset (SPEC-02 §4, DEC-51)? `false` for a reset: the
    /// peer closed with input of ours unread.
    fn ends_cleanly(&mut self, within: Duration) -> bool {
        self.timeout(Some(within));
        let mut byte = [0u8; 1];
        let got = match &mut self.wire {
            Wire::Uds(s) => s.read(&mut byte),
            Wire::Tcp(s) => s.read(&mut byte),
            Wire::Tls(s) => s.stream.read(&mut byte),
        };
        matches!(got, Ok(0))
    }

    /// Write, and say whether the socket took it — a write after the peer
    /// closed is refused by the socket, which `write` would panic on.
    fn try_write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match &mut self.wire {
            Wire::Uds(s) => s.write_all(bytes),
            Wire::Tcp(s) => s.write_all(bytes),
            Wire::Tls(s) => s.stream.write_all(bytes),
        }
    }

    /// Write to the socket under the framing, and say whether it took the
    /// bytes: under TLS the bytes go out as they are, not as records — a
    /// fault close reads and discards them without decrypting (DEC-51).
    fn try_write_socket(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match &mut self.wire {
            Wire::Uds(s) => s.write_all(bytes),
            Wire::Tcp(s) => s.write_all(bytes),
            Wire::Tls(s) => s.stream.sock.write_all(bytes),
        }
    }

    /// Does the connection end (EOF) within `within`?
    fn closes_within(&mut self, within: Duration) -> bool {
        self.timeout(Some(within));
        let mut byte = [0u8; 1];
        matches!(self.read(&mut byte), ReadOutcome::Eof)
    }

    /// A frame the client crate read whole is kept, in order.
    fn record(&mut self, bytes: &[u8]) {
        self.begun.extend_from_slice(bytes);
        while self.begun.len() >= 5 {
            let len =
                u32::from_le_bytes([self.begun[1], self.begun[2], self.begun[3], self.begun[4]])
                    as usize;
            if self.begun.len() < 5 + len {
                return;
            }
            let payload = self.begun[5..5 + len].to_vec();
            let frame_type = FrameType::from_byte(self.begun[0]).expect("a known frame type");
            self.begun.drain(..5 + len);
            self.read.push(Frame::new(frame_type, payload));
        }
    }

    /// A mark: how many frames the crate has read so far.
    fn mark(&self) -> usize {
        self.read.len()
    }

    /// The frames the client crate read since `mark`.
    fn read_since(&self, mark: usize) -> Vec<Frame> {
        self.read[mark..].to_vec()
    }
}

/// The harness's connection is the client crate's transport (T-514): what
/// it reads and writes is kept whole for a test, and STARTTLS is in place.
impl lattice_client::Transport for Conn {
    fn send(
        &mut self,
        bytes: &[u8],
        _budget: Duration,
    ) -> Result<(), lattice_client::ClientError> {
        let sent = match &mut self.wire {
            Wire::Uds(s) => std::io::Write::write_all(s, bytes),
            Wire::Tcp(s) => std::io::Write::write_all(s, bytes),
            // Written as the test client writes: out at once, and no
            // waiting for the server to speak.
            Wire::Tls(s) => s.write_frame(bytes),
        };
        sent.map_err(lattice_client::ClientError::Io)
    }

    fn receive_exact(
        &mut self,
        buf: &mut [u8],
        budget: Duration,
    ) -> Result<(), lattice_client::ClientError> {
        self.timeout(Some(budget));
        match self.read(buf) {
            ReadOutcome::Filled => {
                self.record(buf);
                Ok(())
            }
            ReadOutcome::Eof => Err(lattice_client::ClientError::Eof),
            ReadOutcome::Idle => Err(lattice_client::ClientError::Idle {
                waiting_for: "a frame",
            }),
        }
    }

    fn upgrade_tls(
        &mut self,
        tls: &lattice_client::transport::Tls,
        _budget: Duration,
    ) -> Result<(), lattice_client::ClientError> {
        let Wire::Tcp(sock) = &mut self.wire else {
            return Err(lattice_client::ClientError::Unexpected {
                wanted: "a TCP stream under STARTTLS",
                got: "a stream that is not TCP".into(),
            });
        };
        // A second descriptor of the same socket: the plain one stays until
        // the TLS stream replaces it in place.
        let second = sock
            .try_clone()
            .map_err(lattice_client::ClientError::Io)?;
        let name: rustls::pki_types::ServerName<'static> = tls
            .server_name
            .clone()
            .try_into()
            .map_err(|e| lattice_client::ClientError::Tls(format!("the server name: {e}")))?;
        let conn = rustls::ClientConnection::new(Arc::clone(&tls.config), name)
            .map_err(|e| lattice_client::ClientError::Tls(e.to_string()))?;
        let mut stream = rustls::StreamOwned::new(
            conn,
            Tap {
                sock: second,
                written: Arc::new(std::sync::Mutex::new(Vec::new())),
            },
        );
        stream
            .conn
            .complete_io(&mut stream.sock)
            .map_err(|e| lattice_client::ClientError::Tls(e.to_string()))?;
        self.wire = Wire::Tls(Box::new(TlsClient { stream }));
        Ok(())
    }
}

enum Got {
    Frame(Frame),
    Eof,
    Idle,
}

/// SCHEMA_TXN / SCHEMA_PLAN: the ops as a frame's payload (§12.33).
fn ops_frame(ops: &[SchemaOp]) -> TlvMap {
    tlv(&[(OPS, lattice_wire::schema::encode_ops(ops))])
}

fn tlv(pairs: &[(u16, Vec<u8>)]) -> TlvMap {
    let mut t = TlvMap::new();
    for (tag, value) in pairs {
        t.put(*tag, value.clone());
    }
    t
}

fn u32le(v: u32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

fn u64le(v: u64) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

fn get_u32(t: &TlvMap, tag: u16) -> Option<u32> {
    let v = t.get(tag)?;
    (v.len() == 4).then(|| u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
}

fn decode(frame: &Frame) -> TlvMap {
    TlvMap::decode(&frame.payload).expect("the payload decodes as TLV")
}

/// One established session: the client crate's session over the harness's
/// connection (T-514) — a request and its reply by request id, the credit
/// renewed as it reads (§6), the host's PING answered — and what a test
/// reads beside it.
struct Session {
    inner: lattice_client::Session<Conn>,
    /// EVENT frames that came ahead of a reply: the server pushes events
    /// the moment the kernel commits them, not at the client's next request.
    early: Vec<TlvMap>,
    /// NOTICE frames that came ahead of a reply (§6): the watch, and what
    /// happened to it — 1 paused, 2 resumed.
    notices: Vec<(u64, u16)>,
}

/// A session the client crate made of a connection, what PARAMS said of
/// the host, and its READY.
fn session_over(
    mut conn: Conn,
    ready: &TlvMap,
) -> Result<lattice_client::Session<Conn>, lattice_client::ClientError> {
    let bound = conn.max_frame;
    let params = conn
        .params
        .take()
        .expect("the connection sent its HELLO: PARAMS were read");
    lattice_client::Session::from_ready(conn, ready, &params, bound, BUDGET)
}

impl Session {
    /// What the crate's session kept while it read — the events and the
    /// notices that came ahead of a reply — moved into what the test reads.
    fn absorb(&mut self) {
        self.early.extend(self.inner.events());
        for notice in self.inner.notices() {
            self.notices.push(notice_of_map(&notice));
        }
    }

    /// The connection under the session: a test reads and writes raw on it.
    fn conn(&mut self) -> &mut Conn {
        self.inner.transport()
    }

    fn session_id(&self) -> u64 {
        self.inner.session_id()
    }

    /// The secret CANCEL proves a right with.
    fn secret(&self) -> &[u8] {
        self.inner.secret()
    }

    /// The token the session resumes by; empty when none was issued.
    fn token(&self) -> &[u8] {
        self.inner.token()
    }

    /// Whether the client renews by itself; a test that pins the window
    /// exactly turns it off and renews by hand.
    fn set_auto_renew(&mut self, on: bool) {
        self.inner.set_auto_renew(on);
    }

    /// Flow control by hand: what the host may still send, as the session
    /// counts it, and the level under which the session renews.
    fn set_credit(&mut self, remaining: u32, floor: u32) {
        self.inner.set_credit(remaining, floor);
    }

    /// HELLO → PARAMS → AUTH (`uds_peer`) → READY, asserting each step. The
    /// client asks for twice the host's clamp and gets the clamp (WPT-10.1).
    fn connect_uds(fx: &Fixture, tune: &Tune, expected_id: u64) -> Self {
        Self::connect_cap(fx, tune, expected_id, PIPELINE | WATCH)
    }

    /// The same without a say on the session's number — for sessions opened
    /// from several threads at once, where the order of READYs is not fixed.
    fn connect_unnumbered(fx: &Fixture, tune: &Tune) -> Self {
        let mut conn = Conn::uds(&fx.sock);
        let params = hello(&mut conn, PIPELINE | WATCH, tune.max_frame * 2);
        assert_eq!(params.get_u64(MAX_FRAME), Some(tune.max_frame));
        let ready = auth_peer(&mut conn).unwrap_or_else(|e| panic!("READY: {e}"));
        assert!(ready.get_u64(SESSION_ID).is_some(), "a session id");
        Self::wrapped(session_over(conn, &ready))
    }

    /// The same with the capabilities the test chooses.
    fn connect_cap(fx: &Fixture, tune: &Tune, expected_id: u64, caps: u64) -> Self {
        let mut conn = Conn::uds(&fx.sock);
        let params = hello(&mut conn, caps, tune.max_frame * 2);
        assert_eq!(
            get_u32(&params, PROTOCOL_VERSION),
            Some(WIRE_PROTOCOL_VERSION)
        );
        assert_eq!(params.get_u64(CAPABILITIES), Some(caps));
        assert_eq!(params.get_u64(RESUME_TTL), Some(tune.resume_ttl_s));
        assert_eq!(
            params.get_u64(MAX_FRAME),
            Some(tune.max_frame),
            "PARAMS clamps the frame size to the host's"
        );
        let ready = auth_peer(&mut conn).unwrap_or_else(|e| panic!("READY: {e}"));
        Self::from_ready(conn, &ready, expected_id)
    }

    fn from_ready(conn: Conn, r: &TlvMap, expected_id: u64) -> Self {
        assert_eq!(r.get_u64(SESSION_ID), Some(expected_id));
        let secret = r.get(SESSION_SECRET).expect("the session secret");
        assert!(is_ours(secret), "a 32-byte secret from the host's entropy");
        let token = r.get(RESUME_TOKEN).unwrap_or(&[]).to_vec();
        assert!(
            token.is_empty() || is_ours(&token),
            "a resume token is issued whole or not at all"
        );
        assert_ne!(token, secret, "the token is not the secret");
        Self::wrapped(session_over(conn, r))
    }

    /// The crate's session, or why READY could not make one.
    fn wrapped(
        made: Result<lattice_client::Session<Conn>, lattice_client::ClientError>,
    ) -> Self {
        Self {
            inner: made.unwrap_or_else(|e| panic!("READY: {e}")),
            early: Vec::new(),
            notices: Vec::new(),
        }
    }

    /// End the connection without BYE — a crash, as the server sees it —
    /// and hand back the token the session was resumable by.
    fn crash(self) -> Vec<u8> {
        self.inner.token().to_vec()
    }

    /// Every EVENT waiting for this session: those kept from ahead of a
    /// reply, then those already on the connection — read raw, with no
    /// renewal (a test that holds a window renews by hand; the client
    /// crate's `poll` renews as it reads, and is not what a stall test
    /// reads through).
    fn events(&mut self) -> Vec<TlvMap> {
        let mut events = std::mem::take(&mut self.early);
        events.extend(raw_events(self.conn()));
        events
    }

    /// Renew the credit like a consuming client must (§6, §12.21), then
    /// settle: the PONG of a PING sent after the WINDOW_UPDATE comes after
    /// everything the renewal released, so no frame of it leaks past here.
    /// The events that came before the PONG are the answer.
    fn settle(&mut self) -> Vec<TlvMap> {
        let kept = std::mem::take(&mut self.early);
        self.inner
            .renew()
            .unwrap_or_else(|e| panic!("the renewal: {e}"));
        self.inner.ping().unwrap_or_else(|e| panic!("a PONG: {e}"));
        self.absorb();
        std::mem::replace(&mut self.early, kept)
    }

    /// Everything the session has waiting, then the credit renewed and
    /// settled (the renewal first: a reply itself may have waited for it).
    fn drain(&mut self) -> Vec<TlvMap> {
        let mut events = self.events();
        events.extend(self.settle());
        events
    }

    /// Send a request and read to its reply; EVENT frames pushed ahead of
    /// the reply are kept in `early`. Like a consuming client, the session
    /// renews its credit as it reads (§6).
    fn request(&mut self, ft: FrameType, mut map: TlvMap) -> Frame {
        self.inner
            .send(ft, &mut map)
            .unwrap_or_else(|e| panic!("send {ft:?}: {e}"));
        self.reply_of()
    }

    /// Frames until this session's next reply, EVENT and NOTICE frames kept.
    fn reply_of(&mut self) -> Frame {
        let frame = self
            .inner
            .reply_frame()
            .unwrap_or_else(|e| panic!("a reply: {e}"));
        self.absorb();
        frame
    }

    /// Send now, read later (pipelining).
    fn send(&mut self, ft: FrameType, mut map: TlvMap) -> u64 {
        self.inner
            .send(ft, &mut map)
            .unwrap_or_else(|e| panic!("send {ft:?}: {e}"))
    }

    fn create(&mut self, node_type: &str, parent: Option<u32>) -> Frame {
        let mut map = tlv(&[
            (w::GRAPH, b"pm".to_vec()),
            (w::TYPE_KEY, node_type.as_bytes().to_vec()),
        ]);
        if let Some(p) = parent {
            map.put(w::PARENT, u32le(p));
        }
        self.request(FrameType::CreateNode, map)
    }

    fn set_title(&mut self, node: u32, text: &str) -> Frame {
        let mut value = vec![5];
        value.extend_from_slice(text.as_bytes());
        let map = tlv(&[
            (w::NODE, u32le(node)),
            (w::ATTR, b"title".to_vec()),
            (w::VALUE, value),
        ]);
        self.request(FrameType::AttrSet, map)
    }

    fn action(&mut self, node: u32, transition: &str) -> Frame {
        let map = tlv(&[
            (w::NODE, u32le(node)),
            (w::TRANSITION, transition.as_bytes().to_vec()),
            (w::ACTOR_HINT, b"human".to_vec()),
        ]);
        self.request(FrameType::Action, map)
    }

    fn ping(&mut self) -> Frame {
        self.request(FrameType::Ping, tlv(&[(NONCE, u64le(7))]))
    }

    fn bye(self) {
        self.inner.bye().expect("BYE");
    }
}

/// HELLO and PARAMS are the client crate's (T-514): the harness speaks on
/// `Conn`, the crate runs the handshake. PARAMS as it came.
fn hello(conn: &mut Conn, caps: u64, client_max_frame: u64) -> TlvMap {
    hello_named(conn, "db", caps, client_max_frame)
}

/// The same naming a database; the connection remembers the clamp PARAMS
/// carried — the client crate refuses a frame above it.
fn hello_named(conn: &mut Conn, database: &str, caps: u64, client_max_frame: u64) -> TlvMap {
    let params = lattice_client::handshake::hello(
        conn,
        database,
        caps,
        client_max_frame,
        BUDGET,
    )
    .unwrap_or_else(|e| panic!("PARAMS: {e}"));
    conn.max_frame = params.max_frame.min(client_max_frame);
    conn.params = Some(params.clone());
    params.raw
}

/// AUTH as a test sends it by hand — any method, a probe of the host's
/// answer.
fn auth(conn: &mut Conn, method: &str, step: u8, data: &str) {
    let map = tlv(&[
        (REQUEST_ID, u64le(2)),
        (AUTH_METHOD, method.as_bytes().to_vec()),
        (AUTH_STEP, vec![step]),
        (AUTH_DATA, data.as_bytes().to_vec()),
    ]);
    conn.send(FrameType::Auth, &map);
}

/// AUTH `uds_peer` on a connection that sent its HELLO — the client
/// crate's step: READY's payload, or what came instead.
fn auth_peer(conn: &mut Conn) -> Result<TlvMap, lattice_client::ClientError> {
    use lattice_client::handshake::AuthEnd;
    let bound = conn.max_frame;
    match lattice_client::handshake::auth_peer(conn, bound, BUDGET)? {
        AuthEnd::Ready(ready) => Ok(ready),
        AuthEnd::Refused(refused) => Err(refused),
    }
}

/// The ERROR's code, hint and detail — the frame must be an ERROR.
fn error_of(frame: &Frame) -> (u16, String, String) {
    assert_eq!(frame.frame_type, FrameType::Error, "{}", describe(frame));
    match lattice_client::handshake::refused(frame).expect("the ERROR decodes") {
        lattice_client::ClientError::Refused { code, hint, detail } => (code, hint, detail),
        other => panic!("an ERROR is a refusal: {other}"),
    }
}

/// What a NOTICE says: the watch, and what happened to it.
fn notice_of(frame: &Frame) -> (u64, u16) {
    assert_eq!(frame.frame_type, FrameType::Notice, "{}", describe(frame));
    notice_of_map(&decode(frame))
}

fn notice_of_map(t: &TlvMap) -> (u64, u16) {
    let what = t
        .get(lattice_wire::reads::notice_tags::NOTICE)
        .and_then(|b| <[u8; 2]>::try_from(b).ok())
        .map(u16::from_le_bytes)
        .expect("a notice kind");
    (t.get_u64(lattice_wire::reads::notice_tags::WATCH_ID).expect("a watch id"), what)
}

fn describe(frame: &Frame) -> String {
    let payload = TlvMap::decode(&frame.payload)
        .map(|t| {
            let mut text = String::new();
            for (tag, value) in t.into_owned() {
                text.push_str(&format!("{tag:#06x}={value:?} "));
            }
            text
        })
        .unwrap_or_else(|e| format!("(undecodable: {e})"));
    format!("{:?} {payload}", frame.frame_type)
}

fn node_of(frame: &Frame) -> u32 {
    assert_eq!(frame.frame_type, FrameType::Ack, "{}", describe(frame));
    lattice_client::request::node_of(frame).expect("node id in the ACK")
}
// -- state through the kernel the listener hands back ----------------------------

fn nodes(kernel: &Kernel) -> usize {
    kernel.state().arrays().len()
}

fn cells(kernel: &Kernel, node: u32, attr: &str) -> Vec<(u64, Value)> {
    let machine = kernel.state().machine();
    let attr_id = machine.compiled_ref().attr_ids.get(&key(attr)).copied();
    let Some(attr_id) = attr_id else {
        return Vec::new();
    };
    let mut out: Vec<(u64, Value)> = machine
        .cells()
        .filter(|((n, a, _), _)| n.0 == node && *a == attr_id)
        .map(|((_, _, k), cell)| (k.0, cell.value.clone()))
        .collect();
    out.sort_by_key(|(k, _)| *k);
    out
}

fn state_of(kernel: &Kernel, node: u32) -> String {
    kernel
        .state()
        .machine()
        .state_key_of(NodeId(node))
        .expect("the node exists and has a state")
        .to_string()
}



/// Connect until the listener admits the session (a closing one frees its
/// place a moment later).
fn connect_eventually(fx: &Fixture, expected_id: u64) -> Session {
    for _ in 0..200 {
        let mut conn = Conn::uds(&fx.sock);
        hello(&mut conn, PIPELINE | WATCH, 64 * 1024);
        if let Ok(ready) = auth_peer(&mut conn) {
            return Session::from_ready(conn, &ready, expected_id);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the listener never admitted the session");
}

/// Every EVENT frame waiting on the connection.
/// Every EVENT already waiting on the connection — no renewal. A NOTICE
/// (§6: a watch paused or resumed) is kept apart.
fn raw_events(conn: &mut Conn) -> Vec<TlvMap> {
    raw_frames(conn).0
}

/// The EVENT payloads and the NOTICE `(watch, what)` pairs waiting on the
/// connection.
fn raw_frames(conn: &mut Conn) -> (Vec<TlvMap>, Vec<(u64, u16)>) {
    let mut events = Vec::new();
    let mut notices = Vec::new();
    while let Some(f) = conn.recv_within(Duration::from_millis(200)) {
        match f.frame_type {
            FrameType::Event => events.push(decode(&f)),
            FrameType::Notice => {
                let t = decode(&f);
                let what = t
                    .get(lattice_wire::reads::notice_tags::NOTICE)
                    .and_then(|b| <[u8; 2]>::try_from(b).ok())
                    .map(u16::from_le_bytes)
                    .expect("a notice kind");
                notices.push((t.get_u64(lattice_wire::reads::notice_tags::WATCH_ID).expect("a watch id"), what));
            }
            other => panic!("{} on a watch stream", describe(&Frame::new(other, Vec::new())).split_whitespace().next().unwrap_or("a frame")),
        }
    }
    (events, notices)
}

// -- authentication ---------------------------------------------------------------

/// Deterministic nonce (test injection).
fn test_nonce(len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut out = String::new();
    let mut x = 0x5EED_F00D_u64;
    for _ in 0..len {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        out.push(
            ALPHABET[((x.wrapping_mul(0x2545_F491_4F6C_DD1D)) >> 33) as usize % ALPHABET.len()]
                as char,
        );
    }
    out.truncate(len);
    out
}

/// A client-side SCRAM (RFC 5802) for the tests.
/// The harness's SCRAM client is the product's (`lattice_client::scram`,
/// T-514): one implementation of the client's half, in the crate.
struct ScramClient(lattice_client::scram::Scram);

impl ScramClient {
    fn new(username: &str, password: &str) -> Self {
        Self(
            lattice_client::scram::Scram::new(username, password, false)
                .expect("the client"),
        )
    }

    /// A client that binds the exchange to the TLS channel
    /// (`p=tls-server-end-point`, §4).
    fn bound(username: &str, password: &str) -> Self {
        Self(
            lattice_client::scram::Scram::new(username, password, true)
                .expect("the client"),
        )
    }

    fn client_first(&self) -> String {
        self.0.client_first()
    }
}

/// One SCRAM exchange on a connection that sent its HELLO — the client
/// crate's step (T-514): the server's proof is checked before READY is
/// taken. Returns the frames the server sent after the first AUTH: the
/// server-first (when there is one), then the server-final and READY, or an
/// ERROR; and how it ended.
fn scram_exchange(
    conn: &mut Conn,
    client: &mut ScramClient,
) -> (
    Vec<Frame>,
    Result<lattice_client::handshake::AuthEnd, lattice_client::ClientError>,
) {
    use lattice_client::ClientError;
    let mark = conn.mark();
    let bound = conn.max_frame;
    let method = client.0.method();
    let end = lattice_client::handshake::auth_scram(
        conn,
        &mut client.0,
        method,
        false,
        bound,
        BUDGET,
    );
    let frames = conn.read_since(mark);
    if let Err(e @ (ClientError::Io(_) | ClientError::Eof | ClientError::Idle { .. })) = &end {
        panic!("an AUTH step, READY or ERROR: {e}");
    }
    (frames, end)
}

/// The frames of one SCRAM exchange: the server-first (when there is one),
/// then the server-final and READY, or an ERROR — what came, for the test
/// to read.
fn scram(conn: &mut Conn, client: &mut ScramClient) -> Vec<Frame> {
    scram_exchange(conn, client).0
}

fn scram_session(fx: &Fixture, user: &str, password: &str, expected_id: u64) -> Session {
    let mut conn = Conn::uds(&fx.sock);
    hello(&mut conn, PIPELINE | WATCH, 64 * 1024);
    let mut client = ScramClient::new(user, password);
    let frames = scram(&mut conn, &mut client);
    let last = frames.last().expect("frames");
    assert_eq!(last.frame_type, FrameType::Ready, "{}", describe(last));
    Session::from_ready(conn, &decode(last), expected_id)
}

// -- resume (SPEC-02 §5, §12.23) ---------------------------------------------------

/// What a reconnect got: the reattached session, or `RESUME_EXPIRED` and
/// the fresh session that follows it.
enum Reconnect {
    Attached(Session),
    Expired { error: Frame, fresh: Session },
}

/// HELLO → RESUME{token} → AUTH (`uds_peer`) → READY | ERROR + READY.
fn reconnect(fx: &Fixture, token: &[u8], expected_id: u64) -> Reconnect {
    let mut conn = Conn::uds(&fx.sock);
    let caps = PIPELINE | WATCH | RESUME_CAP;
    let params = hello(&mut conn, caps, 64 * 1024);
    assert_eq!(
        params.get_u64(CAPABILITIES),
        Some(caps),
        "the host carries RESUME"
    );
    lattice_client::handshake::resume(&mut conn, token, BUDGET).expect("RESUME");
    finish_reconnect(conn, expected_id)
}

fn finish_reconnect(mut conn: Conn, expected_id: u64) -> Reconnect {
    // READY — or `RESUME_EXPIRED` and the fresh READY that follows it.
    let mark = conn.mark();
    let ready = auth_peer(&mut conn).unwrap_or_else(|e| panic!("READY, or RESUME_EXPIRED then READY: {e}"));
    let frames = conn.read_since(mark);
    match frames.iter().find(|f| f.frame_type == FrameType::Error) {
        None => Reconnect::Attached(Session::from_ready(conn, &ready, expected_id)),
        Some(error) => {
            assert_eq!(error_of(error).0, codes::RESUME_EXPIRED);
            Reconnect::Expired {
                error: error.clone(),
                fresh: Session::from_ready(conn, &ready, expected_id),
            }
        }
    }
}

/// The same over SCRAM, on either transport, with a token offered or not.
fn scram_connect(
    conn: Conn,
    user: &str,
    password: &str,
    caps: u64,
    offered: Option<&[u8]>,
    expected_id: u64,
) -> Reconnect {
    let mut conn = conn;
    let params = hello(&mut conn, caps, 64 * 1024);
    assert_eq!(params.get_u64(CAPABILITIES), Some(caps));
    scram_after_hello(conn, user, password, offered, expected_id)
}

/// The SCRAM exchange and what follows it on a connection that sent its
/// HELLO — and, over TLS, its STARTTLS (§12.25).
fn scram_after_hello(
    conn: Conn,
    user: &str,
    password: &str,
    offered: Option<&[u8]>,
    expected_id: u64,
) -> Reconnect {
    scram_with(conn, ScramClient::new(user, password), offered, expected_id)
}

/// The same with the SCRAM client the test built — bound to the TLS
/// channel or not.
fn scram_with(
    conn: Conn,
    client: ScramClient,
    offered: Option<&[u8]>,
    expected_id: u64,
) -> Reconnect {
    use lattice_client::handshake::AuthEnd;
    let mut conn = conn;
    let mut client = client;
    if let Some(token) = offered {
        lattice_client::handshake::resume(&mut conn, token, BUDGET).expect("RESUME");
    }
    let (frames, end) = scram_exchange(&mut conn, &mut client);
    match end.unwrap_or_else(|e| panic!("after AUTH: {e}")) {
        AuthEnd::Refused(refused) => panic!("after AUTH: {refused}"),
        AuthEnd::Ready(ready) => {
            let fresh = Session::from_ready(conn, &ready, expected_id);
            // `RESUME_EXPIRED` before the READY: the session restarts fresh.
            match frames.iter().find(|f| f.frame_type == FrameType::Error) {
                None => Reconnect::Attached(fresh),
                Some(error) => Reconnect::Expired {
                    error: error.clone(),
                    fresh,
                },
            }
        }
    }
}
// -- reads (SPEC-02 §8, §12.13, §12.32) -------------------------------------------

/// The read plane's tags a client names.
const OPS: u16 = st::OPS;
const R_AT_EPOCH: u16 = rt::AT_EPOCH;
const R_CURSOR: u16 = rt::CURSOR_ID;
const R_GRAPH: u16 = rt::GRAPH;
const R_SUBTREE: u16 = rt::SUBTREE;
const R_NODE: u16 = rt::NODE;
const R_ATTR: u16 = rt::ATTR;
const R_INDEX: u16 = rt::INDEX;
const R_K_FROM: u16 = rt::K_FROM;
const R_K_TO: u16 = rt::K_TO;
const C_WINDOW_ROWS: u16 = ct::WINDOW_ROWS;
const C_WINDOW_BYTES: u16 = ct::WINDOW_BYTES;
const C_BUDGET_ROWS: u16 = ct::BUDGET_ROWS;
const C_BUDGET_BYTES: u16 = ct::BUDGET_BYTES;
const C_KERNEL: u16 = ct::KERNEL;
const C_KERNEL_K: u16 = ct::KERNEL_K;
const C_KERNEL_FN: u16 = ct::KERNEL_FN;
const A_EPOCH: u16 = at::EPOCH;
const A_REMAINING: u16 = at::REMAINING;
const A_MORE: u16 = at::MORE;
const X_ENTRY: u16 = xt::ENTRY;
const X_KIND: u16 = xt::KIND;
const X_TRANSITION: u16 = xt::TRANSITION;
const X_DETAIL: u16 = xt::DETAIL;
const X_LSN: u16 = xt::LSN;
const X_AUTHOR: u16 = xt::AUTHOR;
const N_SCALARS: u16 = nt::SCALARS;
const N_VECTORS: u16 = nt::VECTORS;
const N_VALUE: u16 = nt::VALUE;
const N_COUNT: u16 = nt::COUNT;
const N_HEAD: u16 = nt::HEAD;
const N_TAIL: u16 = nt::TAIL;
const N_K: u16 = nt::K;

/// A UDS session that asked for ARROW (reads' answers need it).
fn arrow_session(fx: &Fixture, tune: &Tune, expected_id: u64) -> Session {
    Session::connect_cap(fx, tune, expected_id, PIPELINE | WATCH | ARROW_CAP)
}

/// A SCRAM session that asked for ARROW (reads' answers need it).
fn scram_arrow(fx: &Fixture, user: &str, password: &str, expected_id: u64) -> Session {
    match scram_connect(
        Conn::uds(&fx.sock),
        user,
        password,
        PIPELINE | WATCH | ARROW_CAP,
        None,
        expected_id,
    ) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("{}", describe(&error)),
    }
}

/// A catalog table by name, with its first record batch.
fn table_of<'a>(streams: &'a [Vec<RecordBatch>], name: &str) -> &'a RecordBatch {
    &streams
        .iter()
        .find(|stream| {
            stream[0]
                .schema()
                .metadata()
                .get("latticedb.table")
                .map(String::as_str)
                == Some(name)
        })
        .unwrap_or_else(|| panic!("a `{name}` table"))[0]
}

/// A Utf8 or List<Utf8> column as strings (a list joined with `+`).
fn column_strings(batch: &RecordBatch, name: &str) -> Vec<String> {
    let column = batch.column_by_name(name).expect("a column");
    match column.data_type() {
        DataType::Utf8 => (0..batch.num_rows())
            .map(|i| column.as_string::<i32>().value(i).to_string())
            .collect(),
        DataType::List(_) => (0..batch.num_rows())
            .map(|i| {
                let list = column.as_list::<i32>().value(i);
                (0..list.len())
                    .map(|j| list.as_string::<i32>().value(j).to_string())
                    .collect::<Vec<_>>()
                    .join("+")
            })
            .collect(),
        other => panic!("{name} is {other:?}"),
    }
}

/// A read's answer: an ACK, a `DATA_ARROW` frame (its header and every
/// record batch of every stream), or a refusal.
enum Answer {
    Ack(TlvMap),
    Arrow(TlvMap, Vec<Vec<RecordBatch>>),
    Refused(Frame),
}

/// The entries of a list-valued tag, each a TLV of its own.
fn entries_of(t: &TlvMap, tag: u16) -> Vec<TlvMap> {
    let Some(bytes) = t.get(tag) else {
        return Vec::new();
    };
    lattice_wire::tlv::decode_list(bytes)
        .expect("a list")
        .into_iter()
        .map(|entry| TlvMap::decode(entry).expect("an entry is a TLV"))
        .collect()
}

/// Whether a header's flag is set: a one-byte `1`.
fn flag(t: &TlvMap, tag: u16) -> bool {
    t.get(tag) == Some(&[1][..])
}

/// One `DATA_ARROW` frame apart — the client crate's decoding.
fn arrow_of(frame: &Frame) -> (TlvMap, Vec<Vec<RecordBatch>>) {
    assert_eq!(frame.frame_type, FrameType::DataArrow, "{}", describe(frame));
    lattice_client::read::arrow_of(frame).expect("the frame")
}

impl Session {
    /// One read, read to its single answer.
    fn read(&mut self, ft: FrameType, map: TlvMap) -> Answer {
        let id = self.send(ft, map);
        let f = self.reply_of();
        match f.frame_type {
            FrameType::Ack => {
                assert_eq!(decode(&f).get_u64(REQUEST_ID), Some(id), "{}", describe(&f));
                Answer::Ack(decode(&f))
            }
            FrameType::DataArrow => {
                let (header, batches) = arrow_of(&f);
                assert_eq!(header.get_u64(REQUEST_ID), Some(id), "{}", describe(&f));
                Answer::Arrow(header, batches)
            }
            FrameType::Error => Answer::Refused(f),
            other => panic!("{} to a read", describe(&Frame::new(other, Vec::new()))),
        }
    }

    /// A `CURSOR_FETCH` answered whole: every page with its header, in
    /// order, until the frame that says the fetch is over. Credit is
    /// renewed as the pages are consumed (§6).
    fn fetch(
        &mut self,
        cursor: u64,
        rows: Option<u32>,
        bytes: Option<u64>,
    ) -> Result<Vec<(TlvMap, RecordBatch)>, Frame> {
        let mut map = tlv(&[(R_CURSOR, u64le(cursor))]);
        if let Some(rows) = rows {
            map.put(C_BUDGET_ROWS, rows.to_le_bytes().to_vec());
        }
        if let Some(bytes) = bytes {
            map.put_u64(C_BUDGET_BYTES, bytes);
        }
        let id = self.send(FrameType::CursorFetch, map);
        let mut pages = Vec::new();
        loop {
            let f = self.reply_of();
            match f.frame_type {
                FrameType::DataArrow => {
                    let (header, batches) = arrow_of(&f);
                    assert_eq!(header.get_u64(REQUEST_ID), Some(id));
                    assert_eq!(batches.len(), 1, "one stream per page");
                    assert_eq!(batches[0].len(), 1, "one record batch per page");
                    let more = flag(&header, A_MORE);
                    pages.push((header, batches[0][0].clone()));
                    if !more {
                        return Ok(pages);
                    }
                }
                FrameType::Error => return Err(f),
                other => panic!("{} to a fetch", describe(&Frame::new(other, Vec::new()))),
            }
        }
    }

    /// Open a column cursor over `attr`, every node; the cursor id and the
    /// window the ACK resolved.
    fn open_column(&mut self, attr: &str, window: Option<(u32, u64)>) -> (u64, (u32, u64)) {
        let mut map = tlv(&[(R_ATTR, attr.as_bytes().to_vec())]);
        if let Some((rows, bytes)) = window {
            map.put(C_WINDOW_ROWS, rows.to_le_bytes().to_vec());
            map.put_u64(C_WINDOW_BYTES, bytes);
        }
        match self.read(FrameType::CursorOpen, map) {
            Answer::Ack(t) => (
                t.get_u64(R_CURSOR).expect("a cursor id"),
                (
                    t.get(C_WINDOW_ROWS)
                        .and_then(|b| <[u8; 4]>::try_from(b).ok())
                        .map(u32::from_le_bytes)
                        .expect("rows"),
                    t.get_u64(C_WINDOW_BYTES).expect("bytes"),
                ),
            ),
            other => panic!("CURSOR_OPEN: {}", answer_describe(&other)),
        }
    }
}

fn answer_describe(answer: &Answer) -> String {
    match answer {
        Answer::Ack(t) => format!("an ACK {:?}", t),
        Answer::Arrow(h, b) => format!("an Arrow frame {:?} ({} streams)", h, b.len()),
        Answer::Refused(f) => describe(f),
    }
}

/// The `(node, k)` pairs and the third column of a column page.
fn page_of(batch: &RecordBatch) -> (Vec<(u32, u64)>, Vec<String>) {
    use arrow::array::AsArray;
    use arrow::array::types::{UInt32Type, UInt64Type};
    let nodes = batch.column(0).as_primitive::<UInt32Type>();
    let ks = batch.column(1).as_primitive::<UInt64Type>();
    let keys: Vec<(u32, u64)> = (0..batch.num_rows())
        .map(|i| (nodes.value(i), ks.value(i)))
        .collect();
    (keys, batch.schema().fields().iter().map(|f| format!("{}:{:?}", f.name(), f.data_type())).collect())
}
// -- what a test asserts on disk ------------------------------------------------

/// The journal's units as decoded records.
fn journal_units(dir: &std::path::Path) -> Vec<Vec<RecordData>> {
    let mut out = Vec::new();
    lattice_storage::journal::recover(&dir.join("journal"), |txn| {
        out.push(
            txn.records
                .iter()
                .filter(|r| r.kind != lattice_storage::journal::RecordKind::Commit)
                .map(|r| Record::decode(r.kind, &r.payload).expect("decodes").data)
                .collect(),
        );
    })
    .expect("journal recovers");
    out
}

/// Every file under a database directory, the writer's lock aside.
fn tree(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    fn walk(
        dir: &std::path::Path,
        base: &std::path::Path,
        out: &mut Vec<(std::path::PathBuf, Vec<u8>)>,
    ) {
        for entry in std::fs::read_dir(dir).expect("read_dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, base, out);
            } else if path.file_name().is_some_and(|n| n != "LOCK") {
                out.push((
                    path.strip_prefix(base).expect("under").to_path_buf(),
                    std::fs::read(&path).expect("read"),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

// -- TLS at origin (SPEC-02 §3, §12.25; T-402) --------------------------------------

/// A test public key: one CA, the server's certificate for `localhost`, and
/// the client certificates the CA signs.
struct Pki {
    ca: rcgen::Certificate,
    ca_key: rcgen::KeyPair,
    server: rcgen::Certificate,
    server_key: rcgen::KeyPair,
}

impl Pki {
    fn new() -> Self {
        use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair};
        let ca_key = KeyPair::generate().expect("a CA key");
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("CA params");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "latticedb-test-ca");
        let ca = ca_params.self_signed(&ca_key).expect("the CA");
        let server_key = KeyPair::generate().expect("a server key");
        let mut server_params =
            CertificateParams::new(vec!["localhost".to_string()]).expect("server params");
        server_params.distinguished_name = rcgen::DistinguishedName::new();
        server_params
            .distinguished_name
            .push(DnType::CommonName, "localhost");
        server_params
            .extended_key_usages
            .push(rcgen::ExtendedKeyUsagePurpose::ServerAuth);
        let server = server_params
            .signed_by(&server_key, &ca, &ca_key)
            .expect("the server certificate");
        Self {
            ca,
            ca_key,
            server,
            server_key,
        }
    }

    /// The listener's material: the certificate, its key, and the CA whose
    /// client certificates are verified.
    fn material(&self) -> TlsMaterial {
        TlsMaterial {
            chain: vec![self.server.der().clone()],
            key: rustls::pki_types::PrivateKeyDer::Pkcs8(self.server_key.serialize_der().into()),
            client_roots: vec![self.ca.der().clone()],
        }
    }

    fn server_config(&self) -> Arc<rustls::ServerConfig> {
        self.material().server_config(&[]).expect("the server config")
    }

    /// A client certificate this PKI's CA signs, fit for `client_auth`.
    fn client(&self, common_name: &str, uris: &[&str]) -> (rcgen::Certificate, rcgen::KeyPair) {
        use rcgen::{CertificateParams, DnType, ExtendedKeyUsagePurpose, KeyPair, SanType};
        let key = KeyPair::generate().expect("a client key");
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("client params");
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params.subject_alt_names = uris
            .iter()
            .map(|u| SanType::URI((*u).try_into().expect("a URI")))
            .collect();
        params
            .extended_key_usages
            .push(ExtendedKeyUsagePurpose::ClientAuth);
        let cert = params
            .signed_by(&key, &self.ca, &self.ca_key)
            .expect("a client certificate");
        (cert, key)
    }

    /// A client that trusts the CA, speaking `versions`, and presenting
    /// `client`'s certificate and key when given.
    fn client_config(
        &self,
        client: Option<&(rcgen::Certificate, rcgen::KeyPair)>,
        versions: &[&'static rustls::SupportedProtocolVersion],
    ) -> Arc<rustls::ClientConfig> {
        use rustls::pki_types::PrivateKeyDer;
        let mut roots = rustls::RootCertStore::empty();
        roots.add(self.ca.der().clone()).expect("the CA");
        let builder = rustls::ClientConfig::builder_with_provider(latticedb::tls::provider())
            .with_protocol_versions(versions)
            .expect("the versions");
        let config = match client {
            Some((cert, key)) => builder
                .with_root_certificates(roots)
                .with_client_auth_cert(
                    vec![cert.der().clone()],
                    PrivateKeyDer::Pkcs8(key.serialize_der().into()),
                )
                .expect("client auth"),
            None => builder.with_root_certificates(roots).with_no_client_auth(),
        };
        Arc::new(config)
    }

    /// The three files of §10, written under `dir`: the paths of the
    /// certificate, the key and the CA, PEM.
    fn write(&self, dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let write = |name: &str, text: String| {
            let path = dir.join(name);
            std::fs::write(&path, text).expect("write a PEM file");
            path
        };
        (
            write("server-cert.pem", self.server.pem()),
            write("server-key.pem", self.server_key.serialize_pem()),
            write("client-ca.pem", self.ca.pem()),
        )
    }
}

/// A TLS client's handshake up to AUTH (§12.25): HELLO asking for STARTTLS
/// → PARAMS → STARTTLS → the TLS handshake — the client crate's steps.
/// PARAMS must grant `caps` and STARTTLS. Returns the connection and PARAMS.
fn tls_conn(
    addr: SocketAddr,
    config: Arc<rustls::ClientConfig>,
    caps: u64,
) -> (Conn, TlvMap) {
    let mut conn = Conn::tcp(addr);
    let params = hello(&mut conn, caps | STARTTLS_CAP, 64 * 1024);
    assert_eq!(
        params.get_u64(CAPABILITIES),
        Some(caps | STARTTLS_CAP),
        "the host grants STARTTLS and what was asked"
    );
    lattice_client::handshake::start_tls(&mut conn, &client_tls(config), BUDGET)
        .expect("STARTTLS");
    (conn, params)
}

/// The same, then SCRAM over the TLS connection: an established session.
fn tls_session(
    addr: SocketAddr,
    config: Arc<rustls::ClientConfig>,
    user: &str,
    password: &str,
    expected_id: u64,
) -> Session {
    let (conn, _) = tls_conn(addr, config, PIPELINE | WATCH);
    match scram_after_hello(conn, user, password, None, expected_id) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("a fresh connection: {}", describe(&error)),
    }
}

/// A PROXY v2 header for a TCP connection from `src` to `dst` — the 12-byte
/// signature, the v2 command, INET/STREAM, both addresses and ports.
fn proxy_v2(src: [u8; 4], sport: u16, dst: [u8; 4], dport: u16) -> Vec<u8> {
    let mut out = lattice_wire::handshake::PROXY_V2_SIGNATURE.to_vec();
    out.extend_from_slice(&[0x21, 0x11, 0x00, 12]);
    out.extend_from_slice(&src);
    out.extend_from_slice(&dst);
    out.extend_from_slice(&sport.to_be_bytes());
    out.extend_from_slice(&dport.to_be_bytes());
    out
}

/// Every EVENT of one watch on the connection, grouped by unit: the unit's
/// epoch and its events `(kind, node, transition)`, sorted.
/// One event as the tests compare them: kind, node, transition.
type Event = (u8, u32, Option<String>);

/// Units by epoch: the epoch and its events, sorted.
type Units = Vec<(u64, Vec<Event>)>;

fn unit_events(session: &mut Session, watch: u64) -> Units {
    units_of(session.drain(), watch)
}

/// The units of one watch among events, by epoch.
fn units_of(events: Vec<TlvMap>, watch: u64) -> Units {
    let mut units: BTreeMap<u64, Vec<Event>> = BTreeMap::new();
    for e in events {
        if e.get_u64(WATCH_ID) != Some(watch) {
            continue;
        }
        let epoch = e.get_u64(EVENT_EPOCH).expect("epoch");
        let event = (
            e.get(EVENT_KIND)
                .and_then(|b| b.first().copied())
                .expect("kind"),
            get_u32(&e, EVENT_NODE).expect("node"),
            e.get_str(EVENT_TRANSITION).map(str::to_string),
        );
        units.entry(epoch).or_default().push(event);
    }
    units
        .into_iter()
        .map(|(epoch, mut events)| {
            events.sort();
            (epoch, events)
        })
        .collect()
}

/// A crashed connection must be seen ending by the server before anyone
/// acts on its session.
fn settle() {
    std::thread::sleep(Duration::from_millis(50));
}

// -- a Host of several databases; the wakeup; the clock's call (T-319) ---------------

/// Open a fixture's database for the listener.
fn opened(fx: &Fixture) -> Kernel {
    Kernel::open(&fx.dir, fx.options.clone())
        .expect("open the fixture database")
        .0
}

/// HELLO naming a database, PARAMS, AUTH (`uds_peer`), READY — the client
/// crate's steps.
fn connect_key(fx: &Fixture, database: &str, expected_id: u64) -> Session {
    let mut conn = Conn::uds(&fx.sock);
    let params = hello_named(&mut conn, database, PIPELINE | WATCH, 64 * 1024);
    assert_eq!(get_u32(&params, PROTOCOL_VERSION), Some(WIRE_PROTOCOL_VERSION));
    let ready = auth_peer(&mut conn).unwrap_or_else(|e| panic!("READY: {e}"));
    Session::from_ready(conn, &ready, expected_id)
}

fn hello_db(conn: &mut Conn, database: &str) {
    let map = tlv(&[
        (REQUEST_ID, u64le(1)),
        (DATABASE, database.as_bytes().to_vec()),
        (PROTOCOL_VERSION, u32le(WIRE_PROTOCOL_VERSION)),
        (CAPABILITIES, u64le(PIPELINE | WATCH)),
        (MAX_FRAME, u64le(64 * 1024)),
    ]);
    conn.send(FrameType::Hello, &map);
}
