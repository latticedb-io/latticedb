//! T-520 (SPEC-02 §12.16; BACKLOG ED-77): `script <file> | script -` runs
//! line-by-line as input arrives — flushing each command's output before
//! reading the next line, keeping transactions across lines, and stopping
//! immediately on failure while preserving everything committed before it.

use lattice_tx::Kernel;
use lattice_wire::auth::{AuthEngine, AuthMethod, PolicyRule, PolicyTable, TlsState};
use latticedb::config::profiles::load_profile;
use latticedb::host::Host;
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use latticedb::serve::{ServeHandle, ServeOptions, os_session_secret, serve};
use latticedb_tests::alone::alone;
use latticedb_tests::evidence;
use serde_json::Value as Json;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const KEY: &str = "pm";
const STEP_TIMEOUT: Duration = Duration::from_secs(5);

fn scratch(label: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::made(&format!("t520-{label}"))
}

fn my_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    let dir = scratch("uid");
    std::fs::metadata(dir.path()).expect("metadata").uid()
}

fn run_cli(args: &[String]) -> (i32, String, String) {
    let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
    argv.extend_from_slice(args);
    let Output {
        status,
        stdout,
        stderr,
    } = evidence::output(&argv, |cmd: &mut Command| {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
    })
    .expect("spawn latticedb-cli");
    (
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

const SCHEMA: &str = "\
graph create pm \"Project management\"
key-type create ordinal dense ordinal
attr create title string
attr create amount i64
set create meta scalar title amount
model create flow finalizing --initial open open running done@success failed@failure
transition add start --model flow --from open --to running --actor human
transition add finish --model flow --from running --to done --actor human
transition add fail --model flow --from running --to failed --actor human
node-type create project \"Project\" --model flow --key-type ordinal --set meta
node-type create task \"Task\" --model flow --key-type ordinal --parent project --set meta
role create owner read-subtree write-structure write-attribute invoke-action administer
";

fn setup_tracker_db(host_dir: &Path) {
    let dir_s = host_dir.display().to_string();
    let (code, _, err) = run_cli(&[
        "--dir".into(),
        dir_s.clone(),
        "--profile".into(),
        "dev".into(),
        "database".into(),
        "create".into(),
        KEY.into(),
    ]);
    assert_eq!(code, 0, "create db: {err}");

    let schema_file = host_dir.parent().expect("parent").join("t520.lschema");
    std::fs::write(&schema_file, SCHEMA).expect("write schema");
    let (code, _, err) = run_cli(&[
        "--dir".into(),
        dir_s.clone(),
        "--profile".into(),
        "dev".into(),
        "--db".into(),
        KEY.into(),
        "schema".into(),
        "apply".into(),
        schema_file.display().to_string(),
    ]);
    assert_eq!(code, 0, "apply schema: {err}");

    let (code, _, err) = run_cli(&[
        "--dir".into(),
        dir_s,
        "--profile".into(),
        "dev".into(),
        "--db".into(),
        KEY.into(),
        "grant".into(),
        "--role".into(),
        "owner".into(),
        "--subject".into(),
        "alice".into(),
        "--target".into(),
        "database".into(),
    ]);
    assert_eq!(code, 0, "grant owner: {err}");
}

fn serve_peer(db_dir: &Path, socket: &Path) -> ServeHandle {
    let config = load_profile("dev").expect("dev profile");
    let (kernel, _) =
        Kernel::open(db_dir, kernel_options(&config, monotonic_clock())).expect("open db");
    let mut engine = AuthEngine::new(PolicyTable {
        rules: vec![PolicyRule {
            listener: "uds".into(),
            database: KEY.into(),
            subject_pattern: "*".into(),
            source: "any".into(),
            tls_state: TlsState::Any,
            methods: vec![AuthMethod::UdsPeer],
            scope_bound: vec!["all".into()],
        }],
    });
    engine.uds_map.insert(my_uid().to_string(), "alice".into());
    let clock = Arc::new(AtomicU64::new(1_000));
    serve(
        kernel,
        engine,
        ServeOptions {
            uds_path: socket.to_path_buf(),
            tcp: None,
            database: KEY.into(),
            listen_backlog: 64,
            max_frame_bytes: 16 * 1024 * 1024,
            credit_frames: 64,
            credit_bytes: 8 * 1024 * 1024,
            keepalive_interval_ms: 500,
            keepalive_misses: 3,
            resume_ttl_s: 300,
            session_cap_per_subject: 8,
            queue_bound: 64,
            cursor_window_rows: config.network.cursor_window_rows,
            cursor_window_bytes: config.network.cursor_window_bytes,
            clock: Arc::new(move || clock.fetch_add(1, Ordering::Relaxed)),
            secret_fn: os_session_secret,
            tls: None,
            admin: None,
            policy_table_path: None,
            proxy_protocol: false,
            lifecycle: None,
        },
    )
    .expect("serve")
}

/// Interactive handle to a spawned `latticedb-cli … script -` process.
struct PipedScript {
    child: Option<evidence::Spawned>,
    stdin: Option<std::process::ChildStdin>,
    lines: Receiver<String>,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
}

impl Drop for PipedScript {
    fn drop(&mut self) {
        self.stdin.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(h) = self.stderr.take() {
            let _ = h.join();
        }
    }
}

impl PipedScript {
    fn spawn(args: &[String]) -> Self {
        let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
        argv.extend_from_slice(args);
        let mut child = evidence::start(&argv, |cmd: &mut Command| {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        })
        .expect("spawn piped script");
        let stdin = child.stdin.take().expect("stdin pipe");
        let stdout = child.stdout.take().expect("stdout pipe");
        let stderr_pipe = child.stderr.take().expect("stderr pipe");

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buf = String::new();
            while reader.read_line(&mut buf).unwrap_or(0) > 0 {
                let line = buf.trim_end_matches(['\r', '\n']).to_string();
                if tx.send(line).is_err() {
                    break;
                }
                buf.clear();
            }
        });
        let stderr = thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut r = stderr_pipe;
            let _ = r.read_to_end(&mut bytes);
            bytes
        });

        Self {
            child: Some(child),
            stdin: Some(stdin),
            lines: rx,
            stderr: Some(stderr),
        }
    }

    fn send(&mut self, text: &str) {
        self.send_bytes(text.as_bytes());
    }

    fn send_bytes(&mut self, bytes: &[u8]) {
        let stdin = self.stdin.as_mut().expect("stdin still open");
        stdin.write_all(bytes).expect("write stdin");
        stdin.flush().expect("flush stdin");
    }

    fn recv_json(&self, context: &str) -> Json {
        let line = self
            .lines
            .recv_timeout(STEP_TIMEOUT)
            .unwrap_or_else(|e| panic!("timed out waiting for streamed output ({context}): {e}"));
        serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("bad JSON line ({context}): {line:?}: {e}"))
    }

    fn recv_line(&self, context: &str) -> String {
        self.lines
            .recv_timeout(STEP_TIMEOUT)
            .unwrap_or_else(|e| panic!("timed out waiting for streamed line ({context}): {e}"))
    }

    fn close_stdin(&mut self) {
        self.stdin.take();
    }

    fn wait_bounded(mut self, keep_stdin_open: bool) -> (i32, String) {
        if !keep_stdin_open {
            self.stdin.take();
        }
        let mut child = self.child.take().expect("child present");
        let deadline = Instant::now() + STEP_TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().expect("try_wait") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("script process did not exit within {STEP_TIMEOUT:?}");
            }
            thread::sleep(Duration::from_millis(10));
        };
        self.stdin.take();
        let err_bytes = self
            .stderr
            .take()
            .expect("stderr thread")
            .join()
            .expect("join stderr");
        child.settle(Some(status), &err_bytes);
        (
            status.code().unwrap_or(-1),
            String::from_utf8_lossy(&err_bytes).into_owned(),
        )
    }
}

fn verify_streaming_session(args: &[String]) {
    let mut proc = PipedScript::spawn(args);

    // Line 1: auto-commit write MUST produce its output BEFORE stdin closes.
    proc.send("create-node --graph pm --type project title=Streamed\n");
    let n0 = proc.recv_json("line 1 create-node before EOF");
    assert_eq!(n0["node"], 0, "first node id: {n0}");

    // Blank lines and comments produce nothing and keep the session open.
    proc.send("\n   # comment while stdin stays open\n");

    // Multi-line explicit transaction spanning lines, streaming each step.
    proc.send("txn begin\n");
    let began = proc.recv_json("txn begin before EOF");
    assert_eq!(began["txn"], "open", "{began}");

    proc.send("create-node --graph pm --type task --parent 0 title=InTxn\n");
    let n1 = proc.recv_json("create-node inside txn before EOF");
    assert_eq!(n1["node"], 1, "{n1}");

    proc.send("set-attr 1 amount 42\n");
    let set = proc.recv_json("set-attr inside txn before EOF");
    assert_eq!(set["set"], true, "{set}");
    assert_eq!(set["node"], 1, "{set}");

    proc.send("txn commit\n");
    let committed = proc.recv_json("txn commit before EOF");
    assert_eq!(committed["txn"], "committed", "{committed}");
    assert!(
        committed["first_lsn"].as_u64().unwrap_or(0) > 0,
        "{committed}"
    );
    assert!(
        committed["last_lsn"].as_u64().unwrap_or(0) >= committed["first_lsn"].as_u64().unwrap_or(0),
        "{committed}"
    );

    // Read back inside the same open session before closing stdin.
    proc.send("read-node 1\n");
    let read = proc.recv_json("read-node before EOF");
    assert_eq!(read["node"], 1, "{read}");
    assert_eq!(read["scalars"]["amount"], 42, "{read}");
    assert_eq!(read["scalars"]["title"], "InTxn", "{read}");

    proc.close_stdin();
    let (code, err) = proc.wait_bounded(false);
    assert_eq!(code, 0, "clean EOF exit: {err}");
}

#[test]
fn piped_script_streams_output_before_stdin_ends_embedded() {
    let _g = alone();
    let base = scratch("emb-stream");
    let host_dir = base.path().join("host");
    std::fs::create_dir_all(&host_dir).expect("mkdir");
    setup_tracker_db(&host_dir);

    verify_streaming_session(&[
        "--dir".into(),
        host_dir.display().to_string(),
        "--profile".into(),
        "dev".into(),
        "--db".into(),
        KEY.into(),
        "--format".into(),
        "json".into(),
        "script".into(),
        "-".into(),
    ]);

    // Verify persistence after the script closed.
    let (code, out, err) = run_cli(&[
        "--dir".into(),
        host_dir.display().to_string(),
        "--profile".into(),
        "dev".into(),
        "--db".into(),
        KEY.into(),
        "--format".into(),
        "json".into(),
        "read-node".into(),
        "1".into(),
    ]);
    assert_eq!(code, 0, "{err}");
    let node: Json = serde_json::from_str(out.trim()).expect("json");
    assert_eq!(node["scalars"]["amount"], 42);
}

#[test]
fn piped_script_streams_output_before_stdin_ends_client() {
    let _g = alone();
    let base = scratch("cli-stream");
    let host_dir = base.path().join("host");
    std::fs::create_dir_all(&host_dir).expect("mkdir");
    setup_tracker_db(&host_dir);

    let sock = base.path().join("t520.sock");
    let handle = serve_peer(&host_dir.join(KEY), &sock);
    let connect = format!("host={} dbname={KEY}", sock.display());

    verify_streaming_session(&[
        "--connect".into(),
        connect.clone(),
        "--format".into(),
        "json".into(),
        "script".into(),
        "-".into(),
    ]);

    let (code, out, err) = run_cli(&[
        "--connect".into(),
        connect,
        "--format".into(),
        "json".into(),
        "read-node".into(),
        "1".into(),
    ]);
    assert_eq!(code, 0, "{err}");
    let node: Json = serde_json::from_str(out.trim()).expect("json");
    assert_eq!(node["scalars"]["amount"], 42);

    drop(handle.shutdown().expect("stop server"));
}

fn verify_failure_keeps_prior_and_stops_without_eof(args: &[String]) {
    let mut proc = PipedScript::spawn(args);

    proc.send("create-node --graph pm --type project title=Kept\n");
    let n0 = proc.recv_json("line 1 kept");
    assert_eq!(n0["node"], 0);

    proc.send("txn begin\n");
    assert_eq!(proc.recv_json("line 2 txn begin")["txn"], "open");

    proc.send("create-node --graph pm --type task --parent 0 title=Aborted\n");
    assert_eq!(proc.recv_json("line 3 inside txn")["node"], 1);

    // Line 4 fails: process MUST stop and exit WITHOUT waiting for stdin EOF.
    proc.send("action 1 nosuch_transition\n");
    let (code, err) = proc.wait_bounded(true);
    assert_eq!(code, 1, "refused exit code: {err}");
    assert!(err.contains("-: line 4"), "line number in stderr: {err}");
    assert!(
        err.contains("NOT_FOUND") && err.contains("nosuch_transition"),
        "refusal detail: {err}"
    );
}

#[test]
fn piped_script_failure_stops_without_eof_and_keeps_prior_commits_both_modes() {
    let _g = alone();

    // Embedded mode
    let base_e = scratch("emb-fail");
    let host_e = base_e.path().join("host");
    std::fs::create_dir_all(&host_e).expect("mkdir");
    setup_tracker_db(&host_e);
    verify_failure_keeps_prior_and_stops_without_eof(&[
        "--dir".into(),
        host_e.display().to_string(),
        "--profile".into(),
        "dev".into(),
        "--db".into(),
        KEY.into(),
        "--format".into(),
        "json".into(),
        "script".into(),
        "-".into(),
    ]);
    let (code, out, err) = run_cli(&[
        "--dir".into(),
        host_e.display().to_string(),
        "--profile".into(),
        "dev".into(),
        "--db".into(),
        KEY.into(),
        "--format".into(),
        "json".into(),
        "snapshot".into(),
    ]);
    assert_eq!(code, 0, "{err}");
    let nodes: Vec<Json> = out
        .lines()
        .map(|l| serde_json::from_str::<Json>(l).expect("json"))
        .filter(|v| v["kind"] == "node")
        .collect();
    assert_eq!(nodes.len(), 1, "only node 0 kept, txn aborted: {nodes:?}");
    assert_eq!(nodes[0]["node"], 0);

    // Client mode
    let base_c = scratch("cli-fail");
    let host_c = base_c.path().join("host");
    std::fs::create_dir_all(&host_c).expect("mkdir");
    setup_tracker_db(&host_c);
    let sock = base_c.path().join("fail.sock");
    let handle = serve_peer(&host_c.join(KEY), &sock);
    let connect = format!("host={} dbname={KEY}", sock.display());
    verify_failure_keeps_prior_and_stops_without_eof(&[
        "--connect".into(),
        connect.clone(),
        "--format".into(),
        "json".into(),
        "script".into(),
        "-".into(),
    ]);
    let (code, out, err) = run_cli(&[
        "--connect".into(),
        connect,
        "--format".into(),
        "json".into(),
        "snapshot".into(),
    ]);
    assert_eq!(code, 0, "{err}");
    let nodes: Vec<Json> = out
        .lines()
        .map(|l| serde_json::from_str::<Json>(l).expect("json"))
        .filter(|v| v["kind"] == "node")
        .collect();
    assert_eq!(nodes.len(), 1, "only node 0 kept over wire: {nodes:?}");
    assert_eq!(nodes[0]["node"], 0);
    drop(handle.shutdown().expect("stop"));
}

#[test]
fn script_syntax_error_keeps_prior_commits_and_stops_without_eof() {
    let _g = alone();
    let base = scratch("syntax");
    let host_dir = base.path().join("host");
    std::fs::create_dir_all(&host_dir).expect("mkdir");
    setup_tracker_db(&host_dir);

    let mut proc = PipedScript::spawn(&[
        "--dir".into(),
        host_dir.display().to_string(),
        "--profile".into(),
        "dev".into(),
        "--db".into(),
        KEY.into(),
        "--format".into(),
        "json".into(),
        "script".into(),
        "-".into(),
    ]);

    proc.send("create-node --graph pm --type project title=BeforeSyntax\n");
    let n0 = proc.recv_json("line 1 committed");
    assert_eq!(n0["node"], 0);

    // Unterminated quote on line 2: exits 2 immediately without waiting for EOF.
    proc.send("set-attr 0 title \"unterminated\n");
    let (code, err) = proc.wait_bounded(true);
    assert_eq!(code, 2, "syntax error is usage exit 2: {err}");
    assert!(
        err.contains("-: line 2") && err.contains("never closed"),
        "{err}"
    );

    // Line 1's commit stands.
    let (code, out, err) = run_cli(&[
        "--dir".into(),
        host_dir.display().to_string(),
        "--profile".into(),
        "dev".into(),
        "--db".into(),
        KEY.into(),
        "--format".into(),
        "json".into(),
        "read-node".into(),
        "0".into(),
    ]);
    assert_eq!(code, 0, "{err}");
    let node: Json = serde_json::from_str(out.trim()).expect("json");
    assert_eq!(node["scalars"]["title"], "BeforeSyntax");
}

/// A FILE has its whole input already: a line that does not tokenize refuses
/// it before line 1 runs — nothing half-applies. Only `script -` streams.
#[test]
fn a_script_file_with_a_bad_line_runs_nothing_unlike_piped_stdin() {
    let _g = alone();
    let base = scratch("file-vs-stdin");
    let host_dir = base.path().join("host");
    std::fs::create_dir_all(&host_dir).expect("mkdir");
    setup_tracker_db(&host_dir);
    let common = [
        "--dir".to_string(),
        host_dir.display().to_string(),
        "--profile".to_string(),
        "dev".to_string(),
        "--db".to_string(),
        KEY.to_string(),
        "--format".to_string(),
        "json".to_string(),
    ];

    let text =
        "create-node --graph pm --type project title=Never\nset-attr 0 title \"unterminated\n";

    // From a file: exit 2, NOTHING printed, nothing committed.
    let file = base.path().join("broken.lcli");
    std::fs::write(&file, text).expect("write script");
    let mut args = common.to_vec();
    args.extend(["script".into(), file.display().to_string()]);
    let (code, out, err) = run_cli(&args);
    assert_eq!(code, 2, "{err}");
    assert!(out.is_empty(), "a bad file prints nothing: {out}");
    assert!(
        err.contains("line 2") && err.contains("never closed"),
        "{err}"
    );

    // The same bytes piped: line 1 RAN (it arrived first), then line 2 stops it.
    let mut args = common.to_vec();
    args.extend(["script".into(), "-".into()]);
    let mut proc = PipedScript::spawn(&args);
    proc.send("create-node --graph pm --type project title=StreamedFirst\n");
    assert_eq!(proc.recv_json("line 1 before the bad line")["node"], 0);
    proc.send("set-attr 0 title \"unterminated\n");
    let (code, err) = proc.wait_bounded(true);
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("-: line 2") && err.contains("never closed"),
        "{err}"
    );

    // The file committed nothing; the pipe committed its first line.
    let mut read = common.to_vec();
    read.extend(["read-node".into(), "0".into()]);
    let (code, out, err) = run_cli(&read);
    assert_eq!(code, 0, "{err}");
    let node: Json = serde_json::from_str(out.trim()).expect("json");
    assert_eq!(node["scalars"]["title"], "StreamedFirst");
}

#[test]
fn script_edge_cases_empty_stdin_conflict_and_schema_plan_flush() {
    let _g = alone();
    let base = scratch("edges");
    let host_dir = base.path().join("host");
    std::fs::create_dir_all(&host_dir).expect("mkdir");
    setup_tracker_db(&host_dir);

    let common = [
        "--dir".to_string(),
        host_dir.display().to_string(),
        "--profile".to_string(),
        "dev".to_string(),
        "--db".to_string(),
        KEY.to_string(),
    ];

    // 1. Empty / comments-only piped script exits 2 naming "-: no command".
    {
        let mut args = common.to_vec();
        args.extend(["script".into(), "-".into()]);
        let mut proc = PipedScript::spawn(&args);
        proc.send("# just a comment\n   \n");
        let (code, err) = proc.wait_bounded(false);
        assert_eq!(code, 2, "{err}");
        assert!(err.contains("-: no command"), "{err}");
    }

    // 2. Nonexistent file fails with exit 2 before opening anything.
    {
        let mut args = common.to_vec();
        args.extend([
            "script".into(),
            base.path().join("missing.lcli").display().to_string(),
        ]);
        let (code, _, err) = run_cli(&args);
        assert_eq!(code, 2, "{err}");
        assert!(err.contains("missing.lcli"), "{err}");
    }

    // 3. `schema apply -` and `schema plan -` inside `script -` are refused cleanly.
    for sub in ["apply", "plan"] {
        let mut args = common.to_vec();
        args.extend(["script".into(), "-".into()]);
        let mut proc = PipedScript::spawn(&args);
        proc.send(&format!("schema {sub} -\n"));
        let (code, err) = proc.wait_bounded(true);
        assert_eq!(code, 2, "{err}");
        assert!(
            err.contains("-: line 1") && err.contains("stdin"),
            "stdin conflict named for `schema {sub} -`: {err}"
        );
    }

    // 4. `schema plan <failing_file>` inside `script -` flushes its plan table
    //    to stdout before stopping with exit 1.
    let bad_schema = base.path().join("reject.lschema");
    std::fs::write(&bad_schema, "graph create pm \"duplicate\"\n").expect("write schema");
    {
        let mut args = common.to_vec();
        args.extend([
            "--format".into(),
            "text".into(),
            "script".into(),
            "-".into(),
        ]);
        let mut proc = PipedScript::spawn(&args);
        proc.send(&format!("schema plan {}\n", bad_schema.display()));
        let header = proc.recv_line("schema plan header flushed");
        let row = proc.recv_line("schema plan rejection row flushed");
        assert!(
            header.contains("op") && header.contains("accepted"),
            "{header}"
        );
        assert!(row.contains("false"), "rejected op row: {row}");
        let (code, err) = proc.wait_bounded(true);
        assert_eq!(code, 1, "{err}");
        assert!(err.contains("-: line 1"), "{err}");
    }

    // 5. CRLF lines and TEXT format stream immediately; an uncommitted txn at
    //    EOF is discarded cleanly; non-UTF-8 on a later line exits 2 naming the
    //    line while keeping earlier commits.
    {
        let mut args = common.to_vec();
        args.extend([
            "--format".into(),
            "text".into(),
            "script".into(),
            "-".into(),
        ]);
        let mut proc = PipedScript::spawn(&args);
        proc.send("create-node --graph pm --type project title=CrlfText\r\n");
        let l1 = proc.recv_line("text line 1");
        assert!(l1.contains("node") && l1.contains('0'), "{l1}");
        proc.send("txn begin\r\n");
        let t1 = proc.recv_line("txn open text");
        assert!(t1.contains("txn") && t1.contains("open"), "{t1}");
        proc.send("create-node --graph pm --type task --parent 0 title=Uncommitted\r\n");
        let u1 = proc.recv_line("uncommitted node");
        assert!(u1.contains("node") && u1.contains('1'), "{u1}");
        proc.close_stdin();
        let (code, err) = proc.wait_bounded(false);
        assert_eq!(code, 0, "clean EOF with open txn: {err}");
    }
    {
        let mut args = common.to_vec();
        args.extend([
            "--format".into(),
            "json".into(),
            "script".into(),
            "-".into(),
        ]);
        let mut proc = PipedScript::spawn(&args);
        proc.send("set-attr 0 title KeptBeforeUtf8\n");
        let _ = proc.recv_json("line 1 before invalid utf8");
        proc.send_bytes(&[0xff, 0xfe, b'\n']);
        let (code, err) = proc.wait_bounded(true);
        assert_eq!(code, 2, "{err}");
        assert!(err.contains("-: line 2: not UTF-8"), "{err}");
    }
    // Verify node 0 has KeptBeforeUtf8 and node 1 (uncommitted) does not exist.
    {
        let mut args = common.to_vec();
        args.extend(["--format".into(), "json".into(), "snapshot".into()]);
        let (code, out, err) = run_cli(&args);
        assert_eq!(code, 0, "{err}");
        let lines: Vec<Json> = out
            .lines()
            .map(|l| serde_json::from_str::<Json>(l).expect("json"))
            .collect();
        let nodes: Vec<&Json> = lines.iter().filter(|v| v["kind"] == "node").collect();
        assert_eq!(
            nodes.len(),
            1,
            "uncommitted node was not persisted: {nodes:?}"
        );
        assert!(
            lines
                .iter()
                .any(|v| v["attr"] == "title" && v["value"] == "KeptBeforeUtf8"),
            "title kept before non-utf8 line: {lines:?}"
        );
    }

    // Check Host still opens cleanly with no stale lock.
    let host = Host::open(&host_dir).expect("host open");
    assert_eq!(host.list().len(), 1);
}
