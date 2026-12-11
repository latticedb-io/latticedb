//! The client mode's door (SPEC-02 §12.43 — DEC-43; TASKS.md T-513, T-516):
//! reads `--connect` or `LATTICEDB_URL`, refuses a password in the string,
//! resolves credentials from `--password-file` / `LATTICEDB_PASSWORD_FILE` /
//! `LATTICEDB_PASSWORD` / tty prompt / client cert / UDS peer credentials,
//! and opens a `lattice_client::Session`.

use crate::app::CliError;
use lattice_client::connect::{self, Connection, Host};
use lattice_client::{ClientError, Credentials, Options, Session, Stream};
use lattice_wire::handshake::Capabilities;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where a password goes instead of the command line.
pub const PASSWORD_WAYS: &str = "answer the prompt, set LATTICEDB_PASSWORD, or name a password file (--password-file / LATTICEDB_PASSWORD_FILE)";

/// Default per-call I/O budget when `connect_timeout_ms` is omitted in the
/// connection string.
const DEFAULT_CLIENT_BUDGET: Duration = Duration::from_secs(30);

/// Default client frame size offer; the host clamps it to its own
/// `network.max_frame_bytes` during PARAMS (WPT-10.1).
const CLIENT_MAX_FRAME: u64 = 16 * 1024 * 1024;

/// Why the tool takes no step on the connection string it was given.
#[derive(Debug)]
pub enum Refusal {
    /// The string carries a password.
    Password,
    /// The string does not parse.
    Malformed(connect::ConnectError),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password => write!(
                f,
                "a password in the connection string is refused on the command line — it \
                 would stay in the shell's history and in the process list; {PASSWORD_WAYS}"
            ),
            Self::Malformed(e) => write!(f, "the connection string is refused: {e}"),
        }
    }
}

impl std::error::Error for Refusal {}

/// The connection string the tool was given: the flag, else `LATTICEDB_URL`;
/// `None` when neither names one.
pub fn given(flag: Option<&str>) -> Option<String> {
    match flag {
        Some(text) => Some(text.to_string()),
        None => std::env::var("LATTICEDB_URL")
            .ok()
            .filter(|text| !text.trim().is_empty()),
    }
}

/// Read the string: a password, or a string that does not parse, is
/// refused by name.
pub fn read(text: &str) -> Result<Connection, Refusal> {
    let connection = connect::parse(text).map_err(Refusal::Malformed)?;
    if connection.password.is_some() {
        return Err(Refusal::Password);
    }
    Ok(connection)
}

/// Resolved client-mode connection settings.
#[derive(Debug, Clone)]
pub struct ClientTarget {
    pub connection: Connection,
    pub password_file: Option<PathBuf>,
}

/// Map a [`ClientError`] into [`CliError`]: server refusals stay `Refused`
/// (exit 1, identical `CODE: hint — detail`), config problems are `Usage`
/// (exit 2), and transport/protocol errors are `Internal` (exit 3).
pub fn client_error(err: ClientError) -> CliError {
    match err {
        ClientError::Refused { code, hint, detail } => {
            CliError::Refused(lattice_tx::KernelError::new(code, hint, detail))
        }
        ClientError::Config(msg) => CliError::Usage(msg),
        other => CliError::Internal(other.to_string()),
    }
}

/// Resolve the password file path: `--password-file` wins over
/// `LATTICEDB_PASSWORD_FILE`.
fn password_file_path(flag: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = flag {
        return Some(p.to_path_buf());
    }
    std::env::var("LATTICEDB_PASSWORD_FILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
}

/// Read a password from `--password-file` / `LATTICEDB_PASSWORD_FILE`,
/// `LATTICEDB_PASSWORD`, or a single tty prompt.
fn resolve_password(flag: Option<&Path>) -> Result<String, CliError> {
    if let Some(path) = password_file_path(flag) {
        let text = std::fs::read_to_string(&path).map_err(|e| {
            CliError::Usage(format!(
                "cannot read password file `{}`: {e}",
                path.display()
            ))
        })?;
        return Ok(text.trim_end_matches(['\n', '\r']).to_string());
    }
    if let Ok(pw) = std::env::var("LATTICEDB_PASSWORD") {
        return Ok(pw);
    }
    latticedb::password::prompt_once("password: ").map_err(|e| match e {
        latticedb::password::PasswordError::Refused(_) => CliError::Usage(format!(
            "no password available for SCRAM authentication (no tty); {PASSWORD_WAYS}"
        )),
        latticedb::password::PasswordError::Failed(msg) => CliError::Internal(msg),
    })
}

/// The layout's two sockets (DEC-49 D8): the system's and the user's.
fn layout_sockets() -> Result<(PathBuf, PathBuf), CliError> {
    let system = std::env::var("LATTICEDB_SYSTEM_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/run/latticedb"));
    let user = latticedb::layout::Layout::User
        .runtime()
        .map(|(socket, _)| socket)
        .map_err(|e| CliError::Usage(e.to_string()))?;
    Ok((system.join(latticedb::layout::SOCKET_FILE), user))
}

/// Open a wire session from the resolved [`ClientTarget`].
pub fn open(target: &ClientTarget) -> Result<Session<Stream>, CliError> {
    let conn = &target.connection;
    if conn.dbname.is_none() {
        return Err(CliError::Usage(
            "the connection names no database — add `/<dbname>` or `dbname=<key>` to the \
             connection string, or pass --db <key>"
                .into(),
        ));
    }
    let budget = conn
        .connect_timeout_ms
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_CLIENT_BUDGET);
    let options = Options {
        capabilities: Capabilities::PIPELINE | Capabilities::WATCH | Capabilities::ARROW,
        client_max_frame: CLIENT_MAX_FRAME,
        budget,
        resume: None,
        // DEC-49 D8: a string that names no host means the layout's socket.
        layout_sockets: Some(layout_sockets()?),
    };

    let has_password_source = password_file_path(target.password_file.as_deref()).is_some()
        || std::env::var_os("LATTICEDB_PASSWORD").is_some();

    if let Some(user) = &conn.user {
        let password = resolve_password(target.password_file.as_deref())?;
        let creds = Credentials::Password {
            username: user.as_str(),
            password: password.as_str(),
            binding: None,
        };
        return lattice_client::open(conn, &creds, &options).map_err(client_error);
    }

    if has_password_source {
        return Err(CliError::Usage(
            "a password was given without a user — include `user=<name>` or `latticedb://<user>@…` \
             in the connection string"
                .into(),
        ));
    }

    if conn.tls_cert.is_some() {
        return lattice_client::open(conn, &Credentials::Certificate, &options)
            .map_err(client_error);
    }

    match &conn.host {
        Host::Layout | Host::Socket(_) => {
            lattice_client::open(conn, &Credentials::Peer, &options).map_err(client_error)
        }
        Host::Tcp { .. } => Err(CliError::Usage(
            "a TCP connection requires credentials: name `user=<name>` for SCRAM (with \
             LATTICEDB_PASSWORD, --password-file, or a tty prompt) or `tls_cert` + `tls_key` \
             for client-certificate authentication"
                .into(),
        )),
    }
}
