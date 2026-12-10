//! T-517 — what a Host needs to start, in the layout it is installed in
//! (TASKS.md; SPEC-02 §12.46, §12.49 — DEC-46, DEC-49;
//! `docs/INSTALLATION.md`). With the binaries only, no file written by hand:
//!
//! - the portable layout (`init --dir <dir>`): configuration beside the
//!   data, the socket in the user's runtime directory;
//! - a user's layout (`init --user`): the XDG directories;
//! - the system layout (`init`, its roots named here as another user's
//!   would be by an administrator's overrides): `/etc/latticedb`,
//!   `/var/lib/latticedb`, `/run/latticedb`.
//!
//! Then `serve` finds the configuration by the search order and the data
//! through it, and the repository's wire client is answered over the real
//! socket: SCRAM as the first subject, a schema txn, a write and a read. The
//! tool's own connection over the wire is T-516's.

#![allow(dead_code, unused_imports)]

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

// The repository's wire client, as the socket tests use it (its facts are
// TASKS.md's: do not re-derive them). `lattice-client` (T-514) will be its
// product form.
include!("support/harness.rs");

use lattice_schema::key::Key;
use latticedb::config::parse_config;
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use latticedb::layout;
use latticedb_tests::alone::alone;
use std::net::TcpListener;
use std::process::{Output, Stdio};
use std::time::Instant;

const PASSWORD: &str = "the first subject's password";

/// A scratch directory (TASKS.md T-525): never a name that exists,
/// removed when the test that owns it passes, kept when it fails.
/// Absent: every file below is the binaries' own.
fn scratch(name: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::new(&format!("init-{name}"))
}

/// A scratch tree with the XDG bases every test isolates itself in: a
/// developer's own `~/.config/latticedb` must never be what a test finds.
struct Bases {
    /// The tree's root: the scratch the whole tree lives in.
    root: latticedb_tests::scratch::Scratch,
    data: PathBuf,
    config: PathBuf,
    runtime: PathBuf,
    run: PathBuf,
}

impl Bases {
    fn new(name: &str) -> Self {
        let root = scratch(name);
        let make = |name: &str| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).expect("a base directory");
            dir
        };
        let config = make("xdg-config");
        let runtime = make("xdg-runtime");
        let bases = Self {
            data: make("data"),
            run: make("run"),
            config,
            runtime,
            root,
        };
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bases.runtime, std::fs::Permissions::from_mode(0o700))
            .expect("the runtime directory is the user's alone");
        bases
    }

    /// The environment every binary of this test runs in: the XDG bases
    /// isolated, `LATTICEDB_CONFIG` unset unless a test names one.
    fn env(&self) -> Vec<(String, String)> {
        let show = |path: &Path| path.display().to_string();
        vec![
            ("NO_COLOR".into(), "1".into()),
            ("XDG_CONFIG_HOME".into(), show(&self.config)),
            ("XDG_DATA_HOME".into(), show(&self.data)),
            ("XDG_RUNTIME_DIR".into(), show(&self.runtime)),
        ]
    }
}

fn root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .is_ok_and(|s| s.lines().any(|l| l.starts_with("Uid:\t0\t")))
}

fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// `latticedb <args>`, in `dir`, with `stdin`, in an isolated environment
/// and whatever more a test names — through the evidence recorder (T-509).
fn run_in(env: &[(String, String)], args: &[&str], stdin: &str) -> (i32, String, String) {
    let mut argv = vec![env!("CARGO_BIN_EXE_latticedb").to_string()];
    argv.extend(args.iter().map(|s| (*s).to_string()));
    let out = latticedb_tests::evidence::output(&argv, |command| {
        command.env_clear().envs(env.iter().cloned());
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

fn run(args: &[&str], stdin: &str) -> (i32, String, String) {
    run_in(&Bases::new("plain").env(), args, stdin)
}

/// `latticedb init <args> --password-stdin`, the password on stdin.
fn init(env: &[(String, String)], args: &[&str], password: &str) -> (i32, String, String) {
    let mut all: Vec<&str> = vec!["init"];
    all.extend_from_slice(args);
    all.extend(["--password-stdin"]);
    run_in(env, &all, password)
}

/// The Host binary started with `serve <args>` in the environment, left
/// running until `socket` answers.
fn start_host(
    env: &[(String, String)],
    args: &[&str],
    socket: &Path,
) -> latticedb_tests::evidence::Spawned {
    let mut argv = vec![
        env!("CARGO_BIN_EXE_latticedb").to_string(),
        "serve".to_string(),
    ];
    argv.extend(args.iter().map(|s| (*s).to_string()));
    let child = latticedb_tests::evidence::start(&argv, |command| {
        command
            .env_clear()
            .envs(env.iter().cloned())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    })
    .expect("the binary");
    wait_socket(socket);
    child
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

/// `latticedb serve <args>` where the Host must refuse: it is waited for
/// bounded — a Host that starts where it had to refuse is stopped, and the
/// test fails with its log instead of waiting for a signal that never comes.
fn serve_refused(env: &[(String, String)], args: &[&str]) -> (i32, String, String) {
    let mut argv = vec![
        env!("CARGO_BIN_EXE_latticedb").to_string(),
        "serve".to_string(),
    ];
    argv.extend(args.iter().map(|s| (*s).to_string()));
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .env_clear()
        .envs(env.iter().cloned())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary");
    let by = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(_status) = child.try_wait().expect("the binary") {
            let out = child.wait_with_output().expect("the output");
            return (
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            );
        }
        if Instant::now() > by {
            // SAFETY: the pid is the child this test started and still owns.
            unsafe { libc::kill(i32::try_from(child.id()).expect("a pid"), libc::SIGTERM) };
            let out = child.wait_with_output().expect("the output");
            panic!(
                "serve started where it had to refuse:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The names in a directory, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    out.sort();
    out
}

/// The value of a record line of `init`'s output (`<label>  <value> …`).
fn field<'a>(out: &'a str, label: &str) -> &'a str {
    let line = out
        .lines()
        .find(|line| line.starts_with(label) && line[label.len()..].starts_with(' '))
        .unwrap_or_else(|| panic!("`{label}` is in no line of:\n{out}"));
    line[label.len()..].trim()
}

/// The socket `init --dir <dir>` writes: where the output says, in the
/// user's runtime directory, named after the data directory.
fn portable_socket(runtime: &Path, data: &Path) -> PathBuf {
    runtime.join(layout::portable_socket_name(data))
}

// -- a client of the wire: the harness's, and under it the client crate's --------

fn hello_as(conn: &mut Conn, database: &str, caps: u64) -> TlvMap {
    hello_named(conn, database, caps, 64 * 1024)
}

/// READY from a connection that sent its HELLO — or the refusal.
fn session_on(conn: Conn, user: &str, password: &str) -> Session {
    let mut conn = conn;
    let frames = scram(&mut conn, &mut ScramClient::new(user, password));
    let last = frames.last().expect("READY or ERROR");
    assert_eq!(last.frame_type, FrameType::Ready, "{}", describe(last));
    Session::wrapped(session_over(conn, &decode(last)))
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

/// The portable layout, from an empty directory, with the binaries only:
/// configuration beside the data, the socket in the user's runtime
/// directory; `serve --dir <dir>` takes the configuration beside the data
/// and the first subject holds every scope on the first database — a schema
/// txn, a write and a read; the wrong password is the generic refusal.
#[test]
fn the_portable_layout_init_then_serve_answers_a_wire_client() {
    let _alone = alone();
    let bases = Bases::new("portable");
    let env = bases.env();
    let data = bases.data.join("scratch");
    let (code, out, err) = init(&env, &["--dir", data.to_str().expect("utf8")], PASSWORD);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        names(&data),
        [
            "HOST.lock",
            "config.toml",
            "databases.toml",
            "demo",
            "identity.toml",
            "policies.toml",
            "secrets.toml"
        ],
        "{out}"
    );
    let socket = portable_socket(&bases.runtime, &data);
    assert!(
        !socket.starts_with(&data),
        "runtime is not data: {}",
        socket.display()
    );
    assert_eq!(field(&out, "socket"), socket.display().to_string(), "{out}");
    assert_eq!(
        field(&out, "config"),
        data.join("config.toml").display().to_string()
    );
    let config = parse_config(&text(&data.join("config.toml"))).expect("config.toml parses");
    assert_eq!(
        config.host.data_dir, ".",
        "the configuration names its data, beside it"
    );
    assert_eq!(config.network.listen_uds, socket.display().to_string());
    assert_eq!(config.auth.policy_table_path, "policies.toml");
    assert_eq!(config.auth.verifier_path, "secrets.toml");
    assert!(
        out.contains(&format!("latticedb serve --dir {}", data.display())),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "latticedb-cli --dir {} user create <name>",
            data.display()
        )),
        "a second subject needs no --secrets: the configuration names the file: {out}"
    );
    if !root() {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&data)
                .expect("the data dir")
                .permissions()
                .mode()
                & 0o777,
            0o700,
            "the data is the service user's alone"
        );
    }

    let child = start_host(&env, &["--dir", data.to_str().expect("utf8")], &socket);
    // The pid file beside the socket: what a service manager reads.
    let pid_file = socket
        .parent()
        .expect("the runtime directory")
        .join("latticedb.pid");
    assert_eq!(
        std::fs::read_to_string(&pid_file)
            .expect("the pid file")
            .trim(),
        child.id().to_string(),
        "the running Host's pid"
    );
    let mut session = uds_session(&socket, "demo", "admin", PASSWORD);
    let Answer::Ack(ack) = session.read(FrameType::SchemaTxn, ops_frame(&schema())) else {
        panic!("SCHEMA_TXN is answered with an ACK");
    };
    assert!(ack.get_u64(REQUEST_ID).is_some(), "{ack:?}");
    let node = create_thing(&mut session);
    let Answer::Ack(read) = session.read(FrameType::NodeRead, tlv(&[(R_NODE, u32le(node))])) else {
        panic!("NODE_READ is an ACK");
    };
    assert_eq!(
        read.get_u64(R_NODE),
        Some(u64::from(node)),
        "the node read back"
    );
    session.bye();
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
    assert!(!pid_file.exists(), "and the pid file with it");

    let (kernel, _) = Kernel::open(
        &data.join("demo"),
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

/// A user's layout, by the XDG directories: `init --user` writes the
/// configuration under `$XDG_CONFIG_HOME`, the data under `$XDG_DATA_HOME`,
/// the socket under `$XDG_RUNTIME_DIR`; `serve` with no flag at all finds
/// the user's configuration and, through it, the data.
#[test]
fn a_user_layout_lives_by_the_xdg_directories_and_serve_needs_no_flag() {
    let _alone = alone();
    let bases = Bases::new("user");
    let env = bases.env();
    let (code, out, err) = init(&env, &["--user"], PASSWORD);
    assert_eq!(code, 0, "{err}");
    let config_dir = bases.config.join("latticedb");
    let data_dir = bases.data.join("latticedb");
    let socket = bases.runtime.join("latticedb").join("latticedb.sock");
    assert_eq!(
        names(&config_dir),
        ["config.toml", "identity.toml", "policies.toml"],
        "{out}"
    );
    assert!(
        names(&data_dir).iter().all(
            |name| ["HOST.lock", "databases.toml", "demo", "secrets.toml"].contains(&name.as_str())
        ),
        "{}",
        names(&data_dir).join(", ")
    );
    assert_eq!(field(&out, "socket"), socket.display().to_string(), "{out}");
    assert!(out.contains("to start:   latticedb serve\n"), "{out}");
    assert!(
        out.contains("a second subject: latticedb-cli user create <name>"),
        "{out}"
    );
    let config = parse_config(&text(&config_dir.join("config.toml"))).expect("config.toml parses");
    assert_eq!(
        config.host.data_dir,
        data_dir.display().to_string(),
        "absolute: the data is elsewhere"
    );
    assert_eq!(
        config.auth.verifier_path,
        data_dir.join("secrets.toml").display().to_string()
    );

    // No flag, no variable: the search order's fourth place.
    let child = start_host(&env, &[], &socket);
    let mut session = uds_session(&socket, "demo", "admin", PASSWORD);
    let Answer::Ack(_) = session.read(FrameType::SchemaTxn, ops_frame(&schema())) else {
        panic!("SCHEMA_TXN is answered with an ACK");
    };
    assert_eq!(create_thing(&mut session), 0);
    session.bye();
    let out = stop(child);
    let log = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        log.contains(&format!(
            "source={}",
            config_dir.join("config.toml").display()
        )) && log.contains("the user's layout")
            && log.contains(&format!("data={}", data_dir.display())),
        "the log says where the configuration and the data were taken from:\n{log}"
    );
    assert!(!socket.exists(), "the socket goes with the Host");
    assert!(
        !bases
            .runtime
            .join("latticedb")
            .join("latticedb.pid")
            .exists(),
        "the pid file too"
    );

    // A second user's Host beside the first is refused by name.
    let (code, _, err) = init(&env, &["--user"], PASSWORD);
    assert_eq!(code, 1);
    assert!(err.contains("is not empty"), "{err}");
}

/// The system layout: configuration and data in two directories, the
/// configuration naming the data absolutely and the files beside it
/// relatively; the socket in the runtime directory; `LATTICEDB_CONFIG`
/// names the file, `--dir` overrides the data explicitly.
#[test]
fn the_system_layout_keeps_configuration_and_data_apart() {
    let _alone = alone();
    let bases = Bases::new("system");
    let config_dir = bases.root.join("etc/latticedb");
    let data_dir = bases.root.join("var/lib/latticedb");
    let socket = bases.run.join("latticedb.sock");
    let roots = [
        "--config-dir",
        config_dir.to_str().expect("utf8"),
        "--data-dir",
        data_dir.to_str().expect("utf8"),
        "--socket",
        socket.to_str().expect("utf8"),
    ];
    let (code, out, err) = init(&bases.env(), &roots, PASSWORD);
    assert_eq!(code, 0, "{err}");
    if !root() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |dir: &Path| std::fs::metadata(dir).expect("made").permissions().mode() & 0o777;
        assert_eq!(
            mode(&config_dir),
            0o755,
            "the configuration is readable: no secret in it"
        );
        assert_eq!(
            mode(&data_dir),
            0o700,
            "the data is the service user's alone"
        );
    }
    assert_eq!(
        config_dir,
        PathBuf::from(field(&out, "config"))
            .parent()
            .unwrap()
            .to_path_buf(),
        "{out}"
    );
    assert_eq!(
        names(&config_dir),
        ["config.toml", "identity.toml", "policies.toml"],
        "{out}"
    );
    assert_eq!(
        names(&data_dir),
        ["HOST.lock", "databases.toml", "demo", "secrets.toml"],
        "{out}"
    );
    let config = parse_config(&text(&config_dir.join("config.toml"))).expect("config.toml parses");
    assert_eq!(config.host.data_dir, data_dir.display().to_string());
    assert_eq!(config.network.listen_uds, socket.display().to_string());
    assert_eq!(
        config.auth.policy_table_path, "policies.toml",
        "beside the configuration, relative"
    );
    assert_eq!(
        config.auth.verifier_path,
        data_dir.join("secrets.toml").display().to_string()
    );
    assert!(out.contains("to start:   latticedb serve\n"), "{out}");

    // The search order's second place: the environment.
    let env: Vec<(String, String)> = bases
        .env()
        .into_iter()
        .chain([(
            "LATTICEDB_CONFIG".into(),
            config_dir.join("config.toml").display().to_string(),
        )])
        .collect();
    let child = start_host(&env, &[], &socket);
    let mut session = uds_session(&socket, "demo", "admin", PASSWORD);
    let Answer::Ack(_) = session.read(FrameType::SchemaTxn, ops_frame(&schema())) else {
        panic!("SCHEMA_TXN is answered with an ACK");
    };
    assert_eq!(create_thing(&mut session), 0);
    session.bye();
    let out = stop(child);
    let log = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        log.contains(&format!(
            "source=LATTICEDB_CONFIG={}",
            config_dir.join("config.toml").display()
        )) && log.contains(&format!("data={}", data_dir.display()))
            && log.contains("data_from=\"host.data_dir\""),
        "{log}"
    );
    assert!(!socket.exists(), "the socket goes with the Host");
    assert!(
        !bases.run.join("latticedb.pid").exists(),
        "the pid file goes with the Host"
    );

    // Configuration inside data, or data inside configuration: refused —
    // they are two roots, with two owners.
    let fresh = bases.root.join("var/lib/fresh");
    let nested = fresh.join("etc");
    let (code, _, err) = init(
        &bases.env(),
        &[
            "--config-dir",
            nested.to_str().expect("utf8"),
            "--data-dir",
            fresh.to_str().expect("utf8"),
        ],
        PASSWORD,
    );
    assert_eq!(code, 1);
    assert!(err.contains("inside one another"), "{err}");
    assert!(
        !nested.exists() && !fresh.exists(),
        "refused before anything was made, on the paths as given"
    );

    // `--dir` overrides the data explicitly — and is said.
    let other = bases.root.join("var/lib/other");
    std::fs::create_dir_all(&other).expect("another data directory");
    let argv = vec![
        env!("CARGO_BIN_EXE_latticedb").to_string(),
        "serve".to_string(),
        "--dir".into(),
        other.display().to_string(),
    ];
    let out = latticedb_tests::evidence::output(&argv, |command| {
        command.env_clear().envs(env.iter().cloned()).output()
    })
    .expect("the binary");
    let log = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        !out.status.success()
            && log.contains(&format!("data={}", other.display()))
            && log.contains("data_from=\"--dir\""),
        "{log}"
    );
}

/// A TCP listener asked for: the configuration names it, a self-signed
/// certificate is written under the data for development — said so — and
/// the rule under the listener requires TLS.
#[test]
fn a_tcp_listener_asked_for_gets_a_development_certificate_and_requires_tls() {
    let _alone = alone();
    let bases = Bases::new("tcp");
    let env = bases.env();
    let data = bases.data.join("scratch");
    let addr = SocketAddr::from(([127, 0, 0, 1], free_port()));
    let (code, out, err) = init(
        &env,
        &[
            "--dir",
            data.to_str().expect("utf8"),
            "--tcp",
            &addr.to_string(),
        ],
        PASSWORD,
    );
    assert_eq!(code, 0, "{err}");
    let cert = data.join("tls/server-cert.pem");
    let key = data.join("tls/server-key.pem");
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
    let config = parse_config(&text(&data.join("config.toml"))).expect("config.toml parses");
    assert_eq!(config.network.listen_tcp, addr.to_string());
    assert_eq!(
        config.auth.tls_cert_file, "tls/server-cert.pem",
        "beside the data, which is beside the file"
    );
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
    let policy = text(&data.join("policies.toml"));
    assert!(
        policy.contains("listener = \"tcp\"") && policy.contains("tls = \"require\""),
        "the TCP rule requires TLS:\n{policy}"
    );

    let socket = portable_socket(&bases.runtime, &data);
    let child = start_host(&env, &["--dir", data.to_str().expect("utf8")], &socket);

    for caps in [PIPELINE | WATCH, PIPELINE | WATCH | STARTTLS_CAP] {
        let mut conn = Conn::tcp(addr);
        hello_as(&mut conn, "demo", caps);
        let frames = scram(&mut conn, &mut ScramClient::new("admin", PASSWORD));
        assert_eq!(
            error_of(frames.last().expect("an ERROR")).0,
            codes::AUTH_FAILED
        );
    }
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
    assert_eq!(
        session.conn().tls_version(),
        rustls::ProtocolVersion::TLSv1_3
    );
    let Answer::Ack(_) = session.read(FrameType::SchemaTxn, ops_frame(&schema())) else {
        panic!("SCHEMA_TXN is answered with an ACK");
    };
    assert_eq!(create_thing(&mut session), 0);
    session.bye();
    stop(child);
}

/// Every refusal by name, and a refused `init` leaves every directory as it
/// found it.
#[test]
fn init_refuses_by_name_and_writes_nothing_when_refused() {
    let _alone = alone();
    let bases = Bases::new("refusals");
    let env = bases.env();
    let data = bases.data.join("scratch");
    std::fs::create_dir_all(&data).expect("the directory");

    let (code, out, err) = init(
        &env,
        &[
            "--dir",
            data.to_str().expect("utf8"),
            "--database",
            "Bad-Key",
        ],
        PASSWORD,
    );
    assert_eq!(code, 1, "{err}");
    assert!(out.is_empty());
    assert!(
        err.contains("`Bad-Key` is not a valid database key"),
        "{err}"
    );
    let (code, _, err) = init(
        &env,
        &[
            "--dir",
            data.to_str().expect("utf8"),
            "--subject",
            "Bad Name",
        ],
        PASSWORD,
    );
    assert_eq!(code, 1);
    assert!(
        err.contains("`Bad Name` is not a valid subject name"),
        "{err}"
    );
    let (code, _, err) = init(&env, &["--profile", "production"], PASSWORD);
    assert_eq!(code, 1);
    assert!(
        err.contains("unknown profile `production`")
            && err.contains("dev, laptop, server, analytics"),
        "{err}"
    );
    for address in ["nope", "127.0.0.1", "127.0.0.1:0", "[::1]"] {
        let (code, _, err) = init(&env, &["--tcp", address], PASSWORD);
        assert_eq!(code, 1, "{address}");
        assert!(
            err.contains(address) && err.contains("--tcp"),
            "{address}: {err}"
        );
    }
    for address in ["0.0.0.0:5432", "[::]:5432"] {
        let (code, _, err) = init(&env, &["--tcp", address], PASSWORD);
        assert_eq!(code, 1, "{address}");
        assert!(
            err.contains(address) && err.contains("every interface"),
            "{address}: {err}"
        );
    }
    let (code, _, err) = init(&env, &[], "");
    assert_eq!(code, 1);
    assert!(
        err.contains("--password-stdin needs a password on stdin"),
        "{err}"
    );
    let (code, _, err) = init(&env, &[], "\n");
    assert_eq!(code, 1);
    assert!(
        err.contains("the first subject's password must not be empty"),
        "{err}"
    );
    let (code, _, err) = init(
        &env,
        &["--dir", data.to_str().expect("utf8"), "--database", "tls"],
        PASSWORD,
    );
    assert_eq!(code, 1);
    assert!(err.contains("`tls` is not a database key here"), "{err}");
    let (code, _, err) = init(&env, &["--nope", "x"], PASSWORD);
    assert_eq!(code, 1);
    assert!(
        err.contains("unknown argument `--nope`") && err.contains("latticedb init"),
        "{err}"
    );
    // The forms are alternatives; the portable one takes no other root.
    let (code, _, err) = init(&env, &["--user", "--dir", "x"], PASSWORD);
    assert_eq!(code, 1);
    assert!(
        err.contains("takes a value") || err.contains("one form"),
        "{err}"
    );
    let (code, _, err) = init(&env, &["--system", "--user"], PASSWORD);
    assert_eq!(code, 1);
    assert!(err.contains("alternatives: one form, once"), "{err}");
    let (code, _, err) = init(
        &env,
        &[
            "--dir",
            data.to_str().expect("utf8"),
            "--data-dir",
            "elsewhere",
        ],
        PASSWORD,
    );
    assert_eq!(code, 1);
    assert!(err.contains("the portable layout"), "{err}");

    // The usage, on its own: every form and flag.
    let (code, out, err) = run_in(&env, &["init", "--help"], "");
    assert_eq!(code, 0, "{err}");
    for word in [
        "--system",
        "--user",
        "--dir <dir>",
        "--config-dir",
        "--data-dir",
        "--socket",
        "--profile",
        "--database",
        "--subject",
        "--tcp",
        "--password-stdin",
        "/etc/latticedb",
        "/var/lib/latticedb",
        "/run/latticedb",
    ] {
        assert!(out.contains(word), "`{word}` is not in the usage:\n{out}");
    }
    // The system layout as this user: refused by name — the directories
    // are an administrator's to make (as root: `init` refuses root itself).
    let (code, _, err) = init(&env, &[], PASSWORD);
    assert_eq!(code, 1);
    assert!(
        err.contains("an administrator makes") || err.contains("does not run as root"),
        "{err}"
    );

    let (code, _, err) = run_in(&env, &["init", "--dir"], "");
    assert_eq!(code, 1);
    assert!(err.contains("--dir takes a value"), "{err}");

    // Nothing of the above wrote a byte.
    assert_eq!(
        names(&data).len(),
        0,
        "a refused init leaves the directory as it found it"
    );

    // A directory that is not empty is refused by name, and touched by nothing.
    let busy = bases.root.join("busy");
    std::fs::create_dir_all(&busy).expect("the directory");
    std::fs::write(busy.join("notes.txt"), "keep me").expect("a file");
    let (code, _, err) = init(&env, &["--dir", busy.to_str().expect("utf8")], PASSWORD);
    assert_eq!(code, 1);
    assert!(
        err.contains("is not empty") && err.contains("notes.txt"),
        "{err}"
    );
    assert_eq!(text(&busy.join("notes.txt")), "keep me");
    assert_eq!(names(&busy), ["notes.txt"]);

    // An initialized Host is not initialized twice: refused by name, and
    // what the first init wrote is as it was.
    let done = bases.data.join("twice");
    assert_eq!(
        init(&env, &["--dir", done.to_str().expect("utf8")], PASSWORD).0,
        0
    );
    let secrets = std::fs::read(done.join("secrets.toml")).expect("the secrets file");
    let (code, out, err) = init(
        &env,
        &["--dir", done.to_str().expect("utf8")],
        "another password",
    );
    assert_eq!(code, 1);
    assert!(out.is_empty());
    assert!(err.contains("is not empty"), "{err}");
    assert_eq!(
        std::fs::read(done.join("secrets.toml")).expect("the secrets file"),
        secrets,
        "the first subject's verifier is untouched"
    );
}

/// `serve` refuses a socket in the data tree or directly in `/tmp`, and
/// names every place it looked when no configuration is anywhere.
#[test]
fn serve_refuses_an_unsafe_socket_and_names_the_places_it_looked() {
    let _alone = alone();
    let bases = Bases::new("serve-refusals");
    let env = bases.env();
    let data = bases.data.join("scratch");
    assert_eq!(
        init(&env, &["--dir", data.to_str().expect("utf8")], PASSWORD).0,
        0
    );
    let config_path = data.join("config.toml");
    let config = text(&config_path);
    let socket_line = config
        .lines()
        .find(|line| line.starts_with("listen_uds = "))
        .expect("the socket line")
        .to_string();

    // In the data tree: runtime is not data.
    std::fs::write(
        &config_path,
        config.replace(&socket_line, "listen_uds = \"latticedb.sock\""),
    )
    .expect("the file");
    let (code, _, err) = serve_refused(&env, &["--dir", data.to_str().expect("utf8")]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("runtime, not data"), "{err}");

    // Directly in /tmp: anyone could be the server there.
    std::fs::write(
        &config_path,
        config.replace(
            &socket_line,
            &format!(
                "listen_uds = \"{}\"",
                std::env::temp_dir().join("latticedb-test.sock").display()
            ),
        ),
    )
    .expect("the file");
    let (code, _, err) = serve_refused(&env, &["--dir", data.to_str().expect("utf8")]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("anyone can create a socket there"), "{err}");

    // No configuration anywhere: every place, and the way out.
    let empty = bases.root.join("nowhere");
    std::fs::create_dir_all(&empty).expect("the directory");
    let (code, out, err) = run_in(&env, &["serve", "--dir", empty.to_str().expect("utf8")], "");
    assert_eq!(code, 1);
    assert!(out.is_empty(), "{out}");
    assert!(
        err.contains("no configuration found")
            && err.contains("LATTICEDB_CONFIG (not set)")
            && err.contains("/etc/latticedb/config.toml")
            && err.contains(&format!("{}/latticedb/config.toml", bases.config.display()))
            && err.contains("latticedb init"),
        "{err}"
    );
    // A variable that names a file that is not there is an error, not a skip.
    let env: Vec<(String, String)> = env
        .into_iter()
        .chain([(
            "LATTICEDB_CONFIG".into(),
            empty.join("none.toml").display().to_string(),
        )])
        .collect();
    let (code, _, err) = run_in(&env, &["serve"], "");
    assert_eq!(code, 1);
    assert!(err.contains("none.toml"), "{err}");
    // A profile and a file are alternatives; the flag is named once.
    let (code, _, err) = run_in(
        &env,
        &["serve", "--profile", "dev", "--config", "x.toml"],
        "",
    );
    assert_eq!(code, 1);
    assert!(err.contains("alternatives"), "{err}");
    let (code, _, err) = run_in(
        &env,
        &["serve", "--profile", "dev", "--dir", "/a", "--host", "/b"],
        "",
    );
    assert_eq!(code, 1);
    assert!(err.contains("names the data directory once"), "{err}");
}

/// A failure after writing began removes what `init` wrote — and nothing
/// else, in both roots. While `init` waits for the password (after its
/// checks, before its first write) a directory appears where it will write
/// `config.toml`: the data is written whole, the configuration cannot be,
/// and what was written is removed again. What the test put there stays.
#[test]
fn a_failure_after_writing_began_removes_what_init_wrote_and_nothing_else() {
    let _alone = alone();
    use std::io::Write;
    let bases = Bases::new("cleanup");
    let env = bases.env();
    let config_dir = bases.root.join("etc/latticedb");
    let data_dir = bases.root.join("var/lib/latticedb");
    std::fs::create_dir_all(&config_dir).expect("the configuration directory");
    std::fs::create_dir_all(&data_dir).expect("the data directory");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_latticedb"))
        .args([
            "init",
            "--config-dir",
            config_dir.to_str().expect("utf8"),
            "--data-dir",
            data_dir.to_str().expect("utf8"),
            "--socket",
            bases.run.join("latticedb.sock").to_str().expect("utf8"),
            "--password-stdin",
        ])
        .env_clear()
        .envs(env.iter().cloned())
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
    assert!(
        names(&config_dir).is_empty() && names(&data_dir).is_empty(),
        "nothing was written before the password"
    );

    // `Host::open` tolerates the Host's own file name; the write cannot.
    std::fs::create_dir_all(config_dir.join("config.toml")).expect("a directory in the way");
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
    assert_eq!(
        names(&config_dir),
        ["config.toml"],
        "only what the test put there"
    );
    assert!(config_dir.join("config.toml").is_dir());
    assert_eq!(
        names(&data_dir),
        Vec::<String>::new(),
        "the registry, the database and the lock are gone from the other root"
    );

    // Both directories are ones init can use, once the test's own entry goes.
    std::fs::remove_dir(config_dir.join("config.toml")).expect("the test's entry");
    let (code, out, err) = init(
        &env,
        &[
            "--config-dir",
            config_dir.to_str().expect("utf8"),
            "--data-dir",
            data_dir.to_str().expect("utf8"),
            "--socket",
            bases.run.join("latticedb.sock").to_str().expect("utf8"),
        ],
        PASSWORD,
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("database      demo"), "{out}");
}

/// Two Hosts made with the same subject and the same password hold two
/// different verifiers: a fresh salt on every creation (SPEC-02 §12.15) —
/// and nothing of the password is in any file written.
#[test]
fn every_init_makes_its_own_salt_and_the_password_is_in_no_file() {
    let _alone = alone();
    let password = "correct horse battery staple 9f86d081";
    let bases = Bases::new("salt");
    let env = bases.env();
    let first = bases.data.join("salt-a");
    let second = bases.data.join("salt-b");
    assert_eq!(
        init(
            &env,
            &["--dir", first.to_str().expect("utf8"), "--subject", "same"],
            password
        )
        .0,
        0
    );
    assert_eq!(
        init(
            &env,
            &["--dir", second.to_str().expect("utf8"), "--subject", "same"],
            password
        )
        .0,
        0
    );
    let a = text(&first.join("secrets.toml"));
    let b = text(&second.join("secrets.toml"));
    assert_ne!(a, b, "a fresh salt on every creation");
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

/// A stray file in either root refuses the whole `init`, and the other root
/// is not even made: two directories, checked before anything is written.
#[test]
fn a_stray_file_in_either_root_refuses_and_the_other_root_is_not_made() {
    let _alone = alone();
    let bases = Bases::new("stray");
    let env = bases.env();
    let socket = bases.run.join("latticedb.sock");

    let config_dir = bases.root.join("one/etc/latticedb");
    let data_dir = bases.root.join("one/var/lib/latticedb");
    std::fs::create_dir_all(&data_dir).expect("the data directory");
    std::fs::write(data_dir.join("notes.txt"), "keep me").expect("a stray file");
    let (code, out, err) = init(
        &env,
        &[
            "--config-dir",
            config_dir.to_str().expect("utf8"),
            "--data-dir",
            data_dir.to_str().expect("utf8"),
            "--socket",
            socket.to_str().expect("utf8"),
        ],
        PASSWORD,
    );
    assert_eq!(code, 1, "{err}");
    assert!(out.is_empty());
    assert!(
        err.contains("is not empty") && err.contains("notes.txt"),
        "{err}"
    );
    assert_eq!(
        names(&data_dir),
        ["notes.txt"],
        "the data directory is as it was"
    );
    assert!(!config_dir.exists(), "the other root was not made");

    let config_dir = bases.root.join("two/etc/latticedb");
    let data_dir = bases.root.join("two/var/lib/latticedb");
    std::fs::create_dir_all(&config_dir).expect("the configuration directory");
    std::fs::write(config_dir.join("notes.txt"), "keep me").expect("a stray file");
    let (code, out, err) = init(
        &env,
        &[
            "--config-dir",
            config_dir.to_str().expect("utf8"),
            "--data-dir",
            data_dir.to_str().expect("utf8"),
            "--socket",
            socket.to_str().expect("utf8"),
        ],
        PASSWORD,
    );
    assert_eq!(code, 1, "{err}");
    assert!(out.is_empty());
    assert!(
        err.contains("is not empty") && err.contains("notes.txt"),
        "{err}"
    );
    assert_eq!(
        names(&config_dir),
        ["notes.txt"],
        "the configuration directory is as it was"
    );
    assert!(!data_dir.exists(), "the other root was not made");
}

// -- WPT-1.1 at the distance of the shipped binary (TASKS.md T-514) ------------------

mod workload {
    include!("support/workload.rs");
}

/// What the client crate asks of a Host: the watches, the pipeline and the
/// Arrow answers; a frame clamp of 64 KiB; ten seconds a call.
fn client_options() -> lattice_client::Options {
    lattice_client::Options {
        capabilities: lattice_wire::handshake::Capabilities::WATCH
            | lattice_wire::handshake::Capabilities::PIPELINE
            | lattice_wire::handshake::Capabilities::ARROW,
        client_max_frame: 64 * 1024,
        budget: Duration::from_secs(10),
        resume: None,
        layout_sockets: None,
    }
}

/// The first subject, as the crate takes a password.
fn admin() -> lattice_client::Credentials<'static> {
    lattice_client::Credentials::Password {
        username: "admin",
        password: PASSWORD,
        binding: None,
    }
}

/// Open a session until the Host takes it: its listeners answer one after
/// the other.
fn open_eventually(string: &str) -> lattice_client::Session<lattice_client::Stream> {
    let connection = lattice_client::connect::parse(string).expect("the connection string");
    let by = Instant::now() + Duration::from_secs(30);
    loop {
        match lattice_client::open(&connection, &admin(), &client_options()) {
            Ok(session) => return session,
            Err(lattice_client::ClientError::Io(_)) if Instant::now() < by => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("{string}: {e}"),
        }
    }
}

/// The way to a Host.
#[derive(Debug, Clone, Copy)]
enum Way {
    /// Its Unix socket, by SCRAM.
    Socket,
    /// Its TCP listener: STARTTLS, and the exchange bound to the channel.
    Tls,
}

/// A Host that `init` made and `serve` runs, driven once by the client
/// crate: what the workload read back, and the journal the Host left.
fn driven(name: &str, way: Way) -> (workload::Facts, Vec<Vec<(u64, String)>>) {
    let bases = Bases::new(name);
    let data = bases.data.join("host");
    let addr = SocketAddr::from(([127, 0, 0, 1], free_port()));
    let address = addr.to_string();
    let mut init_args: Vec<&str> = vec!["--dir", data.to_str().expect("utf8")];
    if matches!(way, Way::Tls) {
        init_args.extend(["--tcp", &address]);
    }
    let (code, _, err) = init(&bases.env(), &init_args, PASSWORD);
    assert_eq!(code, 0, "{err}");
    let socket = portable_socket(&bases.runtime, &data);
    let child = start_host(
        &bases.env(),
        &["--dir", data.to_str().expect("utf8")],
        &socket,
    );

    let string = match way {
        Way::Socket => format!("host={} dbname=demo", socket.display()),
        Way::Tls => format!(
            "latticedb://localhost:{}/demo?tls=verify_full&tls_ca={}",
            addr.port(),
            data.join("tls/server-cert.pem").display()
        ),
    };
    let mut session = open_eventually(&string);
    assert_eq!(
        session.channel_binding(),
        match way {
            Way::Socket => lattice_client::ChannelBinding::NotApplicable,
            Way::Tls => lattice_client::ChannelBinding::Bound,
        },
        "{way:?}: {string}"
    );
    workload::install_catalog(&mut session);
    let got = workload::by_wire(&mut session);
    session.bye().expect("BYE");
    stop(child);
    (got, workload::shape(&data.join("demo")))
}

/// WPT-1.1 at its fourth distance (the plan's step 6): the server BINARY —
/// `latticedb init --dir` makes a Host, `latticedb serve` runs it — driven
/// by the client crate over its Unix socket and over its TCP listener
/// under STARTTLS. No test server is in process and no test code sits
/// between the client and the host. The catalog goes in over the wire;
/// the workload leaves the journal that library calls leave on the
/// database `init` makes, and reads the same state back.
///
/// The Host is an author too: its clock writes an `ADVANCE_TIME` unit
/// between a client's (SPEC-03 §9.12), so its LSNs are not a library
/// caller's. What is asserted is exact: the same units in the same order,
/// each moved by what the Host's own units took — three LSNs a one of
/// them — and never a time record inside a command's unit.
#[test]
fn the_server_binary_is_driven_by_the_client_crate() {
    let _alone = alone();
    let library = Bases::new("wpt-1-1-binary-library");
    let dir = library.root.join("library");
    let wanted_facts = workload::by_library_installed(&dir, options());
    let wanted = workload::shape(&dir);
    assert_eq!(
        wanted.len(),
        22,
        "init's two units, the catalog, then the workload's nineteen"
    );

    for (name, way) in [
        ("wpt-1-1-binary-socket", Way::Socket),
        ("wpt-1-1-binary-tls", Way::Tls),
    ] {
        let (got, left) = driven(name, way);
        let clock_units = workload::same_commands(&left, &wanted)
            .unwrap_or_else(|what| panic!("{way:?}: {what}"));
        assert_eq!(
            left.len() - wanted.len(),
            clock_units,
            "{way:?}: the Host wrote nothing else of its own"
        );
        assert!(
            got.same_state(&wanted_facts),
            "{way:?}: the Host reads what the library reads\n  host:    {got:?}\n  library: {wanted_facts:?}"
        );
    }
}
