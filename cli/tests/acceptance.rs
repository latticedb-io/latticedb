//! T-316 acceptance — the REAL binary drives every command class on a real
//! database (ARCHITECTURE §13 M3; TASKS.md T-316), one process per command
//! unless a script says otherwise:
//!
//! - SGT-17.1 fresh DB shape · SGT-17.2 bundle idempotence · SGT-17.3 bundle
//!   install correctness (SPEC-01 §17);
//! - SGT-16.3 dry-run fidelity: plan's accept/reject set = commit's (§16);
//! - WPT-7.1 row append batch (one journal record by LSN delta) · WPT-7.3
//!   cascade guard (ordered DelVertex records) · WPT-7.4 action error shape
//!   (SPEC-02 §7);
//! - WPT-8.2 time travel (SPEC-02 §8);
//! - restart / replay identity: the same script on two fresh databases gives
//!   the same state, and a reopen changes nothing.

use lattice_schema::txn::SchemaOp as Op;
use lattice_storage::journal::{RecordKind, recover};
use lattice_tx::{Record, RecordData};
use latticedb_tests::evidence;
use serde_json::Value as Json;
use std::path::PathBuf;
use std::process::{Output, Stdio};

/// A scratch directory (TASKS.md T-525): never a name that exists,
/// removed when the test that owns it passes, kept when it fails.
fn scratch(name: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::made(&format!("accept-{name}"))
}

/// A fresh Host directory, and a work directory beside it (never inside: a
/// Host with foreign content is refused).
struct Lab {
    /// The tree the lab lives in: the scratch that removes it when the test
    /// passes. Read by nothing — held, for its drop.
    _base: latticedb_tests::scratch::Scratch,
    host: PathBuf,
    work: PathBuf,
    key: &'static str,
}

impl Lab {
    /// The tracker schema (below) applied, on a fresh database.
    fn tracker(name: &str, key: &'static str) -> Self {
        let lab = Self::new(name, key);
        lab.create();
        let file = lab.write("schema.txt", TRACKER);
        let (code, _, stderr) = lab.db(&["schema", "apply", &file]);
        assert_eq!(code, 0, "schema apply: {stderr}");
        lab
    }

    fn new(name: &str, key: &'static str) -> Self {
        let base = scratch(name);
        let lab = Self {
            host: base.join("host"),
            work: base.join("work"),
            key,
            _base: base,
        };
        std::fs::create_dir_all(&lab.host).expect("host dir");
        std::fs::create_dir_all(&lab.work).expect("work dir");
        lab
    }

    fn h(&self) -> &str {
        self.host.to_str().expect("utf8")
    }

    /// `latticedb-cli --host … --db … --profile dev …`, stderr without log lines.
    fn cli<A: AsRef<str>>(&self, args: &[A]) -> (i32, String, String) {
        let mut all: Vec<String> = vec![
            "--host".into(),
            self.h().into(),
            "--profile".into(),
            "dev".into(),
        ];
        all.extend(args.iter().map(|s| s.as_ref().to_string()));
        run(&all)
    }

    /// A database command. `--format <f>` may appear anywhere in `args`;
    /// it is a global flag and goes before the command.
    fn db(&self, args: &[&str]) -> (i32, String, String) {
        let mut all: Vec<String> = vec!["--db".into(), self.key.into()];
        let mut rest: Vec<&str> = Vec::new();
        let mut index = 0;
        while let Some(arg) = args.get(index) {
            if *arg == "--format" {
                all.push("--format".into());
                all.push(args[index + 1].into());
                index += 2;
            } else {
                rest.push(arg);
                index += 1;
            }
        }
        all.extend(rest.iter().map(|s| s.to_string()));
        self.cli(&all)
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, stdout, stderr) = self.db(args);
        assert_eq!(code, 0, "{args:?} must succeed; stderr: {stderr}");
        stdout
    }

    /// Run, insisting on an exit status; both streams.
    fn runs(&self, code: u8, args: &[&str]) -> (String, String) {
        let (got, stdout, stderr) = self.db(args);
        assert_eq!(got, i32::from(code), "{args:?}: stderr: {stderr}");
        (stdout, stderr)
    }

    fn fails(&self, code: u8, args: &[&str]) -> String {
        let (got, stdout, stderr) = self.db(args);
        assert_eq!(got, i32::from(code), "{args:?}: stderr: {stderr}");
        assert!(
            stdout.is_empty(),
            "a failure writes nothing to stdout: {stdout}"
        );
        stderr
    }

    fn create(&self) {
        let (code, _, stderr) = self.cli(&["database", "create", self.key]);
        assert_eq!(code, 0, "database create: {stderr}");
    }

    fn write(&self, name: &str, text: &str) -> String {
        let path = self.work.join(name);
        std::fs::write(&path, text).expect("write file");
        path.to_str().expect("utf8").to_string()
    }

    fn last_lsn(&self) -> u64 {
        record(&self.ok(&["status", "--format", "json"]))["last_lsn"]
            .as_u64()
            .expect("last_lsn")
    }

    fn state_tag(&self) -> String {
        record(&self.ok(&["verify", "--format", "json"]))["state"]
            .as_str()
            .expect("state")
            .to_string()
    }

    /// The snapshot's data lines (nodes, edges, scalars) — the header aside.
    fn snapshot(&self, extra: &[&str]) -> (u64, Vec<Json>) {
        let mut args = vec!["snapshot", "--format", "json"];
        args.extend(extra.iter().copied());
        let lines = json_lines(&self.ok(&args));
        let header = lines[0].clone();
        assert_eq!(header["kind"], "snapshot");
        let data: Vec<Json> = lines[1..].to_vec();
        (header["epoch"].as_u64().expect("epoch"), data)
    }
}

fn run(args: &[String]) -> (i32, String, String) {
    // Through the evidence recorder (TASKS.md T-509): a plain launch unless
    // a report run asks for the pair of this test and the binary's log.
    let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
    argv.extend_from_slice(args);
    let Output {
        status,
        stdout,
        stderr,
    } = evidence::output(&argv, |command| command.stdin(Stdio::null()).output())
        .expect("the binary spawns");
    // stderr carries the kernel's log lines (ARCHITECTURE §12.1); only the
    // CLI's own diagnostics matter here.
    let diagnostics: Vec<String> = String::from_utf8_lossy(&stderr)
        .lines()
        .filter(|line| line.starts_with("latticedb-cli:"))
        .map(str::to_string)
        .collect();
    (
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        diagnostics.join("\n"),
    )
}

fn json_lines(text: &str) -> Vec<Json> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{line:?}: {e}")))
        .collect()
}

fn record(text: &str) -> Json {
    let lines = json_lines(text);
    assert_eq!(lines.len(), 1, "one record: {text}");
    lines[0].clone()
}

const TRACKER: &str = "graph create pm \"Project management\"
key-type create ordinal dense ordinal
attr create title string
attr create amount i64 --monotonicity increasing
attr create owner node_ref
attr create log vector<i64>
attr create reading vector<f64>
attr create note vector<string>
set create task_meta scalar title amount owner
set create task_table table log reading note
model create task_flow finalizing --initial open open running done@success failed@failure
transition add start --model task_flow --from open --to running --actor human
transition add complete --model task_flow --from running --to done --require amount_gte_10 --require has_owner --actor human
transition add fail --model task_flow --from running --to failed --actor human
node-type create project \"Project\" --model task_flow --key-type ordinal --set task_meta
node-type create task \"Task\" --model task_flow --key-type ordinal --parent project --set task_meta --set task_table
rule create amount_gte_10 attr_cmp(amount,gte,10)
rule create has_owner attr_present(owner)
";

// -- SPEC-01 §17 ---------------------------------------------------------------

/// SGT-17.1: a fresh database is exactly the built-ins — no graphs, no user
/// entities — at epoch 0.
#[test]
fn sgt_17_1_a_fresh_database_dump_is_empty_at_epoch_zero() {
    let lab = Lab::new("fresh", "fresh");
    lab.create();
    let dump = lab.ok(&["schema", "dump"]);
    assert_eq!(
        dump, "kind          catalog\nschema_epoch  0\n",
        "the catalog and nothing in it"
    );
    let lines = json_lines(&lab.ok(&["schema", "dump", "--format", "json"]));
    assert_eq!(
        lines,
        vec![serde_json::json!({"kind": "catalog", "schema_epoch": 0})]
    );
    let status = record(&lab.ok(&["status", "--format", "json"]));
    assert_eq!(status["schema_epoch"], 0);
    assert_eq!(status["last_lsn"], 0, "an empty journal");
    let (epoch, data) = lab.snapshot(&[]);
    assert_eq!(epoch, 0);
    assert!(data.is_empty(), "zero graphs, zero nodes: {data:?}");
    let bundles = lab.ok(&["schema", "bundle", "list"]);
    assert!(
        bundles.contains("process-mgmt")
            && bundles.contains("state-driver")
            && bundles.contains("analytics")
    );
    assert!(bundles.contains("false"), "nothing installed yet");
}

/// SGT-17.2: install twice — the second run is a no-op: nothing applied, the
/// epoch grew only once, the state is byte-for-byte what it was.
#[test]
fn sgt_17_2_a_second_install_is_a_no_op() {
    let lab = Lab::new("idempotent", "pm");
    lab.create();
    let first = record(&lab.ok(&[
        "schema",
        "bundle",
        "install",
        "process-mgmt",
        "--format",
        "json",
    ]));
    assert_eq!(first["applied"], 10);
    assert_eq!(first["installed"], true);
    assert_eq!(first["schema_epoch"], 1);
    let state = lab.state_tag();
    let lsn = lab.last_lsn();

    let again = record(&lab.ok(&[
        "schema",
        "bundle",
        "install",
        "process-mgmt",
        "--format",
        "json",
    ]));
    assert_eq!(again["applied"], 0, "everything existed");
    assert_eq!(again["skipped"], 10);
    assert_eq!(again["installed"], false);
    assert_eq!(again["schema_epoch"], 1, "the epoch grew only once");
    assert_eq!(lab.state_tag(), state, "state unchanged");
    assert_eq!(lab.last_lsn(), lsn, "and nothing was journaled");
    let listed = lab.ok(&["schema", "bundle", "list", "--format", "json"]);
    let rows: Vec<(String, bool)> = json_lines(&listed)
        .iter()
        .map(|l| {
            (
                l["bundle"].as_str().expect("bundle").to_string(),
                l["installed"].as_bool().expect("installed"),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            ("process-mgmt".into(), true),
            ("state-driver".into(), false),
            ("analytics".into(), false)
        ],
        "shipped in order; only process-mgmt installed"
    );
}

/// SGT-17.3: after `schema bundle install process-mgmt` every declared
/// entity is in the catalog, and a graph is instantiable per the bundle: its
/// root type takes a node and the bundled transitions move it.
#[test]
fn sgt_17_3_process_mgmt_installs_completely_and_is_instantiable() {
    let lab = Lab::new("bundle", "pm");
    lab.create();
    lab.ok(&["schema", "bundle", "install", "process-mgmt"]);
    let dump: Vec<Json> = json_lines(&lab.ok(&["schema", "dump", "--format", "json"]));
    let has = |k: &str, name: &str| {
        dump.iter()
            .any(|line| line["kind"] == k && line["key"] == name)
    };
    for op in latticedb::bundles::process_mgmt().ops {
        let present = match &op {
            Op::CreateKeyType(k) => has("key_type", k.key.as_str()),
            Op::CreateEnum(e) => has("enum", e.key.as_str()),
            Op::CreateAttribute(a) => has("attribute", a.key.as_str()),
            Op::CreateAttributeSet(s) => has("set", s.key.as_str()),
            Op::CreateStateModel(m) => has("state_model", m.key.as_str()),
            Op::AddTransition(t) => has("transition", t.key.as_str()),
            Op::CreateNodeType(n) => has("node_type", n.key.as_str()),
            Op::CreateRule(r) => has("rule", r.key.as_str()),
            other => panic!("the bundle grew an op this test does not read: {other:?}"),
        };
        assert!(present, "the dump carries {op:?}");
    }
    // The bundle ships types, not graphs: the tenant makes the graph.
    let graph = lab.write("graph.txt", "graph create pm \"Project management\"\n");
    lab.ok(&["schema", "apply", &graph]);
    let created = record(&lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "task",
        "task_title=Ship it",
        "task_status=open",
        "--format",
        "json",
    ]));
    assert_eq!(created["node"], 0, "the first node");
    let moved = record(&lab.ok(&["action", "0", "task_start", "--format", "json"]));
    assert_eq!(moved["from"], "open");
    assert_eq!(moved["to"], "running");
}

// -- SPEC-01 §16 ---------------------------------------------------------------

/// SGT-16.3: `plan` then `commit` — the accept/reject set is the same. A
/// file with one rejected op: the plan says which, the commit refuses the
/// whole txn naming it, nothing changes; the accepted ops alone then commit
/// and match the plan's verdicts.
#[test]
fn sgt_16_3_the_plan_verdicts_are_the_commit_verdicts() {
    let lab = Lab::new("plan", "pm");
    lab.create();
    lab.ok(&["schema", "bundle", "install", "process-mgmt"]);
    let before = (lab.state_tag(), lab.last_lsn());

    // `task_title` exists (the bundle): the duplicate is rejected; so is a
    // set naming an attribute that does not exist; a new attribute and a new
    // graph are accepted. (An unknown `--codec` name is NOT a rejection
    // here: it is checked when a part is written — BACKLOG ED-09.)
    let mixed = lab.write(
        "mixed.txt",
        "attr create task_title string\n\
         attr create estimate decimal(10,2)\n\
         set create task_extra scalar nosuch_attr\n\
         graph create extra \"Extra\"\n",
    );
    // A plan with rejections exits 1 — and still prints every verdict. The
    // plan numbers ITS steps (a set is two: the set, then its members), so
    // the test reads the plan's own table rather than counting lines.
    let (plan_out, plan_err) = lab.runs(1, &["schema", "plan", &mixed, "--format", "json"]);
    let plan = json_lines(&plan_out);
    let total = plan.len();
    assert!(
        plan_err.contains(&format!("2 of {total} op(s) would be rejected")),
        "{plan_err}"
    );
    let rejected: Vec<&Json> = plan.iter().filter(|p| p["accepted"] == false).collect();
    assert_eq!(rejected.len(), 2, "{plan_out}");
    let error = |p: &Json| p["error"].as_str().unwrap_or("").to_string();
    assert!(
        error(rejected[0]).contains("task_title"),
        "{}",
        error(rejected[0])
    );
    assert!(
        error(rejected[1]).contains("nosuch_attr"),
        "{}",
        error(rejected[1])
    );
    let first_rejected = rejected[0]["op"].as_u64().expect("op index");
    assert_eq!(
        plan.iter()
            .map(|p| p["op"].as_u64().expect("op"))
            .collect::<Vec<u64>>(),
        (0..total as u64).collect::<Vec<u64>>(),
        "one verdict per planned step, in order"
    );

    // The commit refuses the whole txn and names the plan's first rejected step.
    let stderr = lab.fails(1, &["schema", "apply", &mixed]);
    assert!(
        stderr.contains(&format!("op[{first_rejected}]")),
        "the commit names the same first rejected op: {stderr}"
    );
    assert_eq!(
        (lab.state_tag(), lab.last_lsn()),
        before,
        "atomic: nothing applied, nothing journaled"
    );

    let good = lab.write(
        "good.txt",
        "attr create estimate decimal(10,2)\nset create task_extra scalar estimate\ngraph create extra \"Extra\"\n",
    );
    let plan = json_lines(&lab.ok(&["schema", "plan", &good, "--format", "json"]));
    assert!(plan.iter().all(|p| p["accepted"] == true));
    let applied = record(&lab.ok(&["schema", "apply", &good, "--format", "json"]));
    assert_eq!(applied["ops"], 3);
    assert_eq!(applied["schema_epoch"], 2, "one epoch for the one txn");
    let dump = lab.ok(&["schema", "dump"]);
    assert!(
        dump.contains("estimate") && dump.contains("decimal"),
        "{dump}"
    );
}

// -- SPEC-02 §7 ----------------------------------------------------------------

/// `(k, log, reading, note)` of one expected row — `None` = omitted.
type ExpectedRow = (u64, Option<i64>, Option<f64>, Option<String>);

/// WPT-7.1: one ROW_APPEND of 1000 rows over three columns with gaps — one
/// journal record (LSN delta 3: BEGIN, the record, COMMIT), and the column
/// reads return exactly the written cells, aligned per SPEC-01 §6.
#[test]
fn wpt_7_1_a_row_append_batch_is_one_record_and_reads_back_aligned() {
    let lab = Lab::tracker("rows", "pm");
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "project",
        "title=P",
    ]);
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "task",
        "--parent",
        "0",
        "title=T",
    ]);

    // Row i sits at k = i + the gaps before it; every 10th row skips one k
    // and leaves `note` out; every 7th leaves `reading` out.
    let mut rows = String::new();
    let mut expected: Vec<ExpectedRow> = Vec::new();
    let mut k = 0u64;
    for i in 0..1000u64 {
        let skip = u32::from(i % 10 == 0 && i > 0);
        k += u64::from(skip);
        let mut cells = Vec::new();
        if skip > 0 {
            cells.push(format!("skip={skip}"));
        }
        cells.push(format!("log={}", i * 3));
        if i % 7 != 0 {
            cells.push(format!("reading={}", i as f64 / 4.0));
        }
        if i % 10 != 0 {
            cells.push(format!("note=\\\"row {i}\\\""));
        }
        rows.push_str(&cells.join(","));
        rows.push(';');
        expected.push((
            k,
            Some((i * 3) as i64),
            (i % 7 != 0).then_some(i as f64 / 4.0),
            (i % 10 != 0).then_some(format!("row {i}")),
        ));
        k += 1;
    }
    let script = lab.write(
        "rows.lcli",
        &format!("append-rows 1 --set task_table --rows \"{rows}\"\n"),
    );
    let before = lab.last_lsn();
    lab.ok(&["script", &script]);
    assert_eq!(
        lab.last_lsn() - before,
        3,
        "one journal record: BEGIN, ROW_APPEND, COMMIT"
    );

    let lines = json_lines(&lab.ok(&[
        "cursor",
        "--key-type",
        "ordinal",
        "--attrs",
        "log,reading,note",
        "--format",
        "json",
    ]));
    assert_eq!(lines.len(), 1000, "one aligned row per appended row");
    for (line, (k, log, reading, note)) in lines.iter().zip(&expected) {
        assert_eq!(line["node"], 1);
        assert_eq!(line["k"], *k, "k alignment per SPEC-01 §6");
        assert_eq!(line["log"]["value"], log.expect("log always written"));
        match reading {
            Some(value) => assert_eq!(line["reading"]["value"].as_f64(), Some(*value)),
            None => assert_eq!(line["reading"], Json::Null, "an omitted cell is absent"),
        }
        match note {
            Some(text) => assert_eq!(line["note"]["value"], text.as_str()),
            None => assert_eq!(line["note"], Json::Null),
        }
    }
    // The single-attribute cursor is the one-column case: same cells.
    let log = json_lines(&lab.ok(&["cursor", "--attr", "log", "--format", "json"]));
    assert_eq!(log.len(), 1000);
    for (line, (k, value, _, _)) in log.iter().zip(&expected) {
        assert_eq!(
            (line["k"].as_u64(), line["value"].as_i64()),
            (Some(*k), *value)
        );
    }
}

/// WPT-7.3: DELETE_NODE of a parent with live children and no cascade is
/// `HAS_DEPENDENTS` and deletes nothing; with cascade the subtree goes, and
/// the journal shows the DelVertex records children first.
#[test]
fn wpt_7_3_cascade_guard_through_the_binary() {
    let lab = Lab::tracker("cascade", "pm");
    let script = lab.write(
        "tree.lcli",
        "create-node --graph pm --type project title=P\n\
         create-node --graph pm --type task --parent 0 title=T1\n\
         create-node --graph pm --type task --parent 0 title=T2\n",
    );
    lab.ok(&["script", &script]);
    let (_, before) = lab.snapshot(&[]);
    assert_eq!(before.iter().filter(|l| l["kind"] == "node").count(), 3);

    let stderr = lab.fails(1, &["delete-node", "0"]);
    assert!(stderr.contains("HAS_DEPENDENTS"), "{stderr}");
    let (_, after) = lab.snapshot(&[]);
    assert_eq!(after, before, "nothing deleted");

    lab.ok(&["delete-node", "0", "--cascade"]);
    let (_, after) = lab.snapshot(&[]);
    assert!(after.is_empty(), "the whole subtree is gone: {after:?}");

    // The journal: the last txn is DelVertex records, children before parents.
    let mut txns = Vec::new();
    recover(&lab.host.join("pm").join("journal"), |txn| {
        let records: Vec<Record> = txn
            .records
            .iter()
            .filter(|r| r.kind != RecordKind::Commit && r.kind != RecordKind::BeginTxn)
            .map(|r| Record::decode(r.kind, &r.payload).expect("record decodes"))
            .collect();
        txns.push(records);
    })
    .expect("journal recovers");
    let deletes: Vec<u32> = txns
        .last()
        .expect("the delete txn")
        .iter()
        .map(|r| match &r.data {
            RecordData::DelVertex { node } => *node,
            other => panic!("expected DelVertex, got {other:?}"),
        })
        .collect();
    assert_eq!(
        deletes,
        vec![2, 1, 0],
        "children before parents; siblings by id descending"
    );
    let position = |node: u32| deletes.iter().position(|n| *n == node).expect("deleted");
    assert!(
        position(1) < position(0) && position(2) < position(0),
        "every child before its parent"
    );
}

/// WPT-7.4: ACTION with two unmet rules is `REQUIREMENTS_UNMET` and names
/// them; once they are met the same command succeeds — no schema change.
#[test]
fn wpt_7_4_an_action_names_its_unmet_rules_then_succeeds() {
    let lab = Lab::tracker("action", "pm");
    let script = lab.write(
        "setup.lcli",
        "create-node --graph pm --type project title=P\n\
         create-node --graph pm --type task --parent 0 title=T\n\
         action 1 start\n",
    );
    lab.ok(&["script", &script]);
    let stderr = lab.fails(1, &["action", "1", "complete"]);
    assert!(stderr.contains("REQUIREMENTS_UNMET"), "{stderr}");
    assert!(
        stderr.contains("amount_gte_10") && stderr.contains("has_owner"),
        "the hint lists the failing rule keys: {stderr}"
    );
    let stderr = lab.fails(1, &["action", "1", "complete"]);
    assert!(
        stderr.contains("REQUIREMENTS_UNMET"),
        "still unmet: {stderr}"
    );
    lab.ok(&["set-attr", "1", "amount", "20"]);
    lab.ok(&["set-attr", "1", "owner", "node:0"]);
    let done = record(&lab.ok(&["action", "1", "complete", "--format", "json"]));
    assert_eq!(done["from"], "running");
    assert_eq!(done["to"], "done");
}

// -- SPEC-02 §8 ----------------------------------------------------------------

/// WPT-8.2: a snapshot at an older epoch is exactly the view at that time;
/// the time-travel read leaves the current state unchanged.
#[test]
fn wpt_8_2_time_travel_reads_an_older_exact_view_and_changes_nothing() {
    let lab = Lab::tracker("travel", "pm");
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "project",
        "title=one",
    ]);
    let (e1, s1) = lab.snapshot(&[]);
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "task",
        "--parent",
        "0",
        "title=two",
    ]);
    lab.ok(&["set-attr", "0", "title", "renamed"]);
    let (e2, s2) = lab.snapshot(&[]);
    assert_ne!(s1, s2);
    assert!(e2 > e1);
    let tag_before = lab.state_tag();

    let (at, older) = lab.snapshot(&["--at-epoch", &e1.to_string()]);
    assert_eq!(at, e1, "the view is as of the requested epoch");
    assert_eq!(older, s1, "the older view is exact");
    assert!(
        older
            .iter()
            .any(|l| l["kind"] == "scalar" && l["value"] == "one"),
        "the title before the rename: {older:?}"
    );
    assert_eq!(older.iter().filter(|l| l["kind"] == "node").count(), 1);

    let (now, current) = lab.snapshot(&[]);
    assert_eq!(
        current, s2,
        "replay of the current state is unchanged after the travel read"
    );
    assert_eq!(now, e2, "and nothing was journaled by it");
    assert_eq!(lab.state_tag(), tag_before);
}

// -- restart / replay identity ---------------------------------------------------

/// The same script on two fresh databases gives the same state; every CLI
/// command is a reopen, so reading again after "restarting" is the same read.
#[test]
fn the_same_work_gives_the_same_state_on_two_databases_and_survives_restarts() {
    let work = "create-node --graph pm --type project title=P\n\
                create-node --graph pm --type task --parent 0 title=T amount=3\n\
                append-rows 1 --set task_table --rows \"log=1,reading=1.5,note=a;log=2,note=b\"\n\
                action 1 start\n\
                link 0 1 --kind and\n";
    let mut states = Vec::new();
    for name in ["db-a", "db-b"] {
        let lab = Lab::tracker(name, "pm");
        let script = lab.write("work.lcli", work);
        lab.ok(&["script", &script]);
        let (tag, read) = (lab.state_tag(), lab.ok(&["snapshot", "--format", "json"]));
        // A checkpoint, then "restart" (every command is a reopen): the same
        // state, the same read.
        lab.ok(&["checkpoint"]);
        assert_eq!(lab.state_tag(), tag, "replay identity across a checkpoint");
        assert_eq!(
            lab.ok(&["snapshot", "--format", "json"]),
            read,
            "the same read after it"
        );
        states.push((tag, read));
    }
    assert_eq!(
        states[0], states[1],
        "two fresh databases, one workload: the same state and the same read"
    );
}

/// Inside a script: a failing command inside an explicit txn aborts it —
/// nothing of the txn is applied (WPT-5.2, CLI form); a failing line stops
/// the script and names its line, what ran before it stands.
#[test]
fn a_failing_command_aborts_the_txn_and_stops_the_script_at_its_line() {
    let lab = Lab::tracker("abort", "pm");
    let script = lab.write(
        "aborted.lcli",
        "create-node --graph pm --type project title=P\n\
         txn begin\n\
         create-node --graph pm --type task --parent 0 title=kept?\n\
         action 1 nosuch_transition\n\
         txn commit\n",
    );
    let (code, stdout, stderr) = lab.db(&["script", &script]);
    assert_eq!(code, 1);
    assert!(stdout.contains("txn  open"), "the txn opened: {stdout}");
    assert!(
        stdout.contains("node  0") && stdout.contains("node  1"),
        "the lines before the failure ran: {stdout}"
    );
    assert!(
        !stdout.contains("committed"),
        "and never committed: {stdout}"
    );
    assert!(
        stderr.contains("line 4"),
        "the failing line is named: {stderr}"
    );
    assert!(
        stderr.contains("NOT_FOUND") && stderr.contains("nosuch_transition"),
        "{stderr}"
    );

    let (_, data) = lab.snapshot(&[]);
    assert_eq!(
        data.iter().filter(|l| l["kind"] == "node").count(),
        1,
        "only the project: nothing of the txn"
    );
    let status = record(&lab.ok(&["status", "--format", "json"]));
    assert_eq!(status["in_txn"], false);
}

/// Cursors page inside a script: open, fetch by id, close — every row once,
/// in one `(node_id, k)` sequence, whatever the page size.
#[test]
fn a_script_pages_a_cursor_by_id_without_loss_or_duplication() {
    let lab = Lab::tracker("paging", "pm");
    let rows: String = (0..300u64)
        .map(|i| format!("log={},reading={};", i, i as f64))
        .collect();
    let script = lab.write(
        "page.lcli",
        &format!(
            "create-node --graph pm --type project title=P\n\
             create-node --graph pm --type task --parent 0 title=T\n\
             append-rows 1 --set task_table --rows \"{rows}\"\n\
             cursor open --attr log\n\
             cursor fetch 1 --rows 7\n\
             cursor fetch 1 --rows 1000\n\
             cursor close 1\n"
        ),
    );
    let out = lab.ok(&["script", &script, "--format", "json"]);
    let lines = json_lines(&out);
    let opened = lines
        .iter()
        .position(|l| l["cursor"] == 1)
        .expect("cursor open printed the id");
    assert!(lines[opened + 1]["k"] == 0, "the first page starts at k 0");
    let rows: Vec<&Json> = lines.iter().filter(|l| l.get("k").is_some()).collect();
    let ks: Vec<u64> = rows.iter().map(|r| r["k"].as_u64().expect("k")).collect();
    assert_eq!(
        ks,
        (0..300).collect::<Vec<u64>>(),
        "every row once, in order"
    );
    assert!(
        lines.iter().any(|l| l["closed"] == true),
        "the cursor is closed: {out}"
    );
}

/// T-317: the schema grammar carries DEC-07 / DEC-08 — `node-type alter`,
/// `attr deprecate`, `attr remove` — and the predicate whitelist is closed
/// at the grammar: an unknown form or an embedded expression is a usage
/// error that names the whitelist (SGT-13.1, the parser's half).
#[test]
fn t_317_the_schema_grammar_carries_the_dec_ops_and_keeps_the_whitelist_closed() {
    let lab = Lab::tracker("dec-ops", "pm");
    let file = lab.write(
        "evolve.txt",
        "attr create estimate decimal(10,2)\n\
         set create task_cost scalar estimate\n\
         node-type alter task --add-set task_cost\n",
    );
    let applied = record(&lab.ok(&["schema", "apply", &file, "--format", "json"]));
    assert_eq!(applied["ops"], 3, "three file lines");
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "project",
        "title=P",
    ]);
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "task",
        "--parent",
        "0",
        "title=T",
    ]);
    lab.ok(&["set-attr", "1", "estimate", "12.34"]);

    // The attached attribute is part of the live type: it dumps, it takes writes.
    let dump = lab.ok(&["schema", "dump", "--format", "json"]);
    assert!(
        dump.contains("\"estimate\"") && dump.contains("\"task_cost\""),
        "{dump}"
    );

    let deprecate = lab.write("deprecate.txt", "attr deprecate estimate\n");
    lab.ok(&["schema", "apply", &deprecate]);
    let stderr = lab.fails(1, &["set-attr", "1", "estimate", "99.99"]);
    assert!(stderr.contains("is deprecated"), "{stderr}");
    let dump = json_lines(&lab.ok(&["schema", "dump", "--format", "json"]));
    let estimate: Vec<&Json> = dump
        .iter()
        .filter(|line| line["kind"] == "attribute" && line["key"] == "estimate")
        .collect();
    assert_eq!(estimate.len(), 1);
    assert_eq!(estimate[0]["deprecated"], true, "{:?}", estimate[0]);
    let others: Vec<bool> = dump
        .iter()
        .filter(|line| line["kind"] == "attribute" && line["key"] != "estimate")
        .map(|line| line["deprecated"].as_bool().expect("deprecated"))
        .collect();
    assert!(others.iter().all(|d| !d), "only `estimate` is deprecated");
    // Removing the attribute while a cell holds it is the kernel's R13 word.
    let remove = lab.write("remove.txt", "attr remove estimate\n");
    let (_, stderr) = lab.runs(1, &["schema", "apply", &remove]);
    assert!(
        stderr.contains("R13_IN_USE") && stderr.contains("live cell"),
        "{stderr}"
    );

    // The whitelist is closed: no unknown form, no embedded expression.
    let unknown = lab.write("unknown.txt", "rule create r unknown_form(title)\n");
    let (_, stderr) = lab.runs(2, &["schema", "plan", &unknown]);
    assert!(
        stderr.contains("not a whitelisted predicate form") && stderr.contains("attr_present"),
        "{stderr}"
    );
    let expression = lab.write("expression.txt", "rule create r \"title == 'x'\"\n");
    let (_, stderr) = lab.runs(2, &["schema", "plan", &expression]);
    assert!(stderr.contains("not a predicate"), "{stderr}");
    let bad_flag = lab.write("bad.txt", "node-type alter task --add-set nope\n");
    let (_, stderr) = lab.runs(1, &["schema", "apply", &bad_flag]);
    assert!(
        stderr.contains("nope") && stderr.contains("not found"),
        "{stderr}"
    );
}

/// T-317 — journal time through the binary (SPEC-03 §9.12). One process per
/// command, so every command after the first restores the time from the
/// journal: forward only, `NOT_MONOTONE` otherwise and nothing appended; a
/// deadline fires as a timer-authored `ACTION` in the same unit;
/// `status` reports the time.
#[test]
fn t_317_journal_time_moves_forward_only_and_is_restored_by_the_next_process() {
    let lab = Lab::tracker("journal-time", "jtime");
    let file = lab.write(
        "timed.txt",
        "transition add review --model task_flow --from open --to running --actor human \
         --deadline 100 --on-deadline lapse\n\
         transition add lapse --model task_flow --from open --to running\n",
    );
    assert_eq!(lab.db(&["schema", "apply", &file]).0, 0);
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "project",
        "title=P",
    ]);
    let status = record(&lab.ok(&["status", "--format", "json"]));
    assert_eq!(status["logical_us"], 0, "journal time starts at 0");

    let advanced = record(&lab.ok(&["advance-time", "50000", "--format", "json"]));
    assert_eq!(advanced["to_us"], 50_000);
    assert_eq!(advanced["fired"], 0);
    assert_eq!(advanced["firings"], serde_json::json!([]));

    // In place and backwards are refused; nothing moves, nothing is appended.
    let lsn = lab.last_lsn();
    for to_us in ["50000", "10"] {
        let stderr = lab.fails(1, &["advance-time", to_us]);
        assert!(
            stderr.contains("NOT_MONOTONE") && stderr.contains("never goes backwards"),
            "{stderr}"
        );
    }
    let stderr = lab.fails(2, &["advance-time", "soon"]);
    assert!(stderr.contains("journal time in µs"), "{stderr}");
    assert_eq!(lab.last_lsn(), lsn, "a refusal appends no unit");
    let status = record(&lab.ok(&["status", "--format", "json"]));
    assert_eq!(status["logical_us"], 50_000);

    // Past the deadline of `review` the engine fires `lapse` — journaled in
    // the same unit as the time record, authored by the timer.
    let advanced = record(&lab.ok(&["advance-time", "200000", "--format", "json"]));
    assert_eq!(advanced["to_us"], 200_000);
    assert_eq!(advanced["fired"], 1);
    assert_eq!(advanced["firings"], serde_json::json!(["0:lapse"]));
    let node = record(&lab.ok(&["read-node", "0", "--format", "json"]));
    assert_eq!(node["state"], "running", "{node}");
    let mut units = Vec::new();
    recover(&lab.host.join("jtime").join("journal"), |txn| {
        units.push(
            txn.records
                .iter()
                .filter(|r| r.kind != RecordKind::Commit && r.kind != RecordKind::BeginTxn)
                .map(|r| Record::decode(r.kind, &r.payload).expect("record decodes"))
                .collect::<Vec<Record>>(),
        );
    })
    .expect("journal recovers");
    let last = units.pop().expect("the unit");
    assert_eq!(
        last.iter().map(|r| r.kind()).collect::<Vec<RecordKind>>(),
        vec![RecordKind::AdvanceTime, RecordKind::Action],
        "the time record, then the firing"
    );
    assert_eq!(last[0].data, RecordData::AdvanceTime { to_us: 200_000 });
    let RecordData::Action {
        node,
        transition,
        actor,
        subject,
        from,
        to,
        ..
    } = &last[1].data
    else {
        panic!("the firing is an Action record: {:?}", last[1]);
    };
    assert_eq!(*node, 0);
    assert_eq!(transition.as_str(), "lapse");
    assert_eq!(*actor, lattice_schema::entities::ActorClass::Timer);
    assert_eq!(subject, "timer");
    assert_eq!((from.as_str(), to.as_str()), ("open", "running"));
    let status = record(&lab.ok(&["status", "--format", "json"]));
    assert_eq!(status["logical_us"], 200_000);
    lab.runs(0, &["verify", "--format", "json"]);
}

/// T-325 — a GUARD edge's params through the binary (SPEC-01 §19 DEC-13):
/// `--guard <sigma>,<tau>,lag=<ms>,predicate=<rule>`. The two worked examples
/// of BACKLOG SQ-61 in one script: a source whose predicate holds arms the
/// guard and its lag counts from that moment; a source whose predicate does
/// not hold leaves its target waiting, and `blockers` says why.
#[test]
fn t_325_a_guard_takes_a_lag_and_a_predicate_through_the_binary() {
    let lab = Lab::tracker("guard-params", "guards");
    let file = lab.write(
        "guard.txt",
        "rule create amount_small attr_cmp(amount,lte,1000)\n\
         transition add auto_settle --model task_flow --from running --to done\n",
    );
    assert_eq!(lab.db(&["schema", "apply", &file]).0, 0);
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "project",
        "title=P",
    ]);
    for (i, amount) in ["500", "5000"].into_iter().enumerate() {
        lab.ok(&[
            "create-node",
            "--graph",
            "pm",
            "--type",
            "task",
            "--parent",
            "0",
            &format!("title=S{i}"),
        ]);
        lab.ok(&["action", &(2 * i + 1).to_string(), "start"]);
        lab.ok(&["set-attr", &(2 * i + 1).to_string(), "amount", amount]);
        lab.ok(&[
            "create-node",
            "--graph",
            "pm",
            "--type",
            "task",
            "--parent",
            "0",
            &format!("title=T{i}"),
        ]);
        lab.ok(&["action", &(2 * i + 2).to_string(), "start"]);
    }

    // The grammar: σ, τ, then the named params in any order.
    for (source, target) in [(1, 2), (3, 4)] {
        lab.ok(&[
            "link",
            &source.to_string(),
            &target.to_string(),
            "--kind",
            "guard",
            "--guard",
            "failed,auto_settle,predicate=amount_small,lag=5000",
        ]);
    }
    // A malformed spec is a usage error that names the rule.
    let stderr = lab.fails(
        2,
        &["link", "1", "2", "--kind", "guard", "--guard", "failed"],
    );
    assert!(stderr.contains("<sigma>,<tau>"), "{stderr}");
    let stderr = lab.fails(
        2,
        &[
            "link",
            "1",
            "2",
            "--kind",
            "guard",
            "--guard",
            "failed,auto_settle,lag=soon",
        ],
    );
    assert!(stderr.contains("lag=<ms>"), "{stderr}");
    let stderr = lab.fails(
        2,
        &[
            "link",
            "1",
            "2",
            "--kind",
            "guard",
            "--guard",
            "failed,auto_settle,extra=1",
        ],
    );
    assert!(stderr.contains("predicate=<key>"), "{stderr}");
    // An unknown rule is the kernel's word.
    let stderr = lab.fails(
        1,
        &[
            "link",
            "1",
            "2",
            "--kind",
            "guard",
            "--guard",
            "failed,auto_settle,predicate=nope",
        ],
    );
    assert!(
        stderr.contains("SCHEMA") && stderr.contains("predicate=nope"),
        "{stderr}"
    );

    // Both sources reach σ; the small one's predicate holds.
    lab.ok(&["action", "1", "fail"]);
    lab.ok(&["action", "3", "fail"]);
    let waiting = record(&lab.ok(&["read-node", "4", "--format", "json"]));
    assert_eq!(
        waiting["state"], "running",
        "the over-limit source does not arm it"
    );
    let blockers = json_lines(&lab.ok(&["blockers", "4", "--format", "json"]));
    let pending: Vec<&Json> = blockers
        .iter()
        .filter(|line| line["kind"] == "pending_guard")
        .collect();
    assert_eq!(pending.len(), 1, "{blockers:?}");
    assert!(
        pending[0]["detail"]
            .as_str()
            .is_some_and(|d| d.contains("rule `amount_small` does not hold on source 3")),
        "{blockers:?}"
    );
    // Five seconds of journal time later the small one's target is done.
    lab.ok(&["advance-time", "4999999"]);
    let early = record(&lab.ok(&["read-node", "2", "--format", "json"]));
    assert_eq!(early["state"], "running", "not before the lag elapsed");
    lab.ok(&["advance-time", "5000000"]);
    let done = record(&lab.ok(&["read-node", "2", "--format", "json"]));
    assert_eq!(
        done["state"], "done",
        "armed at the `fail`, fired five seconds later"
    );
    // The next process restores the edge from the journal.
    let again = record(&lab.ok(&["read-node", "2", "--format", "json"]));
    assert_eq!(again["state"], "done");
}

/// T-321 — the cursor kernels through the binary (SPEC-02 §12.14): each
/// node's cells folded per node — the last, the last `k`, one value — where
/// the plain cursor lists every cell.
#[test]
fn t_321_the_cursor_kernels_fold_each_node_s_cells() {
    let lab = Lab::tracker("cursor-kernels", "kernels");
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "project",
        "title=P",
    ]);
    for (i, amount) in ["10", "40", "70"].into_iter().enumerate() {
        lab.ok(&[
            "create-node",
            "--graph",
            "pm",
            "--type",
            "task",
            "--parent",
            "0",
            &format!("title=T{i}"),
            &format!("amount={amount}"),
        ]);
    }
    lab.ok(&[
        "append-rows",
        "1",
        "--set",
        "task_table",
        "--rows",
        "log=1,reading=0.5;log=2,reading=1.5;log=3,reading=2.5",
    ]);
    lab.ok(&[
        "append-rows",
        "2",
        "--set",
        "task_table",
        "--rows",
        "log=10,reading=0.25;log=20,reading=0.75",
    ]);

    let latest = json_lines(&lab.ok(&[
        "cursor", "--attr", "log", "--kernel", "latest", "--format", "json",
    ]));
    let latest: Vec<(f64, f64)> = latest
        .iter()
        .filter(|l| l.get("k").is_some())
        .map(|l| {
            (
                l["node"].as_f64().unwrap_or(-1.0),
                l["value"].as_f64().unwrap_or(-1.0),
            )
        })
        .collect();
    assert_eq!(latest, vec![(1.0, 3.0), (2.0, 20.0)], "{latest:?}");

    let top = json_lines(&lab.ok(&[
        "cursor",
        "--attr",
        "log",
        "--kernel",
        "top:2:least",
        "--format",
        "json",
    ]));
    let top: Vec<f64> = top
        .iter()
        .filter(|l| l.get("k").is_some())
        .map(|l| l["value"].as_f64().unwrap_or(-1.0))
        .collect();
    assert_eq!(
        top,
        vec![1.0, 2.0, 10.0, 20.0],
        "the first two cells of each node"
    );

    let sum = json_lines(&lab.ok(&[
        "cursor", "--attr", "log", "--kernel", "agg:sum", "--format", "json",
    ]));
    let sum: Vec<f64> = sum
        .iter()
        .filter(|l| l.get("k").is_some())
        .map(|l| l["value"].as_f64().unwrap_or(-1.0))
        .collect();
    assert_eq!(sum, vec![6.0, 30.0], "one value per node");

    let avg = json_lines(&lab.ok(&[
        "cursor", "--attr", "reading", "--kernel", "agg:avg", "--format", "json",
    ]));
    let avg: Vec<f64> = avg
        .iter()
        .filter(|l| l.get("k").is_some())
        .map(|l| l["value"].as_f64().unwrap_or(-1.0))
        .collect();
    assert_eq!(avg, vec![1.5, 0.5], "{avg:?}");

    // The grammar and the kernel's refusals.
    let stderr = lab.fails(
        2,
        &["cursor", "--attr", "log", "--kernel", "top:x:greatest"],
    );
    assert!(stderr.contains("is not a count"), "{stderr}");
    let stderr = lab.fails(2, &["cursor", "--attr", "log", "--kernel", "agg:median"]);
    assert!(stderr.contains("is not an aggregate"), "{stderr}");
    let stderr = lab.fails(1, &["cursor", "--attr", "title", "--kernel", "agg:sum"]);
    assert!(
        stderr.contains("INVALID_KIND_PARAMS") && stderr.contains("count | first | latest"),
        "{stderr}"
    );
    let stderr = lab.fails(
        2,
        &["cursor", "--key-type", "ordinal", "--kernel", "latest"],
    );
    assert!(stderr.contains("goes with --attr"), "{stderr}");
}
