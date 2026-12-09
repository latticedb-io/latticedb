//! The client mode's door (SPEC-02 §12.43 — DEC-43; TASKS.md T-513): the
//! connection string the tool is given — `--connect`, else `LATTICEDB_URL`
//! — is read before any command is, and a password in it is refused, naming
//! where a password goes instead. The client mode itself arrives with
//! T-516; until then a well-formed string is answered with what it names.

use lattice_client::connect::{self, Connection, Host};
use std::fmt;

/// Where a password goes instead of the command line.
pub const PASSWORD_WAYS: &str =
    "answer the prompt, set LATTICEDB_PASSWORD, or name a password file";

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

/// The connection string the tool was given: the flag, else the variable;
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

/// What the tool says of a well-formed string while the client mode is not
/// in the build yet: the string is taken, and this is what it names.
pub fn pending(connection: &Connection) -> String {
    let mut said = String::new();
    if let Some(user) = &connection.user {
        said.push_str(&format!("user {user}"));
    }
    if let Some(dbname) = &connection.dbname {
        if !said.is_empty() {
            said.push_str(", ");
        }
        said.push_str(&format!("database {dbname}"));
    }
    let host = match &connection.host {
        Host::Layout => "the layout's socket (/run/latticedb/latticedb.sock, else \
             $XDG_RUNTIME_DIR/latticedb/latticedb.sock)"
            .to_string(),
        Host::Socket(path) => format!("the socket {}", path.display()),
        Host::Tcp { host, port } => match port {
            Some(port) => format!("{host}:{port} over TCP"),
            None => format!("{host} over TCP, the port left to the configuration"),
        },
    };
    if said.is_empty() {
        said.push_str(&host);
    } else {
        said.push_str(&format!(" on {host}"));
    }
    if connection.tls != connect::Tls::Disable {
        said.push_str(&format!(", tls {}", connection.tls.name()));
    }
    format!(
        "the client mode is not in this build yet (T-516); the connection string is \
         well-formed and names: {said}"
    )
}
