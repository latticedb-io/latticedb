//! T-407 — a backup and its restore through the kernel and the Host
//! (SPEC-02 §12.28, §12.42; DEC-42; ARCHITECTURE §4): the export is one
//! checkpoint and then the live file set; a restore verifies the export,
//! copies it, opens it under SPEC-03 §8, and registers it only then — with
//! the export's own database id; every refusal is by name and leaves nothing
//! of a failed import behind.

use lattice_core::value::Value;
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_storage::backup::{self, EXPORT_NAME};
use lattice_tx::{Command, Kernel, KernelLimits, KernelOptions, Reply, Subject};
use latticedb::host::{Host, HostError};
use std::path::Path;

/// A scratch directory (TASKS.md T-525): never a name that exists,
/// removed when the test that owns it passes, kept when it fails.
fn test_dir(name: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::new(&format!("import-{name}"))
}

fn key(s: &str) -> Key {
    Key::parse(s).expect("fixture key")
}

fn options() -> KernelOptions {
    KernelOptions {
        limits: KernelLimits {
            journal_max_segment_bytes: 1 << 20,
            watch_buffer_events: 4096,
            reader_grace_secs: 0,
            node_read_preview_cells: 4,
            journal_max_record_bytes: lattice_storage::journal::MAX_RECORD_BYTES,
            checkpoint_journal_bytes: 0,
            zstd_level: 3,
            zstd_min_part_bytes: 0,
        },
        cursor_idle_ttl_us: 60_000_000,
        clock: std::sync::Arc::new(|| 0),
    }
}

fn subject() -> Subject {
    Subject::trusted("host-test")
}

fn tiny_schema() -> Vec<SchemaOp> {
    vec![
        SchemaOp::CreateGraph(GraphSchema {
            key: key("g"),
            display_name: "G".into(),
            created_at_us: 0,
        }),
        SchemaOp::CreateKeyType(KeyTypeDef {
            key: key("ordinal"),
            density: Density::Dense,
            axis: AxisKind::Ordinal,
        }),
        SchemaOp::CreateAttribute(AttributeDef {
            key: key("name"),
            attr_type: AttrType::Scalar(ScalarType::String),
            required: false,
            default: None,
            codec_override: None,
            monotonicity: Monotonicity::None,
            write_scope: None,
        }),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("m"),
                ModelClass::Endless,
                vec![State {
                    key: key("live"),
                    name: "Live".into(),
                    success_terminal: false,
                    failure_terminal: false,
                }],
                key("live"),
            )
            .expect("model"),
        ),
        SchemaOp::CreateAttributeSet(AttributeSet {
            key: key("meta"),
            kind: SetKind::ScalarSet,
            members: vec![key("name")],
            write_scope: None,
        }),
        SchemaOp::CreateNodeType(NodeType {
            key: key("thing"),
            display_name: "Thing".into(),
            parent_type: None,
            state_model: key("m"),
            attribute_sets: vec![key("meta")],
            key_type: key("ordinal"),
            state_locks: Vec::new(),
        }),
    ]
}

/// Install the tiny schema and write `count` named nodes.
fn populate(kernel: &mut Kernel, count: usize) {
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: tiny_schema() })
        .expect("schema");
    named(kernel, count);
}

fn named(kernel: &mut Kernel, count: usize) {
    for i in 0..count {
        match kernel
            .execute(
                0,
                &subject(),
                &Command::CreateNode {
                    graph: key("g"),
                    node_type: key("thing"),
                    parent: None,
                    attrs: vec![(key("name"), Value::str(format!("thing-{i}")).expect("name"))],
                },
            )
            .expect("create node")
        {
            Reply::Created(_) => {}
            other => panic!("expected Created, got {other:?}"),
        }
    }
}

/// Everything a database holds, as text: the schema epoch, every node, every
/// cell with its LSN — what a restore must give back.
fn shape(kernel: &Kernel) -> String {
    let mut out = format!(
        "schema_epoch={} last_lsn={} nodes={}\n",
        kernel.state().schema.catalog.schema_epoch,
        kernel.last_lsn(),
        kernel.state().arrays().len()
    );
    out.push_str(&format!(
        "{:?}\n",
        kernel.state().machine().cells().collect::<Vec<_>>()
    ));
    out
}

/// A Host whose databases are populated, checkpointed, then written to
/// again: `pm` (id 1) and `ops` (id 2).
/// The Host's directory comes back with it (TASKS.md T-525).
fn populated_host(name: &str) -> (latticedb_tests::scratch::Scratch, Host) {
    let host = test_dir(name);
    let mut host_dir = Host::open(&host).expect("host");
    for name in ["pm", "ops"] {
        host_dir.create_database(name, &options()).expect("create");
        let (mut kernel, _) = host_dir.open_database(name, options()).expect("open");
        populate(&mut kernel, 3);
        kernel.checkpoint().expect("checkpoint");
        named(&mut kernel, 2);
        kernel.close().expect("close");
    }
    (host, host_dir)
}

/// Export `key`'s database: the export's directory, the last LSN it folded
/// in, and everything the database held as text.
fn export_database(host: &mut Host, key: &str) -> (latticedb_tests::scratch::Scratch, u64, String) {
    let (mut kernel, _) = host.open_database(key, options()).expect("open");
    let generation = kernel.manifest().generation;
    let before = shape(&kernel);
    let export = test_dir(&format!("{key}-export"));
    let report = kernel.export(&export).expect("export");
    kernel.close().expect("close");
    assert_eq!(
        report.manifest.generation,
        generation + 1,
        "the export is one checkpoint first"
    );
    (export, report.manifest.created_lsn, before)
}

fn files_under(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("read dir") {
            let entry = entry.expect("entry");
            let path = entry.path();
            if entry.file_type().expect("type").is_dir() {
                walk(&path, root, out);
            } else {
                out.push(
                    path.strip_prefix(root)
                        .expect("under")
                        .to_str()
                        .expect("utf8")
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

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("dir");
    for entry in std::fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("copy");
        }
    }
}

/// The first part an export lists, as its path.
fn first_part(manifest: &backup::ExportManifest) -> String {
    manifest
        .files
        .iter()
        .map(|f| f.path.as_str())
        .find(|path| path.starts_with("parts/"))
        .expect("the export lists a part")
        .to_string()
}

/// A restore gives the database back whole — the same LSN, the same cells —
/// under the export's own id, registered once, serving the next create with
/// the id after it; the export itself is untouched.
#[test]
fn a_restore_gives_the_database_back_whole_under_its_own_id() {
    let (_origin_dir, mut origin) = populated_host("whole");
    let (export, created_lsn, before) = export_database(&mut origin, "pm");
    let manifest = backup::verify_dir(&export).expect("the export verifies");
    let exported = files_under(&export);
    assert_eq!(manifest.database_id, 1);
    assert_eq!(manifest.created_lsn, created_lsn);

    let other = test_dir("whole-other-host");
    let mut host = Host::open(&other).expect("an empty directory is a Host");
    let imported = host
        .import_database("restored", &export, &options())
        .expect("import");
    assert_eq!(imported.database_id, 1, "the export's own id");
    assert_eq!(imported.path, other.join("restored"));
    assert_eq!(imported.generation, manifest.generation);
    assert_eq!(imported.files, manifest.files.len());
    assert_eq!(imported.bytes, manifest.bytes());
    let listed = host.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (
            listed[0].key.as_str(),
            listed[0].database_id,
            listed[0].present
        ),
        ("restored", 1, true)
    );

    // What the restored database holds is what the source held.
    let (mut kernel, report) = host.open_database("restored", options()).expect("it opens");
    assert_eq!(kernel.database_id(), 1);
    assert_eq!(kernel.last_lsn(), created_lsn);
    assert_eq!(report.torn_tail_dropped, 0);
    assert!(report.parts_rebuilt.is_empty());
    assert_eq!(shape(&kernel), before);
    // And it goes on from there.
    named(&mut kernel, 1);
    assert!(kernel.last_lsn() > created_lsn);
    kernel.close().expect("close");

    // The id counter moves past the imported id: nothing is reissued.
    assert_eq!(host.next_database_id(), 2);
    let next = host.create_database("fresh", &options()).expect("create");
    assert_eq!(next.database_id, 2);

    // The export is untouched by the restore that read it.
    assert_eq!(files_under(&export), exported);
    assert_eq!(
        backup::verify_dir(&export).expect("still verifies"),
        manifest
    );
    // The restored directory holds the listed files — and the lock a writer
    // leaves — never the EXPORT.
    assert!(!other.join("restored").join(EXPORT_NAME).exists());
    let mut listed_files: Vec<String> = manifest.files.iter().map(|f| f.path.clone()).collect();
    listed_files.push("LOCK".into());
    listed_files.sort();
    assert_eq!(files_under(&other.join("restored")), listed_files);
}

/// Every refusal is by name, and a failed import leaves nothing behind.
#[test]
fn import_refuses_by_name_and_leaves_nothing_behind() {
    let (_origin_dir, mut origin) = populated_host("refusals");
    let (export, _, _) = export_database(&mut origin, "pm");
    let (other_export, _, _) = export_database(&mut origin, "ops");
    let good = backup::verify_dir(&export).expect("verifies");
    assert_eq!(good.database_id, 1);
    assert_eq!(
        backup::verify_dir(&other_export)
            .expect("verifies")
            .database_id,
        2
    );

    let other = test_dir("refusals-host");
    let mut host = Host::open(&other).expect("host");

    // A damaged export: named by file, nothing registered, nothing copied.
    let damaged = test_dir("refusals-damaged");
    copy_tree(&export, &damaged);
    let part = damaged.join(first_part(&good));
    let mut bytes = std::fs::read(&part).expect("part");
    bytes[0] ^= 0x40;
    std::fs::write(&part, &bytes).expect("part");
    let found = host.import_database("pm", &damaged, &options());
    assert!(
        matches!(&found, Err(HostError::Export { source, reason })
            if source.as_path() == damaged.path()
                && reason.starts_with(&first_part(&good))
                && reason.contains("CRC32C")),
        "{found:?}"
    );
    assert!(host.list().is_empty());
    assert!(!other.join("pm").exists(), "nothing was copied");

    // Not an export at all; a listed file gone.
    let empty = test_dir("refusals-empty");
    std::fs::create_dir_all(&empty).expect("dir");
    assert_eq!(
        host.import_database("pm", &empty, &options()),
        Err(HostError::Export {
            source: empty.to_path_buf(),
            reason: format!("{} holds no {EXPORT_NAME}: not an export", empty.display())
        })
    );
    let hollow = test_dir("refusals-hollow");
    std::fs::create_dir_all(&hollow).expect("dir");
    std::fs::write(hollow.join(EXPORT_NAME), good.to_text()).expect("EXPORT alone");
    assert!(matches!(
        host.import_database("pm", &hollow, &options()),
        Err(HostError::Export { source, reason })
            if source.as_path() == hollow.path() && reason.ends_with("MANIFEST: missing")
    ));

    // A key outside the grammar is a malformed argument.
    assert!(matches!(
        host.import_database("Bad-Key", &export, &options()),
        Err(HostError::InvalidKey { .. })
    ));

    // A key whose directory is there: never replaced.
    let imported = host
        .import_database("restored", &export, &options())
        .expect("the first import");
    assert_eq!(
        host.import_database("restored", &export, &options()),
        Err(HostError::ImportOccupied {
            key: "restored".into(),
            path: imported.path.clone()
        })
    );
    // The directory lost, the same key restores again — the same id, and
    // one entry, not two.
    std::fs::remove_dir_all(&imported.path).expect("lost");
    let listed = host.list();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].present);
    let again = host
        .import_database("restored", &export, &options())
        .expect("restored after the loss");
    assert_eq!(again.database_id, imported.database_id);
    assert_eq!(host.list().len(), 1);
    assert!(host.list()[0].present);
    // It is the registry's entry, not only this object's.
    assert_eq!(Host::open(&other).expect("opens again").list(), host.list());
    assert_eq!(host.next_database_id(), 2, "no id was spent");

    // The key is registered with another database's id; another key holds
    // the export's id.
    host.create_database("x", &options())
        .expect("x gets the next id, 2");
    host.create_database("y", &options()).expect("y gets 3");
    assert_eq!(
        host.import_database("y", &other_export, &options()),
        Err(HostError::ImportIdMismatch {
            key: "y".into(),
            registered: 3,
            export: 2
        })
    );
    assert_eq!(
        host.import_database("pm", &export, &options()),
        Err(HostError::ImportIdTaken {
            database_id: 1,
            key: "restored".into()
        })
    );
    assert_eq!(host.list().len(), 3, "nothing registered by a refusal");

    // An export whose EXPORT lies about its database: the files say what
    // they are, the open under SPEC-03 §8 sees it — refused, and the copy
    // removed.
    let lying = test_dir("refusals-lying");
    copy_tree(&export, &lying);
    let mut lie = good.clone();
    lie.database_id = 9;
    std::fs::write(lying.join(EXPORT_NAME), lie.to_text()).expect("EXPORT");
    assert_eq!(
        backup::verify_dir(&lying)
            .expect("the lie is otherwise well formed")
            .database_id,
        9
    );
    let found = host.import_database("z", &lying, &options());
    assert!(
        matches!(&found, Err(HostError::Export { source, reason })
            if source.as_path() == lying.path()
                && reason.contains("its files are database 1 at generation")
                && reason.contains("its EXPORT says database 9 at generation")),
        "{found:?}"
    );
    assert!(
        !other.join("z").exists(),
        "the half-restored directory is gone"
    );
    assert_eq!(host.list().len(), 3, "nothing registered");
    assert_eq!(host.next_database_id(), 4, "no id was spent");
}

/// An unregistered directory at a key's path is neither adopted nor
/// overwritten — and does not stop the Host from opening.
#[test]
fn an_unregistered_directory_is_reported_never_replaced() {
    let (_origin_dir, mut origin) = populated_host("unregistered");
    let (export, _, _) = export_database(&mut origin, "ops");
    let other = test_dir("unregistered-host");
    let mut host = Host::open(&other).expect("host");
    host.create_database("one", &options())
        .expect("the Host is initialized");
    std::fs::create_dir_all(other.join("left")).expect("a create that did not finish");
    assert_eq!(
        host.import_database("left", &export, &options()),
        Err(HostError::ImportOccupied {
            key: "left".into(),
            path: other.join("left")
        })
    );
    assert_eq!(host.list().len(), 1);
    assert!(Host::open(&other).is_ok());
}

/// The export is the writer's: a database open elsewhere is refused, and a
/// destination that holds anything is refused before the checkpoint — a
/// refused export changes nothing.
#[test]
fn the_export_is_the_one_writer_s_and_a_refused_one_changes_nothing() {
    let (_origin_dir, mut origin) = populated_host("writer");
    let (export, _, _) = export_database(&mut origin, "pm");
    let manifest = backup::verify_dir(&export).expect("verifies");
    let segments = manifest
        .files
        .iter()
        .filter(|f| f.path.starts_with("journal/"))
        .count();
    assert!(
        segments >= 3,
        "the segments the checkpoints sealed are all there: {segments}"
    );

    let other = test_dir("writer-other");
    let mut host = Host::open(&other).expect("host");
    host.create_database("pm", &options()).expect("create");
    let (mut kernel, _) = host.open_database("pm", options()).expect("open");
    // While this kernel is open the database is its: a second open — what
    // another export would need — is the single-writer lock's to refuse.
    let from_outside = Kernel::open(&other.join("pm"), options());
    assert!(
        matches!(
            from_outside,
            Err(lattice_tx::TxError::DatabaseLocked { .. })
        ),
        "the kernel's single-writer lock"
    );

    let taken = test_dir("writer-taken");
    std::fs::create_dir_all(&taken).expect("dir");
    std::fs::write(taken.join("keep"), b"kept").expect("file");
    let (generation, last_lsn) = (kernel.manifest().generation, kernel.last_lsn());
    let found = kernel.export(&taken);
    assert!(
        matches!(&found, Err(lattice_tx::TxError::Storage { reason }) if reason.contains("an export never overwrites")),
        "{found:?}"
    );
    assert_eq!(files_under(&taken), vec!["keep".to_string()]);
    assert_eq!(
        (kernel.manifest().generation, kernel.last_lsn()),
        (generation, last_lsn),
        "no checkpoint was spent on a refused export"
    );

    let again = test_dir("writer-again");
    let report = kernel.export(&again).expect("export");
    assert_eq!(report.manifest.generation, generation + 1);
    assert_eq!(
        backup::verify_dir(&again).expect("verifies"),
        report.manifest
    );
    kernel.close().expect("close");
}

/// The export's checkpoint is the automatic trigger's new zero, and the
/// export's standing is what the MANIFEST says the moment it was taken.
#[test]
fn the_export_checkpoint_resets_the_trigger() {
    let (_origin_dir, origin) = populated_host("trigger");
    let (mut kernel, _) = origin.open_database("pm", options()).expect("open");
    named(&mut kernel, 2);
    assert!(
        kernel.journal_bytes_since_checkpoint() > 0,
        "the writes are the journal's since the last checkpoint"
    );
    let export = test_dir("trigger-export");
    let report = kernel.export(&export).expect("export");
    assert_eq!(kernel.journal_bytes_since_checkpoint(), 0);
    let standing = kernel.manifest();
    assert_eq!(standing.created_lsn, report.manifest.created_lsn);
    assert_eq!(standing.generation, report.manifest.generation);
    // Nothing was appended by the export: the last LSN stands.
    assert_eq!(kernel.last_lsn(), report.manifest.created_lsn);
    kernel.close().expect("close");
}
