use common::{key, options, subject, test_dir};

use lattice_core::ids::NodeId;

use lattice_core::value::Value;

use lattice_schema::entities::*;

use lattice_schema::txn::SchemaOp;


use lattice_tx::{Command, Kernel, codes};

use lattice_wire::auth::{AuthEngine, AuthMethod, PolicyRule, PolicyTable, TlsState};

use lattice_wire::commands::tags as w;

use lattice_wire::frame::{Frame, FrameType};

use lattice_wire::handshake::WIRE_PROTOCOL_VERSION;

use lattice_wire::tlv::TlvMap;

use latticedb::serve::{ServeHandle, ServeOptions, serve};

use std::collections::BTreeMap;

use std::io::{ErrorKind, Read, Write};

use std::net::{SocketAddr, TcpStream};

use std::os::unix::net::UnixStream;

use std::path::{Path, PathBuf};

use std::sync::Arc;

use std::time::Duration;

// -- the wire contract, as the specs number it ----------------------------------

const REQUEST_ID: u16 = 0x0001;

const DATABASE: u16 = 0x0002;

const PROTOCOL_VERSION: u16 = 0x0010;

const CAPABILITIES: u16 = 0x0011;

const MAX_FRAME: u16 = 0x0012;

const CREDIT: u16 = 0x0020;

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
    grant(&mut kernel, "all_scopes", "alice");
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

fn rule(listener: &str, method: AuthMethod, tls: TlsState) -> PolicyRule {
    PolicyRule {
        listener: listener.into(),
        database: "db".into(),
        subject_pattern: "*".into(),
        source: "any".into(),
        tls_state: tls,
        method,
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
        },
    )
    .expect("listener")
}

// -- a wire client ---------------------------------------------------------------

enum Conn {
    Uds(UnixStream),
    Tcp(TcpStream),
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

    fn tcp(addr: SocketAddr) -> Self {
        Self::Tcp(TcpStream::connect(addr).expect("connect tcp"))
    }

    fn timeout(&self, d: Option<Duration>) {
        match self {
            Conn::Uds(s) => s.set_read_timeout(d).expect("timeout"),
            Conn::Tcp(s) => s.set_read_timeout(d).expect("timeout"),
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        let written = match self {
            Conn::Uds(s) => s.write_all(bytes),
            Conn::Tcp(s) => s.write_all(bytes),
        };
        written.expect("write");
    }

    fn read(&mut self, buf: &mut [u8]) -> ReadOutcome {
        let mut filled = 0;
        while filled < buf.len() {
            let got = match self {
                Conn::Uds(s) => s.read(&mut buf[filled..]),
                Conn::Tcp(s) => s.read(&mut buf[filled..]),
            };
            match got {
                Ok(0) => return ReadOutcome::Eof,
                Ok(n) => filled += n,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    return ReadOutcome::Idle;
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
            Got::Eof => None,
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
        Self {
            conn,
            session_id: expected_id,
            secret: secret.to_vec(),
            token,
            next: 1,
            early: Vec::new(),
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
    /// the reply are kept in `early`.
    fn request(&mut self, ft: FrameType, mut map: TlvMap) -> Frame {
        map.put_u64(REQUEST_ID, self.next);
        self.next += 1;
        self.conn.send(ft, &map);
        loop {
            let f = self.conn.recv().expect("a reply");
            if f.frame_type == FrameType::Event {
                self.early.push(decode(&f));
                continue;
            }
            return f;
        }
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

fn hello(conn: &mut Conn, caps: u64, client_max_frame: u64) -> TlvMap {
    let map = tlv(&[
        (REQUEST_ID, u64le(1)),
        (DATABASE, b"db".to_vec()),
        (PROTOCOL_VERSION, u32le(WIRE_PROTOCOL_VERSION)),
        (CAPABILITIES, u64le(caps)),
        (MAX_FRAME, u64le(client_max_frame)),
    ]);
    conn.send(FrameType::Hello, &map);
    let params = conn.recv().expect("PARAMS");
    assert_eq!(params.frame_type, FrameType::Params);
    decode(&params)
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
/// Every EVENT already waiting on the connection — no renewal.
fn raw_events(conn: &mut Conn) -> Vec<TlvMap> {
    let mut out = Vec::new();
    while let Some(f) = conn.recv_within(Duration::from_millis(200)) {
        assert_eq!(f.frame_type, FrameType::Event, "{}", describe(&f));
        out.push(decode(&f));
    }
    out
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
struct ScramClient {
    username: String,
    password: String,
    client_first_bare: String,
    gs2: String,
    cnonce: String,
}

impl ScramClient {
    fn new(username: &str, password: &str) -> Self {
        Self {
            username: username.into(),
            password: password.into(),
            client_first_bare: String::new(),
            gs2: "n,,".into(),
            cnonce: test_nonce(18),
        }
    }

    fn client_first(&mut self) -> String {
        self.client_first_bare = format!("n={},r={}", self.username, self.cnonce);
        format!("{}{}", self.gs2, self.client_first_bare)
    }

    fn client_final(&self, server_first: &str) -> String {
        use lattice_wire::crypto::{base64_encode, hmac_sha256, pbkdf2_hmac_sha256, sha256};
        let mut salt = Vec::new();
        let mut iterations = 0u32;
        for part in server_first.split(',') {
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            match k {
                "s" => salt = lattice_wire::crypto::base64_decode(v).expect("salt b64"),
                "i" => iterations = v.parse().expect("iterations"),
                _ => {}
            }
        }
        let full_r = server_first
            .split_once("r=")
            .map(|(_, v)| v.split(',').next().expect("r value").to_string())
            .expect("r field");
        let without_proof = format!("c={},r={}", base64_encode(self.gs2.as_bytes()), full_r);
        let salted = pbkdf2_hmac_sha256(self.password.as_bytes(), &salt, iterations, 32);
        let client_key = hmac_sha256(&salted, b"Client Key");
        let stored_key = sha256(&client_key);
        let auth_message = format!(
            "{},{},{}",
            self.client_first_bare, server_first, without_proof
        );
        let client_signature = hmac_sha256(&stored_key, auth_message.as_bytes());
        let mut proof = [0u8; 32];
        for (i, p) in proof.iter_mut().enumerate() {
            *p = client_key[i] ^ client_signature[i];
        }
        format!("{without_proof},p={}", base64_encode(&proof))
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
    if let Some(token) = offered {
        conn.send(
            FrameType::Resume,
            &tlv(&[(REQUEST_ID, u64le(2)), (RESUME_TOKEN, token.to_vec())]),
        );
    }
    let mut client = ScramClient::new(user, password);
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
