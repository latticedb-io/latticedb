//! T-407, the real binary — `audit export` and `audit verify` (SPEC-02
//! §12.28, §12.42; DEC-42): the `security` channel's events of a JSON log —
//! the one the CLI itself writes to stderr — become one export, and the
//! export reads back with its count and digest verified; every refusal is by
//! name and writes nothing.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn tmpdir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "latticedb-audit-cli-{name}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

fn run(args: &[&str], stdin: &str) -> (i32, String, String) {
    // Through the evidence recorder (TASKS.md T-509).
    use std::io::Write;
    let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
    argv.extend(args.iter().map(|arg| (*arg).to_string()));
    let Output {
        status,
        stdout,
        stderr,
    } = latticedb_tests::evidence::output(&argv, |command| {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                child
                    .stdin
                    .as_mut()
                    .expect("stdin pipe")
                    .write_all(stdin.as_bytes())?;
                child.wait_with_output()
            })
    })
    .expect("the binary runs");
    (
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{text:?}: {e}"))
}

fn ok_json(args: &[&str]) -> Value {
    let (code, stdout, stderr) = run(args, "");
    assert_eq!(code, 0, "{args:?} must succeed; stderr: {stderr}");
    assert_eq!(stdout.lines().count(), 1, "one record: {stdout}");
    json(stdout.trim_end())
}

fn fails(code: u8, args: &[&str]) -> String {
    let (got, stdout, stderr) = run(args, "");
    assert_eq!(got, i32::from(code), "{args:?}: stderr: {stderr}");
    assert!(
        stdout.is_empty(),
        "a failure writes nothing to stdout: {stdout}"
    );
    stderr
        .lines()
        .filter(|line| line.starts_with("latticedb-cli: "))
        .map(|line| line.trim_start_matches("latticedb-cli: ").to_string())
        .collect::<Vec<String>>()
        .join("\n")
}

fn path(path: &Path) -> String {
    path.to_str().expect("utf8").to_string()
}

/// A log of a day's rotation: the other channels' lines and five security
/// events, as the subscriber writes them.
const LOG: &str = r#"{"timestamp":"2026-12-03T20:59:36.100000000Z","level":"INFO","target":"latticedb::kernel","event":"kernel.opened","database_id":1,"message":"kernel.opened"}
{"timestamp":"2026-12-03T20:59:36.200000000Z","level":"WARN","target":"latticedb::security","event":"security.auth_failed","source":"10.9.9.9:5","method":"scram_sha_256","consecutive_failures":1,"message":"security.auth_failed"}
{"timestamp":"2026-12-03T20:59:36.300000000Z","level":"WARN","target":"latticedb::security","event":"security.auth_failed","source":"10.9.9.9:5","method":"scram_sha_256","consecutive_failures":2,"message":"security.auth_failed"}
{"timestamp":"2026-12-03T20:59:36.400000000Z","level":"WARN","target":"latticedb::security","event":"security.cooldown_active","source":"10.9.9.9:5","message":"security.cooldown_active"}
{"timestamp":"2026-12-03T20:59:37.000000000Z","level":"INFO","target":"latticedb::session","event":"session.opened","session":7,"message":"session.opened"}
{"timestamp":"2026-12-03T20:59:38.500000000Z","level":"INFO","target":"latticedb::security","event":"security.auth_succeeded","source":"10.9.9.9:6","subject":"alice","method":"scram_sha_256_plus","message":"security.auth_succeeded"}
{"timestamp":"2026-12-03T20:59:39.000000000Z","level":"INFO","target":"latticedb::security","event":"security.subject_created","subject":"bob","path":"/data/latticedb/auth/secrets.toml","message":"security.subject_created"}
"#;

/// The export of `LOG`'s security events: header and five records — the
/// module's golden, through the binary.
const EXPORT: &str = concat!(
    r#"{"channel":"latticedb::security","digest":"sha256:9216ac6844c5c689a5a13ffde1742dfc8763b001d64454869bcffa57551c80cf","first":"2026-12-03T20:59:36.200000000Z","format":"latticedb.audit","last":"2026-12-03T20:59:39.000000000Z","records":5,"version":1}"#,
    "\n",
    r#"{"consecutive_failures":1,"event":"security.auth_failed","level":"WARN","method":"scram_sha_256","source":"10.9.9.9:5","timestamp":"2026-12-03T20:59:36.200000000Z"}"#,
    "\n",
    r#"{"consecutive_failures":2,"event":"security.auth_failed","level":"WARN","method":"scram_sha_256","source":"10.9.9.9:5","timestamp":"2026-12-03T20:59:36.300000000Z"}"#,
    "\n",
    r#"{"event":"security.cooldown_active","level":"WARN","source":"10.9.9.9:5","timestamp":"2026-12-03T20:59:36.400000000Z"}"#,
    "\n",
    r#"{"event":"security.auth_succeeded","level":"INFO","method":"scram_sha_256_plus","source":"10.9.9.9:6","subject":"alice","timestamp":"2026-12-03T20:59:38.500000000Z"}"#,
    "\n",
    r#"{"event":"security.subject_created","level":"INFO","path":"/data/latticedb/auth/secrets.toml","subject":"bob","timestamp":"2026-12-03T20:59:39.000000000Z"}"#,
    "\n"
);

const DIGEST: &str = "sha256:9216ac6844c5c689a5a13ffde1742dfc8763b001d64454869bcffa57551c80cf";

/// Export, then verify: the file is the form's own, the record and the text
/// say the same, and a tampered copy is refused with both digests.
#[test]
fn export_then_verify_through_the_binary() {
    let dir = tmpdir("round-trip");
    let log = dir.join("latticedb.log.2026-12-03");
    std::fs::write(&log, LOG).expect("log");
    let export = dir.join("audit-2026-12-03.jsonl");

    let record = ok_json(&[
        "--format",
        "json",
        "audit",
        "export",
        "--log",
        &path(&log),
        "--to",
        &path(&export),
    ]);
    for (field, meant) in [
        ("records", serde_json::json!(5)),
        ("digest", serde_json::json!(DIGEST)),
        ("first", serde_json::json!("2026-12-03T20:59:36.200000000Z")),
        ("last", serde_json::json!("2026-12-03T20:59:39.000000000Z")),
        ("logs", serde_json::json!(1)),
        ("lines", serde_json::json!(7)),
        ("skipped", serde_json::json!(2)),
        ("path", serde_json::json!(path(&export))),
    ] {
        assert_eq!(record[field], meant, "{field}: {record}");
    }
    assert_eq!(std::fs::read_to_string(&export).expect("export"), EXPORT);
    assert_eq!(
        std::fs::read_dir(&dir).expect("dir").count(),
        2,
        "no temporary is left"
    );

    let verified = ok_json(&["--format", "json", "audit", "verify", &path(&export)]);
    for field in ["records", "digest", "first", "last"] {
        assert_eq!(verified[field], record[field], "{field}: {verified}");
    }
    assert_eq!(verified["verified"], true);
    assert_eq!(verified["path"], path(&export));

    // In text, the same facts.
    let (code, stdout, _) = run(&["audit", "verify", &path(&export)], "");
    assert_eq!(code, 0);
    assert_eq!(
        stdout,
        format!(
            "records   5\ndigest    {DIGEST}\nfirst     2026-12-03T20:59:36.200000000Z\nlast      \
             2026-12-03T20:59:39.000000000Z\npath      {}\nverified  true\n",
            path(&export)
        )
    );

    // A subject rewritten: refused, and the refusal carries both digests.
    let tampered = dir.join("tampered.jsonl");
    std::fs::write(&tampered, EXPORT.replace("\"alice\"", "\"carol\"")).expect("tampered");
    let stderr = fails(1, &["audit", "verify", &path(&tampered)]);
    assert!(
        stderr.starts_with("the records digest to sha256:")
            && stderr.ends_with(&format!("; the header says {DIGEST}")),
        "{stderr}"
    );
    // One record gone.
    let mut cut = EXPORT.to_string();
    let at = cut
        .trim_end_matches('\n')
        .rfind('\n')
        .expect("a record boundary")
        + 1;
    cut.replace_range(at.., "");
    std::fs::write(dir.join("cut.jsonl"), &cut).expect("cut");
    let stderr = fails(1, &["audit", "verify", &path(&dir.join("cut.jsonl"))]);
    assert_eq!(stderr, "the header says 5 records; the file holds 4");
}

/// The lines the binary itself logs — `user create` is audited — export:
/// the real subscriber's JSON is what the exporter reads. The dev profile
/// logs in text; the same profile with the JSON format is a config file.
#[test]
fn the_binary_s_own_audit_lines_export() {
    let dir = tmpdir("own-log");
    let secrets = dir.join("secrets.toml");
    let config = dir.join("json.toml");
    std::fs::write(
        &config,
        latticedb::config::profiles::DEV_TOML
            .replace("log_format = \"text\"", "log_format = \"json\""),
    )
    .expect("config");
    let run_user = |name: &str, password: &str| {
        run(
            &[
                "--config",
                &path(&config),
                "--secrets",
                &path(&secrets),
                "user",
                "create",
                name,
                "--password-stdin",
            ],
            password,
        )
    };
    let (code, stdout, stderr) = run_user("alice", "s3cret pw\n");
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        stdout,
        format!("subject  alice\npath     {}\n", path(&secrets))
    );
    let (code, _, stderr) = run_user("bob", "another pw\n");
    assert_eq!(code, 0, "{stderr}");

    // stderr carries the subscriber's JSON lines; the audit events are on
    // the security channel, and no password is in any of them.
    let logged: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with('{'))
        .collect();
    assert!(
        logged.iter().any(|line| {
            line.contains("\"event\":\"security.subject_created\"")
                && line.contains("\"subject\":\"bob\"")
        }),
        "the audit event is on stderr: {logged:?}"
    );
    assert!(
        !stderr.contains("another pw"),
        "the no-secrets law: {stderr}"
    );
    let log = dir.join("latticedb.log");
    std::fs::write(&log, format!("{}\n", logged.join("\n"))).expect("log");

    let export = dir.join("audit.jsonl");
    let record = ok_json(&[
        "--format",
        "json",
        "audit",
        "export",
        "--log",
        &path(&log),
        "--to",
        &path(&export),
    ]);
    assert_eq!(record["records"], 1, "{record}");
    assert_eq!(record["lines"], logged.len() as u64, "{record}");
    assert_eq!(record["skipped"], logged.len() as u64 - 1, "{record}");
    assert_eq!(
        record["digest"]
            .as_str()
            .and_then(|d| d.strip_prefix("sha256:"))
            .map(|d| d.len()),
        Some(64)
    );
    let text = std::fs::read_to_string(&export).expect("export");
    assert_eq!(text.lines().count(), 2, "{text}");
    let record_line = text.lines().nth(1).expect("the record");
    assert!(
        record_line.contains(r#""event":"security.subject_created""#)
            && record_line.contains(r#""subject":"bob""#)
            && record_line.contains(&format!(r#""path":"{}""#, path(&secrets))),
        "{record_line}"
    );
    assert!(
        !record_line.contains("message") && !record_line.contains("target"),
        "{record_line}"
    );
    assert!(
        !text.contains("another pw") && !text.contains("s3cret"),
        "{text}"
    );
    let verified = ok_json(&["--format", "json", "audit", "verify", &path(&export)]);
    assert_eq!(verified["records"], 1);
    assert_eq!(verified["digest"], record["digest"]);
    assert_eq!(verified["verified"], true);
}

/// Every refusal is by name, and writes nothing: usage, a log that is not
/// the JSON format, a destination that exists, a file that is not an export.
#[test]
fn audit_refuses_by_name_through_the_binary() {
    let dir = tmpdir("refusals");
    let log = dir.join("latticedb.log");
    let export = dir.join("audit.jsonl");

    let stderr = fails(2, &["audit", "export", "--to", &path(&export)]);
    assert!(stderr.contains("needs --log <file>"), "{stderr}");
    let stderr = fails(2, &["audit", "export", "--log", &path(&log)]);
    assert!(stderr.contains("needs --to <file>"), "{stderr}");
    let stderr = fails(2, &["audit"]);
    assert!(stderr.contains("audit takes:"), "{stderr}");
    let stderr = fails(2, &["audit", "collect"]);
    assert!(
        stderr.contains("unknown audit subcommand `collect`"),
        "{stderr}"
    );
    let stderr = fails(2, &["audit", "export", "--logs", "a", "--to", "b"]);
    assert!(stderr.contains("unknown flag `--logs`"), "{stderr}");
    let stderr = fails(2, &["audit", "verify"]);
    assert!(stderr.contains("missing audit export file"), "{stderr}");
    assert!(!export.exists());

    // A log in the text format is not something an export reads.
    std::fs::write(
        &log,
        "2026-12-07T14:00:00.000000000Z  INFO latticedb::security: event=\"security.auth_failed\"\n",
    )
    .expect("log");
    let stderr = fails(
        1,
        &[
            "audit",
            "export",
            "--log",
            &path(&log),
            "--to",
            &path(&export),
        ],
    );
    // serde_json's own wording for what is not JSON is not the CLI's to pin:
    // the file, the line and the law are.
    assert!(
        stderr.starts_with(&format!("{} line 1: not a JSON log line (", path(&log)))
            && stderr.ends_with("); an export reads the JSON log format"),
        "{stderr}"
    );
    assert!(!export.exists(), "a refused export writes nothing");

    // A secret-named field in a security event.
    std::fs::write(
        &log,
        "{\"timestamp\":\"2026-12-07T14:00:00.000000000Z\",\"level\":\"INFO\",\"target\":\"latticedb::security\",\"event\":\"security.auth_succeeded\",\"subject\":\"alice\",\"password\":\"x\"}\n",
    )
    .expect("log");
    let stderr = fails(
        1,
        &[
            "audit",
            "export",
            "--log",
            &path(&log),
            "--to",
            &path(&export),
        ],
    );
    assert!(
        stderr.contains(
            "security.auth_succeeded carries a field named `password` — the no-secrets law"
        ) && stderr.ends_with("refused, never exported"),
        "{stderr}"
    );
    assert!(!export.exists());

    // A destination that exists.
    std::fs::write(&log, LOG).expect("log");
    std::fs::write(&export, "kept").expect("export");
    let stderr = fails(
        1,
        &[
            "audit",
            "export",
            "--log",
            &path(&log),
            "--to",
            &path(&export),
        ],
    );
    assert_eq!(
        stderr,
        format!(
            "{} exists — an audit export never overwrites",
            path(&export)
        )
    );
    assert_eq!(std::fs::read_to_string(&export).unwrap(), "kept");
    std::fs::remove_file(&export).expect("export");

    // A missing log file is i/o: exit 3, naming the file.
    let (code, stdout, stderr) = run(
        &[
            "audit",
            "export",
            "--log",
            &path(&dir.join("absent.log")),
            "--to",
            &path(&export),
        ],
        "",
    );
    assert_eq!(code, 3, "{stderr}");
    assert!(stdout.is_empty());
    assert!(stderr.contains(&format!(
        "audit export i/o: {}",
        path(&dir.join("absent.log"))
    )));

    // Not an export: a stray file, an empty one.
    std::fs::write(&export, "hello\n").expect("export");
    let stderr = fails(1, &["audit", "verify", &path(&export)]);
    assert_eq!(
        stderr,
        "not an audit export: the first line is not JSON (expected value at line 1 column 1)"
    );
    std::fs::write(&export, "").expect("export");
    assert_eq!(
        fails(1, &["audit", "verify", &path(&export)]),
        "not an audit export: no header line"
    );
}
