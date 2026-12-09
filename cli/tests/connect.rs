//! SPEC-02 §12.43 (DEC-43) through the REAL tool: the connection string the
//! tool is given (`--connect`, else `LATTICEDB_URL`) is read before any
//! command, and a password in it is refused — the password itself never
//! appears in what the tool prints — with the three places it goes instead.
//! A string that does not parse is refused by name; a well-formed string is
//! answered with what it names while the client mode is not in the build.

use latticedb_tests::evidence;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "latticedb-connect-{name}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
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
    // The URL form, in the userinfo.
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
    std::fs::remove_dir_all(&dir).expect("cleanup");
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
    // The flag names the string; the variable is then not read.
    let (code, out, err) = tool_in(
        &[(
            "LATTICEDB_URL",
            &format!("latticedb://bob@/demo?password={PASSWORD}"),
        )],
        &dir,
        &["--connect", "latticedb://alice@/demo", "status"],
    );
    assert_eq!(code, 2, "{out}{err}");
    assert!(err.contains("user alice"), "{err}");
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
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn a_well_formed_string_is_answered_with_what_it_names() {
    let dir = scratch("pending");
    let (code, out, err) = tool_in(&[], &dir, &["--connect", "latticedb://bob@/demo"]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(out.is_empty(), "{out}");
    assert!(
        err.contains("the client mode is not in this build yet"),
        "{err}"
    );
    assert!(err.contains("user bob"), "{err}");
    assert!(err.contains("database demo"), "{err}");
    assert!(err.contains("the layout's socket"), "{err}");
    assert!(err.contains("/run/latticedb/latticedb.sock"), "{err}");
    // A TCP host: the port the string named, the state it settled.
    let (code, out, err) = tool_in(
        &[],
        &dir,
        &[
            "--connect",
            "latticedb://db.example.com:5432/demo?tls=verify_ca&tls_ca=/etc/ca.pem",
        ],
    );
    assert_eq!(code, 2, "{out}{err}");
    assert!(
        err.contains("database demo on db.example.com:5432 over TCP"),
        "{err}"
    );
    assert!(err.contains("tls verify_ca"), "{err}");
    // A TCP host with no `tls` said: refused by name — there is no default.
    let (code, out, err) = tool_in(&[], &dir, &["--connect", "host=db.example.com"]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(err.contains("a TCP host names no TLS state"), "{err}");
    assert!(err.contains("verify_full"), "{err}");
    // No port named: none is invented.
    let (code, out, err) = tool_in(&[], &dir, &["--connect", "host=db.example.com tls=require"]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(
        err.contains("db.example.com over TCP, the port left to the configuration"),
        "{err}"
    );
    assert!(err.contains("tls require"), "{err}");
    // A socket by its path.
    let (code, out, err) = tool_in(&[], &dir, &["--connect", "host=/tmp/other.sock"]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(err.contains("the socket /tmp/other.sock"), "{err}");
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn a_string_that_does_not_parse_is_refused_by_name() {
    let dir = scratch("malformed");
    for (text, word) in [
        ("postgres://bob@host/demo", "unknown scheme `postgres`"),
        ("host=db.example.com tls=prefer", "`prefer` is no TLS state"),
        ("latticedb:///demo?foo=1", "unknown key `foo`"),
        ("latticedb://db.example.com:0/demo", "0 names no port"),
        ("latticedb://", ""),
    ] {
        let (code, out, err) = tool_in(&[], &dir, &["--connect", text, "status"]);
        assert_eq!(code, 2, "{text}: {out}{err}");
        assert!(out.is_empty(), "{text}: {out}");
        if text == "latticedb://" {
            assert!(
                err.contains("the client mode is not in this build yet"),
                "{text}: {err}"
            );
        } else {
            assert!(
                err.contains("the connection string is refused"),
                "{text}: {err}"
            );
            assert!(err.contains(word), "{text}: {err} does not say `{word}`");
        }
    }
    // The flag needs a value.
    let (code, out, err) = tool_in(&[], &dir, &["--connect", "--format", "json", "status"]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(err.contains("flag `--connect` needs a value"), "{err}");
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn the_help_text_states_the_string_and_the_rule() {
    let dir = scratch("help");
    let (code, out, err) = tool_in(&[], &dir, &["--help"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("--connect"), "{out}");
    assert!(
        out.contains("latticedb://[user@][host][:port][/database][?key=value…]"),
        "{out}"
    );
    assert!(out.contains("LATTICEDB_URL"), "{out}");
    assert!(
        out.contains("A password\n                        in the string is refused"),
        "{out}"
    );
    std::fs::remove_dir_all(&dir).expect("cleanup");
}
