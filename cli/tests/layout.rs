//! SPEC-02 §12.49 (DEC-49) through the REAL tool: the data is found through
//! the configuration — `--config <file>` names a data directory by
//! `host.data_dir`; `--dir <dir>` takes the portable configuration beside
//! the data; `LATTICEDB_CONFIG` names the file; one rule for relative paths
//! holds from any working directory; the tool says which it took.

use latticedb::config::HostConfig;
use latticedb::config::profiles::load_profile;
use latticedb::host::Host;
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use latticedb_tests::alone::alone;
use latticedb_tests::evidence;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "latticedb-layout-{name}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// The tool with `args` (the binary's name is the tool's), run in `dir`
/// under `env`, through the evidence recorder (TASKS.md T-509).
fn tool_in(
    env: &[(String, String)],
    dir: &Path,
    args: &[&str],
    stdin: &str,
) -> (i32, String, String) {
    let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
    argv.extend(args.iter().map(|s| (*s).to_string()));
    let Output {
        status,
        stdout,
        stderr,
    } = evidence::output(&argv, |command| {
        command
            .env_clear()
            .envs(env.iter().cloned())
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
    (
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

/// A portable layout made by hand (the tool's package cannot run `init`):
/// a data directory with a database, and `config.toml` beside it naming
/// the data (`host.data_dir = "."`), the files beside it, the socket
/// outside the data tree.
fn portable(name: &str) -> (PathBuf, HostConfig) {
    let root = scratch(name);
    let data = root.join("data");
    make_portable(&data)
}

fn make_portable(data: &Path) -> (PathBuf, HostConfig) {
    let root = data.parent().expect("the parent").to_path_buf();
    std::fs::create_dir_all(data).expect("the data directory");
    let mut config: HostConfig = load_profile("dev").expect("the dev profile");
    config.host.data_dir = ".".into();
    config.network.listen_uds = root.join("run/latticedb.sock").display().to_string();
    config.auth.policy_table_path = "policies.toml".into();
    config.auth.verifier_path = "secrets.toml".into();
    config.auth.identity_map_path = "identity.toml".into();
    let mut host = Host::open(data).expect("a Host");
    host.create_database("demo", &kernel_options(&config, monotonic_clock()))
        .expect("the database");
    std::fs::write(
        data.join("config.toml"),
        config.to_toml().expect("the file"),
    )
    .expect("the configuration beside the data");
    (data.to_path_buf(), config)
}

/// An environment with nothing of the developer's own: no variable naming
/// a configuration, and the XDG bases in a scratch directory.
fn clean(name: &str) -> Vec<(String, String)> {
    let base = scratch(name);
    vec![
        ("NO_COLOR".into(), "1".into()),
        (
            "XDG_CONFIG_HOME".into(),
            base.join("config").display().to_string(),
        ),
        ("HOME".into(), base.display().to_string()),
    ]
}

/// `--dir` alone takes the portable configuration beside the data, from any
/// working directory; the relative paths in it are relative to the file.
#[test]
fn the_dir_flag_takes_the_configuration_beside_the_data() {
    let _alone = alone();
    let (data, _) = portable("dir-flag");
    let elsewhere = scratch("elsewhere");
    let env = clean("dir-env");
    let (code, out, err) = tool_in(
        &env,
        &elsewhere,
        &[
            "--dir",
            data.to_str().expect("utf8"),
            "--db",
            "demo",
            "status",
        ],
        "",
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("last_lsn"), "{out}");
    assert!(
        err.contains("host.config")
            && err.contains("beside the data")
            && err.contains(&format!("data={}", data.display())),
        "the tool says which configuration it took, and where the data is:\n{err}"
    );
    // A second subject lands in the data directory the configuration
    // names — never beside the working directory.
    let (code, out, err) = tool_in(
        &env,
        &elsewhere,
        &[
            "--dir",
            data.to_str().expect("utf8"),
            "user",
            "create",
            "bob",
            "--password-stdin",
        ],
        "bob's password\n",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        format!(
            "subject  bob\npath     {}\n",
            data.join("secrets.toml").display()
        )
    );
    assert!(
        data.join("secrets.toml").is_file(),
        "relative to the file: beside the data"
    );
    assert_eq!(
        std::fs::read_dir(&elsewhere)
            .expect("the working directory")
            .count(),
        0,
        "nothing was written beside the working directory"
    );
}

/// `--config <file>` names the data by `host.data_dir`; `LATTICEDB_CONFIG`
/// names the file; a relative `host.data_dir` is relative to the file.
#[test]
fn the_configuration_names_the_data_and_the_variable_names_the_file() {
    let _alone = alone();
    let elsewhere = scratch("config-flag");
    let (data, mut config) = make_portable(&elsewhere.join("var/lib/latticedb"));
    let config_dir = elsewhere.join("etc/latticedb");
    std::fs::create_dir_all(&config_dir).expect("the configuration directory");
    std::fs::remove_file(data.join("config.toml")).expect("the configuration moves");
    config.host.data_dir = "../../var/lib/latticedb".into();
    let file = config_dir.join("config.toml");
    std::fs::write(&file, config.to_toml().expect("the file")).expect("the file");

    let env = clean("config-env");
    let dir = elsewhere.join("cwd");
    std::fs::create_dir_all(&dir).expect("a working directory");
    let args = ["--db", "demo", "status"];
    // Global flags come before the command.
    let with_flag = [
        "--config",
        file.to_str().expect("utf8"),
        "--db",
        "demo",
        "status",
    ];
    let (code, out, err) = tool_in(&env, &dir, &with_flag, "");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("last_lsn"), "{out}");
    assert!(
        err.contains(&format!("source=--config {}", file.display())),
        "{err}"
    );

    let env_var: Vec<(String, String)> = env
        .iter()
        .cloned()
        .chain([("LATTICEDB_CONFIG".into(), file.display().to_string())])
        .collect();
    let (code, out, err) = tool_in(&env_var, &dir, &args, "");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("last_lsn"), "{out}");
    assert!(
        err.contains(&format!("source=LATTICEDB_CONFIG={}", file.display())),
        "{err}"
    );

    // `--dir` overrides what the file names, and is said to.
    let other = scratch("other-data");
    std::fs::create_dir_all(&other).expect("another directory");
    let (code, _, err) = tool_in(
        &env,
        &dir,
        &[
            "--config",
            file.to_str().expect("utf8"),
            "--dir",
            other.to_str().expect("utf8"),
            "--db",
            "demo",
            "status",
        ],
        "",
    );
    assert_eq!(code, 1, "the other directory holds no such database: {err}");
    assert!(
        err.contains(&format!("data={}", other.display())) && err.contains("data_from=\"--dir\""),
        "{err}"
    );
}

/// With no flag and no variable the search order finds nothing here, and
/// every place tried is named with the way out; `--profile` and `--config`
/// are alternatives; `--dir` and `--host` are one flag.
#[test]
fn nothing_found_names_every_place_and_the_flags_are_strict() {
    let _alone = alone();
    let env = clean("none");
    let dir = scratch("none-cwd");
    let (code, out, err) = tool_in(&env, &dir, &["--db", "demo", "status"], "");
    assert_eq!(code, 2, "a usage error: {err}");
    assert!(out.is_empty());
    assert!(
        err.contains("no configuration found")
            && err.contains("LATTICEDB_CONFIG (not set)")
            && err.contains("/etc/latticedb/config.toml")
            && err.contains("latticedb/config.toml")
            && err.contains("latticedb init"),
        "{err}"
    );
    let (code, _, err) = tool_in(
        &env,
        &dir,
        &[
            "--profile",
            "dev",
            "--config",
            "x.toml",
            "--db",
            "demo",
            "status",
        ],
        "",
    );
    assert_eq!(code, 2);
    assert!(err.contains("alternatives, not a pair"), "{err}");
    let (code, _, err) = tool_in(
        &env,
        &dir,
        &["--dir", "/a", "--host", "/b", "--db", "demo", "status"],
        "",
    );
    assert_eq!(code, 2);
    assert!(err.contains("--dir and --host are one flag"), "{err}");
}

/// `--help` says the layout: the flag, the search order, the one rule.
#[test]
fn the_help_says_the_layout() {
    let _alone = alone();
    let env = clean("help");
    let (code, out, err) = tool_in(&env, Path::new("/"), &["--help"], "");
    assert_eq!(code, 0, "{err}");
    for phrase in [
        "--dir <dir>",
        "--host is its older name",
        "host.data_dir",
        "LATTICEDB_CONFIG",
        "/etc/latticedb/config.toml",
        "A relative path in a config file is relative",
        "`--user` (under ~/.config",
    ] {
        assert!(out.contains(phrase), "`{phrase}` is not in --help:\n{out}");
    }
}
