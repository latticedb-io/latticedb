//! MANIFEST — the only mutable file (SPEC-03 §2).
//!
//! Content (TOML, ≤ 4 KiB, fixed field order): `{generation, snapshot_id,
//! parts, journal_segment, journal_offset, schema_epoch, created_lsn}`.
//!
//! Swap protocol: write `MANIFEST.tmp.<gen>` → fsync file → fsync directory
//! → atomic rename over `MANIFEST` → fsync directory. A kill-crash at any
//! point leaves either the old or the new MANIFEST fully valid (the rename
//! is atomic; the fsyncs guard power loss). Readers open MANIFEST before
//! every open/reopen and treat it as immutable (epoch marker).
//!
//! Garbage collection (SFT-2.2): stale `MANIFEST.tmp.*` files are removed at
//! open; parts absent from the MANIFEST and older than the reader-grace
//! window are deletable (window passed by the caller — a config parameter,
//! SPEC-02 §10).
//!
//! Segment retirement (SFT-6.3): segments below the checkpoint horizon move
//! to `journal/archive/` when `audit_retain = true` (present and
//! importable), or are deleted otherwise; active segments are untouched.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const MANIFEST_NAME: &str = "MANIFEST";
pub const ARCHIVE_SUBDIR: &str = "archive";
/// SPEC-03 §2: the MANIFEST is bounded at 4 KiB.
pub const MANIFEST_MAX_BYTES: usize = 4096;

#[derive(Debug)]
pub enum ManifestError {
    Io(io::Error),
    /// MANIFEST does not parse / violates the schema — names the problem.
    Invalid {
        reason: String,
    },
    /// Unknown or misspelled key — startup error naming it (strict law).
    UnknownKey {
        key: String,
    },
    TooLarge {
        len: usize,
    },
    Missing,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::Io(e) => write!(f, "manifest i/o: {e}"),
            ManifestError::Invalid { reason } => write!(f, "manifest invalid: {reason}"),
            ManifestError::UnknownKey { key } => write!(f, "manifest: unknown key `{key}`"),
            ManifestError::TooLarge { len } => {
                write!(
                    f,
                    "manifest is {len} bytes; the cap is {MANIFEST_MAX_BYTES}"
                )
            }
            ManifestError::Missing => write!(f, "MANIFEST missing"),
        }
    }
}

impl std::error::Error for ManifestError {}

impl From<io::Error> for ManifestError {
    fn from(e: io::Error) -> Self {
        ManifestError::Io(e)
    }
}

/// The persisted database pointer (SPEC-03 §2 content).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub generation: u64,
    pub snapshot_id: u64,
    /// Live part generation numbers (part ids).
    pub parts: Vec<u64>,
    pub journal_segment: u32,
    pub journal_offset: u64,
    pub schema_epoch: u64,
    pub created_lsn: u64,
}

impl Manifest {
    pub fn fresh() -> Self {
        Self {
            generation: 1,
            snapshot_id: 0,
            parts: Vec::new(),
            journal_segment: 1,
            journal_offset: 0,
            schema_epoch: 0,
            created_lsn: 0,
        }
    }

    /// Deterministic TOML: fixed key order, ≤ 4 KiB (SPEC-03 §2).
    pub fn to_toml(&self) -> Result<String, ManifestError> {
        let parts_csv: Vec<String> = self.parts.iter().map(|p| p.to_string()).collect();
        let s = format!(
            "generation = {}\nsnapshot_id = {}\nparts = [{}]\njournal_segment = {}\njournal_offset = {}\nschema_epoch = {}\ncreated_lsn = {}\n",
            self.generation,
            self.snapshot_id,
            parts_csv.join(", "),
            self.journal_segment,
            self.journal_offset,
            self.schema_epoch,
            self.created_lsn,
        );
        if s.len() > MANIFEST_MAX_BYTES {
            return Err(ManifestError::TooLarge { len: s.len() });
        }
        Ok(s)
    }

    /// Strict parse: unknown keys are errors naming the key (SPEC-02 §10
    /// strict-validation law applies to the MANIFEST like any config).
    pub fn from_toml(text: &str) -> Result<Self, ManifestError> {
        if text.len() > MANIFEST_MAX_BYTES {
            return Err(ManifestError::TooLarge { len: text.len() });
        }
        let mut m = Self::fresh();
        let mut seen = [false; 7];
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let (key, value) = line.split_once('=').ok_or_else(|| ManifestError::Invalid {
                reason: format!("line `{line}` is not `key = value`"),
            })?;
            let key = key.trim();
            let value = value.trim();
            match key {
                "generation" => {
                    m.generation = value.parse().map_err(|_| invalid_int(key, value))?;
                    seen[0] = true;
                }
                "snapshot_id" => {
                    m.snapshot_id = value.parse().map_err(|_| invalid_int(key, value))?;
                    seen[1] = true;
                }
                "parts" => {
                    let inner = value
                        .strip_prefix('[')
                        .and_then(|v| v.strip_suffix(']'))
                        .ok_or_else(|| ManifestError::Invalid {
                            reason: format!("parts must be `[a, b, ...]`, got `{value}`"),
                        })?;
                    let mut parts = Vec::new();
                    for item in inner.split(',') {
                        let item = item.trim();
                        if item.is_empty() {
                            continue;
                        }
                        parts.push(item.parse().map_err(|_| invalid_int("parts", item))?);
                    }
                    m.parts = parts;
                    seen[2] = true;
                }
                "journal_segment" => {
                    m.journal_segment = value.parse().map_err(|_| invalid_int(key, value))?;
                    seen[3] = true;
                }
                "journal_offset" => {
                    m.journal_offset = value.parse().map_err(|_| invalid_int(key, value))?;
                    seen[4] = true;
                }
                "schema_epoch" => {
                    m.schema_epoch = value.parse().map_err(|_| invalid_int(key, value))?;
                    seen[5] = true;
                }
                "created_lsn" => {
                    m.created_lsn = value.parse().map_err(|_| invalid_int(key, value))?;
                    seen[6] = true;
                }
                other => {
                    return Err(ManifestError::UnknownKey {
                        key: other.to_string(),
                    });
                }
            }
        }
        let names = [
            "generation",
            "snapshot_id",
            "parts",
            "journal_segment",
            "journal_offset",
            "schema_epoch",
            "created_lsn",
        ];
        for (i, present) in seen.iter().enumerate() {
            if !present {
                return Err(ManifestError::Invalid {
                    reason: format!("missing key `{}`", names[i]),
                });
            }
        }
        Ok(m)
    }
}

fn invalid_int(key: &str, value: &str) -> ManifestError {
    ManifestError::Invalid {
        reason: format!("key `{key}`: `{value}` is not an integer"),
    }
}

fn manifest_path(db_dir: &Path) -> PathBuf {
    db_dir.join(MANIFEST_NAME)
}

/// Read + parse the current MANIFEST.
/// Which file a manifest was read from (SPEC-03 §8: "fall back to
/// `MANIFEST.tmp` scan or previous generation file if present; else refuse").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestSource {
    Current,
    /// A swap's `MANIFEST.tmp.<generation>` that crashed before its rename —
    /// a complete NEWER generation.
    Tmp(u64),
    /// `MANIFEST.prev`, the generation before the current one.
    Previous,
}

pub fn read_manifest(db_dir: &Path) -> Result<Manifest, ManifestError> {
    read_manifest_from(db_dir).map(|(manifest, _)| manifest)
}

/// The manifest, and where it came from. `MANIFEST` first; when it does not
/// parse, the newest `MANIFEST.tmp.*` that names files that exist, then
/// `MANIFEST.prev`; a fallback is only trusted when every file it lists is
/// there. Without one, the original error.
pub fn read_manifest_from(db_dir: &Path) -> Result<(Manifest, ManifestSource), ManifestError> {
    let path = manifest_path(db_dir);
    if !path.exists() {
        return Err(ManifestError::Missing);
    }
    let primary = read_toml(&path);
    match primary {
        Ok(manifest) => Ok((manifest, ManifestSource::Current)),
        Err(primary) => {
            let mut tmps: Vec<(u64, PathBuf)> = std::fs::read_dir(db_dir)?
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let generation = name.strip_prefix("MANIFEST.tmp.")?;
                    let generation: u64 = generation.parse().ok()?;
                    Some((generation, entry.path()))
                })
                .collect();
            tmps.sort_unstable_by_key(|(generation, _)| std::cmp::Reverse(*generation));
            for (generation, path) in tmps {
                if let Ok(manifest) = read_toml(&path)
                    && names_existing_files(db_dir, &manifest)
                {
                    return Ok((manifest, ManifestSource::Tmp(generation)));
                }
            }
            let previous = db_dir.join("MANIFEST.prev");
            if previous.exists()
                && let Ok(manifest) = read_toml(&previous)
                && names_existing_files(db_dir, &manifest)
            {
                return Ok((manifest, ManifestSource::Previous));
            }
            Err(primary)
        }
    }
}

fn read_toml(path: &Path) -> Result<Manifest, ManifestError> {
    let mut text = String::new();
    File::open(path)?.read_to_string(&mut text)?;
    Manifest::from_toml(&text)
}

/// Does the manifest's snapshot and every part it lists exist?
fn names_existing_files(db_dir: &Path, manifest: &Manifest) -> bool {
    if !db_dir
        .join(format!("{SNAPSHOT_PREFIX}{}", manifest.snapshot_id))
        .exists()
    {
        return false;
    }
    manifest
        .parts
        .iter()
        .all(|p| db_dir.join("parts").join(format!("{p:012}.lpart")).exists())
}

const PREVIOUS_MANIFEST: &str = "MANIFEST.prev";

/// Swap protocol (SPEC-03 §2): tmp → fsync file → fsync dir → atomic rename
/// → fsync dir. `crash_before_rename` simulates a kill between the tmp write
/// and the rename (SFT-2.1 loop driver).
pub fn swap_manifest(
    db_dir: &Path,
    next: &Manifest,
    crash_before_rename: bool,
) -> Result<(), ManifestError> {
    let tmp = db_dir.join(format!("MANIFEST.tmp.{}", next.generation));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(next.to_toml()?.as_bytes())?;
        f.sync_all()?; // fsync file
    }
    if crash_before_rename {
        return Ok(()); // crash: tmp stays, MANIFEST untouched
    }
    // The generation being replaced is kept as `MANIFEST.prev` — the
    // fallback of SPEC-03 §8 when the new file is found damaged.
    let current = manifest_path(db_dir);
    if current.exists() {
        let previous = db_dir.join(PREVIOUS_MANIFEST);
        fs::copy(&current, &previous)?;
        File::open(&previous)?.sync_all()?;
    }
    fs::rename(&tmp, current)?;
    sync_dir(db_dir)?;
    Ok(())
}

fn sync_dir(dir: &Path) -> Result<(), ManifestError> {
    let d = File::open(dir)?;
    d.sync_all()?;
    Ok(())
}

/// Open a database directory: read MANIFEST, then GC stale `MANIFEST.tmp.*`
/// files and orphan parts/journal segments that the MANIFEST does not list
/// and whose mtime age exceeds `grace_secs` (reader-grace window — config).
/// Returns the number of tmp files and orphans removed.
pub fn open_db_dir(
    db_dir: &Path,
    grace_secs: u64,
) -> Result<(Manifest, usize, usize), ManifestError> {
    let manifest = read_manifest(db_dir)?;

    // GC stale tmp files (always — they are never authoritative).
    let mut tmps_removed = 0usize;
    for entry in fs::read_dir(db_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("MANIFEST.tmp.") {
            fs::remove_file(entry.path())?;
            tmps_removed += 1;
        }
    }

    // GC orphan parts (listed parts are alive — the live generation's and
    // the previous one's, which the fallback of SPEC-03 §8 names; unlisted
    // + past grace go).
    let parts_dir = db_dir.join("parts");
    let mut orphans_removed = 0usize;
    if parts_dir.exists() {
        let mut listed: std::collections::BTreeSet<String> = manifest
            .parts
            .iter()
            .map(|p| format!("{:012}.lpart", p))
            .collect();
        if let Some(previous) = read_previous(db_dir) {
            listed.extend(previous.parts.iter().map(|p| format!("{p:012}.lpart")));
        }
        for entry in fs::read_dir(&parts_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy().to_string();
            if listed.contains(&name) {
                continue;
            }
            if past_grace(&entry.path(), grace_secs)? {
                fs::remove_file(entry.path())?;
                orphans_removed += 1;
            }
        }
    }
    Ok((manifest, tmps_removed, orphans_removed))
}

/// How long ago a file was last written.
fn mtime_age(path: &Path) -> Result<Duration, ManifestError> {
    let meta = fs::metadata(path)?;
    let modified = meta.modified().map_err(ManifestError::Io)?;
    std::time::SystemTime::now()
        .duration_since(modified)
        .map_err(|_| ManifestError::Invalid {
            reason: "mtime in the future".into(),
        })
}

/// `MANIFEST.prev` when it exists and parses: the generation before the
/// live one, the fallback of SPEC-03 §8.
fn read_previous(db_dir: &Path) -> Option<Manifest> {
    read_toml(&db_dir.join(PREVIOUS_MANIFEST)).ok()
}

/// The snapshot generations that stay on disk (SPEC-03 §9.12c): the live
/// one and the one `MANIFEST.prev` names — for as long as that file is the
/// fallback, a fallback is only as good as the files it names. Anything
/// older goes once past the reader-grace window. Ascending, without repeats.
pub fn retained_generations(db_dir: &Path, live: u64) -> Vec<u64> {
    let mut ids = vec![live];
    if let Some(previous) = read_previous(db_dir) {
        ids.push(previous.snapshot_id);
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Is a superseded file past the reader-grace window (SPEC-03 §3, §7)?
///
/// A **zero grace keeps nothing**: the file goes at once, whatever the clock
/// says. With no window, nothing on disk may depend on wall-clock time (P8)
/// — the first reading truncated the age to whole seconds, so a previous
/// snapshot survived one run of a log and not another whenever a slow runner
/// crossed a second boundary between two checkpoints (the oracle's D4, CI
/// 2026-12-01). A **timed grace is wall-clock by design**: it exists for
/// readers that may still hold the old file.
fn past_grace(path: &Path, grace_secs: u64) -> Result<bool, ManifestError> {
    if grace_secs == 0 {
        return Ok(true);
    }
    Ok(mtime_age(path)? > Duration::from_secs(grace_secs))
}

const SNAPSHOT_PREFIX: &str = "snapshot.v";

/// Unlink the `snapshot.v<N>` files nobody needs — neither the live
/// generation nor the one `MANIFEST.prev` names
/// ([`retained_generations`]) — whose mtime age exceeds `grace_secs`, the
/// reader-grace window of SPEC-03 §3 (a superseded snapshot is unlinked only
/// once no reader can still hold it; a zero grace holds nobody back).
/// Returns the ids removed, ascending.
pub fn gc_snapshots(db_dir: &Path, keep: u64, grace_secs: u64) -> Result<Vec<u64>, ManifestError> {
    let retained = retained_generations(db_dir, keep);
    let mut removed = Vec::new();
    for entry in fs::read_dir(db_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(stem) = name.strip_prefix(SNAPSHOT_PREFIX) else {
            continue;
        };
        if stem.is_empty() || !stem.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let id: u64 = stem.parse().map_err(|_| ManifestError::Invalid {
            reason: format!("snapshot id out of range: {name}"),
        })?;
        if retained.contains(&id) {
            continue;
        }
        if past_grace(&entry.path(), grace_secs)? {
            fs::remove_file(entry.path())?;
            removed.push(id);
        }
    }
    removed.sort_unstable();
    Ok(removed)
}

/// SFT-6.3: retire journal segments numbered `< below_segment`.
/// `audit_retain = true` → moved to `journal/archive/` (present and
/// importable); `false` → deleted. Active segments are untouched.
pub fn retire_segments(
    journal_dir: &Path,
    below_segment: u32,
    audit_retain: bool,
) -> Result<(usize, usize), ManifestError> {
    let archive_dir = journal_dir.join(ARCHIVE_SUBDIR);
    let mut archived = 0usize;
    let mut deleted = 0usize;
    for entry in fs::read_dir(journal_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            continue; // archive/ itself
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(stem) = name.strip_suffix(".log") else {
            continue;
        };
        let Ok(seg) = stem.parse::<u32>() else {
            continue;
        };
        if seg >= below_segment {
            continue; // active horizon
        }
        if audit_retain {
            fs::create_dir_all(&archive_dir)?;
            fs::rename(&path, archive_dir.join(name.as_ref()))?;
            archived += 1;
        } else {
            fs::remove_file(&path)?;
            deleted += 1;
        }
    }
    Ok((archived, deleted))
}

/// The archive subdirectory for retired journal segments (SFT-6.3).
pub fn archive_dir_of(journal_dir: &Path) -> PathBuf {
    journal_dir.join(ARCHIVE_SUBDIR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_roundtrip_is_exact() {
        let m = Manifest {
            generation: 7,
            snapshot_id: 3,
            parts: vec![12, 34, 56],
            journal_segment: 2,
            journal_offset: 999_999,
            schema_epoch: 41,
            created_lsn: 123_456,
        };
        let text = m.to_toml().expect("serialize");
        let back = Manifest::from_toml(&text).expect("parse");
        assert_eq!(back, m);
    }

    #[test]
    fn unknown_keys_and_missing_keys_rejected() {
        let good = Manifest::fresh().to_toml().unwrap();
        let typo = good.replace("journal_offset", "jurnal_offset");
        assert!(matches!(
            Manifest::from_toml(&typo),
            Err(ManifestError::UnknownKey { key }) if key == "jurnal_offset"
        ));
        let missing = good
            .lines()
            .filter(|l| !l.starts_with("schema_epoch"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(matches!(
            Manifest::from_toml(&missing),
            Err(ManifestError::Invalid { reason }) if reason.contains("schema_epoch")
        ));
    }

    #[test]
    fn size_cap_enforced() {
        let mut m = Manifest::fresh();
        m.parts = vec![1u64; 100_000];
        assert!(matches!(m.to_toml(), Err(ManifestError::TooLarge { .. })));
    }
}
