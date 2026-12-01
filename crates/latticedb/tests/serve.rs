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
use lattice_tx::{Command, Kernel, codes};
use lattice_wire::auth::{AuthEngine, AuthMethod, PolicyRule, PolicyTable, TlsState};
use lattice_wire::commands::tags as w;
use lattice_wire::frame::{Frame, FrameType};
use lattice_wire::handshake::WIRE_PROTOCOL_VERSION;
use lattice_wire::tlv::TlvMap;
use latticedb::serve::{ServeHandle, ServeOptions, serve};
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
const AUTH_METHOD: u16 = 0x0040;
const AUTH_STEP: u16 = 0x0041;
const AUTH_DATA: u16 = 0x0042;
const NODE: u16 = 0x0050;
const FIRST_LSN: u16 = 0x0052;
const LAST_LSN: u16 = 0x0053;
const WATCH_ID: u16 = 0x0054;
const EPOCH: u16 = 0x0055;
const KINDS: u16 = 0x0056;
const TRANSITION: u16 = 0x0058;
const ROLE: u16 = 0x0060;
const GRANT_SUBJECT: u16 = 0x0061;
const GRANT_TARGET: u16 = 0x0062;

const PIPELINE: u64 = 1 << 6;
const WATCH: u64 = 1 << 3;
const KIND_STATE: u8 = 0;
const KIND_ATTR: u8 = 1;
const KIND_STRUCT: u8 = 2;
const KIND_ACTION: u8 = 3;

const SECRET: [u8; 32] = [0xA5; 32];

fn test_secret() -> Result<[u8; 32], String> {
    Ok(SECRET)
}

/// The listener's parameters a test may tune; the rest are fixed here.
#[derive(Clone, Copy)]
struct Tune {
    session_cap: u32,
    credit_frames: u32,
    keepalive_ms: u64,
    max_frame: u64,
}

impl Default for Tune {
    fn default() -> Self {
        Self {
            session_cap: 8,
            credit_frames: 64,
            keepalive_ms: 500,
            max_frame: 64 * 1024,
        }
    }
}

struct Fixture {
    dir: PathBuf,
    sock: PathBuf,
}

/// A database with the fixture catalog, three roles and — for `alice`, the
/// subject the UDS map resolves to — every scope at the database.
fn database(name: &str) -> Fixture {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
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
    let kernel = Kernel::open(&fx.dir, options())
        .expect("open the fixture database")
        .0;
    serve(
        kernel,
        auth,
        ServeOptions {
            uds_path: fx.sock.clone(),
            tcp: tcp.then(|| "127.0.0.1:0".parse().expect("loopback")),
            database: "db".into(),
            max_frame_bytes: tune.max_frame,
            credit_frames: tune.credit_frames,
            credit_bytes: 1 << 20,
            keepalive_interval_ms: tune.keepalive_ms,
            keepalive_misses: 3,
            resume_ttl_s: 300,
            session_cap_per_subject: tune.session_cap,
            queue_bound: 64,
            clock: Arc::new(|| 42),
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
    next: u64,
}

impl Session {
    /// HELLO → PARAMS → AUTH (`uds_peer`) → READY, asserting each step. The
    /// client asks for twice the host's clamp and gets the clamp (WPT-10.1).
    fn connect_uds(fx: &Fixture, tune: &Tune, expected_id: u64) -> Self {
        let mut conn = Conn::uds(&fx.sock);
        let params = hello(&mut conn, PIPELINE | WATCH, tune.max_frame * 2);
        assert_eq!(
            get_u32(&params, PROTOCOL_VERSION),
            Some(WIRE_PROTOCOL_VERSION)
        );
        assert_eq!(params.get_u64(CAPABILITIES), Some(PIPELINE | WATCH));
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
        assert_eq!(r.get(SESSION_SECRET), Some(SECRET.to_vec().as_slice()));
        Self {
            conn,
            session_id: expected_id,
            next: 1,
        }
    }

    fn request(&mut self, ft: FrameType, mut map: TlvMap) -> Frame {
        map.put_u64(REQUEST_ID, self.next);
        self.next += 1;
        self.conn.send(ft, &map);
        self.conn.recv().expect("a reply")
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let e0 = sub.get_u64(EPOCH).expect("current epoch");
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
    let e1 = sub.get_u64(EPOCH).expect("current epoch");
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
    let mut s = Session::connect_uds(&fx, &tune, 1);
    let ack = s.request(FrameType::Cancel, tlv(&[(SESSION_SECRET, SECRET.to_vec())]));
    assert_eq!(ack.frame_type, FrameType::Ack);
    // A forged secret, then a PING in the same write: only the PONG comes.
    let mut wrong = SECRET;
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let mut b = Session::connect_uds(&fx, &tune, 2);

    // A write before any watch: it is history, not news.
    let project = node_of(&b.create("project", None));
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let watch_all = sub.get_u64(WATCH_ID).expect("watch id");
    let e0 = sub.get_u64(EPOCH).expect("current epoch");
    let sub = decode(&a.request(FrameType::WatchSub, tlv(&[(KINDS, u64le(1 << KIND_STATE))])));
    let watch_state = sub.get_u64(WATCH_ID).expect("watch id");
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    assert!(
        drain_events(&mut a.conn).is_empty(),
        "a watch without min_epoch starts at the current epoch"
    );

    let task = node_of(&b.create("task", Some(project)));
    assert_eq!(b.set_title(task, "t").frame_type, FrameType::Ack);
    assert_eq!(b.action(task, "start").frame_type, FrameType::Ack);

    // Any request drains the events after its own reply.
    let pong = a.ping();
    assert_eq!(pong.frame_type, FrameType::Pong);
    let events = drain_events(&mut a.conn);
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
        let epoch = e.get_u64(EPOCH).expect("epoch");
        assert!(epoch >= last, "epoch-ordered: {last} then {epoch}");
        last = epoch;
    }
    let epochs: Vec<u64> = all.iter().filter_map(|e| e.get_u64(EPOCH)).collect();
    assert!(
        epochs.iter().any(|e| *e > e0 + 1),
        "several committed units moved the epoch several times: {epochs:?}"
    );
    let kind_of = |e: &TlvMap| e.get(KINDS).and_then(|b| b.first().copied());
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
        get_u32(action, NODE),
        Some(task),
        "the event names the node"
    );
    assert_eq!(action.get_str(TRANSITION), Some("start"));
    assert!(action.get_u64(EPOCH).is_some_and(|e| e > e0));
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
    let mut state_nodes: Vec<u32> = state_only.iter().filter_map(|e| get_u32(e, NODE)).collect();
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
    let after = drain_events(&mut a.conn);
    assert!(
        after.iter().all(|e| e.get_u64(WATCH_ID) != Some(watch_all)),
        "an unsubscribed watch delivers nothing"
    );
    let still: Vec<&TlvMap> = after
        .iter()
        .filter(|e| e.get_u64(WATCH_ID) == Some(watch_state))
        .collect();
    // The new project's initial state and `fail`'s state change.
    let mut still_nodes: Vec<u32> = still.iter().filter_map(|e| get_u32(e, NODE)).collect();
    still_nodes.sort();
    let mut expected = vec![fresh, task];
    expected.sort();
    assert_eq!(still_nodes, expected, "the other watch still delivers");
    assert!(
        still
            .iter()
            .all(|e| e.get(KINDS) == Some(&[KIND_STATE][..])),
        "and only state events"
    );
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(state_of(&kernel, task), "failed");
}

/// Every EVENT frame waiting on the connection.
fn drain_events(conn: &mut Conn) -> Vec<TlvMap> {
    let mut out = Vec::new();
    while let Some(f) = conn.recv_within(Duration::from_millis(200)) {
        assert_eq!(f.frame_type, FrameType::Event, "{}", describe(&f));
        out.push(decode(&f));
    }
    out
}

/// §12.21: a subscriber whose held events outgrow its credit is told
/// (`RESUME_EXPIRED`) and loses its watches — never a silent gap.
#[test]
fn a_subscriber_that_falls_behind_its_credit_is_told_and_loses_its_watches() {
    let fx = database("fallen-behind");
    let tune = Tune {
        credit_frames: 4,
        ..Tune::default()
    };
    let handle = start(&fx, tune, uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let mut b = Session::connect_uds(&fx, &tune, 2);
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let _watch = sub.get_u64(WATCH_ID).expect("watch id");
    // Three units without a drain in between: more held events than credit.
    for _ in 0..3 {
        node_of(&b.create("project", None));
    }
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let mut frames = Vec::new();
    while let Some(f) = a.conn.recv_within(Duration::from_millis(300)) {
        frames.push(f);
    }
    let told = frames
        .iter()
        .find(|f| f.frame_type == FrameType::Error)
        .unwrap_or_else(|| panic!("the subscriber is told: {frames:?}"));
    let (code, _, detail) = error_of(told);
    assert_eq!(code, codes::RESUME_EXPIRED, "{detail}");
    assert!(
        detail.contains("credit"),
        "the message names the cause: {detail}"
    );
    // The watches are gone: a later unit brings no event.
    node_of(&b.create("project", None));
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    assert!(drain_events(&mut a.conn).is_empty(), "no watch is left");
    handle.shutdown().expect("kernel back");
}

/// §5 / §12.10: TXN_BEGIN → commands → TXN_COMMIT is one LSN range; a
/// rollback applies nothing; a nested BEGIN is `TXN_NESTED`; a second
/// session's BEGIN is refused while the first holds the txn.
#[test]
fn transactions_over_the_wire_commit_as_one_lsn_range_or_roll_back() {
    let fx = database("txn");
    let tune = Tune::default();
    let handle = start(&fx, tune, uds_peer_engine(), false);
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
        sub.get_u64(EPOCH),
        Some(last),
        "the commit moved the epoch to the range's end"
    );
    let (code, _, detail) = error_of(&a.request(FrameType::TxnCommit, TlvMap::new()));
    assert_eq!(code, codes::INVALID_KEY, "no open txn: {detail}");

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
    let handle = start(&fx, tune, uds_peer_engine(), false);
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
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
        tune,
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
        tune,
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
        tune,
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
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
        tune,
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
        tune,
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let mut b = Session::connect_uds(&fx, &tune, 2);
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let live = sub.get_u64(WATCH_ID).expect("watch id");
    for _ in 0..3 {
        node_of(&b.create("project", None));
    }
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let events = drain_events(&mut a.conn);
    let mut units: Vec<u64> = events.iter().filter_map(|e| e.get_u64(EPOCH)).collect();
    units.dedup();
    assert_eq!(units.len(), 3, "three units, three epochs: {units:?}");
    let [e1, e2, e3] = [units[0], units[1], units[2]];

    // `min_epoch` is what the client has seen: everything strictly after it
    // is delivered again, from the cache.
    let sub = decode(&a.request(FrameType::WatchSub, tlv(&[(EPOCH, u64le(e1))])));
    let again = sub.get_u64(WATCH_ID).expect("watch id");
    assert_eq!(
        sub.get_u64(EPOCH),
        Some(e3),
        "the ACK names the current epoch"
    );
    // The backlog follows the ACK at once.
    let redelivered = drain_events(&mut a.conn);
    let mut again_units: Vec<u64> = redelivered
        .iter()
        .filter(|e| e.get_u64(WATCH_ID) == Some(again))
        .filter_map(|e| e.get_u64(EPOCH))
        .collect();
    again_units.sort();
    again_units.dedup();
    assert_eq!(
        again_units,
        vec![e2, e3],
        "the redelivery covers the epochs after the requested one"
    );
    let _ = live;

    // An epoch the cache no longer holds is refused by name.
    let stale = e1.saturating_sub(2);
    let refused = a.request(FrameType::WatchSub, tlv(&[(EPOCH, u64le(stale))]));
    let (code, _, detail) = error_of(&refused);
    assert_eq!(code, codes::RESUME_EXPIRED, "{detail}");
    assert!(detail.contains("retained"), "{detail}");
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
    let handle = start(&fx, tune, uds_peer_engine(), false);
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
