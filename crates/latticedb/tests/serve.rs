//! T-319, the listener's first slice (SPEC-02 §1–§6, §9; §12.19–12.21) over
//! real UDS and TCP sockets against the assembled kernel. Every test drives
//! a real Host listener, reads real frames, and asserts the database's state
//! through the kernel the listener hands back. The tag numbers are written
//! here as literals on purpose: the tests pin the wire contract independently
//! of the listener's own constants.

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

use common::{key, options, subject, test_dir};
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_schema::entities::*;
use lattice_schema::txn::SchemaOp;
use lattice_tx::Reply;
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
use std::time::{Duration, Instant};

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
            clock: Arc::new(std::sync::atomic::AtomicU64::new(1_000)),
        }
    }
}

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
            queue_bound: 64,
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

// -- the tests -------------------------------------------------------------------

/// WPT-1.1 (the UDS leg), WPT-10.1: HELLO → PARAMS → AUTH → READY with the
/// session id and the 32-byte secret; a CREATE_NODE is acknowledged with its
/// node id and the node is in the database the listener hands back; a
/// PARAMS clamps the frame size to what the client asked for.
#[test]
fn uds_hello_auth_ready_then_create_node_is_journaled() {
    let fx = database("uds-happy");
    let tune = Tune {
        max_frame: 16 * 1024,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = Session::connect_uds(&fx, &tune, 1);
    let node = node_of(&s.create("project", None));
    assert_eq!(node, 0, "the first node of a fresh database");
    assert_eq!(s.set_title(node, "P").frame_type, FrameType::Ack);
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(state_of(&kernel, node), "open");
    assert_eq!(
        cells(&kernel, node, "title"),
        vec![(0, Value::str("P").expect("value"))],
        "the provisional string codec writes the attribute"
    );
    assert!(!fx.sock.exists(), "the socket file goes with the listener");
}

/// WPT-2.1: a frame above the negotiated maximum is refused with
/// `FRAME_TOO_LARGE` without its body being read, and the listener serves
/// the next connection at once.
#[test]
fn an_oversized_frame_is_refused_without_its_body() {
    let fx = database("frame-too-large");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut conn = Conn::uds(&fx.sock);
    // HELLO announcing 64 KiB + 1 bytes — and nothing after the header.
    conn.write(&[0x01, 0x01, 0x00, 0x01, 0x00]);
    let err = conn
        .recv_within(Duration::from_millis(300))
        .expect("FRAME_TOO_LARGE comes without the body");
    let (code, hint, _) = error_of(&err);
    assert_eq!(code, codes::FRAME_TOO_LARGE);
    assert!(hint.contains("FRAME_TOO_LARGE"), "{hint}");
    assert!(conn.closes_within(Duration::from_secs(2)));
    let s = Session::connect_uds(&fx, &tune, 1);
    assert_eq!(s.session_id, 1, "the refused frame made no session");
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(nodes(&kernel), 0);
}

/// WPT-2.2: a truncated payload ends the connection; what was committed
/// before it stays the whole journal — nothing of the broken frame.
#[test]
fn a_truncated_payload_closes_the_stream_and_leaves_the_journal_intact() {
    let fx = database("truncated");
    let tune = Tune {
        keepalive_ms: 50,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let e0 = sub.get_u64(CURRENT_EPOCH).expect("current epoch");
    let node = node_of(&a.create("project", None));
    let mut conn = Conn::uds(&fx.sock);
    hello(&mut conn, PIPELINE, 64 * 1024);
    auth(&mut conn, "uds_peer", 1, "");
    assert_eq!(conn.recv().expect("READY").frame_type, FrameType::Ready);
    // A frame that announces 100 bytes and sends 10.
    conn.write(&[0x20, 100, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    assert!(conn.closes_within(Duration::from_secs(2)));
    let mut b = Session::connect_uds(&fx, &tune, 3);
    let sub = decode(&b.request(FrameType::WatchSub, TlvMap::new()));
    let e1 = sub.get_u64(CURRENT_EPOCH).expect("current epoch");
    assert!(e1 > e0, "the committed write moved the epoch: {e0} → {e1}");
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(kernel.last_lsn(), e1, "the broken frame committed nothing");
    assert_eq!(state_of(&kernel, node), "open");
}

/// WPT-3.2: a HELLO of another major version is refused with
/// `VERSION_MISMATCH` before any session exists; the next client's session
/// is the first.
#[test]
fn a_major_version_mismatch_creates_no_session() {
    let fx = database("version");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut conn = Conn::uds(&fx.sock);
    let map = tlv(&[
        (REQUEST_ID, u64le(7)),
        (DATABASE, b"db".to_vec()),
        (PROTOCOL_VERSION, u32le(2 << 16)),
        (CAPABILITIES, u64le(PIPELINE)),
    ]);
    conn.send(FrameType::Hello, &map);
    let err = conn.recv().expect("ERROR");
    let (code, _, _) = error_of(&err);
    assert_eq!(code, codes::VERSION_MISMATCH);
    assert_eq!(
        decode(&err).get_u64(REQUEST_ID),
        Some(7),
        "the error carries HELLO's request_id"
    );
    assert!(conn.closes_within(Duration::from_secs(2)));
    let s = Session::connect_uds(&fx, &tune, 1);
    assert_eq!(s.session_id, 1);
    handle.shutdown().expect("kernel back");
}

/// WPT-2.3 / WPT-5.1 (the pipelining leg): 100 frames written in one go are
/// answered in order, each reply with its own request_id; the valid ones are
/// all in the database, the invalid ones all refused by code.
#[test]
fn a_pipeline_of_mixed_commands_is_answered_in_order_with_its_request_ids() {
    let fx = database("pipeline");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = Session::connect_uds(&fx, &tune, 1);
    let mut ids = Vec::new();
    for i in 0..100u32 {
        let (map, ok) = match i % 4 {
            0 | 1 => (
                tlv(&[
                    (w::GRAPH, b"pm".to_vec()),
                    (w::TYPE_KEY, b"project".to_vec()),
                ]),
                true,
            ),
            2 => (
                tlv(&[
                    (w::NODE, u32le(9_999)),
                    (w::ATTR, b"title".to_vec()),
                    (w::VALUE, vec![5, b'x']),
                ]),
                false,
            ),
            _ => (
                tlv(&[
                    (w::GRAPH, b"pm".to_vec()),
                    (w::TYPE_KEY, b"no_such_type".to_vec()),
                ]),
                false,
            ),
        };
        ids.push((u64::from(i) + 100, ok));
        let mut map = map;
        map.put_u64(REQUEST_ID, u64::from(i) + 100);
        s.conn
            .write(&Frame::new(FrameType::CreateNode, map.encode()).encode());
    }
    let mut acks = 0;
    for (id, ok) in &ids {
        if *id == 150 {
            // The READY credit (64 frames) runs out before the 100 replies:
            // a client renews it as it consumes (§12.19) — the rest follows.
            s.conn.send(
                FrameType::WindowUpdate,
                &tlv(&[(REQUEST_ID, u64le(0)), (CREDIT, u32le(64))]),
            );
        }
        let reply = s
            .conn
            .recv()
            .unwrap_or_else(|| panic!("a reply per request: none for request {id}"));
        assert_eq!(
            decode(&reply).get_u64(REQUEST_ID),
            Some(*id),
            "replies keep order"
        );
        if *ok {
            assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
            acks += 1;
        } else {
            assert_eq!(reply.frame_type, FrameType::Error, "{}", describe(&reply));
        }
    }
    assert_eq!(acks, 50);
    assert!(s.conn.recv_within(Duration::from_millis(200)).is_none());
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(nodes(&kernel), 50);
}

/// §5: PING is answered by a PONG that echoes the nonce; a session that
/// answers nothing is reclaimed after the keepalive misses, and its place
/// under the session cap is free again.
#[test]
fn ping_pong_then_silence_reclaims_the_session() {
    let fx = database("keepalive");
    let tune = Tune {
        keepalive_ms: 40,
        session_cap: 1,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let pong = a.request(FrameType::Ping, tlv(&[(NONCE, u64le(0xDEAD_BEEF))]));
    assert_eq!(pong.frame_type, FrameType::Pong);
    assert_eq!(
        decode(&pong).get_u64(NONCE),
        Some(0xDEAD_BEEF),
        "the PONG echoes the nonce"
    );
    // While `a` lives, the cap is full.
    let mut refused = Conn::uds(&fx.sock);
    hello(&mut refused, PIPELINE, 64 * 1024);
    auth(&mut refused, "uds_peer", 1, "");
    let err = refused.recv().expect("LIMIT_EXCEEDED instead of READY");
    assert_eq!(error_of(&err).0, codes::LIMIT_EXCEEDED);
    // Silence: PINGs arrive, then the connection ends.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut pings = 0;
    loop {
        assert!(
            Instant::now() < deadline,
            "the dead session was never reclaimed"
        );
        match a.conn.recv_within(Duration::from_secs(1)) {
            Some(f) => {
                assert_eq!(
                    f.frame_type,
                    FrameType::Ping,
                    "only PINGs: {}",
                    describe(&f)
                );
                pings += 1;
            }
            None => break,
        }
    }
    assert!(pings >= 1, "the server pinged before giving up");
    assert!(a.conn.closes_within(Duration::from_secs(1)));
    // The place is free again.
    let mut b = connect_eventually(&fx, 2);
    assert_eq!(node_of(&b.create("project", None)), 0);
    handle.shutdown().expect("kernel back");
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

/// §5 / §12.19: CANCEL with the session's secret is acknowledged; CANCEL
/// with another secret is ignored — nothing is answered for it.
#[test]
fn cancel_checks_the_session_secret() {
    let fx = database("cancel");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = Session::connect_uds(&fx, &tune, 1);
    let ack = s.request(
        FrameType::Cancel,
        tlv(&[(SESSION_SECRET, s.secret.clone())]),
    );
    assert_eq!(ack.frame_type, FrameType::Ack);
    // A forged secret, then a PING in the same write: only the PONG comes.
    let mut wrong = s.secret.clone();
    wrong[0] ^= 0xFF;
    s.send(FrameType::Cancel, tlv(&[(SESSION_SECRET, wrong.to_vec())]));
    let ping_id = s.send(FrameType::Ping, tlv(&[(NONCE, u64le(5))]));
    let next = s.conn.recv().expect("a reply");
    assert_eq!(
        next.frame_type,
        FrameType::Pong,
        "the forged CANCEL is not answered: {}",
        describe(&next)
    );
    assert_eq!(decode(&next).get_u64(REQUEST_ID), Some(ping_id));
    assert!(s.conn.recv_within(Duration::from_millis(200)).is_none());
    handle.shutdown().expect("kernel back");
}

/// §6 / WPT-6.1 (the reply leg): with a credit of one frame the second
/// reply is held until a WINDOW_UPDATE renews the credit — and the command
/// behind it is committed all the same.
#[test]
fn a_reply_is_held_until_the_credit_is_renewed() {
    let fx = database("credit");
    let tune = Tune {
        credit_frames: 1,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = Session::connect_uds(&fx, &tune, 1);
    assert_eq!(node_of(&s.create("project", None)), 0);
    s.send(
        FrameType::CreateNode,
        tlv(&[
            (w::GRAPH, b"pm".to_vec()),
            (w::TYPE_KEY, b"project".to_vec()),
        ]),
    );
    assert!(
        s.conn.recv_within(Duration::from_millis(300)).is_none(),
        "no credit, no reply"
    );
    s.conn.send(
        FrameType::WindowUpdate,
        &tlv(&[(REQUEST_ID, u64le(0)), (CREDIT, u32le(1))]),
    );
    let held = s
        .conn
        .recv_within(Duration::from_secs(2))
        .expect("the held ACK");
    assert_eq!(node_of(&held), 1);
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(nodes(&kernel), 2, "the held reply's command was committed");
}

/// §9 / WPT-9.1, WPT-9.2: a watch delivers the events of another session's
/// committed units, strictly epoch-ascending, named by node and transition;
/// the kinds filter is applied server-side; WATCH_UNSUB ends delivery.
#[test]
fn a_watch_delivers_other_sessions_events_in_epoch_order_and_filters_kinds() {
    let fx = database("watch");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let mut b = Session::connect_uds(&fx, &tune, 2);

    // A write before any watch: it is history, not news.
    let project = node_of(&b.create("project", None));
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let watch_all = sub.get_u64(WATCH_ID).expect("watch id");
    let e0 = sub.get_u64(CURRENT_EPOCH).expect("current epoch");
    let sub = decode(&a.request(FrameType::WatchSub, tlv(&[(KINDS, u64le(1 << KIND_STATE))])));
    let watch_state = sub.get_u64(WATCH_ID).expect("watch id");
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    assert!(
        a.drain().is_empty(),
        "a watch without min_epoch starts at the current epoch"
    );

    let task = node_of(&b.create("task", Some(project)));
    assert_eq!(b.set_title(task, "t").frame_type, FrameType::Ack);
    assert_eq!(b.action(task, "start").frame_type, FrameType::Ack);

    // The committed units were pushed as they committed — before any
    // request of this session's, and before any renewal.
    let pong = a.ping();
    assert_eq!(pong.frame_type, FrameType::Pong);
    let events = a.events();
    let all: Vec<&TlvMap> = events
        .iter()
        .filter(|e| e.get_u64(WATCH_ID) == Some(watch_all))
        .collect();
    let state_only: Vec<&TlvMap> = events
        .iter()
        .filter(|e| e.get_u64(WATCH_ID) == Some(watch_state))
        .collect();
    assert!(
        all.len() >= 4,
        "a create, an attr set, a state change: {}",
        all.len()
    );
    // Units are epoch-ordered; the events of one unit share its epoch.
    let mut last = e0;
    for e in &all {
        let epoch = e.get_u64(EVENT_EPOCH).expect("epoch");
        assert!(epoch >= last, "epoch-ordered: {last} then {epoch}");
        last = epoch;
    }
    let epochs: Vec<u64> = all.iter().filter_map(|e| e.get_u64(EVENT_EPOCH)).collect();
    assert!(
        epochs.iter().any(|e| *e > e0 + 1),
        "several committed units moved the epoch several times: {epochs:?}"
    );
    let kind_of = |e: &TlvMap| e.get(EVENT_KIND).and_then(|b| b.first().copied());
    let kinds: Vec<u8> = all.iter().filter_map(|e| kind_of(e)).collect();
    assert_eq!(
        kinds.iter().filter(|k| **k == KIND_STRUCT).count(),
        1,
        "one structure event for the one create since the watch: {kinds:?}"
    );
    assert_eq!(
        kinds.iter().filter(|k| **k == KIND_ATTR).count(),
        1,
        "the attr set is one attribute event: {kinds:?}"
    );
    // The action: an ACTION event naming the node and the transition.
    let action = all
        .iter()
        .find(|e| kind_of(e) == Some(KIND_ACTION))
        .expect("the action event");
    assert_eq!(
        get_u32(action, EVENT_NODE),
        Some(task),
        "the event names the node"
    );
    assert_eq!(action.get_str(EVENT_TRANSITION), Some("start"));
    assert!(action.get_u64(EVENT_EPOCH).is_some_and(|e| e > e0));
    // The kinds filter is the server's: only STATE events pass it — the
    // task's initial state and the action's state change.
    assert_eq!(
        state_only.len(),
        2,
        "two state events pass the filter: {}",
        state_only.len()
    );
    assert!(
        state_only.iter().all(|e| kind_of(e) == Some(KIND_STATE)),
        "nothing but state events pass a state-only filter"
    );
    let mut state_nodes: Vec<u32> = state_only
        .iter()
        .filter_map(|e| get_u32(e, EVENT_NODE))
        .collect();
    state_nodes.sort();
    assert_eq!(state_nodes, vec![task, task], "the creation and the action");

    let unsub = tlv(&[(WATCH_ID, u64le(watch_all))]);
    assert_eq!(
        a.request(FrameType::WatchUnsub, unsub).frame_type,
        FrameType::Ack
    );
    let fresh = node_of(&b.create("project", None));
    assert_eq!(b.action(task, "fail").frame_type, FrameType::Ack);
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let after = a.drain();
    assert!(
        after.iter().all(|e| e.get_u64(WATCH_ID) != Some(watch_all)),
        "an unsubscribed watch delivers nothing"
    );
    let still: Vec<&TlvMap> = after
        .iter()
        .filter(|e| e.get_u64(WATCH_ID) == Some(watch_state))
        .collect();
    // The new project's initial state and `fail`'s state change.
    let mut still_nodes: Vec<u32> = still
        .iter()
        .filter_map(|e| get_u32(e, EVENT_NODE))
        .collect();
    still_nodes.sort();
    let mut expected = vec![fresh, task];
    expected.sort();
    assert_eq!(still_nodes, expected, "the other watch still delivers");
    assert!(
        still
            .iter()
            .all(|e| e.get(EVENT_KIND) == Some(&[KIND_STATE][..])),
        "and only state events"
    );
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(state_of(&kernel, task), "failed");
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

/// §12.21: a subscriber whose window is full STALLS — nothing is dropped
/// while credit remains, units are never cut — and continues on renewal;
/// only when the kernel's cache no longer holds its place is it told
/// (`RESUME_EXPIRED`, the watch named) — never a silent gap. The same cache
/// refuses a `min_epoch` it no longer holds.
#[test]
fn a_subscriber_stalls_on_its_credit_and_is_told_only_when_the_cache_moved_on() {
    let mut options = options();
    options.limits.watch_buffer_events = 4;
    let fx = database_with("stalled", options);
    let tune = Tune {
        credit_frames: 4,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let stall = sub.get_u64(WATCH_ID).expect("watch id");
    let mut b = Session::connect_uds(&fx, &tune, 2);

    // Two units, a window of four: the first is pushed whole the moment it
    // commits — three frames, after the ACK spent one of the four — and the
    // second waits in the server's queue.
    for _ in 0..2 {
        node_of(&b.create("project", None));
    }
    let mut seen = a.events();
    let first = units_of(seen.clone(), stall);
    assert_eq!(first.len(), 1, "one unit so far: {first:?}");
    assert_eq!(first[0].1.len(), 3, "whole: the server never cuts a unit");

    // Renewal releases the waiting one — in order, after the first.
    seen.extend(a.settle());
    let all = units_of(seen, stall);
    assert_eq!(all.len(), 2, "both units now: {all:?}");
    assert_eq!(all[0].1.len(), 3);

    // A burst far past the window: the watch stalls, the cache (four events)
    // moves on — and the subscriber is told, by name. (The writer lives under
    // the same credit of four: it renews as it goes.)
    for _ in 0..40 {
        b.settle();
        node_of(&b.create("project", None));
    }
    a.conn.send(
        FrameType::WindowUpdate,
        &tlv(&[(REQUEST_ID, u64le(0)), (CREDIT, u32le(64))]),
    );
    let mut frames = Vec::new();
    while let Some(f) = a.conn.recv_within(Duration::from_millis(300)) {
        frames.push(f);
    }
    let error = frames
        .iter()
        .find(|f| f.frame_type == FrameType::Error)
        .unwrap_or_else(|| panic!("the subscriber is told: {} frames", frames.len()));
    let (code, _, detail) = error_of(error);
    assert_eq!(code, codes::RESUME_EXPIRED, "{detail}");
    assert_eq!(
        decode(error).get_u64(WATCH_ID),
        Some(stall),
        "the refusal names the watch"
    );
    // The events that came before the notice are whole units, in order.
    let epochs: Vec<u64> = frames
        .iter()
        .filter(|f| f.frame_type == FrameType::Event)
        .filter_map(|f| decode(f).get_u64(EVENT_EPOCH))
        .collect();
    assert!(
        epochs.windows(2).all(|w| w[0] <= w[1]),
        "epoch order up to the notice: {epochs:?}"
    );
    // The lost watch is gone; a new one works; and a min_epoch the cache
    // no longer holds is refused by name.
    node_of(&b.create("project", None));
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    assert!(
        a.drain().iter().all(|e| e.get_u64(WATCH_ID) != Some(stall)),
        "the lost watch delivers nothing"
    );
    let refused = a.request(FrameType::WatchSub, tlv(&[(MIN_EPOCH, u64le(1))]));
    let (code, _, detail) = error_of(&refused);
    assert_eq!(code, codes::RESUME_EXPIRED, "{detail}");
    assert!(detail.contains("retained"), "{detail}");
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let fresh = sub.get_u64(WATCH_ID).expect("watch id");
    node_of(&b.create("project", None));
    assert_eq!(unit_events(&mut a, fresh).len(), 1);
    handle.shutdown().expect("kernel back");
}

/// §5 / §12.10: TXN_BEGIN → commands → TXN_COMMIT is one LSN range; a
/// rollback applies nothing; a nested BEGIN is `TXN_NESTED`; a second
/// session's BEGIN is refused while the first holds the txn.
#[test]
fn transactions_over_the_wire_commit_as_one_lsn_range_or_roll_back() {
    let fx = database("txn");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let mut b = Session::connect_uds(&fx, &tune, 2);
    assert_eq!(
        a.request(FrameType::TxnBegin, TlvMap::new()).frame_type,
        FrameType::Ack
    );
    let (code, _, detail) = error_of(&a.request(FrameType::TxnBegin, TlvMap::new()));
    assert_eq!(code, codes::TXN_NESTED, "{detail}");
    let (code, _, detail) = error_of(&b.request(FrameType::TxnBegin, TlvMap::new()));
    assert_eq!(
        code,
        codes::LIMIT_EXCEEDED,
        "one explicit txn per database: {detail}"
    );
    let committed = node_of(&a.create("project", None));
    assert_eq!(a.set_title(committed, "T").frame_type, FrameType::Ack);
    let commit = a.request(FrameType::TxnCommit, TlvMap::new());
    let t = decode(&commit);
    let (first, last) = (
        t.get_u64(FIRST_LSN).expect("first"),
        t.get_u64(LAST_LSN).expect("last"),
    );
    assert!(first < last, "a txn is a range: {first}..{last}");
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    assert_eq!(
        sub.get_u64(CURRENT_EPOCH),
        Some(last),
        "the commit moved the epoch to the range's end"
    );
    let (code, _, detail) = error_of(&a.request(FrameType::TxnCommit, TlvMap::new()));
    assert_eq!(code, codes::NO_OPEN_TXN, "no open txn: {detail}");

    assert_eq!(
        b.request(FrameType::TxnBegin, TlvMap::new()).frame_type,
        FrameType::Ack
    );
    let rolled = node_of(&b.create("project", None));
    assert_eq!(
        b.request(FrameType::TxnRollback, TlvMap::new()).frame_type,
        FrameType::Ack
    );
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(state_of(&kernel, committed), "open");
    assert_eq!(
        cells(&kernel, committed, "title"),
        vec![(0, Value::str("T").expect("value"))]
    );
    assert!(
        kernel
            .state()
            .machine()
            .state_key_of(NodeId(rolled))
            .is_err(),
        "the rolled-back node was never applied"
    );
    assert_eq!(kernel.last_lsn(), last, "the rollback wrote nothing");
}

/// WPT-10.2: the session past the cap is refused `LIMIT_EXCEEDED`; the
/// sessions under it keep working; a closed session frees its place.
#[test]
fn the_session_cap_refuses_the_extra_session_and_keeps_the_rest() {
    let fx = database("cap");
    let tune = Tune {
        session_cap: 2,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let b = Session::connect_uds(&fx, &tune, 2);
    let mut c = Conn::uds(&fx.sock);
    hello(&mut c, PIPELINE | WATCH, 64 * 1024);
    auth(&mut c, "uds_peer", 1, "");
    let err = c.recv().expect("refused");
    assert_eq!(error_of(&err).0, codes::LIMIT_EXCEEDED);
    assert!(c.closes_within(Duration::from_secs(2)));
    assert_eq!(
        node_of(&a.create("project", None)),
        0,
        "the first session is unaffected"
    );
    b.bye();
    let mut c = connect_eventually(&fx, 3);
    assert_eq!(node_of(&c.create("project", None)), 1);
    handle.shutdown().expect("kernel back");
}

/// Shutdown rolls back an open txn, ends the listener's socket and hands
/// the kernel back with everything committed before it.
#[test]
fn shutdown_rolls_back_the_open_txn_and_returns_the_kernel() {
    let fx = database("shutdown");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    assert_eq!(node_of(&a.create("project", None)), 0);
    assert_eq!(
        a.request(FrameType::TxnBegin, TlvMap::new()).frame_type,
        FrameType::Ack
    );
    node_of(&a.create("project", None));
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(nodes(&kernel), 1, "only the committed node survives");
    assert!(!kernel.in_txn(a.session_id), "the open txn rolled back");
    assert!(!fx.sock.exists());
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

/// WPT-4.1 (the UDS leg): the correct password through the two AUTH steps
/// ends in READY with a session that may write; the server-final is
/// delivered as AUTH step 3 — a signature the client verifies, never a
/// password byte.
#[test]
fn scram_happy_path_ends_in_ready() {
    let fx = database("scram-happy");
    let tune = Tune::default();
    let handle = start(
        &fx,
        tune.clone(),
        scram_engine(&[("alice", "s3cret")], TlsState::Any),
        false,
    );
    let mut conn = Conn::uds(&fx.sock);
    hello(&mut conn, PIPELINE | WATCH, 64 * 1024);
    let mut client = ScramClient::new("alice", "s3cret");
    let frames = scram(&mut conn, &mut client);
    assert_eq!(frames.len(), 3, "server-first, server-final, READY");
    let final_t = decode(&frames[1]);
    assert_eq!(
        final_t.get(AUTH_STEP),
        Some(&[3][..]),
        "the server-final is step 3"
    );
    let signature = final_t.get_str(AUTH_DATA).expect("the server-final");
    assert!(
        signature.starts_with("v="),
        "a server signature: {signature}"
    );
    assert!(
        !signature.contains("s3cret"),
        "no password byte on the wire"
    );
    let mut s = Session::from_ready(conn, &decode(&frames[2]), 1);
    assert_eq!(node_of(&s.create("project", None)), 0);
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(nodes(&kernel), 1);
}

/// WPT-4.2 (the UDS leg): five wrong passwords are five generic
/// `AUTH_FAILED`; the sixth attempt is refused before any SCRAM exchange.
#[test]
fn scram_wrong_passwords_then_cooldown_refuses_without_an_exchange() {
    let fx = database("scram-cooldown");
    let tune = Tune::default();
    let handle = start(
        &fx,
        tune.clone(),
        scram_engine(&[("alice", "correct")], TlsState::Any),
        false,
    );
    for i in 0..5 {
        let mut conn = Conn::uds(&fx.sock);
        hello(&mut conn, PIPELINE, 64 * 1024);
        let mut client = ScramClient::new("alice", &format!("wrong-{i}"));
        let frames = scram(&mut conn, &mut client);
        assert_eq!(
            frames.len(),
            2,
            "attempt {i}: server-first, then the refusal"
        );
        let (code, hint, _) = error_of(&frames[1]);
        assert_eq!(code, codes::AUTH_FAILED);
        assert!(hint.is_empty(), "generic: no user oracle ({hint:?})");
        assert!(conn.closes_within(Duration::from_secs(2)));
    }
    let mut conn = Conn::uds(&fx.sock);
    hello(&mut conn, PIPELINE, 64 * 1024);
    let mut client = ScramClient::new("alice", "correct");
    let frames = scram(&mut conn, &mut client);
    assert_eq!(frames.len(), 1, "no exchange inside the cooldown");
    assert_eq!(error_of(&frames[0]).0, codes::AUTH_FAILED);
    handle.shutdown().expect("kernel back");
}

/// WPT-7.5 (the grant leg) and SPEC-01 §14 over the wire: a GRANT lets a
/// subject write, a REVOKE forbids it again — on a session that is already
/// open, the kernel re-checking every operation.
#[test]
fn a_grant_then_a_revoke_over_the_wire_change_what_a_subject_may_do() {
    let fx = database("grants");
    let tune = Tune::default();
    let handle = start(
        &fx,
        tune.clone(),
        scram_engine(&[("alice", "a"), ("bob", "b")], TlsState::Any),
        false,
    );
    let mut alice = scram_session(&fx, "alice", "a", 1);
    let mut bob = scram_session(&fx, "bob", "b", 2);
    let (code, _, _) = error_of(&bob.create("project", None));
    assert_eq!(code, codes::FORBIDDEN, "bob holds no grant yet");
    let change = |who: &str| {
        tlv(&[
            (ROLE, b"writer".to_vec()),
            (GRANT_SUBJECT, who.as_bytes().to_vec()),
            (GRANT_TARGET, b"database".to_vec()),
        ])
    };
    let granted = alice.request(FrameType::Grant, change("bob"));
    assert_eq!(granted.frame_type, FrameType::Ack, "{}", describe(&granted));
    assert_eq!(
        node_of(&bob.create("project", None)),
        0,
        "the grant admits bob"
    );
    let revoked = alice.request(FrameType::Revoke, change("bob"));
    assert_eq!(revoked.frame_type, FrameType::Ack, "{}", describe(&revoked));
    let (code, _, _) = error_of(&bob.create("project", None));
    assert_eq!(
        code,
        codes::FORBIDDEN,
        "the revoke forbids bob again on the same session"
    );
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(nodes(&kernel), 1);
}

/// §4: `trust` is library mode only — refused on the wire; so is every
/// method this listener does not carry.
#[test]
fn trust_is_refused_on_the_wire() {
    let fx = database("no-trust");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    for method in ["trust", "client_cert", "scram_sha_256_plus"] {
        let mut conn = Conn::uds(&fx.sock);
        hello(&mut conn, PIPELINE, 64 * 1024);
        auth(&mut conn, method, 1, "alice");
        let err = conn.recv().expect("refused");
        assert_eq!(error_of(&err).0, codes::AUTH_FAILED, "{method}");
        assert!(conn.closes_within(Duration::from_secs(2)), "{method}");
    }
    handle.shutdown().expect("kernel back");
}

/// §4: a rule that requires TLS admits no plaintext TCP connection — the
/// exchange may complete, the session may not start; the same credentials
/// over UDS, where the rule asks no TLS, are admitted.
#[test]
fn a_tls_requiring_rule_refuses_a_plaintext_tcp_connection() {
    let fx = database("tls-required");
    let tune = Tune::default();
    let handle = start(
        &fx,
        tune.clone(),
        scram_engine(&[("alice", "a")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let mut conn = Conn::tcp(addr);
    hello(&mut conn, PIPELINE, 64 * 1024);
    let mut client = ScramClient::new("alice", "a");
    let frames = scram(&mut conn, &mut client);
    let last = frames.last().expect("frames");
    assert_eq!(
        last.frame_type,
        FrameType::Error,
        "no READY on plaintext: {}",
        describe(last)
    );
    assert_eq!(
        frames.len(),
        1,
        "refused at step 1 — no SCRAM exchange for a connection the policy refuses"
    );
    assert_eq!(error_of(last).0, codes::AUTH_FAILED);
    assert!(
        frames
            .iter()
            .all(|f| f.frame_type != FrameType::Auth || decode(f).get(AUTH_STEP) != Some(&[3][..])),
        "no server-final for a connection the policy refuses"
    );
    assert!(conn.closes_within(Duration::from_secs(2)));
    drop(conn);
    let mut s = scram_session(&fx, "alice", "a", 1);
    assert_eq!(
        node_of(&s.create("project", None)),
        0,
        "admitted over UDS, with alice's grant"
    );
    handle.shutdown().expect("kernel back");

    // A `none` rule is the opposite reading of the same field: plaintext is
    // exactly what it admits, and the exchange completes over TCP.
    let handle = start(
        &fx,
        tune.clone(),
        scram_engine(&[("alice", "a")], TlsState::None),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let mut conn = Conn::tcp(addr);
    hello(&mut conn, PIPELINE | WATCH, 64 * 1024);
    let mut client = ScramClient::new("alice", "a");
    let frames = scram(&mut conn, &mut client);
    assert_eq!(frames.len(), 3, "server-first, server-final, READY");
    assert_eq!(frames[2].frame_type, FrameType::Ready);
    let mut s = Session::from_ready(conn, &decode(&frames[2]), 1);
    assert_eq!(node_of(&s.create("project", None)), 1);
    handle.shutdown().expect("kernel back");
}

/// §9 / §12.21: `WATCH_SUB {min_epoch}` redelivers from the kernel's resume
/// cache; an epoch the cache no longer holds is refused `RESUME_EXPIRED`,
/// never skipped.
#[test]
fn a_watch_with_min_epoch_redelivers_from_the_cache_or_is_refused() {
    let fx = database("min-epoch");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let mut b = Session::connect_uds(&fx, &tune, 2);
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let live = sub.get_u64(WATCH_ID).expect("watch id");
    for _ in 0..3 {
        node_of(&b.create("project", None));
    }
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let events = a.drain();
    let mut units: Vec<u64> = events
        .iter()
        .filter_map(|e| e.get_u64(EVENT_EPOCH))
        .collect();
    units.dedup();
    assert_eq!(units.len(), 3, "three units, three epochs: {units:?}");
    let [e1, e2, e3] = [units[0], units[1], units[2]];

    // `min_epoch` is what the client has seen: everything strictly after it
    // is delivered again, from the cache.
    let sub = decode(&a.request(FrameType::WatchSub, tlv(&[(MIN_EPOCH, u64le(e1))])));
    let again = sub.get_u64(WATCH_ID).expect("watch id");
    assert_eq!(
        sub.get_u64(CURRENT_EPOCH),
        Some(e3),
        "the ACK names the current epoch"
    );
    // The backlog follows the ACK at once — before any renewal.
    let redelivered = a.events();
    let mut again_units: Vec<u64> = redelivered
        .iter()
        .filter(|e| e.get_u64(WATCH_ID) == Some(again))
        .filter_map(|e| e.get_u64(EVENT_EPOCH))
        .collect();
    again_units.sort();
    again_units.dedup();
    assert_eq!(
        again_units,
        vec![e2, e3],
        "the redelivery covers the epochs after the requested one"
    );
    let _ = live;

    // (An epoch the cache no longer holds is refused by name — with a full
    // cache nothing is unheld; `a_subscriber_stalls_...` covers the refusal.)
    handle.shutdown().expect("kernel back");
}

/// §12.19 (4): what this host does not carry yet is refused by name with a
/// registry code — reads, RESUME, the column writes — and a malformed
/// command is `INVALID_KEY` naming the field; initial attrs travel in the
/// CREATE_NODE and land as cells.
#[test]
fn what_is_not_carried_is_refused_by_name_and_malformed_commands_by_field() {
    let fx = database("refusals");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = Session::connect_uds(&fx, &tune, 1);
    for ft in [
        FrameType::Snapshot,
        FrameType::NodeRead,
        FrameType::CursorOpen,
        FrameType::History,
        FrameType::Resume,
        FrameType::RowAppend,
        FrameType::CellsAppend,
    ] {
        let (code, hint, _) = error_of(&s.request(ft, TlvMap::new()));
        assert_eq!(code, codes::CAPABILITY_MISMATCH, "{ft:?}");
        assert!(!hint.is_empty(), "{ft:?} is refused by name");
    }
    let (code, _, detail) = error_of(&s.request(
        FrameType::CreateNode,
        tlv(&[(w::TYPE_KEY, b"project".to_vec())]),
    ));
    assert_eq!(code, codes::INVALID_KEY, "{detail}");
    let (code, _, detail) = error_of(&s.request(
        FrameType::Link,
        tlv(&[(w::SRC, u32le(0)), (w::DST, u32le(1))]),
    ));
    assert_eq!(code, codes::INVALID_KEY, "a LINK names its kind: {detail}");
    let project = node_of(&s.create("project", None));
    // A GRANT names its target exactly.
    for target in ["bogus:1", "node:x", "graph:", ""] {
        let map = tlv(&[
            (ROLE, b"writer".to_vec()),
            (GRANT_SUBJECT, b"bob".to_vec()),
            (GRANT_TARGET, target.as_bytes().to_vec()),
        ]);
        let (code, _, detail) = error_of(&s.request(FrameType::Grant, map));
        assert_eq!(code, codes::INVALID_KEY, "target {target:?}: {detail}");
    }
    let (code, _, detail) = error_of(&s.request(
        FrameType::AttrSet,
        tlv(&[
            (w::NODE, u32le(project)),
            (w::ATTR, b"title".to_vec()),
            (w::VALUE, vec![9, 1]),
        ]),
    ));
    assert_eq!(code, codes::INVALID_KEY, "{detail}");
    let (code, _, detail) = error_of(&s.request(
        FrameType::Action,
        tlv(&[
            (w::NODE, u32le(project)),
            (w::TRANSITION, b"start".to_vec()),
            (w::ACTOR_HINT, b"timer".to_vec()),
        ]),
    ));
    assert_eq!(
        code,
        codes::INVALID_KEY,
        "a client names itself human or agent: {detail}"
    );
    // Initial attrs: `[len][title][len][5,'t']`.
    let mut attrs = Vec::new();
    attrs.extend_from_slice(&5u32.to_le_bytes());
    attrs.extend_from_slice(b"title");
    attrs.extend_from_slice(&2u32.to_le_bytes());
    attrs.extend_from_slice(&[5, b't']);
    let map = tlv(&[
        (w::GRAPH, b"pm".to_vec()),
        (w::TYPE_KEY, b"task".to_vec()),
        (w::PARENT, u32le(project)),
        (w::INITIAL_ATTRS, attrs),
    ]);
    let task = node_of(&s.request(FrameType::CreateNode, map));
    // A malformed initial attr is refused whole.
    let map = tlv(&[
        (w::GRAPH, b"pm".to_vec()),
        (w::TYPE_KEY, b"task".to_vec()),
        (w::PARENT, u32le(project)),
        (w::INITIAL_ATTRS, vec![7, 0, 0, 0, b'x']),
    ]);
    let (code, _, _) = error_of(&s.request(FrameType::CreateNode, map));
    assert_eq!(code, codes::INVALID_KEY);
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(
        cells(&kernel, task, "title"),
        vec![(0, Value::str("t").expect("value"))]
    );
    assert_eq!(nodes(&kernel), 2, "the refused create made no node");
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

/// WPT-5.3: a subscriber crashes, 20 units accrue, the reconnect offers its
/// token — exactly those 20 units arrive, in epoch order, each complete as
/// a live subscriber sees it; the session is the same one, the token a
/// fresh one, and the old token is spent.
#[test]
fn a_reconnect_with_its_token_reattaches_the_session_and_delivers_exactly_what_was_missed() {
    let fx = database("resume-continuity");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let caps = PIPELINE | WATCH | RESUME_CAP;
    let mut a = Session::connect_cap(&fx, &tune, 1, caps);
    assert!(
        !a.token.is_empty(),
        "READY issues a token to a RESUME client"
    );
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let watch = sub.get_u64(WATCH_ID).expect("watch id");
    let mut b = Session::connect_uds(&fx, &tune, 2);
    // A reference subscriber stays connected: what it sees per unit is what
    // the reconnect must see.
    let mut c = Session::connect_uds(&fx, &tune, 3);
    let sub = decode(&c.request(FrameType::WatchSub, TlvMap::new()));
    let reference = sub.get_u64(WATCH_ID).expect("watch id");

    for _ in 0..2 {
        node_of(&b.create("project", None));
    }
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let seen = unit_events(&mut a, watch);
    assert_eq!(seen.len(), 2, "two units before the crash");
    assert_eq!(c.ping().frame_type, FrameType::Pong);
    let _ = unit_events(&mut c, reference);

    // The crash: no BYE.
    let old_secret = a.secret.clone();
    let token = a.crash();
    settle();
    for _ in 0..20 {
        node_of(&b.create("project", None));
    }

    let mut a2 = match reconnect(&fx, &token, 1) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("the token was fresh: {}", describe(&error)),
    };
    assert_eq!(a2.session_id, 1, "the same session");
    assert_ne!(a2.token, token, "a fresh token");
    assert_ne!(a2.secret, old_secret, "a fresh secret");
    let missed = units_of(a2.events(), watch);
    // The backlog spent nearly all of READY's credit: renew, settled.
    a2.settle();
    assert_eq!(c.ping().frame_type, FrameType::Pong);
    let expected = unit_events(&mut c, reference);
    assert_eq!(missed.len(), 20, "exactly the 20 missed units");
    assert_eq!(missed, expected, "unit for unit and event for event");
    let epochs: Vec<u64> = missed.iter().map(|(e, _)| *e).collect();
    assert!(epochs.windows(2).all(|w| w[0] < w[1]), "epoch order");
    assert!(
        seen.iter().all(|(e, _)| !epochs.contains(e)),
        "nothing from before the crash comes twice"
    );
    // The watch is live again.
    node_of(&b.create("project", None));
    assert_eq!(a2.ping().frame_type, FrameType::Pong);
    assert_eq!(unit_events(&mut a2, watch).len(), 1);

    // The token rotated at the resume: after this connection dies too, the
    // first token is spent and only the READY's new one brings the session back.
    let token2 = a2.crash();
    settle();
    match reconnect(&fx, &token, 4) {
        Reconnect::Expired { error, fresh } => {
            assert_eq!(error_of(&error).0, codes::RESUME_EXPIRED);
            assert_eq!(fresh.session_id, 4, "the session restarts fresh");
        }
        Reconnect::Attached(_) => panic!("a token is single-use"),
    }
    let a3 = match reconnect(&fx, &token2, 1) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("the READY's token: {}", describe(&error)),
    };
    assert_eq!(a3.session_id, 1, "the same session, a third time");
    a3.bye();
    handle.shutdown().expect("kernel back");
}

/// §5 with §6: a connection that dies with events HELD for credit leaves
/// them undelivered — the resume redelivers from the last unit the client
/// actually received, whole units, never a cut one and never a gap.
#[test]
fn a_resume_redelivers_what_was_held_for_credit_when_the_connection_died() {
    let fx = database("resume-held");
    let tune = Tune {
        credit_frames: 3,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let caps = PIPELINE | WATCH | RESUME_CAP;
    let mut a = Session::connect_cap(&fx, &tune, 1, caps);
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let watch = sub.get_u64(WATCH_ID).expect("watch id");
    let mut b = Session::connect_uds(&fx, &tune, 2);
    for _ in 0..2 {
        node_of(&b.create("project", None));
    }
    // READY granted 3 frames and the ACK spent one: two events of the first
    // unit go out the moment it commits, the rest waits for credit — a unit
    // cut on the wire, which the server never does in its queue.
    let got = a.events();
    assert_eq!(got.len(), 2, "credit stops the rest: {}", got.len());
    let first_unit = got[0].get_u64(EVENT_EPOCH).expect("epoch");
    assert_eq!(
        got[1].get_u64(EVENT_EPOCH),
        Some(first_unit),
        "two frames of one unit"
    );
    let token = a.crash();
    settle();

    let mut a2 = match reconnect(&fx, &token, 1) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("{}", describe(&error)),
    };
    let again = unit_events(&mut a2, watch);
    assert_eq!(
        again.len(),
        2,
        "both units again — the cut one whole, the held one delivered: {again:?}"
    );
    assert_eq!(again[0].0, first_unit, "from the unit that was cut");
    assert_eq!(
        again[0].1.len(),
        3,
        "the first unit arrives whole: {:?}",
        again[0]
    );
    assert!(
        again.iter().all(|(_, events)| events.len() == 3),
        "units are never cut: {again:?}"
    );
    handle.shutdown().expect("kernel back");
}

/// §5: an explicit txn open at the crash is reattached by the token — it
/// still holds the database's one txn — and commits as one LSN range.
#[test]
fn an_open_txn_is_reattached_by_a_resume() {
    let fx = database("resume-txn");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let caps = PIPELINE | WATCH | RESUME_CAP;
    let mut a = Session::connect_cap(&fx, &tune, 1, caps);
    assert_eq!(
        a.request(FrameType::TxnBegin, TlvMap::new()).frame_type,
        FrameType::Ack
    );
    let planned = node_of(&a.create("project", None));
    let token = a.crash();
    settle();
    let mut b = Session::connect_uds(&fx, &tune, 2);
    let (code, _, detail) = error_of(&b.request(FrameType::TxnBegin, TlvMap::new()));
    assert_eq!(
        code,
        codes::LIMIT_EXCEEDED,
        "the crashed session still holds the txn: {detail}"
    );

    let mut a2 = match reconnect(&fx, &token, 1) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("{}", describe(&error)),
    };
    let second = node_of(&a2.create("project", None));
    assert_eq!(second, planned + 1, "the txn's scratch is where it was");
    let commit = decode(&a2.request(FrameType::TxnCommit, TlvMap::new()));
    let (first, last) = (
        commit.get_u64(FIRST_LSN).expect("first"),
        commit.get_u64(LAST_LSN).expect("last"),
    );
    assert!(first < last);
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(state_of(&kernel, planned), "open");
    assert_eq!(state_of(&kernel, second), "open");
    assert_eq!(kernel.last_lsn(), last);
}

/// WPT-5.4: a token past its TTL is `RESUME_EXPIRED`; the session restarts
/// fresh; the expired session's txn rolled back and its place under the
/// cap is free.
#[test]
fn a_token_past_its_ttl_expires_and_frees_the_session() {
    let fx = database("resume-expiry");
    let tune = Tune {
        session_cap: 1,
        resume_ttl_s: 1,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let caps = PIPELINE | WATCH | RESUME_CAP;
    let mut a = Session::connect_cap(&fx, &tune, 1, caps);
    assert_eq!(
        a.request(FrameType::TxnBegin, TlvMap::new()).frame_type,
        FrameType::Ack
    );
    let rolled = node_of(&a.create("project", None));
    let token = a.crash();
    settle();
    // Inside the TTL the slot stays taken: the session may still come back.
    let mut refused = Conn::uds(&fx.sock);
    hello(&mut refused, PIPELINE | WATCH, 64 * 1024);
    auth(&mut refused, "uds_peer", 1, "");
    let err = refused.recv().expect("LIMIT_EXCEEDED instead of READY");
    assert_eq!(error_of(&err).0, codes::LIMIT_EXCEEDED);

    // Two TTLs later (the listener's clock is the test's).
    tune.clock
        .store(1_000 + 2_000_000, std::sync::atomic::Ordering::Relaxed);
    match reconnect(&fx, &token, 2) {
        Reconnect::Expired { error, fresh } => {
            let (code, hint, _) = error_of(&error);
            assert_eq!(code, codes::RESUME_EXPIRED);
            assert_eq!(hint, "RESUME", "the refusal names the frame");
            assert_eq!(fresh.session_id, 2, "admitted: the expired slot was freed");
            assert!(fresh.token != token, "a fresh token");
        }
        Reconnect::Attached(_) => panic!("the token expired"),
    }
    let kernel = handle.shutdown().expect("kernel back");
    assert!(
        kernel
            .state()
            .machine()
            .state_key_of(NodeId(rolled))
            .is_err(),
        "the expired session's txn rolled back"
    );
    assert!(!kernel.in_txn(1), "nothing is held for the dead session");
}

/// §5 "the same transport class", and the token belongs to its subject:
/// another subject's connection, or the right subject over another
/// transport, gets the generic `RESUME_EXPIRED` — and the rightful
/// connection still resumes.
#[test]
fn a_token_belongs_to_its_subject_and_its_transport() {
    let fx = database("resume-owner");
    let tune = Tune::default();
    let handle = start(
        &fx,
        tune.clone(),
        scram_engine(&[("alice", "a"), ("bob", "b")], TlsState::Any),
        true,
    );
    let tcp = handle.tcp.expect("a tcp listener");
    let caps = PIPELINE | WATCH | RESUME_CAP;
    let alice = match scram_connect(Conn::uds(&fx.sock), "alice", "a", caps, None, 1) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("{}", describe(&error)),
    };
    assert!(!alice.token.is_empty());
    let token = alice.crash();
    settle();

    let mut forged = vec![0u8; 32];
    forged[0] = 1;
    // No oracle: every refusal — another subject, another transport, an
    // unknown token — is the same ERROR, byte for byte.
    let refused = |r: Reconnect, why: &str| -> (Frame, Session) {
        match r {
            Reconnect::Expired { error, fresh } => (error, fresh),
            Reconnect::Attached(_) => panic!("{why}"),
        }
    };
    let (as_bob, bob) = refused(
        scram_connect(Conn::uds(&fx.sock), "bob", "b", caps, Some(&token), 2),
        "bob resumed alice's session",
    );
    assert_eq!(bob.session_id, 2, "bob gets a session of his own");
    let (over_tcp, _) = refused(
        scram_connect(Conn::tcp(tcp), "alice", "a", caps, Some(&token), 3),
        "a UDS token resumed over TCP",
    );
    let (unknown, _) = refused(
        scram_connect(Conn::uds(&fx.sock), "alice", "a", caps, Some(&forged), 4),
        "an unknown token resumed a session",
    );
    for (what, error) in [("bob", &as_bob), ("tcp", &over_tcp), ("unknown", &unknown)] {
        assert_eq!(error_of(error).0, codes::RESUME_EXPIRED, "{what}");
        assert_eq!(error.payload, unknown.payload, "{what}: {error:?}");
    }
    let mut back = match scram_connect(Conn::uds(&fx.sock), "alice", "a", caps, Some(&token), 1) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => {
            panic!(
                "the rightful connection still resumes: {}",
                describe(&error)
            )
        }
    };
    assert_eq!(back.session_id, 1);
    assert_eq!(
        node_of(&back.create("project", None)),
        0,
        "alice's grants came back with it"
    );
    handle.shutdown().expect("kernel back");
}

/// §5: BYE ends the session — its token is dead, its place under the cap
/// free at once.
#[test]
fn a_bye_ends_the_session_and_its_token() {
    let fx = database("resume-bye");
    let tune = Tune {
        session_cap: 1,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let caps = PIPELINE | WATCH | RESUME_CAP;
    let a = Session::connect_cap(&fx, &tune, 1, caps);
    let token = a.token.clone();
    a.bye();
    settle();
    match reconnect(&fx, &token, 2) {
        Reconnect::Expired { error, fresh } => {
            assert_eq!(error_of(&error).0, codes::RESUME_EXPIRED);
            assert_eq!(
                fresh.session_id, 2,
                "the cap's one place was freed by the BYE"
            );
        }
        Reconnect::Attached(_) => panic!("a BYE'd session resumed"),
    }
    handle.shutdown().expect("kernel back");
}

/// §3: a client that negotiated no RESUME gets no token, and a RESUME frame
/// without the capability is refused.
#[test]
fn resume_needs_the_capability() {
    let fx = database("resume-cap");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let a = Session::connect_uds(&fx, &tune, 1);
    assert!(a.token.is_empty(), "no RESUME capability, no token");
    a.bye();
    let mut conn = Conn::uds(&fx.sock);
    hello(&mut conn, PIPELINE | WATCH, 64 * 1024);
    conn.send(
        FrameType::Resume,
        &tlv(&[(REQUEST_ID, u64le(2)), (RESUME_TOKEN, vec![0u8; 32])]),
    );
    let err = conn.recv().expect("refused");
    let (code, _, _) = error_of(&err);
    assert_eq!(code, codes::CAPABILITY_MISMATCH);
    assert!(conn.closes_within(Duration::from_secs(2)));
    // And a token is 32 bytes, or nothing.
    let mut conn = Conn::uds(&fx.sock);
    hello(&mut conn, PIPELINE | WATCH | RESUME_CAP, 64 * 1024);
    conn.send(
        FrameType::Resume,
        &tlv(&[(REQUEST_ID, u64le(2)), (RESUME_TOKEN, vec![1u8; 7])]),
    );
    let err = conn.recv().expect("refused");
    assert_eq!(error_of(&err).0, codes::INVALID_KEY);
    handle.shutdown().expect("kernel back");
}

/// §12.21 at a resume: a watch the kernel's cache can no longer continue is
/// dropped and named — never silently gapped — while the session resumes.
#[test]
fn a_watch_the_cache_no_longer_holds_is_told_so_on_resume() {
    let mut options = options();
    options.limits.watch_buffer_events = 4;
    let fx = database_with("resume-lost", options);
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let caps = PIPELINE | WATCH | RESUME_CAP;
    let mut a = Session::connect_cap(&fx, &tune, 1, caps);
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let watch = sub.get_u64(WATCH_ID).expect("watch id");
    let token = a.crash();
    settle();
    let mut b = Session::connect_uds(&fx, &tune, 2);
    // More events than the cache keeps: the watch's epoch is gone.
    for _ in 0..3 {
        node_of(&b.create("project", None));
    }
    let mut a2 = match reconnect(&fx, &token, 1) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("{}", describe(&error)),
    };
    let told = a2.conn.recv().expect("the watch is named");
    let (code, _, detail) = error_of(&told);
    assert_eq!(code, codes::RESUME_EXPIRED, "{detail}");
    assert_eq!(
        decode(&told).get_u64(WATCH_ID),
        Some(watch),
        "the refusal names the watch"
    );
    node_of(&b.create("project", None));
    assert_eq!(a2.ping().frame_type, FrameType::Pong);
    assert!(a2.drain().is_empty(), "the lost watch is gone");
    // The session itself works, and a new watch delivers.
    let sub = decode(&a2.request(FrameType::WatchSub, TlvMap::new()));
    let again = sub.get_u64(WATCH_ID).expect("watch id");
    node_of(&b.create("project", None));
    assert_eq!(a2.ping().frame_type, FrameType::Pong);
    assert_eq!(unit_events(&mut a2, again).len(), 1);
    handle.shutdown().expect("kernel back");
}

// -- a Host of several databases; the wakeup; the clock's call (T-319) ---------------

/// Open a fixture's database for the listener.
fn opened(fx: &Fixture) -> Kernel {
    Kernel::open(&fx.dir, fx.options.clone())
        .expect("open the fixture database")
        .0
}

/// The Host serves several databases — one kernel thread each — and HELLO's
/// key picks one: a write lands in that database's journal alone, an
/// unknown key is refused before AUTH, the Host clock's call goes through
/// the same queue, and every kernel comes back by key.
#[test]
fn a_host_serves_several_databases_and_hello_picks_one() {
    use latticedb::serve::{Served, serve_many};
    let fx_a = database("many-a");
    let fx_b = database("many-b");
    let policy = PolicyTable {
        rules: vec![PolicyRule {
            listener: "uds".into(),
            database: "any".into(),
            subject_pattern: "*".into(),
            source: "any".into(),
            tls_state: TlsState::Any,
            method: AuthMethod::UdsPeer,
            scope_bound: vec!["all".into()],
        }],
    };
    let mut auth = AuthEngine::new(policy);
    auth.uds_map.insert(
        format!("{}:{}", my_uid(), std::process::id()),
        "alice".into(),
    );
    let options = Tune::default();
    let handle = serve_many(
        vec![
            Served {
                key: "alpha".into(),
                kernel: opened(&fx_a),
            },
            Served {
                key: "beta".into(),
                kernel: opened(&fx_b),
            },
        ],
        auth,
        ServeOptions {
            uds_path: fx_a.sock.clone(),
            tcp: None,
            database: String::new(),
            listen_backlog: 64,
            max_frame_bytes: options.max_frame,
            credit_frames: options.credit_frames,
            credit_bytes: 1 << 20,
            keepalive_interval_ms: options.keepalive_ms,
            keepalive_misses: 3,
            resume_ttl_s: 300,
            session_cap_per_subject: 8,
            queue_bound: 64,
            clock: Arc::new(|| 42),
            secret_fn: test_secret,
        },
    )
    .expect("listener");
    assert_eq!(handle.keys(), vec!["alpha".to_string(), "beta".to_string()]);

    // An unknown key: refused before AUTH, the connection closed.
    let mut unknown = Conn::uds(&fx_a.sock);
    hello_db(&mut unknown, "gamma");
    let err = unknown.recv().expect("refused");
    assert_eq!(error_of(&err).0, codes::NOT_FOUND);
    assert!(unknown.closes_within(Duration::from_secs(2)));

    // A write under each key: two databases, two first nodes.
    let mut in_beta = connect_key(&fx_a, "beta", 1);
    assert_eq!(node_of(&in_beta.create("project", None)), 0);
    let mut in_alpha = connect_key(&fx_a, "alpha", 2);
    assert_eq!(node_of(&in_alpha.create("project", None)), 0);
    // A watch in alpha never hears of beta's writes: another kernel.
    let sub = decode(&in_alpha.request(FrameType::WatchSub, TlvMap::new()));
    let alpha_watch = sub.get_u64(WATCH_ID).expect("watch id");
    node_of(&in_beta.create("project", None));
    assert_eq!(in_alpha.ping().frame_type, FrameType::Pong);
    assert!(
        in_alpha
            .events()
            .iter()
            .all(|e| e.get_u64(WATCH_ID) != Some(alpha_watch))
    );

    // The Host clock's call: through the database's own kernel thread.
    let advanced = handle
        .advance_time("beta", 5_000)
        .expect("the clock's call");
    assert_eq!(
        advanced,
        Reply::Advanced {
            to_us: 5_000,
            fired: Vec::new()
        }
    );
    assert!(
        handle.advance_time("gamma", 5_000).is_err(),
        "no such database is served"
    );
    let back = handle.shutdown_all().expect("kernels back");
    assert_eq!(
        back.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        vec!["alpha", "beta"]
    );
    assert_eq!(back[0].1.logical_us(), 0, "alpha's time did not move");
    assert_eq!(back[1].1.logical_us(), 5_000, "beta's did");
    assert_eq!(back[0].1.state().arrays().len(), 1);
    assert_eq!(back[1].1.state().arrays().len(), 2);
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

/// §12.21 with §12.24: the kernel thread wakes an idle connection — the
/// event arrives with no request of the client's, far inside the keepalive
/// interval, so nothing but the wakeup delivered it.
#[test]
fn an_idle_subscriber_is_woken_by_the_kernel() {
    let fx = database("woken");
    let tune = Tune {
        keepalive_ms: 5_000,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let watch = sub.get_u64(WATCH_ID).expect("watch id");
    let mut b = Session::connect_uds(&fx, &tune, 2);

    let started = Instant::now();
    node_of(&b.create("project", None));
    let frame = a.conn.recv().expect("the event, pushed by the kernel");
    assert_eq!(frame.frame_type, FrameType::Event, "{}", describe(&frame));
    assert_eq!(decode(&frame).get_u64(WATCH_ID), Some(watch));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "no keepalive tick (5 s) was needed: {:?}",
        started.elapsed()
    );
    handle.shutdown().expect("kernel back");
}

/// A frame that arrives in two parts survives a wake in between: the pipe
/// is heeded only at a frame boundary, never in the middle of a frame — the
/// reply to the whole frame comes first, the pushed event after it.
#[test]
fn a_frame_in_two_parts_survives_a_wake_in_between() {
    let fx = database("wake-mid-frame");
    // Interval 100 ms, budget 300 ms: the pause below outlasts one tick.
    let tune = Tune {
        keepalive_ms: 100,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let watch = sub.get_u64(WATCH_ID).expect("watch id");
    let mut b = Session::connect_uds(&fx, &tune, 2);

    // Half of a PING, then an event the kernel pushes, a pause past one
    // keepalive interval, then the other half.
    let ping = Frame::new(
        FrameType::Ping,
        tlv(&[(REQUEST_ID, u64le(77)), (NONCE, u64le(9))]).encode(),
    );
    let bytes = ping.encode();
    a.conn.write(&bytes[..3]);
    node_of(&b.create("project", None));
    // Past one keepalive interval, inside the budget: no tick may cut the
    // begun frame.
    std::thread::sleep(Duration::from_millis(150));
    a.conn.write(&bytes[3..]);
    // The PING is answered whole, and the event arrives — in either order:
    // a wake that lands at the boundary before the half frame was even seen
    // delivers the event first.
    let mut pong = None;
    let mut event = None;
    let by = Instant::now() + Duration::from_secs(2);
    while pong.is_none() || event.is_none() {
        assert!(Instant::now() < by, "the PONG and the EVENT both arrive");
        let f = a.conn.recv().expect("a frame, the stream in sync");
        match f.frame_type {
            FrameType::Pong => {
                assert_eq!(decode(&f).get_u64(REQUEST_ID), Some(77), "the whole PING");
                pong = Some(f);
            }
            FrameType::Event => {
                assert_eq!(decode(&f).get_u64(WATCH_ID), Some(watch));
                event = Some(f);
            }
            other => panic!("nothing else: {other:?}"),
        }
    }
    handle.shutdown().expect("kernel back");
}

/// A frame that begins and never completes ends the connection within the
/// keepalive budget — and nothing else is sent first: a keepalive tick
/// never cuts a begun frame, and the partial bytes are never read as a new
/// one.
#[test]
fn a_frame_that_never_completes_ends_the_connection_within_the_budget() {
    let fx = database("frame-stalled");
    let tune = Tune {
        keepalive_ms: 50,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let ping = Frame::new(
        FrameType::Ping,
        tlv(&[(REQUEST_ID, u64le(1)), (NONCE, u64le(1))]).encode(),
    );
    let bytes = ping.encode();
    a.conn.write(&bytes[..4]);
    // Budget = interval × misses = 150 ms; EOF is the very first byte back.
    assert!(
        a.conn.closes_within(Duration::from_secs(5)),
        "the connection ends, and nothing came before the end"
    );
    handle.shutdown().expect("kernel back");
}

/// WPT-5.6: a TCP client that goes silent — no BYE, no answer to a PING —
/// is reclaimed after the keepalive misses: its open txn rolls back, the
/// planned node never existed, and its place under the session cap is free.
#[test]
fn a_silent_tcp_client_is_reclaimed_after_the_keepalive_misses() {
    let fx = database("dead-client");
    let tune = Tune {
        session_cap: 1,
        keepalive_ms: 40,
        // The reclaim needs the short interval; the handshake of a loaded
        // machine needs a budget wider than 40 ms × 3.
        keepalive_misses: 25,
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune.clone(),
        scram_engine(&[("alice", "a")], TlsState::Any),
        true,
    );
    let tcp = handle.tcp.expect("a tcp listener");
    let caps = PIPELINE | WATCH;
    let connect = |conn: Conn, expected_id: u64| -> Result<Session, Frame> {
        let mut conn = conn;
        hello(&mut conn, caps, 64 * 1024);
        let mut client = ScramClient::new("alice", "a");
        let mut frames = scram(&mut conn, &mut client);
        let last = frames.pop().expect("READY or ERROR");
        match last.frame_type {
            FrameType::Ready => Ok(Session::from_ready(conn, &decode(&last), expected_id)),
            _ => Err(last),
        }
    };

    // The dead client: authenticated, a txn open, a node planned in it —
    // then silence. It stays connected and answers nothing.
    let mut dead = connect(Conn::tcp(tcp), 1).expect("the first client is admitted");
    assert_eq!(
        dead.request(FrameType::TxnBegin, TlvMap::new()).frame_type,
        FrameType::Ack
    );
    node_of(&dead.create("project", None));

    // The cap's one place is taken until the keepalive misses add up.
    let refused = match connect(Conn::tcp(tcp), 2) {
        Ok(_) => panic!("the cap is full while the dead client holds it"),
        Err(refused) => refused,
    };
    assert_eq!(error_of(&refused).0, codes::LIMIT_EXCEEDED);
    let by = Instant::now() + Duration::from_secs(10);
    let mut alive = None;
    while alive.is_none() {
        assert!(Instant::now() < by, "the dead client was never reclaimed");
        match connect(Conn::tcp(tcp), 2) {
            Ok(session) => alive = Some(session),
            Err(refused) => {
                assert_eq!(error_of(&refused).0, codes::LIMIT_EXCEEDED);
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    // Reclaimed: its txn is gone — the database's one explicit txn is free —
    // and the server ended its connection.
    let mut alive = alive.expect("admitted");
    assert_eq!(
        alive.request(FrameType::TxnBegin, TlvMap::new()).frame_type,
        FrameType::Ack,
        "the dead client's txn rolled back with its session"
    );
    assert_eq!(
        alive
            .request(FrameType::TxnRollback, TlvMap::new())
            .frame_type,
        FrameType::Ack
    );
    // Its connection ends too: nothing but the keepalive PINGs it never
    // answered came before the end.
    let mut last = Vec::new();
    while let Some(f) = dead.conn.recv_within(Duration::from_secs(2)) {
        assert_eq!(f.frame_type, FrameType::Ping, "{}", describe(&f));
        last.push(f);
    }
    assert!(dead.conn.closes_within(Duration::from_secs(2)));
    alive.bye();
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(
        kernel.state().arrays().len(),
        0,
        "the planned node never existed"
    );
    assert!(!kernel.in_txn(1), "nothing is held for the dead session");
}
