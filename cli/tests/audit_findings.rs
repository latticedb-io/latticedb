//! T-521 — the first external audit's defects (BACKLOG ED-73…ED-79), each a
//! test that failed before its fix, on the REAL binary:
//!
//! - F1  a text `snapshot` says how many cells a vector attribute holds;
//! - F2  the shipped example configuration loads through `--config`, and the
//!   audit channel is reached with it — the log as JSON in a file, exported;
//! - F3  a guard's predicate is a rule's key: `--help` says so, and a
//!   predicate call is refused with the way out (`rule create`);
//! - F4  the embedded mode's trust, said plainly — and true;
//! - F6  time travel reaches back to the last checkpoint only, as documented;
//! - F7  a refusal names its code once.

use latticedb_tests::evidence;
use serde_json::Value as Json;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

/// A scratch directory (TASKS.md T-525): never a name that exists,
/// removed when the test that owns it passes, kept when it fails.
fn scratch(name: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::made(&format!("audit-{name}"))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()
        .expect("repo root")
}

/// A fresh Host directory, and a work directory beside it.
struct Lab {
    /// The tree the lab lives in: the scratch that removes it when the test
    /// passes. Read by nothing — held, for its drop.
    _base: latticedb_tests::scratch::Scratch,
    host: PathBuf,
    work: PathBuf,
    key: &'static str,
}

impl Lab {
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

    /// A fresh database with the schema below.
    fn tracker(name: &str, key: &'static str) -> Self {
        let lab = Self::new(name, key);
        let (code, _, stderr) = lab.cli(&["database", "create", key]);
        assert_eq!(code, 0, "database create: {stderr}");
        let file = lab.write("schema.txt", SCHEMA);
        assert_eq!(lab.db(&["schema", "apply", &file]).0, 0);
        lab
    }

    fn h(&self) -> &str {
        self.host.to_str().expect("utf8")
    }

    fn w(&self) -> &str {
        self.work.to_str().expect("utf8")
    }

    /// The leading global flags, then `args`.
    fn argv(&self, args: &[&str]) -> Vec<String> {
        self.argv_of(args.iter().map(|s| (*s).to_string()).collect())
    }

    fn argv_of(&self, args: Vec<String>) -> Vec<String> {
        let mut all: Vec<String> = vec![
            "--host".into(),
            self.h().into(),
            "--profile".into(),
            "dev".into(),
        ];
        all.extend(args);
        all
    }

    /// `latticedb-cli --host … --profile dev …`, run in the work directory.
    fn cli(&self, args: &[&str]) -> (i32, String, String) {
        run_in(self.w(), &self.argv(args), "")
    }

    /// A database command.
    fn db(&self, args: &[&str]) -> (i32, String, String) {
        let mut all: Vec<String> = vec!["--db".into(), self.key.to_string()];
        all.extend(args.iter().map(|s| (*s).to_string()));
        run_in(self.w(), &self.argv_of(all), "")
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, stdout, stderr) = self.db(args);
        assert_eq!(code, 0, "{args:?} must succeed; stderr: {stderr}");
        stdout
    }

    fn json(&self, args: &[&str]) -> Vec<Json> {
        let mut all: Vec<&str> = vec!["--format", "json"];
        all.extend_from_slice(args);
        json_lines(&self.ok(&all))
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

    fn write(&self, name: &str, text: &str) -> String {
        let path = self.work.join(name);
        std::fs::write(&path, text).expect("write file");
        path.to_str().expect("utf8").to_string()
    }

    /// A project and a task under it.
    fn pair(&self) {
        self.ok(&[
            "create-node",
            "--graph",
            "pm",
            "--type",
            "project",
            "title=P",
        ]);
        self.ok(&[
            "create-node",
            "--graph",
            "pm",
            "--type",
            "task",
            "--parent",
            "0",
            "title=T",
        ]);
    }

    fn last_lsn(&self) -> u64 {
        self.json(&["status"])[0]["last_lsn"]
            .as_u64()
            .expect("last_lsn")
    }

    /// The snapshot's rows of one attribute, as JSON.
    fn rows_of(&self, attr: &str, extra: &[&str]) -> Vec<Json> {
        let mut args: Vec<&str> = vec!["snapshot"];
        args.extend_from_slice(extra);
        self.json(&args)
            .into_iter()
            .filter(|row| row["attr"] == attr)
            .collect()
    }
}

/// The binary, run in `dir` — the directory a relative path of a config
/// file resolves against — through the evidence recorder (TASKS.md T-509).
/// stderr comes back as the tool's own diagnostics: the kernel's log lines
/// it carries beside them (ARCHITECTURE §12.1) are not what is asserted.
fn run_in(dir: &str, args: &[String], stdin: &str) -> (i32, String, String) {
    let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
    argv.extend_from_slice(args);
    let Output {
        status,
        stdout,
        stderr,
    } = evidence::output(&argv, |command| {
        command
            .current_dir(dir)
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

/// One table row with its runs of blanks collapsed: `kind node attr k lsn …`.
fn fields(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn line_of<'a>(text: &'a str, needle: &str) -> &'a str {
    text.lines()
        .find(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} is in no line of:\n{text}"))
}

const SCHEMA: &str = "graph create pm \"Project management\"
key-type create ordinal dense ordinal
attr create title string
attr create amount i64 --monotonicity increasing
attr create log vector<i64>
attr create note vector<string>
set create task_meta scalar title amount
set create task_table table log note
model create task_flow finalizing --initial open open running done@success failed@failure
transition add start --model task_flow --from open --to running --actor human
transition add complete --model task_flow --from running --to done --actor human
transition add fail --model task_flow --from running --to failed --actor human
transition add auto_settle --model task_flow --from running --to done
node-type create project \"Project\" --model task_flow --key-type ordinal --set task_meta --set task_table
node-type create task \"Task\" --model task_flow --key-type ordinal --parent project --set task_meta --set task_table
rule create amount_gte_5 attr_cmp(amount,gte,5)
";

// -- F1: a snapshot says how many cells a vector holds --------------------------

/// F1 (ED-73): the text row of a vector's first cell says it is the first of
/// how many; in JSON the row is a `vector` with its `count`; a scalar's row
/// is unchanged. The count is the one `read-node` and a cursor give.
#[test]
fn f1_a_text_snapshot_says_how_many_cells_a_vector_holds() {
    let lab = Lab::tracker("f1-count", "pm");
    lab.pair();
    lab.ok(&["append-cells", "1", "log", "10", "20", "30", "40"]);
    lab.ok(&["append-cells", "1", "note", "only"]);

    let text = lab.ok(&["snapshot"]);
    assert_eq!(
        fields(line_of(&text, " 1     log ")),
        "vector 1 log 0 13 10 (the first cell of a vector of 4, k 0…3)",
        "{text}"
    );
    assert_eq!(
        fields(line_of(&text, " note ")),
        "vector 1 note 0 16 \"only\" (the first cell of a vector of 1, k 0…0)",
        "{text}"
    );
    let title = fields(line_of(&text, " 1     title "));
    assert_eq!(title, "scalar 1 title 0 10 \"T\"", "{text}");

    // The row's LSN is the cell's own — the cursor's row for k = 0.
    let cursor = lab.json(&["cursor", "--attr", "log"]);
    assert_eq!(cursor.len(), 4, "four cells: {cursor:?}");
    assert_eq!(cursor[0]["node"], 1);
    assert_eq!(cursor[0]["k"], 0);
    assert_eq!(cursor[0]["lsn"], 13);
    let rows = lab.rows_of("log", &[]);
    assert_eq!(rows.len(), 1, "one row per (node, attribute): {rows:?}");
    assert_eq!(
        rows[0],
        serde_json::json!({
            "kind": "vector", "node": 1, "attr": "log", "k": 0, "lsn": cursor[0]["lsn"],
            "value": 10, "count": 4, "first_k": 0, "last_k": 3
        })
    );
    let rows = lab.rows_of("title", &[]);
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["kind"], "scalar", "{row}");
        assert!(row.get("count").is_none(), "a scalar counts nothing: {row}");
    }

    // The proof the audit used: the node's own preview says the same.
    let node = &lab.json(&["read-node", "1"])[0];
    let log = node["vectors"]
        .as_array()
        .expect("vectors")
        .iter()
        .find(|v| v["attr"] == "log")
        .expect("log");
    assert_eq!(log["count"], 4);
}

/// F1, the case behind the case: a vector whose first cell is not at `k = 0`
/// had no row at all. It is listed, with its count and its keys — the row
/// has no cell to show, and says so.
#[test]
fn f1_b_a_vector_with_no_cell_at_k_zero_is_listed_with_its_cells() {
    let lab = Lab::tracker("f1-hole", "pm");
    lab.pair();
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "task",
        "--parent",
        "0",
        "title=U",
    ]);
    lab.ok(&["append-cells", "1", "log", "5=1", "9=2"]);
    // The documented way to leave a hole: a row append that opens with a skip.
    lab.ok(&[
        "append-rows",
        "2",
        "--set",
        "task_table",
        "--rows",
        "skip=2,log=7",
    ]);

    let text = lab.ok(&["snapshot"]);
    assert_eq!(
        fields(line_of(&text, " 1     log ")),
        "vector 1 log (a vector of 2 cells, k 5…9 — none at k = 0)",
        "{text}"
    );
    assert_eq!(
        fields(line_of(&text, " 2     log ")),
        "vector 2 log (a vector of 1 cell, k 2…2 — none at k = 0)",
        "{text}"
    );
    let rows = lab.rows_of("log", &[]);
    assert_eq!(
        rows,
        vec![
            serde_json::json!({
                "kind": "vector", "node": 1, "attr": "log", "k": null, "lsn": null,
                "value": null, "count": 2, "first_k": 5, "last_k": 9
            }),
            serde_json::json!({
                "kind": "vector", "node": 2, "attr": "log", "k": null, "lsn": null,
                "value": null, "count": 1, "first_k": 2, "last_k": 2
            }),
        ]
    );
    // The cursor is the whole of it: three cells, none at k = 0.
    let cursor = lab.json(&["cursor", "--attr", "log"]);
    let keys: Vec<&Json> = cursor.iter().map(|row| &row["k"]).collect();
    assert_eq!(keys, vec![&Json::from(5), &Json::from(9), &Json::from(2)]);
}

/// F1: the count is as of the epoch read and inside the scope asked.
#[test]
fn f1_c_the_count_is_as_of_the_epoch_read_and_inside_the_scope_asked() {
    let lab = Lab::tracker("f1-epoch", "pm");
    lab.pair();
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "task",
        "--parent",
        "0",
        "title=U",
    ]);
    lab.ok(&["append-cells", "1", "log", "1", "2"]);
    let two_cells = lab.last_lsn();
    lab.ok(&["append-cells", "1", "log", "3", "4"]);
    lab.ok(&["append-cells", "2", "log", "9"]);

    let now = lab.rows_of("log", &[]);
    assert_eq!(now.len(), 2);
    assert_eq!(now[0]["count"], 4);
    assert_eq!(
        (
            now[0]["count"].as_u64(),
            now[0]["last_k"].as_u64(),
            now[1]["count"].as_u64()
        ),
        (Some(4), Some(3), Some(1))
    );
    let at = lab.rows_of("log", &["--at-epoch", &two_cells.to_string()]);
    assert_eq!(at.len(), 1, "as of that epoch: node 1 alone: {at:?}");
    assert_eq!(
        (
            at[0]["node"].as_u64(),
            at[0]["value"].as_u64(),
            at[0]["count"].as_u64(),
            at[0]["last_k"].as_u64(),
        ),
        (Some(1), Some(1), Some(2), Some(1))
    );
    assert_eq!(at[0]["lsn"], now[0]["lsn"], "the same cell, the same LSN");
    let scope = lab.rows_of("log", &["--subtree", "2"]);
    assert_eq!(scope.len(), 1, "node 2 alone: {scope:?}");
    assert_eq!(
        (scope[0]["node"].as_u64(), scope[0]["count"].as_u64()),
        (Some(2), Some(1))
    );
}

// -- F2: the example configuration ---------------------------------------------

/// F2 (ED-74): the example that ships loads through `--config`, and with it
/// the audit channel a client could not reach — the log as JSON in a file is
/// what `audit export` reads. Relative paths resolve against the working
/// directory, as the example's comment says. Each command is its own short
/// process: the file holds every event after it ended (the file writer is
/// non-blocking; without the flush before exit, most of these logs came out
/// empty).
#[test]
fn f2_the_shipped_example_configuration_loads_and_reaches_the_audit_channel() {
    let example = repo_root().join("examples").join("audit-log.toml");
    let text = std::fs::read_to_string(&example).expect("examples/audit-log.toml ships");
    let line = text
        .lines()
        .find(|line| line.starts_with("log_dest = "))
        .expect("the example names its log file");
    let lab = Lab::new("f2-example", "pm");
    assert_eq!(lab.cli(&["database", "create", "pm"]).0, 0);
    let log = lab.work.join("latticedb.log");
    let config = lab.write(
        "audit-log.toml",
        &text.replace(line, &format!("log_dest = \"{}\"", log.display())),
    );
    // The example is the SYSTEM layout's configuration (DEC-49): its
    // `auth.verifier_path` names /var/lib/latticedb, which this user cannot
    // write — so the secrets file is named here, as a user of the example
    // would name it on a machine that is not the server's.
    let secrets = lab.work.join("secrets.toml");
    // `args[0]` is the configuration; the rest is the command line, the
    // global flags first.
    let own = |args: Vec<String>| -> Vec<String> {
        let mut all: Vec<String> = vec![
            "--host".into(),
            lab.h().into(),
            "--config".into(),
            args[0].clone(),
            "--secrets".into(),
            secrets.display().to_string(),
        ];
        all.extend_from_slice(&args[1..]);
        all
    };
    // `log_rotation = "daily"`: the file of the day is `<log_dest>.<date>`.
    let rotated = || -> PathBuf {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&lab.work)
            .expect("the log's directory")
            .map(|entry| entry.expect("entry").path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("latticedb.log."))
            })
            .collect();
        assert_eq!(files.len(), 1, "one file of the day: {files:?}");
        files.remove(0)
    };
    let events = |path: &Path| -> Vec<Json> {
        json_lines(&std::fs::read_to_string(path).expect("the log file"))
    };

    // Eight short processes against one log file: each whole on disk.
    for i in 0..8 {
        let (code, _, stderr) = run_in(
            lab.w(),
            &own(vec![
                config.clone(),
                "user".into(),
                "create".into(),
                format!("subject{i}"),
                "--password-stdin".into(),
            ]),
            "s3cret pw\n",
        );
        assert_eq!(code, 0, "{stderr}");
        let path = rotated();
        let written = events(&path);
        assert_eq!(
            written
                .iter()
                .filter(|e| e["event"] == "security.subject_created")
                .count(),
            i + 1,
            "after process {i}: the log on disk is whole: {written:?}"
        );
    }
    assert!(
        secrets.is_file(),
        "the secrets file is where --secrets names it"
    );
    let lines = std::fs::read_to_string(rotated()).expect("the log file");
    assert!(!lines.contains("s3cret"), "the no-secrets law: {lines}");

    let export = lab.work.join("audit.jsonl");
    let (code, stdout, stderr) = run_in(
        lab.w(),
        &[
            "--format".to_string(),
            "json".into(),
            "audit".into(),
            "export".into(),
            "--log".into(),
            rotated().to_str().expect("utf8").to_string(),
            "--to".into(),
            export.to_str().expect("utf8").to_string(),
        ],
        "",
    );
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stderr, "", "an export needs no config: {stderr}");
    let exported: Json = serde_json::from_str(stdout.trim()).expect("one record");
    assert_eq!(exported["records"], 8, "{exported}");

    let (code, stdout, stderr) = run_in(
        lab.w(),
        &own(vec![
            config.clone(),
            "--db".into(),
            "pm".into(),
            "status".to_string(),
        ]),
        "",
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("last_lsn"), "{stdout}");
    assert!(
        events(&rotated())
            .iter()
            .any(|e| e["event"] == "kernel.opened"),
        "a data command logs to the same file"
    );
}

/// F2: the text `latticedb config show` prints — the same function — is the
/// file the tool takes.
#[test]
fn f2_the_tool_takes_the_file_config_show_prints() {
    let lab = Lab::new("f2-show", "pm");
    assert_eq!(lab.cli(&["database", "create", "pm"]).0, 0);
    for profile in ["dev", "server"] {
        let shown = latticedb::config::profiles::show_profile(profile).expect("the profile");
        let config = lab.write(&format!("{profile}.toml"), &shown);
        let (code, stdout, stderr) = run_in(
            lab.w(),
            &[
                "--host".into(),
                lab.h().into(),
                "--config".into(),
                config,
                "--db".into(),
                "pm".into(),
                "status".to_string(),
            ],
            "",
        );
        assert_eq!(code, 0, "{profile}: {stderr}");
        let last_lsn = stdout
            .lines()
            .find(|line| line.starts_with("last_lsn"))
            .unwrap_or_else(|| panic!("{profile}: {stdout}"));
        assert_eq!(last_lsn.split_whitespace().last(), Some("0"), "{stdout}");
    }
}

/// F2: `--help` names the way to a file of one's own.
#[test]
fn f2_the_help_names_the_way_to_a_config_file() {
    let lab = Lab::new("f2-help", "pm");
    let (code, help, _) = lab.cli(&["--help"]);
    assert_eq!(code, 0);
    assert!(
        help.contains("latticedb config show <profile>")
            && help.contains("examples/audit-log.toml"),
        "{help}"
    );
    // Without a config the refusal names the way to one.
    let (code, stdout, stderr) = run_in(
        lab.w(),
        &[
            "--host".into(),
            lab.h().to_string(),
            "--db".into(),
            "pm".into(),
            "status".to_string(),
        ],
        "",
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stdout.is_empty());
    assert!(
        stderr.contains("no configuration found") && stderr.contains("latticedb init"),
        "every place tried, and the way out: {stderr}"
    );
}

// -- F3: a guard's predicate is a rule's key -----------------------------------

/// F3 (ED-75, R4): the audit's command — a predicate call where a rule's key
/// goes — is refused as usage, and the refusal names the way out: declare the
/// rule once in a schema file with `rule create`, then name its key. Nothing
/// is linked.
#[test]
fn f3_a_predicate_call_on_the_guard_flag_is_refused_with_the_way_out() {
    let lab = Lab::tracker("f3-call", "pm");
    lab.pair();
    for spec in [
        "failed,auto_settle,predicate=attr_cmp(amount,gte,5)",
        "failed,auto_settle,predicate=attr_cmp(amount,gte,5),lag=5000",
        "lag=5000,predicate=attr_cmp(amount,gte,5)",
        "predicate=cell_count_gte(log,3),failed,auto_settle",
    ] {
        let stderr = lab.fails(2, &["link", "0", "1", "--kind", "guard", "--guard", spec]);
        let call = if spec.contains("cell_count_gte") {
            "cell_count_gte(log,3)"
        } else {
            "attr_cmp(amount,gte,5)"
        };
        assert!(
            stderr.contains(&format!("a rule's key, not a predicate call: `{call}`."))
                && stderr.contains(&format!("`rule create <key> {call}` — applied"))
                && stderr.contains("predicate=<key>]"),
            "{spec}: {stderr}"
        );
    }
    let edges = lab
        .json(&["snapshot"])
        .iter()
        .filter(|row| row["kind"] == "edge")
        .count();
    assert_eq!(edges, 0, "nothing was linked");
}

/// F3: `--help` calls the predicate a rule's key.
#[test]
fn f3_b_the_help_calls_the_predicate_a_rule_key() {
    let lab = Lab::new("f3-help", "pm");
    let (_, help, _) = lab.cli(&["--help"]);
    assert!(
        help.contains("predicate=<key>") && help.contains("a rule's key"),
        "{help}"
    );
    assert!(
        !help.contains("predicate=r]") && !help.contains("predicate=<rule>]"),
        "the old spelling is gone: {help}"
    );
}

/// F3: the documented way — a rule declared in the schema file, its key on
/// the flag.
#[test]
fn f3_c_a_rule_declared_in_the_schema_file_links_by_key() {
    let lab = Lab::tracker("f3-key", "pm");
    lab.pair();
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "task",
        "--parent",
        "0",
        "title=U",
    ]);
    let linked = &lab.json(&[
        "link",
        "1",
        "2",
        "--kind",
        "guard",
        "--guard",
        "failed,auto_settle,predicate=amount_gte_5,lag=5000",
    ])[0];
    assert_eq!(linked["edge"], 0, "{linked}");
    let file = lab.write("more.txt", "rule create has_log cell_count_gte(log,1)\n");
    assert_eq!(lab.db(&["schema", "apply", &file]).0, 0);
    lab.ok(&["append-cells", "1", "log", "7"]);
    let linked = &lab.json(&[
        "link",
        "0",
        "2",
        "--kind",
        "guard",
        "--guard",
        "open,auto_settle,predicate=has_log",
    ])[0];
    assert_eq!(linked["edge"], 1, "{linked}");
    assert_eq!(
        lab.json(&["snapshot"])
            .iter()
            .filter(|row| row["kind"] == "edge")
            .count(),
        2
    );
}

// -- F4: the embedded mode's trust ---------------------------------------------

/// F4 (ED-76): `--help` says plainly that the embedded mode trusts the
/// operating-system user — and it is true: a subject created with a password
/// is never asked for it, and a write `--subject bob` needs no credentials.
#[test]
fn f4_the_help_says_the_embedded_mode_trusts_the_operating_system_user() {
    let lab = Lab::new("f4-help", "pm");
    let (code, help, _) = lab.cli(&["--help"]);
    assert_eq!(code, 0);
    for phrase in [
        "trusts the operating-system user",
        "asks for no password",
        "checks no grant",
        "network sessions",
        "a label, not a login",
    ] {
        assert!(
            help.contains(phrase),
            "`{phrase}` is not in --help:\n{help}"
        );
    }

    let lab = Lab::tracker("f4-trust", "pm");
    lab.pair();
    let secrets = lab.work.join("secrets.toml");
    let (code, _, stderr) = run_in(
        lab.w(),
        &lab.argv(&[
            "--secrets",
            secrets.to_str().expect("utf8"),
            "user",
            "create",
            "bob",
            "--password-stdin",
        ]),
        "bobs password\n",
    );
    assert_eq!(code, 0, "{stderr}");
    // No password is offered; no grant was ever asked for: the action lands
    // and is attributed to `bob` — a label on the record.
    lab.ok(&["--subject", "bob", "action", "0", "start"]);
    lab.ok(&["action", "0", "fail"]);
    let history = lab.json(&["history", "0"]);
    let by_bob: Vec<&Json> = history.iter().filter(|e| e["author"] == "bob").collect();
    assert_eq!(by_bob.len(), 1, "{history:?}");
    assert_eq!(by_bob[0]["kind"], "action");
    assert!(
        by_bob[0]["detail"]
            .as_str()
            .expect("detail")
            .contains("`start`")
    );
    let host = history
        .iter()
        .find(|e| e["kind"] == "action" && e["author"] != "bob");
    assert_eq!(host.expect("the default author")["author"], "host");
}

/// F4: the two guides a client reads say it too.
#[test]
fn f4_the_reference_and_the_guide_state_the_trust() {
    let reference = std::fs::read_to_string(repo_root().join("docs").join("CLI.md")).expect("docs");
    assert!(
        reference.contains("trusts the operating-system user"),
        "docs/CLI.md"
    );
    let guide = std::fs::read_to_string(
        repo_root()
            .join("tools")
            .join("test-evidence")
            .join("kit")
            .join("README.md"),
    )
    .expect("the kit's guide");
    assert!(
        guide.contains("with the rights of the user running it") && guide.contains("--subject"),
        "the kit's guide"
    );
}

// -- F6: time travel's bound ---------------------------------------------------

/// F6 (ED-78): the oldest readable epoch is the retained snapshot's — a
/// checkpoint moves the bound to its own LSN, and an older epoch is refused
/// `NOT_FOUND` naming the oldest one that can be read.
#[test]
fn f6_time_travel_reaches_back_to_the_last_checkpoint_only() {
    let lab = Lab::tracker("f6-bound", "pm");
    lab.ok(&[
        "create-node",
        "--graph",
        "pm",
        "--type",
        "project",
        "title=P",
    ]);
    let first = lab.last_lsn();
    lab.ok(&["set-attr", "0", "amount", "5"]);
    let second = lab.last_lsn();
    assert!(second > first);

    let at = |epoch: u64| -> Result<Json, String> {
        let (code, stdout, stderr) = lab.db(&[
            "--format",
            "json",
            "snapshot",
            "--at-epoch",
            &epoch.to_string(),
        ]);
        if code == 0 {
            Ok(json_lines(&stdout)[0].clone())
        } else {
            assert!(stdout.is_empty());
            Err(stderr)
        }
    };
    assert_eq!(at(first).expect("before any checkpoint")["epoch"], first);

    let checkpoint = &lab.json(&["checkpoint"])[0];
    let retained = checkpoint["created_lsn"].as_u64().expect("created_lsn");
    assert_eq!(
        retained, second,
        "a checkpoint folds in everything committed"
    );
    assert_eq!(
        at(retained).expect("the checkpoint's own epoch")["epoch"],
        retained
    );
    for epoch in [0, first, retained - 1] {
        let stderr = at(epoch).expect_err("predates the retained snapshot");
        assert!(
            stderr.starts_with(&format!(
                "latticedb-cli: NOT_FOUND: oldest readable epoch is {retained} (the retained snapshot)"
            )),
            "{epoch}: {stderr}"
        );
    }
    // Later writes do not move the bound: the checkpoint's epoch still reads.
    lab.ok(&["set-attr", "0", "amount", "6"]);
    assert!(lab.last_lsn() > retained);
    assert_eq!(at(retained).expect("still readable")["epoch"], retained);
}

/// F6: the bound is where a client reads.
#[test]
fn f6_the_reference_and_the_guide_state_the_bound() {
    let reference = std::fs::read_to_string(repo_root().join("docs").join("CLI.md")).expect("docs");
    assert!(
        reference.contains("oldest readable epoch") && reference.contains("last checkpoint"),
        "docs/CLI.md"
    );
    let guide = std::fs::read_to_string(
        repo_root()
            .join("tools")
            .join("test-evidence")
            .join("kit")
            .join("README.md"),
    )
    .expect("the kit's guide");
    assert!(
        guide.contains("back only to the last checkpoint")
            && guide.contains("oldest readable epoch"),
        "the kit's guide"
    );
}

// -- F7: a code printed once ---------------------------------------------------

/// F7 (ED-79): `NOT_MONOTONE: NOT_MONOTONE: …` — the reason carried the code
/// the tool prints in front of it. A refusal names its code once, whichever
/// layer found the reason.
#[test]
fn f7_a_refusal_names_its_code_once() {
    let lab = Lab::tracker("f7-once", "pm");
    lab.pair();
    lab.ok(&["set-attr", "0", "amount", "50"]);
    lab.ok(&["link", "0", "1", "--kind", "and"]);
    lab.ok(&["checkpoint"]);
    let cases: [(&str, &[&str], &str); 9] = [
        (
            "NOT_MONOTONE",
            &["set-attr", "0", "amount", "5"],
            "attribute declares increasing",
        ),
        (
            "CONTAINMENT",
            &[
                "create-node",
                "--graph",
                "pm",
                "--type",
                "task",
                "--parent",
                "1",
                "title=X",
            ],
            "requires parent type `project`",
        ),
        (
            "SCHEMA",
            &[
                "link",
                "0",
                "1",
                "--kind",
                "guard",
                "--guard",
                "failed,auto_settle,predicate=nope",
            ],
            "GUARD reference `predicate=nope` unresolved",
        ),
        (
            "ORDER_CONFLICT",
            &["action", "0", "complete"],
            "node is in `open`",
        ),
        ("NOT_FOUND", &["read-node", "99"], "node 99 not found"),
        (
            "CYCLE",
            &["link", "1", "0", "--kind", "mirror"],
            "closes a dependency cycle",
        ),
        (
            "NOT_APPENDABLE",
            &["set-attr", "1", "log", "5"],
            "`log` is a vector attribute",
        ),
        (
            "INVALID_KEY",
            &["snapshot", "--at-epoch", "999"],
            "beyond the current epoch",
        ),
        (
            "NOT_FOUND",
            &["snapshot", "--at-epoch", "1"],
            "predates the retained snapshot",
        ),
    ];
    for (code, args, needle) in cases {
        let stderr = lab.fails(1, args);
        assert!(
            stderr.starts_with(&format!("latticedb-cli: {code}: ")),
            "{args:?}: {stderr}"
        );
        assert_eq!(
            stderr.matches(code).count(),
            1,
            "{args:?}: `{code}` is named once: {stderr}"
        );
        assert!(stderr.contains(needle), "{args:?}: {stderr}");
    }
}
