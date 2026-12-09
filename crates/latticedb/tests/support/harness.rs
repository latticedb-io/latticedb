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

use lattice_wire::arrow::{ArrowFrame, read_stream};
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

const REQUEST_ID: u16 = 0x0001;

const DATABASE: u16 = 0x0002;

const PROTOCOL_VERSION: u16 = 0x0010;

const CAPABILITIES: u16 = 0x0011;

const MAX_FRAME: u16 = 0x0012;

const CREDIT: u16 = 0x0020;
const CREDIT_BYTES: u16 = 0x0023;

const SESSION_SECRET: u16 = 0x0021;

const NONCE: u16 = 0x0030;

const ERROR_CODE: u16 = 0x0003;

const ERROR_HINT: u16 = 0x0004;

const ERROR_DETAIL: u16 = 0x0005;

const SESSION_ID: u16 = 0x0024;

const AUTH_METHOD: u16 = 0x0080;

const AUTH_STEP: u16 = 0x0081;

const AUTH_DATA: u16 = 0x0082;

const NODE: u16 = 0x0090;

const FIRST_LSN: u16 = 0x0092;

const LAST_LSN: u16 = 0x0093;

const WATCH_ID: u16 = 0x0070;

const CURRENT_EPOCH: u16 = 0x0071;

/// WATCH_SUB: the epoch the client has seen.
const MIN_EPOCH: u16 = 0x0074;

const EVENT_EPOCH: u16 = 0x0075;

const EVENT_KIND: u16 = 0x0076;

const EVENT_NODE: u16 = 0x0077;

const EVENT_TRANSITION: u16 = 0x0079;

const KINDS: u16 = 0x0073;

const RESUME_TOKEN: u16 = 0x0022;

const ROLE: u16 = 0x00A0;

const GRANT_SUBJECT: u16 = 0x00A1;

const GRANT_TARGET: u16 = 0x00A2;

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

const RESUME_TTL: u16 = 0x0006;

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
    dir: PathBuf,
    sock: PathBuf,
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
    let mut kernel = Kernel::create(&dir, 1, options.clone()).expect("create database");
    install_fixture(&mut kernel);
    Fixture {
        dir,
        sock: test_dir(name).join("host.sock"),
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
        },
    )
}

// -- a wire client ---------------------------------------------------------------

enum Conn {
    Uds(UnixStream),
    Tcp(TcpStream),
    /// A TCP connection under TLS, the test client's side (§12.25).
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

enum ReadOutcome {
    Filled,
    Eof,
    Idle,
}

impl Conn {
    fn uds(path: &Path) -> Self {
        Self::Uds(UnixStream::connect(path).expect("connect uds"))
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
        Self::Tcp(stream)
    }

    /// A TCP client as §5 asks every client to be (DEC-36): no Nagle — a
    /// request and the frame behind it are not held apart.
    fn tcp(addr: SocketAddr) -> Self {
        let stream = TcpStream::connect(addr).expect("connect tcp");
        stream.set_nodelay(true).expect("TCP_NODELAY");
        Self::Tcp(stream)
    }

    fn timeout(&self, d: Option<Duration>) {
        match self {
            Conn::Uds(s) => s.set_read_timeout(d).expect("timeout"),
            Conn::Tcp(s) => s.set_read_timeout(d).expect("timeout"),
            Conn::Tls(s) => s.stream.sock.sock.set_read_timeout(d).expect("timeout"),
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        let written = match self {
            Conn::Uds(s) => s.write_all(bytes),
            Conn::Tcp(s) => s.write_all(bytes),
            Conn::Tls(s) => s.write_frame(bytes),
        };
        written.expect("write");
    }

    /// STARTTLS as a test client does it (§12.25): the handshake follows
    /// the frame, trusting `config`'s roots and presenting what it carries.
    fn start_tls(self, config: Arc<rustls::ClientConfig>) -> Self {
        let Conn::Tcp(sock) = self else {
            panic!("STARTTLS on a connection that is not TCP");
        };
        let name = "localhost".try_into().expect("a server name");
        let conn = rustls::ClientConnection::new(config, name).expect("a TLS client");
        let mut stream = rustls::StreamOwned::new(
            conn,
            Tap {
                sock,
                written: Arc::new(std::sync::Mutex::new(Vec::new())),
            },
        );
        stream
            .conn
            .complete_io(&mut stream.sock)
            .expect("the TLS handshake");
        Self::Tls(Box::new(TlsClient { stream }))
    }

    /// STARTTLS as a test client does it, refusing a handshake the server
    /// does not complete: the error, and the connection is gone.
    fn try_start_tls(self, config: Arc<rustls::ClientConfig>) -> Result<Self, String> {
        let Conn::Tcp(sock) = self else {
            return Err("STARTTLS on a connection that is not TCP".into());
        };
        let name = "localhost".try_into().expect("a server name");
        let conn = rustls::ClientConnection::new(config, name).expect("a TLS client");
        let mut stream = rustls::StreamOwned::new(
            conn,
            Tap {
                sock,
                written: Arc::new(std::sync::Mutex::new(Vec::new())),
            },
        );
        stream
            .conn
            .complete_io(&mut stream.sock)
            .map_err(|e| e.to_string())?;
        Ok(Self::Tls(Box::new(TlsClient { stream })))
    }

    /// The negotiated TLS version of a connection under TLS.
    fn tls_version(&self) -> rustls::ProtocolVersion {
        let Conn::Tls(s) = self else {
            panic!("not a TLS connection");
        };
        s.stream.conn.protocol_version().expect("a negotiated version")
    }

    /// Whether a TLS connection ended with the peer's close_notify: `None`
    /// on a connection that is not under TLS or has not ended.
    fn ends_with_close_notify(&mut self) -> Option<bool> {
        let Conn::Tls(s) = self else {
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
        let Conn::Tls(s) = self else {
            panic!("not a TLS connection");
        };
        s.stream.sock.written.lock().map(|w| w.clone()).expect("the tap")
    }

    fn read(&mut self, buf: &mut [u8]) -> ReadOutcome {
        let mut filled = 0;
        while filled < buf.len() {
            let got = match self {
                Conn::Uds(s) => s.read(&mut buf[filled..]),
                Conn::Tcp(s) => s.read(&mut buf[filled..]),
                // A TLS connection that errored — the server's fatal
                // alert, a missing close_notify — is over.
                Conn::Tls(s) => s.stream.read(&mut buf[filled..]).map_err(|e| {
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
        let got = match self {
            Conn::Uds(s) => s.read(&mut byte),
            Conn::Tcp(s) => s.read(&mut byte),
            Conn::Tls(s) => s.stream.read(&mut byte),
        };
        matches!(got, Ok(0))
    }

    /// Write, and say whether the socket took it — a write after the peer
    /// closed is refused by the socket, which `write` would panic on.
    fn try_write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self {
            Conn::Uds(s) => s.write_all(bytes),
            Conn::Tcp(s) => s.write_all(bytes),
            Conn::Tls(s) => s.stream.write_all(bytes),
        }
    }

    /// Write to the socket under the framing, and say whether it took the
    /// bytes: under TLS the bytes go out as they are, not as records — a
    /// fault close reads and discards them without decrypting (DEC-51).
    fn try_write_socket(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self {
            Conn::Uds(s) => s.write_all(bytes),
            Conn::Tcp(s) => s.write_all(bytes),
            Conn::Tls(s) => s.stream.sock.write_all(bytes),
        }
    }

    /// Does the connection end (EOF) within `within`?
    fn closes_within(&mut self, within: Duration) -> bool {
        self.timeout(Some(within));
        let mut byte = [0u8; 1];
        matches!(self.read(&mut byte), ReadOutcome::Eof)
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

/// One established session: `request` sends a frame with the next
/// request_id and reads the next frame.
struct Session {
    conn: Conn,
    session_id: u64,
    secret: Vec<u8>,
    /// Empty unless the session negotiated RESUME.
    token: Vec<u8>,
    next: u64,
    /// EVENT frames that came ahead of a reply: the server pushes events
    /// the moment the kernel commits them, not at the client's next request.
    early: Vec<TlvMap>,
    /// NOTICE frames that came ahead of a reply (§6): the watch, and what
    /// happened to it — 1 paused, 2 resumed.
    notices: Vec<(u64, u16)>,
    /// The frames the server may still send under the client's grant, and
    /// the level under which the client renews (§6: "renews on consumption").
    credit: u32,
    credit_floor: u32,
    /// Whether the client renews by itself; a test that pins the window
    /// exactly turns it off and renews by hand.
    auto_renew: bool,
}

impl Session {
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
        auth(&mut conn, "uds_peer", 1, "");
        let ready = conn.recv().expect("READY");
        assert_eq!(ready.frame_type, FrameType::Ready);
        let r = decode(&ready);
        assert!(r.get_u64(SESSION_ID).is_some(), "a session id");
        Self {
            session_id: 0,
            conn,
            secret: r.get(SESSION_SECRET).unwrap_or(&[]).to_vec(),
            token: r.get(RESUME_TOKEN).unwrap_or(&[]).to_vec(),
            next: 1,
            early: Vec::new(),
            notices: Vec::new(),
            credit: granted_credit(&r),
            credit_floor: granted_credit(&r) / 2,
            auto_renew: true,
        }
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
        auth(&mut conn, "uds_peer", 1, "");
        let ready = conn.recv().expect("READY");
        assert_eq!(ready.frame_type, FrameType::Ready);
        Self::from_ready(conn, &decode(&ready), expected_id)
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
        let credit = granted_credit(r);
        Self {
            conn,
            session_id: expected_id,
            secret: secret.to_vec(),
            token,
            next: 1,
            early: Vec::new(),
            notices: Vec::new(),
            credit,
            credit_floor: credit / 2,
            auto_renew: true,
        }
    }

    /// End the connection without BYE — a crash, as the server sees it —
    /// and hand back the token the session was resumable by.
    fn crash(self) -> Vec<u8> {
        self.token
    }

    /// Every EVENT waiting for this session: those kept from ahead of a
    /// reply, then those already on the connection — no renewal.
    fn events(&mut self) -> Vec<TlvMap> {
        let mut events = std::mem::take(&mut self.early);
        events.extend(raw_events(&mut self.conn));
        events
    }

    /// PING and read until its PONG: every frame before it is an EVENT.
    fn ping_until_pong(&mut self) -> Vec<TlvMap> {
        let id = self.send(FrameType::Ping, tlv(&[(NONCE, u64le(7))]));
        let mut events = Vec::new();
        loop {
            let f = self.conn.recv().expect("a frame");
            if f.frame_type == FrameType::Pong && decode(&f).get_u64(REQUEST_ID) == Some(id) {
                return events;
            }
            if f.frame_type == FrameType::Notice {
                self.notices.push(notice_of(&f));
                continue;
            }
            assert_eq!(f.frame_type, FrameType::Event, "{}", describe(&f));
            events.push(decode(&f));
        }
    }

    /// Renew the credit like a consuming client must (§6, §12.21), then
    /// settle: the PONG of a PING sent after the WINDOW_UPDATE comes after
    /// everything the renewal released, so no frame of it leaks past here.
    fn settle(&mut self) -> Vec<TlvMap> {
        self.conn.send(
            FrameType::WindowUpdate,
            &tlv(&[(REQUEST_ID, u64le(0)), (CREDIT, u32le(64))]),
        );
        self.ping_until_pong()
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
    /// renews its credit as it reads (§6): every [`RENEW_EVERY`] replies.
    fn request(&mut self, ft: FrameType, mut map: TlvMap) -> Frame {
        map.put_u64(REQUEST_ID, self.next);
        self.next += 1;
        self.conn.send(ft, &map);
        self.reply_of()
    }

    /// Frames until this session's next reply, EVENT and NOTICE frames kept.
    fn reply_of(&mut self) -> Frame {
        loop {
            let f = self.conn.recv().expect("a reply");
            self.consumed();
            match f.frame_type {
                FrameType::Event => {
                    self.early.push(decode(&f));
                }
                FrameType::Notice => self.notices.push(notice_of(&f)),
                // The server's keepalive (§5): answered with its nonce, and
                // the reply waited on.
                FrameType::Ping => {
                    let mut pong = TlvMap::new();
                    pong.put_u64(REQUEST_ID, 0);
                    pong.put_u64(NONCE, decode(&f).get_u64(NONCE).unwrap_or(0));
                    self.conn.send(FrameType::Pong, &pong);
                }
                _ => return f,
            }
        }
    }

    /// A frame read is a frame of the grant spent: under the floor, the
    /// client renews before the next one.
    fn consumed(&mut self) {
        self.credit = self.credit.saturating_sub(1);
        if self.auto_renew && self.credit <= self.credit_floor {
            self.renew();
            self.credit += 64;
        }
    }

    /// A credit renewal: frames and bytes, as §6's window has both.
    fn renew(&mut self) {
        self.conn.send(
            FrameType::WindowUpdate,
            &tlv(&[
                (REQUEST_ID, u64le(0)),
                (CREDIT, u32le(64)),
                (CREDIT_BYTES, u64le(1 << 20)),
            ]),
        );
    }

    /// Send now, read later (pipelining).
    fn send(&mut self, ft: FrameType, mut map: TlvMap) -> u64 {
        map.put_u64(REQUEST_ID, self.next);
        let id = self.next;
        self.next += 1;
        self.conn.send(ft, &map);
        id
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
        let mut map = TlvMap::new();
        map.put_u64(REQUEST_ID, self.next);
        let mut conn = self.conn;
        conn.send(FrameType::Bye, &map);
    }
}

/// HELLO and PARAMS are the client crate's (T-514): the harness speaks on
/// `Conn`, the crate runs the handshake.
fn hello(conn: &mut Conn, caps: u64, client_max_frame: u64) -> TlvMap {
    lattice_client::handshake::hello(
        conn,
        "db",
        caps,
        client_max_frame,
        Duration::from_secs(10),
    )
    .unwrap_or_else(|e| panic!("PARAMS: {e}"))
    .raw
}

/// The harness's connection is a transport the client crate speaks on
/// (T-514): what it reads and writes, and STARTTLS in place.
impl lattice_client::Transport for Conn {
    fn send(
        &mut self,
        bytes: &[u8],
        _budget: Duration,
    ) -> Result<(), lattice_client::ClientError> {
        let sent = match self {
            Conn::Uds(s) => std::io::Write::write_all(s, bytes),
            Conn::Tcp(s) => std::io::Write::write_all(s, bytes),
            Conn::Tls(s) => std::io::Write::write_all(&mut s.stream, bytes),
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
            ReadOutcome::Filled => Ok(()),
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
        let Conn::Tcp(sock) = self else {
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
        let name = "localhost".try_into().expect("a server name");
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
        *self = Conn::Tls(Box::new(TlsClient { stream }));
        Ok(())
    }
}

fn auth(conn: &mut Conn, method: &str, step: u8, data: &str) {
    let map = tlv(&[
        (REQUEST_ID, u64le(2)),
        (AUTH_METHOD, method.as_bytes().to_vec()),
        (AUTH_STEP, vec![step]),
        (AUTH_DATA, data.as_bytes().to_vec()),
    ]);
    conn.send(FrameType::Auth, &map);
}

/// The ERROR's code, hint and detail — the frame must be an ERROR.
fn error_of(frame: &Frame) -> (u16, String, String) {
    assert_eq!(frame.frame_type, FrameType::Error, "{}", describe(frame));
    let t = decode(frame);
    let code = t
        .get(ERROR_CODE)
        .and_then(|b| <[u8; 2]>::try_from(b).ok())
        .map(u16::from_le_bytes)
        .expect("code");
    (
        code,
        t.get_str(ERROR_HINT).unwrap_or("").to_string(),
        t.get_str(ERROR_DETAIL).unwrap_or("").to_string(),
    )
}

/// The frames a READY grants (§6): the client's window.
fn granted_credit(ready: &TlvMap) -> u32 {
    ready
        .get(CREDIT)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map(u32::from_le_bytes)
        .expect("the credit READY grants")
}

/// What a NOTICE says: the watch, and what happened to it.
fn notice_of(frame: &Frame) -> (u64, u16) {
    assert_eq!(frame.frame_type, FrameType::Notice, "{}", describe(frame));
    let t = decode(frame);
    let what = t
        .get(0x0170)
        .and_then(|b| <[u8; 2]>::try_from(b).ok())
        .map(u16::from_le_bytes)
        .expect("a notice kind");
    (t.get_u64(0x0171).expect("a watch id"), what)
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
    get_u32(&decode(frame), NODE).expect("node id in the ACK")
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
        auth(&mut conn, "uds_peer", 1, "");
        match conn.recv() {
            Some(f) if f.frame_type == FrameType::Ready => {
                return Session::from_ready(conn, &decode(&f), expected_id);
            }
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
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
                    .get(0x0170)
                    .and_then(|b| <[u8; 2]>::try_from(b).ok())
                    .map(u16::from_le_bytes)
                    .expect("a notice kind");
                notices.push((t.get_u64(0x0171).expect("a watch id"), what));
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

    fn client_final(&mut self, server_first: &str) -> String {
        self.0
            .client_final(server_first)
            .expect("the client-final")
    }
}

/// One SCRAM exchange on a connection that sent its HELLO; returns the
/// frames the server sent after the first AUTH: the server-first (when
/// there is one), then the server-final and READY, or an ERROR.
fn scram(conn: &mut Conn, client: &mut ScramClient) -> Vec<Frame> {
    let map = tlv(&[
        (REQUEST_ID, u64le(2)),
        (AUTH_METHOD, b"scram_sha_256".to_vec()),
        (AUTH_STEP, vec![1]),
        (AUTH_DATA, client.client_first().into_bytes()),
    ]);
    conn.send(FrameType::Auth, &map);
    let mut out = Vec::new();
    loop {
        let f = conn.recv().expect("an AUTH step, READY or ERROR");
        let last = f.frame_type != FrameType::Auth;
        out.push(f);
        if out.len() == 1 && !last {
            // The server-first: answer it with the client-final.
            let server_first = decode(&out[0])
                .get_str(AUTH_DATA)
                .expect("server-first")
                .to_string();
            let map = tlv(&[
                (REQUEST_ID, u64le(3)),
                (AUTH_METHOD, b"scram_sha_256".to_vec()),
                (AUTH_STEP, vec![2]),
                (AUTH_DATA, client.client_final(&server_first).into_bytes()),
            ]);
            conn.send(FrameType::Auth, &map);
        }
        if last {
            break;
        }
    }
    out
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
    conn.send(
        FrameType::Resume,
        &tlv(&[(REQUEST_ID, u64le(2)), (RESUME_TOKEN, token.to_vec())]),
    );
    auth(&mut conn, "uds_peer", 1, "");
    finish_reconnect(conn, expected_id)
}

fn finish_reconnect(mut conn: Conn, expected_id: u64) -> Reconnect {
    let first = conn.recv().expect("READY, or RESUME_EXPIRED then READY");
    if first.frame_type == FrameType::Ready {
        return Reconnect::Attached(Session::from_ready(conn, &decode(&first), expected_id));
    }
    let (code, hint, _) = error_of(&first);
    assert_eq!(code, codes::RESUME_EXPIRED, "{hint}");
    let ready = conn.recv().expect("a fresh READY follows RESUME_EXPIRED");
    assert_eq!(ready.frame_type, FrameType::Ready);
    Reconnect::Expired {
        error: first,
        fresh: Session::from_ready(conn, &decode(&ready), expected_id),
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
    let mut conn = conn;
    let mut client = client;
    if let Some(token) = offered {
        conn.send(
            FrameType::Resume,
            &tlv(&[(REQUEST_ID, u64le(2)), (RESUME_TOKEN, token.to_vec())]),
        );
    }
    let mut frames = scram(&mut conn, &mut client);
    let last = frames.pop().expect("READY or ERROR");
    match last.frame_type {
        FrameType::Ready => {
            Reconnect::Attached(Session::from_ready(conn, &decode(&last), expected_id))
        }
        FrameType::Error => {
            let ready = conn.recv().expect("a fresh READY follows RESUME_EXPIRED");
            assert_eq!(ready.frame_type, FrameType::Ready);
            Reconnect::Expired {
                error: last,
                fresh: Session::from_ready(conn, &decode(&ready), expected_id),
            }
        }
        other => panic!("after AUTH: {other:?}"),
    }
}

// -- reads (SPEC-02 §8, §12.13, §12.32) -------------------------------------------

/// The read plane's tags a client names.
const OPS: u16 = 0x0120;
const R_AT_EPOCH: u16 = 0x0060;
const R_CURSOR: u16 = 0x0061;
const R_GRAPH: u16 = 0x0062;
const R_SUBTREE: u16 = 0x0063;
const R_NODE: u16 = 0x0064;
const R_ATTR: u16 = 0x0065;
const R_INDEX: u16 = 0x0068;
const R_K_FROM: u16 = 0x006E;
const R_K_TO: u16 = 0x006F;
const C_WINDOW_ROWS: u16 = 0x0140;
const C_WINDOW_BYTES: u16 = 0x0141;
const C_BUDGET_ROWS: u16 = 0x0142;
const C_BUDGET_BYTES: u16 = 0x0143;
const C_KERNEL: u16 = 0x0144;
const C_KERNEL_K: u16 = 0x0145;
const C_KERNEL_FN: u16 = 0x0147;
const A_EPOCH: u16 = 0x0110;
const A_REMAINING: u16 = 0x0111;
const A_MORE: u16 = 0x0112;
const X_ENTRY: u16 = 0x0152;
const X_KIND: u16 = 0x0153;
const X_TRANSITION: u16 = 0x0154;
const X_DETAIL: u16 = 0x0155;
const X_LSN: u16 = 0x0156;
const X_AUTHOR: u16 = 0x0157;
const N_SCALARS: u16 = 0x00B0;
const N_VECTORS: u16 = 0x00B1;
const N_VALUE: u16 = 0x00B4;
const N_COUNT: u16 = 0x00B5;
const N_HEAD: u16 = 0x00B8;
const N_TAIL: u16 = 0x00B9;
const N_K: u16 = 0x00BA;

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

/// One `DATA_ARROW` frame apart.
fn arrow_of(frame: &Frame) -> (TlvMap, Vec<Vec<RecordBatch>>) {
    assert_eq!(frame.frame_type, FrameType::DataArrow, "{}", describe(frame));
    let (header, streams) = ArrowFrame::decode(&frame.payload).expect("the frame");
    let batches = streams
        .iter()
        .map(|s| read_stream(s).expect("the record batches"))
        .collect();
    (header, batches)
}

impl Session {
    /// One read, read to its single answer.
    fn read(&mut self, ft: FrameType, mut map: TlvMap) -> Answer {
        map.put_u64(REQUEST_ID, self.next);
        let id = self.next;
        self.next += 1;
        self.conn.send(ft, &map);
        loop {
            let f = self.conn.recv().expect("an answer");
            match f.frame_type {
                FrameType::Event => self.early.push(decode(&f)),
                FrameType::Notice => self.notices.push(notice_of(&f)),
                FrameType::Ack => {
                    assert_eq!(decode(&f).get_u64(REQUEST_ID), Some(id), "{}", describe(&f));
                    return Answer::Ack(decode(&f));
                }
                FrameType::DataArrow => {
                    let (header, batches) = arrow_of(&f);
                    assert_eq!(header.get_u64(REQUEST_ID), Some(id), "{}", describe(&f));
                    return Answer::Arrow(header, batches);
                }
                FrameType::Error => return Answer::Refused(f),
                other => panic!("{} to a read", describe(&Frame::new(other, Vec::new()))),
            }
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
            let f = self.conn.recv().expect("a page");
            self.consumed();
            match f.frame_type {
                FrameType::Event => self.early.push(decode(&f)),
                FrameType::Notice => self.notices.push(notice_of(&f)),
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
/// → PARAMS → STARTTLS → the TLS handshake. PARAMS must grant `caps` and
/// STARTTLS. Returns the connection and PARAMS.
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
    conn.send(FrameType::StartTls, &tlv(&[]));
    (conn.start_tls(config), params)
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

/// HELLO naming a database, PARAMS, AUTH (`uds_peer`), READY.
fn connect_key(fx: &Fixture, database: &str, expected_id: u64) -> Session {
    let mut conn = Conn::uds(&fx.sock);
    hello_db(&mut conn, database);
    let params = conn.recv().expect("PARAMS");
    assert_eq!(params.frame_type, FrameType::Params);
    auth(&mut conn, "uds_peer", 1, "");
    let ready = conn.recv().expect("READY");
    assert_eq!(ready.frame_type, FrameType::Ready);
    Session::from_ready(conn, &decode(&ready), expected_id)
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
