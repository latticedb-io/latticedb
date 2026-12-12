//! SPEC-02 §12.43 (DEC-43) and T-516 client-mode door checks through the REAL
//! `latticedb-cli` binary: the connection string (`--connect`, else
//! `LATTICEDB_URL`) is read before any command, a password in it is refused and
//! never printed, malformed strings and conflicting mode flags are refused by
//! name, and local-only verbs refuse in client mode naming the Host's files.

use latticedb_tests::evidence;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn scratch(name: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::made(&format!("connect-{name}"))
}

/// The tool with `args`, run in `dir` under `env` alone, through the
/// evidence recorder (TASKS.md T-509).
fn tool_in(env: &[(&str, &str)], dir: &Path, args: &[&str]) -> (i32, String, String) {
    let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
    argv.extend(args.iter().map(|s| (*s).to_string()));
    let Output {
        status,
        stdout,
        stderr,
    } = evidence::output(&argv, |command: &mut Command| {
        command
            .env_clear()
            .envs(env.iter().map(|(k, v)| (*k, *v)))
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
    })
    .expect("the binary spawns");
    (
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

const PASSWORD: &str = "s3cret-hunter2";

/// A password refused: exit 2, the three ways said, the password absent.
fn assert_password_refused(code: i32, out: &str, err: &str) {
    let said = format!("{out}{err}");
    assert_eq!(code, 2, "{said}");
    assert!(
        said.contains("a password in the connection string is refused"),
        "{said}"
    );
    assert!(said.contains("answer the prompt"), "{said}");
    assert!(said.contains("LATTICEDB_PASSWORD"), "{said}");
    assert!(said.contains("password file"), "{said}");
    assert!(!said.contains(PASSWORD), "the password is printed: {said}");
    assert!(out.is_empty(), "stdout: {out}");
}

#[test]
fn the_tool_refuses_a_password_on_its_command_line() {
    let dir = scratch("password");
    // The URL form, in the query.
    let (code, out, err) = tool_in(
        &[],
        &dir,
        &[
            "--connect",
            &format!("latticedb://bob@/demo?password={PASSWORD}"),
            "status",
        ],
    );
    assert_password_refused(code, &out, &err);
    // The keyword form.
    let (code, out, err) = tool_in(
        &[],
        &dir,
        &[
            "--connect",
            &format!("host=/run/latticedb/latticedb.sock user=bob password={PASSWORD} dbname=demo"),
        ],
    );
    assert_password_refused(code, &out, &err);
    // Percent-encoded, as a shell would pass it.
    let (code, out, err) = tool_in(
        &[],
        &dir,
        &[
            "--connect",
            "latticedb://bob@db.example.com/demo?password=s3cret%2Dhunter2&tls=require",
        ],
    );
    assert_password_refused(code, &out, &err);
    // Read before any command: with a command the tool does not have.
    let (code, out, err) = tool_in(
        &[],
        &dir,
        &[
            "--connect",
            &format!("user=bob password={PASSWORD}"),
            "no-such-verb",
        ],
    );
    assert_password_refused(code, &out, &err);
    // And as `--connect=<string>`.
    let (code, out, err) = tool_in(
        &[],
        &dir,
        &[&format!(
            "--connect=user=bob password={PASSWORD} dbname=demo"
        )],
    );
    assert_password_refused(code, &out, &err);
}

#[test]
fn the_variable_is_read_too_and_the_flag_wins() {
    let dir = scratch("variable");
    let (code, out, err) = tool_in(
        &[(
            "LATTICEDB_URL",
            &format!("latticedb://bob@/demo?password={PASSWORD}"),
        )],
        &dir,
        &["status"],
    );
    assert_password_refused(code, &out, &err);
    // The flag names the string; the variable is then not read (and its
    // password does not trigger password-in-string refusal).
    let (code, out, err) = tool_in(
        &[(
            "LATTICEDB_URL",
            &format!("latticedb://bob@/demo?password={PASSWORD}"),
        )],
        &dir,
        &["--connect", "latticedb://alice@/demo", "status"],
    );
    assert_eq!(code, 2, "{out}{err}");
    assert!(
        err.contains("no password available") && err.contains("LATTICEDB_PASSWORD"),
        "{err}"
    );
    assert!(
        !format!("{out}{err}").contains(PASSWORD),
        "the variable was read"
    );
    // An empty variable names no string: the tool works exactly as without
    // it, on a command that reads neither the flag nor the variable.
    let plain = tool_in(
        &[],
        &dir,
        &["--dir", "/nonexistent/latticedb-t513", "database", "list"],
    );
    let empty = tool_in(
        &[("LATTICEDB_URL", "")],
        &dir,
        &["--dir", "/nonexistent/latticedb-t513", "database", "list"],
    );
    assert_eq!(plain, empty);
    assert!(
        !format!("{}{}", plain.1, plain.2).contains("connection string"),
        "{plain:?}"
    );
}

#[test]
fn mode_exclusivity_local_only_verbs_and_missing_inputs_are_refused_by_name() {
    let dir = scratch("guards");
    let conn = "host=/tmp/no-such-latticedb.sock dbname=demo";

    // Mixing embedded flags with --connect is a usage error naming the flag.
    for (flag, val) in [
        ("--dir", "/tmp/x"),
        ("--host", "/tmp/x"),
        ("--profile", "dev"),
        ("--config", "/tmp/c.toml"),
        ("--secrets", "/tmp/s.toml"),
        ("--subject", "alice"),
    ] {
        let (code, out, err) = tool_in(&[], &dir, &["--connect", conn, flag, val, "status"]);
        assert_eq!(code, 2, "{flag}: {out}{err}");
        assert!(out.is_empty(), "{flag}: {out}");
        assert!(err.contains(flag.trim_start_matches("--")), "{flag}: {err}");
    }

    // --password-file without --connect is a usage error.
    let (code, out, err) = tool_in(
        &[],
        &dir,
        &["--password-file", "/tmp/pw", "--dir", "/tmp/x", "status"],
    );
    assert_eq!(code, 2, "{out}{err}");
    assert!(err.contains("--password-file"), "{err}");

    // Conflicting --db and dbname in the connection string.
    let (code, out, err) = tool_in(&[], &dir, &["--connect", conn, "--db", "other", "status"]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(err.contains("demo") && err.contains("other"), "{err}");

    // Local-only verbs refuse cleanly in client mode without opening a socket.
    for args in [
        &["--connect", conn, "verify"][..],
        &["--connect", conn, "user", "list"][..],
        &["--connect", conn, "audit", "verify", "/tmp/x"][..],
        &[
            "--connect",
            conn,
            "database",
            "export",
            "demo",
            "--to",
            "/tmp/x",
        ][..],
        &[
            "--connect",
            conn,
            "database",
            "import",
            "demo",
            "--from",
            "/tmp/x",
        ][..],
        &[
            "--connect",
            conn,
            "database",
            "rebuild-from-snapshot",
            "demo",
            "--yes",
        ][..],
    ] {
        let (code, out, err) = tool_in(&[], &dir, args);
        assert_eq!(code, 2, "{args:?}: {out}{err}");
        assert!(out.is_empty(), "{args:?}: {out}");
        assert!(
            err.contains("not a client-mode command") || err.contains("not client-mode commands"),
            "{args:?}: {err}"
        );
    }

    // Missing database, missing credentials on TCP, password without user,
    // missing password file, no command.
    let (code, _, err) = tool_in(&[], &dir, &["--connect", "latticedb://", "status"]);
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("names no database") && err.contains("--db <key>"),
        "{err}"
    );

    let (code, _, err) = tool_in(
        &[],
        &dir,
        &[
            "--connect",
            "host=db.example.com port=5432 dbname=demo tls=require",
            "status",
        ],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("TCP connection requires credentials"), "{err}");

    let (code, _, err) = tool_in(
        &[("LATTICEDB_PASSWORD", "pw")],
        &dir,
        &["--connect", conn, "status"],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("password was given without a user"), "{err}");

    let (code, _, err) = tool_in(
        &[],
        &dir,
        &[
            "--connect",
            "host=/tmp/x.sock dbname=demo user=alice",
            "--password-file",
            "/nonexistent/pw.txt",
            "status",
        ],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("cannot read password file"), "{err}");

    let (code, _, err) = tool_in(&[], &dir, &["--connect", conn]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("no command"), "{err}");
}

#[test]
fn a_string_that_does_not_parse_is_refused_by_name() {
    let dir = scratch("malformed");
    for (text, word) in [
        ("postgres://bob@host/demo", "unknown scheme `postgres`"),
        ("host=db.example.com tls=prefer", "`prefer` is no TLS state"),
        ("host=db.example.com", "a TCP host names no TLS state"),
        ("latticedb:///demo?foo=1", "unknown key `foo`"),
        ("latticedb://db.example.com:0/demo", "0 names no port"),
    ] {
        let (code, out, err) = tool_in(&[], &dir, &["--connect", text, "status"]);
        assert_eq!(code, 2, "{text}: {out}{err}");
        assert!(out.is_empty(), "{text}: {out}");
        assert!(
            err.contains("the connection string is refused"),
            "{text}: {err}"
        );
        assert!(err.contains(word), "{text}: {err} does not say `{word}`");
    }
    // The flag needs a value.
    let (code, out, err) = tool_in(&[], &dir, &["--connect", "--format", "json", "status"]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(err.contains("flag `--connect` needs a value"), "{err}");
}

#[test]
fn the_help_text_states_the_string_and_the_rule() {
    let dir = scratch("help");
    let (code, out, err) = tool_in(&[], &dir, &["--help"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("--connect"), "{out}");
    assert!(out.contains("--password-file"), "{out}");
    assert!(
        out.contains("latticedb://[user@][host][:port][/database][?key=value…]"),
        "{out}"
    );
    assert!(out.contains("LATTICEDB_URL"), "{out}");
    assert!(
        out.contains("A password\n                        in the string is refused"),
        "{out}"
    );
    // T-512 (3): end-user `--help` cites no internal document numbers.
    for internal in ["SPEC-0", "ARCHITECTURE", "DEC-", "TASKS.md", "BACKLOG"] {
        assert!(
            !out.contains(internal),
            "`--help` must not cite internal reference `{internal}`:\n{out}"
        );
    }
}
