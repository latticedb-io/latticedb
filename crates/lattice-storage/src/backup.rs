//! A database export (SPEC-02 §12.28, §12.42 — DEC-42): the backup's file
//! form, code-owned and pinned by a golden.
//!
//! One export is a directory holding a database's live file set — the
//! MANIFEST, the snapshot it names and its machine-facts sidecar, every part
//! it lists and every journal segment — beside `EXPORT`, the manifest of
//! those files with their lengths and CRC32Cs. A restore opens the copy
//! under SPEC-03 §8's rules and runs `verify`: "segment export → reimport
//! verify" (SFT-6.3, in DEC-28's reading). The segments sealed before the
//! last checkpoint are among them — present, and importable.
//!
//! **Form of `EXPORT`** (UTF-8, LF): nine `key = value` lines — `format`,
//! `version`, `database_id`, `generation`, `snapshot_id`, `created_lsn`,
//! `files`, `bytes`, `list_crc` — then one `file = <len> <crc32c> <path>`
//! line per file, in path order. `list_crc` is the CRC32C of those lines'
//! bodies, so the list itself is checked before any file is.
//!
//! **Laws.**
//! - The files are written first and `EXPORT` last (tmp → fsync → rename →
//!   fsync directory): a directory without a whole `EXPORT` is not an
//!   export, whatever else it holds.
//! - Nothing is copied that the live set does not name: `LOCK`,
//!   `MANIFEST.prev`, superseded snapshots and parts, `journal/quarantine/`
//!   and `journal/archive/` are the database's transients, not its state.
//! - A verification refuses by name — the file, the line, what differs —
//!   and so does a file the `EXPORT` does not list.

use crate::crc32c::{crc32c, crc32c_of};
use crate::journal;
use crate::machine;
use crate::manifest::{self, Manifest};
use crate::snapshot;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// The export's own file, at the root of its directory.
pub const EXPORT_NAME: &str = "EXPORT";
/// `format` — what tells an export from any other text.
pub const EXPORT_FORMAT: &str = "latticedb.export";
/// The one version this build writes and reads.
pub const EXPORT_VERSION: u64 = 1;

const EXPORT_TMP: &str = "EXPORT.tmp";
const CHUNK: usize = 1 << 20;
const HEADER_KEYS: [&str; 9] = [
    "format",
    "version",
    "database_id",
    "generation",
    "snapshot_id",
    "created_lsn",
    "files",
    "bytes",
    "list_crc",
];

/// A failure of an export or of its verification — its own type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupError {
    Io(String),
    /// The database being exported does not read.
    Source {
        reason: String,
    },
    /// No `EXPORT` here: not an export, whatever else the directory holds.
    NotAnExport {
        dir: PathBuf,
    },
    /// `EXPORT` violates the form — the line (0 = the file as a whole), and why.
    Invalid {
        path: PathBuf,
        line: usize,
        reason: String,
    },
    /// A version this build does not read.
    Version {
        path: PathBuf,
        found: String,
    },
    /// The file list's own CRC differs from `list_crc`.
    ListCrc {
        path: PathBuf,
        expected: String,
        found: String,
    },
    /// A listed file is missing, or its length or CRC differs.
    File {
        file: String,
        reason: String,
    },
    /// A file the `EXPORT` does not list.
    Unlisted {
        file: String,
    },
    /// The destination exists and is not empty — never overwritten.
    Destination {
        dir: PathBuf,
        reason: String,
    },
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(reason) => write!(f, "export i/o: {reason}"),
            Self::Source { reason } => write!(f, "the database does not read: {reason}"),
            Self::NotAnExport { dir } => {
                write!(f, "{} holds no {EXPORT_NAME}: not an export", dir.display())
            }
            Self::Invalid { path, line, reason } => {
                write!(f, "{} line {line}: {reason}", path.display())
            }
            Self::Version { path, found } => write!(
                f,
                "{} is export version {found}; this build reads {EXPORT_VERSION}",
                path.display()
            ),
            Self::ListCrc {
                path,
                expected,
                found,
            } => write!(
                f,
                "{}: the file list's CRC32C is {found}, `list_crc` says {expected}",
                path.display()
            ),
            Self::File { file, reason } => write!(f, "{file}: {reason}"),
            Self::Unlisted { file } => write!(f, "{file} is not listed in {EXPORT_NAME}"),
            Self::Destination { dir, reason } => write!(f, "{}: {reason}", dir.display()),
        }
    }
}

impl std::error::Error for BackupError {}

impl From<io::Error> for BackupError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// One file of an export, as `EXPORT` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportFile {
    /// Relative to the export's directory, `/`-separated.
    pub path: String,
    pub len: u64,
    pub crc: u32,
}

impl ExportFile {
    /// The `file` line's body: `<len> <crc32c> <path>`.
    fn body(&self) -> String {
        format!("{} {:08x} {}", self.len, self.crc, self.path)
    }
}

/// What `EXPORT` holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportManifest {
    pub database_id: u32,
    pub generation: u64,
    pub snapshot_id: u64,
    pub created_lsn: u64,
    /// In path order.
    pub files: Vec<ExportFile>,
}

impl ExportManifest {
    /// Bytes of every listed file.
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.len).sum()
    }

    /// The CRC32C of the file list — every `file` line's body, LF-terminated.
    pub fn list_crc(&self) -> u32 {
        let mut text = String::new();
        for file in &self.files {
            text.push_str(&file.body());
            text.push('\n');
        }
        crc32c_of(text.as_bytes())
    }

    /// The file's text — a pure function of the manifest.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (key, value) in self.header() {
            out.push_str(&format!("{key} = {value}\n"));
        }
        for file in &self.files {
            out.push_str(&format!("file = {}\n", file.body()));
        }
        out
    }

    fn header(&self) -> Vec<(&'static str, String)> {
        vec![
            ("format", EXPORT_FORMAT.to_string()),
            ("version", EXPORT_VERSION.to_string()),
            ("database_id", self.database_id.to_string()),
            ("generation", self.generation.to_string()),
            ("snapshot_id", self.snapshot_id.to_string()),
            ("created_lsn", self.created_lsn.to_string()),
            ("files", self.files.len().to_string()),
            ("bytes", self.bytes().to_string()),
            ("list_crc", format!("{:08x}", self.list_crc())),
        ]
    }

    /// Strict parse: every header key once, nothing unknown, the counts and
    /// the list's CRC as they say — or the line that is wrong.
    pub fn parse(text: &str, path: &Path) -> Result<Self, BackupError> {
        let invalid = |line: usize, reason: String| BackupError::Invalid {
            path: path.to_path_buf(),
            line,
            reason,
        };
        let Some(body) = text.strip_suffix('\n') else {
            return Err(invalid(
                text.lines().count() + 1,
                "the file does not end with LF".into(),
            ));
        };
        // The eight numeric header keys by their place in HEADER_KEYS.
        let mut numbers: [Option<u64>; HEADER_KEYS.len()] = [None; HEADER_KEYS.len()];
        let mut format: Option<String> = None;
        let mut list: Vec<ExportFile> = Vec::new();
        for (index, line) in body.split('\n').enumerate() {
            let number = index + 1;
            let (key, value) = line
                .split_once(" = ")
                .ok_or_else(|| invalid(number, "not `key = value`".into()))?;
            if key == "file" {
                list.push(parse_file_line(value, path, number)?);
                continue;
            }
            let Some(position) = HEADER_KEYS.iter().position(|k| *k == key) else {
                return Err(invalid(number, format!("unknown key `{key}`")));
            };
            if key == "format" {
                if format.is_some() {
                    return Err(invalid(number, "`format` is given twice".into()));
                }
                format = Some(value.to_string());
                continue;
            }
            if numbers[position].is_some() {
                return Err(invalid(number, format!("`{key}` is given twice")));
            }
            numbers[position] = Some(parse_number(key, value, path, number)?);
        }
        // Every header key once: what is missing is named, never defaulted.
        let take = |key: &str| -> Result<u64, BackupError> {
            let position = HEADER_KEYS.iter().position(|k| *k == key);
            position
                .and_then(|position| numbers[position])
                .ok_or_else(|| invalid(0, format!("no `{key}` line")))
        };
        let format = format.ok_or_else(|| invalid(0, "no `format` line".into()))?;
        if format != EXPORT_FORMAT {
            return Err(invalid(
                1,
                format!("format `{format}`: not a LatticeDB export (`{EXPORT_FORMAT}`)"),
            ));
        }
        let version = take("version")?;
        if version != EXPORT_VERSION {
            return Err(BackupError::Version {
                path: path.to_path_buf(),
                found: version.to_string(),
            });
        }
        let database_id = u32::try_from(take("database_id")?)
            .map_err(|_| invalid(0, "`database_id` is above u32".into()))?;
        let manifest = Self {
            database_id,
            generation: take("generation")?,
            snapshot_id: take("snapshot_id")?,
            created_lsn: take("created_lsn")?,
            files: list,
        };
        let files = take("files")?;
        if files as usize != manifest.files.len() {
            return Err(invalid(
                0,
                format!(
                    "`files` says {files}, but there are {} `file` lines",
                    manifest.files.len()
                ),
            ));
        }
        for pair in manifest.files.windows(2) {
            if pair[0].path >= pair[1].path {
                return Err(invalid(
                    0,
                    "the `file` lines are not in strict path order".into(),
                ));
            }
        }
        let bytes = take("bytes")?;
        if manifest.bytes() != bytes {
            return Err(invalid(
                0,
                format!(
                    "`bytes` says {bytes}, the files add up to {}",
                    manifest.bytes()
                ),
            ));
        }
        let list_crc = take("list_crc")?;
        if u64::from(manifest.list_crc()) != list_crc {
            return Err(BackupError::ListCrc {
                path: path.to_path_buf(),
                expected: format!("{list_crc:08x}"),
                found: format!("{:08x}", manifest.list_crc()),
            });
        }
        Ok(manifest)
    }
}

/// One numeric header value: decimal for every key but `list_crc`, which
/// is 8 lowercase hex digits.
fn parse_number(key: &str, value: &str, path: &Path, line: usize) -> Result<u64, BackupError> {
    let invalid = |what: &str| BackupError::Invalid {
        path: path.to_path_buf(),
        line,
        reason: format!("`{key}`: `{value}` is not {what}"),
    };
    if key == "list_crc" {
        if value.len() != 8
            || !value
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(invalid("8 lowercase hex digits"));
        }
        return u32::from_str_radix(value, 16)
            .map(u64::from)
            .map_err(|_| invalid("8 lowercase hex digits"));
    }
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid("a natural number"));
    }
    value
        .parse::<u64>()
        .map_err(|_| invalid("a natural number"))
}

/// `file = <len> <crc32c> <path>` — the value after `file = `.
fn parse_file_line(value: &str, path: &Path, line: usize) -> Result<ExportFile, BackupError> {
    let invalid = |reason: String| BackupError::Invalid {
        path: path.to_path_buf(),
        line,
        reason,
    };
    let mut parts = value.splitn(3, ' ');
    let (len, crc, file) = match (parts.next(), parts.next(), parts.next()) {
        (Some(len), Some(crc), Some(file)) => (len, crc, file),
        _ => return Err(invalid("not `<len> <crc32c> <path>`".into())),
    };
    if len.is_empty() || !len.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid(format!("`{len}` is not a length")));
    }
    let len: u64 = len
        .parse()
        .map_err(|_| invalid(format!("`{len}` is not a length")))?;
    if crc.len() != 8
        || !crc
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(invalid(format!("`{crc}` is not 8 lowercase hex digits")));
    }
    let crc = u32::from_str_radix(crc, 16).map_err(|_| invalid("CRC32C out of range".into()))?;
    if file.is_empty()
        || file.starts_with(['/', ' '])
        || file.ends_with(['/', ' '])
        || file.contains('\\')
        || file.contains("//")
        || file
            .split('/')
            .any(|c| c.is_empty() || c == ".." || c == ".")
        || file == EXPORT_NAME
    {
        return Err(invalid(format!(
            "`{file}` is not a relative file of the export"
        )));
    }
    Ok(ExportFile {
        path: file.to_string(),
        len,
        crc,
    })
}

/// What one export wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    /// The export's directory.
    pub dir: PathBuf,
    pub manifest: ExportManifest,
}

/// The database's live file set: the MANIFEST, every journal segment, the
/// snapshot's sidecar when it has one, every part the MANIFEST lists, the
/// snapshot — in path order. `(database_id, MANIFEST, paths)`.
fn live_files(db: &Path) -> Result<(u32, Manifest, Vec<String>), BackupError> {
    let source = |reason: String| BackupError::Source { reason };
    let manifest = manifest::read_manifest(db)
        .map_err(|e| source(format!("{}: {e}", manifest::MANIFEST_NAME)))?;
    let snapshot_id = manifest.snapshot_id;
    let snapshot_name = format!("snapshot.v{snapshot_id}");
    let snap = snapshot::read_snapshot(&db.join(&snapshot_name))
        .map_err(|e| source(format!("{snapshot_name}: {e}")))?;
    let mut paths = vec![manifest::MANIFEST_NAME.to_string()];
    let journal_dir = db.join("journal");
    for segment in journal::segments(&journal_dir).map_err(|e| source(format!("journal: {e}")))? {
        paths.push(format!("journal/{segment:012}.log"));
    }
    if machine::machine_path(db, snapshot_id).exists() {
        paths.push(format!("machine.v{snapshot_id}"));
    }
    for id in &manifest.parts {
        paths.push(format!("parts/{id:012}.lpart"));
    }
    paths.push(snapshot_name);
    paths.sort();
    paths.dedup();
    Ok((snap.database_id, manifest, paths))
}

/// Copy `from` onto `to`, measuring as it goes: `(len, CRC32C)`. The copy
/// is fsynced before the call returns; `name` is what an error calls it.
fn copy_measured(from: &Path, to: &Path, name: &str) -> Result<(u64, u32), BackupError> {
    let mut source = File::open(from).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => BackupError::File {
            file: name.to_string(),
            reason: "missing".into(),
        },
        _ => BackupError::Io(format!("{}: {e}", from.display())),
    })?;
    let parent = to
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| BackupError::Io(format!("{}: {e}", parent.display())))?;
    let mut target =
        File::create(to).map_err(|e| BackupError::Io(format!("{}: {e}", to.display())))?;
    let mut len = 0u64;
    let mut crc = 0u32;
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let read = source
            .read(&mut buffer)
            .map_err(|e| BackupError::Io(format!("{}: {e}", from.display())))?;
        if read == 0 {
            break;
        }
        target
            .write_all(&buffer[..read])
            .map_err(|e| BackupError::Io(format!("{}: {e}", to.display())))?;
        crc = crc32c(crc, &buffer[..read]);
        len += read as u64;
    }
    target
        .sync_all()
        .map_err(|e| BackupError::Io(format!("{}: {e}", to.display())))?;
    Ok((len, crc))
}

/// Every directory under `root`, `root` first.
fn directories(root: &Path) -> io::Result<Vec<PathBuf>> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
        out.push(dir.to_path_buf());
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                walk(&entry.path(), out)?;
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, &mut out)?;
    Ok(out)
}

/// Fsync a directory, so its entries survive a power loss.
fn fsync_dir(dir: &Path) -> Result<(), BackupError> {
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(|e| BackupError::Io(format!("{}: {e}", dir.display())))
}

/// A destination an export may take: absent, or there and empty. Anything
/// else is refused — and a caller that checkpoints before it exports asks
/// first.
pub fn check_destination(to: &Path) -> Result<(), BackupError> {
    match fs::read_dir(to) {
        Ok(mut entries) => {
            if entries.next().transpose()?.is_some() {
                return Err(BackupError::Destination {
                    dir: to.to_path_buf(),
                    reason: "it exists and is not empty — an export never overwrites".into(),
                });
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Export the database at `db` into `to` (absent or empty — never
/// overwritten). The database must be quiesced: its writer is this process
/// or none, and nothing is appended while the copy runs. The caller
/// checkpoints first (DEC-28: "one checkpoint followed by a copy").
pub fn export_dir(db: &Path, to: &Path) -> Result<ExportReport, BackupError> {
    // The destination first: a refused one costs the caller nothing.
    check_destination(to)?;
    let (database_id, source, paths) = live_files(db)?;
    fs::create_dir_all(to).map_err(|e| BackupError::Io(format!("{}: {e}", to.display())))?;
    let mut files = Vec::with_capacity(paths.len());
    for path in &paths {
        let (len, crc) = copy_measured(&db.join(path), &to.join(path), path)?;
        files.push(ExportFile {
            path: path.clone(),
            len,
            crc,
        });
    }
    let manifest = ExportManifest {
        database_id,
        generation: source.generation,
        snapshot_id: source.snapshot_id,
        created_lsn: source.created_lsn,
        files,
    };
    // `EXPORT` last: tmp → fsync → rename → fsync directory (SPEC-03 §2).
    let tmp = to.join(EXPORT_TMP);
    {
        let mut file =
            File::create(&tmp).map_err(|e| BackupError::Io(format!("{}: {e}", tmp.display())))?;
        file.write_all(manifest.to_text().as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| BackupError::Io(format!("{}: {e}", tmp.display())))?;
    }
    fs::rename(&tmp, to.join(EXPORT_NAME))
        .map_err(|e| BackupError::Io(format!("{}: {e}", to.join(EXPORT_NAME).display())))?;
    for dir in directories(to)? {
        fsync_dir(&dir)?;
    }
    Ok(ExportReport {
        dir: to.to_path_buf(),
        manifest,
    })
}

/// `(len, CRC32C)` of one file, read in chunks.
fn measure(path: &Path) -> io::Result<(u64, u32)> {
    let mut file = File::open(path)?;
    let mut len = 0u64;
    let mut crc = 0u32;
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok((len, crc));
        }
        crc = crc32c(crc, &buffer[..read]);
        len += read as u64;
    }
}

fn check_file(path: &Path, file: &ExportFile) -> Result<(), BackupError> {
    let wrong = |reason: String| BackupError::File {
        file: file.path.clone(),
        reason,
    };
    let meta = fs::metadata(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => wrong("missing".into()),
        _ => BackupError::Io(format!("{}: {e}", path.display())),
    })?;
    if !meta.is_file() {
        return Err(wrong("not a regular file".into()));
    }
    if meta.len() != file.len {
        return Err(wrong(format!(
            "length {}, the {EXPORT_NAME} says {}",
            meta.len(),
            file.len
        )));
    }
    let (_, crc) =
        measure(path).map_err(|e| BackupError::Io(format!("{}: {e}", path.display())))?;
    if crc != file.crc {
        return Err(wrong(format!(
            "CRC32C {crc:08x}, the {EXPORT_NAME} says {:08x}",
            file.crc
        )));
    }
    Ok(())
}

/// Every file under the export is listed (the list is sorted: a binary
/// search) — or named as the one that is not.
fn check_unlisted(dir: &Path, manifest: &ExportManifest) -> Result<(), BackupError> {
    fn walk(dir: &Path, root: &Path, manifest: &ExportManifest) -> Result<(), BackupError> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                walk(&path, root, manifest)?;
                continue;
            }
            let name = path
                .strip_prefix(root)
                .map_err(|_| BackupError::Io(format!("{}: not under the export", path.display())))?
                .to_string_lossy()
                .replace('\\', "/");
            if name != EXPORT_NAME
                && manifest
                    .files
                    .binary_search_by(|f| f.path.cmp(&name))
                    .is_err()
            {
                return Err(BackupError::Unlisted { file: name });
            }
        }
        Ok(())
    }
    walk(dir, dir, manifest)
}

/// Verify an export directory: its `EXPORT` whole, every file there with
/// the length and CRC32C it says, nothing else. The manifest is returned
/// for the restore that follows.
pub fn verify_dir(dir: &Path) -> Result<ExportManifest, BackupError> {
    let path = dir.join(EXPORT_NAME);
    let text = fs::read_to_string(&path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => BackupError::NotAnExport {
            dir: dir.to_path_buf(),
        },
        _ => BackupError::Io(format!("{}: {e}", path.display())),
    })?;
    let manifest = ExportManifest::parse(&text, &path)?;
    check_unlisted(dir, &manifest)?;
    for file in &manifest.files {
        check_file(&dir.join(&file.path), file)?;
    }
    Ok(manifest)
}

/// Copy a verified export's files into `to` (a directory that does not
/// exist), measuring again as each is copied: a file that changed since
/// [`verify_dir`] is refused, never restored. The caller removes what it
/// made on failure.
pub fn copy_verified(
    export: &Path,
    manifest: &ExportManifest,
    to: &Path,
) -> Result<(), BackupError> {
    if to.exists() {
        return Err(BackupError::Destination {
            dir: to.to_path_buf(),
            reason: "it exists — a restore never writes over a directory".into(),
        });
    }
    fs::create_dir_all(to).map_err(|e| BackupError::Io(format!("{}: {e}", to.display())))?;
    for file in &manifest.files {
        let (len, crc) = copy_measured(&export.join(&file.path), &to.join(&file.path), &file.path)?;
        if len != file.len || crc != file.crc {
            return Err(BackupError::File {
                file: file.path.clone(),
                reason: format!(
                    "it changed: length {len}, CRC32C {crc:08x}; the {EXPORT_NAME} says {}, {:08x}",
                    file.len, file.crc
                ),
            });
        }
    }
    for dir in directories(to)? {
        fsync_dir(&dir)?;
    }
    Ok(())
}
