//! T-519 acceptance (SPEC-02 §5, §6, §9; BACKLOG ED-77): interactive `shell`
//! over a network connection or an embedded data directory — a session held
//! open, live server-pushed `watch` events printing as they happen, multi-line
//! transactions, page-by-page cursor fetching, keepalive while idle, error
//! resilience, and `.help`.

use lattice_tx::Kernel;
use lattice_wire::auth::{AuthEngine, AuthMethod, PolicyRule, PolicyTable, TlsState};
use latticedb::config::profiles::load_profile;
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
transition add finish --model flow --from running --to done --actor human
transition add fail --model flow --from running --to failed --actor human
node-type create project \"Project\" --model flow --key-type ordinal --set meta
node-type create task \"Task\" --model flow --key-type ordinal --parent project --set meta --set task_table
role create owner read-subtree write-structure write-attribute invoke-action administer
";

fn scratch(label: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::made(&format!("t519-{label}"))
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

fn setup_db(host_dir: &Path) {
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

    let schema_file = host_dir.parent().expect("parent").join("t519.lschema");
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

fn serve_peer(db_dir: &Path, socket: &Path, keepalive_ms: u64, misses: u32) -> ServeHandle {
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
            keepalive_interval_ms: keepalive_ms,
            keepalive_misses: misses,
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

struct ShellProc {
    child: Option<evidence::Spawned>,
    stdin: Option<std::process::ChildStdin>,
    lines: Receiver<String>,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
}

impl Drop for ShellProc {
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

impl ShellProc {
    fn spawn(args: &[String]) -> Self {
        let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
        argv.extend_from_slice(args);
        let mut child = evidence::start(&argv, |cmd: &mut Command| {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        })
        .expect("spawn shell");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let stderr_pipe = child.stderr.take().expect("stderr");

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

    fn send(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(line.as_bytes()).expect("write stdin");
        stdin.flush().expect("flush stdin");
    }

    fn recv_line(&self, context: &str) -> String {
        self.lines
            .recv_timeout(STEP_TIMEOUT)
            .unwrap_or_else(|e| panic!("timed out waiting for shell output ({context}): {e}"))
    }

    fn recv_json(&self, context: &str) -> Json {
        let line = self.recv_line(context);
        serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("bad JSON line ({context}): {line:?}: {e}"))
    }

    /// Receive JSON lines until `pred` matches one, returning all collected lines.
    fn recv_json_until(&self, context: &str, pred: impl Fn(&Json) -> bool) -> Vec<Json> {
        let deadline = Instant::now() + STEP_TIMEOUT;
        let mut seen = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .unwrap_or_else(|e| panic!("timed out waiting for ({context}); saw {seen:?}: {e}"));
            let val: Json = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("bad JSON ({context}): {line:?}: {e}"));
            let matched = pred(&val);
            seen.push(val);
            if matched {
                return seen;
            }
        }
    }

    /// Assert no stdout line arrives within `wait`.
    fn assert_quiet(&self, wait: Duration, context: &str) {
        if let Ok(line) = self.lines.recv_timeout(wait) {
            panic!("expected quiet stdout ({context}), but got: {line:?}");
        }
    }

    fn wait_exit(mut self, close_stdin: bool) -> (i32, String) {
        if close_stdin {
            self.stdin.take();
        }
        let mut child = self.child.take().expect("child");
        let deadline = Instant::now() + STEP_TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().expect("try_wait") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("shell did not exit within {STEP_TIMEOUT:?}");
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

#[test]
fn shell_client_live_watch_pushes_events_while_idle_plus_txn_cursor_and_help() {
    let _g = alone();
    let base = scratch("client");
    let host_dir = base.path().join("host");
    std::fs::create_dir_all(&host_dir).expect("mkdir");
    setup_db(&host_dir);

    let sock = base.path().join("shell.sock");
    let handle = serve_peer(&host_dir.join(KEY), &sock, 500, 3);
    let connect = format!("host={} dbname={KEY}", sock.display());

    let mut shell = ShellProc::spawn(&[
        "--connect".into(),
        connect.clone(),
        "--format".into(),
        "json".into(),
        "shell".into(),
    ]);

    // 1. `.help` lists dot-commands and session verbs, then session stays open.
    shell.send(".help\n");
    let mut help_lines = Vec::new();
    // Collect help text until a subsequent `status` JSON record arrives.
    shell.send("status\n");
    loop {
        let line = shell.recv_line(".help + status");
        if line.starts_with('{') {
            let status: Json = serde_json::from_str(&line).expect("status json");
            assert_eq!(status["key"], KEY);
            break;
        }
        help_lines.push(line);
    }
    let help = help_lines.join("\n");
    for needle in [
        ".help",
        ".quit",
        ".format",
        ".watches",
        "watch sub",
        "watch unsub",
        "txn begin",
        "cursor open",
        "cursor fetch",
        "create-node",
        "snapshot",
    ] {
        assert!(
            help.contains(needle),
            "missing `{needle}` in .help:\n{help}"
        );
    }

    // 2. Subscribe to a LIVE watch.
    shell.send("watch sub --kinds state,attr,struct,action\n");
    let sub = shell.recv_json("watch sub ack");
    assert_eq!(sub["subscribed"], true, "{sub}");
    let watch_id = sub["watch_id"].as_u64().expect("watch_id");
    assert!(watch_id >= 1, "{sub}");

    // 3. While the shell sits IDLE (no input sent!), a SECOND client commits
    //    writes and an action — the server pushes events that print LIVE!
    let client_b = |args: &[&str]| {
        let mut all = vec!["--connect".to_string(), connect.clone()];
        all.extend(args.iter().map(|s| (*s).to_string()));
        let (code, _, err) = run_cli(&all);
        assert_eq!(code, 0, "client B {:?}: {err}", args);
    };
    client_b(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "project",
        "title=RemoteP",
    ]);
    let pushed_p = shell.recv_json_until("live pushed project event", |v| {
        v["event"] == "watch" && v["kind"] == "struct" && v["node"] == 0
    });
    assert!(
        pushed_p.iter().all(|v| v["watch_id"] == watch_id),
        "all events belong to watch {watch_id}: {pushed_p:?}"
    );

    client_b(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "task",
        "--parent",
        "0",
        "title=RemoteT",
    ]);
    client_b(&["action", "1", "start"]);
    let pushed_act = shell.recv_json_until("live pushed action event", |v| {
        v["event"] == "watch"
            && v["kind"] == "action"
            && v["node"] == 1
            && v["transition"] == "start"
    });
    assert!(
        pushed_act
            .iter()
            .any(|v| v["event"] == "watch" && v["kind"] == "state" && v["node"] == 1),
        "state event also pushed live: {pushed_act:?}"
    );

    // 4. `.watches` lists active watch 1.
    shell.send(".watches\n");
    let listed = shell.recv_json_until(".watches", |v| {
        v.get("watch_id").is_some() && v.get("event").is_none()
    });
    let wrow = listed.last().expect("row");
    assert_eq!(wrow["watch_id"], watch_id);

    // 5. Unsubscribe from watch 1; subsequent remote writes push NOTHING.
    shell.send(&format!("watch unsub {watch_id}\n"));
    let unsub = shell.recv_json_until("watch unsub", |v| v["unsubscribed"] == true);
    assert_eq!(unsub.last().expect("unsub")["watch_id"], watch_id);

    client_b(&["set-attr", "0", "title", "SilentAfterUnsub"]);
    shell.assert_quiet(Duration::from_millis(200), "after watch unsub");

    // 6. Transaction spanning multiple lines in the shell.
    shell.send("txn begin\n");
    assert_eq!(shell.recv_json("txn begin")["txn"], "open");
    shell.send("create-node --graph pm --type task --parent 0 title=ShellTxn\n");
    assert_eq!(shell.recv_json("txn create-node")["node"], 2);
    shell.send("set-attr 2 amount 77\n");
    assert_eq!(shell.recv_json("txn set-attr")["set"], true);
    shell.send("txn commit\n");
    let committed = shell.recv_json("txn commit");
    assert_eq!(committed["txn"], "committed", "{committed}");

    // 7. Error resilience + DEC-53 recovery inside an interactive shell:
    //    a failing command inside a txn prints on stderr, keeps shell open,
    //    `txn rollback` clears it, syntax error & unknown dot-command keep shell open.
    shell.send("txn begin\n");
    assert_eq!(shell.recv_json("txn2 begin")["txn"], "open");
    shell.send("action 2 nosuch_transition\n");
    shell.send("txn rollback\n");
    assert_eq!(shell.recv_json("txn2 rollback")["txn"], "rolled_back");
    shell.send("set-attr 2 title \"unterminated\n");
    shell.send(".nonexistent\n");
    shell.send("read-node 2\n");
    let n2 = shell.recv_json("read-node 2 after errors");
    assert_eq!(n2["scalars"]["amount"], 77);
    assert_eq!(n2["scalars"]["title"], "ShellTxn");

    // 8. Cursor paged page by page inside the shell.
    shell.send("append-rows 1 --set task_table --rows \"log=10;log=20;log=30;log=40;log=50\"\n");
    let appended = shell.recv_json("append-rows");
    assert_eq!(appended["count"], 5);

    shell.send("cursor open --attr log\n");
    let cur_id = shell.recv_json("cursor open")["cursor"]
        .as_u64()
        .expect("cursor id");

    shell.send(&format!("cursor fetch {cur_id} --rows 2\n"));
    let r0 = shell.recv_json("page 1 row 0");
    let r1 = shell.recv_json("page 1 row 1");
    assert_eq!(
        (r0["k"].as_u64(), r0["value"].as_i64()),
        (Some(0), Some(10))
    );
    assert_eq!(
        (r1["k"].as_u64(), r1["value"].as_i64()),
        (Some(1), Some(20))
    );

    shell.send(&format!("cursor fetch {cur_id} --rows 2\n"));
    let r2 = shell.recv_json("page 2 row 0");
    let r3 = shell.recv_json("page 2 row 1");
    assert_eq!(
        (r2["k"].as_u64(), r2["value"].as_i64()),
        (Some(2), Some(30))
    );
    assert_eq!(
        (r3["k"].as_u64(), r3["value"].as_i64()),
        (Some(3), Some(40))
    );

    shell.send(&format!("cursor fetch {cur_id} --rows 2\n"));
    let r4 = shell.recv_json("page 3 row 0");
    assert_eq!(
        (r4["k"].as_u64(), r4["value"].as_i64()),
        (Some(4), Some(50))
    );

    shell.send(&format!("cursor close {cur_id}\n"));
    assert_eq!(shell.recv_json("cursor close")["closed"], true);

    // 9. `.format` live toggle inside the shell.
    shell.send(".format text\n");
    assert!(shell.recv_line(".format text").contains("text"));
    shell.send("read-node 0\n");
    shell.send(".format json\n");
    let mut saw_title = false;
    loop {
        let l = shell.recv_line("text read-node + format json");
        if l.starts_with('{') {
            let fmt_back: Json = serde_json::from_str(&l).expect("format json");
            assert_eq!(fmt_back["format"], "json");
            break;
        }
        if l.contains("SilentAfterUnsub") {
            saw_title = true;
        }
    }
    assert!(saw_title, "switched to text output live");

    // 10. Clean exit via `.quit` while stdin is still open.
    shell.send(".quit\n");
    let (code, err) = shell.wait_exit(false);
    assert_eq!(code, 0, "clean .quit exit: {err}");
    assert!(
        err.contains("nosuch_transition"),
        "refusal logged to stderr: {err}"
    );
    assert!(
        err.contains("never closed"),
        "syntax error logged to stderr: {err}"
    );
    assert!(
        err.contains(".nonexistent"),
        "unknown dot-command logged: {err}"
    );

    drop(handle.shutdown().expect("shutdown"));
}

#[test]
fn shell_embedded_session_txn_cursor_live_watch_and_eof_exit() {
    let _g = alone();
    let base = scratch("embedded");
    let host_dir = base.path().join("host");
    std::fs::create_dir_all(&host_dir).expect("mkdir");
    setup_db(&host_dir);

    let mut shell = ShellProc::spawn(&[
        "--dir".into(),
        host_dir.display().to_string(),
        "--profile".into(),
        "dev".into(),
        "--db".into(),
        KEY.into(),
        "--format".into(),
        "json".into(),
        "shell".into(),
    ]);

    // Live watch in embedded mode fires immediately after own writes.
    shell.send("watch sub --kinds struct,attr\n");
    let sub = shell.recv_json("embedded watch sub");
    assert_eq!(sub["subscribed"], true);
    let wid = sub["watch_id"].as_u64().expect("wid");

    shell.send("create-node --graph pm --type project title=EmbRoot\n");
    let created = shell.recv_json("embedded create-node");
    assert_eq!(created["node"], 0);
    let evs = shell.recv_json_until("embedded watch struct event", |v| {
        v["event"] == "watch" && v["watch_id"] == wid && v["kind"] == "struct" && v["node"] == 0
    });
    let create_lsn = evs
        .last()
        .and_then(|v| v["lsn"].as_u64())
        .expect("create lsn");

    // A second write must advance cursor_lsn and NOT re-emit the earlier struct event.
    shell.send("set-attr 0 title EmbRoot2\n");
    let after_set = shell.recv_json_until("embedded second write attr event", |v| {
        v["event"] == "watch"
            && v["watch_id"] == wid
            && v["kind"] == "attr"
            && v["node"] == 0
            && v["lsn"].as_u64().is_some_and(|l| l > create_lsn)
    });
    assert!(
        !after_set
            .iter()
            .any(|v| v["event"] == "watch" && v["kind"] == "struct"),
        "cursor_lsn advanced so earlier struct event is not re-emitted: {after_set:?}"
    );

    shell.send(&format!("watch unsub {wid}\n"));
    let unsub = shell.recv_json_until("embedded watch unsub", |v| v["unsubscribed"] == true);
    assert_eq!(unsub.last().expect("unsub")["watch_id"], wid);

    // Multi-line txn + cursor pagination in embedded shell.
    shell.send("txn begin\n");
    assert_eq!(shell.recv_json("emb txn begin")["txn"], "open");
    shell.send("create-node --graph pm --type task --parent 0 title=EmbTask\n");
    assert_eq!(shell.recv_json("emb txn node")["node"], 1);
    shell.send("append-cells 1 log 100 200 300\n");
    assert_eq!(shell.recv_json("emb append-cells")["set"], true);
    shell.send("txn commit\n");
    assert_eq!(shell.recv_json("emb txn commit")["txn"], "committed");

    shell.send("cursor open --attr log\n");
    let cid = shell.recv_json("emb cursor open")["cursor"]
        .as_u64()
        .expect("cid");
    shell.send(&format!("cursor fetch {cid} --rows 2\n"));
    assert_eq!(shell.recv_json("emb page 1 row 0")["value"], 100);
    assert_eq!(shell.recv_json("emb page 1 row 1")["value"], 200);
    shell.send(&format!("cursor fetch {cid} --rows 2\n"));
    assert_eq!(shell.recv_json("emb page 2 row 0")["value"], 300);
    shell.send(&format!("cursor close {cid}\n"));
    assert_eq!(shell.recv_json("emb cursor close")["closed"], true);

    // Refusal keeps embedded shell open; unknown watch unsub & `database list` keep it open;
    // `watch sub --since 0` delivers backlog immediately; EOF exits cleanly.
    shell.send("delete-node 999\n");
    shell.send("watch unsub 999\n");
    shell.send("database list\n");
    shell.send("watch sub --since 0 --kinds struct\n");
    let sub2 = shell.recv_json("embedded backlog watch sub");
    assert_eq!(sub2["subscribed"], true);
    let wid2 = sub2["watch_id"].as_u64().expect("wid2");
    let backlog = shell.recv_json_until("embedded backlog event", |v| {
        v["event"] == "watch" && v["watch_id"] == wid2 && v["kind"] == "struct" && v["node"] == 1
    });
    assert!(
        backlog.iter().any(|v| v["node"] == 0),
        "backlog includes earlier node 0 too: {backlog:?}"
    );
    shell.send("status\n");
    let st = shell.recv_json("emb status after refusal");
    assert_eq!(st["key"], KEY);

    let (code, err) = shell.wait_exit(true);
    assert_eq!(code, 0, "clean EOF exit: {err}");
    assert!(err.contains("NOT_FOUND"), "refusal on stderr: {err}");
    assert!(err.contains("unknown watch 999"), "unknown watch: {err}");
    assert!(
        err.contains("Host registry"),
        "embedded database guard: {err}"
    );

    // Verify persistence after embedded shell exited.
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
    let n1: Json = serde_json::from_str(out.trim()).expect("json");
    assert_eq!(n1["scalars"]["title"], "EmbTask");
}

#[test]
fn shell_client_answers_keepalive_while_idle_and_exits_on_server_shutdown() {
    let _g = alone();
    let base = scratch("keepalive");
    let host_dir = base.path().join("host");
    std::fs::create_dir_all(&host_dir).expect("mkdir");
    setup_db(&host_dir);

    let sock = base.path().join("ka.sock");
    // Short keepalive: server sends PING every 120 ms, disconnects after 2 misses (~240 ms).
    let handle = serve_peer(&host_dir.join(KEY), &sock, 120, 2);
    let connect = format!("host={} dbname={KEY}", sock.display());

    let mut shell = ShellProc::spawn(&[
        "--connect".into(),
        connect,
        "--format".into(),
        "json".into(),
        "shell".into(),
    ]);

    shell.send("status\n");
    assert_eq!(shell.recv_json("initial status")["key"], KEY);

    // Sit completely idle for 600 ms (> 2× keepalive timeout); shell MUST answer PINGs.
    thread::sleep(Duration::from_millis(600));
    shell.send("status\n");
    assert_eq!(shell.recv_json("status after idle keepalive")["key"], KEY);

    // Shut down the server while the shell is open and stdin stays open:
    // shell MUST detect the closed connection and exit 3 immediately.
    drop(handle.shutdown().expect("shutdown"));
    let (code, err) = shell.wait_exit(false);
    assert_eq!(code, 3, "server disconnect exits 3: {err}");
    assert!(
        err.contains("ended the stream"),
        "disconnect reason reported: {err}"
    );
}

#[test]
fn shell_text_live_watch_and_mode_guards() {
    let _g = alone();
    let base = scratch("text");
    let host_dir = base.path().join("host");
    std::fs::create_dir_all(&host_dir).expect("mkdir");
    setup_db(&host_dir);

    let sock = base.path().join("text.sock");
    let handle = serve_peer(&host_dir.join(KEY), &sock, 500, 3);
    let connect = format!("host={} dbname={KEY}", sock.display());

    // Guard: `watch sub` is refused outside shell (one-shot exit 2).
    let (code, _, err) = run_cli(&[
        "--connect".into(),
        connect.clone(),
        "watch".into(),
        "sub".into(),
    ]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("shell"), "{err}");

    // Guard: `shell` takes no positional arguments.
    let (code, _, err) = run_cli(&[
        "--connect".into(),
        connect.clone(),
        "shell".into(),
        "extra".into(),
    ]);
    assert_eq!(code, 2, "{err}");

    // Text-mode live watch prints compact single-line `[watch <id>] ...` on push.
    let mut shell = ShellProc::spawn(&[
        "--connect".into(),
        connect.clone(),
        "--format".into(),
        "text".into(),
        "shell".into(),
    ]);
    shell.send("watch sub --kinds struct\n");
    let mut saw_sub = false;
    for _ in 0..4 {
        let line = shell.recv_line("text watch sub");
        if line.contains("subscribed") && line.contains("true") {
            saw_sub = true;
            break;
        }
    }
    assert!(saw_sub);

    let (code, _, err) = run_cli(&[
        "--connect".into(),
        connect,
        "create-node".into(),
        "--graph".into(),
        "pm".into(),
        "--type".into(),
        "project".into(),
        "title=TextPush".into(),
    ]);
    assert_eq!(code, 0, "{err}");

    let event_line = shell.recv_line("text pushed event");
    assert!(
        event_line.starts_with("[watch 1]")
            && event_line.contains("kind=struct")
            && event_line.contains("node=0"),
        "compact text watch line: {event_line:?}"
    );

    // Text-mode cursor exhaustion note `(end of cursor)` when 0 rows remain.
    shell.send("cursor open --attr title\n");
    let open_line = shell.recv_line("text cursor open");
    assert!(open_line.contains("cursor"), "{open_line}");
    let cid: u64 = open_line
        .split_whitespace()
        .last()
        .expect("id")
        .parse()
        .expect("u64");
    shell.send(&format!("cursor fetch {cid} --rows 10\n"));
    let _hdr = shell.recv_line("cursor hdr");
    let _row = shell.recv_line("cursor row");
    shell.send(&format!("cursor fetch {cid} --rows 10\n"));
    assert_eq!(shell.recv_line("cursor end note"), "(end of cursor)");
    shell.send(&format!("cursor close {cid}\n"));
    let _ = shell.recv_line("close 1");
    let _ = shell.recv_line("close 2");

    // `schema apply -` inside shell is refused cleanly and keeps the shell open.
    shell.send("schema apply -\n");
    shell.send("status\n");
    let st_line = shell.recv_line("status after schema - refusal");
    assert!(
        st_line.contains("database") || st_line.contains(KEY),
        "{st_line}"
    );

    shell.send(".exit\n");
    let (code, err) = shell.wait_exit(false);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("stdin"), "schema - refusal on stderr: {err}");

    drop(handle.shutdown().expect("shutdown"));
}
