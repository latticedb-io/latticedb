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
use latticedb_tests::alone::alone;
use latticedb_tests::evidence;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Output;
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
    // Through the evidence recorder (TASKS.md T-509).
    let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
    argv.extend(args.iter().map(|arg| (*arg).to_string()));
    let Output {
        status,
        stdout,
        stderr,
    } = evidence::output(&argv, |command| command.output()).expect("the binary spawns");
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
    let _alone = alone();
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
    let _alone = alone();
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
    let _alone = alone();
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
        stderr.contains("no configuration found") && stderr.contains("latticedb init"),
        "a command that needs a tunable names every place tried, and the way out: {stderr}"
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
    let _alone = alone();
    const N: u64 = 6;
    let dir = test_host("concurrent");
    let host = dir.to_str().expect("utf8 temp path");
    let mut children = Vec::new();
    for i in 0..N {
        let key = format!("db{i}");
        let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
        argv.extend(
            [
                "--host",
                host,
                "--profile",
                "dev",
                "database",
                "create",
                key.as_str(),
            ]
            .map(String::from),
        );
        children.push(
            // Piped, so each launch's own log is kept as evidence (T-509).
            evidence::start(&argv, |command| {
                command
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
            })
            .expect("spawns"),
        );
    }
    for child in children {
        assert!(
            child.wait_with_output().expect("waits").status.success(),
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

/// T-506 / SPEC-03 §8, SFT-8.2 through the binary: a corrupt journal refuses
/// to open; the operator's `database rebuild-from-snapshot` — explicit, it
/// insists on `--yes` — recovers the last good snapshot, reports the LSNs it
/// lost, keeps the damaged segment under quarantine, and the database opens
/// again.
#[test]
fn rebuild_from_snapshot_through_the_binary() {
    let _alone = alone();
    let host = test_host("rebuild");
    let host = host.to_str().expect("utf8 temp path");
    ok(&[
        "--host",
        host,
        "--profile",
        "dev",
        "database",
        "create",
        "pm",
    ]);
    let work =
        std::env::temp_dir().join(format!("latticedb-cli-rebuild-work-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("work dir");
    let schema = work.join("schema.txt");
    std::fs::write(
        &schema,
        "graph create g \"G\"\nkey-type create ordinal dense ordinal\nattr create title string\nset create meta scalar title\nmodel create m finalizing --initial open open running done@success failed@failure\ntransition add go --model m --from open --to running\ntransition add finish --model m --from running --to done\ntransition add abort --model m --from running --to failed\nnode-type create project \"Project\" --model m --key-type ordinal --set meta\n",
    )
    .expect("schema file");
    let schema = schema.to_str().expect("utf8");
    ok(&[
        "--host",
        host,
        "--profile",
        "dev",
        "--db",
        "pm",
        "schema",
        "apply",
        schema,
    ]);
    ok(&[
        "--host",
        host,
        "--profile",
        "dev",
        "--db",
        "pm",
        "create-node",
        "--graph",
        "g",
        "--type",
        "project",
        "title=kept",
    ]);
    let checkpoint = ok(&[
        "--host",
        host,
        "--profile",
        "dev",
        "--format",
        "json",
        "--db",
        "pm",
        "checkpoint",
    ]);
    let checkpoint: Vec<Value> = json_lines(&checkpoint);
    let kept_through = by(&checkpoint[0], "created_lsn")
        .as_u64()
        .expect("created_lsn");
    // Units after the snapshot — lost by the rebuild.
    for title in ["lost-1", "lost-2", "lost-3"] {
        ok(&[
            "--host",
            host,
            "--profile",
            "dev",
            "--db",
            "pm",
            "create-node",
            "--graph",
            "g",
            "--type",
            "project",
            &format!("title={title}"),
        ]);
    }
    let last = ok(&[
        "--host",
        host,
        "--profile",
        "dev",
        "--format",
        "json",
        "--db",
        "pm",
        "status",
    ]);
    let last_lsn = by(&json_lines(&last)[0], "last_lsn")
        .as_u64()
        .expect("last_lsn");
    assert!(last_lsn > kept_through);

    // Corrupt the second unit after the checkpoint: intact frames follow.
    let path = latticedb::host::Host::open(std::path::Path::new(host))
        .expect("the host")
        .resolve("pm")
        .expect("registered")
        .1;
    let mut segments: Vec<PathBuf> = std::fs::read_dir(path.join("journal"))
        .expect("journal")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "lpart" || x == "log"))
        .collect();
    segments.sort();
    let segment = segments.pop().expect("the active segment");
    let mut bytes = std::fs::read(&segment).expect("segment");
    let first_len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    bytes[8 + first_len + 8 + 17] ^= 0xFF;
    std::fs::write(&segment, &bytes).expect("the damaged segment");

    // The database refuses to open — the journal is sacred.
    let stderr = fails(
        1,
        &[
            "--host",
            host,
            "--profile",
            "dev",
            "--db",
            "pm",
            "read-node",
            "1",
        ],
    );
    assert!(
        stderr.contains("journal corrupt") && stderr.contains("crc mismatch"),
        "{stderr}"
    );
    // The override insists on being asked for.
    let stderr = fails(
        2,
        &[
            "--host",
            host,
            "--profile",
            "dev",
            "database",
            "rebuild-from-snapshot",
            "pm",
        ],
    );
    assert!(
        stderr.contains("LOSES") && stderr.contains("--yes"),
        "{stderr}"
    );
    let report = ok(&[
        "--host",
        host,
        "--profile",
        "dev",
        "--format",
        "json",
        "database",
        "rebuild-from-snapshot",
        "pm",
        "--yes",
    ]);
    let report = &json_lines(&report)[0];
    assert_eq!(by(report, "kept_through_lsn").as_u64(), Some(kept_through));
    assert_eq!(by(report, "lost_from_lsn").as_u64(), Some(kept_through + 1));
    assert_eq!(by(report, "quarantined_segments").as_u64(), Some(1));
    assert_eq!(by(report, "rebuilt"), &Value::Bool(true));
    assert!(path.join("journal/quarantine").is_dir(), "nothing deleted");

    // The snapshot's data is there; the rest is gone; the database opens.
    let kept = ok(&[
        "--host",
        host,
        "--profile",
        "dev",
        "--format",
        "json",
        "--db",
        "pm",
        "read-node",
        "0",
    ]);
    assert!(kept.contains("kept"), "{kept}");
    fails(
        1,
        &[
            "--host",
            host,
            "--profile",
            "dev",
            "--db",
            "pm",
            "read-node",
            "3",
        ],
    );
    let status = ok(&[
        "--host",
        host,
        "--profile",
        "dev",
        "--format",
        "json",
        "--db",
        "pm",
        "status",
    ]);
    assert_eq!(
        by(&json_lines(&status)[0], "last_lsn").as_u64(),
        Some(kept_through)
    );
    let _ = std::fs::remove_dir_all(&work);
}
