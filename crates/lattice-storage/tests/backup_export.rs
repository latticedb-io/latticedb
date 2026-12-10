//! T-407, storage half — a database export (SPEC-02 §12.28, §12.42; DEC-42):
//! the file form is pinned by a literal golden, only the live set is
//! exported, every damage is refused by name, a destination is never
//! overwritten, and the exported journal is importable — the sealed
//! segments present (SFT-6.3, in DEC-28's reading).

use lattice_core::arrays::GraphArrays;
use lattice_core::ids::NodeIdSpace;
use lattice_storage::backup::{
    BackupError, EXPORT_FORMAT, EXPORT_NAME, EXPORT_VERSION, ExportManifest, copy_verified,
    export_dir, verify_dir,
};
use lattice_storage::crc32c::crc32c_of;
use lattice_storage::journal::{self, JournalWriter, RecordKind};
use lattice_storage::machine::{self, MachineFacts};
use lattice_storage::manifest::{Manifest, swap_manifest};
use lattice_storage::snapshot::encode_snapshot;
use std::fs;
use std::path::Path;

/// A scratch directory (TASKS.md T-525): never a name that exists,
/// removed when the test that owns it passes, kept when it fails.
fn tmpdir(name: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::new(&format!("backup-{name}"))
}

/// CRC-32C's published check value: `"123456789"` → `e3069283`.
const PART_ONE: &[u8] = b"123456789";
const PART_TWO: &[u8] = b"the second part's bytes";
const TXNS: u64 = 12;

/// A database directory as an export finds one: a MANIFEST, a snapshot with
/// its sidecar, two listed parts, a journal of several segments.
fn database(name: &str) -> latticedb_tests::scratch::Scratch {
    let db = tmpdir(name);
    {
        let mut writer = JournalWriter::create(&db.join("journal"), 160).expect("journal");
        for i in 1..=TXNS {
            writer
                .write_txn(
                    i,
                    &[(
                        RecordKind::AddVertex,
                        format!("vertex-{i}-payload").as_bytes(),
                    )],
                )
                .expect("txn");
        }
        writer.sync().expect("sync");
    }
    fs::create_dir_all(db.join("parts")).unwrap();
    fs::write(db.join("parts").join("000000000001.lpart"), PART_ONE).unwrap();
    fs::write(db.join("parts").join("000000000002.lpart"), PART_TWO).unwrap();
    let arrays = GraphArrays::new(NodeIdSpace::new());
    let snapshot = encode_snapshot(7, 3, 41, &arrays, &[], &[]);
    fs::write(db.join("snapshot.v1"), &snapshot).unwrap();
    machine::write_machine(&db, 1, &MachineFacts::default()).expect("sidecar");
    swap_manifest(
        &db,
        &Manifest {
            generation: 4,
            snapshot_id: 1,
            parts: vec![1, 2],
            journal_segment: 1,
            journal_offset: 30,
            schema_epoch: 3,
            created_lsn: 41,
        },
        false,
    )
    .expect("manifest");
    db
}

/// What a live database directory also holds, and an export must leave
/// behind: its lock, the MANIFEST fallbacks, superseded files, a part the
/// MANIFEST does not list, a journal moved aside or retired.
const TRANSIENTS: [&str; 9] = [
    "LOCK",
    "MANIFEST.prev",
    "MANIFEST.tmp.5",
    "snapshot.v0",
    "machine.v0",
    "parts/000000000009.lpart",
    "journal/quarantine/000000000000.log",
    "journal/archive/000000000000.log",
    "EXPORT.tmp",
];

fn with_transients(db: &Path) {
    fs::write(db.join("LOCK"), b"").unwrap();
    fs::copy(db.join("MANIFEST"), db.join("MANIFEST.prev")).unwrap();
    fs::write(db.join("MANIFEST.tmp.5"), b"generation = 5\n").unwrap();
    fs::write(db.join("snapshot.v0"), b"superseded").unwrap();
    fs::write(db.join("machine.v0"), b"superseded sidecar").unwrap();
    fs::write(
        db.join("parts").join("000000000009.lpart"),
        b"not in the MANIFEST",
    )
    .unwrap();
    fs::create_dir_all(db.join("journal").join("quarantine")).unwrap();
    fs::write(
        db.join("journal")
            .join("quarantine")
            .join("000000000000.log"),
        b"moved aside",
    )
    .unwrap();
    fs::create_dir_all(db.join("journal").join("archive")).unwrap();
    fs::write(
        db.join("journal").join("archive").join("000000000000.log"),
        b"retired",
    )
    .unwrap();
    fs::write(db.join("EXPORT.tmp"), b"half an export").unwrap();
}

/// A database and a good export of it.
fn good_export(
    name: &str,
) -> (
    latticedb_tests::scratch::Scratch,
    latticedb_tests::scratch::Scratch,
) {
    let db = database(name);
    with_transients(&db);
    let export = tmpdir(&format!("{name}-export"));
    export_dir(&db, &export).expect("export");
    (db, export)
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Every file under a directory, relative, sorted.
fn files_under(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(&path, root, out);
            } else {
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_string(),
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// Every committed txn of a journal: id, range, payloads.
fn txns_of(dir: &Path) -> Vec<(u64, u64, u64, Vec<Vec<u8>>)> {
    let mut out = Vec::new();
    journal::recover(&dir.join("journal"), |txn| {
        out.push((
            txn.txn_id,
            txn.first_lsn,
            txn.last_lsn,
            txn.records.iter().map(|r| r.payload.clone()).collect(),
        ));
    })
    .expect("journal replays");
    out
}

/// §12.42: the `EXPORT` file's bytes, for the fixture above — the form is
/// code-owned, and this is what pins it.
#[test]
fn the_export_form_is_pinned_by_a_golden() {
    let db = database("golden");
    with_transients(&db);
    let export = tmpdir("golden-export");
    let report = export_dir(&db, &export).expect("export");
    let text = fs::read_to_string(export.join(EXPORT_NAME)).unwrap();
    assert_eq!(text, GOLDEN, "the EXPORT file, byte for byte");
    assert_eq!(
        report.manifest,
        ExportManifest::parse(GOLDEN, Path::new(EXPORT_NAME)).expect("the golden parses"),
        "what was written is what parses"
    );
    assert_eq!((EXPORT_FORMAT, EXPORT_VERSION), ("latticedb.export", 1));
    // The CRC is Castagnoli's — its published check value.
    assert_eq!(crc32c_of(PART_ONE), 0xe306_9283);
    // Written whole: no temporary is left behind.
    assert!(!export.join("EXPORT.tmp").exists());
}

const GOLDEN: &str = "\
format = latticedb.export
version = 1
database_id = 7
generation = 4
snapshot_id = 1
created_lsn = 41
files = 14
bytes = 1595
list_crc = a5ccf55b
file = 120 a4a96261 MANIFEST
file = 132 970046a5 journal/000000000001.log
file = 148 1f39dae8 journal/000000000002.log
file = 148 c7e1ae3f journal/000000000003.log
file = 132 7e04aad6 journal/000000000004.log
file = 148 273cc7da journal/000000000005.log
file = 148 24c7a22e journal/000000000006.log
file = 132 3eb1d003 journal/000000000007.log
file = 150 6ac7dfa3 journal/000000000008.log
file = 149 16e18563 journal/000000000009.log
file = 32 48674bc7 machine.v1
file = 9 e3069283 parts/000000000001.lpart
file = 23 a21fd107 parts/000000000002.lpart
file = 124 21e33d6d snapshot.v1
";

/// Only the live set leaves: the MANIFEST, every segment, the snapshot's
/// sidecar, the listed parts, the snapshot — in path order, each byte-identical
/// to its source — and none of the transients.
#[test]
fn only_the_live_set_is_exported() {
    let (db, export) = good_export("live-set");
    let manifest = verify_dir(&export).expect("a good export verifies");
    let paths: Vec<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    let segments = journal::segments(&db.join("journal")).unwrap();
    assert!(segments.len() >= 3, "several segments");
    let mut expected = vec!["MANIFEST".to_string()];
    expected.extend(segments.iter().map(|s| format!("journal/{s:012}.log")));
    expected.extend(
        [
            "machine.v1",
            "parts/000000000001.lpart",
            "parts/000000000002.lpart",
            "snapshot.v1",
        ]
        .map(String::from),
    );
    assert_eq!(paths, expected, "path order");
    for transient in TRANSIENTS {
        assert!(
            !export.join(transient).exists(),
            "{transient} is the database's, not the export's"
        );
    }
    let mut listed: Vec<String> = manifest.files.iter().map(|f| f.path.clone()).collect();
    listed.push(EXPORT_NAME.to_string());
    listed.sort();
    assert_eq!(
        files_under(&export),
        listed,
        "the export is its list and nothing else"
    );
    for file in &manifest.files {
        assert_eq!(
            fs::read(export.join(&file.path)).unwrap(),
            fs::read(db.join(&file.path)).unwrap(),
            "{} is byte-identical",
            file.path
        );
    }
    assert_eq!(
        (
            manifest.database_id,
            manifest.generation,
            manifest.snapshot_id,
            manifest.created_lsn
        ),
        (7, 4, 1, 41),
        "the header names the database and the MANIFEST's standing"
    );
    assert_eq!(manifest.files.len(), 5 + segments.len());
    assert_eq!(
        manifest.bytes(),
        manifest.files.iter().map(|f| f.len).sum::<u64>()
    );
    assert_eq!(
        manifest.bytes(),
        files_under(&db)
            .iter()
            .filter(|f| expected.contains(f))
            .map(|f| fs::metadata(db.join(f)).unwrap().len())
            .sum::<u64>()
    );
}

/// A database whose snapshot has no sidecar (one written before SPEC-03
/// §9.12b) exports without one — the sidecar is optional on open.
#[test]
fn a_snapshot_without_a_sidecar_exports_without_one() {
    let db = database("no-sidecar");
    fs::remove_file(db.join("machine.v1")).unwrap();
    let export = tmpdir("no-sidecar-export");
    let report = export_dir(&db, &export).expect("export");
    assert!(!export.join("machine.v1").exists());
    assert_eq!(
        report.manifest.files.len(),
        4 + journal::segments(&db.join("journal")).unwrap().len()
    );
}

/// The source must be a database that reads: no MANIFEST, a damaged
/// snapshot, a part the MANIFEST lists and the directory lacks.
#[test]
fn a_source_that_does_not_read_is_refused_by_name() {
    let empty = tmpdir("empty");
    fs::create_dir_all(&empty).unwrap();
    assert!(matches!(
        export_dir(&empty, &tmpdir("x1")),
        Err(BackupError::Source { reason }) if reason.contains("MANIFEST")
    ));

    let db = database("damaged-source");
    fs::write(db.join("snapshot.v1"), b"not a snapshot").unwrap();
    assert!(matches!(
        export_dir(&db, &tmpdir("x2")),
        Err(BackupError::Source { reason }) if reason.starts_with("snapshot.v1:")
    ));

    let db = database("missing-part");
    fs::remove_file(db.join("parts").join("000000000002.lpart")).unwrap();
    let to = tmpdir("x3");
    assert_eq!(
        export_dir(&db, &to),
        Err(BackupError::File {
            file: "parts/000000000002.lpart".into(),
            reason: "missing".into()
        })
    );
    assert!(
        !to.join(EXPORT_NAME).exists(),
        "a failed export is not an export"
    );
}

/// A helper: the lines of an `EXPORT`, one replaced, written back.
fn rewrite<T, F>(export: &Path, edit: F) -> T
where
    F: FnOnce(&mut Vec<String>) -> T,
{
    let path = export.join(EXPORT_NAME);
    let text = fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let answer = edit(&mut lines);
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    answer
}

fn line_of(lines: &[String], key: &str) -> usize {
    lines
        .iter()
        .position(|l| l.starts_with(&format!("{key} = ")))
        .expect("the header key")
}

/// Replace a header line's whole text.
fn set(lines: &mut [String], key: &str, line: impl Into<String>) {
    let at = line_of(lines, key);
    lines[at] = line.into();
}

/// Every damage an export can suffer is refused, and named: a flipped byte,
/// a missing file, a truncated one, a longer one, a file nobody listed, a
/// torn `EXPORT`, a version from another build, a foreign text, no `EXPORT`
/// at all, a list whose CRC lies, a count that does not add up.
#[test]
fn verify_refuses_each_damage_by_name() {
    let (_, good) = good_export("refusals");
    let good_manifest = verify_dir(&good).expect("the good one verifies");
    let good_crc = format!("{:08x}", good_manifest.list_crc());
    let fresh = |name: &str| {
        let copy = tmpdir(name);
        copy_tree(&good, &copy);
        copy
    };
    let file = |name: &str, what: &str| {
        Err(BackupError::File {
            file: name.to_string(),
            reason: what.to_string(),
        })
    };

    // A flipped byte in a part: the CRC it has, and the one it should have.
    let export = fresh("flipped");
    let part = export.join("parts").join("000000000001.lpart");
    let mut bytes = fs::read(&part).unwrap();
    bytes[0] ^= 0x01;
    fs::write(&part, &bytes).unwrap();
    assert_eq!(
        verify_dir(&export),
        file(
            "parts/000000000001.lpart",
            &format!("CRC32C {:08x}, the EXPORT says e3069283", crc32c_of(&bytes))
        )
    );

    // A missing file.
    let export = fresh("missing");
    fs::remove_file(export.join("journal").join("000000000001.log")).unwrap();
    assert_eq!(
        verify_dir(&export),
        file("journal/000000000001.log", "missing")
    );

    // A truncated one, and a longer one.
    let export = fresh("truncated");
    let snapshot = export.join("snapshot.v1");
    let bytes = fs::read(&snapshot).unwrap();
    fs::write(&snapshot, &bytes[..bytes.len() - 1]).unwrap();
    assert_eq!(
        verify_dir(&export),
        file(
            "snapshot.v1",
            &format!(
                "length {}, the EXPORT says {}",
                bytes.len() - 1,
                bytes.len()
            )
        )
    );
    let export = fresh("lengthened");
    let mut bytes = fs::read(export.join("MANIFEST")).unwrap();
    let was = bytes.len();
    bytes.push(b'\n');
    fs::write(export.join("MANIFEST"), &bytes).unwrap();
    assert_eq!(
        verify_dir(&export),
        file(
            "MANIFEST",
            &format!("length {}, the EXPORT says {was}", was + 1)
        )
    );

    // A file nobody listed — anywhere in the tree.
    let export = fresh("unlisted");
    fs::write(export.join("journal").join("notes.txt"), b"stray").unwrap();
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::Unlisted {
            file: "journal/notes.txt".into()
        })
    );

    // A torn EXPORT: its last line cut mid-value.
    let export = fresh("torn");
    let text = fs::read_to_string(export.join(EXPORT_NAME)).unwrap();
    let lines = text.lines().count();
    fs::write(export.join(EXPORT_NAME), &text[..text.len() - 5]).unwrap();
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::Invalid {
            path: export.join(EXPORT_NAME),
            line: lines + 1,
            reason: "the file does not end with LF".into()
        })
    );
    // … and a header line gone.
    let export = fresh("no-list-crc");
    rewrite(&export, |lines| {
        lines.remove(line_of(lines, "list_crc"));
    });
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::Invalid {
            path: export.join(EXPORT_NAME),
            line: 0,
            reason: "no `list_crc` line".into()
        })
    );

    // A version from another build.
    let export = fresh("version");
    rewrite(&export, |lines| {
        set(lines, "version", "version = 2");
    });
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::Version {
            path: export.join(EXPORT_NAME),
            found: "2".into()
        })
    );

    // A foreign text where EXPORT should be.
    let export = fresh("foreign");
    fs::write(export.join(EXPORT_NAME), "hello = world\n").unwrap();
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::Invalid {
            path: export.join(EXPORT_NAME),
            line: 1,
            reason: "unknown key `hello`".into()
        })
    );
    let export = fresh("foreign-format");
    fs::write(export.join(EXPORT_NAME), "format = something.else\n").unwrap();
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::Invalid {
            path: export.join(EXPORT_NAME),
            line: 1,
            reason: "format `something.else`: not a LatticeDB export (`latticedb.export`)".into()
        })
    );

    // No EXPORT at all — a half-written temporary is not one.
    let export = fresh("absent");
    fs::rename(export.join(EXPORT_NAME), export.join("EXPORT.tmp")).unwrap();
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::NotAnExport {
            dir: export.to_path_buf()
        })
    );

    // A list whose CRC lies: one digit of it changed.
    let export = fresh("list-crc");
    let flip = |hex: &str| {
        let first = if hex.starts_with('0') { '1' } else { '0' };
        format!("{first}{}", &hex[1..])
    };
    let lying = flip(&good_crc);
    rewrite(&export, |lines| {
        set(lines, "list_crc", format!("list_crc = {lying}"));
    });
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::ListCrc {
            path: export.join(EXPORT_NAME),
            expected: lying,
            found: good_crc.clone()
        })
    );

    // A count that does not add up, and a byte total that does not.
    let files = good_manifest.files.len();
    let export = fresh("count");
    rewrite(&export, |lines| {
        set(lines, "files", format!("files = {}", files + 1));
    });
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::Invalid {
            path: export.join(EXPORT_NAME),
            line: 0,
            reason: format!(
                "`files` says {}, but there are {files} `file` lines",
                files + 1
            )
        })
    );
    let export = fresh("bytes");
    rewrite(&export, |lines| {
        set(lines, "bytes", "bytes = 1");
    });
    assert!(matches!(
        verify_dir(&export),
        Err(BackupError::Invalid { line: 0, reason, .. }) if reason.starts_with("`bytes` says 1, the files add up to")
    ));

    // Malformed values name their line.
    for (key, bad, why) in [
        (
            "files",
            "files = -1",
            "`files`: `-1` is not a natural number",
        ),
        (
            "list_crc",
            "list_crc = E3069283",
            "`list_crc`: `E3069283` is not 8 lowercase hex digits",
        ),
        (
            "version",
            "version = x",
            "`version`: `x` is not a natural number",
        ),
        (
            "files",
            "files = 1x",
            "`files`: `1x` is not a natural number",
        ),
        (
            "list_crc",
            "list_crc = e30692",
            "`list_crc`: `e30692` is not 8 lowercase hex digits",
        ),
    ] {
        let export = fresh("malformed");
        let line = rewrite(&export, |lines| {
            let at = line_of(lines, key);
            lines[at] = bad.to_string();
            at + 1
        });
        assert_eq!(
            verify_dir(&export),
            Err(BackupError::Invalid {
                path: export.join(EXPORT_NAME),
                line,
                reason: why.to_string()
            }),
            "{bad}"
        );
    }
    // An unknown key, a line that is not `key = value`, a file the list may
    // not name, a list out of order.
    let export = fresh("unknown-key");
    rewrite(&export, |lines| {
        lines.insert(4, "extra = 1".into());
    });
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::Invalid {
            path: export.join(EXPORT_NAME),
            line: 5,
            reason: "unknown key `extra`".into()
        })
    );
    let export = fresh("not-pairs");
    rewrite(&export, |lines| {
        set(lines, "bytes", "bytes 7");
    });
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::Invalid {
            path: export.join(EXPORT_NAME),
            line: 8,
            reason: "not `key = value`".into()
        })
    );
    let export = fresh("absolute-path");
    rewrite(&export, |lines| {
        let at = lines.len() - 2;
        let (_, tail) = lines[at].split_at("file = 000 00000000 ".len());
        lines[at] = format!("file = 000 00000000 /etc/passwd{tail}");
    });
    assert!(matches!(
        verify_dir(&export),
        Err(BackupError::Invalid { line, reason, .. }) if line > 9 && reason.ends_with("is not a relative file of the export")
    ));
    let export = fresh("repeated-key");
    rewrite(&export, |lines| {
        lines.insert(1, "version = 1".into());
    });
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::Invalid {
            path: export.join(EXPORT_NAME),
            line: 3,
            reason: "`version` is given twice".into()
        })
    );
}

/// An export never overwrites: a destination that holds anything is refused
/// and left as it was; an empty one is taken.
#[test]
fn an_export_never_overwrites_a_directory() {
    let db = database("destination");
    let taken = tmpdir("taken");
    fs::create_dir_all(&taken).unwrap();
    fs::write(taken.join("keep.txt"), b"kept").unwrap();
    let files_before = files_under(&taken);
    assert_eq!(
        export_dir(&db, &taken),
        Err(BackupError::Destination {
            dir: taken.to_path_buf(),
            reason: "it exists and is not empty — an export never overwrites".into()
        })
    );
    assert_eq!(files_under(&taken), files_before);
    let empty = tmpdir("empty-destination");
    fs::create_dir_all(&empty).unwrap();
    export_dir(&db, &empty).expect("an empty destination is taken");
    assert!(empty.join(EXPORT_NAME).exists());
}

/// A verified export restores whole, without its `EXPORT`; a restore never
/// writes over a directory; a file that changed between the verification
/// and the copy is refused, never restored.
#[test]
fn a_restore_copies_the_verified_files_and_nothing_else() {
    let (_, export) = good_export("restore");
    let manifest = verify_dir(&export).expect("good");
    let to = tmpdir("restored");
    copy_verified(&export, &manifest, &to).expect("restore");
    let mut expected: Vec<String> = manifest.files.iter().map(|f| f.path.clone()).collect();
    expected.sort();
    assert_eq!(
        files_under(&to),
        expected,
        "the listed files, and no EXPORT"
    );
    for file in &manifest.files {
        assert_eq!(
            fs::read(to.join(&file.path)).unwrap(),
            fs::read(export.join(&file.path)).unwrap()
        );
    }
    assert_eq!(
        copy_verified(&export, &manifest, &to),
        Err(BackupError::Destination {
            dir: to.to_path_buf(),
            reason: "it exists — a restore never writes over a directory".into()
        })
    );

    let export = {
        let copy = tmpdir("restore-changed");
        copy_tree(&export, &copy);
        copy
    };
    let manifest = verify_dir(&export).expect("good");
    let part = export.join("parts").join("000000000002.lpart");
    let mut bytes = fs::read(&part).unwrap();
    bytes[0] ^= 0x80;
    fs::write(&part, &bytes).unwrap();
    let to = tmpdir("restore-refused");
    assert!(matches!(
        copy_verified(&export, &manifest, &to),
        Err(BackupError::File { file, reason }) if file == "parts/000000000002.lpart" && reason.starts_with("it changed")
    ));
}

/// SFT-6.3, the export's half (DEC-28's reading): every segment the
/// database holds is in the export — the sealed ones among them — and the
/// exported journal replays to the same transactions.
#[test]
fn sft_6_3_the_sealed_segments_are_present_and_importable() {
    let (db, export) = good_export("sft-6-3");
    let segments = journal::segments(&db.join("journal")).unwrap();
    assert!(
        segments.len() >= 3,
        "several segments, sealed ones among them"
    );
    assert_eq!(
        journal::segments(&export.join("journal")).unwrap(),
        segments,
        "every segment is in the export"
    );
    let txns = txns_of(&export);
    assert_eq!(txns.len(), TXNS as usize);
    assert_eq!(txns, txns_of(&db), "the exported journal replays the same");
    assert_eq!(txns.last().map(|t| t.0), Some(TXNS));
}

/// The file list is checked as a list: its order, the paths it may name —
/// never `EXPORT` itself, never a path that leaves the export — and a
/// listed file is a file.
#[test]
fn the_file_list_is_checked_as_a_list() {
    let (_, good) = good_export("list");
    let manifest = verify_dir(&good).expect("the good one verifies");
    let fresh = |name: &str| {
        let copy = tmpdir(name);
        copy_tree(&good, &copy);
        copy
    };
    let count = manifest.files.len();

    // Two lines swapped: every file is still there and whole — the list is not.
    let export = fresh("swapped");
    // (Line numbers are one-based: the last file's is the file's last.)
    let last = rewrite(&export, |lines| {
        let last = lines.len();
        lines.swap(last - 1, last - 2);
        last
    });
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::Invalid {
            path: export.join(EXPORT_NAME),
            line: 0,
            reason: "the `file` lines are not in strict path order".into()
        })
    );

    // The last line is the last file's; its path may not be these.
    let file = &manifest.files[count - 1];
    for bad in [
        "EXPORT",
        "../etc/passwd",
        "journal/../MANIFEST",
        "journal//x.log",
        "",
    ] {
        let export = fresh("bad-path");
        rewrite(&export, |lines| {
            lines[last - 1] = format!("file = {} {:08x} {bad}", file.len, file.crc);
        });
        assert_eq!(
            verify_dir(&export),
            Err(BackupError::Invalid {
                path: export.join(EXPORT_NAME),
                line: last,
                reason: format!("`{bad}` is not a relative file of the export")
            }),
            "{bad:?}"
        );
    }

    // A CRC written in upper case is not the form, though it names the same
    // value: the list would still verify — and is refused all the same.
    let export = fresh("upper-case");
    let upper = format!("{:08X}", file.crc);
    rewrite(&export, |lines| {
        lines[last - 1] = format!("file = {} {upper} {}", file.len, file.path);
    });
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::Invalid {
            path: export.join(EXPORT_NAME),
            line: last,
            reason: format!("`{upper}` is not 8 lowercase hex digits")
        })
    );

    // A directory where a listed file should be.
    let export = fresh("directory");
    let segment = export.join("journal").join("000000000001.log");
    fs::remove_file(&segment).unwrap();
    fs::create_dir(&segment).unwrap();
    assert_eq!(
        verify_dir(&export),
        Err(BackupError::File {
            file: "journal/000000000001.log".into(),
            reason: "not a regular file".into()
        })
    );
}
