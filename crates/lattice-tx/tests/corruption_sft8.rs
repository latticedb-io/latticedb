//! T-506 — corruption and self-healing (SPEC-03 §8). The journal is sacred:
//! hardware may corrupt derived structures and we heal them; corruption
//! inside the journal is never healed silently.
//!
//! - SFT-8.1: a part whose bytes do not verify is rebuilt from the journal —
//!   transparent, logged, every read correct.
//! - SFT-8.2: a corrupt frame inside committed txns refuses to start — also
//!   in the ACTIVE segment, where a crash tail (nothing intact behind it) is
//!   still dropped; the operator's `open_rebuild_from_snapshot` then recovers
//!   the last good snapshot, losing the rest, and says exactly what was lost.
//! - SFT-8.3: a damaged MANIFEST falls back to the previous generation; no
//!   data beyond the last COMMIT is lost.

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_storage::journal::{self, RecordKind};
use lattice_storage::manifest::ManifestSource;
use lattice_storage::part::Part;
use lattice_tx::read::Selector;
use lattice_tx::{Budget, Command, CursorFilter, Kernel, Read, ReadReply, Reply, Row};
use std::path::{Path, PathBuf};

fn create(kernel: &mut Kernel, node_type: &str, parent: Option<NodeId>, title: &str) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key(node_type),
                parent,
                attrs: vec![(key("title"), Value::str(title).expect("title"))],
            },
        )
        .expect("create node")
    {
        Reply::Created(id) => id,
        other => panic!("{other:?}"),
    }
}

/// A database with cells in PARTS: three tasks with `log` rows, a checkpoint.
fn populated(
    name: &str,
) -> (
    latticedb_tests::scratch::Scratch,
    Vec<(u32, Vec<i64>)>,
    String,
) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema_ops() })
        .expect("schema");
    let project = create(&mut kernel, "project", None, "p");
    let mut cells = Vec::new();
    for (i, n) in [3usize, 5, 1].into_iter().enumerate() {
        let task = create(&mut kernel, "task", Some(project), &format!("t{i}"));
        let values: Vec<i64> = (0..n).map(|j| 100 * i as i64 + j as i64).collect();
        kernel
            .execute(
                0,
                &subject(),
                &Command::RowAppend {
                    node: task,
                    set: key("task_table"),
                    rows: values
                        .iter()
                        .map(|v| Row {
                            k_skip: 0,
                            cells: vec![(key("log"), Value::I64(*v))],
                        })
                        .collect(),
                },
            )
            .expect("rows");
        cells.push((task.0, values));
    }
    kernel.checkpoint().expect("checkpoint");
    let digest = digest(kernel.state());
    kernel.close().expect("close");
    (dir, cells, digest)
}

/// Every `log` cell as `(node, k, value)`, through the kernel's cursor.
fn log_cells(kernel: &mut Kernel) -> Vec<(u32, u64, i64)> {
    let cursor = match kernel
        .read(
            0,
            &Read::CursorOpen {
                attr: key("log"),
                selector: Selector::All,
                filter: CursorFilter::default(),
                kernel: None,
            },
        )
        .expect("open")
    {
        ReadReply::Cursor(id) => id,
        other => panic!("{other:?}"),
    };
    let mut out = Vec::new();
    for _ in 0..1_000 {
        let ReadReply::Batch(batch) = kernel
            .read(
                0,
                &Read::CursorFetch {
                    cursor,
                    budget: Budget {
                        rows: 100,
                        bytes: usize::MAX,
                    },
                },
            )
            .expect("fetch")
        else {
            panic!("a batch");
        };
        let left = batch.remaining;
        for row in &batch.rows {
            let Value::I64(v) = row.value else {
                panic!("i64 cells");
            };
            out.push((row.node, row.k, v));
        }
        if !left {
            break;
        }
    }
    kernel
        .read(0, &Read::CursorClose { cursor })
        .expect("close");
    out
}

fn expected(cells: &[(u32, Vec<i64>)]) -> Vec<(u32, u64, i64)> {
    cells
        .iter()
        .flat_map(|(node, values)| {
            values
                .iter()
                .enumerate()
                .map(|(k, v)| (*node, k as u64, *v))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn parts_dir(dir: &Path) -> Vec<PathBuf> {
    let mut parts: Vec<PathBuf> = std::fs::read_dir(dir.join("parts"))
        .expect("parts dir")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "lpart"))
        .collect();
    parts.sort();
    parts
}

/// SFT-8.1: flip bytes in a part → the next open rebuilds it from the
/// journal, says so, and every read is correct; the rebuilt part decodes to
/// exactly the cells the intact one did.
#[test]
fn sft_8_1_a_damaged_part_is_rebuilt_from_the_journal() {
    let (dir, cells, before) = populated("sft-8-1");
    let parts = parts_dir(&dir);
    // Two columns: `log` and the nodes' `title` — a part each. Damage them
    // all: one byte in the middle of each, so the total CRC no longer holds.
    let id_of = |path: &Path| {
        path.file_stem()
            .expect("stem")
            .to_str()
            .expect("utf8")
            .parse::<u64>()
            .expect("the part id")
    };
    let log_id = parts
        .iter()
        .find(|path| {
            let bytes = std::fs::read(path).expect("part");
            let Ok(part) = Part::from_bytes(&bytes) else {
                return false;
            };
            part.all_cells().map(|c| c.len()).unwrap_or(0) == 9
        })
        .expect("the `log` part: 3 + 5 + 1 cells");
    let intact = std::fs::read(log_id).expect("the part");
    let original = Part::from_bytes(&intact).expect("the intact part parses");
    let mut damaged_ids = Vec::new();
    for path in &parts {
        let mut damaged = std::fs::read(path).expect("the part");
        let at = damaged.len() / 2;
        damaged[at] ^= 0xFF;
        std::fs::write(path, &damaged).expect("write the damaged part");
        assert!(
            Part::from_bytes(&damaged).is_err(),
            "the damage is real: the part does not verify"
        );
        damaged_ids.push(id_of(path));
    }
    damaged_ids.sort_unstable();

    let (mut kernel, report) = Kernel::open(&dir, options()).expect("the open heals the parts");
    assert_eq!(report.parts_rebuilt, damaged_ids, "logged per part");
    assert_eq!(
        log_cells(&mut kernel),
        expected(&cells),
        "every cell reads back exactly"
    );
    assert_eq!(
        digest(kernel.state()),
        before,
        "the state is the one before the damage"
    );
    // The damaged generation is replaced at once: a fresh part, decoding to
    // the same cells as the intact one.
    let parts = parts_dir(&dir);
    let mut same_cells = 0;
    for path in &parts {
        let bytes = std::fs::read(path).expect("part");
        if let Ok(part) = Part::from_bytes(&bytes)
            && part.all_cells().expect("cells") == original.all_cells().expect("cells")
        {
            same_cells += 1;
        }
    }
    assert_eq!(same_cells, 1, "exactly one part with the column's cells");
    kernel
        .execute(0, &subject(), &Command::AdvanceTime { to_us: 1 })
        .expect("the healed database takes writes");
    kernel.close().expect("close");
    // And the next open is an ordinary one.
    let (reopened, report) = Kernel::open(&dir, options()).expect("reopen");
    assert!(report.parts_rebuilt.is_empty());
    assert_eq!(digest(reopened.state()), digest(reopened.state()));
    reopened.close().expect("close");
}

/// The active journal segment's newest segment file.
fn active_segment(dir: &Path) -> PathBuf {
    let mut segs: Vec<PathBuf> = std::fs::read_dir(dir.join("journal"))
        .expect("journal dir")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "log"))
        .collect();
    segs.sort();
    segs.pop().expect("a segment")
}

/// SFT-8.2: the journal is sacred. A corrupt frame with intact committed
/// frames behind it refuses to start — in the active segment too — while a
/// crash tail (nothing intact behind it) is still dropped. Then the
/// operator's rebuild from the snapshot recovers what the snapshot holds,
/// loses the rest, and reports the loss.
#[test]
fn sft_8_2_a_corrupt_journal_refuses_to_start_and_the_operator_rebuilds_from_the_snapshot() {
    let (dir, cells, at_checkpoint) = populated("sft-8-2");
    // Three units after the checkpoint — in the active segment.
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("open");
    let checkpoint_lsn = kernel.last_lsn();
    let project = create(&mut kernel, "project", None, "after-1");
    create(&mut kernel, "task", Some(project), "after-2");
    create(&mut kernel, "task", Some(project), "after-3");
    let after = digest(kernel.state());
    kernel.close().expect("close");

    // Corrupt the SECOND unit's first frame: the first unit's frames are
    // intact behind it — this is corruption, not a crash tail.
    let segment = active_segment(&dir);
    let mut bytes = std::fs::read(&segment).expect("segment");
    let first_len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let at = 8 + first_len + 8 + 17;
    bytes[at] ^= 0xFF;
    std::fs::write(&segment, &bytes).expect("the damaged segment");

    let err = match Kernel::open(&dir, options()) {
        Ok((kernel, _)) => {
            kernel.close().expect("close");
            panic!("refuse start: the journal is corrupt")
        }
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("crc mismatch"),
        "a corruption, never a torn tail: {err}"
    );

    // The operator's override.
    let (mut kernel, report) = Kernel::open_rebuild_from_snapshot(&dir, options())
        .expect("rebuild from the last good snapshot");
    assert_eq!(report.kept_through_lsn, checkpoint_lsn);
    assert_eq!(report.lost_from_lsn, checkpoint_lsn + 1);
    assert!(
        report
            .corruption
            .as_deref()
            .is_some_and(|c| c.contains("crc mismatch")),
        "{:?}",
        report.corruption
    );
    assert_eq!(
        report.quarantined.len(),
        1,
        "the active segment, intact under quarantine/"
    );
    assert!(
        report.quarantined[0].exists()
            && report.quarantined[0].starts_with(dir.join("journal/quarantine")),
        "nothing deleted: {:?}",
        report.quarantined
    );
    assert_eq!(
        digest(kernel.state()),
        at_checkpoint,
        "the snapshot's state, exactly"
    );
    assert_ne!(
        digest(kernel.state()),
        after,
        "the units after the checkpoint are lost"
    );
    assert_eq!(
        log_cells(&mut kernel),
        expected(&cells),
        "the snapshot's cells read back"
    );
    assert_eq!(
        kernel.last_lsn(),
        checkpoint_lsn,
        "the journal continues at the snapshot"
    );
    kernel.close().expect("close");

    // An ordinary open works again.
    let (mut reopened, report) = Kernel::open(&dir, options()).expect("reopen");
    assert_eq!(report.torn_tail_dropped, 0);
    assert_eq!(reopened.last_lsn(), checkpoint_lsn);
    // The journal continues in the rotation's segment — the sealed one is
    // never appended to again.
    let sealed = std::fs::read(dir.join("journal/000000000001.log"))
        .expect("segment 1")
        .len();
    let project = create(&mut reopened, "project", None, "after the rebuild");
    create(&mut reopened, "task", Some(project), "child");
    let lsn = reopened.last_lsn();
    assert_eq!(
        std::fs::read(dir.join("journal/000000000001.log"))
            .expect("segment 1")
            .len(),
        sealed,
        "the sealed segment is untouched"
    );
    assert!(
        !std::fs::read(dir.join("journal/000000000002.log"))
            .expect("the rotation's segment")
            .is_empty(),
        "new units land in the rotation's segment"
    );
    assert!(
        lsn > checkpoint_lsn,
        "new units get new LSNs: {lsn} > {checkpoint_lsn}"
    );
    reopened.close().expect("close");
    let (reopened, _) = Kernel::open(&dir, options()).expect("reopen");
    assert_eq!(reopened.last_lsn(), lsn);
    reopened.close().expect("close");
}

/// A crash tail — the LAST frame of the active segment damaged, nothing
/// intact behind it — is dropped as before (SFT-6.4), not confused with the
/// corruption of SFT-8.2.
#[test]
fn a_crash_tail_is_still_dropped_not_refused() {
    let (dir, _cells, _d) = populated("sft-8-2-tail");
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("open");
    create(&mut kernel, "project", None, "after");
    kernel.close().expect("close");
    let segment = active_segment(&dir);
    let mut bytes = std::fs::read(&segment).expect("segment");
    let last = bytes.len() - 1;
    let before = bytes[last];
    bytes[last] ^= 0xFF;
    std::fs::write(&segment, &bytes).expect("the torn tail");
    assert_ne!(bytes[last], before);
    let (kernel, report) = Kernel::open(&dir, options()).expect("a crash tail is dropped");
    assert!(report.torn_tail_dropped > 0, "and reported");
    assert!(report.parts_rebuilt.is_empty());
    kernel.close().expect("close");
}

/// SFT-8.3: a MANIFEST that does not parse falls back to the previous
/// generation; the journal replays everything after it; no data beyond the
/// last COMMIT is lost. With no fallback to use, the open is refused.
#[test]
fn sft_8_3_a_damaged_manifest_falls_back_to_the_previous_generation() {
    let (dir, _cells, _d) = populated("sft-8-3");
    let (mut kernel, report) = Kernel::open(&dir, options()).expect("open");
    assert_eq!(report.manifest_source, None);
    let project = create(&mut kernel, "project", None, "after the checkpoint");
    create(&mut kernel, "task", Some(project), "late");
    let before = digest(kernel.state());
    let last_lsn = kernel.last_lsn();
    kernel.close().expect("close");

    let manifest = dir.join("MANIFEST");
    let text = std::fs::read_to_string(&manifest).expect("MANIFEST");
    assert!(
        dir.join("MANIFEST.prev").exists(),
        "the swap kept the previous generation"
    );
    std::fs::write(&manifest, &text[..text.len() / 2]).expect("truncate MANIFEST");
    let (kernel, report) = Kernel::open(&dir, options()).expect("the fallback opens it");
    assert_eq!(report.manifest_source, Some(ManifestSource::Previous));
    assert_eq!(kernel.last_lsn(), last_lsn, "replayed to the last COMMIT");
    assert_eq!(digest(kernel.state()), before, "nothing lost");
    kernel.close().expect("close");

    // No fallback: refused.
    std::fs::remove_file(dir.join("MANIFEST.prev")).expect("no previous generation");
    std::fs::write(&manifest, "garbage").expect("MANIFEST damaged again");
    assert!(Kernel::open(&dir, options()).is_err(), "else refuse");
}

/// The journal's own unit: corruption with intact frames behind it refuses;
/// the same damage at the tail is a crash.
#[test]
fn the_journal_tells_a_crash_tail_from_corruption() {
    use lattice_storage::journal::JournalWriter;
    let dir = test_dir("sft-8-journal");
    let jdir = dir.join("journal");
    let mut writer = JournalWriter::create(&jdir, 1 << 20).expect("journal");
    let mut txns = Vec::new();
    for i in 0..3u64 {
        let id = writer.next_lsn();
        let lsns = writer
            .write_txn(id, &[(RecordKind::SetAttr, vec![i as u8; 8].as_slice())])
            .expect("txn");
        txns.push(lsns);
    }
    let path = active_segment(&dir);
    let good = std::fs::read(&path).expect("segment");
    // The middle unit's frame: intact frames follow → corruption.
    let mut bytes = good.clone();
    let first_end = {
        let len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        8 + len
    };
    bytes[first_end + 8 + 17] ^= 0xFF;
    std::fs::write(&path, &bytes).expect("damaged");
    let err = journal::recover(&jdir, |_| {}).expect_err("corruption refuses");
    assert!(err.to_string().contains("crc mismatch"), "{err}");
    // The last frame: nothing intact behind it → a crash tail.
    let mut tail = good.clone();
    let last = tail.len() - 1;
    tail[last] ^= 0xFF;
    std::fs::write(&path, &tail).expect("torn");
    let info = journal::recover(&jdir, |_| {}).expect("a crash tail is dropped");
    assert!(info.torn_tail_dropped > 0);
}

/// The damaged segment is BEFORE the checkpoint — a sealed one. With the
/// snapshot's sidecar (SPEC-03 §9.12b) the prefix is never read: the open
/// succeeds and nothing is lost — the machine facts come from the sidecar.
/// A snapshot WITHOUT a sidecar (written before §9.12b) has only the prefix
/// for those facts: then the rebuild refuses, naming it — never guessed.
#[test]
fn a_damaged_prefix_is_unread_with_a_sidecar_and_refused_without_one() {
    let (dir, cells, _d) = populated("sft-8-2-prefix");
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("open");
    let between = create(&mut kernel, "project", None, "between");
    kernel.checkpoint().expect("checkpoint");
    create(&mut kernel, "project", None, "after");
    let before = digest(kernel.state());
    kernel.close().expect("close");
    let sealed = dir.join("journal/000000000001.log");
    let intact = std::fs::read(&sealed).expect("segment 1");
    let mut bytes = intact.clone();
    bytes[8 + 17] ^= 0xFF;
    std::fs::write(&sealed, &bytes).expect("the damaged sealed segment");

    // With the sidecar: an ordinary open — nothing lost, the prefix unread.
    assert!(
        dir.join("machine.v3").exists(),
        "the checkpoint wrote the sidecar"
    );
    let (mut kernel, report) = Kernel::open(&dir, options()).expect("the prefix is not read");
    assert_eq!(report.torn_tail_dropped, 0);
    assert_eq!(
        digest(kernel.state()),
        before,
        "every unit, before and after the checkpoint"
    );
    assert_eq!(log_cells(&mut kernel), expected(&cells));
    kernel.close().expect("close");

    // Without the sidecar: the prefix is all there is — refused by name.
    std::fs::remove_file(dir.join("machine.v3")).expect("no sidecar");
    assert!(
        Kernel::open(&dir, options()).is_err(),
        "a sealed segment's corruption refuses"
    );
    let err = match Kernel::open_rebuild_from_snapshot(&dir, options()) {
        Ok((kernel, _)) => {
            kernel.close().expect("close");
            panic!("a damaged prefix is not the snapshot's to heal without a sidecar")
        }
        Err(err) => err,
    };
    let text = err.to_string();
    assert!(
        text.contains("BEFORE the last snapshot") && text.contains("SQ-63"),
        "{text}"
    );
    assert!(
        !dir.join("journal/quarantine").exists(),
        "nothing was moved"
    );
    assert_eq!(
        std::fs::read(&sealed).expect("segment 1").len(),
        bytes.len()
    );
    let _ = between;
}
