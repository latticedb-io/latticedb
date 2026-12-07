//! The audit export (SPEC-02 §12.28, §12.42 — DEC-42): the `security`
//! channel's events of a Host log, as one JSON Lines file that stands on its
//! own.
//!
//! **Form.** Line 1 is the header — canonical JSON with `channel`, `digest`,
//! `first`, `format`, `last`, `records` and `version`. Then one line per
//! event: the log line's `timestamp`, `level`, `event` and the event's named
//! fields — never `target` (the channel is the header's) and never `message`
//! (free text; a consumer filters on `event` — ARCHITECTURE §12.1).
//! Canonical: sorted keys, no whitespace, LF after every line. `digest` is
//! `sha256:<hex>` over every record line with its LF, in order; `first` and
//! `last` are the timestamps of the first and the last record (`null` when
//! there are none).
//!
//! **Source.** The Host's log as a file (`observability.log_dest`) in the
//! JSON format — its rotated files oldest first. A line that is not a JSON
//! object refuses the whole export by file and line: nothing is skipped as
//! unreadable. The lines of other channels are passed over and counted.
//!
//! **Laws.**
//! - The no-secrets law holds structurally (ARCHITECTURE §12.1): a record
//!   with a field named as a secret is refused — at the export and at the
//!   import alike — by event and field; never carried, never dropped.
//! - The import verifies count and digest: the header's `records` against
//!   the lines there are, its `digest` against the records — and that every
//!   line is in the form.
//! - A destination that exists is never overwritten.
//!
//! The seed holds an export's records in memory; the streaming export of the
//! admin plane is v1.x (SPEC-02 §11).

use lattice_wire::crypto::sha256;
use serde_json::{Map, Value};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// `format` — what tells an audit export from any other text.
pub const AUDIT_FORMAT: &str = "latticedb.audit";
/// The one version this build writes and reads.
pub const AUDIT_VERSION: u64 = 1;
/// The channel an export carries — ARCHITECTURE §12.1's audit channel.
pub const AUDIT_CHANNEL: &str = "latticedb::security";

/// The field names no audit record may carry — ARCHITECTURE §12.1's list of
/// what never reaches a log line: passwords, SCRAM proofs, verifiers and
/// nonces, session secrets, resume tokens; the credentials and keys they
/// are made of. A record with one is refused, by event and field.
pub const SECRET_FIELDS: [&str; 17] = [
    "password",
    "passwd",
    "proof",
    "verifier",
    "nonce",
    "salt",
    "secret",
    "session_secret",
    "resume_token",
    "token",
    "pooler_token",
    "auth_data",
    "credential",
    "private_key",
    "client_key",
    "stored_key",
    "server_key",
];

/// A failure of an audit export or of its import — its own type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditError {
    Io(String),
    /// A log line that is not an audit event the export can carry — which
    /// file, which line, why.
    LogLine {
        source: String,
        line: usize,
        reason: String,
    },
    /// Not an audit export: no header, or not this format's header.
    NotAnExport {
        reason: String,
    },
    /// A version this build does not read.
    Version {
        found: String,
    },
    /// The header's `records` against the lines there are.
    Count {
        expected: usize,
        found: usize,
    },
    /// The header's `digest` against the records as they read.
    Digest {
        expected: String,
        found: String,
    },
    /// A record line that is not in the form (line 1 is the header's).
    Record {
        line: usize,
        reason: String,
    },
    /// The header's `first` / `last` against the records.
    Bounds {
        reason: String,
    },
    /// The no-secrets law: a record names a field that may carry one.
    Secret {
        event: String,
        field: String,
    },
    /// The destination exists — never overwritten.
    Exists {
        path: PathBuf,
    },
}

impl fmt::Display for AuditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(reason) => write!(f, "audit export i/o: {reason}"),
            Self::LogLine {
                source,
                line,
                reason,
            } => {
                write!(f, "{source} line {line}: {reason}")
            }
            Self::NotAnExport { reason } => write!(f, "not an audit export: {reason}"),
            Self::Version { found } => write!(
                f,
                "audit export version {found}; this build reads {AUDIT_VERSION}"
            ),
            Self::Count { expected, found } => write!(
                f,
                "the header says {expected} records; the file holds {found}"
            ),
            Self::Digest { expected, found } => write!(
                f,
                "the records digest to {found}; the header says {expected}"
            ),
            Self::Record { line, reason } => write!(f, "record line {line}: {reason}"),
            Self::Bounds { reason } => write!(f, "the header's bounds are wrong: {reason}"),
            Self::Secret { event, field } => write!(
                f,
                "{event} carries a field named `{field}` — the no-secrets law (ARCHITECTURE \
                 §12.1): refused, never exported"
            ),
            Self::Exists { path } => write!(
                f,
                "{} exists — an audit export never overwrites",
                path.display()
            ),
        }
    }
}

impl std::error::Error for AuditError {}

impl From<io::Error> for AuditError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// Is a field named as a secret? (Case and surrounding blanks do not matter:
/// `Password` and `"password "` are the same name to the law.)
pub fn is_secret_field(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    SECRET_FIELDS.contains(&name.as_str())
}

/// The canonical form of a JSON value: object keys sorted, no whitespace.
pub fn canonical(value: &Value) -> Result<String, AuditError> {
    let mut out = String::new();
    write_canonical(value, &mut out)?;
    Ok(out)
}

fn write_canonical(value: &Value, out: &mut String) -> Result<(), AuditError> {
    match value {
        Value::Object(fields) => {
            let mut names: Vec<&str> = fields.keys().map(String::as_str).collect();
            names.sort_unstable();
            out.push('{');
            for (at, name) in names.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                put_json(&Value::String((*name).to_string()), out)?;
                out.push(':');
                write_canonical(&fields[*name], out)?;
            }
            out.push('}');
            Ok(())
        }
        other => put_json(other, out),
    }
}

fn put_json(value: &Value, out: &mut String) -> Result<(), AuditError> {
    let text = serde_json::to_string(value)
        .map_err(|e| AuditError::Io(format!("a value does not serialize: {e}")))?;
    out.push_str(&text);
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What the header line holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditHeader {
    pub records: usize,
    /// `sha256:<64 hex digits>`.
    pub digest: String,
    /// The first record's `timestamp`; `None` when there are none.
    pub first: Option<String>,
    /// The last record's `timestamp`; `None` when there are none.
    pub last: Option<String>,
}

impl AuditHeader {
    /// The header as it is written — canonical JSON.
    pub fn to_line(&self) -> Result<String, AuditError> {
        let mut fields = Map::new();
        fields.insert("channel".into(), Value::String(AUDIT_CHANNEL.into()));
        fields.insert("digest".into(), Value::String(self.digest.clone()));
        fields.insert(
            "first".into(),
            self.first.clone().map_or(Value::Null, Value::String),
        );
        fields.insert("format".into(), Value::String(AUDIT_FORMAT.into()));
        fields.insert(
            "last".into(),
            self.last.clone().map_or(Value::Null, Value::String),
        );
        fields.insert("records".into(), Value::from(self.records as u64));
        fields.insert("version".into(), Value::from(AUDIT_VERSION));
        canonical(&Value::Object(fields))
    }

    /// The header of an export: its records' count, digest and bounds.
    fn of(records: &[String]) -> Result<Self, AuditError> {
        Ok(Self {
            records: records.len(),
            digest: digest_of(records),
            first: match records.first() {
                Some(record) => Some(timestamp_of(record)?),
                None => None,
            },
            last: match records.last() {
                Some(record) => Some(timestamp_of(record)?),
                None => None,
            },
        })
    }
}

/// `sha256:<hex>` over every record line with its LF, in order.
fn digest_of(records: &[String]) -> String {
    let mut bytes = Vec::new();
    for record in records {
        bytes.extend_from_slice(record.as_bytes());
        bytes.push(b'\n');
    }
    format!("sha256:{}", hex(&sha256(&bytes)))
}

/// A record's `timestamp` — every record has one ([`AuditExport::push`]
/// and [`import`] see to it); one without is an invariant.
fn timestamp_of(record: &str) -> Result<String, AuditError> {
    let value: Value = serde_json::from_str(record)
        .map_err(|e| AuditError::Io(format!("a record does not parse: {e}")))?;
    value
        .get("timestamp")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| AuditError::Io("a record without `timestamp`".into()))
}

/// An audit export being built, or built: its records in canonical form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditExport {
    records: Vec<String>,
    /// Log lines read so far, every channel's.
    pub lines: usize,
    /// Lines of other channels, passed over.
    pub skipped: usize,
}

impl AuditExport {
    pub fn empty() -> Self {
        Self::default()
    }

    /// The canonical lines of the events — the file's records.
    pub fn records(&self) -> &[String] {
        &self.records
    }

    /// The header these records make: count, digest, first and last.
    pub fn header(&self) -> Result<AuditHeader, AuditError> {
        AuditHeader::of(&self.records)
    }

    /// Take one log line (`source` and `line` name it in a refusal): another
    /// channel's is passed over; a `security` event becomes the next record.
    pub fn push(&mut self, log_line: &str, source: &str, line: usize) -> Result<(), AuditError> {
        self.lines += 1;
        let bad = |reason: String| AuditError::LogLine {
            source: source.to_string(),
            line,
            reason,
        };
        let value: Value = serde_json::from_str(log_line).map_err(|e| {
            bad(format!(
                "not a JSON log line ({e}); an export reads the JSON log format"
            ))
        })?;
        let Value::Object(fields) = value else {
            return Err(bad("a JSON line that is not an object".into()));
        };
        if fields.get("target").and_then(Value::as_str) != Some(AUDIT_CHANNEL) {
            self.skipped += 1;
            return Ok(());
        }
        let event = fields
            .get("event")
            .and_then(Value::as_str)
            .filter(|event| event.starts_with("security."))
            .ok_or_else(|| {
                bad("on the security channel without an `event` named `security.*`".into())
            })?
            .to_string();
        let mut record = Map::new();
        for (name, value) in fields {
            // `target` is the header's channel; `message` is free text.
            if name == "target" || name == "message" {
                continue;
            }
            if is_secret_field(&name) {
                return Err(AuditError::Secret {
                    event: event.clone(),
                    field: name.clone(),
                });
            }
            record.insert(name, value);
        }
        if record.get("timestamp").is_none() || record.get("level").is_none() {
            return Err(bad("without `timestamp` or `level`".into()));
        }
        self.records.push(canonical(&Value::Object(record))?);
        Ok(())
    }

    /// The whole file: the header line, then every record line.
    pub fn text(&self) -> Result<String, AuditError> {
        let mut out = self.header()?.to_line()?;
        out.push('\n');
        for record in &self.records {
            out.push_str(record);
            out.push('\n');
        }
        Ok(out)
    }
}

/// Build an export from log lines — `(line number, text)` in the order they
/// are read — naming `source` in a refusal.
pub fn export<I>(lines: I, source: &str) -> Result<AuditExport, AuditError>
where
    I: IntoIterator<Item = Result<(usize, String), io::Error>>,
{
    let mut export = AuditExport::empty();
    for line in lines {
        let (number, text) = line?;
        export.push(&text, source, number)?;
    }
    Ok(export)
}

/// Build an export from log files, in the order given (a rotated log's
/// oldest first).
pub fn export_files<S: AsRef<Path>>(logs: &[S]) -> Result<AuditExport, AuditError> {
    let mut export = AuditExport::empty();
    for log in logs {
        let path = log.as_ref();
        let source = path.display().to_string();
        let file = File::open(path).map_err(|e| AuditError::Io(format!("{source}: {e}")))?;
        let lines = BufReader::new(file)
            .lines()
            .enumerate()
            .map(|(at, line)| line.map(|text| (at + 1, text)));
        for line in lines {
            let (number, text) = line?;
            export.push(&text, &source, number)?;
        }
    }
    Ok(export)
}

/// Write an export to `path` (which must not exist): a temporary beside it,
/// fsync, rename, fsync of the directory.
pub fn write(path: &Path, export: &AuditExport) -> Result<(), AuditError> {
    if path.exists() {
        return Err(AuditError::Exists {
            path: path.to_path_buf(),
        });
    }
    let text = export.text()?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| AuditError::Io(format!("{} is not a file path", path.display())))?;
    let tmp = path.with_file_name(format!("{name}.tmp"));
    {
        let mut file = File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        File::open(parent).and_then(|dir| dir.sync_all())?;
    }
    Ok(())
}

/// Export log files straight to `path`.
pub fn export_files_to<S: AsRef<Path>>(logs: &[S], path: &Path) -> Result<AuditExport, AuditError> {
    let export = export_files(logs)?;
    write(path, &export)?;
    Ok(export)
}

/// What an import read: the header, and every record as it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedAudit {
    pub header: AuditHeader,
    pub records: Vec<String>,
}

/// Read an audit export back: the header's format and version, the count,
/// the form of every line, the no-secrets law, the digest and the bounds —
/// or the refusal that says which one failed.
pub fn import(text: &str) -> Result<ImportedAudit, AuditError> {
    let (head, body) = text
        .split_once('\n')
        .ok_or_else(|| AuditError::NotAnExport {
            reason: "no header line".into(),
        })?;
    let header = AuditHeader::parse(head)?;
    let records: Vec<&str> = if body.is_empty() {
        Vec::new()
    } else {
        let unterminated = body.matches('\n').count() + 2;
        let body = body.strip_suffix('\n').ok_or_else(|| AuditError::Record {
            line: unterminated,
            reason: "the last record has no LF".into(),
        })?;
        body.split('\n').collect()
    };
    if records.len() != header.records {
        return Err(AuditError::Count {
            expected: header.records,
            found: records.len(),
        });
    }
    for (at, record) in records.iter().enumerate() {
        check_record(record, at + 2)?;
    }
    let records: Vec<String> = records.iter().map(|s| (*s).to_string()).collect();
    let actual = AuditHeader::of(&records)?;
    if actual.digest != header.digest {
        return Err(AuditError::Digest {
            expected: header.digest.clone(),
            found: actual.digest,
        });
    }
    if actual.first != header.first || actual.last != header.last {
        return Err(AuditError::Bounds {
            reason: format!(
                "`first` and `last` say {:?} and {:?}; the records start at {:?} and end at {:?}",
                header.first, header.last, actual.first, actual.last
            ),
        });
    }
    Ok(ImportedAudit { header, records })
}

/// Read an audit export file.
pub fn import_file(path: &Path) -> Result<ImportedAudit, AuditError> {
    let text =
        fs::read_to_string(path).map_err(|e| AuditError::Io(format!("{}: {e}", path.display())))?;
    import(&text)
}

impl AuditHeader {
    /// The header line: this format, this version, its four facts — and in
    /// the form.
    fn parse(line: &str) -> Result<Self, AuditError> {
        let not_an_export = |reason: String| AuditError::NotAnExport { reason };
        let value: Value = serde_json::from_str(line)
            .map_err(|e| not_an_export(format!("the first line is not JSON ({e})")))?;
        let Value::Object(fields) = &value else {
            return Err(not_an_export("the first line is not a JSON object".into()));
        };
        // A fact as the header shows it: quoted, `absent`, or `not text`.
        let shown = |name: &str| match fields.get(name) {
            Some(Value::String(found)) => format!("`{found}`"),
            None => "absent".to_string(),
            Some(_) => "not text".to_string(),
        };
        if fields.get("format").and_then(Value::as_str) != Some(AUDIT_FORMAT) {
            return Err(not_an_export(format!(
                "the first line's `format` is {}, not `{AUDIT_FORMAT}`",
                shown("format")
            )));
        }
        if canonical(&value)? != line {
            return Err(not_an_export(
                "the header is not in the form (sorted keys, no whitespace)".into(),
            ));
        }
        let natural = |name: &str| -> Result<Option<u64>, AuditError> {
            match fields.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(|| {
                    not_an_export(format!("the header's `{name}` is not a natural number"))
                }),
                Some(_) => Err(not_an_export(format!(
                    "the header's `{name}` is not a natural number"
                ))),
            }
        };
        let text = |name: &str| -> Result<Option<String>, AuditError> {
            match fields.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(not_an_export(format!("the header's `{name}` is not text"))),
            }
        };
        let version = natural("version")?
            .ok_or_else(|| not_an_export("the header has no `version`".into()))?;
        if version != AUDIT_VERSION {
            return Err(AuditError::Version {
                found: version.to_string(),
            });
        }
        if fields.get("channel").and_then(Value::as_str) != Some(AUDIT_CHANNEL) {
            return Err(not_an_export(format!(
                "the header's `channel` is {}, not `{AUDIT_CHANNEL}`",
                shown("channel")
            )));
        }
        let records = natural("records")?
            .ok_or_else(|| not_an_export("the header has no `records`".into()))?;
        let digest =
            text("digest")?.ok_or_else(|| not_an_export("the header has no `digest`".into()))?;
        Ok(Self {
            records: usize::try_from(records)
                .map_err(|_| not_an_export("`records` is above this build's range".into()))?,
            digest,
            first: text("first")?,
            last: text("last")?,
        })
    }
}

/// One record line (line `number` of the file): a JSON object, an event of
/// the channel, no secret-named field, in the form.
fn check_record(record: &str, number: usize) -> Result<(), AuditError> {
    let bad = |reason: String| AuditError::Record {
        line: number,
        reason,
    };
    let value: Value = serde_json::from_str(record).map_err(|e| bad(format!("not JSON ({e})")))?;
    let Value::Object(fields) = &value else {
        return Err(bad("not a JSON object".into()));
    };
    let event = fields
        .get("event")
        .and_then(Value::as_str)
        .filter(|event| event.starts_with("security."))
        .ok_or_else(|| bad("no `event` named `security.*`".into()))?;
    for name in fields.keys() {
        if is_secret_field(name) {
            return Err(AuditError::Secret {
                event: event.to_string(),
                field: name.clone(),
            });
        }
    }
    if canonical(&value)? != record {
        return Err(bad("not in the form (sorted keys, no whitespace)".into()));
    }
    Ok(())
}
