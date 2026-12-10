//! T-313 storage seams the kernel's sequencing point and checkpoint use:
//!
//! - `write_txn`: one call writes BEGIN + records + COMMIT and hands back
//!   every record's LSN plus the txn range.
//! - `rotate`: a checkpoint starts a new segment; LSNs stay continuous
//!   across segments (SPEC-03 §6).
//! - `gc_snapshots`: superseded snapshots go once past the reader grace.

use lattice_storage::journal::{JournalWriter, RecordKind, TxnLsns};
use lattice_storage::manifest::{Manifest, gc_snapshots, open_db_dir};
use std::path::Path;
use std::time::Duration;

/// A scratch directory (TASKS.md T-525): never a name that exists,
/// removed when the test that owns it passes, kept when it fails.
fn test_dir(name: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::new(&format!("storage-{name}"))
}

/// One committed txn: `(first_lsn, last_lsn, data records)`.
type CommittedTxn = (u64, u64, Vec<(RecordKind, Vec<u8>)>);

fn committed(dir: &Path) -> Vec<CommittedTxn> {
    let mut out = Vec::new();
    lattice_storage::journal::recover(&dir.join("journal"), |txn| {
        out.push((
            txn.first_lsn,
            txn.last_lsn,
            txn.records
                .iter()
                .filter(|r| r.kind != RecordKind::Commit)
                .map(|r| (r.kind, r.payload.clone()))
                .collect(),
        ));
    })
    .expect("journal recovers");
    out
}

#[test]
fn write_txn_is_one_call_one_range_and_reports_every_lsn() {
    let dir = test_dir("write_txn");
    let mut journal = JournalWriter::create(&dir.join("journal"), 1 << 20).expect("create");

    let first = journal
        .write_txn(
            1,
            &[
                (RecordKind::AddVertex, b"v"),
                (RecordKind::SetAttr, b"a"),
                (RecordKind::SetAttr, b"b"),
            ],
        )
        .expect("txn 1");
    assert_eq!(
        first,
        TxnLsns {
            first: 1,
            last: 5,
            records: vec![2, 3, 4]
        }
    );
    // An empty txn is still a well-formed BEGIN/COMMIT pair.
    let empty = journal.write_txn(2, &[]).expect("txn 2");
    assert_eq!(
        empty,
        TxnLsns {
            first: 6,
            last: 7,
            records: vec![]
        }
    );
    journal.sync().expect("sync");

    assert_eq!(
        committed(&dir),
        vec![
            (
                1,
                5,
                vec![
                    (RecordKind::AddVertex, b"v".to_vec()),
                    (RecordKind::SetAttr, b"a".to_vec()),
                    (RecordKind::SetAttr, b"b".to_vec())
                ]
            ),
            (6, 7, vec![]),
        ],
        "payloads are opaque and preserved byte-for-byte"
    );
}

#[test]
fn rotate_starts_a_new_segment_with_continuous_lsns() {
    let dir = test_dir("rotate");
    let mut journal = JournalWriter::create(&dir.join("journal"), 1 << 20).expect("create");
    journal
        .write_txn(1, &[(RecordKind::AddVertex, b"a")])
        .expect("txn 1");
    assert_eq!(journal.segment(), 1);
    journal.rotate().expect("rotate");
    assert_eq!(journal.segment(), 2);
    let after = journal
        .write_txn(2, &[(RecordKind::AddVertex, b"b")])
        .expect("txn 2");
    assert_eq!(
        after.first, 4,
        "the LSN sequence did not restart with the segment"
    );
    journal.sync().expect("sync");
    drop(journal);

    let (reopened, info) = JournalWriter::open(&dir.join("journal"), 1 << 20).expect("reopen");
    assert_eq!(info.segments, 2);
    assert_eq!(info.last_lsn, 6);
    assert_eq!(
        reopened.segment(),
        2,
        "appends continue in the newest segment"
    );
    assert_eq!(committed(&dir).len(), 2);
}

#[test]
fn superseded_snapshots_go_once_past_the_reader_grace() {
    let dir = test_dir("gc_snapshots");
    std::fs::create_dir_all(&dir).unwrap();
    let touch = |id: u64, age: Duration| {
        let path = dir.join(format!("snapshot.v{id}"));
        std::fs::write(&path, b"snapshot").unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        let when = std::time::SystemTime::now() - age;
        file.set_modified(when).expect("set mtime");
    };
    touch(1, Duration::from_secs(600));
    touch(2, Duration::from_secs(600));
    touch(3, Duration::from_secs(2));
    // Not a snapshot: never touched.
    std::fs::write(dir.join("snapshot.vx"), b"x").unwrap();

    // Grace 10 s: v1 is past it, v3 is not, v2 is the live one.
    assert_eq!(gc_snapshots(dir.path(), 2, 10).unwrap(), vec![1]);
    assert!(dir.join("snapshot.v2").is_file());
    assert!(dir.join("snapshot.v3").is_file());
    assert!(
        dir.join("snapshot.vx").is_file(),
        "unrelated files are left alone"
    );
    // Grace 1 s: now v3 goes too.
    assert_eq!(gc_snapshots(dir.path(), 2, 1).unwrap(), vec![3]);
    assert!(
        dir.join("snapshot.v2").is_file(),
        "the live snapshot always stays"
    );
    assert_eq!(
        gc_snapshots(dir.path(), 2, 0).unwrap(),
        // Said plainly: `latticedb_tests` brings `serde_json`, whose
        // `u64 == Value` leaves an empty `vec![]` two ways to read.
        Vec::<u64>::new(),
        "nothing left to remove"
    );
}

/// SPEC-03 §3 with P8: a zero reader grace keeps nothing — a superseded
/// snapshot goes at once, whether it was written a millisecond or a minute
/// ago. (2026-12-01, CI: the age was truncated to whole seconds, so on a slow
/// runner a previous snapshot survived one run of a log and not the other —
/// the oracle's D4.)
#[test]
fn a_zero_grace_removes_at_once_whatever_the_clock_says() {
    let dir = test_dir("gc_snapshots_zero_grace");
    std::fs::create_dir_all(&dir).unwrap();
    let touch = |id: u64, age: Duration| {
        let path = dir.join(format!("snapshot.v{id}"));
        std::fs::write(&path, b"snapshot").unwrap();
        if age.is_zero() {
            return;
        }
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::now() - age)
            .expect("set mtime");
    };
    touch(1, Duration::from_millis(500));
    touch(2, Duration::ZERO);
    touch(3, Duration::from_millis(500));
    assert_eq!(
        gc_snapshots(dir.path(), 2, 0).unwrap(),
        vec![1, 3],
        "both superseded snapshots go now"
    );
    assert!(dir.join("snapshot.v2").is_file(), "the live one stays");
}

/// A timed grace is read in full, not truncated to whole seconds: a file
/// 1.5 s old is past a grace of 1 s (the truncated age said 1 — not past).
#[test]
fn a_timed_grace_is_read_in_full_not_truncated_to_seconds() {
    let dir = test_dir("gc_snapshots_timed_grace");
    std::fs::create_dir_all(&dir).unwrap();
    let touch = |id: u64, age: Duration| {
        let path = dir.join(format!("snapshot.v{id}"));
        std::fs::write(&path, b"snapshot").unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::now() - age)
            .expect("set mtime");
    };
    touch(1, Duration::from_millis(1_500));
    touch(2, Duration::ZERO);
    touch(3, Duration::from_millis(900));
    assert_eq!(
        gc_snapshots(dir.path(), 2, 1).unwrap(),
        vec![1],
        "past a second in full, not in the truncated reading"
    );
    assert!(dir.join("snapshot.v3").is_file(), "not past it yet");
}

/// SPEC-03 §8 with §9.12c: the generation `MANIFEST.prev` names stays on
/// disk — a fallback is only as good as the files it names — while anything
/// older goes. (Found by CI, 2026-12-01: with a zero reader grace the
/// previous snapshot went at once, and the fallback of SFT-8.3 had nothing
/// left to fall back to.)
#[test]
fn the_generation_the_previous_manifest_names_stays() {
    let dir = test_dir("gc_snapshots_previous_generation");
    std::fs::create_dir_all(&dir).unwrap();
    for id in 1..=4 {
        std::fs::write(dir.join(format!("snapshot.v{id}")), b"snapshot").unwrap();
    }
    let previous = Manifest {
        snapshot_id: 2,
        ..Manifest::fresh()
    };
    std::fs::write(dir.join("MANIFEST.prev"), previous.to_toml().expect("toml")).unwrap();

    // Live is 3: 3 and the previous generation's 2 stay; 1 and 4 are nobody's.
    assert_eq!(gc_snapshots(dir.path(), 3, 0).unwrap(), vec![1, 4]);
    assert!(dir.join("snapshot.v2").is_file(), "the fallback's snapshot");
    assert!(dir.join("snapshot.v3").is_file(), "the live one");

    // The next swap moved the fallback on to 3: now 2 is nobody's.
    let previous = Manifest {
        snapshot_id: 3,
        ..Manifest::fresh()
    };
    std::fs::write(dir.join("MANIFEST.prev"), previous.to_toml().expect("toml")).unwrap();
    assert_eq!(gc_snapshots(dir.path(), 4, 0).unwrap(), vec![2]);
    assert!(dir.join("snapshot.v3").is_file(), "now the fallback's");
}

/// The previous generation is kept whole — its parts too: after a swap
/// that dropped merged inputs, the inputs stay for as long as
/// `MANIFEST.prev` names them; a true orphan goes (zero grace).
#[test]
fn the_previous_generations_parts_stay_with_its_snapshot() {
    let dir = test_dir("open_db_dir_previous_generation");
    std::fs::create_dir_all(dir.join("parts")).unwrap();
    let write = |name: &str| {
        std::fs::write(dir.join("parts").join(name), b"part").unwrap();
    };
    // Inputs 1 and 2 were merged into 3; 4 was never anything's.
    write("000000000001.lpart");
    write("000000000002.lpart");
    write("000000000003.lpart");
    write("000000000004.lpart");
    std::fs::write(dir.join("snapshot.v2"), b"snapshot").unwrap();
    std::fs::write(dir.join("snapshot.v3"), b"snapshot").unwrap();
    let generation = |generation: u64, snapshot_id: u64, parts: &[u64]| Manifest {
        generation,
        snapshot_id,
        parts: parts.to_vec(),
        ..Manifest::fresh()
    };
    std::fs::write(
        dir.join("MANIFEST.prev"),
        generation(2, 2, &[1, 2]).to_toml().unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("MANIFEST"),
        generation(3, 3, &[3]).to_toml().unwrap(),
    )
    .unwrap();

    let (_live, _tmps, orphans) = open_db_dir(&dir, 0).expect("open");
    assert_eq!(orphans, 1, "only the true orphan goes");
    assert!(
        dir.join("parts/000000000001.lpart").is_file(),
        "a fallback's part"
    );
    assert!(
        dir.join("parts/000000000002.lpart").is_file(),
        "a fallback's part"
    );
    assert!(
        dir.join("parts/000000000003.lpart").is_file(),
        "the live one"
    );
    assert!(!dir.join("parts/000000000004.lpart").exists(), "the orphan");
}
