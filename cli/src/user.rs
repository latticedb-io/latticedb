//! `user create|passwd|drop|list` (SPEC-02 §12.15): the host operator's
//! subjects — SCRAM verifiers in the secrets file. Out of band by design:
//! never over the data plane, never on the admin plane.
//!
//! - The password comes from the tty (twice, for `create`) or from stdin
//!   with `--password-stdin`; never from an argument.
//! - Every change is one `security.*` event — the subject and the file,
//!   never a verifier.
//! - `drop` names the database whose grants are checked and is refused
//!   `HAS_DEPENDENTS` while the subject holds one.

use crate::app::{CliError, Global};
use lattice_tx::{KernelError, codes};
use lattice_wire::secrets::{SecretsError, SecretsFile, random_salt};
use latticedb::host::Host;
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use latticedb_cli::args::Args;
use latticedb_cli::output::{Dual, Out};
use serde_json::Value;
use std::path::{Path, PathBuf};

const SUBS: &str = "user takes: create <name> | passwd <name> | drop <name> --db <key> | list";

impl From<SecretsError> for CliError {
    fn from(e: SecretsError) -> Self {
        Self::Secrets(Box::new(e))
    }
}

pub fn run(global: &Global, words: &[String], out: &mut Out) -> Result<(), CliError> {
    let Some((sub, rest)) = words.split_first() else {
        return Err(CliError::Usage(SUBS.into()));
    };
    // Every `user` command is audited: the config is loaded first, which
    // installs the log subscriber its events go to.
    global.config()?;
    let args = Args::parse(rest, &[], &["password-stdin"]).map_err(arg)?;
    match sub.as_str() {
        "list" => {
            args.no_positionals().map_err(arg)?;
            list(global, out)
        }
        "create" | "passwd" | "drop" => {
            let name = args
                .one_positional("subject name")
                .map_err(arg)?
                .to_string();
            match sub.as_str() {
                "create" => create(global, &name, args.has("password-stdin"), out),
                "passwd" => passwd(global, &name, args.has("password-stdin"), out),
                _ => drop(global, &name, out),
            }
        }
        other => Err(CliError::Usage(format!(
            "unknown user subcommand `{other}`; {SUBS}"
        ))),
    }
}

fn arg(e: latticedb_cli::args::ArgError) -> CliError {
    CliError::Usage(e.to_string())
}

/// The secrets file: `--secrets`, else the config's `auth.verifier_path`.
fn secrets_path(global: &Global) -> Result<PathBuf, CliError> {
    match global.secrets() {
        Some(path) => Ok(path),
        None => Ok(PathBuf::from(global.config()?.auth.verifier_path)),
    }
}

fn refused(code: u16, hint: String, detail: String) -> CliError {
    CliError::Refused(KernelError::new(code, hint, detail))
}

fn audit(event: &str, subject: &str, path: &Path) {
    tracing::info!(
        target: "latticedb::security",
        event,
        subject,
        path = %path.display()
    );
}

/// One password: from stdin with `--password-stdin`, else typed twice on
/// the tty. Nothing is written when they differ.
fn new_password(stdin: bool) -> Result<String, CliError> {
    if stdin {
        return read_password_stdin();
    }
    let first = read_password_tty("password: ")?;
    let again = read_password_tty("again: ")?;
    if first != again {
        return Err(CliError::Usage("the two passwords differ".into()));
    }
    Ok(first)
}

fn create(global: &Global, name: &str, stdin: bool, out: &mut Out) -> Result<(), CliError> {
    let path = secrets_path(global)?;
    let mut file = SecretsFile::load(&path)?;
    if file.contains(name) {
        return Err(refused(
            codes::ALREADY_EXISTS,
            format!("subject `{name}` already exists"),
            String::new(),
        ));
    }
    let password = new_password(stdin)?;
    file.set_password(name, &password, &random_salt()?)?;
    file.save(&path)?;
    audit("security.subject_created", name, &path);
    out.record(&[
        ("subject", Value::from(name)),
        ("path", Value::from(path.display().to_string())),
    ]);
    Ok(())
}

fn passwd(global: &Global, name: &str, stdin: bool, out: &mut Out) -> Result<(), CliError> {
    let path = secrets_path(global)?;
    let mut file = SecretsFile::load(&path)?;
    if !file.contains(name) {
        return Err(refused(
            codes::NOT_FOUND,
            format!("unknown subject `{name}`"),
            format!("subjects: {}", subjects_list(&file)),
        ));
    }
    let password = new_password(stdin)?;
    file.set_password(name, &password, &random_salt()?)?;
    file.save(&path)?;
    audit("security.subject_password_changed", name, &path);
    out.record(&[("subject", Value::from(name))]);
    Ok(())
}

fn subjects_list(file: &SecretsFile) -> String {
    let names = file.names();
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    }
}

/// `DROP` refuses while the named database holds a grant for the subject:
/// the per-database check PostgreSQL makes. REVOKE first.
fn drop(global: &Global, name: &str, out: &mut Out) -> Result<(), CliError> {
    let Some(database) = global.database() else {
        return Err(CliError::Usage(
            "user drop needs --db <key>: the database whose grants are checked".into(),
        ));
    };
    let path = secrets_path(global)?;
    let config = global.config()?;
    let host = Host::open(global.host()?)?;
    let (kernel, _) = host.open_database(database, kernel_options(&config, monotonic_clock()))?;
    let grants: Vec<String> = kernel
        .state()
        .catalog()
        .grants
        .iter()
        .filter(|grant| grant.subject == name)
        .map(|grant| {
            let target = match &grant.target {
                lattice_schema::entities::GrantTarget::Database => String::from("the database"),
                lattice_schema::entities::GrantTarget::Graph(key) => format!("graph `{key}`"),
                lattice_schema::entities::GrantTarget::Node(node) => format!("node {}", node.0),
            };
            format!("`{}` on {target}", grant.role)
        })
        .collect();
    kernel.close()?;
    if !grants.is_empty() {
        return Err(refused(
            codes::HAS_DEPENDENTS,
            format!(
                "subject `{name}` holds {} grant(s) in database `{database}` — REVOKE first",
                grants.len()
            ),
            grants.join("; "),
        ));
    }
    let mut file = SecretsFile::load(&path)?;
    if !file.remove(name) {
        return Err(refused(
            codes::NOT_FOUND,
            format!("unknown subject `{name}`"),
            format!("subjects: {}", subjects_list(&file)),
        ));
    }
    file.save(&path)?;
    audit("security.subject_dropped", name, &path);
    out.record(&[
        ("subject", Value::from(name)),
        ("dropped", Value::Bool(true)),
    ]);
    Ok(())
}

fn list(global: &Global, out: &mut Out) -> Result<(), CliError> {
    let file = SecretsFile::load(&secrets_path(global)?)?;
    let rows: Vec<Vec<Dual>> = file
        .names()
        .into_iter()
        .map(|name| vec![Value::from(name).into()])
        .collect();
    out.table(&["subject"], &rows);
    Ok(())
}

fn read_password_stdin() -> Result<String, CliError> {
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line)?;
    if read == 0 {
        return Err(CliError::Usage(
            "--password-stdin needs a password on stdin".into(),
        ));
    }
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

/// Read a password from the tty with echo off, then restore the terminal —
/// whatever happens to the read.
#[cfg(unix)]
fn read_password_tty(prompt: &str) -> Result<String, CliError> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::fd::AsRawFd;
    let mut tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|e| {
            CliError::Usage(format!(
                "no tty for a password prompt ({e}); use --password-stdin"
            ))
        })?;
    let fd = tty.as_raw_fd();
    // SAFETY: `fd` is an open terminal's descriptor and `term` is a
    // zero-initialized `termios` of the size `tcgetattr` expects.
    let mut term: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { libc::tcgetattr(fd, &mut term) } != 0 {
        return Err(CliError::Usage(
            "cannot read the terminal mode; use --password-stdin".into(),
        ));
    }
    let mut quiet = term;
    quiet.c_lflag &= !libc::ECHO;
    // SAFETY: as above; `quiet` is `term` with ECHO cleared.
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) } != 0 {
        return Err(CliError::Usage(
            "cannot turn echo off; use --password-stdin".into(),
        ));
    }
    tty.write_all(prompt.as_bytes())?;
    tty.flush()?;
    let mut line = String::new();
    let read = BufReader::new(&mut tty).read_line(&mut line);
    // SAFETY: restoring the mode that was read from this same descriptor.
    let restored = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &term) } == 0;
    let _ = tty.write_all(b"\n");
    let read = read?;
    if !restored {
        return Err(CliError::Internal(
            "the terminal's echo could not be restored".into(),
        ));
    }
    if read == 0 {
        return Err(CliError::Usage("no password was given".into()));
    }
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

#[cfg(not(unix))]
fn read_password_tty(_prompt: &str) -> Result<String, CliError> {
    Err(CliError::Usage(
        "a password prompt needs a unix tty here; use --password-stdin".into(),
    ))
}
