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
//!   is refused by name, not dropped from under its writer.
//! - A database key follows the SPEC-01 §2 key grammar — clients type it.
//! - Nothing is adopted silently: a directory with content and no registry
//!   is not a Host; an existing unregistered directory is reported, never
//!   registered or replaced.

use lattice_schema::key::Key;
use lattice_tx::{Kernel, KernelOptions, OpenReport, TxError};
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
    /// The database is open in another writer (the kernel's `LOCK`).
    InUse {
        key: String,
        path: PathBuf,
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
            Self::InUse { key, path } => write!(
                f,
                "database `{key}` is open in another writer ({}); close it first",
                path.display()
            ),
            Self::Registry { reason } => {
                write!(f, "host registry {REGISTRY_FILE} is invalid: {reason}")
            }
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

impl Host {
    /// Open a Host: load and validate the registry. A directory without a
    /// registry is an uninitialized Host ONLY when it is absent or empty;
    /// one with content is refused, never adopted. Opening changes nothing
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
                    if name != REGISTRY_TMP_FILE && name != HOST_LOCK_FILE {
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

    /// Open a database by key (the kernel's single-writer lock applies).
    pub fn open_database(
        &self,
        key: &str,
        options: KernelOptions,
    ) -> Result<(Kernel, OpenReport), HostError> {
        let path = self.database_path(key)?;
        match Kernel::open(&path, options) {
            Ok(opened) => Ok(opened),
            Err(TxError::DatabaseLocked { .. }) => Err(HostError::InUse {
                key: key.into(),
                path,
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
    /// register it — in that order (see the module laws).
    pub fn create_database(
        &mut self,
        key: &str,
        options: &KernelOptions,
    ) -> Result<CreatedDatabase, HostError> {
        Self::check_key(key)?;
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
            //    is not held past this call).
            let created = Kernel::create(&path, database_id, options.clone())
                .and_then(|kernel| kernel.close());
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
    /// writer; unregisters first, removes the directory second.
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
                        return Err(HostError::InUse {
                            key: key.into(),
                            path,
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
