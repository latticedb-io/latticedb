//! T-517 — the default manifest generator (TASKS.md; SPEC-02 §12.46, DEC-46).
//! From an EMPTY directory with the binaries only: `latticedb init` writes
//! what a Host needs to start, `latticedb serve` starts from it, and a
//! client of the wire is answered — no file written by hand.
//!
//! The client is the repository's own wire client — the socket tests'
//! harness — over the real socket: SCRAM as the first subject, a schema
//! txn, a write and a read against the real `latticedb serve` binary. The
//! tool's own connection over the wire is T-516's (TASKS.md, T-517's
//! rule-10 re-read).

#![allow(dead_code, unused_imports)]

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

// The repository's wire client, as the socket tests use it (its facts are
// TASKS.md's: do not re-derive them). `lattice-client` (T-514) will be its
// product form.
include!("support/harness.rs");

use lattice_schema::key::Key;
use latticedb::config::parse_config;
use latticedb::config::profiles::load_profile;
use latticedb::host::Host;
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use std::net::TcpListener;
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static SEQ: AtomicU64 = AtomicU64::new(0);

const PASSWORD: &str = "the first subject's password";

fn root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .is_ok_and(|s| s.lines().any(|l| l.starts_with("Uid:\t0\t")))
}

fn scratch(name: &str) -> PathBuf {
    // Absent: every file below is the binaries' own.
    let dir = std::env::temp_dir().join(format!(
        "latticedb-init-{name}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn run(args: &[&str], dir: Option<&Path>, stdin: &str) -> (i32, String, String) {
    // Through the evidence recorder (TASKS.md T-509).
    let argv: Vec<String> = std::iter::once(env!("CARGO_BIN_EXE_latticedb").to_string())
        .chain(args.iter().map(|s| (*s).to_string()))
        .collect();
    let out = latticedb_tests::evidence::output(&argv, |command| {
        if let Some(dir) = dir {
            command.current_dir(dir);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child
                    .stdin
                    .take()
                    .unwrap_or_else(|| panic!("stdin pipe"))
                    .write_all(stdin.as_bytes())?;
                child.wait_with_output()
            })
    })
    .expect("the binary spawns");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// `latticedb init --host <dir> <args> --password-stdin`, the password on stdin.
fn init(dir: &Path, args: &[&str], password: &str) -> (i32, String, String) {
    let host = dir.to_string_lossy().into_owned();
    let mut all: Vec<&str> = vec!["init", "--host", &host];
    all.extend_from_slice(args);
    all.extend(["--password-stdin"]);
    run(&all, None, password)
}

/// The Host binary over the directory, started and left running until
/// its socket answers.
fn start_host(dir: &Path, args: &[&str]) -> latticedb_tests::evidence::Spawned {
    let mut argv = vec![
        env!("CARGO_BIN_EXE_latticedb").to_string(),
        "serve".to_string(),
        "--host".to_string(),
        dir.to_string_lossy().into_owned(),
    ];
    argv.extend(args.iter().map(|s| (*s).to_string()));
    let child = start_binary(&argv);
    let socket = dir.join("latticedb.sock");
    wait_socket(&socket);
    child
}

/// The Host binary started and left running, its log plain (a coloured line
/// is not the line the Host wrote).
fn start_binary(argv: &[String]) -> latticedb_tests::evidence::Spawned {
    latticedb_tests::evidence::start(argv, |command| {
        command
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    })
    .expect("the binary")
}

fn wait_socket(socket: &Path) {
    let by = Instant::now() + Duration::from_secs(30);
    loop {
        if UnixStream::connect(socket).is_ok() {
            return;
        }
        assert!(Instant::now() < by, "{} never answered", socket.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// SIGTERM: a clean stop; what the binary printed.
fn stop(child: latticedb_tests::evidence::Spawned) -> Output {
    let pid = i32::try_from(child.id()).expect("a pid");
    // SAFETY: the pid is the child this test started and still owns.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let out = child.wait_with_output().expect("the binary ends");
    assert!(
        out.status.success(),
        "status {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

// -- a client of the wire, on the harness's own client code ----------------------

fn hello_as(conn: &mut Conn, database: &str, caps: u64) -> TlvMap {
    conn.send(
        FrameType::Hello,
        &tlv(&[
            (REQUEST_ID, u64le(1)),
            (DATABASE, database.as_bytes().to_vec()),
            (PROTOCOL_VERSION, u32le(WIRE_PROTOCOL_VERSION)),
            (CAPABILITIES, u64le(caps)),
            (MAX_FRAME, u64le(64 * 1024)),
        ]),
    );
    let params = conn.recv().expect("PARAMS");
    assert_eq!(
        params.frame_type,
        FrameType::Params,
        "{}",
        describe(&params)
    );
    decode(&params)
}

/// READY from a connection that sent its HELLO — or the refusal.
fn session_on(conn: Conn, user: &str, password: &str) -> Session {
    let mut conn = conn;
    let mut frames = scram(&mut conn, &mut ScramClient::new(user, password));
    let last = frames.pop().expect("READY or ERROR");
    assert_eq!(last.frame_type, FrameType::Ready, "{}", describe(&last));
    let r = decode(&last);
    let credit = granted_credit(&r);
    Session {
        conn,
        session_id: r.get_u64(SESSION_ID).expect("a session id"),
        secret: r.get(SESSION_SECRET).expect("the session secret").to_vec(),
        token: r.get(RESUME_TOKEN).unwrap_or(&[]).to_vec(),
        next: 1,
        early: Vec::new(),
        notices: Vec::new(),
        credit,
        credit_floor: credit / 2,
        auto_renew: true,
    }
}

fn uds_session(socket: &Path, database: &str, user: &str, password: &str) -> Session {
    let mut conn = Conn::uds(socket);
    hello_as(&mut conn, database, PIPELINE | WATCH);
    session_on(conn, user, password)
}

/// AUTH on the socket with `password`: the refusal's code.
fn refused_code(socket: &Path, database: &str, user: &str, password: &str) -> u16 {
    let mut conn = Conn::uds(socket);
    hello_as(&mut conn, database, PIPELINE | WATCH);
    let frames = scram(&mut conn, &mut ScramClient::new(user, password));
    error_of(frames.last().expect("an ERROR")).0
}

/// A TLS client's configuration that trusts the generated certificate as
/// its own anchor — what a client of `verify_ca` / `verify_full` holds.
fn trusting(cert: &Path) -> Arc<rustls::ClientConfig> {
    use rustls::pki_types::pem::PemObject;
    let der = rustls::pki_types::CertificateDer::from_pem_file(cert).expect("the certificate");
    let mut roots = rustls::RootCertStore::empty();
    roots.add(der).expect("the anchor");
    let builder = rustls::ClientConfig::builder_with_provider(latticedb::tls::provider())
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .expect("the versions");
    Arc::new(builder.with_root_certificates(roots).with_no_client_auth())
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    listener.local_addr().expect("the address").port()
}

/// A schema a node can be created under: a graph, a key type, an endless
/// model with one state, and a root node type.
fn schema() -> Vec<SchemaOp> {
    let key = |k: &str| Key::parse(k).expect("key");
    vec![
        SchemaOp::CreateGraph(GraphSchema {
            key: key("things"),
            display_name: "Things".into(),
            created_at_us: 0,
        }),
        SchemaOp::CreateKeyType(KeyTypeDef {
            key: key("ordinal"),
            density: Density::Dense,
            axis: AxisKind::Ordinal,
        }),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("thing_life"),
                ModelClass::Endless,
                vec![State {
                    key: key("live"),
                    name: "Live".into(),
                    success_terminal: false,
                    failure_terminal: false,
                }],
                key("live"),
            )
            .expect("the model"),
        ),
        SchemaOp::CreateNodeType(NodeType {
            key: key("thing"),
            display_name: "Thing".into(),
            parent_type: None,
            state_model: key("thing_life"),
            attribute_sets: Vec::new(),
            key_type: key("ordinal"),
            state_locks: Vec::new(),
        }),
    ]
}

/// A node created over the wire: its id.
fn create_thing(session: &mut Session) -> u32 {
    let created = session.request(
        FrameType::CreateNode,
        tlv(&[
            (w::GRAPH, b"things".to_vec()),
            (w::TYPE_KEY, b"thing".to_vec()),
        ]),
    );
    assert_eq!(created.frame_type, FrameType::Ack, "{}", describe(&created));
    get_u32(&decode(&created), NODE).expect("the node id")
}

// -- the acceptance ---------------------------------------------------------------

/// From an empty directory, with the binaries only: `init` writes what a
/// Host needs, `serve` starts from it with no flag, and a client of the
/// wire is answered — the first subject holds every scope on the first
/// database: a schema txn, a write and a read. The UDS rule is SCRAM: the
/// right password is a session, the wrong one the generic refusal.
#[test]
fn from_an_empty_directory_init_then_serve_answers_a_wire_client() {
    let dir = scratch("empty");
    let (code, out, err) = init(&dir, &[], PASSWORD);
    assert_eq!(code, 0, "{err}");
    for name in [
        "config.toml",
        "databases.toml",
        "demo",
        "policies.toml",
        "secrets.toml",
        "identity.toml",
    ] {
        assert!(dir.join(name).exists(), "`{name}` was not written:\n{out}");
    }
    assert!(
        !dir.join("tls").exists(),
        "no TCP listener was asked for: no certificate"
    );
    let config = parse_config(&text(&dir.join("config.toml"))).expect("config.toml parses");
    assert_eq!(
        config,
        load_profile("dev").expect("dev"),
        "the profile, as a file"
    );
    assert_eq!(
        Host::open(&dir).expect("a Host").list().len(),
        1,
        "the registry holds the first database"
    );
    assert!(
        out.contains(&format!("latticedb serve --host {}", dir.display()))
            && out.contains("demo")
            && out.contains("admin")
            && out.contains("scram_sha_256")
            // The way to a second subject names the Host's own secrets file:
            // the tool resolves a config's relative paths against the
            // working directory, so the hint holds from any directory.
            && out.contains(&format!(
                "--secrets {} user create <name>",
                dir.join("secrets.toml").display()
            )),
        "how to start and how to connect:\n{out}"
    );

    let child = start_host(&dir, &[]);
    let socket = dir.join("latticedb.sock");
    let mut session = uds_session(&socket, "demo", "admin", PASSWORD);

    // `administer`, through the first grant: a schema txn.
    let Answer::Ack(ack) = session.read(FrameType::SchemaTxn, ops_frame(&schema())) else {
        panic!("SCHEMA_TXN is answered with an ACK");
    };
    assert!(ack.get_u64(REQUEST_ID).is_some(), "{ack:?}");
    // A write, and a read of what it wrote.
    let node = create_thing(&mut session);
    let Answer::Ack(read) = session.read(FrameType::NodeRead, tlv(&[(R_NODE, u32le(node))])) else {
        panic!("NODE_READ is an ACK");
    };
    assert_eq!(
        read.get_u64(R_NODE),
        Some(u64::from(node)),
        "the node read back"
    );
    assert_eq!(read.get_str(0x006A), Some("thing"), "the type by key");
    session.bye();

    // The first rule is SCRAM: the wrong password is the generic refusal.
    assert_eq!(
        refused_code(&socket, "demo", "admin", "not the password"),
        codes::AUTH_FAILED
    );

    let out = stop(child);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("serving demo"),
        "{:?}",
        out.stdout
    );
    assert!(!socket.exists(), "the socket goes with the Host");

    // What the client wrote is in the journal of the first database.
    let (kernel, _) = Kernel::open(
        &dir.join("demo"),
        kernel_options(&config, monotonic_clock()),
    )
    .expect("the lock was released");
    assert_eq!(kernel.state().arrays().len(), 1, "the node is there");
    let catalog = kernel.state().catalog();
    let owner = catalog
        .roles
        .get(&Key::parse("owner").expect("key"))
        .expect("the role");
    assert_eq!(owner.scopes.len(), 5, "every scope");
    assert!(
        catalog
            .grants
            .iter()
            .any(|g| g.role.as_str() == "owner" && g.subject == "admin"),
        "the first grant: {:?}",
        catalog.grants
    );
    kernel.close().expect("close");
}

/// A TCP listener is asked for with `--tcp <ip:port>`: the configuration
/// names it, a self-signed certificate is generated for development — said
/// so — and the rule under the listener requires TLS. Plaintext AUTH is the
/// generic refusal; under STARTTLS a client that trusts the generated
/// certificate is a session.
#[test]
fn a_tcp_listener_asked_for_gets_a_development_certificate_and_requires_tls() {
    let dir = scratch("tcp");
    let addr = SocketAddr::from(([127, 0, 0, 1], free_port()));
    let (code, out, err) = init(&dir, &["--tcp", &addr.to_string()], PASSWORD);
    assert_eq!(code, 0, "{err}");
    let cert = dir.join("tls/server-cert.pem");
    let key = dir.join("tls/server-key.pem");
    assert!(cert.is_file() && key.is_file(), "{out}");
    if !root() {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&key)
            .expect("the key")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the key is the owner's alone");
    }
    let config = parse_config(&text(&dir.join("config.toml"))).expect("config.toml parses");
    assert_eq!(config.network.listen_tcp, addr.to_string());
    assert_eq!(config.auth.tls_cert_file, "tls/server-cert.pem");
    assert_eq!(config.auth.tls_key_file, "tls/server-key.pem");
    assert_eq!(
        config.auth.tls_ca_file, "",
        "no client certificate is verified"
    );
    assert!(
        out.contains("SELF-SIGNED")
            && out.contains("development")
            && out.contains(&addr.to_string()),
        "the certificate is said to be what it is:\n{out}"
    );
    let policy = text(&dir.join("policies.toml"));
    assert!(
        policy.contains("listener = \"tcp\"") && policy.contains("tls = \"require\""),
        "the TCP rule requires TLS:\n{policy}"
    );

    let child = start_host(&dir, &[]);

    // Plaintext AUTH, STARTTLS offered or not: the rule requires TLS.
    for caps in [PIPELINE | WATCH, PIPELINE | WATCH | STARTTLS_CAP] {
        let mut conn = Conn::tcp(addr);
        hello_as(&mut conn, "demo", caps);
        let frames = scram(&mut conn, &mut ScramClient::new("admin", PASSWORD));
        assert_eq!(
            error_of(frames.last().expect("an ERROR")).0,
            codes::AUTH_FAILED
        );
    }

    // STARTTLS (§12.25), then SCRAM over TLS, trusting the generated file.
    let mut conn = Conn::tcp(addr);
    let params = hello_as(&mut conn, "demo", (PIPELINE | WATCH) | STARTTLS_CAP);
    assert!(
        params
            .get_u64(CAPABILITIES)
            .is_some_and(|c| c & STARTTLS_CAP != 0),
        "PARAMS grants STARTTLS: {params:?}"
    );
    conn.send(FrameType::StartTls, &tlv(&[]));
    let mut session = session_on(conn.start_tls(trusting(&cert)), "admin", PASSWORD);
    assert_eq!(session.conn.tls_version(), rustls::ProtocolVersion::TLSv1_3);
    let Answer::Ack(_) = session.read(FrameType::SchemaTxn, ops_frame(&schema())) else {
        panic!("SCHEMA_TXN is answered with an ACK");
    };
    assert_eq!(create_thing(&mut session), 0);
    session.bye();

    // The wrong password over TLS: the generic refusal, as on UDS.
    let mut conn = Conn::tcp(addr);
    hello_as(&mut conn, "demo", (PIPELINE | WATCH) | STARTTLS_CAP);
    conn.send(FrameType::StartTls, &tlv(&[]));
    let mut conn = conn.start_tls(trusting(&cert));
    let frames = scram(
        &mut conn,
        &mut ScramClient::new("admin", "not the password"),
    );
    assert_eq!(
        error_of(frames.last().expect("an ERROR")).0,
        codes::AUTH_FAILED
    );

    stop(child);
}

/// Every refusal by name, and a refused `init` leaves the directory as it
/// found it: nothing is written on a bad key, a bad address, an unknown
/// profile or a missing password.
#[test]
fn init_refuses_by_name_and_writes_nothing_when_refused() {
    let dir = scratch("refusals");
    std::fs::create_dir_all(&dir).expect("the directory");

    let (code, out, err) = init(&dir, &["--database", "Bad-Key"], PASSWORD);
    assert_eq!(code, 1, "{err}");
    assert!(out.is_empty());
    assert!(
        err.contains("`Bad-Key` is not a valid database key"),
        "{err}"
    );

    let (code, _, err) = init(&dir, &["--subject", "Bad Key"], PASSWORD);
    assert_eq!(code, 1);
    assert!(
        err.contains("`Bad Key` is not a valid subject name"),
        "{err}"
    );

    let (code, _, err) = init(&dir, &["--profile", "production"], PASSWORD);
    assert_eq!(code, 1);
    assert!(
        err.contains("unknown profile `production`")
            && err.contains("dev, laptop, server, analytics"),
        "{err}"
    );

    for address in ["nope", "127.0.0.1", "127.0.0.1:0", "[::1]"] {
        let (code, _, err) = init(&dir, &["--tcp", address], PASSWORD);
        assert_eq!(code, 1, "{address}");
        assert!(
            err.contains(address) && err.contains("--tcp"),
            "{address}: {err}"
        );
    }
    // A development Host listens on one address: never on every interface,
    // with a self-signed certificate and a subject that owns the database.
    for address in ["0.0.0.0:5432", "[::]:5432"] {
        let (code, _, err) = init(&dir, &["--tcp", address], PASSWORD);
        assert_eq!(code, 1, "{address}");
        assert!(
            err.contains(address) && err.contains("every interface"),
            "{address}: {err}"
        );
    }

    let (code, _, err) = init(&dir, &[], "");
    assert_eq!(code, 1);
    assert!(
        err.contains("--password-stdin needs a password on stdin"),
        "{err}"
    );
    // An empty line is an empty password: refused, like a missing one.
    let (code, _, err) = init(&dir, &[], "\n");
    assert_eq!(code, 1);
    assert!(
        err.contains("the first subject's password must not be empty"),
        "{err}"
    );

    let (code, _, err) = init(&dir, &["--nope", "x"], PASSWORD);
    assert_eq!(code, 1);
    assert!(
        err.contains("unknown argument `--nope`") && err.contains("latticedb init"),
        "{err}"
    );

    // The Host directory keeps `tls/` for its certificate.
    let (code, _, err) = init(&dir, &["--database", "tls"], PASSWORD);
    assert_eq!(code, 1);
    assert!(err.contains("`tls` is not a database key here"), "{err}");

    // The usage, on its own: every flag; and a missing directory or value.
    let (code, out, err) = run(&["init", "--help"], None, "");
    assert_eq!(code, 0, "{err}");
    for flag in [
        "--host",
        "--profile",
        "--database",
        "--subject",
        "--tcp",
        "--password-stdin",
    ] {
        assert!(
            flag == "--password-stdin" || out.contains(&format!("{flag} <")),
            "{flag} is not in the usage:\n{out}"
        );
    }
    assert!(
        out.contains("--password-stdin    the first subject's password"),
        "{out}"
    );
    let (code, _, err) = run(&["init"], None, "");
    assert_eq!(code, 1);
    assert!(err.contains("--host <dir> is required"), "{err}");
    let (code, _, err) = run(&["init", "--host"], None, "");
    assert_eq!(code, 1);
    assert!(err.contains("--host takes a value"), "{err}");

    // Nothing of the above wrote a byte.
    assert_eq!(
        std::fs::read_dir(&dir).expect("the directory").count(),
        0,
        "a refused init leaves the directory as it found it"
    );

    // A directory that is not empty is refused by name, and touched.
    let busy = scratch("busy");
    std::fs::create_dir_all(&busy).expect("the directory");
    std::fs::write(busy.join("notes.txt"), "keep me").expect("a file");
    let (code, _, err) = init(&busy, &[], PASSWORD);
    assert_eq!(code, 1);
    assert!(
        err.contains("not empty") && err.contains("notes.txt"),
        "{err}"
    );
    assert_eq!(text(&busy.join("notes.txt")), "keep me");
    assert_eq!(std::fs::read_dir(&busy).expect("the directory").count(), 1);

    // An initialized Host is not initialized twice: refused by name, and
    // what the first init wrote is as it was.
    let done = scratch("twice");
    assert_eq!(init(&done, &[], PASSWORD).0, 0);
    let secrets = std::fs::read(done.join("secrets.toml")).expect("the secrets file");
    let (code, out, err) = init(&done, &[], "another password");
    assert_eq!(code, 1);
    assert!(out.is_empty());
    assert!(err.contains("is not empty"), "{err}");
    assert_eq!(
        std::fs::read(done.join("secrets.toml")).expect("the secrets file"),
        secrets,
        "the first subject's verifier is untouched"
    );
    let mut names: Vec<String> = std::fs::read_dir(&done)
        .expect("the directory")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "HOST.lock",
            "config.toml",
            "databases.toml",
            "demo",
            "identity.toml",
            "policies.toml",
            "secrets.toml",
        ],
        "the set init writes, the Host's lock beside it, and nothing else"
    );
}

/// `serve` needs no flag over an initialized directory: it reads
/// `<dir>/config.toml`. A `--profile` or a `--config` still overrides it —
/// explicitly, and the log says so; a directory that was never initialized
/// names the command that does it.
#[test]
fn serve_reads_the_generated_config_and_a_flag_overrides_it_explicitly() {
    let dir = scratch("override");
    assert_eq!(init(&dir, &[], PASSWORD).0, 0);

    // The generated file names `latticedb.sock`: test 1 connected there.
    // Another file names another socket: the flag wins, and the log says so.
    let other_dir = scratch("other-config");
    std::fs::create_dir_all(&other_dir).expect("the directory");
    let other = other_dir.join("other.toml");
    std::fs::write(
        &other,
        latticedb::config::profiles::DEV_TOML.replace(
            "listen_uds = \"latticedb.sock\"",
            "listen_uds = \"other.sock\"",
        ),
    )
    .expect("another config");
    let argv = vec![
        env!("CARGO_BIN_EXE_latticedb").to_string(),
        "serve".to_string(),
        "--host".to_string(),
        dir.to_string_lossy().into_owned(),
        "--config".to_string(),
        other.to_string_lossy().into_owned(),
    ];
    let child = start_binary(&argv);
    let other_socket = dir.join("other.sock");
    let by = Instant::now() + Duration::from_secs(30);
    while !other_socket.exists() {
        assert!(Instant::now() < by, "the other socket never appeared");
        std::thread::sleep(Duration::from_millis(20));
    }
    wait_socket(&other_socket);
    assert!(
        !dir.join("latticedb.sock").exists(),
        "the flag's file names the socket, not the generated one"
    );
    let out = stop(child);
    let log = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        log.contains(&format!("source=--config {}", other.display()))
            && log.contains(&format!(
                "overrides=\"{}\"",
                dir.join("config.toml").display()
            )),
        "the override is said in the log:\n{log}"
    );

    // The generated file, by no flag at all: its socket — and nothing was
    // overridden.
    let child = start_host(&dir, &[]);
    let out = stop(child);
    let log = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        log.contains("host.config")
            && log.contains(&format!("source={}", dir.join("config.toml").display()))
            && !log.contains("overrides="),
        "the generated file is the config, overridden by nothing:\n{log}"
    );

    // Never initialized: the way out is named.
    let empty = scratch("never");
    std::fs::create_dir_all(&empty).expect("the directory");
    let host = empty.to_string_lossy().into_owned();
    let (code, out, err) = run(&["serve", "--host", &host], None, "");
    assert_eq!(code, 1);
    assert!(out.is_empty(), "{out}");
    assert!(
        err.contains("config.toml") && err.contains("latticedb init --host"),
        "{err}"
    );
}

/// A failure after writing began removes what `init` wrote — and nothing
/// else. While `init` waits for the password (after its checks, before its
/// first write) a directory appears where it will write `config.toml`: the
/// registry and the database are written, the configuration cannot be, and
/// what was written is removed again. What the test put there stays.
#[test]
fn a_failure_after_writing_began_removes_what_init_wrote_and_nothing_else() {
    use std::io::Write;
    let dir = scratch("cleanup");
    std::fs::create_dir_all(&dir).expect("the directory");
    let argv = [
        env!("CARGO_BIN_EXE_latticedb").to_string(),
        "init".to_string(),
        "--host".to_string(),
        dir.to_string_lossy().into_owned(),
        "--password-stdin".to_string(),
    ];
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary");
    // The main thread asleep on the stdin pipe: every check is done.
    let pid = child.id();
    let wchan = format!("/proc/{pid}/task/{pid}/wchan");
    let by = Instant::now() + Duration::from_secs(30);
    loop {
        let waiting = std::fs::read_to_string(&wchan)
            .is_ok_and(|state| state.contains("pipe_wait") || state.contains("pipe_read"));
        if waiting {
            break;
        }
        assert!(Instant::now() < by, "init never waited for the password");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::fs::read_dir(&dir).expect("the directory").count(),
        0,
        "nothing was written before the password"
    );

    // The Host's own file name, taken: `Host::open` tolerates it, the
    // configuration's write cannot.
    std::fs::create_dir_all(dir.join("config.toml")).expect("a directory in the way");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(format!("{PASSWORD}\n").as_bytes())
        .expect("the password");
    let out = child.wait_with_output().expect("the binary ends");
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("config.toml"), "{err}");

    let names: Vec<String> = std::fs::read_dir(&dir)
        .expect("the directory")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        names,
        ["config.toml"],
        "only what the test put there: the registry, the database and the lock are gone"
    );
    assert!(dir.join("config.toml").is_dir());

    // The directory is still one init can use, once the test's own entry goes.
    std::fs::remove_dir(dir.join("config.toml")).expect("the test's entry");
    let (code, out, err) = init(&dir, &[], PASSWORD);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("database      demo"), "{out}");
}

/// Two Hosts made with the same subject and the same password hold two
/// different verifiers: a fresh salt on every creation (SPEC-02 §12.15), as
/// `user create` gives — and nothing of the password is in any file written.
#[test]
fn every_init_makes_its_own_salt_and_the_password_is_in_no_file() {
    let password = "correct horse battery staple 9f86d081";
    let first = scratch("salt-a");
    let second = scratch("salt-b");
    assert_eq!(init(&first, &["--subject", "same"], password).0, 0);
    assert_eq!(init(&second, &["--subject", "same"], password).0, 0);
    let a = text(&first.join("secrets.toml"));
    let b = text(&second.join("secrets.toml"));
    assert_ne!(a, b, "a fresh salt on every creation");
    assert!(a.contains("[subjects.same]") && b.contains("[subjects.same]"));
    for (name, text) in [
        ("config.toml", text(&first.join("config.toml"))),
        ("policies.toml", text(&first.join("policies.toml"))),
        ("identity.toml", text(&first.join("identity.toml"))),
        ("databases.toml", text(&first.join("databases.toml"))),
        ("secrets.toml", a),
    ] {
        for part in ["correct horse", "battery staple", "9f86d081"] {
            assert!(!text.contains(part), "{name} carries the password: {text}");
        }
    }
}
