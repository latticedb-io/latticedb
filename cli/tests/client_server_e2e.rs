//! T-522 / ED-80 / T-512 acceptance — the REAL `latticedb` server binary and
//! the REAL `latticedb-cli` client binary working together end-to-end:
//!
//! 1. All four shipped profiles (`dev`, `laptop`, `server`, `analytics`):
//!    `latticedb config show <p>` → `config validate` → `latticedb-cli --config`,
//!    plus `latticedb init --profile <p>` → `latticedb serve` → `latticedb-cli --connect`
//!    over UDS SCRAM for every profile.
//! 2. Zero-hand-written-files client/server acceptance (T-512): `latticedb init --dir
//!    --tcp` → `latticedb serve` with JSON file logging → `latticedb-cli --connect`
//!    over UDS (`SCRAM-SHA-256`) and TCP + STARTTLS (`tls=verify_full`,
//!    `SCRAM-SHA-256-PLUS`) running schema, writes, reads, cursors, streaming
//!    `script -`, interactive `shell` (with live server-pushed watch events from
//!    a second CLI process), wire `database create` (`served: "at once"`), and a
//!    real `AUTH_FAILED` refusal → `SIGTERM` clean shutdown → `audit export` +
//!    `audit verify` on the server's OWN flushed JSON log file!
//! 3. `user create|passwd|list|drop` and `database export|import|verify` under
//!    `--config`.

use latticedb_tests::alone::alone;
use latticedb_tests::evidence;
use serde_json::Value as Json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

const PW: &str = "release-e2e-s3cret";
const STEP_TIMEOUT: Duration = Duration::from_secs(10);

const SCHEMA: &str = "\
graph create pm \"Project management\"
key-type create ordinal dense ordinal
attr create title string
attr create amount i64
attr create log vector<i64>
set create meta scalar title amount
set create task_table table log
model create flow finalizing --initial open open running done@success failed@failure
transition add start --model flow --from open --to running --actor human
transition add complete --model flow --from running --to done --actor human
transition add fail --model flow --from running --to failed --actor human
node-type create project \"Project\" --model flow --key-type ordinal --set meta
node-type create task \"Task\" --model flow --key-type ordinal --parent project --set meta --set task_table
";

fn scratch(label: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::made(&format!("t522-{label}"))
}

fn cli_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_latticedb-cli"))
}

/// Locate the `latticedb` server binary built under the same profile as
/// `latticedb-cli` (`target/debug/latticedb` or `target/release/latticedb`).
/// Under `cargo test --workspace` and `run.py`, Cargo builds both binaries
/// before any test runs; if someone runs this test binary alone on a cold
/// target dir, build `latticedb` once in the matching profile.
fn server_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let cli = cli_bin();
        let bin_dir = cli.parent().expect("cli binary parent");
        let server = bin_dir.join("latticedb");
        if server.exists() {
            return server;
        }
        let is_release = bin_dir.file_name().is_some_and(|n| n == "release");
        let mut cmd = Command::new("cargo");
        cmd.arg("build").arg("-p").arg("latticedb");
        if is_release {
            cmd.arg("--release");
        }
        let status = cmd
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join(".."))
            .status()
            .expect("build latticedb binary");
        assert!(status.success(), "cargo build -p latticedb failed");
        assert!(server.exists(), "expected server at {}", server.display());
        server
    })
}

fn free_loopback_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local_addr")
        .port()
}

fn run_bin(
    bin: &Path,
    env: &[(&str, &str)],
    stdin_bytes: Option<&[u8]>,
    args: &[String],
) -> (i32, String, String) {
    let mut argv = vec![bin.display().to_string()];
    argv.extend_from_slice(args);
    let Output {
        status,
        stdout,
        stderr,
    } = if let Some(input) = stdin_bytes {
        let mut child = evidence::start(&argv, |cmd: &mut Command| {
            cmd.envs(env.iter().map(|(k, v)| (*k, *v)))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        })
        .expect("spawn binary");
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(input).expect("write stdin");
        }
        child.wait_with_output().expect("wait binary")
    } else {
        evidence::output(&argv, |cmd: &mut Command| {
            cmd.envs(env.iter().map(|(k, v)| (*k, *v)))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
        })
        .expect("run binary")
    };
    (
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

fn run_cli(env: &[(&str, &str)], args: &[&str]) -> (i32, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    run_bin(&cli_bin(), env, None, &owned)
}

fn run_server(env: &[(&str, &str)], stdin: Option<&[u8]>, args: &[&str]) -> (i32, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    run_bin(server_bin(), env, stdin, &owned)
}

struct RunningServer {
    child: Option<evidence::Spawned>,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
    stdout: Option<thread::JoinHandle<String>>,
}

impl RunningServer {
    fn start(env: &[(&str, &str)], args: &[&str], socket: &Path) -> Self {
        let mut argv = vec![server_bin().display().to_string()];
        argv.extend(args.iter().map(|s| (*s).to_string()));
        let mut child = evidence::start(&argv, |cmd: &mut Command| {
            cmd.envs(env.iter().map(|(k, v)| (*k, *v)))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        })
        .expect("spawn latticedb serve");
        let stdout_pipe = child.stdout.take().expect("stdout");
        let stderr_pipe = child.stderr.take().expect("stderr");

        let (ready_tx, ready_rx) = mpsc::channel();
        let stdout = thread::spawn(move || {
            let mut reader = BufReader::new(stdout_pipe);
            let mut all = String::new();
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                if line.contains("serving ") {
                    let _ = ready_tx.send(());
                }
                all.push_str(&line);
                line.clear();
            }
            all
        });
        let stderr = thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut r = stderr_pipe;
            let _ = r.read_to_end(&mut bytes);
            bytes
        });

        let deadline = Instant::now() + STEP_TIMEOUT;
        let mut ready = false;
        while Instant::now() < deadline {
            if ready_rx.try_recv().is_ok() && socket.exists() {
                ready = true;
                break;
            }
            if let Some(st) = child.try_wait().expect("try_wait") {
                let err_bytes = stderr.join().expect("stderr");
                let out_s = stdout.join().expect("stdout");
                child.settle(Some(st), &err_bytes);
                panic!(
                    "latticedb serve exited early ({st}): stdout={out_s:?} stderr={}",
                    String::from_utf8_lossy(&err_bytes)
                );
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert!(ready, "latticedb serve did not bind {}", socket.display());
        Self {
            child: Some(child),
            stderr: Some(stderr),
            stdout: Some(stdout),
        }
    }

    fn stop_sigterm_with_log(mut self, extra_log: Option<&Path>) -> (i32, String) {
        let mut child = self.child.take().expect("child");
        let pid = child.id() as libc::pid_t;
        // SAFETY: sending SIGTERM to our own spawned child process.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        let deadline = Instant::now() + STEP_TIMEOUT;
        let status = loop {
            if let Some(st) = child.try_wait().expect("try_wait") {
                break st;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("latticedb serve did not exit after SIGTERM");
            }
            thread::sleep(Duration::from_millis(15));
        };
        let mut err_bytes = self
            .stderr
            .take()
            .expect("stderr thread")
            .join()
            .expect("join stderr");
        let _ = self.stdout.take().expect("stdout thread").join();
        if let Some(dir) = extra_log
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            let mut files: Vec<PathBuf> =
                entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
            files.sort();
            for path in files {
                if let Ok(bytes) = std::fs::read(path) {
                    err_bytes.extend_from_slice(&bytes);
                }
            }
        }
        child.settle(Some(status), &err_bytes);
        (
            status.code().unwrap_or(-1),
            String::from_utf8_lossy(&err_bytes).into_owned(),
        )
    }

    fn stop_sigterm(self) -> (i32, String) {
        self.stop_sigterm_with_log(None)
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(h) = self.stderr.take() {
            let _ = h.join();
        }
        if let Some(h) = self.stdout.take() {
            let _ = h.join();
        }
    }
}

fn parse_socket_from_init(stdout: &str) -> PathBuf {
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("socket") {
            return PathBuf::from(rest.trim());
        }
    }
    panic!("no `socket` line in init output:\n{stdout}");
}

fn make_private_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path).expect("mkdir private");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).expect("chmod 0700");
}

/// T-522 / ED-80: all four shipped profiles (`dev`, `laptop`, `server`,
/// `analytics`) work with `config show`, `config validate`, `--config`,
/// `init`, `serve`, and `latticedb-cli --connect`.
#[test]
fn all_four_profiles_and_config_file_end_to_end() {
    let _g = alone();
    let base = scratch("profiles");
    let run_dir = base.path().join("run");
    make_private_dir(&run_dir);
    let run_s = run_dir.display().to_string();

    for profile in ["dev", "laptop", "server", "analytics"] {
        // 1. Materialize profile as a standalone `--config` file, validate it,
        //    and drive the embedded tool through `--config`.
        let (code, toml, err) = run_server(&[], None, &["config", "show", profile]);
        assert_eq!(code, 0, "config show {profile}: {err}");

        let cfg_dir = base.path().join(format!("cfg-{profile}"));
        let data_dir = base.path().join(format!("data-{profile}"));
        let sock_path = run_dir.join(format!("{profile}-cfg.sock"));
        std::fs::create_dir_all(&cfg_dir).expect("mkdir cfg");
        std::fs::create_dir_all(&data_dir).expect("mkdir data");
        let cfg_file = cfg_dir.join("host.toml");
        let patched = toml
            .replace(
                "data_dir = \"/var/lib/latticedb\"",
                &format!("data_dir = \"{}\"", data_dir.display()),
            )
            .replace(
                "listen_uds = \"/run/latticedb/latticedb.sock\"",
                &format!("listen_uds = \"{}\"", sock_path.display()),
            );
        std::fs::write(&cfg_file, patched).expect("write config");
        let cfg_s = cfg_file.display().to_string();

        let (code, _, err) = run_server(&[], None, &["config", "validate", &cfg_s]);
        assert_eq!(code, 0, "config validate {profile}: {err}");

        let (code, out, err) = run_cli(
            &[],
            &[
                "--config", &cfg_s, "--format", "json", "database", "create", "demo",
            ],
        );
        assert_eq!(code, 0, "create under --config {profile}: {err}");
        let rec: Json = serde_json::from_str(out.trim()).expect("json");
        assert_eq!(rec["key"], "demo");
        assert_eq!(rec["database_id"], 1);

        let (code, out, err) = run_cli(
            &[],
            &[
                "--config", &cfg_s, "--db", "demo", "--format", "json", "status",
            ],
        );
        assert_eq!(code, 0, "status under --config {profile}: {err}");
        let st: Json = serde_json::from_str(out.trim()).expect("json");
        assert_eq!(st["key"], "demo");

        // 2. Full `latticedb init --profile <p>` → `latticedb serve` →
        //    `latticedb-cli --connect` over UDS SCRAM for every profile.
        let host_dir = base.path().join(format!("serve-{profile}"));
        let host_s = host_dir.display().to_string();
        let env = [("XDG_RUNTIME_DIR", run_s.as_str())];
        let (code, init_out, err) = run_server(
            &env,
            Some(format!("{PW}\n").as_bytes()),
            &[
                "init",
                "--dir",
                &host_s,
                "--profile",
                profile,
                "--password-stdin",
            ],
        );
        assert_eq!(code, 0, "init {profile}: {err}");
        let sock = parse_socket_from_init(&init_out);

        let srv = RunningServer::start(&env, &["serve", "--dir", &host_s], &sock);
        let connect = format!("latticedb://admin@/demo?host={}", sock.display());
        let (code, out, err) = run_cli(
            &[("LATTICEDB_PASSWORD", PW)],
            &["--connect", &connect, "--format", "json", "status"],
        );
        assert_eq!(code, 0, "client connect under {profile}: {err}");
        let st: Json = serde_json::from_str(out.trim()).expect("json");
        assert_eq!(st["key"], "demo");
        assert_eq!(st["database_id"], 1);

        let (exit, _) = srv.stop_sigterm();
        assert_eq!(exit, 0, "clean SIGTERM under {profile}");
        assert!(!sock.exists(), "socket removed on SIGTERM under {profile}");
    }
}

/// T-522 / T-512: zero hand-written files — `latticedb init --dir --tcp` →
/// `latticedb serve` (logging JSON to a file) → `latticedb-cli --connect` over
/// UDS and TCP + STARTTLS (`verify_full`), including streaming `script -`,
/// interactive `shell` live pushed watch across two CLI processes, wire
/// `database create`, `AUTH_FAILED`, `SIGTERM`, and `audit export` + `audit
/// verify` on the server's OWN log file.
#[test]
fn server_binary_and_cli_client_end_to_end_with_tls_shell_and_audit_export() {
    let _g = alone();
    let base = scratch("client-server");
    let host_dir = base.path().join("host");
    let run_dir = base.path().join("run");
    let log_dir = base.path().join("logs");
    make_private_dir(&run_dir);
    std::fs::create_dir_all(&log_dir).expect("mkdir logs");
    let host_s = host_dir.display().to_string();
    let run_s = run_dir.display().to_string();
    let port = free_loopback_port();
    let tcp_arg = format!("127.0.0.1:{port}");

    let init_env = [("XDG_RUNTIME_DIR", run_s.as_str())];
    let (code, init_out, err) = run_server(
        &init_env,
        Some(format!("{PW}\n").as_bytes()),
        &[
            "init",
            "--dir",
            &host_s,
            "--profile",
            "dev",
            "--tcp",
            &tcp_arg,
            "--password-stdin",
        ],
    );
    assert_eq!(code, 0, "init --tcp: {err}");
    let sock = parse_socket_from_init(&init_out);
    let cert_path = host_dir.join("tls/server-cert.pem");
    assert!(cert_path.exists(), "dev cert written");

    // Point the server's log to a JSON file so we also prove the real `serve`
    // binary flushes its own security audit events on SIGTERM for `audit export`.
    let log_dest = log_dir.join("server.log");
    let cfg_path = host_dir.join("config.toml");
    let cfg = std::fs::read_to_string(&cfg_path).expect("read config");
    let cfg = cfg
        .replace(
            "log_dest = \"stderr\"",
            &format!("log_dest = \"{}\"", log_dest.display()),
        )
        .replace("log_format = \"text\"", "log_format = \"json\"");
    std::fs::write(&cfg_path, cfg).expect("update config for json file log");

    let srv = RunningServer::start(&init_env, &["serve", "--dir", &host_s], &sock);

    let uds_url = format!("latticedb://admin@/demo?host={}", sock.display());
    let tcp_url = format!(
        "latticedb://admin@127.0.0.1:{port}/demo?tls=verify_full&tls_ca={}",
        cert_path.display()
    );
    let pw_env = [("LATTICEDB_PASSWORD", PW)];

    // 1. Schema + writes over TCP + STARTTLS (`verify_full`, SCRAM-SHA-256-PLUS).
    let schema_file = base.path().join("schema.lschema");
    std::fs::write(&schema_file, SCHEMA).expect("write schema");
    let schema_s = schema_file.display().to_string();

    let (code, _, err) = run_cli(
        &pw_env,
        &["--connect", &tcp_url, "schema", "apply", &schema_s],
    );
    assert_eq!(code, 0, "schema apply over TCP+TLS: {err}");

    let (code, out, err) = run_cli(
        &pw_env,
        &[
            "--connect",
            &tcp_url,
            "--format",
            "json",
            "create-node",
            "--graph",
            "pm",
            "--type",
            "project",
            "title=ReleaseE2E",
        ],
    );
    assert_eq!(code, 0, "create-node over TCP+TLS: {err}");
    let created: Json = serde_json::from_str(out.trim()).expect("json");
    assert_eq!(created["node"], 0);

    // 2. Streaming `script -` over UDS SCRAM with multi-line txn.
    let script_in = "txn begin\n\
                     create-node --graph pm --type task --parent 0 title=StreamTask\n\
                     set-attr 1 amount 99\n\
                     txn commit\n";
    let (code, out, err) = run_bin(
        &cli_bin(),
        &pw_env,
        Some(script_in.as_bytes()),
        &[
            "--connect".into(),
            uds_url.clone(),
            "--format".into(),
            "json".into(),
            "script".into(),
            "-".into(),
        ],
    );
    assert_eq!(code, 0, "script - over UDS: {err}");
    assert!(out.contains("\"txn\":\"committed\""), "{out}");

    // 3. Interactive `shell` over TCP + STARTTLS receiving a live pushed event
    //    triggered by a SECOND `latticedb-cli` client over UDS!
    let shell_argv = vec![
        cli_bin().display().to_string(),
        "--connect".into(),
        tcp_url.clone(),
        "--format".into(),
        "json".into(),
        "shell".into(),
    ];
    let mut shell = evidence::start(&shell_argv, |cmd: &mut Command| {
        cmd.env("LATTICEDB_PASSWORD", PW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    })
    .expect("spawn shell");
    let mut sh_in = shell.stdin.take().expect("sh stdin");
    let sh_out = shell.stdout.take().expect("sh stdout");
    let sh_err_pipe = shell.stderr.take().expect("sh stderr");
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(sh_out);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if tx.send(line.trim().to_string()).is_err() {
                break;
            }
            line.clear();
        }
    });
    let sh_err = thread::spawn(move || {
        let mut b = Vec::new();
        let mut r = sh_err_pipe;
        let _ = r.read_to_end(&mut b);
        b
    });

    writeln!(sh_in, "watch sub --kinds action,state").expect("watch sub");
    sh_in.flush().expect("flush");
    let sub_line = rx.recv_timeout(STEP_TIMEOUT).expect("watch sub ack");
    let sub_json: Json = serde_json::from_str(&sub_line).expect("sub json");
    assert_eq!(sub_json["subscribed"], true, "{sub_json}");

    // Second client process fires action over UDS; shell over TCP+TLS sees it LIVE!
    let (code, _, err) = run_cli(&pw_env, &["--connect", &uds_url, "action", "1", "start"]);
    assert_eq!(code, 0, "action over UDS: {err}");

    let deadline = Instant::now() + STEP_TIMEOUT;
    let mut saw_live_action = false;
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        if let Ok(line) = rx.recv_timeout(left)
            && let Ok(v) = serde_json::from_str::<Json>(&line)
            && v["event"] == "watch"
            && v["kind"] == "action"
            && v["node"] == 1
            && v["transition"] == "start"
        {
            saw_live_action = true;
            break;
        }
    }
    assert!(
        saw_live_action,
        "shell over TCP+TLS received live action push"
    );
    writeln!(sh_in, ".quit").expect("quit");
    sh_in.flush().expect("flush");
    drop(sh_in);
    let sh_status = std::process::Child::wait(&mut shell).expect("shell wait");
    let sh_err_bytes = sh_err.join().expect("sh err join");
    shell.settle(Some(sh_status), &sh_err_bytes);
    assert!(
        sh_status.success(),
        "shell exit: {}",
        String::from_utf8_lossy(&sh_err_bytes)
    );

    // 4. Wire `database create second` (`served: "at once"`) + wrong password refusal.
    let (code, out, err) = run_cli(
        &pw_env,
        &[
            "--connect",
            &tcp_url,
            "--format",
            "json",
            "database",
            "create",
            "second",
        ],
    );
    assert_eq!(code, 0, "wire database create: {err}");
    let created_db: Json = serde_json::from_str(out.trim()).expect("json");
    assert_eq!(created_db["served"], "at once");

    let (code, _, err) = run_cli(
        &[("LATTICEDB_PASSWORD", "wrong-password")],
        &["--connect", &tcp_url, "status"],
    );
    assert_eq!(code, 1, "wrong password refused: {err}");
    assert!(err.contains("AUTH_FAILED"), "{err}");

    // 5. Stop the server cleanly via SIGTERM; verify its flushed JSON log file
    //    exports and verifies via `audit export` + `audit verify`.
    let (exit, _) = srv.stop_sigterm_with_log(Some(&log_dir));
    assert_eq!(exit, 0, "clean SIGTERM");

    let log_files: Vec<PathBuf> = std::fs::read_dir(&log_dir)
        .expect("read log_dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    assert!(
        !log_files.is_empty(),
        "server wrote rotated log file in {}",
        log_dir.display()
    );
    let log_file_s = log_files[0].display().to_string();
    let export_file = base.path().join("server-audit.jsonl");
    let export_s = export_file.display().to_string();

    let (code, out, err) = run_cli(
        &[],
        &[
            "--format",
            "json",
            "audit",
            "export",
            "--log",
            &log_file_s,
            "--to",
            &export_s,
        ],
    );
    assert_eq!(code, 0, "audit export on server log: {err}");
    let exp: Json = serde_json::from_str(out.trim()).expect("json");
    assert!(
        exp["records"].as_u64().unwrap_or(0) >= 2,
        "at least auth_succeeded + auth_failed in server audit export: {exp}"
    );

    let (code, out, err) = run_cli(&[], &["--format", "json", "audit", "verify", &export_s]);
    assert_eq!(code, 0, "audit verify: {err}");
    let ver: Json = serde_json::from_str(out.trim()).expect("json");
    assert_eq!(ver["verified"], true, "{ver}");

    let exported_text = std::fs::read_to_string(&export_file).expect("read export");
    assert!(
        exported_text.contains("security.auth_succeeded"),
        "{exported_text}"
    );
    assert!(
        exported_text.contains("security.auth_failed"),
        "{exported_text}"
    );
}

/// T-522 / ED-80: `user create|passwd|list|drop` and `database export|import` +
/// `verify` under `--config`.
#[test]
fn user_and_backup_workflows_under_config_file() {
    let _g = alone();
    let base = scratch("user-backup");
    let data_dir = base.path().join("data");
    let cfg_dir = base.path().join("cfg");
    let run_dir = base.path().join("run");
    std::fs::create_dir_all(&data_dir).expect("mkdir data");
    std::fs::create_dir_all(&cfg_dir).expect("mkdir cfg");
    std::fs::create_dir_all(&run_dir).expect("mkdir run");

    let (code, toml, err) = run_server(&[], None, &["config", "show", "laptop"]);
    assert_eq!(code, 0, "{err}");
    let cfg_file = cfg_dir.join("laptop.toml");
    let patched = toml
        .replace(
            "data_dir = \"/var/lib/latticedb\"",
            &format!("data_dir = \"{}\"", data_dir.display()),
        )
        .replace(
            "listen_uds = \"/run/latticedb/latticedb.sock\"",
            &format!("listen_uds = \"{}\"", run_dir.join("l.sock").display()),
        )
        .replace(
            "verifier_path = \"/var/lib/latticedb/secrets.toml\"",
            &format!(
                "verifier_path = \"{}\"",
                data_dir.join("secrets.toml").display()
            ),
        );
    std::fs::write(&cfg_file, patched).expect("write laptop.toml");
    let cfg_s = cfg_file.display().to_string();

    let (code, _, err) = run_cli(&[], &["--config", &cfg_s, "database", "create", "ops"]);
    assert_eq!(code, 0, "{err}");

    // `user create`, `passwd`, `list`, `drop` under `--config`.
    let (code, _, err) = run_bin(
        &cli_bin(),
        &[],
        Some(b"user-pass-1\n"),
        &[
            "--config".into(),
            cfg_s.clone(),
            "user".into(),
            "create".into(),
            "operator".into(),
            "--password-stdin".into(),
        ],
    );
    assert_eq!(code, 0, "user create: {err}");

    let (code, _, err) = run_bin(
        &cli_bin(),
        &[],
        Some(b"user-pass-2\n"),
        &[
            "--config".into(),
            cfg_s.clone(),
            "user".into(),
            "passwd".into(),
            "operator".into(),
            "--password-stdin".into(),
        ],
    );
    assert_eq!(code, 0, "user passwd: {err}");

    let (code, out, err) = run_cli(
        &[],
        &["--config", &cfg_s, "--format", "json", "user", "list"],
    );
    assert_eq!(code, 0, "user list: {err}");
    assert!(out.contains("\"operator\""), "{out}");

    let (code, _, err) = run_cli(
        &[],
        &[
            "--config", &cfg_s, "--db", "ops", "user", "drop", "operator",
        ],
    );
    assert_eq!(code, 0, "user drop: {err}");

    // `database export` → `verify` → `database import` into a second Host under `--config`.
    let backup = base.path().join("backup");
    let backup_s = backup.display().to_string();
    let (code, _, err) = run_cli(
        &[],
        &[
            "--config", &cfg_s, "database", "export", "ops", "--to", &backup_s,
        ],
    );
    assert_eq!(code, 0, "export: {err}");

    let (code, out, err) = run_cli(
        &[],
        &[
            "--config", &cfg_s, "--db", "ops", "--format", "json", "verify",
        ],
    );
    assert_eq!(code, 0, "verify: {err}");
    let v: Json = serde_json::from_str(out.trim()).expect("json");
    let tag = v["state"].as_str().expect("state tag").to_string();

    let restore_dir = base.path().join("restore");
    std::fs::create_dir_all(&restore_dir).expect("mkdir restore");
    let restore_s = restore_dir.display().to_string();
    let (code, out, err) = run_cli(
        &[],
        &[
            "--dir",
            &restore_s,
            "--profile",
            "laptop",
            "--format",
            "json",
            "database",
            "import",
            "ops",
            "--from",
            &backup_s,
        ],
    );
    assert_eq!(code, 0, "import: {err}");
    let imp: Json = serde_json::from_str(out.trim()).expect("json");
    assert_eq!(imp["verified"], true);
    assert_eq!(imp["state"], tag);
}
