//! The secrets file (SPEC-02 §12.15): host-managed SCRAM verifiers, one
//! table per subject, TOML, file mode 0600.
//!
//! ```toml
//! [subjects.alice]
//! scram_sha_256 = "SCRAM-SHA-256$4096:<salt b64>$<StoredKey b64>:<ServerKey b64>"
//! ```
//!
//! Laws:
//! - ONE parser and ONE writer: the listener loads exactly what the CLI writes.
//! - The verifier string is the one PostgreSQL and libpq exchange (RFC 5802
//!   §9 StoredKey / ServerKey; RFC 7677's fixed 4096 iterations — any other
//!   count is refused).
//! - Nothing here prints or logs a verifier. An error names the subject and
//!   the field, never the bytes.
//! - The file is replaced by write → fsync → atomic rename at mode 0600; a
//!   file readable by group or other is refused at load.
//! - A subject's name is a key (SPEC-02 §12.48, DEC-48): the SPEC-01 §2
//!   grammar, checked here where the name is written and where the file is
//!   read — so a table name never needs TOML's quoting and a SCRAM `n=`
//!   never needs RFC 5802's escaping.

use crate::crypto::{base64_decode_lenient, base64_encode};
use crate::scram::{DEFAULT_ITERATIONS, ScramVerifier};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const SCHEME: &str = "SCRAM-SHA-256";
/// RFC 7677 / PostgreSQL: 16 bytes.
const SALT_LEN: usize = 16;
/// A key is a SHA-256 output.
const KEY_LEN: usize = 32;
#[cfg(unix)]
const PRIVATE_MODE: u32 = 0o600;
const HEADER: &str = "# LatticeDB secrets (SPEC-02 §12.15): SCRAM verifiers, one table per subject.\n\
                      # Mode 0600. Replaced atomically by `latticedb-cli user`; never edited by hand.\n\n";

/// A failure of the secrets file — its own type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretsError {
    /// The file is not TOML, or carries something the format does not define.
    Parse {
        reason: String,
    },
    /// One subject's verifier does not parse — names the subject, never the bytes.
    Malformed {
        subject: String,
        reason: String,
    },
    /// Readable by group or other.
    TooOpen {
        path: PathBuf,
        mode: u32,
    },
    Io {
        path: PathBuf,
        reason: String,
    },
    /// The OS random source failed: a verifier without a fresh salt is not written.
    Random {
        reason: String,
    },
}

impl fmt::Display for SecretsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse { reason } => write!(f, "secrets file is invalid: {reason}"),
            Self::Malformed { subject, reason } => {
                write!(f, "subject `{subject}` has a malformed verifier: {reason}")
            }
            Self::TooOpen { path, mode } => write!(
                f,
                "secrets file {} is readable by group or other (mode {mode:o}); it must be 0600",
                path.display()
            ),
            Self::Io { path, reason } => write!(f, "secrets file {}: {reason}", path.display()),
            Self::Random { reason } => write!(f, "random source: {reason}"),
        }
    }
}

impl std::error::Error for SecretsError {}

fn io(path: &Path, e: std::io::Error) -> SecretsError {
    SecretsError::Io {
        path: path.to_path_buf(),
        reason: e.to_string(),
    }
}

fn malformed(subject: &str, reason: impl Into<String>) -> SecretsError {
    SecretsError::Malformed {
        subject: subject.into(),
        reason: reason.into(),
    }
}

/// A subject's name is a key (SPEC-01 §2) — or the file refuses it, naming
/// the subject and what is wrong with the name.
fn check_name(name: &str) -> Result<(), SecretsError> {
    lattice_schema::key::Key::parse(name)
        .map(|_| ())
        .map_err(|e| {
            malformed(
                name,
                format!("the subject name is not a key (SPEC-01 §2): {e}"),
            )
        })
}

/// The file's TOML shape — strict: nothing else is defined.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileToml {
    #[serde(default)]
    subjects: BTreeMap<String, SubjectToml>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubjectToml {
    scram_sha_256: String,
}

/// The verifiers of a host, by subject.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretsFile {
    subjects: BTreeMap<String, ScramVerifier>,
}

impl SecretsFile {
    /// Parse file text. Every subject's verifier is checked; the first bad
    /// one names itself.
    pub fn parse(text: &str) -> Result<Self, SecretsError> {
        let file: FileToml = toml::from_str(text).map_err(|e| SecretsError::Parse {
            reason: e.to_string(),
        })?;
        let mut subjects = BTreeMap::new();
        for (name, entry) in file.subjects {
            check_name(&name)?;
            let verifier = parse_verifier(&name, &entry.scram_sha_256)?;
            subjects.insert(name, verifier);
        }
        Ok(Self { subjects })
    }

    /// Load a secrets file. An absent file is a host without subjects; a
    /// file readable by group or other is refused.
    pub fn load(path: &Path) -> Result<Self, SecretsError> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(io(path, e)),
        };
        check_private(path)?;
        Self::parse(&text)
    }

    /// The file text — a pure function of the content (key order, header
    /// first). Equal files are byte-identical.
    pub fn to_text(&self) -> Result<String, SecretsError> {
        let file = FileToml {
            subjects: self
                .subjects
                .iter()
                .map(|(name, verifier)| {
                    (
                        name.clone(),
                        SubjectToml {
                            scram_sha_256: format_verifier(verifier),
                        },
                    )
                })
                .collect(),
        };
        let body = toml::to_string(&file).map_err(|e| SecretsError::Parse {
            reason: format!("does not serialize: {e}"),
        })?;
        Ok(format!("{HEADER}{body}"))
    }

    /// Replace the file: write → fsync → atomic rename → fsync directory,
    /// at mode 0600.
    pub fn save(&self, path: &Path) -> Result<(), SecretsError> {
        let mut name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .ok_or_else(|| SecretsError::Io {
                path: path.to_path_buf(),
                reason: "the path has no file name".into(),
            })?;
        name.push_str(".tmp");
        let tmp = path.with_file_name(name);
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(PRIVATE_MODE);
        }
        let mut file = open_with(&options, &tmp)?;
        file.write_all(self.to_text()?.as_bytes())
            .map_err(|e| io(&tmp, e))?;
        file.sync_all().map_err(|e| io(&tmp, e))?;
        fs::rename(&tmp, path).map_err(|e| io(path, e))?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            File::open(parent)
                .and_then(|dir| dir.sync_all())
                .map_err(|e| io(parent, e))?;
        }
        Ok(())
    }

    pub fn names(&self) -> Vec<&str> {
        self.subjects.keys().map(String::as_str).collect()
    }

    pub fn verifier(&self, name: &str) -> Option<&ScramVerifier> {
        self.subjects.get(name)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.subjects.contains_key(name)
    }

    pub fn len(&self) -> usize {
        self.subjects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.subjects.is_empty()
    }

    /// Derive a verifier from a password and a fresh salt — CREATE USER and
    /// ALTER USER in one. An empty name is refused; an empty password is the
    /// operator's choice (SCRAM verifies it like any other).
    pub fn set_password(
        &mut self,
        name: &str,
        password: &str,
        salt: &[u8],
    ) -> Result<(), SecretsError> {
        check_name(name)?;
        if salt.is_empty() {
            return Err(malformed(name, "the salt is empty"));
        }
        let verifier = ScramVerifier::derive(name, password, salt, DEFAULT_ITERATIONS);
        self.subjects.insert(name.to_string(), verifier);
        Ok(())
    }

    /// Remove a subject; `false` when there was none.
    pub fn remove(&mut self, name: &str) -> bool {
        self.subjects.remove(name).is_some()
    }

    /// The verifiers as the authentication engine keeps them.
    pub fn into_map(self) -> BTreeMap<String, ScramVerifier> {
        self.subjects
    }
}

fn open_with(options: &OpenOptions, path: &Path) -> Result<File, SecretsError> {
    options.open(path).map_err(|e| io(path, e))
}

/// On unix, refuse a file readable by group or other.
fn check_private(path: &Path) -> Result<(), SecretsError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mode = fs::metadata(path).map_err(|e| io(path, e))?.mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(SecretsError::TooOpen {
                path: path.to_path_buf(),
                mode,
            });
        }
    }
    Ok(())
}

/// `SCRAM-SHA-256$<iterations>:<salt>$<StoredKey>:<ServerKey>` — the
/// PostgreSQL / libpq verifier string (RFC 5802 §9).
pub fn format_verifier(verifier: &ScramVerifier) -> String {
    format!(
        "{SCHEME}${iterations}:{salt}${stored}:{server}",
        iterations = verifier.iterations,
        salt = base64_encode(&verifier.salt),
        stored = base64_encode(&verifier.stored_key),
        server = base64_encode(&verifier.server_key)
    )
}

/// Parse the verifier string of `subject`. Errors name the subject and the
/// field, never the bytes.
pub fn parse_verifier(subject: &str, text: &str) -> Result<ScramVerifier, SecretsError> {
    let bad = |reason: &str| malformed(subject, reason);
    let (scheme, rest) = text
        .split_once('$')
        .ok_or_else(|| bad("no `$` after the scheme"))?;
    if scheme != SCHEME {
        return Err(bad("the scheme is not SCRAM-SHA-256"));
    }
    let (iterations, rest) = rest
        .split_once(':')
        .ok_or_else(|| bad("iterations and salt are not `:`-separated"))?;
    if iterations != DEFAULT_ITERATIONS.to_string() {
        return Err(bad("iterations are not RFC 7677's 4096"));
    }
    let (salt, keys) = rest
        .split_once('$')
        .ok_or_else(|| bad("no `$` after the salt"))?;
    let (stored, server) = keys
        .split_once(':')
        .ok_or_else(|| bad("StoredKey and ServerKey are not `:`-separated"))?;
    let salt = base64_decode_lenient(salt).ok_or_else(|| bad("the salt is not base64"))?;
    if salt.is_empty() {
        return Err(bad("the salt is empty"));
    }
    let key = |text: &str, what: &str| -> Result<[u8; KEY_LEN], SecretsError> {
        let bytes =
            base64_decode_lenient(text).ok_or_else(|| bad(&format!("{what} is not base64")))?;
        bytes
            .try_into()
            .map_err(|_| bad(&format!("{what} is not {KEY_LEN} bytes")))
    };
    Ok(ScramVerifier {
        salt,
        iterations: DEFAULT_ITERATIONS,
        stored_key: key(stored, "StoredKey")?,
        server_key: key(server, "ServerKey")?,
    })
}

/// A fresh salt from the OS — a verifier is never derived without one.
pub fn random_salt() -> Result<Vec<u8>, SecretsError> {
    let mut salt = [0u8; SALT_LEN];
    getrandom::fill(&mut salt).map_err(|e| SecretsError::Random {
        reason: e.to_string(),
    })?;
    Ok(salt.to_vec())
}
