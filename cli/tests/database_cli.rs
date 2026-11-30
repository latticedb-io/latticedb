//! T-322 acceptance, CLI half — the REAL binary, one process per command,
//! drives a Host directory and its databases by key (ARCHITECTURE §4;
//! SPEC-02 §12.16): exit statuses, text and JSON Lines output, ids never
//! reissued, a database open elsewhere is not dropped, concurrent processes
//! lose no create, and a refused command writes nothing.

use lattice_schema::entities::GraphSchema;
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_tx::{Command, Reply, Subject};
use latticedb::config::profiles::load_profile;
use latticedb::host::Host;
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command as Process, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn test_host(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "latticedb-cli-{name}-{}-{}",
        std::process::id(),
        DIR_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn run(args: &[&str]) -> (i32, String, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = Process::new(env!("CARGO_BIN_EXE_latticedb-cli"))
        .args(args)
        .output()
        .expect("the binary spawns");
    (
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

/// Run, insisting on success; returns stdout.
fn ok(args: &[&str]) -> String {
    let (code, stdout, stderr) = run(args);
    assert_eq!(code, 0, "{args:?} must succeed; stderr: {stderr}");
    // stderr carries the kernel's log lines (ARCHITECTURE §12.1); data is stdout.
    assert!(
        !stderr.contains("latticedb-cli:"),
        "success writes no diagnostic: {stderr}"
    );
    stdout
}

/// Run, insisting on a given exit status; returns stderr.
fn fails(code: u8, args: &[&str]) -> String {
    let (got, stdout, stderr) = run(args);
    assert_eq!(got, i32::from(code), "{args:?}: stderr: {stderr}");
    assert!(
        stdout.is_empty(),
        "a failure writes nothing to stdout: {stdout}"
    );
    stderr
}

fn json_lines(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{line:?}: {e}")))
        .collect()
}

fn by<'a>(object: &'a Value, key: &str) -> &'a Value {
    object
        .get(key)
        .unwrap_or_else(|| panic!("field {key}: {object}"))
}

/// T-322 / SPEC-02 §12.16: the registry through the binary — create, list,
/// status, drop, each in its own process; text and JSON Lines carry the same
/// facts; a dropped id is never reissued; an unknown key names itself and
/// what IS registered.
#[test]
fn create_list_status_and_drop_through_separate_processes() {
    let host = test_host("registry");
    let host = host.to_str().expect("utf8 temp path");

    let text = ok(&[
        "--host",
        host,
        "--profile",
        "dev",
        "database",
        "create",
        "pm",
    ]);
    assert_eq!(
        text,
        format!("key          pm\ndatabase_id  1\npath         {host}/pm\n"),
        "a record in text: field, value"
    );

    let text = ok(&[
        "--host",
        host,
        "--profile",
        "dev",
        "--format",
        "json",
        "database",
        "create",
        "ops",
    ]);
    let lines = json_lines(&text);
    assert_eq!(lines.len(), 1);
    assert_eq!(by(&lines[0], "key"), "ops");
    assert_eq!(by(&lines[0], "database_id"), 2);
    assert_eq!(by(&lines[0], "path"), &Value::String(format!("{host}/ops")));

    let text = ok(&["--host", host, "database", "list"]);
    assert_eq!(
        text,
        "key  database_id  path  present\nops  2            ops   true\npm   1            pm    true\n",
        "aligned, in key order"
    );
    let listed = json_lines(&ok(&[
        "--host", host, "--format", "json", "database", "list",
    ]));
    assert_eq!(listed.len(), 2);
    assert_eq!(by(&listed[0], "key"), "ops");
    assert_eq!(by(&listed[1], "key"), "pm");
    assert_eq!(by(&listed[1], "database_id"), 1);
    assert_eq!(by(&listed[0], "present"), &Value::Bool(true));

    let status = json_lines(&ok(&[
        "--host", host, "--format", "json", "database", "status", "pm",
    ]));
    assert_eq!(status.len(), 1);
    assert_eq!(by(&status[0], "key").as_str(), Some("pm"));
    for (field, want) in [
        ("database_id", 1),
        ("generation", 1),
        ("snapshot_id", 1),
        ("schema_epoch", 0),
        ("journal_offset", 0),
        ("parts", 0),
    ] {
        assert_eq!(
            by(&status[0], field).as_u64(),
            Some(want),
            "status reads the database's MANIFEST without opening it: {field}"
        );
    }

    let dropped = json_lines(&ok(&[
        "--host", host, "--format", "json", "database", "drop", "pm",
    ]));
    assert_eq!(by(&dropped[0], "database_id"), 1);
    assert_eq!(by(&dropped[0], "dropped"), &Value::Bool(true));
    assert!(
        !PathBuf::from(host).join("pm").exists(),
        "the directory went with it"
    );

    let listed = json_lines(&ok(&[
        "--host", host, "--format", "json", "database", "list",
    ]));
    assert_eq!(listed.len(), 1);
    assert_eq!(by(&listed[0], "key"), "ops");

    let again = json_lines(&ok(&[
        "--host",
        host,
        "--profile",
        "dev",
        "--format",
        "json",
        "database",
        "create",
        "pm",
    ]));
    assert_eq!(
        by(&again[0], "database_id"),
        3,
        "the retired id 1 is not reissued"
    );

    let stderr = fails(1, &["--host", host, "database", "drop", "nope"]);
    assert_eq!(
        stderr, "latticedb-cli: unknown database `nope`; registered: ops, pm\n",
        "the hint law: an unknown key lists what is registered"
    );
    fails(1, &["--host", host, "database", "status", "nope"]);
}

/// T-322: a database open in another writer is refused by name, stays
/// registered, and drops once the writer closes it.
#[test]
fn an_open_database_is_not_dropped_from_under_its_writer() {
    let dir = test_host("open-elsewhere");
    let host = dir.to_str().expect("utf8 temp path");
    ok(&[
        "--host",
        host,
        "--profile",
        "dev",
        "database",
        "create",
        "pm",
    ]);

    let registry = Host::open(&dir).expect("host");
    let config = load_profile("dev").expect("dev");
    let (mut kernel, _) = registry
        .open_database("pm", kernel_options(&config, monotonic_clock()))
        .expect("the test process opens pm");

    let stderr = fails(1, &["--host", host, "database", "drop", "pm"]);
    assert!(
        stderr.contains("database `pm` is open in another writer"),
        "{stderr}"
    );
    let listed = json_lines(&ok(&[
        "--host", host, "--format", "json", "database", "list",
    ]));
    assert_eq!(listed.len(), 1, "still registered");
    let reply = kernel
        .execute(
            0,
            &Subject::trusted("host-test"),
            &Command::SchemaTxn {
                ops: vec![SchemaOp::CreateGraph(GraphSchema {
                    key: Key::parse("g").expect("key"),
                    display_name: "G".into(),
                    created_at_us: 0,
                })],
            },
        )
        .expect("the writer that holds the lock goes on writing");
    assert_eq!(reply, Reply::Schema { epoch: 1 });
    assert_eq!(
        kernel.last_lsn(),
        3,
        "one journal txn: BEGIN, the record, COMMIT"
    );
    kernel.close().expect("close");

    ok(&["--host", host, "database", "drop", "pm"]);
    assert!(!dir.join("pm").exists());
}

/// SPEC-02 §12.16: exit statuses — 2 for anything that does not parse
/// (usage, config, a key outside the grammar), and a refused command writes
/// nothing: the Host directory is never initialized by one.
#[test]
fn usage_and_config_errors_exit_2_and_write_nothing() {
    let dir = test_host("usage");
    let host = dir.to_str().expect("utf8 temp path");

    let (code, stdout, stderr) = run(&[]);
    assert_eq!(code, 2);
    assert!(stdout.is_empty());
    assert!(stderr.contains("no command"), "{stderr}");

    let (code, stdout, _) = run(&["--help"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("USAGE:") && stdout.contains("database create <key>"));

    let stderr = fails(2, &["--host", host, "--format", "yaml", "database", "list"]);
    assert!(stderr.contains("unknown format `yaml`"), "{stderr}");
    fails(2, &["--host", host, "database", "bogus"]);
    fails(2, &["--host", host, "bogus"]);
    fails(2, &["--host", host, "database", "create"]);
    fails(2, &["--host", host, "database", "create", "a", "b"]);
    fails(2, &["--host", host, "database", "create", "--cascade", "a"]);
    fails(2, &["--host"]);
    fails(2, &["--host", "--profile", "dev", "database", "list"]);

    let foreign = test_host("foreign");
    std::fs::create_dir_all(&foreign).expect("dir");
    std::fs::write(foreign.join("notes.txt"), "x").expect("file");
    let stderr = fails(
        1,
        &[
            "--host",
            foreign.to_str().expect("utf8 temp path"),
            "database",
            "list",
        ],
    );
    assert!(
        stderr.contains("has no databases.toml: not a Host directory"),
        "{stderr}"
    );

    let stderr = fails(2, &["--host", host, "database", "create", "pm"]);
    assert!(
        stderr.contains("needs the host config: --profile"),
        "{stderr}"
    );

    let stderr = fails(
        2,
        &[
            "--host",
            host,
            "--profile",
            "dev",
            "--config",
            "x.toml",
            "database",
            "list",
        ],
    );
    assert!(stderr.contains("alternatives"), "{stderr}");

    let stderr = fails(
        2,
        &[
            "--host",
            host,
            "--profile",
            "nosuch",
            "database",
            "create",
            "pm",
        ],
    );
    assert!(stderr.contains("config:"), "{stderr}");

    let stderr = fails(
        2,
        &[
            "--host",
            host,
            "--profile",
            "dev",
            "database",
            "create",
            "PM",
        ],
    );
    assert!(
        stderr.contains("database key `PM` is not a valid key"),
        "{stderr}"
    );

    assert!(
        !dir.join("databases.toml").exists(),
        "no refused command initialized the Host"
    );
}

/// T-322: several CLI processes at once — every create lands with its own id.
#[test]
fn concurrent_cli_processes_each_create_a_database() {
    const N: u64 = 6;
    let dir = test_host("concurrent");
    let host = dir.to_str().expect("utf8 temp path");
    let mut children = Vec::new();
    for i in 0..N {
        children.push(
            Process::new(env!("CARGO_BIN_EXE_latticedb-cli"))
                .args([
                    "--host",
                    host,
                    "--profile",
                    "dev",
                    "database",
                    "create",
                    &format!("db{i}"),
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawns"),
        );
    }
    for child in &mut children {
        assert!(
            child.wait().expect("waits").success(),
            "every concurrent create succeeds"
        );
    }
    let listed = json_lines(&ok(&[
        "--host", host, "--format", "json", "database", "list",
    ]));
    let mut keys: Vec<String> = listed
        .iter()
        .map(|row| by(row, "key").as_str().expect("key").to_string())
        .collect();
    keys.sort();
    let mut expected: Vec<String> = (0..N).map(|i| format!("db{i}")).collect();
    expected.sort();
    assert_eq!(keys, expected);
    let mut ids: Vec<u64> = listed
        .iter()
        .map(|row| by(row, "database_id").as_u64().expect("id"))
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, (1..=N).collect::<Vec<u64>>(), "no gap, no repeat");
}
