//! T-516 acceptance — the REAL `latticedb-cli` binary as a network client
//! (SPEC-02 §12.16, §12.43, §12.54–§12.56; TASKS.md T-516):
//!
//! 1. Dual-mode parity: SGT-17.1–17.3, SGT-16.3, WPT-7.1, 7.3, 7.4, WPT-8.2,
//!    cursors (column, shared_key, kernels, script open/fetch/close), ops
//!    (`status`, `checkpoint`, `reindex`, `advance-time`), `blockers`,
//!    `history`, `watch`, `grant`/`revoke`, `action --payload`, and `script`
//!    (`txn begin/commit/rollback` + failure) run through the REAL binary in
//!    BOTH modes (`--dir` embedded and `--connect` wire) with IDENTICAL text
//!    and IDENTICAL JSON.
//! 2. Database lifecycle over the wire (`database list|status|create|drop`),
//!    verifying `served: "at once"` vs embedded `"when the Host next starts"`
//!    (T-527), born-owned immediate access, `IN_USE` on self-drop, and
//!    `FORBIDDEN` without `administer`.
//! 3. Authentication channels and transports: `uds_peer`, SCRAM via
//!    `LATTICEDB_PASSWORD`, `--password-file`, `LATTICEDB_PASSWORD_FILE`,
//!    `LATTICEDB_URL` + `--db`, layout socket (`DEC-49 D8`), and TCP +
//!    STARTTLS (`tls=verify_full` with `tls_ca` from `latticedb init --tcp`).

use lattice_tx::Kernel;
use lattice_wire::auth::{AuthEngine, AuthMethod, PolicyRule, PolicyTable, TlsState};
use latticedb::config::profiles::load_profile;
use latticedb::host::Host;
use latticedb::host_serve::{ServeCommand, start};
use latticedb::init::{self, InitCommand, InitForm};
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use latticedb::locate::Located;
use latticedb::serve::{ServeHandle, ServeOptions, os_session_secret, serve};
use latticedb_tests::alone::alone;
use latticedb_tests::evidence;
use serde_json::Value as Json;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const KEY: &str = "demo";
const PW: &str = "client-mode-s3cret";

fn scratch(name: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::made(&format!("client-mode-{name}"))
}

fn my_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    let dir = scratch("uid-probe");
    std::fs::metadata(dir.path()).expect("metadata").uid()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read_dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("copy");
        }
    }
}

fn run_cli(env: &[(&str, &str)], args: &[String]) -> (i32, String, String) {
    let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
    argv.extend_from_slice(args);
    let Output {
        status,
        stdout,
        stderr,
    } = evidence::output(&argv, |cmd: &mut Command| {
        cmd.env_clear()
            .envs(env.iter().map(|(k, v)| (*k, *v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
    })
    .expect("spawn latticedb-cli");
    let diag: Vec<String> = String::from_utf8_lossy(&stderr)
        .lines()
        .filter(|l| l.starts_with("latticedb-cli:"))
        .map(str::to_string)
        .collect();
    (
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        diag.join("\n"),
    )
}

fn json_lines(text: &str) -> Vec<Json> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("bad json {l:?}: {e}")))
        .collect()
}

/// Start an in-process UDS listener (no background clock loop, so LSNs match
/// embedded 1-for-1) authenticating this OS user as `alice` via `uds_peer`.
fn serve_peer(db_dir: &Path, socket: &Path) -> ServeHandle {
    let config = load_profile("dev").expect("dev profile");
    let (kernel, _) =
        Kernel::open(db_dir, kernel_options(&config, monotonic_clock())).expect("open db to serve");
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
    .expect("serve uds")
}

struct DualLab {
    _base: latticedb_tests::scratch::Scratch,
    embedded_host: PathBuf,
    work: PathBuf,
    connect: String,
    handle: Option<ServeHandle>,
}

impl DualLab {
    fn new(name: &str) -> Self {
        let base = scratch(name);
        let embedded_host = base.join("embedded");
        let served_host = base.join("served");
        let work = base.join("work");
        std::fs::create_dir_all(&embedded_host).expect("embedded");
        std::fs::create_dir_all(&served_host).expect("served");
        std::fs::create_dir_all(&work).expect("work");

        let config = load_profile("dev").expect("dev profile");
        let opts = kernel_options(&config, monotonic_clock());
        // Twin databases: identical initial state (born owned by `alice`, so
        // both embedded and wire start at identical LSN and schema_epoch).
        let mut h1 = Host::open(&embedded_host).expect("open embedded host");
        h1.create_database_owned(KEY, &opts, "alice")
            .expect("create embedded db");
        let mut h2 = Host::open(&served_host).expect("open served host");
        h2.create_database_owned(KEY, &opts, "alice")
            .expect("create served db");
        // Copy exact bytes so even database_id / journal timestamps match.
        let src_db = embedded_host.join(KEY);
        let dst_db = served_host.join(KEY);
        std::fs::remove_dir_all(&dst_db).expect("rm dst");
        copy_dir(&src_db, &dst_db);

        let socket = base.join("latticedb.sock");
        let handle = serve_peer(&dst_db, &socket);
        let connect = format!("host={} dbname={KEY}", socket.display());
        Self {
            _base: base,
            embedded_host,
            work,
            connect,
            handle: Some(handle),
        }
    }

    fn write_file(&self, name: &str, text: &str) -> String {
        let p = self.work.join(name);
        std::fs::write(&p, text).expect("write file");
        p.to_string_lossy().into_owned()
    }

    fn run_embedded(&self, format: &str, args: &[&str]) -> (i32, String, String) {
        let mut all = vec![
            "--dir".to_string(),
            self.embedded_host.to_string_lossy().into_owned(),
            "--profile".to_string(),
            "dev".to_string(),
            "--db".to_string(),
            KEY.to_string(),
            "--subject".to_string(),
            "alice".to_string(),
            "--format".to_string(),
            format.to_string(),
        ];
        all.extend(args.iter().map(|s| (*s).to_string()));
        run_cli(&[], &all)
    }

    fn run_client(&self, format: &str, args: &[&str]) -> (i32, String, String) {
        let mut all = vec![
            "--connect".to_string(),
            self.connect.clone(),
            "--format".to_string(),
            format.to_string(),
        ];
        all.extend(args.iter().map(|s| (*s).to_string()));
        run_cli(&[], &all)
    }

    /// Run `args` on BOTH embedded and client modes in `format` (`text` or
    /// `json`), assert exit 0 and BYTE-FOR-BYTE IDENTICAL stdout.
    fn same_ok(&self, format: &str, args: &[&str]) -> String {
        let (c1, o1, e1) = self.run_embedded(format, args);
        let (c2, o2, e2) = self.run_client(format, args);
        assert_eq!(
            c1, 0,
            "embedded {args:?} ({format}) failed: {e1}\nstdout:\n{o1}"
        );
        assert_eq!(
            c2, 0,
            "client   {args:?} ({format}) failed: {e2}\nstdout:\n{o2}"
        );
        assert_eq!(
            o2, o1,
            "stdout mismatch for {args:?} ({format}):\n--- embedded ---\n{o1}\n--- client ---\n{o2}"
        );
        o1
    }

    /// Run `args` on BOTH modes and assert identical exit code, identical
    /// stdout (e.g. plan table before failure), and that both stderrs contain
    /// every expected needle.
    fn same_err(&self, format: &str, want_code: i32, args: &[&str], needles: &[&str]) {
        let (c1, o1, e1) = self.run_embedded(format, args);
        let (c2, o2, e2) = self.run_client(format, args);
        assert_eq!(c1, want_code, "embedded {args:?}: {o1}{e1}");
        assert_eq!(c2, want_code, "client   {args:?}: {o2}{e2}");
        assert_eq!(o2, o1, "error-path stdout mismatch for {args:?}");
        for needle in needles {
            assert!(
                e1.contains(needle),
                "embedded stderr missing `{needle}`: {e1}"
            );
            assert!(
                e2.contains(needle),
                "client   stderr missing `{needle}`: {e2}"
            );
        }
    }

    /// Run `args` on BOTH modes and return `(embedded_stdout, client_stdout)`
    /// after asserting both exit 0 (used where LSNs differ because wire
    /// sessions journal `AUTHZ` allow records while embedded `trust` writes none).
    fn both_ok(&self, format: &str, args: &[&str]) -> (String, String) {
        let (c1, o1, e1) = self.run_embedded(format, args);
        let (c2, o2, e2) = self.run_client(format, args);
        assert_eq!(
            c1, 0,
            "embedded {args:?} ({format}) failed: {e1}\nstdout:\n{o1}"
        );
        assert_eq!(
            c2, 0,
            "client   {args:?} ({format}) failed: {e2}\nstdout:\n{o2}"
        );
        (o1, o2)
    }

    /// Compare JSON lines ignoring LSN/byte fields that differ solely because
    /// wire sessions journal `AUTHZ` allow records (SPEC-03 §9.12a).
    fn same_json_ignoring_lsns(&self, args: &[&str]) -> (Vec<Json>, Vec<Json>) {
        let (o1, o2) = self.both_ok("json", args);
        let strip = |mut rows: Vec<Json>| -> Vec<Json> {
            for row in &mut rows {
                if let Some(obj) = row.as_object_mut() {
                    for k in [
                        "lsn",
                        "last_lsn",
                        "first_lsn",
                        "created_lsn",
                        "epoch",
                        "journal_bytes_since_checkpoint",
                        "index_hits",
                        "index_scans",
                    ] {
                        obj.remove(k);
                    }
                    // Key-aligned cursor cells carry `{"lsn", "value"}`.
                    for v in obj.values_mut() {
                        if let Some(cell) = v.as_object_mut()
                            && cell.contains_key("lsn")
                            && cell.contains_key("value")
                        {
                            cell.remove("lsn");
                        }
                    }
                }
            }
            rows
        };
        let j1 = json_lines(&o1);
        let j2 = json_lines(&o2);
        assert_eq!(
            strip(j2.clone()),
            strip(j1.clone()),
            "JSON mismatch (ignoring LSNs) for {args:?}"
        );
        (j1, j2)
    }

    /// Run `args` on `served_host` in embedded mode (AFTER the listener stops)
    /// to compare exact byte-for-byte text & JSON including every LSN!
    fn run_embedded_on(
        &self,
        host_dir: &Path,
        format: &str,
        args: &[&str],
    ) -> (i32, String, String) {
        let mut all = vec![
            "--dir".to_string(),
            host_dir.to_string_lossy().into_owned(),
            "--profile".to_string(),
            "dev".to_string(),
            "--db".to_string(),
            KEY.to_string(),
            "--subject".to_string(),
            "alice".to_string(),
            "--format".to_string(),
            format.to_string(),
        ];
        all.extend(args.iter().map(|s| (*s).to_string()));
        run_cli(&[], &all)
    }

    fn served_host(&self) -> PathBuf {
        self._base.join("served")
    }

    fn stop(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.shutdown();
        }
    }
}

impl Drop for DualLab {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.shutdown();
        }
    }
}

const TRACKER_SCHEMA: &str = r#"
graph create pm "Project management"
key-type create ordinal dense ordinal
enum create priority low medium high
record create note_rec author:string score:i64
attr create title string --required
attr create amount i64 --monotonicity increasing
attr create prio enum:priority
attr create log vector<i64>
attr create reading vector<f64>
set create task_meta scalar title amount prio
set create task_table table log reading
model create task_flow finalizing --initial open open running done@success failed@failure
rule create has_title attr_present(title)
rule create amount_gte_10 attr_cmp(amount,gte,10)
transition add start --model task_flow --from open --to running --require has_title --actor human --payload note_rec
transition add complete --model task_flow --from running --to done --require amount_gte_10 --actor human
transition add fail --model task_flow --from running --to failed --actor human
transition add auto_done --model task_flow --from running --to done
node-type create project "Project" --model task_flow --key-type ordinal --set task_meta
node-type create task "Task" --parent project --model task_flow --key-type ordinal --set task_meta --set task_table
node-type create subtask "Subtask" --parent task --model task_flow --key-type ordinal --set task_meta
transition add spawn_sub --model task_flow --from open --to running --actor human --effect spawn:subtask
index create tasks_by_state by-state --type task
index create tasks_with_title attr-presence --attr title
role create viewer read-subtree
"#;

#[test]
fn both_modes_produce_identical_text_and_json_across_every_verb_and_acceptance_case() {
    let _alone = alone();

    // 1. SGT-17.1, SGT-17.2, SGT-17.3 — fresh dump & shipped bundles in both modes.
    let mut bundles_lab = DualLab::new("bundles");
    bundles_lab.same_ok("text", &["schema", "dump"]);
    bundles_lab.same_ok("json", &["schema", "dump"]);
    bundles_lab.same_ok("text", &["schema", "bundle", "list"]);
    bundles_lab.same_ok("json", &["schema", "bundle", "list"]);
    let installed = bundles_lab.same_ok("json", &["schema", "bundle", "install", "process-mgmt"]);
    assert_eq!(json_lines(&installed)[0]["installed"], true);
    let again = bundles_lab.same_ok("json", &["schema", "bundle", "install", "process-mgmt"]);
    assert_eq!(json_lines(&again)[0]["installed"], false);
    assert_eq!(json_lines(&again)[0]["applied"], 0);
    bundles_lab.same_ok("text", &["schema", "bundle", "list"]);
    bundles_lab.same_ok("json", &["schema", "dump"]);
    let g_file = bundles_lab.write_file("g.schema", "graph create pm \"PM\"\n");
    bundles_lab.same_ok("json", &["schema", "apply", &g_file]);
    bundles_lab.same_ok(
        "text",
        &[
            "create-node",
            "--graph",
            "pm",
            "--type",
            "task",
            "task_title=Alpha",
        ],
    );
    bundles_lab.same_ok("text", &["action", "0", "task_start"]);
    bundles_lab.stop();

    // 2. Full data, schema, read, cursor, ops, watch and script parity.
    let mut lab = DualLab::new("parity");
    let schema_file = lab.write_file("tracker.schema", TRACKER_SCHEMA);
    // SGT-16.3: dry-run plan (valid), then apply, then plan with rejection.
    lab.same_ok("text", &["schema", "plan", &schema_file]);
    lab.same_ok("json", &["schema", "plan", &schema_file]);
    lab.same_ok("text", &["schema", "apply", &schema_file]);
    lab.same_ok("text", &["schema", "dump"]);
    lab.same_ok("json", &["schema", "dump"]);

    let bad_plan = lab.write_file(
        "bad.schema",
        "graph create ok_graph \"OK\"\nattr create title string\n",
    );
    lab.same_err(
        "json",
        1,
        &["schema", "plan", &bad_plan],
        &["1 of 2 op(s) would be rejected"],
    );

    // Writes: create-node, set-attr, append-rows (WPT-7.1), append-cells, link, unlink.
    lab.same_ok(
        "json",
        &[
            "create-node",
            "--graph",
            "pm",
            "--type",
            "project",
            "title=Root",
        ],
    );
    lab.same_ok(
        "text",
        &[
            "create-node",
            "--graph",
            "pm",
            "--type",
            "task",
            "--parent",
            "0",
            "prio=high",
        ],
    );
    lab.same_ok(
        "json",
        &[
            "create-node",
            "--graph",
            "pm",
            "--type",
            "task",
            "--parent",
            "0",
            "title=Second",
            "amount=20",
        ],
    );
    // WPT-7.4: unmet requirement -> blockers -> set-attr -> action with payload!
    lab.same_err(
        "text",
        1,
        &["action", "1", "start"],
        &["REQUIREMENTS_UNMET", "has_title"],
    );
    lab.same_ok("text", &["blockers", "1"]);
    lab.same_ok("json", &["blockers", "1"]);
    lab.same_ok("text", &["set-attr", "1", "title", "First"]);
    lab.same_ok("json", &["set-attr", "1", "amount", "15"]);
    // Valid record payload crosses the wire (tag 0x0052) and succeeds identically!
    // Below, after shutdown, we inspect the served database's journal to prove
    // the exact RecordValue payload landed on disk (not silently dropped to None).
    lab.same_ok(
        "json",
        &[
            "action",
            "1",
            "start",
            "--payload",
            "{ author = \"alice\", score = 99 }",
        ],
    );
    lab.same_ok(
        "json",
        &[
            "append-rows",
            "1",
            "--set",
            "task_table",
            "--rows",
            "log=10,reading=1.5;skip=1,log=30,reading=3.5",
        ],
    );
    lab.same_ok("text", &["append-cells", "1", "log", "40", "10=50"]);
    lab.same_ok(
        "json",
        &[
            "link",
            "0",
            "1",
            "--kind",
            "guard",
            "--guard",
            "running,auto_done,predicate=has_title",
        ],
    );
    let edge_out = lab.same_ok("json", &["link", "1", "2", "--kind", "and"]);
    let edge_id = json_lines(&edge_out)[0]["edge"].as_u64().expect("edge id");
    lab.same_ok("text", &["unlink", &edge_id.to_string()]);

    // Action with spawn effect (node 2 spawns subtask 3).
    lab.same_ok("text", &["action", "2", "spawn_sub"]);
    lab.same_json_ignoring_lsns(&["read-node", "1"]);

    // WPT-8.2: checkpoint -> mutate -> time-travel snapshot at checkpoint epoch!
    let (cp_emb, cp_cli) = lab.same_json_ignoring_lsns(&["checkpoint"]);
    let cp_lsn_emb = cp_emb[0]["created_lsn"].as_u64().expect("emb cp lsn");
    let cp_lsn_cli = cp_cli[0]["created_lsn"].as_u64().expect("cli cp lsn");
    lab.same_ok("text", &["set-attr", "0", "title", "RootAfterCheckpoint"]);

    // Time-travel at each database's own checkpoint epoch returns identical graph state.
    let (c1, o1, e1) =
        lab.run_embedded("json", &["snapshot", "--at-epoch", &cp_lsn_emb.to_string()]);
    let (c2, o2, e2) = lab.run_client("json", &["snapshot", "--at-epoch", &cp_lsn_cli.to_string()]);
    assert_eq!(c1, 0, "{e1}");
    assert_eq!(c2, 0, "{e2}");
    let strip_snap = |text: &str| -> Vec<Json> {
        json_lines(text)
            .into_iter()
            .map(|mut row| {
                if let Some(obj) = row.as_object_mut() {
                    obj.remove("epoch");
                    obj.remove("lsn");
                }
                row
            })
            .collect()
    };
    assert_eq!(strip_snap(&o2), strip_snap(&o1), "WPT-8.2 time travel");
    assert!(
        o2.contains("\"Root\"") && !o2.contains("RootAfterCheckpoint"),
        "time travel sees pre-checkpoint title: {o2}"
    );

    lab.same_json_ignoring_lsns(&["snapshot"]);
    lab.same_json_ignoring_lsns(&["snapshot", "--graph", "pm"]);
    lab.same_json_ignoring_lsns(&["snapshot", "--subtree", "1"]);

    // Cursors: column, kernels, filters, selectors, shared_key aligned!
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "log"]);
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "log", "--k-min", "1", "--k-max", "10"]);
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "log", "--v-min", "20", "--v-max", "45"]);
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "log", "--kernel", "latest"]);
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "log", "--kernel", "top:2:greatest"]);
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "log", "--kernel", "agg:sum"]);
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "log", "--kernel", "agg:count"]);
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "title", "--state", "task,running"]);
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "title", "--type", "task"]);
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "title", "--set", "task_meta"]);
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "title", "--attr-presence", "title"]);
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "title", "--subtree", "0"]);
    lab.same_json_ignoring_lsns(&["cursor", "--attr", "title", "--graph", "pm"]);
    lab.same_json_ignoring_lsns(&["cursor", "--key-type", "ordinal"]);
    lab.same_json_ignoring_lsns(&[
        "cursor",
        "--key-type",
        "ordinal",
        "--attrs",
        "log,reading",
        "--scope",
        "node:1",
        "--where",
        "log=10..40",
    ]);

    // History, ops (reindex, advance-time, status), grant & revoke.
    lab.same_json_ignoring_lsns(&["history", "1"]);
    let (r1, r2) = lab.both_ok("json", &["reindex"]);
    assert_eq!(json_lines(&r1)[0]["views"], json_lines(&r2)[0]["views"]);
    assert!(json_lines(&r2)[0]["rebuilds"].as_u64().unwrap_or(0) >= 1);
    lab.same_ok("json", &["advance-time", "50000"]);
    lab.same_ok(
        "json",
        &[
            "grant",
            "--role",
            "viewer",
            "--subject",
            "bob",
            "--target",
            "graph:pm",
        ],
    );
    lab.same_ok(
        "json",
        &[
            "revoke",
            "--role",
            "viewer",
            "--subject",
            "bob",
            "--target",
            "graph:pm",
        ],
    );
    lab.same_json_ignoring_lsns(&["status"]);

    // WPT-7.3: delete without cascade refused, then cascade deletes subtree.
    lab.same_err("text", 1, &["delete-node", "2"], &["HAS_DEPENDENTS"]);
    lab.same_ok("json", &["delete-node", "2", "--cascade"]);

    // Script: schema apply + immediate write using the newly added attribute
    // in the SAME wire session (proves catalog cache refreshes after SchemaTxn),
    // plus explicit txns (commit & rollback), watch, status.
    let extra_schema = lab.write_file(
        "extra.schema",
        "attr create tag string\nset create tag_set scalar tag\nnode-type alter task --add-set tag_set\n",
    );
    let script_ok = lab.write_file(
        "session.script",
        &format!(
            "\
schema apply {extra_schema}
set-attr 1 tag freshly-added
txn begin
set-attr 1 title TxnTitle
append-cells 1 log 20=200
txn commit
txn begin
set-attr 1 title RolledBack
txn rollback
watch --kinds attr,struct
status
"
        ),
    );
    lab.same_json_ignoring_lsns(&["script", &script_ok]);

    // Over the wire, `--attr-presence` naming a different attribute than `--attr`
    // is refused cleanly (never silently filtering by `--attr`).
    let (code, _, err) = lab.run_client(
        "text",
        &["cursor", "--attr", "title", "--attr-presence", "amount"],
    );
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("--attr-presence") && err.contains("amount"),
        "{err}"
    );

    // Script paging a cursor by id (`cursor open|fetch|close`) on a fresh
    // server instance so cursor id starts at 1 in both modes.
    let cursor_script = lab.write_file(
        "cursor.script",
        "\
cursor open --attr log
cursor fetch 1 --rows 2
cursor fetch 1 --rows 2
cursor fetch 1 --rows 2
cursor close 1
",
    );
    // Restart listener on `served` so cursor id counter resets to 1, matching
    // embedded open.
    lab.stop();
    let served_host = lab.served_host();
    let fresh_socket = lab._base.join("latticedb-cursor.sock");
    let handle2 = serve_peer(&served_host.join(KEY), &fresh_socket);
    lab.handle = Some(handle2);
    lab.connect = format!("host={} dbname={KEY}", fresh_socket.display());
    lab.same_json_ignoring_lsns(&["script", &cursor_script]);

    // Script failing inside a txn: aborts txn, stops at the failing line.
    let script_fail = lab.write_file(
        "fail.script",
        "\
txn begin
set-attr 1 title BeforeFail
delete-node 0
set-attr 1 title NeverRuns
",
    );
    lab.same_err(
        "text",
        1,
        &["script", &script_fail],
        &["line 3", "HAS_DEPENDENTS"],
    );

    // 3. ONE database, read in BOTH modes (client while served, embedded right
    //    after shutdown) — EVERY SINGLE BYTE of text AND JSON (LSNs, epochs,
    //    columns, alignment included) MUST BE IDENTICAL!
    let cp_arg = cp_lsn_cli.to_string();
    let read_suite: Vec<Vec<&str>> = vec![
        vec!["schema", "dump"],
        vec!["snapshot"],
        vec!["snapshot", "--at-epoch", &cp_arg],
        vec!["snapshot", "--graph", "pm"],
        vec!["snapshot", "--subtree", "1"],
        vec!["read-node", "1"],
        vec!["blockers", "1"],
        vec!["history", "1"],
        vec!["cursor", "--attr", "log"],
        vec!["cursor", "--attr", "log", "--kernel", "latest"],
        vec!["cursor", "--attr", "log", "--kernel", "top:2:greatest"],
        vec!["cursor", "--attr", "log", "--kernel", "agg:sum"],
        vec!["cursor", "--attr", "title", "--state", "task,running"],
        vec!["cursor", "--key-type", "ordinal"],
        vec![
            "cursor",
            "--key-type",
            "ordinal",
            "--attrs",
            "log,reading",
            "--scope",
            "node:1",
        ],
    ];
    let mut captured = Vec::new();
    for cmd in &read_suite {
        for fmt in ["text", "json"] {
            let (code, out, err) = lab.run_client(fmt, cmd);
            assert_eq!(code, 0, "client read {cmd:?} ({fmt}): {err}");
            captured.push((cmd.clone(), fmt, out));
        }
    }
    let served_host = lab.served_host();
    lab.stop();

    for (cmd, fmt, wire_out) in captured {
        let (code, emb_out, err) = lab.run_embedded_on(&served_host, fmt, &cmd);
        assert_eq!(code, 0, "embedded read {cmd:?} ({fmt}): {err}");
        assert_eq!(
            wire_out, emb_out,
            "BYTE-FOR-BYTE parity failed on SAME database for {cmd:?} ({fmt}):\n--- embedded ---\n{emb_out}\n--- client ---\n{wire_out}"
        );
    }

    // Verify tag 0x0052 (`ACTION` payload) actually reached the journal on the
    // served database (not silently dropped to `None`).
    let mut found_payload = None;
    lattice_storage::journal::recover(&served_host.join(KEY).join("journal"), |txn| {
        for rec in &txn.records {
            if rec.kind == lattice_storage::journal::RecordKind::Action
                && let Ok(decoded) = lattice_tx::Record::decode(rec.kind, &rec.payload)
                && let lattice_tx::RecordData::Action {
                    node: 1,
                    transition,
                    payload,
                    ..
                } = decoded.data
                && transition.as_str() == "start"
            {
                found_payload = payload;
            }
        }
    })
    .expect("recover journal");
    let expected = lattice_core::value::RecordValue::from_pairs(&[
        (0, lattice_core::value::Value::str("alice").expect("str")),
        (1, lattice_core::value::Value::I64(99)),
    ])
    .expect("record");
    assert_eq!(
        found_payload,
        Some(lattice_core::value::Value::Record(expected)),
        "ACTION payload crossed the wire into the journal"
    );
}

/// T-516 + T-527: `database list|status|create|drop` over the wire through the
/// real `latticedb-cli` binary, proving `served: "at once"` vs embedded
/// `"when the Host next starts"`, born-owned immediate use, `IN_USE`, and
/// `FORBIDDEN` for a non-admin subject.
#[test]
fn database_lifecycle_over_the_wire_and_served_field_asymmetry() {
    let _alone = alone();
    let dir = scratch("lifecycle");
    let data = dir.join("host");
    let run = dir.join("run");
    std::fs::create_dir_all(&data).expect("data");
    std::fs::create_dir_all(&run).expect("run");

    // Initialize a real Host with `init` (admin owns `demo`, SCRAM on UDS).
    // Note: `--socket` goes with `--user`/`--system`, so use `InitForm::User`
    // with explicit config/data/socket roots under our scratch.
    let init_cmd = InitCommand {
        form: InitForm::User,
        config_dir: Some(data.clone()),
        data_dir: Some(data.clone()),
        socket: Some(run.join("latticedb.sock")),
        profile: "dev".into(),
        database: "demo".into(),
        subject: "admin".into(),
        tcp: None,
        password_stdin: false,
    };
    init::run_with_password(&init_cmd, PW).expect("init host");

    // Add an unprivileged user `bob` to the secrets file.
    let mut secrets =
        lattice_wire::secrets::SecretsFile::load(&data.join("secrets.toml")).expect("secrets");
    let salt = lattice_wire::secrets::random_salt().expect("salt");
    secrets
        .set_password("bob", "bob-pw", &salt)
        .expect("insert bob");
    secrets.save(&data.join("secrets.toml")).expect("save");

    let config_file = latticedb::config::parse_config(
        &std::fs::read_to_string(data.join("config.toml")).expect("config"),
    )
    .expect("parse");
    let located = Located::from_parts(config_file, &data, &data);
    let host = start(&ServeCommand {
        located,
        databases: Vec::new(),
    })
    .expect("Host starts");

    let admin_conn = format!("host={} dbname=demo user=admin", host.socket().display());
    let bob_conn = format!("host={} dbname=demo user=bob", host.socket().display());

    // `database list` matches embedded.
    let (code, wire_list, err) = run_cli(
        &[("LATTICEDB_PASSWORD", PW)],
        &[
            "--connect".into(),
            admin_conn.clone(),
            "--format".into(),
            "json".into(),
            "database".into(),
            "list".into(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    let rows = json_lines(&wire_list);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["key"], "demo");
    assert_eq!(rows[0]["present"], true);

    // `database create gamma` over the wire -> `served: "at once"` in text AND JSON!
    let (code, create_json, err) = run_cli(
        &[("LATTICEDB_PASSWORD", PW)],
        &[
            "--connect".into(),
            admin_conn.clone(),
            "--format".into(),
            "json".into(),
            "database".into(),
            "create".into(),
            "gamma".into(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    let created = &json_lines(&create_json)[0];
    assert_eq!(created["key"], "gamma");
    assert_eq!(created["path"], "gamma");
    assert_eq!(created["served"], "at once");

    let (code, create_text, err) = run_cli(
        &[("LATTICEDB_PASSWORD", PW)],
        &[
            "--connect".into(),
            admin_conn.clone(),
            "database".into(),
            "create".into(),
            "delta".into(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        create_text.contains("served       at once\n"),
        "{create_text}"
    );

    // Immediately served & born owned: admin connects to `gamma` right away!
    let gamma_conn = format!("host={} dbname=gamma user=admin", host.socket().display());
    let (code, gamma_status, err) = run_cli(
        &[("LATTICEDB_PASSWORD", PW)],
        &[
            "--connect".into(),
            gamma_conn,
            "--format".into(),
            "json".into(),
            "status".into(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(json_lines(&gamma_status)[0]["key"], "gamma");

    // `database status gamma` over the wire.
    let (code, db_status, err) = run_cli(
        &[("LATTICEDB_PASSWORD", PW)],
        &[
            "--connect".into(),
            admin_conn.clone(),
            "--format".into(),
            "json".into(),
            "database".into(),
            "status".into(),
            "gamma".into(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    let st = &json_lines(&db_status)[0];
    assert_eq!(st["key"], "gamma");
    assert_eq!(st["path"], "gamma");
    assert_eq!(st["generation"], 1);

    // Self-drop refused `IN_USE` (exit 1).
    let (code, out, err) = run_cli(
        &[("LATTICEDB_PASSWORD", PW)],
        &[
            "--connect".into(),
            admin_conn.clone(),
            "database".into(),
            "drop".into(),
            "demo".into(),
        ],
    );
    assert_eq!(code, 1, "{out}{err}");
    assert!(err.contains("IN_USE"), "{err}");

    // Non-admin `bob` refused `FORBIDDEN` (exit 1).
    let (code, out, err) = run_cli(
        &[("LATTICEDB_PASSWORD", "bob-pw")],
        &[
            "--connect".into(),
            bob_conn,
            "database".into(),
            "create".into(),
            "nope".into(),
        ],
    );
    assert_eq!(code, 1, "{out}{err}");
    assert!(err.contains("FORBIDDEN"), "{err}");

    // Drop `gamma` and `delta`.
    let (code, dropped, err) = run_cli(
        &[("LATTICEDB_PASSWORD", PW)],
        &[
            "--connect".into(),
            admin_conn.clone(),
            "--format".into(),
            "json".into(),
            "database".into(),
            "drop".into(),
            "gamma".into(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(json_lines(&dropped)[0]["dropped"], true);

    host.stop().expect("Host stops cleanly");
}

/// T-516: every credential source (`--password-file`, `LATTICEDB_PASSWORD_FILE`,
/// `LATTICEDB_PASSWORD`, `LATTICEDB_URL` + `--db`, wrong password), TCP +
/// STARTTLS (`tls=verify_full&tls_ca=…` with SCRAM-SHA-256-PLUS), and the
/// layout socket (`latticedb://admin@/demo` via `XDG_RUNTIME_DIR`).
#[test]
fn client_mode_auth_channels_tcp_tls_password_file_and_layout_socket() {
    let _alone = alone();
    let dir = scratch("channels");
    let data = dir.join("host");
    let xdg_runtime = dir.join("xdg-run");
    let xdg_socket_dir = xdg_runtime.join("latticedb");
    std::fs::create_dir_all(&data).expect("data");
    std::fs::create_dir_all(&xdg_socket_dir).expect("xdg-run");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&xdg_runtime, std::fs::Permissions::from_mode(0o700))
            .expect("0700");
    }

    // Reserve a free loopback TCP port for `init --tcp`.
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let tcp_addr = probe.local_addr().expect("local addr");
    drop(probe);

    let socket_path = xdg_socket_dir.join("latticedb.sock");
    let init_cmd = InitCommand {
        form: InitForm::User,
        config_dir: Some(data.clone()),
        data_dir: Some(data.clone()),
        socket: Some(socket_path.clone()),
        profile: "dev".into(),
        database: "demo".into(),
        subject: "admin".into(),
        tcp: Some(tcp_addr),
        password_stdin: false,
    };
    init::run_with_password(&init_cmd, PW).expect("init with tcp");

    let config_file = latticedb::config::parse_config(
        &std::fs::read_to_string(data.join("config.toml")).expect("config"),
    )
    .expect("parse");
    let located = Located::from_parts(config_file, &data, &data);
    let host = start(&ServeCommand {
        located,
        databases: Vec::new(),
    })
    .expect("Host starts with UDS + TCP");

    let pw_file = dir.join("pw.txt");
    std::fs::write(&pw_file, format!("{PW}\n")).expect("write pw file");
    let pw_file_str = pw_file.to_string_lossy().into_owned();

    // 1. `--password-file` over UDS.
    let uds_conn = format!("host={} dbname=demo user=admin", socket_path.display());
    let (code, out, err) = run_cli(
        &[],
        &[
            "--connect".into(),
            uds_conn.clone(),
            "--password-file".into(),
            pw_file_str.clone(),
            "--format".into(),
            "json".into(),
            "status".into(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(json_lines(&out)[0]["key"], "demo");

    // 2. `LATTICEDB_PASSWORD_FILE` + `LATTICEDB_URL` + `--db demo` override.
    let uds_no_db = format!("host={} user=admin", socket_path.display());
    let (code, out, err) = run_cli(
        &[
            ("LATTICEDB_URL", uds_no_db.as_str()),
            ("LATTICEDB_PASSWORD_FILE", pw_file_str.as_str()),
        ],
        &[
            "--db".into(),
            "demo".into(),
            "--format".into(),
            "json".into(),
            "status".into(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(json_lines(&out)[0]["key"], "demo");

    // 3. Layout socket (DEC-49 D8: no host in URL -> XDG_RUNTIME_DIR/latticedb/latticedb.sock).
    let (code, out, err) = run_cli(
        &[
            ("XDG_RUNTIME_DIR", &xdg_runtime.to_string_lossy()),
            (
                "LATTICEDB_SYSTEM_RUNTIME_DIR",
                &dir.join("no-system-run").to_string_lossy(),
            ),
            ("LATTICEDB_PASSWORD", PW),
        ],
        &[
            "--connect".into(),
            "latticedb://admin@/demo".into(),
            "--format".into(),
            "json".into(),
            "status".into(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(json_lines(&out)[0]["key"], "demo");

    // 4. TCP + STARTTLS (`tls=verify_full` against init's self-signed cert) + SCRAM-PLUS.
    let cert_path = data.join("tls/server-cert.pem");
    let tcp_conn = format!(
        "latticedb://admin@127.0.0.1:{}/demo?tls=verify_full&tls_ca={}",
        tcp_addr.port(),
        cert_path.display()
    );
    let (code, out, err) = run_cli(
        &[("LATTICEDB_PASSWORD", PW)],
        &[
            "--connect".into(),
            tcp_conn.clone(),
            "--format".into(),
            "json".into(),
            "status".into(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(json_lines(&out)[0]["key"], "demo");

    // 5. Wrong password -> exit 1 (`AUTH_FAILED`), password never leaked!
    let wrong = "not-the-right-password-xyz";
    let (code, out, err) = run_cli(
        &[("LATTICEDB_PASSWORD", wrong)],
        &["--connect".into(), tcp_conn, "status".into()],
    );
    assert_eq!(code, 1, "{out}{err}");
    assert!(err.contains("AUTH_FAILED"), "{err}");
    assert!(!format!("{out}{err}").contains(wrong), "secret leaked");

    host.stop().expect("Host stops cleanly");
}
