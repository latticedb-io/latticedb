//! T-319: `latticedb serve` — the Host process over its registry
//! (ARCHITECTURE §4, §8; SPEC-02 §10, §12.26; SPEC-03 §9.12). A real Host
//! directory with two registered databases, real auth files, the listener
//! over both, a clock loop per database — and the binary itself, stopped by
//! SIGTERM.

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

use common::{key, schema_ops, subject};
use lattice_core::ids::NodeId;
use lattice_schema::entities::*;
use lattice_schema::txn::SchemaOp;
use lattice_storage::journal::{self, RecordKind};
use lattice_tx::{Command, Kernel, KernelOptions, Record, RecordData};
use lattice_wire::control::operator_tags as op;
use lattice_wire::frame::{Frame, FrameType};
use lattice_wire::handshake::WIRE_PROTOCOL_VERSION;
use lattice_wire::operator;
use lattice_wire::secrets::SecretsFile;
use lattice_wire::tlv::TlvMap;
use latticedb::config::{HostConfig, profiles::load_profile};
use latticedb::host::Host;
use latticedb::host_serve::{
    HostServeError, SERVE_USAGE, ServeCommand, THREADS_SESSION_CEILING, load_auth_engine,
    parse_args, start,
};
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use latticedb_tests::alone::alone;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

// -- the wire contract, as SPEC-02 numbers it ------------------------------------

const REQUEST_ID: u16 = 0x0001;
const DATABASE: u16 = 0x0002;
const PROTOCOL_VERSION: u16 = 0x0010;
const CAPABILITIES: u16 = 0x0011;
const MAX_FRAME: u16 = 0x0012;
const SESSION_ID: u16 = 0x0024;
const AUTH_METHOD: u16 = 0x0080;
const AUTH_STEP: u16 = 0x0081;
const GRAPH: u16 = 0x0010;
const TYPE_KEY: u16 = 0x0011;
const NODE: u16 = 0x0090;
const WATCH_ID: u16 = 0x0070;
const EVENT_TRANSITION: u16 = 0x0079;
const PIPELINE: u64 = 1 << 6;
const WATCH: u64 = 1 << 3;

/// A scratch directory (TASKS.md T-525): never a name that exists,
/// removed when the test that owns it passes, kept when it fails.
fn test_host(name: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::made(&format!("host-serve-{name}"))
}

fn my_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    let probe =
        std::env::temp_dir().join(format!("latticedb-host-serve-uid-{}", std::process::id()));
    std::fs::write(&probe, b"").expect("probe file");
    let uid = std::fs::metadata(&probe).expect("probe metadata").uid();
    let _ = std::fs::remove_file(&probe);
    uid
}

/// The Host's auth files, as the dev profile names them (relative to the
/// Host directory): a `uds_peer` policy for every database, a secrets file
/// with one SCRAM subject, an identity map naming this user.
fn write_auth_files(dir: &Path) {
    std::fs::write(
        dir.join("policies.toml"),
        "# every database, every source: the kernel's credentials for a UDS peer\n\
         [[rules]]\n\
         listener = \"uds\"\n\
         database = \"any\"\n\
         subject = \"*\"\n\
         source = \"any\"\n\
         tls = \"any\"\n\
         method = \"uds_peer\"\n\
         scope = [\"all\"]\n",
    )
    .expect("policy table");
    let mut secrets = SecretsFile::default();
    secrets
        .set_password("alice", "s3cret", &[0x42; 16])
        .expect("the verifier");
    secrets
        .save(&dir.join("secrets.toml"))
        .expect("secrets file");
    std::fs::write(
        dir.join("identity.toml"),
        format!(
            "# who a credential names (SPEC-02 §12.29)\n[uds]\n\"{}\" = \"alice\"\n",
            my_uid()
        ),
    )
    .expect("identity map");
}

fn role(k: &str, scopes: &[Scope]) -> SchemaOp {
    SchemaOp::CreateRole(Role {
        key: key(k),
        scopes: scopes.to_vec(),
    })
}

const ALL: [Scope; 5] = [
    Scope::ReadSubtree,
    Scope::WriteStructure,
    Scope::WriteAttribute,
    Scope::InvokeAction,
    Scope::Administer,
];

/// `approve` within 20 ms of journal time in `pending`, else the engine
/// fires `expire` — the journal_clock fixture's deadline.
fn deadline_schema() -> Vec<SchemaOp> {
    let state = |k: &str, name: &str, success: bool, failure: bool| State {
        key: key(k),
        name: name.into(),
        success_terminal: success,
        failure_terminal: failure,
    };
    let transition = |k: &str, from: &str, to: &str, actors: Vec<ActorClass>, timing| {
        SchemaOp::AddTransition(
            Transition::new(
                key(k),
                key("order_flow"),
                key(from),
                key(to),
                Vec::new(),
                actors,
                None,
                timing,
                Vec::new(),
            )
            .expect("shape"),
        )
    };
    vec![
        SchemaOp::CreateGraph(GraphSchema {
            key: key("g"),
            display_name: "G".into(),
            created_at_us: 0,
        }),
        SchemaOp::CreateKeyType(KeyTypeDef {
            key: key("ordinal"),
            density: Density::Dense,
            axis: AxisKind::Ordinal,
        }),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("order_flow"),
                ModelClass::Finalizing,
                vec![
                    state("pending", "Pending", false, false),
                    state("approved", "Approved", true, false),
                    state("expired", "Expired", false, true),
                ],
                key("pending"),
            )
            .expect("model"),
        ),
        SchemaOp::CreateNodeType(NodeType {
            key: key("order"),
            display_name: "Order".into(),
            parent_type: None,
            state_model: key("order_flow"),
            attribute_sets: Vec::new(),
            key_type: key("ordinal"),
            state_locks: Vec::new(),
        }),
        transition(
            "approve",
            "pending",
            "approved",
            vec![ActorClass::Human],
            TransitionTiming {
                lag_ms: None,
                deadline_ms: Some(20),
                on_deadline: Some(key("expire")),
            },
        ),
        transition(
            "expire",
            "pending",
            "expired",
            Vec::new(),
            TransitionTiming::default(),
        ),
        role("all_scopes", &ALL),
    ]
}

/// `alpha` carries the deadline; `beta` the kernel fixture.
fn two_databases(dir: &Path, options: &KernelOptions) {
    let mut host = Host::open(dir).expect("the Host");
    host.create_database("alpha", options)
        .expect("create alpha");
    host.create_database("beta", options).expect("create beta");
    let mut ops = schema_ops();
    ops.push(role("all_scopes", &ALL));
    for (name, ops) in [("alpha", deadline_schema()), ("beta", ops)] {
        let (mut kernel, _) = host.open_database(name, options.clone()).expect("open");
        kernel
            .execute(0, &subject(), &Command::SchemaTxn { ops })
            .expect("schema");
        kernel
            .execute(
                0,
                &subject(),
                &Command::Grant {
                    grant: Grant {
                        role: key("all_scopes"),
                        subject: "alice".into(),
                        target: GrantTarget::Database,
                    },
                },
            )
            .expect("grant");
        kernel.close().expect("close");
    }
}

/// The Host directory's sibling `*.run/`: the socket's directory — runtime
/// is not data, and never `/tmp` itself (SPEC-02 §12.49).
/// The Host's run directory: beside its data — never inside it (SPEC-02
/// §12.49) — and gone with it (TASKS.md T-525).
fn run_dir(dir: &latticedb_tests::scratch::Scratch) -> PathBuf {
    let run = PathBuf::from(format!("{}.run", dir.path().display()));
    dir.also_removes(run.clone());
    run
}

/// The command for a Host directory whose configuration is the profile
/// with its paths placed for this test: the auth files beside the data (as
/// `write_auth_files` writes them), the socket in the run directory.
fn command_for(
    config: &HostConfig,
    dir: &latticedb_tests::scratch::Scratch,
    databases: &[&str],
) -> ServeCommand {
    let mut config = config.clone();
    config.host.data_dir = ".".into();
    config.network.listen_uds = run_dir(dir).join("latticedb.sock").display().to_string();
    config.auth.policy_table_path = "policies.toml".into();
    config.auth.verifier_path = "secrets.toml".into();
    config.auth.identity_map_path = "identity.toml".into();
    ServeCommand {
        located: latticedb::locate::Located::from_parts(config, dir.path(), dir.path()),
        databases: databases.iter().map(|d| d.to_string()).collect(),
    }
}

// -- a wire client ---------------------------------------------------------------

fn tlv(pairs: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut t = TlvMap::new();
    for (tag, value) in pairs {
        t.put(*tag, value.clone());
    }
    t.encode()
}

struct Client {
    conn: UnixStream,
    next: u64,
}

impl Client {
    fn send(&mut self, ft: FrameType, payload: Vec<u8>) {
        self.conn
            .write_all(&Frame::new(ft, payload).encode())
            .expect("send");
    }

    fn recv(&mut self) -> Frame {
        let mut header = [0u8; 5];
        self.conn.read_exact(&mut header).expect("a frame");
        let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
        let mut payload = vec![0u8; len];
        self.conn.read_exact(&mut payload).expect("the body");
        Frame::new(
            FrameType::from_byte(header[0]).expect("a known type"),
            payload,
        )
    }

    fn request(&mut self, ft: FrameType, payload: Vec<u8>) -> Frame {
        let mut t = TlvMap::decode(&payload).expect("tlv");
        t.put_u64(REQUEST_ID, self.next);
        self.next += 1;
        self.send(ft, t.encode());
        self.recv()
    }

    /// HELLO naming the database, PARAMS, AUTH (`uds_peer`), READY.
    fn connect(socket: &Path, database: &str) -> Self {
        let conn = UnixStream::connect(socket).expect("connect to the Host");
        conn.set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let mut client = Client { conn, next: 1 };
        client.send(
            FrameType::Hello,
            tlv(&[
                (REQUEST_ID, 1u64.to_le_bytes().to_vec()),
                (DATABASE, database.as_bytes().to_vec()),
                (
                    PROTOCOL_VERSION,
                    WIRE_PROTOCOL_VERSION.to_le_bytes().to_vec(),
                ),
                (CAPABILITIES, (PIPELINE | WATCH).to_le_bytes().to_vec()),
                (MAX_FRAME, (64 * 1024u64).to_le_bytes().to_vec()),
            ]),
        );
        let params = client.recv();
        assert_eq!(
            params.frame_type,
            FrameType::Params,
            "PARAMS for `{database}`"
        );
        client.send(
            FrameType::Auth,
            tlv(&[
                (REQUEST_ID, 2u64.to_le_bytes().to_vec()),
                (AUTH_METHOD, b"uds_peer".to_vec()),
                (AUTH_STEP, vec![1]),
            ]),
        );
        let ready = client.recv();
        assert_eq!(ready.frame_type, FrameType::Ready, "READY for `{database}`");
        let t = TlvMap::decode(&ready.payload).expect("tlv");
        assert!(t.get_u64(SESSION_ID).is_some(), "a session id");
        client
    }

    fn create(&mut self, graph: &str, node_type: &str) -> u32 {
        let ack = self.request(
            FrameType::CreateNode,
            tlv(&[
                (GRAPH, graph.as_bytes().to_vec()),
                (TYPE_KEY, node_type.as_bytes().to_vec()),
            ]),
        );
        assert_eq!(ack.frame_type, FrameType::Ack, "{ack:?}");
        let t = TlvMap::decode(&ack.payload).expect("tlv");
        let id = t.get(NODE).expect("the node id");
        u32::from_le_bytes([id[0], id[1], id[2], id[3]])
    }
}

// -- the tests -------------------------------------------------------------------

/// A deadline fires under the served Host: the clock loop advances journal
/// time on the profile's tick, the engine fires `expire`, and the session
/// that subscribed is woken — with no command of any client's. Both
/// registered databases are served, each on its own kernel; `stop` closes
/// them and the journal shows the firing.
#[test]
fn a_deadline_fires_under_the_served_host_clock() {
    let _alone = alone();
    let dir = test_host("deadline");
    let config = load_profile("dev").expect("dev profile");
    let options = kernel_options(&config, monotonic_clock());
    two_databases(&dir, &options);
    write_auth_files(&dir);
    let host = start(&command_for(&config, &dir, &[])).expect("the Host starts");
    assert_eq!(
        host.databases(),
        vec!["alpha".to_string(), "beta".to_string()],
        "every registered database, in key order"
    );
    assert_eq!(host.socket(), run_dir(&dir).join("latticedb.sock"));

    let mut on_beta = Client::connect(host.socket(), "beta");
    assert_eq!(on_beta.create("pm", "project"), 0, "beta's first node");
    let mut on_alpha = Client::connect(host.socket(), "alpha");
    let sub = on_alpha.request(FrameType::WatchSub, TlvMap::new().encode());
    assert_eq!(sub.frame_type, FrameType::Ack, "{sub:?}");
    let watch = TlvMap::decode(&sub.payload)
        .ok()
        .and_then(|t| t.get_u64(WATCH_ID))
        .expect("the watch id");
    let order = on_alpha.create("g", "order");
    assert_eq!(order, 0, "alpha's first node: another kernel");

    // The deadline is 20 ms of journal time away; the dev tick is 10 ms.
    // Nothing is sent on this connection until the event arrives.
    let by = Instant::now() + Duration::from_secs(10);
    let mut fired = None;
    while fired.is_none() {
        assert!(Instant::now() < by, "the deadline never fired");
        let left = by
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(1));
        on_alpha.conn.set_read_timeout(Some(left)).expect("timeout");
        let Some(frame) = on_alpha.recv_opt() else {
            continue;
        };
        // The creation's events come first; a keepalive PING may come too.
        if frame.frame_type != FrameType::Event {
            continue;
        }
        let t = TlvMap::decode(&frame.payload).expect("tlv");
        if t.get_u64(WATCH_ID) == Some(watch) && t.get_str(EVENT_TRANSITION) == Some("expire") {
            fired = Some(frame);
        }
    }
    host.stop().expect("the Host stops cleanly");
    // Closed by the Host: both reopen at once, and the journal shows it.
    let (alpha, _) = Kernel::open(&dir.join("alpha"), options.clone()).expect("alpha closed");
    assert_eq!(
        alpha
            .state()
            .machine()
            .state_key_of(NodeId(order))
            .expect("state"),
        key("expired"),
        "the deadline fired and was journaled"
    );
    assert!(
        alpha.logical_us() > 0,
        "journal time moved under the served clock"
    );
    alpha.close().expect("close");
    let (beta, _) = Kernel::open(&dir.join("beta"), options).expect("beta closed");
    assert_eq!(beta.state().arrays().len(), 1);
    beta.close().expect("close");
}

impl Client {
    /// A frame if one arrives before the read times out.
    fn recv_opt(&mut self) -> Option<Frame> {
        let mut header = [0u8; 5];
        match self.conn.read_exact(&mut header) {
            Ok(()) => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return None;
            }
            Err(e) => panic!("read: {e}"),
        }
        let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
        let mut payload = vec![0u8; len];
        self.conn.read_exact(&mut payload).expect("the body");
        Some(Frame::new(
            FrameType::from_byte(header[0]).expect("a known type"),
            payload,
        ))
    }
}

/// Committed units of a database's journal: the decoded records of each,
/// the commit record left out.
fn journal_units(dir: &Path) -> Vec<Vec<RecordData>> {
    let mut out = Vec::new();
    journal::recover(&dir.join("journal"), |txn| {
        out.push(
            txn.records
                .iter()
                .filter(|r| r.kind != RecordKind::Commit)
                .map(|r| Record::decode(r.kind, &r.payload).expect("decodes").data)
                .collect(),
        );
    })
    .expect("the journal recovers");
    out
}

fn standing_of(client: &mut Client) -> operator::Standing {
    let reply = client.request(FrameType::Status, TlvMap::new().encode());
    assert_eq!(reply.frame_type, FrameType::Ack, "{reply:?}");
    operator::decode_standing(&reply.payload).expect("STATUS's ACK")
}

/// An operator's `ADVANCE_TIME` over the wire (SPEC-02 §12.54, DEC-44). A
/// session holding `administer` moves journal time by its word; a deadline
/// on the way fires in the word's own unit, and the ACK lists exactly what
/// the journal holds for that unit. The Host's clock does not stop behind
/// the word: its next tick lands behind the journal, the clock follows, and
/// a deadline armed after the word still fires under the Host's ticks —
/// with no command of any client's.
#[test]
fn an_operators_advance_time_moves_journal_time_and_the_host_clock_follows() {
    let _alone = alone();
    let dir = test_host("operator-time");
    let config = load_profile("dev").expect("dev profile");
    let options = kernel_options(&config, monotonic_clock());
    two_databases(&dir, &options);
    write_auth_files(&dir);
    let host = start(&command_for(&config, &dir, &[])).expect("the Host starts");
    let mut on_alpha = Client::connect(host.socket(), "alpha");

    // A pending order, its deadline 20 ms of journal time away.
    let early = on_alpha.create("g", "order");
    // The operator's word: an hour of journal time, far ahead of the Host's
    // young clock.
    let hour = 3_600_000_000u64;
    let ack = on_alpha.request(
        FrameType::AdvanceTime,
        tlv(&[(op::TO_US, hour.to_le_bytes().to_vec())]),
    );
    assert_eq!(ack.frame_type, FrameType::Ack, "{ack:?}");
    let advanced = operator::decode_advanced(&ack.payload).expect("ADVANCE_TIME's ACK");
    assert_eq!(advanced.to_us, hour, "the time reached");
    // STATUS says journal time is where the word left it.
    assert_eq!(standing_of(&mut on_alpha).logical_us, hour);

    // Armed after the word: a second pending order, its deadline 20 ms from
    // the hour. The Host's next tick would land an hour behind the journal:
    // the clock follows the operator, and time passes the deadline with no
    // command of any client's.
    let late = on_alpha.create("g", "order");
    let by = Instant::now() + Duration::from_secs(10);
    loop {
        let now = standing_of(&mut on_alpha).logical_us;
        if now >= hour + 20_000 {
            break;
        }
        assert!(
            Instant::now() < by,
            "the Host's clock stopped at the operator's word: journal time is {now} µs"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    host.stop().expect("the Host stops cleanly");
    let (alpha, _) = Kernel::open(&dir.join("alpha"), options).expect("alpha closed");
    let state = |node: u32| {
        alpha
            .state()
            .machine()
            .state_key_of(NodeId(node))
            .expect("the node has a state")
    };
    assert_eq!(
        state(early),
        key("expired"),
        "the deadline on the way fired"
    );
    assert_eq!(
        state(late),
        key("expired"),
        "a deadline armed after the word fired under the Host's clock"
    );
    assert!(
        alpha.logical_us() >= hour + 20_000,
        "journal time passed the second deadline: {}",
        alpha.logical_us()
    );
    alpha.close().expect("close");

    // The ACK's `fired` is what the journal holds for the word's own unit:
    // whether the Host's tick or the operator's word met the first deadline
    // is the race of a live clock, and either way the reply is the journal's.
    let units = journal_units(&dir.join("alpha"));
    let unit = units
        .iter()
        .find(|unit| {
            matches!(
                unit.first(),
                Some(RecordData::AdvanceTime { to_us }) if *to_us == hour
            )
        })
        .expect("the operator's unit is journaled");
    let timer_fired = |unit: &[RecordData]| -> Vec<(u32, String)> {
        unit.iter()
            .filter_map(|record| match record {
                RecordData::Action {
                    node,
                    transition,
                    actor: ActorClass::Timer,
                    ..
                } => Some((*node, transition.to_string())),
                _ => None,
            })
            .collect()
    };
    assert_eq!(advanced.fired, timer_fired(unit));
    // And under an operator the word's record keeps the LSN a trusted
    // subject's would have had: the allow's record closes the unit.
    assert!(matches!(
        unit.last(),
        Some(RecordData::Authz { allow: true, .. })
    ));
}

/// The command line: the arguments it takes, the refusals it names.
#[test]
fn the_command_line_is_strict() {
    let _alone = alone();
    let a = |s: &str| s.to_string();
    let usage = |r: Result<ServeCommand, HostServeError>| match r {
        Err(HostServeError::Usage(text)) => text,
        other => panic!("a usage error, got {other:?}"),
    };
    // With no flag and no variable, the search order finds nothing here:
    // every place tried is named, with the way out.
    assert!(usage(parse_args(&[])).contains("no configuration found"));
    assert!(usage(parse_args(&[a("--host"), a("/h")])).contains("latticedb init"));
    assert!(
        usage(parse_args(&[
            a("--host"),
            a("/h"),
            a("--profile"),
            a("dev"),
            a("--config"),
            a("c.toml")
        ]))
        .contains("alternatives")
    );
    assert!(
        usage(parse_args(&[
            a("--host"),
            a("/h"),
            a("--profile"),
            a("nope"),
            a("--wat"),
            a("x")
        ]))
        .contains("unknown argument `--wat`")
    );
    assert!(usage(parse_args(&[a("--host")])).contains("takes a value"));
    let ok = parse_args(&[
        a("--host"),
        a("/h"),
        a("--profile"),
        a("laptop"),
        a("--database"),
        a("one"),
        a("-d"),
        a("two"),
    ])
    .expect("a command");
    assert_eq!(ok.located.data_dir, PathBuf::from("/h"));
    assert_eq!(ok.located.data_source, latticedb::locate::DataSource::Flag);
    assert_eq!(
        *ok.located.config(),
        load_profile("laptop").expect("profile")
    );
    assert_eq!(ok.databases, vec!["one".to_string(), "two".to_string()]);
    // `--dir` is the flag's name; `--host` its older one; both is one too many.
    let both = usage(parse_args(&[
        a("--host"),
        a("/h"),
        a("--dir"),
        a("/other"),
        a("--profile"),
        a("dev"),
    ]));
    assert!(both.contains("names the data directory once"), "{both}");
    assert!(SERVE_USAGE.contains("--database <key>"));
    assert_eq!(THREADS_SESSION_CEILING, 4096);
}

/// SPEC-02 §12.26: a profile above the threads ceiling is refused by name —
/// never served below its target; an unregistered key and a missing policy
/// file are refused by name too.
#[test]
fn a_profile_above_the_ceiling_an_unknown_key_and_a_missing_file_are_refused() {
    let _alone = alone();
    let dir = test_host("refusals");
    let mut config = load_profile("dev").expect("dev profile");
    config.network.session_target = THREADS_SESSION_CEILING + 1;
    config.validate().expect("still a legal config");
    match start(&command_for(&config, &dir, &[])).map(|_| ()) {
        Err(HostServeError::SessionTarget { target, ceiling }) => {
            assert_eq!(
                (target, ceiling),
                (THREADS_SESSION_CEILING + 1, THREADS_SESSION_CEILING)
            );
            let text = HostServeError::SessionTarget { target, ceiling }.to_string();
            assert!(text.contains("§12.24") && text.contains("§12.26"), "{text}");
        }
        other => panic!("refused by §12.26, got {other:?}"),
    }

    let config = load_profile("dev").expect("dev profile");
    let options = kernel_options(&config, monotonic_clock());
    match start(&command_for(&config, &dir, &["ghost"])).map(|_| ()) {
        Err(HostServeError::Host(text)) => {
            assert!(text.contains("`ghost` is not registered"), "{text}")
        }
        other => panic!("refused by name, got {other:?}"),
    }
    two_databases(&dir, &options);
    write_auth_files(&dir);
    std::fs::remove_file(dir.join("policies.toml")).expect("no policy table");
    match start(&command_for(&config, &dir, &[])).map(|_| ()) {
        Err(HostServeError::Config(text)) => {
            assert!(text.contains("auth.policy_table_path"), "{text}")
        }
        other => panic!("the missing file is named, got {other:?}"),
    }
    // The identity map is read too: an empty subject is refused.
    write_auth_files(&dir);
    std::fs::write(dir.join("identity.toml"), "[uds]\n\"1\" = \"\"\n").expect("a bad map");
    match start(&command_for(&config, &dir, &[])).map(|_| ()) {
        Err(HostServeError::Config(text)) => assert!(text.contains("identity map"), "{text}"),
        other => panic!("the identity map is validated, got {other:?}"),
    }
    // An identity map naming this user lets the Host up; a bad one is
    // refused before any listener starts.
    write_auth_files(&dir);
    let host = start(&command_for(&config, &dir, &["beta"])).expect("one database only");
    assert_eq!(host.databases(), vec!["beta".to_string()]);
    host.stop().expect("stop");
}

/// The auth files reach the engine: the identity map names this user as
/// `alice`, whose grant admits a write; the secrets file's subject is a
/// verifier, never a password; the threshold and the cooldown are the
/// config's.
#[test]
fn the_identity_map_and_the_secrets_file_reach_the_engine() {
    let _alone = alone();
    let config = load_profile("dev").expect("dev profile");
    // The engine alone: the files are all it reads.
    let files = test_host("auth-files-engine");
    write_auth_files(&files);
    // The auth files this test wrote beside the data, as the configuration
    // names them: relative, so relative to the file's directory (§12.49).
    let mut config = config;
    config.auth.policy_table_path = "policies.toml".into();
    config.auth.verifier_path = "secrets.toml".into();
    config.auth.identity_map_path = "identity.toml".into();
    let located = latticedb::locate::Located::from_parts(config.clone(), &files, &files);
    let engine = load_auth_engine(&located, &config).expect("the engine from the files");
    assert_eq!(
        engine
            .uds_map
            .get(&my_uid().to_string())
            .map(String::as_str),
        Some("alice"),
        "the identity map, by uid"
    );
    let verifier = engine
        .scram_verifiers
        .get("alice")
        .expect("the secrets file's subject");
    assert!(
        !format!("{verifier:?}").contains("s3cret"),
        "a verifier, never the password"
    );
    assert_eq!(engine.failure_threshold, config.auth.failure_threshold);
    assert_eq!(engine.failure_cooldown_ms, config.auth.failure_cooldown_ms);
    // A missing secrets file is a host without subjects, not an error.
    std::fs::remove_file(files.join("secrets.toml")).expect("no secrets");
    let engine = load_auth_engine(&located, &config).expect("still an engine");
    assert!(engine.scram_verifiers.is_empty());

    // Through the listener: the identity map names this user `alice`, whose
    // grant in `beta` admits a write.
    let dir = test_host("auth-files-served");
    two_databases(&dir, &kernel_options(&config, monotonic_clock()));
    write_auth_files(&dir);
    let host = start(&command_for(&config, &dir, &[])).expect("the Host starts");
    let mut alice = Client::connect(host.socket(), "beta");
    assert_eq!(
        alice.create("pm", "project"),
        0,
        "alice's grant admits the write"
    );
    host.stop().expect("stop");
}

/// The binary: `latticedb serve` opens the registry, serves, and SIGTERM
/// ends it with status 0 — the write is in the journal and the database's
/// lock is released; with no arguments it prints its usage and fails.
#[test]
fn the_binary_serves_and_stops_on_sigterm() {
    let _alone = alone();
    let dir = test_host("binary");
    let config = load_profile("dev").expect("dev profile");
    let options = kernel_options(&config, monotonic_clock());
    two_databases(&dir, &options);
    write_auth_files(&dir);

    // Through the evidence recorder (TASKS.md T-509): the binary's own log is
    // kept beside this test when a report run asks for it.
    // The portable layout on the binary: `--dir` names the data and the
    // configuration beside it is taken (SPEC-02 §12.49).
    let config = command_for(&config, &dir, &[]).located;
    std::fs::write(
        dir.join("config.toml"),
        config.config().to_toml().expect("the file"),
    )
    .expect("the configuration beside the data");
    let argv = [
        env!("CARGO_BIN_EXE_latticedb").to_string(),
        "serve".to_string(),
        "--dir".to_string(),
        dir.to_string_lossy().into_owned(),
    ];
    let child = latticedb_tests::evidence::start(&argv, |command| {
        command
            .env("NO_COLOR", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    })
    .expect("the binary");
    let socket = run_dir(&dir).join("latticedb.sock");
    let by = Instant::now() + Duration::from_secs(30);
    let mut client = loop {
        if let Ok(conn) = UnixStream::connect(&socket) {
            conn.set_read_timeout(Some(Duration::from_secs(10)))
                .expect("timeout");
            let mut client = Client { conn, next: 1 };
            client.send(
                FrameType::Hello,
                tlv(&[
                    (REQUEST_ID, 1u64.to_le_bytes().to_vec()),
                    (DATABASE, b"beta".to_vec()),
                    (
                        PROTOCOL_VERSION,
                        WIRE_PROTOCOL_VERSION.to_le_bytes().to_vec(),
                    ),
                    (CAPABILITIES, (PIPELINE | WATCH).to_le_bytes().to_vec()),
                    (MAX_FRAME, (64 * 1024u64).to_le_bytes().to_vec()),
                ]),
            );
            if client.recv().frame_type == FrameType::Params {
                client.send(
                    FrameType::Auth,
                    tlv(&[
                        (REQUEST_ID, 2u64.to_le_bytes().to_vec()),
                        (AUTH_METHOD, b"uds_peer".to_vec()),
                        (AUTH_STEP, vec![1]),
                    ]),
                );
                let ready = client.recv();
                assert_eq!(ready.frame_type, FrameType::Ready, "READY from the binary");
                break client;
            }
        }
        assert!(Instant::now() < by, "the binary never listened");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(client.create("pm", "project"), 0);

    // SIGTERM: a clean stop.
    let rc = unsafe { libc::kill(i32::try_from(child.id()).expect("a pid"), libc::SIGTERM) };
    assert_eq!(rc, 0, "the signal was sent");
    let out = child.wait_with_output().expect("the binary ends");
    assert!(
        out.status.success(),
        "status {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("serving alpha, beta"), "{stdout}");
    assert!(stdout.contains("latticedb.sock"), "{stdout}");
    assert!(!socket.exists(), "the socket goes with the Host");

    let (beta, _) = Kernel::open(&dir.join("beta"), options).expect("the lock was released");
    assert_eq!(
        beta.state().arrays().len(),
        1,
        "the write is in the journal"
    );
    beta.close().expect("close");

    let out =
        latticedb_tests::evidence::output(&[env!("CARGO_BIN_EXE_latticedb"), "serve"], |command| {
            command.output()
        })
        .expect("the binary");
    assert!(!out.status.success(), "no arguments: a failure");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no configuration found") && stderr.contains("latticedb init"),
        "every place tried and the way out: {stderr}"
    );
}

/// §12.41: `network.listen_admin` starts the admin plane over the data
/// plane's own TLS files with a client certificate mandatory — a missing
/// certificate or client CA file names its key, and the Host does not
/// start; with the files the listener is there, and it is absent when the
/// key is empty.
#[test]
fn the_admin_listener_follows_the_config_and_needs_the_tls_files() {
    let _alone = alone();
    fn write_tls_files(dir: &Path) -> (&'static str, &'static str, &'static str) {
        use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, KeyPair};
        let key = KeyPair::generate().expect("a server key");
        let mut params = CertificateParams::new(vec!["localhost".to_string()]).expect("params");
        params
            .extended_key_usages
            .push(ExtendedKeyUsagePurpose::ServerAuth);
        let cert = params.self_signed(&key).expect("a self-signed certificate");
        std::fs::write(dir.join("server-cert.pem"), cert.pem()).expect("the certificate");
        std::fs::write(dir.join("server-key.pem"), key.serialize_pem()).expect("the key");
        std::fs::write(dir.join("client-ca.pem"), cert.pem()).expect("the CA");
        ("server-cert.pem", "server-key.pem", "client-ca.pem")
    }

    let dir = test_host("admin-listener");
    let config = load_profile("dev").expect("dev profile");
    let options = kernel_options(&config, monotonic_clock());
    two_databases(&dir, &options);
    write_auth_files(&dir);
    let mut config = config;
    config.network.listen_admin = "127.0.0.1:0".into();
    match start(&command_for(&config, &dir, &[])).map(|_| ()) {
        Err(HostServeError::Config(text)) => {
            assert!(text.contains("auth.tls_cert_file"), "{text}")
        }
        other => panic!("the missing certificate is named, got {other:?}"),
    }

    // A certificate without the client CA: the admin listener never starts
    // weaker than mTLS.
    let (cert, key, ca) = write_tls_files(&dir);
    config.auth.tls_cert_file = cert.into();
    config.auth.tls_key_file = key.into();
    match start(&command_for(&config, &dir, &[])).map(|_| ()) {
        Err(HostServeError::Config(text)) => {
            assert!(text.contains("auth.tls_ca_file"), "{text}")
        }
        other => panic!("the missing client CA is named, got {other:?}"),
    }

    config.auth.tls_ca_file = ca.into();
    let running =
        start(&command_for(&config, &dir, &[])).expect("the Host starts with its admin listener");
    assert!(running.admin_address().is_some(), "the admin plane listens");
    running.stop().expect("stop");

    config.network.listen_admin.clear();
    let running =
        start(&command_for(&config, &dir, &[])).expect("the Host starts without an admin plane");
    assert!(running.admin_address().is_none(), "no key, no listener");
    running.stop().expect("stop");
}
