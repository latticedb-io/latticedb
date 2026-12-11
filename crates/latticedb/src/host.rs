//! The Host and its database registry (P6; ARCHITECTURE §4 — "The Host
//! directory and its registry").
//!
//! A Host directory holds one database directory per key and
//! `databases.toml`, the registry:
//!
//! ```toml
//! next_database_id = 3          # the next id CREATE DATABASE assigns
//!
//! [databases.pm]
//! database_id = 1
//! path = "pm"                   # relative to the Host directory
//! ```
//!
//! **Laws.**
//! - The registry is the id authority: `database_id` comes from a counter
//!   that never reissues — a dropped database's id stays retired.
//! - The registry is a HOST file, replaced by write → fsync → atomic rename
//!   (the SPEC-03 §2 discipline), so it is never torn; bytes that are not a
//!   valid registry never load.
//! - A Host-level lock (`HOST.lock`) serializes every registry mutation, so
//!   two Hosts (two CLI processes) lose no update.
//! - `CREATE DATABASE` creates the directory first and registers it second:
//!   a crash can leave an UNREGISTERED directory — visible, refused by name —
//!   but never a registered database that does not exist. `DROP DATABASE`
//!   unregisters first and removes the directory second.
//! - One writer per database (the kernel's `LOCK`): a database that is open
//!   is refused by name, not dropped from under its writer — and not from
//!   under a session either (SPEC-02 §12.56). A registry entry whose
//!   directory is gone unregisters: nothing is there to lock or to remove.
//! - A database key follows the SPEC-01 §2 key grammar — clients type it.
//! - Nothing is adopted silently: a directory with content and no registry
//!   is not a Host; an existing unregistered directory is reported, never
//!   registered or replaced.
//! - A restore from an export (`IMPORT`, SPEC-02 §12.28, §12.42) verifies
//!   the export whole, copies it, opens the copy once under SPEC-03 §8 and
//!   registers it only then — a registered database always opens. It takes
//!   the export's own database id: the database is the one that id was
//!   issued to.
//! - A database is born owned where its owner is named: the first grant is
//!   the trusted host's to make ([`first_grant`], [`Host::create_database_owned`])
//!   — `init`'s first database and one created over the wire (SPEC-02
//!   §12.46, §12.56).

use lattice_schema::entities::{Grant, GrantTarget, Role, Scope};
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_storage::backup;
use lattice_tx::{
    Command, Kernel, KernelError, KernelOptions, OpenReport, Subject, TxError, codes,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

/// The registry file of a Host directory.
pub const REGISTRY_FILE: &str = "databases.toml";
/// The Host-level lock file.
pub const HOST_LOCK_FILE: &str = "HOST.lock";
/// The registry's write-then-rename temporary; a stale one is garbage.
pub const REGISTRY_TMP_FILE: &str = "databases.toml.tmp";
/// The generated configuration (SPEC-02 §12.46, DEC-46): the Host
/// directory's own file. A directory that holds it and no registry is an
/// uninitialized Host — `latticedb init` may have been stopped before the
/// registry, and the first `database create` completes it.
pub const GENERATED_CONFIG_FILE: &str = "config.toml";
/// The role a database's first grant is made through: every scope, on the
/// database — granted to the subject the database is born owned by.
pub const OWNER_ROLE: &str = "owner";
/// The subject the trusted host makes a database's first grant under, as it
/// advances journal time (`host_serve`).
pub const HOST_SUBJECT: &str = "host";
const REGISTRY_HEADER: &str = "# LatticeDB host registry (ARCHITECTURE §4). Replaced atomically by \
`latticedb-cli\n# database`; change it with the CLI, never by hand.\n";

/// One registered database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseEntry {
    pub database_id: u32,
    /// Relative to the Host directory.
    pub path: PathBuf,
}

/// What `databases.toml` holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryFile {
    next_database_id: u32,
    #[serde(default)]
    databases: BTreeMap<String, DatabaseEntry>,
}

impl RegistryFile {
    fn fresh() -> Self {
        Self {
            next_database_id: 1,
            databases: BTreeMap::new(),
        }
    }

    /// The registry as file text — a pure function of its content (BTreeMap
    /// order, header first), so equal registries are byte-identical.
    fn to_text(&self) -> Result<String, HostError> {
        let body = toml::to_string(self).map_err(|e| HostError::Registry {
            reason: format!("does not serialize: {e}"),
        })?;
        Ok(format!("{REGISTRY_HEADER}{body}"))
    }

    /// Parse and validate: the file is the authority, so anything that is
    /// not a well-formed registry is refused by name, never repaired.
    fn parse(text: &str) -> Result<Self, HostError> {
        let registry: RegistryFile = toml::from_str(text).map_err(|e| HostError::Registry {
            reason: e.to_string(),
        })?;
        registry.validate()?;
        Ok(registry)
    }

    fn validate(&self) -> Result<(), HostError> {
        if self.next_database_id == 0 {
            return Err(HostError::Registry {
                reason: "next_database_id must be at least 1".into(),
            });
        }
        let mut ids = BTreeSet::new();
        let mut paths = BTreeSet::new();
        for (key, entry) in &self.databases {
            if let Err(e) = Key::parse(key) {
                return Err(HostError::Registry {
                    reason: format!("database key `{key}` is not a key: {e}"),
                });
            }
            if entry.database_id == 0 || entry.database_id >= self.next_database_id {
                return Err(HostError::Registry {
                    reason: format!(
                        "database `{key}` has id {}, which is not below next_database_id {}",
                        entry.database_id, self.next_database_id
                    ),
                });
            }
            if !ids.insert(entry.database_id) {
                return Err(HostError::Registry {
                    reason: format!("database_id {} is registered twice", entry.database_id),
                });
            }
            if !is_relative_clean(&entry.path) {
                return Err(HostError::Registry {
                    reason: format!(
                        "database `{key}` has a path that is not relative to the Host: {}",
                        entry.path.display()
                    ),
                });
            }
            if !paths.insert(entry.path.clone()) {
                return Err(HostError::Registry {
                    reason: format!("path {} is registered twice", entry.path.display()),
                });
            }
        }
        Ok(())
    }
}

/// Relative, and made of normal components only — it cannot leave the Host
/// directory.
fn is_relative_clean(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|c| matches!(c, Component::Normal(_)))
}

/// A failure of the Host — its own type (every fallible method returns it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// The directory has content and no registry: not a Host, never adopted.
    NotAHost {
        dir: PathBuf,
    },
    /// The database key violates the SPEC-01 §2 grammar.
    InvalidKey {
        key: String,
        reason: String,
    },
    UnknownDatabase {
        key: String,
        known: Vec<String>,
    },
    AlreadyExists {
        key: String,
        database_id: u32,
        path: PathBuf,
    },
    /// An unregistered directory with that name is in the way.
    Occupied {
        path: PathBuf,
    },
    /// The export does not verify: not an export, a file of it damaged, or
    /// files that are not what its `EXPORT` says.
    Export {
        source: PathBuf,
        reason: String,
    },
    /// The key is registered, but with another database's id.
    ImportIdMismatch {
        key: String,
        registered: u32,
        export: u32,
    },
    /// Another key holds the export's database id.
    ImportIdTaken {
        database_id: u32,
        key: String,
    },
    /// The key's directory is there: a restore never replaces a database.
    ImportOccupied {
        key: String,
        path: PathBuf,
    },
    /// The database is open in another writer (the kernel's `LOCK`).
    InUse {
        key: String,
        path: PathBuf,
        /// The process `LOCK` names as the last that took it (SPEC-03 §8,
        /// DEC-50); `None` when it names none.
        held_by: Option<u32>,
    },
    /// The database has sessions open on it: nothing is dropped from under a
    /// session (SPEC-02 §12.56, DEC-54). `own`: the session that asked to
    /// drop it is one of them.
    SessionsOpen {
        key: String,
        sessions: u32,
        own: bool,
    },
    /// `databases.toml` is not a well-formed registry.
    Registry {
        reason: String,
    },
    Io {
        reason: String,
    },
    /// Creating or opening the database failed in the kernel.
    Kernel {
        key: String,
        reason: String,
    },
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAHost { dir } => write!(
                f,
                "{} has no {REGISTRY_FILE}: not a Host directory (an empty directory becomes one \
                 on the first `database create`)",
                dir.display()
            ),
            Self::InvalidKey { key, reason } => {
                write!(f, "database key `{key}` is not a valid key: {reason}")
            }
            Self::UnknownDatabase { key, known } => {
                let joined = known.join(", ");
                let listed = if known.is_empty() {
                    "none"
                } else {
                    joined.as_str()
                };
                write!(f, "unknown database `{key}`; registered: {listed}")
            }
            Self::AlreadyExists {
                key,
                database_id,
                path,
            } => write!(
                f,
                "database `{key}` already exists (id {database_id}, path {})",
                path.display()
            ),
            Self::Occupied { path } => write!(
                f,
                "{} exists but is not registered — a create that did not finish, or a directory \
                 put there by hand; remove it, then create again",
                path.display()
            ),
            Self::SessionsOpen { key, sessions, own } => {
                let _ = write!(
                    f,
                    "database `{key}` has {} open on it",
                    sessions_of(*sessions)
                );
                if *own {
                    write!(
                        f,
                        " — this session among them: a session cannot drop the database it is \
                         connected to; close the other sessions and drop it from a session on \
                         another database"
                    )
                } else {
                    write!(
                        f,
                        "; close them first — nothing is dropped from under a session"
                    )
                }
            }
            Self::InUse { key, path, held_by } => match held_by {
                Some(pid) => write!(
                    f,
                    "database `{key}` is open in another writer ({}; last taken by process {pid}); close it first",
                    path.display()
                ),
                None => write!(
                    f,
                    "database `{key}` is open in another writer ({}); close it first",
                    path.display()
                ),
            },
            Self::Registry { reason } => {
                write!(f, "host registry {REGISTRY_FILE} is invalid: {reason}")
            }
            Self::Export { source, reason } => {
                write!(f, "export {}: {reason}", source.display())
            }
            Self::ImportIdMismatch {
                key,
                registered,
                export,
            } => write!(
                f,
                "database `{key}` is registered with id {registered}; the export is of \
                 database {export} — restore it under that database's key, or drop `{key}` first"
            ),
            Self::ImportIdTaken { database_id, key } => write!(
                f,
                "database `{key}` holds id {database_id}; the export is of that database — \
                 restore it under `{key}`"
            ),
            Self::ImportOccupied { key, path } => write!(
                f,
                "database `{key}`: {} exists — a restore never replaces a database; remove or \
                 rename the directory first, and keep it: it may be the only copy of what was \
                 lost",
                path.display()
            ),
            Self::Io { reason } => write!(f, "host i/o: {reason}"),
            Self::Kernel { key, reason } => write!(f, "database `{key}`: {reason}"),
        }
    }
}

impl std::error::Error for HostError {}

fn io(reason: std::io::Error) -> HostError {
    HostError::Io {
        reason: reason.to_string(),
    }
}

/// `1 session`, `2 sessions`.
fn sessions_of(sessions: u32) -> String {
    if sessions == 1 {
        "1 session".into()
    } else {
        format!("{sessions} sessions")
    }
}

impl HostError {
    /// This refusal on the wire (SPEC-02 §12.56, DEC-54): its code in §7's
    /// registry by the variant, and its hint — the known databases, where
    /// they can be listed. The detail is the embedded refusal's own text:
    /// the same words at both distances.
    pub fn refusal(&self) -> (u16, String) {
        match self {
            Self::InvalidKey { .. } => (codes::INVALID_KEY, String::new()),
            Self::UnknownDatabase { known, .. } => (
                codes::NOT_FOUND,
                KernelError::name_hint("database", known.iter().cloned()),
            ),
            Self::AlreadyExists { .. } | Self::Occupied { .. } => {
                (codes::ALREADY_EXISTS, String::new())
            }
            Self::InUse { .. } | Self::SessionsOpen { .. } => (codes::IN_USE, String::new()),
            _ => (codes::INTERNAL, String::new()),
        }
    }
}

/// The refusal as the wire carries it: the code and the hint by the
/// variant, the embedded text as the detail.
impl From<HostError> for crate::serve::Refusal {
    fn from(e: HostError) -> Self {
        let (code, hint) = e.refusal();
        Self {
            code,
            hint,
            detail: e.to_string(),
        }
    }
}

/// The first grant, as the trusted host makes it (`docs/ACCESS-CONTROL.md`
/// §5.2): the role [`OWNER_ROLE`], holding every scope, granted to
/// `subject` on the whole database — `init`'s first database (SPEC-02
/// §12.46) and one created over the wire (§12.56) are born owned by it.
pub fn first_grant(
    kernel: &mut Kernel,
    owner_role: &Key,
    subject: &str,
) -> Result<(), KernelError> {
    let host = Subject::trusted(HOST_SUBJECT);
    kernel.execute(
        0,
        &host,
        &Command::SchemaTxn {
            ops: vec![SchemaOp::CreateRole(Role {
                key: owner_role.clone(),
                scopes: vec![
                    Scope::ReadSubtree,
                    Scope::WriteStructure,
                    Scope::WriteAttribute,
                    Scope::InvokeAction,
                    Scope::Administer,
                ],
            })],
        },
    )?;
    kernel.execute(
        0,
        &host,
        &Command::Grant {
            grant: Grant {
                role: owner_role.clone(),
                subject: subject.to_string(),
                target: GrantTarget::Database,
            },
        },
    )?;
    Ok(())
}

/// One database as the registry lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseInfo {
    pub key: String,
    pub database_id: u32,
    /// Relative to the Host directory.
    pub path: PathBuf,
    /// `<path>/MANIFEST` exists: the directory holds a created database.
    pub present: bool,
}

/// What one `CREATE DATABASE` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedDatabase {
    pub key: String,
    pub database_id: u32,
    /// The database directory, absolute.
    pub path: PathBuf,
}

/// What one `DROP DATABASE` removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedDatabase {
    pub key: String,
    pub database_id: u32,
}

/// What one restore from an export did (SPEC-02 §12.28, §12.42).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedDatabase {
    pub key: String,
    /// The export's own id — the database is the one it was issued to.
    pub database_id: u32,
    /// The database directory, absolute.
    pub path: PathBuf,
    /// The export's standing, as its `EXPORT` names it.
    pub generation: u64,
    pub snapshot_id: u64,
    pub created_lsn: u64,
    pub files: usize,
    pub bytes: u64,
}

/// An open Host: its directory and the registry as last read.
pub struct Host {
    dir: PathBuf,
    registry: RegistryFile,
}

fn registry_path(dir: &Path) -> PathBuf {
    dir.join(REGISTRY_FILE)
}

/// write → fsync → atomic rename → fsync directory (SPEC-03 §2 discipline).
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), HostError> {
    let tmp = path.with_file_name(REGISTRY_TMP_FILE);
    let mut file = File::create(&tmp).map_err(io)?;
    file.write_all(bytes).map_err(io)?;
    file.sync_all().map_err(io)?;
    fs::rename(&tmp, path).map_err(io)?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        File::open(parent).and_then(|d| d.sync_all()).map_err(io)?;
    }
    Ok(())
}

/// Copy a verified export into `path` (which does not exist) and prove the
/// copy is what its `EXPORT` says: opened once under SPEC-03 §8's rules, it
/// is the database, generation and snapshot the export names.
fn restore(
    export: &Path,
    verified: &backup::ExportManifest,
    path: &Path,
    key: &str,
    options: &KernelOptions,
) -> Result<(), HostError> {
    backup::copy_verified(export, verified, path).map_err(|e| HostError::Export {
        source: export.to_path_buf(),
        reason: e.to_string(),
    })?;
    let (opened, _) = Kernel::open(path, options.clone()).map_err(|e| HostError::Kernel {
        key: key.into(),
        reason: format!("the restored database does not open under SPEC-03 §8: {e}"),
    })?;
    let standing = (
        opened.database_id(),
        opened.manifest().generation,
        opened.manifest().snapshot_id,
    );
    opened.close().map_err(|e| HostError::Kernel {
        key: key.into(),
        reason: format!("the restored database does not close: {e}"),
    })?;
    let said = (
        verified.database_id,
        verified.generation,
        verified.snapshot_id,
    );
    if standing != said {
        return Err(HostError::Export {
            source: export.to_path_buf(),
            reason: format!(
                "its files are database {} at generation {}, snapshot {}; its EXPORT says \
                 database {} at generation {}, snapshot {}",
                standing.0, standing.1, standing.2, said.0, said.1, said.2
            ),
        });
    }
    Ok(())
}

impl Host {
    /// Open a Host: load and validate the registry. A directory without a
    /// registry is an uninitialized Host ONLY when it is absent, empty, or
    /// holds just its generated `config.toml`; one with other content is
    /// refused, never adopted. Opening changes nothing
    /// on disk: it takes no lock (it must not leave a lock file in a
    /// directory that is not a Host) and removes nothing — a
    /// `databases.toml.tmp` may belong to a writer mid-rename in another
    /// process, so the stale ones are collected under the lock
    /// ([`Host::with_lock`]).
    pub fn open(dir: &Path) -> Result<Self, HostError> {
        let file = registry_path(dir);
        loop {
            if file.exists() {
                let text = fs::read_to_string(&file).map_err(io)?;
                return Ok(Self {
                    dir: dir.to_path_buf(),
                    registry: RegistryFile::parse(&text)?,
                });
            }
            let mut foreign = Vec::new();
            if dir.exists() {
                for entry in fs::read_dir(dir).map_err(io)? {
                    let entry = entry.map_err(io)?;
                    let name = entry.file_name();
                    if name != REGISTRY_TMP_FILE
                        && name != HOST_LOCK_FILE
                        && name != GENERATED_CONFIG_FILE
                    {
                        foreign.push(name.to_string_lossy().into_owned());
                    }
                }
            }
            if foreign.is_empty() {
                return Ok(Self {
                    dir: dir.to_path_buf(),
                    registry: RegistryFile::fresh(),
                });
            }
            // Content without a registry — unless another process is
            // mid-way through the FIRST create, which registers before it
            // creates anything: then the registry is here by now.
            if !file.exists() {
                foreign.sort();
                return Err(HostError::NotAHost {
                    dir: dir.to_path_buf(),
                });
            }
        }
    }

    /// The Host directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// True once `databases.toml` exists on disk.
    pub fn initialized(&self) -> bool {
        registry_path(&self.dir).exists()
    }

    /// The registry, in key order. `present` is a directory check only —
    /// nothing is opened.
    pub fn list(&self) -> Vec<DatabaseInfo> {
        self.registry
            .databases
            .iter()
            .map(|(key, entry)| DatabaseInfo {
                key: key.clone(),
                database_id: entry.database_id,
                path: entry.path.clone(),
                present: self.dir.join(&entry.path).join("MANIFEST").exists(),
            })
            .collect()
    }

    /// The next id `CREATE DATABASE` will assign.
    pub fn next_database_id(&self) -> u32 {
        self.registry.next_database_id
    }

    /// `(database_id, directory)` of a registered database.
    pub fn resolve(&self, key: &str) -> Result<(u32, PathBuf), HostError> {
        self.entry(key).map(|(id, path)| (id, self.dir.join(path)))
    }

    /// The database's path as the registry records it — relative to the
    /// Host directory (ARCHITECTURE §4): what the wire answers for it, in
    /// every reply that carries a `path` (SPEC-02 §12.56).
    pub fn relative_path(&self, key: &str) -> Result<PathBuf, HostError> {
        self.entry(key).map(|(_, relative)| relative)
    }

    /// Open a database by key (the kernel's single-writer lock applies).
    pub fn open_database(
        &self,
        key: &str,
        options: KernelOptions,
    ) -> Result<(Kernel, OpenReport), HostError> {
        let path = self.database_path(key)?;
        match Kernel::open(&path, options) {
            Ok(opened) => Ok(opened),
            Err(TxError::DatabaseLocked { held_by, .. }) => Err(HostError::InUse {
                key: key.into(),
                path,
                held_by,
            }),
            Err(e) => Err(HostError::Kernel {
                key: key.into(),
                reason: e.to_string(),
            }),
        }
    }

    /// Re-read the registry under the Host lock — for a Host that lives
    /// longer than one command.
    pub fn reload(&mut self) -> Result<(), HostError> {
        self.with_lock(|_, _| Ok(()))
    }

    /// `CREATE DATABASE <key>`: reserve the id, create the directory,
    /// register it — in that order (see the module laws). The embedded
    /// tool's: no grant is made — the tool is the trusted host itself.
    pub fn create_database(
        &mut self,
        key: &str,
        options: &KernelOptions,
    ) -> Result<CreatedDatabase, HostError> {
        self.create_database_with(key, options, None)
    }

    /// The same, born owned by `owner` (SPEC-02 §12.56, DEC-54): between the
    /// create and the register, the first grant as the trusted host makes it
    /// ([`first_grant`]) — so a registered database always opens, and always
    /// has its owner. A failure removes what it made, as a failed create
    /// does.
    pub fn create_database_owned(
        &mut self,
        key: &str,
        options: &KernelOptions,
        owner: &str,
    ) -> Result<CreatedDatabase, HostError> {
        self.create_database_with(key, options, Some(owner))
    }

    fn create_database_with(
        &mut self,
        key: &str,
        options: &KernelOptions,
        owner: Option<&str>,
    ) -> Result<CreatedDatabase, HostError> {
        Self::check_key(key)?;
        let owned = match owner {
            Some(owner) => Some((
                owner,
                Key::parse(OWNER_ROLE).map_err(|e| HostError::Kernel {
                    key: key.into(),
                    reason: format!("the role key `{OWNER_ROLE}`: {e}"),
                })?,
            )),
            None => None,
        };
        self.with_lock(|registry, dir| {
            if let Some(entry) = registry.databases.get(key) {
                return Err(HostError::AlreadyExists {
                    key: key.into(),
                    database_id: entry.database_id,
                    path: dir.join(&entry.path),
                });
            }
            let path = dir.join(key);
            if path.exists() {
                return Err(HostError::Occupied { path });
            }
            // 1. Reserve the id: written before the database exists, so a
            //    crash from here on never reissues it.
            let database_id = registry.next_database_id;
            registry.next_database_id = database_id + 1;
            write_atomic(&registry_path(dir), registry.to_text()?.as_bytes())?;
            // 2. Create the database (created and closed: its own writer lock
            //    is not held past this call) — owned, where an owner is
            //    named, before the first close.
            let created = Kernel::create(&path, database_id, options.clone())
                .map_err(|e| e.to_string())
                .and_then(|mut kernel| {
                    let granted = match owned {
                        Some((owner, role)) => {
                            first_grant(&mut kernel, &role, owner).map_err(|e| e.to_string())
                        }
                        None => Ok(()),
                    };
                    // The kernel is closed whatever the grant did: its lock
                    // is not held past this call.
                    let closed = kernel.close().map_err(|e| e.to_string());
                    granted.and(closed)
                });
            if let Err(e) = created {
                let reason = match fs::remove_dir_all(&path) {
                    Ok(()) => e.to_string(),
                    Err(cleanup) => {
                        format!("{e}; the half-created directory was left in place: {cleanup}")
                    }
                };
                return Err(HostError::Kernel {
                    key: key.into(),
                    reason,
                });
            }
            // 3. Register it.
            registry.databases.insert(
                key.into(),
                DatabaseEntry {
                    database_id,
                    path: PathBuf::from(key),
                },
            );
            write_atomic(&registry_path(dir), registry.to_text()?.as_bytes())?;
            Ok(CreatedDatabase {
                key: key.into(),
                database_id,
                path,
            })
        })
    }

    /// `DROP DATABASE <key>`: refused while the database is open in another
    /// writer; unregisters first, removes the directory second. A registered
    /// database whose directory is gone unregisters and answers dropped:
    /// nothing is there to lock or to remove (SPEC-02 §12.56; ED-94).
    pub fn drop_database(&mut self, key: &str) -> Result<DroppedDatabase, HostError> {
        self.with_lock(|registry, dir| {
            let (database_id, relative) = registry
                .databases
                .remove(key)
                .map(|entry| (entry.database_id, entry.path))
                .ok_or_else(|| HostError::UnknownDatabase {
                    key: key.into(),
                    known: registry.databases.keys().cloned().collect(),
                })?;
            let path = dir.join(&relative);
            if !path.exists() {
                write_atomic(&registry_path(dir), registry.to_text()?.as_bytes())?;
                return Ok(DroppedDatabase {
                    key: key.into(),
                    database_id,
                });
            }
            // The database's own writer lock decides: taken here, it also
            // keeps a concurrent open out until the directory is gone.
            let lock_file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path.join("LOCK"));
            let writer_lock = match lock_file {
                Ok(file) => match file.try_lock() {
                    Ok(()) => file,
                    Err(std::fs::TryLockError::WouldBlock) => {
                        let held_by = lattice_tx::holder_of(&path);
                        return Err(HostError::InUse {
                            key: key.into(),
                            path,
                            held_by,
                        });
                    }
                    Err(std::fs::TryLockError::Error(e)) => {
                        return Err(HostError::Io {
                            reason: format!("cannot lock {}: {e}", path.join("LOCK").display()),
                        });
                    }
                },
                Err(e) => {
                    return Err(HostError::Io {
                        reason: format!("cannot open {}: {e}", path.join("LOCK").display()),
                    });
                }
            };
            // Unregister first. A failing step from here on leaves the
            // in-memory registry untouched (`with_lock` discards it) — the
            // file says what is true.
            write_atomic(&registry_path(dir), registry.to_text()?.as_bytes())?;
            // Then remove the directory — with the database's writer lock
            // still held, so a concurrent open cannot land in a directory
            // that is half gone.
            fs::remove_dir_all(&path).map_err(io)?;
            drop(writer_lock);
            Ok(DroppedDatabase {
                key: key.into(),
                database_id,
            })
        })
    }

    /// `IMPORT <key> FROM <export>` — a restore (SPEC-02 §12.28, §12.42):
    /// the export is verified whole (its `EXPORT`, every file's length and
    /// CRC32C, nothing unlisted), copied into the Host under `key`, opened
    /// once under SPEC-03 §8's rules — and registered only then, so a
    /// registered database always opens. The database keeps the export's
    /// own id. Refused by name: an export that does not verify; a key
    /// registered with another id; an id another key holds; a key whose
    /// directory is there (remove or rename it first — nothing is
    /// replaced). What this call made, it removes on failure.
    pub fn import_database(
        &mut self,
        key: &str,
        export: &Path,
        options: &KernelOptions,
    ) -> Result<ImportedDatabase, HostError> {
        Self::check_key(key)?;
        let export_error = |e: backup::BackupError| HostError::Export {
            source: export.to_path_buf(),
            reason: e.to_string(),
        };
        let verified = backup::verify_dir(export).map_err(export_error)?;
        let next = verified
            .database_id
            .checked_add(1)
            .ok_or_else(|| HostError::Export {
                source: export.to_path_buf(),
                reason: format!(
                    "database_id {} leaves no next id for the registry",
                    verified.database_id
                ),
            })?;
        self.with_lock(|registry, dir| {
            // The key's registration, if any: the id it must share with the export.
            let registered = registry.databases.get(key).map(|e| e.database_id);
            if let Some(registered) = registered
                && registered != verified.database_id
            {
                return Err(HostError::ImportIdMismatch {
                    key: key.into(),
                    registered,
                    export: verified.database_id,
                });
            }
            if let Some((other, _)) = registry.databases.iter().find(|(other, entry)| {
                other.as_str() != key && entry.database_id == verified.database_id
            }) {
                return Err(HostError::ImportIdTaken {
                    database_id: verified.database_id,
                    key: other.clone(),
                });
            }
            // A registered key keeps its registered path; a new one takes the key's.
            let path = match registry.databases.get(key) {
                Some(entry) => dir.join(&entry.path),
                None => dir.join(key),
            };
            if path.exists() {
                return Err(HostError::ImportOccupied {
                    key: key.into(),
                    path,
                });
            }
            // Copy, then open under SPEC-03 §8 — and be what the EXPORT says.
            if let Err(e) = restore(export, &verified, &path, key, options) {
                // Nothing of a failed import stays: the directory was made here.
                return Err(match fs::remove_dir_all(&path) {
                    Ok(()) => e,
                    Err(cleanup) => HostError::Io {
                        reason: format!(
                            "{e}; the half-restored directory was left in place: {cleanup}"
                        ),
                    },
                });
            }
            // Registered only now: a crash before this line leaves an
            // UNREGISTERED directory — reported by the next import, never
            // adopted — but never a registered database that does not open.
            if registered.is_none() {
                registry.databases.insert(
                    key.into(),
                    DatabaseEntry {
                        database_id: verified.database_id,
                        path: PathBuf::from(key),
                    },
                );
            }
            registry.next_database_id = registry.next_database_id.max(next);
            write_atomic(&registry_path(dir), registry.to_text()?.as_bytes())?;
            Ok(ImportedDatabase {
                key: key.into(),
                database_id: verified.database_id,
                path,
                generation: verified.generation,
                snapshot_id: verified.snapshot_id,
                created_lsn: verified.created_lsn,
                files: verified.files.len(),
                bytes: verified.bytes(),
            })
        })
    }

    /// `(id, path relative to the Host)` of a registered database.
    fn entry(&self, key: &str) -> Result<(u32, PathBuf), HostError> {
        self.registry
            .databases
            .get(key)
            .map(|entry| (entry.database_id, entry.path.clone()))
            .ok_or_else(|| HostError::UnknownDatabase {
                key: key.into(),
                known: self.registry.databases.keys().cloned().collect(),
            })
    }

    fn database_path(&self, key: &str) -> Result<PathBuf, HostError> {
        self.entry(key).map(|(_, relative)| self.dir.join(relative))
    }

    fn check_key(key: &str) -> Result<(), HostError> {
        Key::parse(key)
            .map(|_| ())
            .map_err(|e| HostError::InvalidKey {
                key: key.into(),
                reason: e.to_string(),
            })
    }

    /// Run one registry mutation under the Host lock, against the registry
    /// re-read from disk — the file is the authority between processes. A
    /// failing `body` leaves the file as its last successful write and makes
    /// the in-memory registry mirror it; a succeeding one adopts the result.
    fn with_lock<T>(
        &mut self,
        body: impl FnOnce(&mut RegistryFile, &Path) -> Result<T, HostError>,
    ) -> Result<T, HostError> {
        fs::create_dir_all(&self.dir).map_err(io)?;
        let guard = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(HOST_LOCK_FILE))
            .map_err(io)?;
        guard.lock().map_err(io)?;
        // Under the lock a leftover temporary is stale by definition: it is
        // only ever created here, and never left behind by a completed write.
        let tmp = self.dir.join(REGISTRY_TMP_FILE);
        if tmp.exists() {
            fs::remove_file(&tmp).map_err(io)?;
        }
        let file = registry_path(&self.dir);
        let mut fresh = match fs::read_to_string(&file) {
            Ok(text) => RegistryFile::parse(&text)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => RegistryFile::fresh(),
            Err(e) => return Err(io(e)),
        };
        let result = body(&mut fresh, &self.dir);
        self.registry = if result.is_ok() {
            fresh
        } else {
            // Mirror the file: a step that wrote before failing (an id
            // reserved for a database that was never created) is the truth.
            match fs::read_to_string(&file) {
                Ok(text) => RegistryFile::parse(&text)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => RegistryFile::fresh(),
                Err(e) => return Err(io(e)),
            }
        };
        guard.unlock().map_err(io)?;
        result
    }
}
