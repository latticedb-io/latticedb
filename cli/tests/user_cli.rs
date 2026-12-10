//! SPEC-02 §12.15 through the REAL binary — `user create|passwd|drop|list`:
//! the secrets file, the refusals, the audit events.
//!
//! - a created subject is a verifier at mode 0600; a second one is
//!   `ALREADY_EXISTS` and changes nothing; `passwd` rotates it; `drop`
//!   removes it — and only when the named database holds no grant for it;
//! - a password never rides an argument;
//! - every change is a `security.*` event naming the subject and the file,
//!   and no output anywhere carries a verifier or a password;
//! - a secrets file readable by others is refused.

use lattice_schema::entities::{Grant, GrantTarget, GraphSchema, Role, Scope};
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_tx::{Command, Reply, Subject};
use latticedb::config::profiles::load_profile;
use latticedb::host::Host;
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use latticedb_tests::alone::alone;
use latticedb_tests::evidence;
use std::path::Path;
use std::process::{Output, Stdio};

/// A scratch directory (TASKS.md T-525): never a name that exists,
/// removed when the test that owns it passes, kept when it fails.
/// A scratch directory (TASKS.md T-525).
fn temp(name: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::new(&format!("user-{name}"))
}

/// A secrets file's path, in a scratch directory made for it — keep the
/// directory for as long as the file is.
fn temp_file(name: &str) -> (std::path::PathBuf, latticedb_tests::scratch::Scratch) {
    let dir = latticedb_tests::scratch::Scratch::made(&format!("user-{name}"));
    (dir.join(name), dir)
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

fn run<A: AsRef<str> + std::fmt::Debug>(args: &[A], stdin: &str) -> (i32, String, String) {
    // Through the evidence recorder (TASKS.md T-509).
    let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
    argv.extend(args.iter().map(|arg| arg.as_ref().to_string()));
    let Output {
        status,
        stdout,
        stderr,
    } = evidence::output(&argv, |command| {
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
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

fn ok<A: AsRef<str> + std::fmt::Debug>(args: &[A], stdin: &str) -> String {
    let (code, stdout, stderr) = run(args, stdin);
    assert_eq!(code, 0, "{args:?} must succeed; stderr: {stderr}");
    stdout
}

fn fails<A: AsRef<str> + std::fmt::Debug>(code: u8, args: &[A], stdin: &str) -> String {
    let (got, stdout, stderr) = run(args, stdin);
    assert_eq!(got, i32::from(code), "{args:?}: stderr: {stderr}");
    assert!(
        stdout.is_empty(),
        "a failure writes nothing to stdout: {stdout}"
    );
    stderr
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{text:?}: {e}"))
}

fn key(s: &str) -> Key {
    Key::parse(s).expect("key")
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).expect("meta").mode() & 0o777
}

fn root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .is_ok_and(|s| s.lines().any(|l| l.starts_with("Uid:\t0\t")))
}

/// The whole lifecycle, one process per command.
#[test]
fn create_list_passwd_drop_through_the_binary() {
    let _alone = alone();
    let (secrets, _secrets_dir) = temp_file("secrets.toml");
    let s = secrets.to_str().expect("utf8");
    let base = ["--profile", "dev", "--secrets", s];
    let with = |extra: &[&str]| -> Vec<String> {
        base.iter().chain(extra).map(|s| s.to_string()).collect()
    };

    let text = ok(
        &with(&["user", "create", "alice", "--password-stdin"]),
        "s3cret pw\n",
    );
    assert_eq!(text, format!("subject  alice\npath     {s}\n"));
    assert!(secrets.is_file());
    if !root() {
        assert_eq!(mode(&secrets), 0o600, "created private");
    }
    let first = std::fs::read(&secrets).expect("file");

    let stderr = fails(
        1,
        &with(&["user", "create", "alice", "--password-stdin"]),
        "other\n",
    );
    assert!(
        stderr.contains("ALREADY_EXISTS: subject `alice` already exists"),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read(&secrets).expect("file"),
        first,
        "nothing changed"
    );

    ok(&with(&["user", "create", "bob", "--password-stdin"]), "b\n");
    assert_eq!(ok(&with(&["user", "list"]), ""), "subject\nalice\nbob\n");
    let listed = ok(&with(&["--format", "json", "user", "list"]), "");
    let names: Vec<String> = listed
        .lines()
        .map(|line| json(line)["subject"].as_str().expect("subject").to_string())
        .collect();
    assert_eq!(names, ["alice", "bob"]);

    let text = ok(
        &with(&["user", "passwd", "alice", "--password-stdin"]),
        "a new pw\n",
    );
    assert_eq!(text, "subject  alice\n");
    let second = std::fs::read(&secrets).expect("file");
    assert_ne!(second, first, "the verifier rotated");
    assert!(
        String::from_utf8_lossy(&second).contains("[subjects.bob]"),
        "bob stays"
    );

    let stderr = fails(
        1,
        &with(&["user", "passwd", "nobody", "--password-stdin"]),
        "x\n",
    );
    assert!(
        stderr.contains("NOT_FOUND: unknown subject `nobody`") && stderr.contains("alice, bob"),
        "names what exists: {stderr}"
    );

    fails(2, &with(&["user", "drop", "alice"]), "");
    let host = temp("host");
    let h = host.to_str().expect("utf8");
    ok(&with(&["--host", h, "database", "create", "pm"]), "");

    let text = ok(
        &with(&["--host", h, "--db", "pm", "user", "drop", "alice"]),
        "",
    );
    assert_eq!(text, "subject  alice\ndropped  true\n");
    assert_eq!(ok(&with(&["user", "list"]), ""), "subject\nbob\n");

    let stderr = fails(2, &argv(&["--secrets", s, "user", "list"]), "");
    assert!(
        stderr.contains("no configuration found") && stderr.contains("latticedb init"),
        "{stderr}"
    );
}

/// T-316 / SPEC-02 §12.15: `drop` is refused `HAS_DEPENDENTS` while the
/// named database holds a grant for the subject, and succeeds after REVOKE.
#[test]
fn drop_is_refused_while_the_subject_holds_a_grant() {
    let _alone = alone();
    let (secrets, _secrets_dir) = temp_file("grants.toml");
    let s = secrets.to_str().expect("utf8");
    let host = temp("host");
    let h = host.to_str().expect("utf8");
    ok(
        &[
            "--profile",
            "dev",
            "--secrets",
            s,
            "user",
            "create",
            "alice",
            "--password-stdin",
        ],
        "pw\n",
    );
    ok(
        &[
            "--host",
            h,
            "--profile",
            "dev",
            "--secrets",
            s,
            "database",
            "create",
            "pm",
        ],
        "",
    );

    let open = || {
        let registry = Host::open(&host).expect("host");
        let config = load_profile("dev").expect("dev");
        registry
            .open_database("pm", kernel_options(&config, monotonic_clock()))
            .expect("open pm")
            .0
    };
    let subject = Subject::trusted("host-test");
    let mut kernel = open();
    let reply = kernel
        .execute(
            0,
            &subject,
            &Command::SchemaTxn {
                ops: vec![
                    SchemaOp::CreateGraph(GraphSchema {
                        key: key("pm"),
                        display_name: "PM".into(),
                        created_at_us: 0,
                    }),
                    SchemaOp::CreateRole(Role {
                        key: key("ops"),
                        scopes: vec![Scope::InvokeAction],
                    }),
                ],
            },
        )
        .expect("schema");
    assert_eq!(reply, Reply::Schema { epoch: 1 });
    kernel
        .execute(
            0,
            &subject,
            &Command::Grant {
                grant: Grant {
                    role: key("ops"),
                    subject: "alice".into(),
                    target: GrantTarget::Graph(key("pm")),
                },
            },
        )
        .expect("grant");
    kernel.close().expect("close");

    let stderr = fails(
        1,
        &[
            "--host",
            h,
            "--profile",
            "dev",
            "--secrets",
            s,
            "--db",
            "pm",
            "user",
            "drop",
            "alice",
        ],
        "",
    );
    assert!(
        stderr.contains("HAS_DEPENDENTS: subject `alice` holds 1 grant(s) in database `pm`")
            && stderr.contains("REVOKE first")
            && stderr.contains("`ops` on graph `pm`"),
        "{stderr}"
    );
    assert!(
        String::from_utf8_lossy(&std::fs::read(&secrets).expect("file"))
            .contains("[subjects.alice]")
    );

    let mut kernel = open();
    kernel
        .execute(
            0,
            &subject,
            &Command::Revoke {
                role: key("ops"),
                subject: "alice".into(),
                target: GrantTarget::Graph(key("pm")),
            },
        )
        .expect("revoke");
    kernel.close().expect("close");
    ok(
        &[
            "--host",
            h,
            "--profile",
            "dev",
            "--secrets",
            s,
            "--db",
            "pm",
            "user",
            "drop",
            "alice",
        ],
        "",
    );
    assert_eq!(
        ok(
            &argv(&["--profile", "dev", "--secrets", s, "user", "list"]),
            ""
        ),
        "",
        "no subject left, no table"
    );
}

/// ARCHITECTURE §12.1: each change is one `security.*` event with the
/// subject and the file — and no output anywhere carries a password or a
/// verifier.
#[test]
fn audit_events_name_the_subject_and_never_a_verifier() {
    let _alone = alone();
    let (secrets, _secrets_dir) = temp_file("audit.toml");
    let s = secrets.to_str().expect("utf8");
    let base = ["--profile", "laptop", "--secrets", s];
    let with = |extra: &[&str]| -> Vec<String> {
        base.iter().chain(extra).map(|s| s.to_string()).collect()
    };
    let events = |stdout: &str, stderr: &str| -> Vec<serde_json::Value> {
        stdout
            .lines()
            .filter(|l| l.starts_with('{'))
            .chain(stderr.lines().filter(|l| l.starts_with('{')))
            .map(json)
            .collect()
    };
    let all = |stdout: &str, stderr: &str| format!("{stdout}\n{stderr}");

    let (code, stdout, stderr) = run(
        &with(&["user", "create", "alice", "--password-stdin"]),
        "s3cret pw\n",
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(
        events(&stdout, &stderr)
            .iter()
            .any(|e| e["event"] == "security.subject_created"
                && e["subject"] == "alice"
                && e["path"] == s),
        "{stderr}"
    );
    {
        let text = all(&stdout, &stderr);
        assert!(
            !text.contains("s3cret") && !text.contains("SCRAM-SHA-256"),
            "{text}"
        );
    }

    let (code, stdout, stderr) = run(
        &with(&["user", "passwd", "alice", "--password-stdin"]),
        "new pw\n",
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(
        events(&stdout, &stderr)
            .iter()
            .any(|e| e["event"] == "security.subject_password_changed"),
        "{stderr}"
    );
    assert!(
        !all(&stdout, &stderr).contains("new pw")
            && !all(&stdout, &stderr).contains("SCRAM-SHA-256"),
        "never a password, never a verifier"
    );

    let host = temp("host");
    let h = host.to_str().expect("utf8");
    ok(
        &[
            "--host",
            h,
            "--profile",
            "laptop",
            "--secrets",
            s,
            "database",
            "create",
            "pm",
        ],
        "",
    );
    let (code, stdout, stderr) = run(
        &with(&["--host", h, "--db", "pm", "user", "drop", "alice"]),
        "",
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(
        events(&stdout, &stderr)
            .iter()
            .any(|e| e["event"] == "security.subject_dropped" && e["subject"] == "alice"),
        "{stderr}"
    );
    assert!(
        !all(&stdout, &stderr).contains("SCRAM-SHA-256"),
        "a drop never echoes what it removed"
    );
}

/// The password is read from the tty or stdin — an argument is a usage error
/// and writes nothing.
#[test]
fn a_password_never_rides_an_argument() {
    let _alone = alone();
    let (secrets, _secrets_dir) = temp_file("args.toml");
    let s = secrets.to_str().expect("utf8");
    let stderr = fails(
        2,
        &[
            "--profile",
            "dev",
            "--secrets",
            s,
            "user",
            "create",
            "bob",
            "--password",
            "hunter2",
        ],
        "",
    );
    assert!(stderr.contains("unknown flag `--password`"), "{stderr}");
    fails(
        2,
        &[
            "--profile",
            "dev",
            "--secrets",
            s,
            "user",
            "create",
            "bob",
            "hunter2",
        ],
        "",
    );
    let stderr = fails(
        2,
        &["--profile", "dev", "--secrets", s, "user", "create"],
        "",
    );
    assert!(stderr.contains("missing subject name"), "{stderr}");
    let stderr = fails(
        2,
        &["--profile", "dev", "--secrets", s, "user", "bogus", "x"],
        "",
    );
    assert!(stderr.contains("unknown user subcommand"), "{stderr}");
    let stderr = fails(
        2,
        &["--profile", "dev", "--secrets", s, "user", "list", "x"],
        "",
    );
    assert!(stderr.contains("unexpected argument"), "{stderr}");
    let stderr = fails(
        2,
        &[
            "--profile",
            "dev",
            "--secrets",
            s,
            "user",
            "create",
            "bob",
            "--password-stdin",
        ],
        "",
    );
    assert!(stderr.contains("needs a password on stdin"), "{stderr}");
    assert!(!secrets.exists(), "no refused command wrote a secrets file");
}

/// A secrets file readable by group or other is refused by name.
#[test]
fn a_secrets_file_readable_by_others_is_refused() {
    let _alone = alone();
    if root() {
        eprintln!("skipped: running as root, file modes do not restrict");
        return;
    }
    let (secrets, _secrets_dir) = temp_file("open.toml");
    let s = secrets.to_str().expect("utf8");
    ok(
        &[
            "--profile",
            "dev",
            "--secrets",
            s,
            "user",
            "create",
            "alice",
            "--password-stdin",
        ],
        "pw\n",
    );
    let mut perms = std::fs::metadata(&secrets).expect("meta").permissions();
    use std::os::unix::fs::PermissionsExt;
    perms.set_mode(0o644);
    std::fs::set_permissions(&secrets, perms).expect("chmod");
    let stderr = fails(
        1,
        &argv(&["--profile", "dev", "--secrets", s, "user", "list"]),
        "",
    );
    assert!(stderr.contains("it must be 0600"), "{stderr}");
    fails(
        1,
        &[
            "--profile",
            "dev",
            "--secrets",
            s,
            "user",
            "create",
            "bob",
            "--password-stdin",
        ],
        "pw\n",
    );
}

/// The kernel's own events ride the same subscriber: a database created with
/// the JSON profile logs `kernel.created` on stderr, never on stdout.
#[test]
fn kernel_events_go_to_stderr_as_json_lines() {
    let _alone = alone();
    let host = temp("host");
    let h = host.to_str().expect("utf8");
    let (code, stdout, stderr) = run(
        &argv(&[
            "--host",
            h,
            "--profile",
            "laptop",
            "--format",
            "json",
            "database",
            "create",
            "pm",
        ]),
        "",
    );
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(json(&stdout)["key"], "pm", "stdout is data only");
    assert!(
        stderr
            .lines()
            .filter(|l| l.starts_with('{'))
            .map(json)
            .any(|e| e["event"] == "kernel.created"),
        "{stderr}"
    );
}

/// SPEC-02 §12.48 (DEC-48): a subject's name is a key (SPEC-01 §2). Every
/// verb that takes a subject's name refuses another one as a usage error,
/// before the secrets file is touched — and `--subject` names a subject too.
#[test]
fn a_subject_s_name_is_a_key() {
    let _alone = alone();
    let (secrets, _secrets_dir) = temp_file("subject-keys.toml");
    let s = secrets.to_str().expect("utf8");
    let with = |extra: &[&str]| -> Vec<String> {
        let mut all: Vec<String> = vec![
            "--profile".into(),
            "dev".into(),
            "--secrets".into(),
            s.into(),
        ];
        all.extend(extra.iter().map(|x| (*x).to_string()));
        all
    };
    for name in [
        "Bad Name",
        "Alice",
        "agent-7",
        "svc.alice",
        "bob@example",
        "7even",
    ] {
        for verb in ["create", "passwd", "drop"] {
            let stderr = fails(2, &with(&["user", verb, name, "--password-stdin"]), "pw\n");
            assert!(
                stderr.contains(&format!("`{name}` is not a valid subject name"))
                    && stderr.contains("a subject's name is a key"),
                "{verb} {name}: {stderr}"
            );
        }
    }
    assert!(!secrets.exists(), "a refused name wrote no file");
    let stderr = fails(
        2,
        &with(&["--db", "pm", "--subject", "Bad Name", "status"]),
        "",
    );
    assert!(
        stderr.contains("`Bad Name` is not a valid subject name"),
        "{stderr}"
    );

    // Keys are subjects: every rule of the grammar, at both ends.
    for name in ["a", "agent_7", "u7", "timer"] {
        let text = ok(&with(&["user", "create", name, "--password-stdin"]), "pw\n");
        assert_eq!(text, format!("subject  {name}\npath     {s}\n"), "{name}");
    }
    assert_eq!(
        ok(&with(&["user", "list"]), ""),
        "subject\na\nagent_7\ntimer\nu7\n"
    );
}
